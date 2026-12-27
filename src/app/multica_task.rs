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
    multica_delivery::{
        Delivery, NodeRules,
        local::{
            CreateDefectReply, CreateDefectRequest, DeliveryRecord, DeliveryStore, DeliveryTask,
            PendingScope, StoreError, SubmissionAuthority, SubmissionReply, SubmissionRequest,
            SubmissionState, UploadReply, UploadRequest, VerificationError, VerificationEvidence,
            VerificationRequest, checked_schema,
        },
    },
    runtime::RunState,
};

/// How the trusted backend started this execution, independent of the remote
/// task's metadata and the local Direct/Workflow choice. Never an IPC input.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    Manual,
    Automatic,
}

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
    pub node_rules: NodeRules,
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
    /// Local-only lookups of the active registration. None of these grants write authority.
    fn registered_task(
        &self,
        _project_id: &str,
        _task_uuid: &str,
        _run_uuid: &str,
    ) -> Option<Target> {
        None
    }
    fn holds_claim(&self, target: &Target) -> bool {
        self.node_rules(target).is_some()
    }
    fn node_rules(&self, _target: &Target) -> Option<NodeRules> {
        None
    }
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
    /// Read-only ownership verification of the draft's references. Must not
    /// upload, create remote resources or send a conclusion.
    fn verify(
        &self,
        _target: &Target,
        _request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        Err(VerificationError::Unavailable)
    }
    /// Upload one local attachment only for a registered, confirmed-start
    /// execution. Unknown results must not be replayed automatically.
    fn upload(&self, _target: &Target, _request: UploadRequest<'_>) -> UploadReply {
        UploadReply::Unknown
    }
    /// Create one proposed defect only for a registered, confirmed-start
    /// execution. Unknown results must not be replayed automatically.
    fn create_defect(
        &self,
        _target: &Target,
        _request: CreateDefectRequest<'_>,
    ) -> CreateDefectReply {
        CreateDefectReply::Unknown
    }
    /// Reports a confirmed-start execution that ended in a technical failure. The
    /// server takes the node back; it is never a business "fail" conclusion. Sent
    /// at most once per execution: an ambiguous reply is not replayed. `reason` is a
    /// server `failure_reason` that triggers no automatic retry. True only when the
    /// server definitively accepted the report.
    fn fail(&self, _target: &Target, _task: &DeliveryTask, _error: &str, _reason: &str) -> bool {
        false
    }
}

/// The server retries a failed task automatically for six `failure_reason` values
/// only, and its own `timeout` is one of them. None of the codes below is: a killed
/// run is an Agent timeout, anything else technical is an unknown Agent error.
const FAIL_AGENT_TIMEOUT: &str = "agent_error.agent_timeout";
const FAIL_UNKNOWN: &str = "agent_error.unknown";
/// An execution that succeeded without any conclusion it could submit.
const FAIL_NO_OUTPUT: &str = "agent_error.empty_or_unparseable_output";

/// The server's `failure_reason` of an execution that did not succeed.
pub(super) fn failure_reason(outcome: Option<RunOutcome>) -> &'static str {
    match outcome {
        Some(RunOutcome::Killed) => FAIL_AGENT_TIMEOUT,
        _ => FAIL_UNKNOWN,
    }
}

