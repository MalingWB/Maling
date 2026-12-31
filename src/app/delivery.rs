//! Execution-scoped local delivery for the visible business turn that carries the
//! remote task's deliverable. The provider owns the mutable turn; only the frozen
//! candidate crosses the boundary between a provider return and the authoritative
//! completion fact of the Run.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};

use super::{
    AcpTurnOutcome, App, CONVERSATION_METADATA_VERSION, ConversationMetadata,
    INITIAL_DIRECT_TURN_ID, RuntimeLifecycleEvent,
};
use crate::{
    acp::{
        branches::ROOT_BRANCH_ID,
        elicitation::is_pending_elicitation_file_name,
        events::{
            AcpAttemptPaths, AcpLatestTurnStatus, AcpLifecycleHeader, AcpLifecycleOwner,
            AcpLiveTurnActivity, AcpPromptRetryState, read_lifecycle_header_snapshot,
            with_prompt_snapshot,
        },
        permission::is_pending_permission_file_name,
        prompt_queue::{
            AutoClaimResult, ClaimedPrompt, claim_next_for_running_worker,
            with_prompt_queue_snapshot,
        },
    },
    config::{ConversationRunMode, DesktopLanguage},
    domain::{RunOutcome, RunStatus},
    dsl::{NodeDsl, ValidatedWorkflow, validate_workflow_snapshot},
    execution_plan::load_workflow_projection,
    multica_delivery::{
        DeliveryError, NodeRules, SchemaError,
        local::{
            DeliveryCompletion, DeliveryControl, DeliveryFinish, DeliveryInvocation,
            DeliveryRecord, DeliverySource, DeliveryStore, DeliveryTask, DeliveryTurn,
            DirectDeliveryTurn, FileError, FrozenDelivery, StoreError, WorkflowFiles,
            direct_event_matches, final_worker, successful_final_worker,
        },
        safe_file_name,
    },
    provider::{
        PromptHiddenSection, PromptRuntimeContext, PromptVisibility, UserPromptRenderMode,
        WorkerInvocation, workspace_files::PromptFileAttemptLocator,
    },
    runtime::{
        RunState, RuntimeExecutionPhase, TaskState, validate_run_state, validate_task_state,
    },
    storage::{GoldBandPaths, read_json},
};

/// Only the local Run verified against the claim's UUIDs may author or publish a delivery.
pub(super) struct Binding {
    paths: GoldBandPaths,
    initial_locator: PromptFileAttemptLocator,
    // Only an explicit manual continuation is scoped to one claimed operation.
    follow_up: Option<AcpLifecycleOwner>,
    mode: ConversationRunMode,
    task: DeliveryTask,
    output_schema: Option<Vec<u8>>,
    rules: NodeRules,
    current_claim: Box<dyn Fn(&RunState) -> Option<DeliveryTask> + Send + Sync>,
    store: DeliveryStore,
    candidate: Mutex<Candidate>,
    // The binding owns the workspace, not a node, attempt or revision.
    shared_files: Option<Arc<WorkflowFiles>>,
    // Where this task's input files are, when the claim named any. Named for the prompts.
    inputs_dir: Option<PathBuf>,
}

struct Candidate {
    revision: u64,
    frozen: Option<AuthorOutput>,
    control: Option<ControlTurn>,
    resume: Option<ResumeTurn>,
}

struct ResumeTurn {
    locator: PromptFileAttemptLocator,
    prompt_id: String,
}

/// Only the foreground drive (including provider retries) owns this permission.
#[must_use]
pub(super) struct ResumeDeliveryScope<'a>(&'a Binding);

impl Drop for ResumeDeliveryScope<'_> {
    fn drop(&mut self) {
        if let Ok(mut candidate) = self.0.candidate.lock() {
            candidate.resume = None;
        }
    }
}

pub(super) struct QueuedDirectInput<'a> {
    binding: &'a Binding,
    pub item: ClaimedPrompt,
    pub dir: Utf8PathBuf,
}

impl Drop for QueuedDirectInput<'_> {
    fn drop(&mut self) {
        // On early exit restore the item unless a durable receipt proves acceptance.
        if let Err(error) = self.item.settle(&self.dir) {
            report_delivery_error("queue_settle", &error);
        }
        if let Ok(mut candidate) = self.binding.candidate.lock()
            && candidate
                .resume
                .as_ref()
                .is_some_and(|turn| turn.prompt_id == self.item.prompt_id)
        {
            candidate.resume = None;
        }
    }
}

// Keep the exact return of this binding's publication, not a later revision
// observed by reading the task after the foreground driver returns.
enum AuthorOutput {
    Frozen(FrozenDelivery),
    Published(DeliverySource, u64),
    Rejected(DeliveryFailure),
}

/// Retain neither the manifest nor arbitrary parser, path or provider text.
#[derive(Clone)]
pub(super) enum DeliveryFailure {
    MissingResult,
    InvalidJson,
    InvalidResult,
    MissingNote,
    NodeCannotFail,
    OutputTooLong,
    SchemaMismatch(Option<String>),
    Attachment,
    Unavailable,
}

impl DeliveryFailure {
    fn from_freeze(error: &StoreError) -> Self {
        match error {
            StoreError::ResultFile(FileError::UnsafeFile) => Self::InvalidResult,
            StoreError::File(FileError::Schema(schema)) | StoreError::NodeRule(schema) => {
                match schema {
                    SchemaError::MissingNote => Self::MissingNote,
                    SchemaError::NodeCannotFail => Self::NodeCannotFail,
                    SchemaError::OutputTooLong => Self::OutputTooLong,
                    SchemaError::FilesNotAccepted => Self::Attachment,
                    SchemaError::MissingField { key }
                    | SchemaError::InvalidField { key }
                    | SchemaError::UnexpectedField { key } => Self::field(key),
                    _ => Self::SchemaMismatch(None),
                }
            }
            StoreError::File(FileError::Delivery(error)) => match error {
                DeliveryError::InvalidJson | DeliveryError::InvalidUtf8 => Self::InvalidJson,
                DeliveryError::InvalidField { field } => Self::field(field),
                DeliveryError::InvalidFiles
                | DeliveryError::InvalidFile { .. }
                | DeliveryError::UnsafeFileName { .. }
                | DeliveryError::TooManyLocalAttachments => Self::Attachment,
                _ => Self::InvalidResult,
            },
            StoreError::File(FileError::DirectoryCapacity) => Self::Unavailable,
            StoreError::File(_) => Self::Attachment,
            _ => Self::Unavailable,
        }
    }

