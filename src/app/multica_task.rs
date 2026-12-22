//! One explicitly selected queued task, on a dedicated blocking worker App.
//! The trusted adapter owns registration, credentials and remote exclusivity.
//! This module neither advertises a capability nor implements a wire protocol.

use std::sync::Arc;

use anyhow::{Result, ensure};

use super::{
    AcpPromptLifecycleEvent, AcpTurnBatchProgress, App, CreateConversationTaskCommand,
    INITIAL_DIRECT_TURN_ID, direct_conversation_agent_label,
    orchestrator::run_prepared_run_foreground,
};
use crate::{
    acp::prompt_queue::with_prompt_queue_snapshot,
    config::{ConversationRunMode, RemoteRetryOwner},
    domain::{RunOutcome, RunStatus},
    multica_delivery::local::{
        CreateDefectReply, DeliveryRecord, DeliveryStore, DeliveryTask, DeliveryVersion,
        PendingScope, StoreError, SubmissionAuthority, SubmissionCommand, SubmissionMode,
        SubmissionReply, SubmissionRequest, UploadReply, VerificationError, checked_schema,
    },
    runtime::RunState,
};

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub scope: PendingScope,
    pub generation: u64,
    pub remote_task_id: String,
}

#[derive(Clone)]
pub struct Claim {
    pub target: Target,
    pub agent_id: String,
    pub issue_id: String,
    pub flow_run_id: String,
    pub flow_node_id: String,
    pub flow_round: u32,
    pub content: String,
    pub output_schema: Option<Vec<u8>>,
}

pub struct Outcome {
    pub task: DeliveryTask,
    pub run: RunState,
    /// Execution success is not acceptance. Only the durable submission says so.
    pub record: Option<DeliveryRecord>,
}

/// Backend only. Each transition must check the original registration and
/// selected queued identity. The adapter must fence duplicate claims across
/// processes/restarts and quarantine ambiguous claim/start results, never retry
/// them on a later invocation. No credential crosses this boundary.
pub trait Gateway: Send + Sync + 'static {
    /// Requires both write protection and capability negotiation on this generation.
    fn ready(&self, target: &Target) -> bool;
    fn claim_queued(&self, target: &Target) -> Option<Claim>;
    /// Best-effort release of a claimed task that was never started.
    /// Called only after a successful claim and before a confirmed start.
    /// It must not release or roll back a task once start was confirmed, and
    /// implementations must be idempotent because a release reply may be lost.
    fn release(&self, _target: &Target) -> bool {
        false
    }
    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool;
    /// True only for an explicitly confirmed start of the registered execution.
    fn start(&self, target: &Target, task: &DeliveryTask) -> bool;
    /// Local, nonblocking lookup of the same started claim, generation and raw
    /// schema. No network, Store access or ACP re-entry: called under admission.
    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool;
    /// Recheck the pinned claim at transport. Ambiguous replies are Unknown.
    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply;
}

/// Releases a claimed but unstarted task when a failure path unwinds, and stays
/// inert once the confirmed start has been invoked.
struct ReleaseGuard {
    gateway: Arc<dyn Gateway>,
    target: Target,
    armed: bool,
}

impl ReleaseGuard {
    fn new(gateway: Arc<dyn Gateway>, target: Target) -> Self {
        Self {
            gateway,
            target,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.gateway.release(&self.target);
        }
    }
}