/// What stopped the execution, as the server shows it: the node and the pause
/// reason, never a diagnostic that could carry local paths or credentials.
fn stopped_text(run: &RunState) -> String {
    let node = run
        .current_node
        .clone()
        .unwrap_or_else(|| "execution".to_owned());
    let reason = run
        .pause_reason
        .and_then(|reason| serde_json::to_value(reason).ok())
        .and_then(|value| value.as_str().map(str::to_owned));
    match reason {
        Some(reason) => format!("{node}: {reason}"),
        None => node,
    }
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

/// `source_content` is the original preview; `command` carries the user's final
/// prompt and local choices. Only a confirmed, committed and bound execution may
/// publish a locator. The worker owns execution and settlement after that point.
pub fn run<Guard>(
    app: &App,
    target: Target,
    launch_mode: LaunchMode,
    command: &CreateConversationTaskCommand,
    source_content: &str,
    gateway: Arc<dyn Gateway>,
    on_started: impl FnOnce(App, &RunState, &DeliveryTask, &str, Option<&[u8]>) -> (App, Guard),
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
        claim.target == target && claim.content == source_content,
        StoreError::InvalidClaim
    );
    checked_schema(claim.output_schema.as_deref())?;
    let worker = app.clone_for_background().with_remote_execution();
    let (local, prepared) = worker.prepare_conversation_run(command)?;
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
            claim.node_rules,
            // No turn of this run has begun yet.
            0,
            live,
        )
        .and_then(|worker| {
            if command.run_mode == ConversationRunMode::Direct {
                with_direct_completion(worker, initial)
            } else {
                Ok(worker)
            }
        });
    // A managed run cannot be continued locally. Once the start is confirmed, an
    // execution that does not end in success is final for this execution, a
    // pause included: the server has to take the node back. The report goes out
    // only while this execution still holds its claim; the gateway repeats that
    // check under its own lock right before the request.
    let report = |stopped: &str, reason: &str| {
        let schema = claim.output_schema.as_deref();
        if gateway.live(&target, &task, schema) {
            gateway.fail(&target, &task, stopped, reason);
        }
    };
    let worker = match bound {
        Ok(worker) => worker,
        Err(error) => {
            accepted.fail_before_drive(app, &error);
            report("execution could not be driven", FAIL_UNKNOWN);
            return Err(error);
        }
    };
    let (worker, observer) = on_started(
        worker,
        initial,
        &task,
        &command.content,
        claim.output_schema.as_deref(),
    );
    let result = run_prepared_run_foreground(&worker, &task_id, accepted);
    drop(observer);
    let run = match result {
        Ok(run) => run,
        Err(error) => {
            report("execution did not finish", FAIL_UNKNOWN);
            return Err(error);
        }
    };
    let succeeded = run.status == RunStatus::Completed && run.outcome == Some(RunOutcome::Success);
    if !succeeded {
        report(&stopped_text(&run), failure_reason(run.outcome));
    }
    let mut record = store.load(&task.owner, &task.remote_task_id)?;
    if let Some(row) = &record {
        ensure!(
            row.task == task && row.output_schema == claim.output_schema,
            StoreError::InvalidClaim
        );
    }
    // Manual launches leave every published conclusion for the original session.
    // Even verification belongs to submission, not to draft publication.
    let published = if launch_mode == LaunchMode::Automatic && succeeded {
        worker.published_delivery(&run)
    } else {
        None
    };
    let ready = published.filter(|(source, revision)| {
        record.as_ref().is_some_and(|row| {
            row.source == *source
                && row.revision == *revision
                && row.submission.state == SubmissionState::None
                && auto_submittable(row)
        })
    });
    // The claim is checked by `submit` itself, under the writer, right before transport.
    if let Some((source, revision)) = ready {
        let submitted = store.submit(
            &task,
            revision,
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
            |request| gateway.verify(&target, request),
            |request| gateway.upload(&target, request),
            |request| gateway.create_defect(&target, request),
            |request| gateway.send(&target, request),
        );
        match submitted {
            Ok(submission) => {
                if let Some(row) = &mut record {
                    row.submission = submission;
                }
            }
            // Automatic submission is a follow-up to an already successful
            // execution. Its refusal must not turn that success into Err; reload
            // the canonical record and leave any local draft for the user.
            Err(_) => {
                record = store.load(&task.owner, &task.remote_task_id)?;
                if let Some(row) = &record {
                    ensure!(
                        row.task == task && row.output_schema == claim.output_schema,
                        StoreError::InvalidClaim
                    );
                }
            }
        }
    } else if launch_mode == LaunchMode::Automatic
        && succeeded
        && record.as_ref().is_none_or(|row| row.draft.is_none())
    {
        // An automatic execution owes the server a conclusion. With nothing published
        // there is nothing to submit and nobody is waiting to confirm a draft, so the
        // task ends as a technical failure exactly once. The Run stays what it was: a
        // success whose record keeps the missing or refused result.
        report("execution produced no result", FAIL_NO_OUTPUT);
    }
    Ok(Outcome { task, run, record })
}

fn auto_submittable(record: &DeliveryRecord) -> bool {
    auto_submittable_draft(record.draft.as_ref())
}

fn auto_submittable_draft(draft: Option<&Delivery>) -> bool {
    match draft {
        Some(Delivery::Pass { .. }) => true,
        Some(Delivery::Fail { defects, .. }) => defects.is_empty(),
        Some(Delivery::Blocked { .. }) => true,
        _ => false,
    }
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