    fn field(key: &str) -> Self {
        let safe = !key.is_empty()
            && key.len() <= 64
            && key
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
        Self::SchemaMismatch(safe.then(|| key.to_owned()))
    }
}

impl Candidate {
    fn frozen_revision(&self, locator: &PromptFileAttemptLocator) -> Option<u64> {
        let AuthorOutput::Frozen(frozen) = self.frozen.as_ref()? else {
            return None;
        };
        (&frozen.source().locator == locator).then_some(self.revision)
    }

    fn take_author(
        &mut self,
        matches: impl FnOnce(&DeliverySource) -> bool,
    ) -> Option<FrozenDelivery> {
        if let Some(AuthorOutput::Frozen(frozen)) = &self.frozen
            && matches(frozen.source())
            && let Some(AuthorOutput::Frozen(frozen)) = self.frozen.take()
        {
            return Some(frozen);
        }
        None
    }
}

/// The hidden control turn admitted after a frozen business turn. Publication
/// requires the attempt's latest ACP prompt to be exactly this turn.
struct ControlTurn {
    mode: UserPromptRenderMode,
    prompt_id: String,
}

/// Opaque per-provider-call capability, never serialized or logged with its claim.
#[derive(Clone)]
pub struct DeliveryHandle {
    binding: Arc<Binding>,
    locator: PromptFileAttemptLocator,
    access: DeliveryAccess,
    // Present only on explicitly admitted continuations, not workflow transitions.
    owner: Option<AcpLifecycleOwner>,
}

#[derive(Clone)]
enum DeliveryAccess {
    Author {
        slot: Arc<Mutex<Option<DeliveryTurn>>>,
    },
    SharedFiles,
    // A retry may replace a candidate without changing the attempt locator.
    Control {
        revision: u64,
    },
}

impl std::fmt::Debug for DeliveryHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeliveryHandle").finish_non_exhaustive()
    }
}

/// The attempt a provider call is about to run, as the delivery identity names it.
fn attempt_locator(context: &PromptRuntimeContext, task_uuid: &str) -> PromptFileAttemptLocator {
    PromptFileAttemptLocator {
        project_id: context.project_id.clone(),
        task_id: context.task_id.clone(),
        task_uuid: Some(task_uuid.to_owned()),
        run_id: context.run_id.clone(),
        round_id: context.round_id.clone(),
        node_id: context.node_id.clone(),
        attempt_id: context.attempt_id.clone(),
        branch_id: ROOT_BRANCH_ID.to_owned(),
        outer_node_id: context.runtime_node_id.clone(),
        outer_attempt_id: context.runtime_attempt_id.clone(),
    }
}

/// What the caller assembling a provider call knows about the node it runs for:
/// a static node of the Run's own workflow. A dynamic-graph leaf never carries a
/// delivery (AUTO remote delivery is postponed) and needs no handle.
/// `direct_first_turn` is the caller's decision that this is the first business
/// turn of a Direct conversation.
pub(crate) struct DeliveryNode<'a> {
    pub workflow: &'a ValidatedWorkflow,
    pub direct_first_turn: bool,
}

fn snapshot(attempt_dir: &Utf8Path) -> Utf8PathBuf {
    AcpAttemptPaths::from_attempt_dir(attempt_dir.to_owned()).snapshot
}

// ACP keeps the claim revision stable while running; settlement closes it once.
fn check_acp_owner(
    owner: &AcpLifecycleOwner,
    header: &AcpLifecycleHeader,
    activity: AcpLiveTurnActivity,
) -> Result<()> {
    let terminal = activity == AcpLiveTurnActivity::Idle;
    ensure!(
        header.turn_id.as_ref() == Some(&owner.turn_id)
            && header.operation_id.as_ref() == Some(&owner.operation_id)
            && owner.revision.checked_add(u64::from(terminal)) == Some(header.revision)
            && header.live_turn_activity == activity
            && header.latest_turn_status
                == if terminal {
                    AcpLatestTurnStatus::Completed
                } else {
                    AcpLatestTurnStatus::None
                },
        StoreError::InvalidSource
    );
    Ok(())
}

fn report_delivery_error(stage: &'static str, error: &anyhow::Error) {
    let fallback = StoreError::Unavailable;
    let code = error.downcast_ref::<StoreError>().unwrap_or(&fallback);
    tracing::warn!(stage, code = %code, "local delivery not published");
}

impl App {
    /// Bind a prepared remote run before launch. The conversation's own run mode
    /// decides which node may carry the deliverable. Resolve the claim independently
    /// from the live owner, never from the proposed task. The callback must be a
    /// short read-only local lookup (no network, delivery DB or ACP admission calls).
    pub fn with_delivery(
        self,
        run: &RunState,
        task: DeliveryTask,
        output_schema: Option<Vec<u8>>,
        rules: NodeRules,
        expected_revision: u64,
        current_claim: impl Fn(&RunState) -> Option<DeliveryTask> + Send + Sync + 'static,
    ) -> Result<Self> {
        self.bind_delivery(
            run,
            task,
            output_schema,
            rules,
            expected_revision,
            current_claim,
            None,
        )
    }

    /// Backend-only intent. Bind *after* ACP execution admission, on an ordinary
    /// turn clone. This does not resume the Run or grant authority to later turns.
    pub fn with_remote_follow_up_delivery(
        self,
        run: &RunState,
        owner: AcpLifecycleOwner,
        task: DeliveryTask,
        output_schema: Option<Vec<u8>>,
        rules: NodeRules,
        expected_revision: u64,
        current_claim: impl Fn(&RunState) -> Option<DeliveryTask> + Send + Sync + 'static,
    ) -> Result<Self> {
        self.bind_delivery(
            run,
            task,
            output_schema,
            rules,
            expected_revision,
            current_claim,
            Some(owner),
        )
    }

    /// Name the directory holding this task's input files; the delivery prompts
    /// offer it to the Agent as read-only input. Call it right after binding,
    /// while the binding is still this App's alone.
    pub fn with_delivery_inputs(mut self, path: PathBuf) -> Result<Self> {
        let binding = self
            .delivery
            .as_mut()
            .and_then(Arc::get_mut)
            .ok_or(StoreError::InvalidClaim)?;
        binding.inputs_dir = Some(path);
        Ok(self)
    }

