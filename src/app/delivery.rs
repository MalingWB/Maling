//! Execution-scoped local delivery for the visible business turn that carries the
//! remote task's deliverable. The provider owns the mutable turn; only the frozen
//! candidate crosses the boundary between a provider return and the authoritative
//! completion fact of the Run.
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
        events::{AcpAttemptPaths, AcpLifecycleOwner, AcpPromptRetryState, with_prompt_snapshot},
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
            DeliveryCompletion, DeliveryControl, DeliveryFinish, DeliveryInvocation,
            DeliverySource, DeliveryStore, DeliveryTask, DeliveryTurn, DirectDeliveryTurn,
            FrozenDelivery, StoreError, direct_event_matches, final_worker, outer_candidate,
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

/// Background clones retain the binding to suppress legacy output, but only the
/// local Run verified against the claim's UUIDs may author or publish a delivery.
pub(super) struct Binding {
    paths: GoldBandPaths,
    task_id: String,
    run_id: String,
    mode: ConversationRunMode,
    task: DeliveryTask,
    output_schema: Option<Vec<u8>>,
    current_claim: Box<dyn Fn(&RunState) -> Option<DeliveryTask> + Send + Sync>,
    store: DeliveryStore,
    candidate: Mutex<Candidate>,
}

struct Candidate {
    revision: u64,
    frozen: Option<FrozenDelivery>,
    control: Option<ControlTurn>,
}

impl Candidate {
    fn frozen_revision(&self, locator: &PromptFileAttemptLocator) -> Option<u64> {
        (&self.frozen.as_ref()?.source().locator == locator).then_some(self.revision)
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
    Author(Arc<Mutex<Option<DeliveryTurn>>>),
    // A retry may replace a candidate without changing the attempt locator.
    Control { revision: u64 },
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
        direct_first_turn: bool,
    },
    /// A leaf of the Run's top-level dynamic graph.
    Dynamic {
        graph: &'a DynamicGraphState,
        node: &'a DynamicNodeState,
    },
}

