//! Execution-scoped local delivery for the visible business turn that carries the
//! remote task's deliverable. The provider owns the mutable turn; only the frozen
//! candidate crosses the boundary between a provider return and the authoritative
//! completion fact of the Run.
use std::sync::{Arc, Mutex};

mod auto;
mod materials;
use crate::multica_delivery::local::FrozenMaterials;
use auto::{AutoAuthor, BranchOffer};
pub(super) use auto::{AutoJob, AutoMaterials};
use materials::{MaterialCall, Staged};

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
        prompt_queue::with_prompt_queue_snapshot,
    },
    config::{ConversationRunMode, DesktopLanguage},
    domain::{RunOutcome, RunStatus},
    dsl::{ValidatedWorkflow, validate_workflow_snapshot},
    dynamic::{DynamicGraphState, DynamicNodeState},
    dynamic_store::load_dynamic_graph,
    execution_plan::load_workflow_projection,
    multica_delivery::{
        local::{
            AutoBranch, DeliveryCompletion, DeliveryControl, DeliveryFinish, DeliveryInvocation,
            DeliverySource, DeliveryStore, DeliveryTask, DeliveryTurn, DeliveryVersion,
            DirectDeliveryTurn, FrozenDelivery, StoreError, direct_event_matches, outer_candidate,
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
    current_claim: Box<dyn Fn(&RunState) -> Option<DeliveryTask> + Send + Sync>,
    store: DeliveryStore,
    candidate: Mutex<Candidate>,
    // The one immediately preceding Staged call is not a draft revision.
    staged: Mutex<Option<Arc<Staged>>>,
}

struct Candidate {
    version: DeliveryVersion,
    frozen: Option<AuthorOutput>,
    control: Option<ControlTurn>,
}

// Keep the exact return of this binding's publication, not a later version
// observed by reading the task after the foreground driver returns.
enum AuthorOutput {
    Frozen(FrozenDelivery),
    Published(DeliverySource, DeliveryVersion),
}

impl Candidate {
    fn frozen_revision(&self, locator: &PromptFileAttemptLocator) -> Option<u64> {
        let AuthorOutput::Frozen(frozen) = self.frozen.as_ref()? else {
            return None;
        };
        (&frozen.source().locator == locator).then_some(self.version.revision)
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
}

#[derive(Clone)]
enum DeliveryAccess {
    Author {
        slot: Arc<Mutex<Option<DeliveryTurn>>>,
        materials: Vec<Arc<FrozenMaterials>>,
        auto: Option<AutoAuthor>,
    },
    Materials {
        slot: Arc<Mutex<Option<MaterialCall>>>,
        branch: Option<Arc<BranchOffer>>,
    },
    MaterialControl(Arc<BranchOffer>),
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

/// What the caller assembling a provider call knows about the node it runs for.
pub(crate) enum DeliveryNode<'a> {
    /// A static node of the Run's own workflow. `direct_first_turn` is the caller's
    /// decision that this is the first business turn of a Direct conversation.
    Static {
        workflow: &'a ValidatedWorkflow,
        round: &'a crate::runtime::RoundState,
        profile_content: Option<&'a str>,
        direct_first_turn: bool,
    },
    /// A leaf of the Run's top-level dynamic graph.
    Dynamic {
        graph: &'a DynamicGraphState,
        node: &'a DynamicNodeState,
        profile_content: Option<&'a str>,
        job: &'a mut AutoJob,
    },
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
        expected: DeliveryVersion,
        current_claim: impl Fn(&RunState) -> Option<DeliveryTask> + Send + Sync + 'static,
    ) -> Result<Self> {
        self.bind_delivery(run, task, output_schema, expected, current_claim, None)
    }

    /// Backend-only intent. Bind *after* ACP execution admission, on an ordinary
    /// turn clone. This does not resume the Run or grant authority to later turns.
    pub fn with_direct_follow_up_delivery(
        self,
        run: &RunState,
        owner: AcpLifecycleOwner,
        task: DeliveryTask,
        output_schema: Option<Vec<u8>>,
        expected: DeliveryVersion,
        current_claim: impl Fn(&RunState) -> Option<DeliveryTask> + Send + Sync + 'static,
    ) -> Result<Self> {
        self.bind_delivery(
            run,
            task,
            output_schema,
            expected,
            current_claim,
            Some(owner),
        )
    }

    fn bind_delivery(
        mut self,
        run: &RunState,
        task: DeliveryTask,
        output_schema: Option<Vec<u8>>,
        expected: DeliveryVersion,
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
        let mode = [
            ConversationRunMode::Direct,
            ConversationRunMode::Workflow,
            ConversationRunMode::Auto,
        ]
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
                mode == ConversationRunMode::Direct
                    && current.status == RunStatus::Completed
                    && current.outcome == Some(RunOutcome::Success)
                    && current.execution.phase == RuntimeExecutionPhase::Terminal
                    && !owner.turn_id.trim().is_empty()
                    && owner.turn_id != INITIAL_DIRECT_TURN_ID
                    && !owner.operation_id.trim().is_empty(),
                StoreError::InvalidSource
            );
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
        self.delivery = Some(Arc::new(Binding {
            paths: self.paths.clone(),
            initial_locator: locator,
            follow_up,
            mode,
            task,
            output_schema,
            current_claim: Box::new(live_claim),
            store: DeliveryStore::open(&self.paths)?,
            staged: Mutex::new(None),
            candidate: Mutex::new(Candidate {
                version: expected,
                frozen: None,
                control: None,
            }),
        }));
        Ok(self)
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
    pub(super) fn published_delivery(
        &self,
        run: &RunState,
    ) -> Option<(DeliverySource, DeliveryVersion)> {
        let binding = self.delivery.as_ref()?;
        let candidate = binding.candidate.lock().ok()?;
        let AuthorOutput::Published(source, version) = candidate.frozen.as_ref()? else {
            return None;
        };
        (run.uuid.as_ref() == Some(&source.run_uuid) && matches_locator(run, &source.locator))
            .then(|| (source.clone(), *version))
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
            .handle(&locator, context)?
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
            handle.provider_finished(result.as_ref().is_ok_and(|run| {
                run.turn_outcome == AcpTurnOutcome::Completed && run.terminal_failure.is_none()
            }));
        }
        result
    }

    /// Direct publishes at the queue-aware finish of its own business turn.
    pub(crate) fn settle_direct_delivery(&self, event: &RuntimeLifecycleEvent) {
        let Some(binding) = &self.delivery else {
            return;
        };
        if binding.mode != ConversationRunMode::Direct {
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
        if let Err(error) = binding.settle(frozen, event) {
            report_delivery_error("publish", &error);
        }
    }

    /// Only a visible business turn may author a delivery. A separately scheduled
    /// hidden control can attest only the candidate already frozen by its attempt.
    /// Its actual turn ID is not known until ACP admission.
    pub(crate) fn delivery_handle(
        &self,
        context: &PromptRuntimeContext,
        node: DeliveryNode<'_>,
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
            if let DeliveryNode::Dynamic { job, .. } = &node
                && let Some(branch) = job.control(&locator)
            {
                return Ok(Some(DeliveryHandle {
                    binding: Arc::clone(binding),
                    locator,
                    access: DeliveryAccess::MaterialControl(branch),
                }));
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
            }));
        }
        // A Workflow/AUTO successor can start its own business turn in a reused session.
        if mode != UserPromptRenderMode::RequirementTask
            && !(mode == UserPromptRenderMode::WorkflowResume
                && matches!(
                    binding.mode,
                    ConversationRunMode::Workflow | ConversationRunMode::Auto
                ))
        {
            return Ok(None);
        }
        let owns_deliverable = match (node, binding.mode) {
            (
                DeliveryNode::Static {
                    direct_first_turn, ..
                },
                ConversationRunMode::Direct,
            ) => direct_first_turn,
            (
                DeliveryNode::Static {
                    workflow,
                    round,
                    profile_content,
                    ..
                },
                ConversationRunMode::Workflow,
            ) => {
                return binding.workflow_handle(
                    &locator,
                    context,
                    workflow,
                    round,
                    profile_content,
                );
            }
            (
                DeliveryNode::Dynamic {
                    graph,
                    node,
                    profile_content,
                    job,
                },
                ConversationRunMode::Auto,
            ) => {
                return job.handle(binding, &locator, context, graph, node, profile_content);
            }
            _ => false,
        };
        if !owns_deliverable {
            return Ok(None);
        }
        binding.handle(&locator, context)
    }

    /// Called after a control decision left a bound Workflow/AUTO run
    /// `Completed + Success`, with no runtime state lock or dispatch lock held.
    pub(crate) fn publish_delivery(&self, run: &RunState) {
        let Some(binding) = &self.delivery else {
            return;
        };
        if binding.mode == ConversationRunMode::Direct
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

impl Binding {
    #[cfg(test)]
    pub(super) fn fail_next_materials_dir(&self) {
        self.store.fail_next_materials_dir();
    }

    /// Offer the deliverable to one provider call. The caller has already decided
    /// that this node can carry the deliverable; the handle exists only while the
    /// durable Run cursor is exactly this attempt.
    fn handle(
        self: &Arc<Self>,
        locator: &PromptFileAttemptLocator,
        context: &PromptRuntimeContext,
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
            access: DeliveryAccess::Author {
                slot: Arc::new(Mutex::new(None)),
                materials: Vec::new(),
                auto: None,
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
            mode: self.mode,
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

    fn graph(&self, l: &PromptFileAttemptLocator) -> Result<DynamicGraphState> {
        let (Some(outer_node_id), Some(outer_attempt_id)) =
            (l.outer_node_id.as_deref(), l.outer_attempt_id.as_deref())
        else {
            return Err(StoreError::InvalidSource.into());
        };
        Ok(load_dynamic_graph(
            &self.paths.dynamic_graph_file(
                &l.task_id,
                &l.run_id,
                &l.round_id,
                outer_node_id,
                outer_attempt_id,
            ),
            &self.paths.repo_root,
        )?)
    }

    fn source(
        &self,
        run: &RunState,
        l: &PromptFileAttemptLocator,
        prompt: &AcpPromptRetryState,
        access: &DeliveryAccess,
    ) -> Result<(DeliverySource, Vec<Arc<FrozenMaterials>>)> {
        let call = self.call(run, l, prompt);
        let source = match self.mode {
            ConversationRunMode::Direct => DeliverySource::direct(
                &call,
                if self.follow_up.is_some() {
                    DirectDeliveryTurn::ContinueRemoteWork
                } else {
                    DirectDeliveryTurn::Initial
                },
            ),
            ConversationRunMode::Workflow => DeliverySource::dispatched_workflow(&call),
            ConversationRunMode::Auto => {
                let graph = self.graph(l)?;
                match access {
                    DeliveryAccess::Materials {
                        branch: Some(offer),
                        ..
                    } => DeliverySource::auto_materials(&call, &graph, &offer.branch),
                    DeliveryAccess::Author {
                        auto: Some(author), ..
                    } => {
                        return author.source(self, &call, &graph);
                    }
                    _ => None,
                }
            }
        };
        let materials = match access {
            DeliveryAccess::Author { materials, .. } => materials.clone(),
            _ => Vec::new(),
        };
        Ok((source.ok_or(StoreError::InvalidSource)?, materials))
    }

    fn accepts_control(&self, mode: UserPromptRenderMode) -> bool {
        matches!(
            self.mode,
            ConversationRunMode::Workflow | ConversationRunMode::Auto
        ) && matches!(
            mode,
            UserPromptRenderMode::RuntimeFinalize | UserPromptRenderMode::RuntimeRepair
        )
    }

    fn settle(&self, frozen: FrozenDelivery, event: &RuntimeLifecycleEvent) -> Result<()> {
        // A batch that continues consumes this candidate too; do not reinterpret
        // a later ordinary reply as a second opportunity to publish it.
        if !matches!(event, RuntimeLifecycleEvent::AcpTurnFinished {
            outcome: AcpTurnOutcome::Completed, batch_progress, ..
        } if !batch_progress.continues)
        {
            return Ok(());
        }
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
                    if let Some(owner) = &self.follow_up {
                        check_acp_owner(owner, &header, AcpLiveTurnActivity::Idle)?;
                    }
                    let finish = DeliveryFinish {
                        current: self.call(&run, locator, &prompt),
                        lifecycle: &header,
                        pending_interaction: None,
                        completion: DeliveryCompletion::Direct { event, queue },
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
            && candidate.version.revision.checked_add(1) == Some(revision)
        {
            // Do not advance the begin watermark: the old binding cannot retry
            // against a publication that needs a newly admitted business turn.
            candidate.frozen = Some(AuthorOutput::Published(
                source,
                DeliveryVersion::unedited(revision),
            ));
        }
    }

    /// Re-read every completion fact. Graph-level validation inspects whole
    /// structures, so it stays outside the SQLite reservation.
    fn publish(&self, frozen: FrozenDelivery, control: Option<ControlTurn>) -> Result<()> {
        let business = frozen.source().clone();
        let locator = &business.locator;
        let end = match self.mode {
            ConversationRunMode::Direct => return Err(StoreError::InvalidSource.into()),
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
            ConversationRunMode::Auto => {
                business.verify_run_end(DeliveryCompletion::Auto(&self.graph(locator)?))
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

impl DeliveryHandle {
    /// Only an admitted visible author passes a capability on to the ACP send.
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
                DeliveryAccess::Materials {
                    branch: Some(branch),
                    ..
                },
                PromptVisibility::Visible,
            ) => {
                branch.record(owner, false)?;
                Some(self.clone())
            }
            (
                DeliveryAccess::Author { .. } | DeliveryAccess::Materials { .. },
                PromptVisibility::Visible,
            ) => Some(self.clone()),
            (DeliveryAccess::MaterialControl(branch), PromptVisibility::Hidden) => {
                branch.record(owner, true)?;
                None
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
            if let Some(owner) = &self.binding.follow_up {
                check_acp_owner(owner, &header, AcpLiveTurnActivity::Running)?;
            }
            let live = self.binding.owned_run(&self.locator)?;
            let phase_valid = if let DeliveryAccess::Materials {
                branch: Some(offer),
                ..
            } = &self.access
            {
                offer.check_owner(&current, &header, AcpLiveTurnActivity::Running)?;
                AutoBranch::outer_running(run) && AutoBranch::outer_running(&live)
            } else {
                live.execution.phase == run.execution.phase
            };
            ensure!(
                matches_locator(&live, &self.locator)
                    && live.status == run.status
                    && live.outcome == run.outcome
                    && phase_valid,
                StoreError::InvalidSource
            );
            commit()
        })
    }

    /// Called by the actual send of the visible business prompt. Allocates this
    /// attempt's output directory and retires any earlier candidate of the task.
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
        if binding.mode == ConversationRunMode::Direct {
            let turn = binding
                .follow_up
                .as_ref()
                .map_or(INITIAL_DIRECT_TURN_ID, |owner| owner.turn_id.as_str());
            ensure!(prompt.prompt_id == turn, StoreError::InvalidSource);
        }
        let run = binding.owned_run(locator)?;
        let (source, materials) = binding.source(&run, locator, prompt, &self.access)?;
        let slot = match &self.access {
            DeliveryAccess::Materials { slot, branch } => {
                let (mut call, section) = binding
                    .prepare_materials(slot, source, language, branch.as_deref())?
                    .unzip();
                // Even an omitted offer needs admission. Keep the rejected or displaced
                // call outside the closure so directory cleanup runs under neither lock.
                self.with_admitted_send(attempt_dir, prompt, &run, || {
                    if call.is_some() {
                        let mut slot = slot.lock().map_err(|_| StoreError::Unavailable)?;
                        std::mem::swap(&mut *slot, &mut call);
                    }
                    Ok(())
                })?;
                drop(call);
                return Ok(section);
            }
            DeliveryAccess::Control { .. } | DeliveryAccess::MaterialControl(_) => {
                return Err(StoreError::InvalidSource.into());
            }
            DeliveryAccess::Author { slot, .. } => slot,
        };
        // Parallel dynamic candidates share one row. Serialize begin with the
        // candidate it replaces, so each turn observes the latest revision.
        let (turn, retired) = {
            let mut candidate = binding
                .candidate
                .lock()
                .map_err(|_| StoreError::Unavailable)?;
            let turn = binding.store.begin_checked(
                &binding.task,
                binding.output_schema.as_deref(),
                source,
                candidate.version,
                |pending| {
                    // Writer → session, without reloading the dynamic graph.
                    self.with_admitted_send(attempt_dir, prompt, &run, || Ok(pending.commit()?))
                },
            )?;
            candidate.version = DeliveryVersion::unedited(turn.revision());
            candidate.control = None;
            (turn, candidate.frozen.take())
        };
        drop(retired);
        let mut turn = turn;
        for set in materials {
            turn = turn.with_materials(set)?;
        }
        let section = turn.system_section(language)?;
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
        let slot = match &self.access {
            DeliveryAccess::Author { slot, .. } => slot,
            DeliveryAccess::Control { .. } | DeliveryAccess::MaterialControl(_) => return,
            DeliveryAccess::Materials { slot, branch } => {
                let call = slot.lock().ok().and_then(|mut slot| slot.take());
                if success && let Some(call) = call {
                    if let Err(error) = self.binding.freeze_materials(call, branch.as_deref()) {
                        report_delivery_error("materials", &error);
                    } else if let Some(branch) = branch {
                        self.access = DeliveryAccess::MaterialControl(Arc::clone(branch));
                    }
                }
                return;
            }
        };
        let Some(turn) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        if success {
            match self.freeze(turn) {
                Ok(revision) => self.access = DeliveryAccess::Control { revision },
                Err(error) => report_delivery_error("freeze", &error),
            }
        }
    }

    fn freeze(&self, turn: DeliveryTurn) -> Result<u64> {
        let binding = &self.binding;
        let revision = turn.revision();
        let attempt_dir = binding.attempt_dir(&self.locator);
        let (prompt, header) = with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
            Ok((prompt, header))
        })?;
        if let Some(owner) = &binding.follow_up {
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
        )?;
        let mut candidate = binding
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?;
        ensure!(
            candidate.version == DeliveryVersion::unedited(revision),
            StoreError::Conflict
        );
        candidate.frozen = Some(AuthorOutput::Frozen(frozen));
        Ok(revision)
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