    fn bind_delivery(
        mut self,
        run: &RunState,
        task: DeliveryTask,
        output_schema: Option<Vec<u8>>,
        rules: NodeRules,
        expected_revision: u64,
        current_claim: impl Fn(&RunState) -> Option<DeliveryTask> + Send + Sync + 'static,
        follow_up: Option<AcpLifecycleOwner>,
    ) -> Result<Self> {
        let remote = self
            .remote_execution
            .clone()
            .ok_or(StoreError::InvalidClaim)?;
        task.validate()?;
        ensure!(
            self.delivery.is_none() && task.owner.project_id == self.paths.project_id,
            StoreError::InvalidClaim
        );
        validate_run_state(run).map_err(|_| StoreError::InvalidSource)?;
        let cursor = run
            .current_execution_locator()
            .ok_or(StoreError::InvalidSource)?;
        ensure!(
            run.execution.locator.as_ref() == Some(&cursor)
                && run.execution.remote_managed == Some(true)
                && !run.is_sealed()
                && run.task_uuid.as_ref() == Some(&task.owner.task_uuid)
                && run.uuid.as_ref() == Some(&task.owner.run_uuid)
                && [
                    &run.task_id,
                    &run.id,
                    &cursor.round_id,
                    &cursor.node_id,
                    &cursor.attempt_id
                ]
                .into_iter()
                .all(|part| safe_file_name(part)),
            StoreError::InvalidSource
        );
        let locator = PromptFileAttemptLocator {
            project_id: self.paths.project_id.clone(),
            task_id: run.task_id.clone(),
            task_uuid: run.task_uuid.clone(),
            run_id: run.id.clone(),
            round_id: cursor.round_id,
            node_id: cursor.node_id,
            attempt_id: cursor.attempt_id,
            branch_id: ROOT_BRANCH_ID.to_owned(),
            outer_node_id: None,
            outer_attempt_id: None,
        };
        let current = current_run(&self.paths, &locator, &task)?;
        ensure!(
            current.execution == run.execution
                && current.status == run.status
                && current.outcome == run.outcome
                && matches_locator(&current, &locator),
            StoreError::InvalidSource
        );
        let metadata: ConversationMetadata = read_json(
            &self
                .paths
                .task_dir(&locator.task_id)
                .join("authoring/conversation.json"),
        )
        .map_err(|_| StoreError::InvalidSource)?;
        // AUTO remote delivery is postponed: only Direct and Workflow may bind.
        let mode = [ConversationRunMode::Direct, ConversationRunMode::Workflow]
            .into_iter()
            .find(|mode| mode.as_str() == metadata.run_mode)
            .ok_or(StoreError::InvalidSource)?;
        ensure!(
            metadata.version == CONVERSATION_METADATA_VERSION
                && (mode != ConversationRunMode::Direct || metadata.direct_config.is_some()),
            StoreError::InvalidSource
        );
        if let Some(owner) = &follow_up {
            ensure!(
                current.status == RunStatus::Completed
                    && current.outcome == Some(RunOutcome::Success)
                    && current.execution.phase == RuntimeExecutionPhase::Terminal
                    && !owner.turn_id.trim().is_empty()
                    && owner.turn_id != INITIAL_DIRECT_TURN_ID
                    && !owner.operation_id.trim().is_empty(),
                StoreError::InvalidSource
            );
            if mode == ConversationRunMode::Workflow {
                check_final_worker(&self.paths, &locator)?;
            }
            let path = self.paths.acp_snapshot_file(
                &locator.task_id,
                &locator.run_id,
                &locator.round_id,
                &locator.node_id,
                &locator.attempt_id,
            );
            let header = read_lifecycle_header_snapshot(&path)?.ok_or(StoreError::InvalidSource)?;
            check_acp_owner(owner, &header, AcpLiveTurnActivity::Accepted)?;
        } else {
            ensure!(
                current.status == RunStatus::Running
                    && matches!(
                        current.execution.phase,
                        RuntimeExecutionPhase::PreparingWorkspace
                            | RuntimeExecutionPhase::StartingNode
                    ),
                StoreError::InvalidSource
            );
        }
        let live_claim = move |run: &RunState| {
            if remote(run) {
                current_claim(run)
            } else {
                None
            }
        };
        ensure!(
            live_claim(&current).as_ref() == Some(&task),
            StoreError::InvalidClaim
        );
        let store = DeliveryStore::open(&self.paths)?;
        let shared_files = (mode == ConversationRunMode::Workflow && follow_up.is_none())
            .then(|| store.workflow_files(&task))
            .transpose()?;
        self.delivery = Some(Arc::new(Binding {
            paths: self.paths.clone(),
            initial_locator: locator,
            follow_up,
            mode,
            task,
            output_schema,
            rules,
            current_claim: Box::new(live_claim),
            store,
            shared_files,
            inputs_dir: None,
            candidate: Mutex::new(Candidate {
                revision: expected_revision,
                frozen: None,
                control: None,
                resume: None,
            }),
        }));
        Ok(self)
    }