fn snapshot(attempt_dir: &Utf8Path) -> Utf8PathBuf {
    AcpAttemptPaths::from_attempt_dir(attempt_dir.to_owned()).snapshot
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
        mut self,
        run: &RunState,
        task: DeliveryTask,
        output_schema: Option<Vec<u8>>,
        expected_revision: u64,
        current_claim: impl Fn(&RunState) -> Option<DeliveryTask> + Send + Sync + 'static,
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
            run.status == RunStatus::Running
                && matches!(
                    run.execution.phase,
                    RuntimeExecutionPhase::PreparingWorkspace | RuntimeExecutionPhase::StartingNode
                )
                && run.execution.locator.as_ref() == Some(&cursor)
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
            current.execution == run.execution && current.status == run.status,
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
            task_id: locator.task_id,
            run_id: locator.run_id,
            mode,
            task,
            output_schema,
            current_claim: Box::new(live_claim),
            store: DeliveryStore::open(&self.paths)?,
            candidate: Mutex::new(Candidate {
                revision: expected_revision,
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
            candidate
                .frozen
                .as_ref()
                .is_some_and(|frozen| {
                    direct_event_matches(&frozen.source().locator, INITIAL_DIRECT_TURN_ID, event)
                })
                .then(|| candidate.frozen.take())
                .flatten()
        });
        let Some(frozen) = frozen else {
            return;
        };
        if let Err(error) = binding.settle(frozen, event) {
            report_delivery_error("publish", &error);
        }
    }

    /// A bound run never carries the legacy completion-output protocol.
    pub(crate) fn has_delivery(&self) -> bool {
        self.delivery.is_some()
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
            || context.task_id != binding.task_id
            || context.run_id != binding.run_id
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
            }));
        }
        // One node owns the deliverable: the Direct first turn, the final Worker
        // of a static workflow, or a leaf that may end the outer node directly.
        let owns_deliverable = match (&node, binding.mode) {
            (
                DeliveryNode::Static {
                    direct_first_turn, ..
                },
                ConversationRunMode::Direct,
            ) => *direct_first_turn,
            (DeliveryNode::Static { workflow, .. }, ConversationRunMode::Workflow) => {
                final_worker(workflow, &locator.node_id)
            }
            (DeliveryNode::Dynamic { graph, node }, ConversationRunMode::Auto) => {
                outer_candidate(&locator, graph, node)
            }
            _ => false,
        };
        // A Workflow/AUTO successor can start its own business turn in a reused session.
        let business_turn = mode == UserPromptRenderMode::RequirementTask
            || (mode == UserPromptRenderMode::WorkflowResume
                && matches!(
                    binding.mode,
                    ConversationRunMode::Workflow | ConversationRunMode::Auto
                ));
        if !business_turn || !owns_deliverable {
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
            let source = candidate.frozen.as_ref()?.source();
            if source.locator.project_id != self.paths.project_id
                || run.uuid.as_ref() != Some(&source.run_uuid)
                || !matches_locator(run, &source.locator)
            {
                return None;
            }
            Some((candidate.frozen.take()?, candidate.control.take()))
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
            && run.status == RunStatus::Running)
            .then(|| DeliveryHandle {
                binding: Arc::clone(self),
                locator: locator.clone(),
                access: DeliveryAccess::Author(Arc::new(Mutex::new(None))),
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
    ) -> Result<DeliverySource> {
        let call = self.call(run, l, prompt);
        let source = match self.mode {
            ConversationRunMode::Direct => {
                DeliverySource::direct(&call, DirectDeliveryTurn::Initial)
            }
            ConversationRunMode::Workflow => DeliverySource::dispatched_workflow(&call),
            ConversationRunMode::Auto => DeliverySource::auto(&call, &self.graph(l)?),
        };
        source.ok_or_else(|| anyhow::Error::from(StoreError::InvalidSource))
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
        let locator = frozen.source().locator.clone();
        let attempt_dir = self.attempt_dir(&locator);
        // SQLite writer → queue → session. Never delay turn admission behind a
        // busy DB. Re-read every live fact after obtaining the write reservation.
        self.store.with_publication(frozen, |pending| {
            with_prompt_queue_snapshot(&attempt_dir, |queue| {
                if !queue.items.is_empty() {
                    return Ok(());
                }
                with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
                    ensure_no_pending(&attempt_dir)?;
                    let run = self.owned_run(&locator)?;
                    let finish = DeliveryFinish {
                        current: self.call(&run, &locator, &prompt),
                        lifecycle: &header,
                        pending_interaction: None,
                        completion: DeliveryCompletion::Direct { event, queue },
                    };
                    pending.commit_direct(&finish)?;
                    Ok(())
                })
            })
        })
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
        self.store.with_publication(frozen, |pending| {
            with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
                ensure_no_pending(&attempt_dir)?;
                let run = self.owned_run(locator)?;
                pending.commit_run_end(
                    end,
                    &self.call(&run, locator, &prompt),
                    &header,
                    None,
                    proof.as_ref(),
                )?;
                Ok(())
            })
        })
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
        match (&self.access, visibility) {
            (DeliveryAccess::Author(_), PromptVisibility::Visible) => Some(self.clone()),
            (DeliveryAccess::Control { revision }, PromptVisibility::Hidden)
                if self.binding.accepts_control(req.user_prompt_render_mode)
                    && req.attempt_dir == self.binding.attempt_dir(&self.locator)
                    && self.locator
                        == attempt_locator(
                            &req.runtime_context,
                            &self.binding.task.owner.task_uuid,
                        ) =>
            {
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

    /// Called by the actual send of the visible business prompt. Allocates this
    /// attempt's output directory and retires any earlier candidate of the task.
    pub(crate) fn prepare(
        &self,
        attempt_dir: &Utf8Path,
        prompt: &AcpPromptRetryState,
        language: DesktopLanguage,
    ) -> Result<PromptHiddenSection> {
        let DeliveryAccess::Author(slot) = &self.access else {
            return Err(StoreError::InvalidSource.into());
        };
        let binding = &self.binding;
        let locator = &self.locator;
        ensure!(
            attempt_dir == binding.attempt_dir(locator),
            StoreError::InvalidSource
        );
        if binding.mode == ConversationRunMode::Direct {
            ensure!(
                prompt.prompt_id == INITIAL_DIRECT_TURN_ID,
                StoreError::InvalidSource
            );
        }
        let run = binding.owned_run(locator)?;
        let source = binding.source(&run, locator, prompt)?;
        // Parallel dynamic candidates share one row. Serialize begin with the
        // candidate it replaces, so each turn observes the latest revision.
        let (turn, retired) = {
            let mut candidate = binding
                .candidate
                .lock()
                .map_err(|_| StoreError::Unavailable)?;
            let turn = binding.store.begin(
                &binding.task,
                binding.output_schema.as_deref(),
                source,
                candidate.revision,
            )?;
            candidate.revision = turn.revision();
            candidate.control = None;
            (turn, candidate.frozen.take())
        };
        drop(retired);
        let section = turn.system_section(language)?;
        let previous = slot
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .replace(turn);
        drop(previous);
        Ok(section)
    }

    /// Take the actual business turn before projection can run a hidden prompt.
    /// Release the call-local mutex before discarding files or freezing attachments.
    pub(crate) fn provider_finished(&mut self, success: bool) {
        let DeliveryAccess::Author(slot) = &self.access else {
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
        }
    }

    fn freeze(&self, turn: DeliveryTurn) -> Result<u64> {
        let binding = &self.binding;
        let revision = turn.revision();
        let attempt_dir = binding.attempt_dir(&self.locator);
        let (prompt, header) = with_prompt_snapshot(&snapshot(&attempt_dir), |prompt, header| {
            Ok((prompt, header))
        })?;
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
        ensure!(candidate.revision == revision, StoreError::Conflict);
        candidate.frozen = Some(frozen);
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
