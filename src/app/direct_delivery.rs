//! Execution-scoped local delivery for the initial visible Direct prompt only.
//! The provider owns the mutable turn; only the frozen candidate crosses the
//! boundary between provider return and the actual queue-aware finish event.
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};

use super::{
    App, CONVERSATION_METADATA_VERSION, ConversationMetadata, INITIAL_DIRECT_TURN_ID,
    RuntimeLifecycleEvent,
};
use crate::{
    acp::{
        branches::ROOT_BRANCH_ID,
        elicitation::is_pending_elicitation_file_name,
        events::{AcpAttemptPaths, AcpPromptRetryState, with_prompt_snapshot},
        permission::is_pending_permission_file_name,
        prompt_queue::with_prompt_queue_snapshot,
    },
    config::{ConversationRunMode, DesktopLanguage},
    domain::RunStatus,
    multica_delivery::{
        local::{
            DeliveryCompletion, DeliveryFinish, DeliveryInvocation, DeliverySource, DeliveryStore,
            DeliveryTask, DeliveryTurn, DirectDeliveryTurn, FrozenDelivery, StoreError,
            direct_event_matches,
        },
        safe_file_name,
    },
    provider::{PromptHiddenSection, workspace_files::PromptFileAttemptLocator},
    runtime::{
        RunState, RuntimeExecutionPhase, TaskState, validate_run_state, validate_task_state,
    },
    storage::{GoldBandPaths, read_json},
};

pub(super) struct Binding {
    paths: GoldBandPaths,
    locator: PromptFileAttemptLocator,
    attempt_dir: Utf8PathBuf,
    task: DeliveryTask,
    output_schema: Option<Vec<u8>>,
    current_claim: Box<dyn Fn(&RunState) -> Option<DeliveryTask> + Send + Sync>,
    store: DeliveryStore,
    candidate: Mutex<Candidate>,
}

struct Candidate {
    revision: u64,
    frozen: Option<FrozenDelivery>,
}

/// Opaque per-provider-call capability, never serialized or logged with its claim.
#[derive(Clone)]
pub struct DirectDelivery {
    binding: Arc<Binding>,
    turn: Arc<Mutex<Option<DeliveryTurn>>>,
}

impl std::fmt::Debug for DirectDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectDelivery").finish_non_exhaustive()
    }
}

impl App {
    /// Bind a prepared remote Direct run before launch. Resolve the claim independently
    /// from the live owner, never from the proposed task. Both callbacks must be short
    /// read-only local lookups (no network, delivery DB or ACP admission calls).
    pub fn with_direct_delivery(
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
            self.direct_delivery.is_none() && task.owner.project_id == self.paths.project_id,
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
        ensure!(
            metadata.version == CONVERSATION_METADATA_VERSION
                && metadata.run_mode == ConversationRunMode::Direct.as_str()
                && metadata.direct_config.is_some(),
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
        let attempt_dir = self.paths.attempt_dir(
            &locator.task_id,
            &locator.run_id,
            &locator.round_id,
            &locator.node_id,
            &locator.attempt_id,
        );
        self.direct_delivery = Some(Arc::new(Binding {
            paths: self.paths.clone(),
            locator,
            attempt_dir,
            task,
            output_schema,
            current_claim: Box::new(live_claim),
            store: DeliveryStore::open(&self.paths)?,
            candidate: Mutex::new(Candidate {
                revision: expected_revision,
                frozen: None,
            }),
        }));
        Ok(self)
    }

    pub fn has_direct_delivery(&self) -> bool {
        self.direct_delivery.is_some()
    }

    pub(crate) fn settle_direct_delivery(&self, event: &RuntimeLifecycleEvent) {
        let Some(binding) = &self.direct_delivery else {
            return;
        };
        if !direct_event_matches(&binding.locator, INITIAL_DIRECT_TURN_ID, event) {
            return;
        }
        if let Err(error) = binding.settle(event) {
            report_delivery_error("publish", &error);
        }
    }
}

// Unlike run_status this path may not reconcile or write legacy executions.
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
            && matches_locator(&run, locator),
        StoreError::InvalidSource
    );
    Ok(run)
}

fn matches_locator(run: &RunState, l: &PromptFileAttemptLocator) -> bool {
    run.task_id == l.task_id
        && run.id == l.run_id
        && run.task_uuid == l.task_uuid
        && run.execution.remote_managed == Some(true)
        && !run.is_sealed()
        && run.execution.locator == run.current_execution_locator()
        && run.current_round.as_ref() == Some(&l.round_id)
        && run.current_node.as_ref() == Some(&l.node_id)
        && run.current_attempt.as_ref() == Some(&l.attempt_id)
}

impl Binding {
    pub(super) fn invocation(
        self: &Arc<Self>,
        run: &RunState,
        attempt_dir: &Utf8Path,
    ) -> Option<DirectDelivery> {
        (attempt_dir == self.attempt_dir
            && matches_locator(run, &self.locator)
            && run.uuid.as_ref() == Some(&self.task.owner.run_uuid)
            && run.status == RunStatus::Running)
            .then(|| DirectDelivery {
                binding: self.clone(),
                turn: Arc::new(Mutex::new(None)),
            })
    }