    /// Arm only the visible input of this exact pause, never ordinary chat or a
    /// completed Run's manual follow-up. Release on every foreground return.
    pub(super) fn arm_remote_resume_delivery(
        &self,
        run: &RunState,
        prompt_id: &str,
    ) -> Result<ResumeDeliveryScope<'_>> {
        let binding = self.delivery.as_deref().ok_or(StoreError::InvalidClaim)?;
        let cursor = run
            .current_execution_locator()
            .ok_or(StoreError::InvalidSource)?;
        let locator = PromptFileAttemptLocator {
            round_id: cursor.round_id,
            node_id: cursor.node_id,
            attempt_id: cursor.attempt_id,
            ..binding.initial_locator.clone()
        };
        ensure!(
            binding.follow_up.is_none()
                && !prompt_id.trim().is_empty()
                && prompt_id != INITIAL_DIRECT_TURN_ID
                && super::is_run_continuable(run)
                && run.uuid.as_ref() == Some(&binding.task.owner.run_uuid)
                && matches_locator(run, &locator)
                && (binding.mode != ConversationRunMode::Direct
                    || locator == binding.initial_locator),
            StoreError::InvalidSource
        );
        let live = binding.owned_run(&locator)?;
        ensure!(
            super::is_run_continuable(&live) && live.execution == run.execution,
            StoreError::InvalidSource
        );
        let mut candidate = binding
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?;
        ensure!(candidate.resume.is_none(), StoreError::Conflict);
        candidate.resume = Some(ResumeTurn {
            locator,
            prompt_id: prompt_id.to_owned(),
        });
        Ok(ResumeDeliveryScope(binding))
    }

    /// Only the original Direct worker can continue the running attempt. No
    /// second binding, completed-run follow-up or paused-run wake-up is involved.
    pub(super) fn next_direct_delivery_input(
        &self,
        run: &RunState,
        previous_id: &str,
    ) -> Result<Option<(QueuedDirectInput<'_>, serde_json::Value)>> {
        let Some(binding) = self.delivery.as_deref().filter(|binding| {
            binding.mode == ConversationRunMode::Direct && binding.follow_up.is_none()
        }) else {
            return Ok(None);
        };
        let l = &binding.initial_locator;
        if !matches_locator(run, l) {
            return Ok(None);
        }
        let dir = binding.attempt_dir(l);
        let AutoClaimResult::Claimed(item) = claim_next_for_running_worker(&dir)? else {
            return Ok(None);
        };
        let input = QueuedDirectInput { binding, dir, item };
        let live = binding.owned_run(l)?;
        if live.status != RunStatus::Running || !matches_locator(&live, l) {
            return Ok(None);
        }
        let reference: crate::runtime::WorkerRefState = read_json(&self.paths.worker_ref_file(
            &l.task_id,
            &l.run_id,
            &l.round_id,
            &l.node_id,
            &l.attempt_id,
        ))?;
        let continue_ref = reference.continue_ref.ok_or(StoreError::InvalidSource)?;
        let mut candidate = binding
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?;
        ensure!(
            candidate
                .resume
                .as_ref()
                .is_none_or(|turn| { turn.locator == *l && turn.prompt_id == previous_id }),
            StoreError::Conflict
        );
        candidate.resume = Some(ResumeTurn {
            locator: l.clone(),
            prompt_id: input.item.prompt_id.clone(),
        });
        Ok(Some((input, continue_ref)))
    }

    /// A resumed Direct turn must finish even if it failed before freezing a
    /// draft. Settlement separately checks the frozen author against this ID.
    pub(super) fn direct_completion_prompt(
        &self,
        context: &super::AcpLiveEventContext,
    ) -> Option<String> {
        let binding = self.delivery.as_ref()?;
        let locator = &binding.initial_locator;
        if context.task_id != locator.task_id
            || context.task_uuid != locator.task_uuid
            || context.run_id != locator.run_id
            || context.round_id != locator.round_id
            || context.node_id != locator.node_id
            || context.attempt_id != locator.attempt_id
            || context.outer_node_id.is_some()
            || context.outer_attempt_id.is_some()
        {
            return None;
        }
        let candidate = binding.candidate.lock().ok()?;
        let Some(resume) = &candidate.resume else {
            return Some(INITIAL_DIRECT_TURN_ID.to_owned());
        };
        (resume.locator == *locator).then(|| resume.prompt_id.clone())
    }

    /// A bound Direct conversation drives the desktop prompt queue from its own
    /// turn lifecycle. Orchestrated runs keep the remote producer callbacks.
    pub fn has_direct_delivery(&self) -> bool {
        self.delivery
            .as_ref()
            .is_some_and(|binding| binding.mode == ConversationRunMode::Direct)
    }

    /// A foreground caller can only submit the return of this exact binding.
    /// A later manual save or retry in the Store cannot supply this receipt.
    pub(super) fn published_delivery(&self, run: &RunState) -> Option<(DeliverySource, u64)> {
        let binding = self.delivery.as_ref()?;
        let candidate = binding.candidate.lock().ok()?;
        let AuthorOutput::Published(source, version) = candidate.frozen.as_ref()? else {
            return None;
        };
        (run.uuid.as_ref() == Some(&source.run_uuid) && matches_locator(run, &source.locator))
            .then(|| (source.clone(), *version))
    }

    /// An unpublished, draftless row retains its begin source and revision. A verified
    /// absence instead belongs to the publication receipt, one revision later.
    pub(super) fn delivery_failure(
        &self,
        run: &RunState,
        row: &DeliveryRecord,
    ) -> Option<DeliveryFailure> {
        let binding = self.delivery.as_ref()?;
        if row.task != binding.task
            || row.draft.is_some()
            || run.uuid.as_ref() != Some(&row.source.run_uuid)
            || !matches_locator(run, &row.source.locator)
        {
            return None;
        }
        let candidate = binding.candidate.lock().ok()?;
        match candidate.frozen.as_ref()? {
            AuthorOutput::Rejected(reason) if candidate.revision == row.revision => {
                Some(reason.clone())
            }
            AuthorOutput::Published(source, revision)
                if row.has_missing_result()
                    && *source == row.source
                    && *revision == row.revision =>
            {
                Some(DeliveryFailure::MissingResult)
            }
            _ => None,
        }
    }

    /// Manual UserMessage preparation never grants authority on its own. Only an
    /// explicit follow-up binding may produce a handle, for exactly this attempt.
    pub(super) fn direct_follow_up_handle(
        &self,
        context: &PromptRuntimeContext,
        prompt_id: Option<&str>,
    ) -> Result<Option<DeliveryHandle>> {
        let Some(binding) = self.delivery.as_ref().filter(|b| b.follow_up.is_some()) else {
            return Ok(None);
        };
        let locator = attempt_locator(context, &binding.task.owner.task_uuid);
        ensure!(
            locator == binding.initial_locator
                && prompt_id
                    == binding
                        .follow_up
                        .as_ref()
                        .map(|owner| owner.turn_id.as_str()),
            StoreError::InvalidSource
        );
        let handle = binding
            .handle(&locator, context, true)?
            .ok_or(StoreError::InvalidSource)?;
        Ok(Some(handle))
    }

    /// Send the claimed manual turn and freeze its files before queue processing.
    /// The caller still emits the queue-aware AcpTurnFinished on this App's clone.
    pub fn run_admitted_acp_prompt(
        &self,
        mut prompt: crate::provider::PromptBundle,
        owner: AcpLifecycleOwner,
        send: impl FnOnce(
            &crate::provider::PromptBundle,
            AcpLifecycleOwner,
        ) -> Result<crate::acp::client::AcpPromptRun>,
    ) -> Result<crate::acp::client::AcpPromptRun> {
        match (&prompt.delivery, &self.delivery) {
            (Some(handle), Some(binding)) => ensure!(
                Arc::ptr_eq(&handle.binding, binding)
                    && binding.follow_up.as_ref() == Some(&owner)
                    && prompt.prompt_id.as_ref() == Some(&owner.turn_id)
                    && prompt.visibility == PromptVisibility::Visible
                    && prompt.runtime_control_intent
                        == crate::provider::RuntimeControlIntent::ManualFollowUp,
                StoreError::InvalidSource
            ),
            (None, binding) if binding.as_ref().is_none_or(|b| b.follow_up.is_none()) => {}
            _ => return Err(StoreError::InvalidSource.into()),
        }
        let result = send(&prompt, owner);
        if let Some(handle) = &mut prompt.delivery {
            let success = result.as_ref().is_ok_and(|run| {
                run.turn_outcome == AcpTurnOutcome::Completed && run.terminal_failure.is_none()
            });
            handle.provider_finished(success);
            // The desktop emits its queue event on a different App clone. Finish
            // this admitted reply here, without emitting a second lifecycle event.
            if success && let Err(error) = handle.binding.settle_follow_up() {
                report_delivery_error("follow_up", &error);
            }
        }
        result
    }

    /// Direct publishes at the queue-aware finish of its own business turn.
    pub(crate) fn settle_direct_delivery(&self, event: &RuntimeLifecycleEvent) {
        let Some(binding) = &self.delivery else {
            return;
        };
        if binding.mode != ConversationRunMode::Direct || binding.follow_up.is_some() {
            return;
        }
        // Identity precedes outcome: only the event of the frozen author's attempt
        // may consume the candidate.
        let frozen = binding.candidate.lock().ok().and_then(|mut candidate| {
            candidate.take_author(|source| {
                direct_event_matches(&source.locator, &source.prompt_id, event)
            })
        });
        let Some(frozen) = frozen else {
            return;
        };
        if matches!(event, RuntimeLifecycleEvent::AcpTurnFinished {
            outcome: AcpTurnOutcome::Completed, batch_progress, ..
        } if !batch_progress.continues)
            && let Err(error) = binding.settle(frozen, Some(event))
        {
            report_delivery_error("publish", &error);
        }
    }

    /// Only a visible business turn may author a delivery. A separately scheduled
    /// hidden control can attest only the candidate already frozen by its attempt.
    /// Its actual turn ID is not known until ACP admission.
    pub(crate) fn delivery_handle(
        &self,
        context: &PromptRuntimeContext,
        node: &DeliveryNode<'_>,
        visibility: PromptVisibility,
        mode: UserPromptRenderMode,
    ) -> Result<Option<DeliveryHandle>> {
        let Some(binding) = &self.delivery else {
            return Ok(None);
        };
        // A child Run may share the Task, but must not inherit its parent's UUIDs.
        if context.project_id != binding.paths.project_id
            || context.task_id != binding.initial_locator.task_id
            || context.run_id != binding.initial_locator.run_id
            || context.runtime_node_id.is_some()
            || context.runtime_attempt_id.is_some()
            || binding.follow_up.is_some()
        {
            return Ok(None);
        }
        let locator = attempt_locator(context, &binding.task.owner.task_uuid);
        if visibility == PromptVisibility::Hidden {
            if !binding.accepts_control(mode)
                || context.attempt_dir != binding.attempt_dir(&locator)
            {
                return Ok(None);
            }
            let revision = binding
                .candidate
                .lock()
                .ok()
                .and_then(|candidate| candidate.frozen_revision(&locator));
            return Ok(revision.map(|revision| DeliveryHandle {
                binding: Arc::clone(binding),
                locator,
                access: DeliveryAccess::Control { revision },
                owner: None,
            }));
        }
        // A Workflow successor can start its own business turn in a reused session.
        // A user message needs both this pause's locator and (at admission) its exact prompt.
        let resume = mode == UserPromptRenderMode::UserMessage;
        if resume {
            let candidate = binding
                .candidate
                .lock()
                .map_err(|_| StoreError::Unavailable)?;
            if candidate
                .resume
                .as_ref()
                .is_none_or(|turn| turn.locator != locator)
            {
                return Ok(None);
            }
        } else if mode != UserPromptRenderMode::RequirementTask
            && !(mode == UserPromptRenderMode::WorkflowResume
                && binding.mode == ConversationRunMode::Workflow)
        {
            return Ok(None);
        }
        let author = match binding.mode {
            ConversationRunMode::Direct if node.direct_first_turn || resume => true,
            ConversationRunMode::Workflow => {
                let Some(NodeDsl::Worker(_)) = node.workflow.get_node(&locator.node_id) else {
                    return Ok(None);
                };
                final_worker(node.workflow, &locator.node_id)
            }
            _ => return Ok(None),
        };
        binding.handle(&locator, context, author)
    }

    /// Called after a control decision left a bound Workflow run
    /// `Completed + Success`, with no runtime state lock or dispatch lock held.
    pub(crate) fn publish_delivery(&self, run: &RunState) {
        let Some(binding) = &self.delivery else {
            return;
        };
        if binding.mode == ConversationRunMode::Direct
            || binding.follow_up.is_some()
            || run.status != RunStatus::Completed
            || run.outcome != Some(RunOutcome::Success)
        {
            return;
        }
        // Only the author's own successful Run and terminal attempt may consume
        // the candidate and its control. An unrelated completion leaves both intact.
        let taken = binding.candidate.lock().ok().and_then(|mut candidate| {
            let frozen = candidate.take_author(|source| {
                source.locator.project_id == self.paths.project_id
                    && run.uuid.as_ref() == Some(&source.run_uuid)
                    && matches_locator(run, &source.locator)
            })?;
            Some((frozen, candidate.control.take()))
        });
        if let Some((frozen, control)) = taken
            && let Err(error) = binding.publish(frozen, control)
        {
            report_delivery_error("publish", &error);
        }
    }
}