/// The command is the trusted local configuration for the previewed content,
/// not a command supplied by the remote task. Never displace a desktop queue
/// owner or rebind another remote execution.
pub fn run(
    app: &App,
    target: Target,
    mut command: CreateConversationTaskCommand,
    supplement: Option<&str>,
    gateway: Arc<dyn Gateway>,
) -> Result<Outcome> {
    ensure!(
        matches!(
            command.run_mode,
            ConversationRunMode::Direct | ConversationRunMode::Workflow
        ) && app.delivery.is_none()
            && app.remote_execution.is_none()
            && app.prompt_turn_lifecycle.is_none()
            && !command.content.trim().is_empty(),
        StoreError::InvalidSource
    );
    let store = DeliveryStore::open(&app.paths)?;
    let _admission = store.reserve_queued(&target.scope, &target.remote_task_id)?;
    ensure!(gateway.ready(&target), StoreError::InvalidClaim);
    let claim = gateway
        .claim_queued(&target)
        .ok_or(StoreError::InvalidClaim)?;
    // Every failure between this claim and the confirmed start returns the
    // task to the remote queue instead of leaving it dispatched but unstarted.
    let mut release_guard = ReleaseGuard::new(Arc::clone(&gateway), target.clone());
    ensure!(
        claim.target == target && claim.content == command.content,
        StoreError::InvalidClaim
    );
    // Claim content is compared with the previewed content first; only then is
    // the user's supplement appended to the public prompt body.
    if let Some(supplement) = supplement.filter(|text| !text.trim().is_empty()) {
        command.content.push_str("\n\n");
        command.content.push_str(supplement);
    }
    let schema = checked_schema(claim.output_schema.as_deref())?;
    let worker = app.clone_for_background().with_remote_execution();
    let (local, prepared) = worker.prepare_conversation_run(&command)?;
    let initial = prepared.run();
    ensure!(
        initial.task_id == local.task_id() && initial.task_uuid.as_deref() == local.task_uuid(),
        StoreError::InvalidSource
    );
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: claim.agent_id,
            issue_id: Some(claim.issue_id),
            project_id: app.paths.project_id.clone(),
            task_uuid: initial.task_uuid.clone().ok_or(StoreError::InvalidSource)?,
            run_uuid: initial.uuid.clone().ok_or(StoreError::InvalidSource)?,
        },
        remote_task_id: target.remote_task_id.clone(),
        flow_run_id: claim.flow_run_id,
        flow_node_id: claim.flow_node_id,
        flow_round: claim.flow_round,
    };
    task.validate()?;
    ensure!(gateway.ready(&target), StoreError::InvalidClaim);
    ensure!(
        gateway.register(&target, &task, initial),
        StoreError::InvalidClaim
    );
    // The confirmed start is the irreversible boundary: after invoking start,
    // the adapter owns failure and ambiguity, so root never releases the task.
    release_guard.disarm();
    ensure!(gateway.start(&target, &task), StoreError::InvalidClaim);
    // The confirmed start names both local IDs. No subsequent binding failure
    // may roll them back, even if the very first live check loses the claim.
    let accepted = prepared.accept();
    let (task_id, _, _) = local.accept();
    let initial = accepted.run();
    let live = {
        let target = target.clone();
        let task = task.clone();
        let schema = claim.output_schema.clone();
        let gateway = Arc::clone(&gateway);
        move |run: &RunState| {
            (run.task_uuid.as_ref() == Some(&task.owner.task_uuid)
                && run.uuid.as_ref() == Some(&task.owner.run_uuid)
                && gateway.live(&target, &task, schema.as_deref()))
            .then(|| task.clone())
        }
    };
    let bound = worker
        .with_delivery(
            initial,
            task.clone(),
            claim.output_schema.clone(),
            DeliveryVersion::unedited(0),
            live,
        )
        .and_then(|worker| {
            if command.run_mode == ConversationRunMode::Direct {
                with_direct_completion(worker, initial)
            } else {
                Ok(worker)
            }
        });
    let worker = match bound {
        Ok(worker) => worker,
        Err(error) => {
            accepted.fail_before_drive(app, &error);
            return Err(error);
        }
    };
    let run = run_prepared_run_foreground(&worker, &task_id, accepted)?;
    let mut record = store.load(&task.owner, &task.remote_task_id)?;
    if let Some(row) = &mut record {
        ensure!(
            row.task == task && row.output_schema == claim.output_schema,
            StoreError::InvalidClaim
        );
        if run.status == RunStatus::Completed
            && run.outcome == Some(RunOutcome::Success)
            && let Some((source, expected)) = worker.published_delivery(&run)
            && row.source == source
            && row.version() == expected
            && !row.manual_only
            && row.submission.is_none()
            && row.is_simple_pass(&schema)
            && gateway.live(&target, &task, claim.output_schema.as_deref())
        {
            let submission = store.submit(
                SubmissionCommand {
                    task: &task,
                    expected,
                    mode: SubmissionMode::Automatic,
                    confirmation: None,
                },
                || {
                    gateway
                        .live(&target, &task, claim.output_schema.as_deref())
                        .then(|| SubmissionAuthority {
                            task: task.clone(),
                            source: source.clone(),
                            output_schema: claim.output_schema.clone(),
                            start_confirmed: true,
                        })
                },
                |_| Err(VerificationError::Unavailable),
                |_| UploadReply::Unknown,
                |_| CreateDefectReply::Unknown,
                |request| gateway.send(&target, request),
            )?;
            row.submission = Some(submission);
        }
    }
    Ok(Outcome { task, run, record })
}

fn with_direct_completion(worker: App, run: &RunState) -> Result<App> {
    let completion = worker.clone_for_background();
    let label =
        direct_conversation_agent_label(&worker, &run.task_id).ok_or(StoreError::InvalidSource)?;
    let task_id = run.task_id.clone();
    let task_uuid = run.task_uuid.clone();
    let run_id = run.id.clone();
    Ok(
        worker.with_prompt_turn_lifecycle(Arc::new(move |context, event| {
            if let AcpPromptLifecycleEvent::Finished {
                prompt_id: Some(id),
                outcome,
            } = event
                && id == INITIAL_DIRECT_TURN_ID
                && context.task_id == task_id
                && context.task_uuid == task_uuid
                && context.run_id == run_id
            {
                let dir = completion.paths.attempt_dir(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    &context.node_id,
                    &context.attempt_id,
                );
                // This worker handles only the first reply. Leave queued work intact;
                // settlement rechecks the queue under the publication writer.
                let continues =
                    with_prompt_queue_snapshot(&dir, |queue| Ok(!queue.items.is_empty()))?;
                completion.emit_acp_turn_finished(
                    context,
                    &id,
                    &label,
                    outcome,
                    AcpTurnBatchProgress {
                        completed_reply_count: 1,
                        continues,
                    },
                    Some(dir.to_string()),
                );
            }
            Ok(())
        })),
    )
}