    fn owned_run(&self) -> Result<RunState> {
        let run = current_run(&self.paths, &self.locator, &self.task)?;
        ensure!(
            (self.current_claim)(&run).as_ref() == Some(&self.task),
            StoreError::InvalidClaim
        );
        Ok(run)
    }

    fn call<'a>(
        &'a self,
        run: &'a RunState,
        prompt: &'a AcpPromptRetryState,
    ) -> DeliveryInvocation<'a> {
        DeliveryInvocation {
            mode: ConversationRunMode::Direct,
            locator: &self.locator,
            run,
            prompt,
        }
    }

    fn snapshot(&self) -> Utf8PathBuf {
        AcpAttemptPaths::from_attempt_dir(self.attempt_dir.clone()).snapshot
    }

    fn freeze(&self, turn: DeliveryTurn) -> Result<()> {
        let revision = turn.revision();
        let (prompt, header) =
            with_prompt_snapshot(&self.snapshot(), |prompt, header| Ok((prompt, header)))?;
        ensure_no_pending(&self.attempt_dir)?;
        let run = self.owned_run()?;
        // No admission, queue or candidate lock across attachment validation/copy.
        let frozen = self
            .store
            .freeze(turn, &self.call(&run, &prompt), &header, None)?;
        let mut candidate = self.candidate.lock().map_err(|_| StoreError::Unavailable)?;
        ensure!(candidate.revision == revision, StoreError::Conflict);
        candidate.frozen = Some(frozen);
        Ok(())
    }

    fn settle(&self, event: &RuntimeLifecycleEvent) -> Result<()> {
        let Some(frozen) = self
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .frozen
            .take()
        else {
            return Ok(());
        };
        // A batch that continues consumes this candidate too; do not reinterpret
        // a later ordinary reply as a second opportunity to publish it.
        if !matches!(event, RuntimeLifecycleEvent::AcpTurnFinished {
            outcome: super::AcpTurnOutcome::Completed, batch_progress, ..
        } if !batch_progress.continues)
        {
            return Ok(());
        }
        // SQLite writer → queue → session. Never delay turn admission behind a
        // busy DB. Re-read every live fact after obtaining the write reservation.
        self.store.with_publication(frozen, |pending| {
            with_prompt_queue_snapshot(&self.attempt_dir, |queue| {
                if !queue.items.is_empty() {
                    return Ok(());
                }
                with_prompt_snapshot(&self.snapshot(), |prompt, header| {
                    ensure_no_pending(&self.attempt_dir)?;
                    let run = self.owned_run()?;
                    let finish = DeliveryFinish {
                        current: self.call(&run, &prompt),
                        lifecycle: &header,
                        pending_interaction: None,
                        completion: DeliveryCompletion::Direct { event, queue },
                    };
                    pending.commit(&finish, None)?;
                    Ok(())
                })
            })
        })
    }
}

impl DirectDelivery {
    pub(crate) fn prepare(
        &self,
        attempt_dir: &Utf8Path,
        prompt: &AcpPromptRetryState,
        language: DesktopLanguage,
    ) -> Result<PromptHiddenSection> {
        let binding = &self.binding;
        ensure!(
            attempt_dir == binding.attempt_dir && prompt.prompt_id == INITIAL_DIRECT_TURN_ID,
            StoreError::InvalidSource
        );
        let run = binding.owned_run()?;
        let source =
            DeliverySource::direct(&binding.call(&run, prompt), DirectDeliveryTurn::Initial)
                .ok_or(StoreError::InvalidSource)?;
        let revision = binding
            .candidate
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .revision;
        let turn = binding.store.begin(
            &binding.task,
            binding.output_schema.as_deref(),
            source,
            revision,
        )?;
        let retired = {
            let mut candidate = binding
                .candidate
                .lock()
                .map_err(|_| StoreError::Unavailable)?;
            candidate.revision = turn.revision();
            candidate.frozen.take()
        };
        drop(retired);
        let section = turn.system_section(language)?;
        let previous = self
            .turn
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .replace(turn);
        drop(previous);
        Ok(section)
    }

    pub(super) fn provider_finished(&self, success: bool) {
        let turn = self
            .turn
            .lock()
            .map_err(|_| StoreError::Unavailable)
            .and_then(|mut slot| slot.take().ok_or(StoreError::NotFound));
        if success
            && let Err(error) = turn
                .map_err(anyhow::Error::from)
                .and_then(|turn| self.binding.freeze(turn))
        {
            report_delivery_error("freeze", &error);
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

fn report_delivery_error(stage: &'static str, error: &anyhow::Error) {
    let fallback = StoreError::Unavailable;
    let code = error.downcast_ref::<StoreError>().unwrap_or(&fallback);
    tracing::warn!(stage, code = %code, "local Direct delivery not published");
}