// Reads the Run named by the locator. Unlike run_status this path may not
// reconcile or write executions.
fn current_run(
    paths: &GoldBandPaths,
    locator: &PromptFileAttemptLocator,
    task: &DeliveryTask,
) -> Result<RunState> {
    let state: TaskState =
        read_json(&paths.task_file(&locator.task_id)).map_err(|_| StoreError::InvalidSource)?;
    validate_task_state(&state).map_err(|_| StoreError::InvalidSource)?;
    let run: RunState = read_json(&paths.run_file(&locator.task_id, &locator.run_id))
        .map_err(|_| StoreError::InvalidSource)?;
    validate_run_state(&run).map_err(|_| StoreError::InvalidSource)?;
    ensure!(
        state.id == locator.task_id
            && state.uuid == locator.task_uuid
            && run.uuid.as_ref() == Some(&task.owner.run_uuid)
            && run.task_id == locator.task_id
            && run.id == locator.run_id
            && run.task_uuid == locator.task_uuid,
        StoreError::InvalidSource
    );
    Ok(run)
}

// A dynamic-graph leaf is addressed by the Run's cursor plus its outer node.
fn matches_locator(run: &RunState, l: &PromptFileAttemptLocator) -> bool {
    run.task_id == l.task_id
        && run.id == l.run_id
        && run.task_uuid == l.task_uuid
        && run.execution.remote_managed == Some(true)
        && !run.is_sealed()
        && run.execution.locator == run.current_execution_locator()
        && run.current_round.as_ref() == Some(&l.round_id)
        && run.current_node.as_ref() == Some(l.outer_node_id.as_ref().unwrap_or(&l.node_id))
        && run.current_attempt.as_ref()
            == Some(l.outer_attempt_id.as_ref().unwrap_or(&l.attempt_id))
}

// A completed Workflow can only be followed up at its actual terminal Worker.
// Validate outside the delivery writer, both at admission and before publication.
fn check_final_worker(paths: &GoldBandPaths, l: &PromptFileAttemptLocator) -> Result<()> {
    let workflow =
        validate_workflow_snapshot(load_workflow_projection(paths, &l.task_id, &l.run_id)?)?;
    let node = read_json(&paths.node_file(
        &l.task_id,
        &l.run_id,
        &l.round_id,
        &l.node_id,
        &l.attempt_id,
    ))
    .map_err(|_| StoreError::InvalidSource)?;
    ensure!(
        successful_final_worker(l, &workflow, &node),
        StoreError::InvalidSource
    );
    Ok(())
}

impl Binding {
    /// Only the exact active attempt may see the task workspace or author a draft.
    fn handle(
        self: &Arc<Self>,
        locator: &PromptFileAttemptLocator,
        context: &PromptRuntimeContext,
        author: bool,
    ) -> Result<Option<DeliveryHandle>> {
        let run = current_run(&self.paths, locator, &self.task)?;
        Ok((context.attempt_dir == self.attempt_dir(locator)
            && matches_locator(&run, locator)
            && if self.follow_up.is_some() {
                run.status == RunStatus::Completed && run.outcome == Some(RunOutcome::Success)
            } else {
                run.status == RunStatus::Running
            })
        .then(|| DeliveryHandle {
            binding: Arc::clone(self),
            locator: locator.clone(),
            owner: self.follow_up.clone(),
            access: if author {
                DeliveryAccess::Author {
                    slot: Arc::new(Mutex::new(None)),
                }
            } else {
                DeliveryAccess::SharedFiles
            },
        }))
    }

    fn attempt_dir(&self, l: &PromptFileAttemptLocator) -> Utf8PathBuf {
        match (l.outer_node_id.as_deref(), l.outer_attempt_id.as_deref()) {
            (Some(outer_node_id), Some(outer_attempt_id)) => self.paths.dynamic_node_attempt_dir(
                &l.task_id,
                &l.run_id,
                &l.round_id,
                outer_node_id,
                outer_attempt_id,
                &l.node_id,
                &l.attempt_id,
            ),
            _ => self.paths.attempt_dir(
                &l.task_id,
                &l.run_id,
                &l.round_id,
                &l.node_id,
                &l.attempt_id,
            ),
        }
    }

    fn owned_run(&self, locator: &PromptFileAttemptLocator) -> Result<RunState> {
        let run = current_run(&self.paths, locator, &self.task)?;
        ensure!(
            (self.current_claim)(&run).as_ref() == Some(&self.task),
            StoreError::InvalidClaim
        );
        Ok(run)
    }

    fn call<'a>(
        &'a self,
        run: &'a RunState,
        locator: &'a PromptFileAttemptLocator,
        prompt: &'a AcpPromptRetryState,
    ) -> DeliveryInvocation<'a> {
        DeliveryInvocation {
            // An admitted reply is a single-Agent turn, never a new graph dispatch.
            mode: if self.follow_up.is_some() {
                ConversationRunMode::Direct
            } else {
                self.mode
            },
            locator,
            run,
            prompt,
        }
    }

    /// Publication checks the latest plan. Edits after dispatch can change the
    /// final Worker without revoking the current attempt's Author handle.
    fn workflow(&self, l: &PromptFileAttemptLocator) -> Result<ValidatedWorkflow> {
        Ok(validate_workflow_snapshot(load_workflow_projection(
            &self.paths,
            &l.task_id,
            &l.run_id,
        )?)?)
    }

    fn source(
        &self,
        run: &RunState,
        l: &PromptFileAttemptLocator,
        prompt: &AcpPromptRetryState,
        turn: DirectDeliveryTurn,
    ) -> Result<DeliverySource> {
        let call = self.call(run, l, prompt);
        let source = match call.mode {
            ConversationRunMode::Direct => DeliverySource::direct(&call, turn),
            ConversationRunMode::Workflow => DeliverySource::dispatched_workflow(&call),
            // No binding exists for AUTO: bind_delivery refuses it.
            ConversationRunMode::Auto => None,
        };
        Ok(source.ok_or(StoreError::InvalidSource)?)
    }

    fn accepts_control(&self, mode: UserPromptRenderMode) -> bool {
        self.mode == ConversationRunMode::Workflow
            && matches!(
                mode,
                UserPromptRenderMode::RuntimeFinalize | UserPromptRenderMode::RuntimeRepair
            )
    }

    fn settle_follow_up(&self) -> Result<()> {
        let owner = self.follow_up.as_ref().ok_or(StoreError::InvalidSource)?;
        let frozen = self
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .take_author(|source| {
                source.locator == self.initial_locator && source.prompt_id == owner.turn_id
            });
        if let Some(frozen) = frozen {
            if self.mode == ConversationRunMode::Workflow {
                check_final_worker(&self.paths, &self.initial_locator)?;
            }
            self.settle(frozen, None)?;
        }
        Ok(())
    }

    fn settle(&self, frozen: FrozenDelivery, event: Option<&RuntimeLifecycleEvent>) -> Result<()> {
        let business = frozen.source().clone();
        let locator = &business.locator;
        let attempt_dir = self.attempt_dir(locator);
        // SQLite writer → queue → session. Never delay turn admission behind a
        // busy DB. Re-read every live fact after obtaining the write reservation.
        let revision = self.store.with_publication(frozen, |pending| {
            with_prompt_queue_snapshot(&attempt_dir, |queue| {
                if !queue.items.is_empty() {
                    return Ok(None);
                }
                with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
                    ensure_no_pending(&attempt_dir)?;
                    let run = self.owned_run(locator)?;
                    let completion = match (&self.follow_up, event) {
                        (Some(owner), None) => DeliveryCompletion::FollowUp { owner, queue },
                        (None, Some(event)) => DeliveryCompletion::Direct { event, queue },
                        _ => return Err(StoreError::InvalidSource.into()),
                    };
                    let finish = DeliveryFinish {
                        current: self.call(&run, locator, &prompt),
                        lifecycle: &header,
                        pending_interaction: None,
                        completion,
                    };
                    Ok(Some(pending.commit_direct(&finish)?))
                })
            })
        })?;
        if let Some(revision) = revision {
            self.published(business, revision);
        }
        Ok(())
    }

    fn published(&self, source: DeliverySource, revision: u64) {
        // The writer is released before taking the candidate lock. A newer
        // invocation may have won in between; never replace its candidate.
        if let Ok(mut candidate) = self.candidate.lock()
            && candidate.revision.checked_add(1) == Some(revision)
        {
            // Do not advance the begin watermark: the old binding cannot retry
            // against a publication that needs a newly admitted business turn.
            candidate.frozen = Some(AuthorOutput::Published(source, revision));
        }
    }

    /// Re-read every completion fact. Workflow validation inspects whole
    /// structures, so it stays outside the SQLite reservation.
    fn publish(&self, frozen: FrozenDelivery, control: Option<ControlTurn>) -> Result<()> {
        let business = frozen.source().clone();
        let locator = &business.locator;
        let end = match self.mode {
            // Direct settles per turn; AUTO has no binding.
            ConversationRunMode::Direct | ConversationRunMode::Auto => {
                return Err(StoreError::InvalidSource.into());
            }
            ConversationRunMode::Workflow => {
                let workflow = self.workflow(locator)?;
                let node = read_json(&self.paths.node_file(
                    &locator.task_id,
                    &locator.run_id,
                    &locator.round_id,
                    &locator.node_id,
                    &locator.attempt_id,
                ))
                .map_err(|_| StoreError::InvalidSource)?;
                business.verify_run_end(DeliveryCompletion::Workflow {
                    workflow: &workflow,
                    node: &node,
                })
            }
        }
        .ok_or(StoreError::InvalidSource)?;
        let proof = control.as_ref().map(|control| DeliveryControl {
            business: &business,
            mode: control.mode,
            prompt_id: &control.prompt_id,
        });
        let attempt_dir = self.attempt_dir(locator);
        // SQLite writer → session. Both waits precede the live checks.
        let revision = self.store.with_publication(frozen, |pending| {
            with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
                ensure_no_pending(&attempt_dir)?;
                let run = self.owned_run(locator)?;
                Ok(pending.commit_run_end(
                    end,
                    &self.call(&run, locator, &prompt),
                    &header,
                    None,
                    proof.as_ref(),
                )?)
            })
        })?;
        self.published(business, revision);
        Ok(())
    }
}

/// A Workflow can also use a RawAgent worker. ACP ownership follows the actual
/// turn mode, not the mode of the conversation containing it.
pub(super) fn resume_intent(
    mode: crate::domain::TurnControlMode,
) -> crate::provider::RuntimeControlIntent {
    use crate::{domain::TurnControlMode, provider::RuntimeControlIntent};
    match mode {
        TurnControlMode::RuntimeControlled => RuntimeControlIntent::Resume,
        TurnControlMode::NonRuntimeControlled => RuntimeControlIntent::ManualFollowUp,
    }
}

impl DeliveryHandle {
    /// Only an admitted visible business turn passes a capability on to the ACP send.
    /// A hidden control records the claimed ID, not the scheduler's logical ID.
    pub(crate) fn admitted(
        &self,
        req: &WorkerInvocation,
        visibility: PromptVisibility,
        owner: &AcpLifecycleOwner,
    ) -> Option<Self> {
        if req.attempt_dir != self.binding.attempt_dir(&self.locator)
            || self.locator
                != attempt_locator(&req.runtime_context, &self.binding.task.owner.task_uuid)
            || (visibility == PromptVisibility::Hidden
                && !self.binding.accepts_control(req.user_prompt_render_mode))
        {
            return None;
        }
        match (&self.access, visibility) {
            (
                DeliveryAccess::Author { .. } | DeliveryAccess::SharedFiles,
                PromptVisibility::Visible,
            ) => {
                let mut handle = self.clone();
                if req.user_prompt_render_mode == UserPromptRenderMode::UserMessage {
                    let candidate = self.binding.candidate.lock().ok()?;
                    let resume = candidate.resume.as_ref()?;
                    if req.runtime_control_intent != resume_intent(req.turn_control_mode)
                        || resume.locator != self.locator
                        || req.resume_prompt_id.as_ref() != Some(&resume.prompt_id)
                        || owner.turn_id != resume.prompt_id
                    {
                        return None;
                    }
                    handle.owner = Some(owner.clone());
                }
                Some(handle)
            }
            (DeliveryAccess::Control { revision }, PromptVisibility::Hidden) => {
                let mut candidate = self.binding.candidate.lock().ok()?;
                if candidate.frozen_revision(&self.locator) == Some(*revision) {
                    candidate.control = Some(ControlTurn {
                        mode: req.user_prompt_render_mode,
                        prompt_id: owner.turn_id.clone(),
                    });
                }
                None
            }
            _ => None,
        }
    }

    /// Recheck the actual ACP operation and Run ownership after any writer or
    /// directory wait. Hold session admission only for the final commit.
    fn with_admitted_send<T>(
        &self,
        attempt_dir: &Utf8Path,
        prompt: &AcpPromptRetryState,
        run: &RunState,
        commit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        with_prompt_snapshot(&snapshot(attempt_dir), |current, header| {
            ensure!(
                current == *prompt
                    && header.turn_id.as_ref() == Some(&prompt.prompt_id)
                    && header.prompt_event_id == prompt.prompt_event_id
                    && header.live_turn_activity == AcpLiveTurnActivity::Running,
                StoreError::InvalidSource
            );
            if let Some(owner) = &self.owner {
                check_acp_owner(owner, &header, AcpLiveTurnActivity::Running)?;
            }
            let live = self.binding.owned_run(&self.locator)?;
            ensure!(
                matches_locator(&live, &self.locator)
                    && live.status == run.status
                    && live.outcome == run.outcome
                    && live.execution.phase == run.execution.phase,
                StoreError::InvalidSource
            );
            commit()
        })
    }

    /// Contributors get the shared files only. A fresh result directory belongs
    /// exclusively to this send of the author, including on retries.
    pub(crate) fn prepare(
        &self,
        attempt_dir: &Utf8Path,
        prompt: &AcpPromptRetryState,
        language: DesktopLanguage,
    ) -> Result<Option<PromptHiddenSection>> {
        let binding = &self.binding;
        let locator = &self.locator;
        ensure!(
            attempt_dir == binding.attempt_dir(locator),
            StoreError::InvalidSource
        );
        let turn = if let Some(owner) = &self.owner {
            ensure!(prompt.prompt_id == owner.turn_id, StoreError::InvalidSource);
            DirectDeliveryTurn::ContinueRemoteWork
        } else {
            if binding.mode == ConversationRunMode::Direct {
                ensure!(
                    prompt.prompt_id == INITIAL_DIRECT_TURN_ID,
                    StoreError::InvalidSource
                );
            }
            DirectDeliveryTurn::Initial
        };
        let run = binding.owned_run(locator)?;
        let source = binding.source(&run, locator, prompt, turn)?;
        let slot = match &self.access {
            DeliveryAccess::SharedFiles => {
                let shared = binding
                    .shared_files
                    .as_ref()
                    .ok_or(StoreError::InvalidSource)?;
                let section = shared.system_section(language, binding.inputs_dir.as_deref())?;
                return self.with_admitted_send(attempt_dir, prompt, &run, || Ok(Some(section)));
            }
            DeliveryAccess::Control { .. } => return Err(StoreError::InvalidSource.into()),
            DeliveryAccess::Author { slot } => slot,
        };
        // Serialize begins against the latest revision. Only a valid publication
        // replaces a saved draft; release the earlier in-flight candidate outside the lock.
        let (turn, retired) = {
            let mut candidate = binding
                .candidate
                .lock()
                .map_err(|_| StoreError::Unavailable)?;
            let turn = binding.store.begin_checked(
                &binding.task,
                binding.output_schema.as_deref(),
                source,
                candidate.revision,
                |pending| {
                    // Writer → session.
                    self.with_admitted_send(attempt_dir, prompt, &run, || Ok(pending.commit()?))
                },
            )?;
            candidate.revision = turn.revision();
            candidate.control = None;
            (turn, candidate.frozen.take())
        };
        drop(retired);
        // The prompt offers, and the freeze check enforces, what this node allows.
        let mut turn = turn.with_rules(binding.rules);
        if let Some(shared) = &binding.shared_files {
            turn = turn.with_shared_files(Arc::clone(shared))?;
        }
        let section = turn.system_section(language, binding.inputs_dir.as_deref())?;
        let previous = slot
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .replace(turn);
        drop(previous);
        Ok(Some(section))
    }

    /// Take the actual business turn before projection can run a hidden prompt.
    /// Release the call-local mutex before discarding files or freezing attachments.
    pub(crate) fn provider_finished(&mut self, success: bool) {
        let DeliveryAccess::Author { slot } = &self.access else {
            return;
        };
        let Some(turn) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        if success {
            match self.freeze(turn) {
                Ok(revision) => self.access = DeliveryAccess::Control { revision },
                Err(error) => report_delivery_error("freeze", &error),
            }
        } else if let Err(error) = self.binding.store.observe_changes(&turn) {
            report_delivery_error("observe_changes", &error.into());
        }
    }

    fn freeze(&self, turn: DeliveryTurn) -> Result<u64> {
        let binding = &self.binding;
        let revision = turn.revision();
        let attempt_dir = binding.attempt_dir(&self.locator);
        let (prompt, header) = with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
            Ok((prompt, header))
        })?;
        if let Some(owner) = &self.owner {
            check_acp_owner(owner, &header, AcpLiveTurnActivity::Idle)?;
        }
        ensure_no_pending(&attempt_dir)?;
        let run = binding.owned_run(&self.locator)?;
        // No admission, queue or candidate lock across attachment validation/copy.
        let frozen = binding.store.freeze(
            turn,
            &binding.call(&run, &self.locator, &prompt),
            &header,
            None,
        );
        let mut candidate = binding
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?;
        ensure!(candidate.revision == revision, StoreError::Conflict);
        match frozen {
            Ok(frozen) => {
                candidate.frozen = Some(AuthorOutput::Frozen(frozen));
                Ok(revision)
            }
            Err(error) => {
                candidate.frozen =
                    Some(AuthorOutput::Rejected(DeliveryFailure::from_freeze(&error)));
                Err(error.into())
            }
        }
    }
}

// Only the live request signals in this attempt matter. Fail closed for an
// unreadable directory or an unconsumed signal; never open the timeline or payloads.
fn ensure_no_pending(dir: &Utf8Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if is_pending_permission_file_name(&name) || is_pending_elicitation_file_name(&name) {
            return Err(StoreError::InvalidSource.into());
        }
    }
    Ok(())
}
