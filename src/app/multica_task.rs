//! One explicitly selected queued task, on a dedicated blocking worker App.
//! The trusted adapter owns registration, credentials and remote exclusivity.
//! This module neither advertises a capability nor implements a wire protocol.

mod auto_worktree;

use std::sync::Arc;

use anyhow::{Result, ensure};

use super::delivery::DeliveryFailure;
use super::runtime_resume::{
    RuntimeResumeAdmission, RuntimeResumeInput, RuntimeResumeKind, RuntimeResumeOffer,
};
use super::{
    AcpPromptLifecycleEvent, AcpTurnBatchProgress, App, ConversationWorkLocation,
    CreateConversationTaskCommand, INITIAL_DIRECT_TURN_ID, direct_conversation_agent_label,
    is_run_continuable, orchestrator::run_prepared_run_foreground,
};
use crate::{
    acp::prompt_queue::with_prompt_queue_snapshot,
    config::{ConversationRunMode, RemoteRetryOwner},
    domain::{PauseReason, RunOutcome, RunStatus},
    multica_delivery::{
        NodeRules,
        local::{
            CreateDefectReply, CreateDefectRequest, DeliveryRecord, DeliveryStore, DeliveryTask,
            InputDir, InputsError, NodeState, PendingScope, RemoteState, Settlement, Stop,
            StoreError, Submission, SubmissionAuthority, SubmissionReply, SubmissionRequest,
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

/// A single wake-up of the existing worker. The sender acknowledges launch,
/// not completion; the owner of the claim still handles the final outcome.
pub enum ResumeRequest {
    Continue,
    WithInput {
        offer: RuntimeResumeOffer,
        input: RuntimeResumeInput,
        started: std::sync::mpsc::Sender<Result<RunState, crate::runtime_error::RuntimeErrorInfo>>,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub scope: PendingScope,
    pub generation: u64,
    pub remote_task_id: String,
}

/// One input file the task names, by the attachment the server holds for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputFile {
    pub id: String,
    pub name: String,
    /// The size the server named for it, when it did.
    pub bytes: Option<u64>,
}

#[derive(Clone)]
pub struct Claim {
    pub target: Target,
    pub agent_id: String,
    pub issue_id: String,
    pub flow_run_id: String,
    pub flow_node_id: String,
    pub flow_node_run_id: Option<String>,
    pub flow_round: u32,
    pub content: String,
    /// The gateway binds this effective schema to the claim and submission authority.
    /// When `require_output` wins, pass no field definitions, not the conflicting raw schema.
    pub output_schema: Option<Vec<u8>>,
    pub node_rules: NodeRules,
    /// The upstream deliveries and Issue attachments this task is to work from.
    pub inputs: Vec<InputFile>,
    /// The server echoed the input capability, so a missing list means "not loaded":
    /// the Agent must not start until the inputs are in place.
    pub inputs_required: bool,
    /// The server's `auto_execute` flag, when it stated one.
    pub auto_execute: Option<bool>,
    pub project_id: Option<String>,
}

/// Admission failures independent of transport. Only the adapter knows why a
/// remote claim failed; preserve its typed error through the same Result.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LaunchError {
    #[error("multica.not-claimable")]
    NotClaimable,
    #[error("multica.task-changed")]
    TaskChanged,
    #[error("multica.registration-failed")]
    RegistrationFailed,
    #[error("multica.start-unconfirmed")]
    StartUnconfirmed,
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
    fn ready(&self, target: &Target) -> Result<()>;
    /// The desktop supplies the preview's registration at the transport boundary.
    /// The core itself has no authority to choose a current registration.
    fn claim_queued(&self, target: &Target, expected_registration: Option<&str>) -> Result<Claim>;
    /// An automatic claim requires a separate server-side eligibility check.
    fn claim_queued_auto(&self, _target: &Target) -> Result<Claim> {
        Err(LaunchError::NotClaimable.into())
    }
    /// In-memory identities only, including tasks awaiting a manual submission.
    fn started_claims(&self) -> Vec<Target> {
        Vec::new()
    }
    /// Positive evidence that a started claim is gone. Unlike `!holds_claim`,
    /// a transient registration or credential lookup failure is not evidence.
    fn claim_lost(&self, _target: &Target) -> bool {
        false
    }
    /// Drop the local authority of a task that has ended remotely.
    fn forget_claim(&self, _target: &Target) {}
    /// Local only: stop preparing a claim we can no longer release. Never
    /// discard another registration's token or a confirmed execution.
    fn abandon_unstarted(&self, _target: &Target, _registration_id: &str) {}
    /// Only the owning blocking worker waits. None means stop, not failure.
    fn wait_for_resume(
        &self,
        _target: &Target,
        _task: &DeliveryTask,
        _run: &RunState,
        _mode: LaunchMode,
    ) -> Option<ResumeRequest> {
        None
    }
    /// Local stop fence for cancellation and abandonment, independent of token lifetime.
    fn may_report(&self, _target: &Target) -> bool {
        true
    }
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
    /// Shared only by `/report` senders for this started claim. Never cancels
    /// execution or delivery, and never substitutes for `live` at send time.
    fn reporting_stop(
        &self,
        _target: &Target,
        _task: &DeliveryTask,
    ) -> Option<tokio_util::sync::CancellationToken> {
        None
    }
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
    /// True only for `running`, false for an ended or missing task, None otherwise.
    fn task_live(&self, _target: &Target) -> Option<bool> {
        None
    }
    /// The claimed node as the Issue shows it, its latest round only. None when
    /// the Issue cannot be read; `Some(None)` when it has no such node.
    fn node_state(&self, _target: &Target, _task: &DeliveryTask) -> Option<Option<NodeState>> {
        None
    }
    /// Releases an unfinished task with the summary of what stopped it (the task's
    /// `/complete`, `output` only). The node is not concluded. True only for a clear 2xx.
    fn release_with_output(&self, _target: &Target, _output: &str) -> bool {
        false
    }
    /// Called while the worker waits between two reads of the same task.
    fn pause(&self) {}
    /// Downloads the task's inputs into a fresh directory, before anything starts.
    /// Every file must arrive; a short or failed download is an error, not fewer inputs.
    fn prepare_inputs(
        &self,
        _target: &Target,
        _dir: &InputDir,
        _inputs: &[InputFile],
    ) -> Result<(), InputsError> {
        Err(InputsError::Unavailable)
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
/// Missing or invalid output, not an attachment or infrastructure failure.
const FAIL_NO_OUTPUT: &str = "agent_error.empty_or_unparseable_output";

/// Multica accepts the diagnostic and its field only in the `error` string.
fn preparation_failure(failure: DeliveryFailure) -> (String, &'static str) {
    use DeliveryFailure::*;
    let (code, reason) = match failure {
        MissingResult => ("[delivery.missing_result]", FAIL_NO_OUTPUT),
        InvalidJson => ("[delivery.invalid_json]", FAIL_NO_OUTPUT),
        InvalidResult => ("[delivery.invalid_result]", FAIL_NO_OUTPUT),
        MissingNote => ("[delivery.missing_note] field=note", FAIL_NO_OUTPUT),
        NodeCannotFail => ("[delivery.node_cannot_fail]", FAIL_NO_OUTPUT),
        OutputTooLong => ("[delivery.output_too_long]", FAIL_NO_OUTPUT),
        SchemaMismatch(Some(field)) => {
            return (
                format!("[delivery.schema_mismatch] field={field}"),
                FAIL_NO_OUTPUT,
            );
        }
        SchemaMismatch(None) => ("[delivery.schema_mismatch]", FAIL_NO_OUTPUT),
        Attachment => ("[delivery.attachment_failed]", FAIL_UNKNOWN),
        Unavailable => ("[delivery.preparation_failed]", FAIL_UNKNOWN),
    };
    (code.to_owned(), reason)
}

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

/// The gateway as a settlement reads it. Each call is one remote request.
struct RemoteProbe<'a> {
    gateway: &'a Arc<dyn Gateway>,
    target: &'a Target,
    task: &'a DeliveryTask,
}

impl RemoteState for RemoteProbe<'_> {
    fn task_live(&mut self) -> Option<bool> {
        self.gateway.task_live(self.target)
    }

    fn node(&mut self) -> Option<Option<NodeState>> {
        self.gateway.node_state(self.target, self.task)
    }

    fn wait(&mut self) {
        self.gateway.pause();
    }

    fn release(&mut self, output: &str) -> bool {
        self.gateway.may_report(self.target)
            && self.gateway.release_with_output(self.target, output)
    }
}

/// Reconcile an unfinished submission without replaying remote writes. A validation
/// rejection or conflict is not a task failure, even on an automatic launch.
/// `None` when there was nothing to close.
pub fn close_unfinished(
    store: &DeliveryStore,
    gateway: &Arc<dyn Gateway>,
    target: &Target,
    task: &DeliveryTask,
    revision: u64,
    automatic: bool,
) -> Result<Option<(Submission, Settlement)>, StoreError> {
    // The heartbeat can observe completion before a lost submission reply is
    // reconciled. Member reads remain valid; release and fail each check the
    // write fence at the actual transport boundary.
    let mut probe = RemoteProbe {
        gateway,
        target,
        task,
    };
    if let Some(closed) = store.settle_incomplete(task, revision, &mut probe)? {
        return Ok(Some(closed));
    }
    let Some(row) = store.load(&task.owner, &task.remote_task_id)? else {
        return Ok(None);
    };
    // Only a generic refusal with no prior remote write is a technical failure.
    let refused = row.revision == revision
        && row.submission.state == SubmissionState::Failed
        && matches!(
            row.submission.detail,
            Some(Stop::SendRejected { http: None, .. })
        )
        && row.created.0.is_empty();
    if !(automatic && refused) {
        return Ok(None);
    }
    // The report goes out only while this execution still holds the claim. An
    // unconfirmed report is not replayed.
    if !gateway.may_report(target)
        || !gateway.live(target, task, row.output_schema.as_deref())
        || !gateway.fail(target, task, "conclusion rejected", FAIL_UNKNOWN)
    {
        return Ok(None);
    }
    let closed = store.mark_remote_ended(task, revision)?;
    Ok(Some((closed, Settlement::RemoteEnded)))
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
    gateway.ready(&target)?;
    let claim = match launch_mode {
        LaunchMode::Manual => gateway.claim_queued(&target, None),
        LaunchMode::Automatic => gateway.claim_queued_auto(&target),
    }?;
    // Every failure between this claim and the confirmed start returns the
    // task to the remote queue instead of leaving it dispatched but unstarted.
    let mut release_guard = ReleaseGuard::new(Arc::clone(&gateway), target.clone());
    ensure!(claim.target == target, StoreError::InvalidClaim);
    ensure!(claim.content == source_content, LaunchError::TaskChanged);
    if launch_mode == LaunchMode::Automatic {
        ensure!(
            claim.auto_execute == Some(true)
                && claim
                    .project_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty()),
            StoreError::InvalidClaim
        );
    }
    checked_schema(claim.output_schema.as_deref())?;
    let worker = app.clone_for_background().with_remote_execution();
    let (local, prepared) = if launch_mode == LaunchMode::Automatic
        && command.work_location == ConversationWorkLocation::Worktree
    {
        auto_worktree::prepare(&worker, command)?
    } else {
        worker.prepare_conversation_run(command)?
    };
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
    // A task that names its inputs gets them before anything starts. The gateway
    // downloads them; a missing or incomplete set stops here, before registration.
    let inputs = if claim.inputs_required {
        let dir = store.begin_inputs(&task)?;
        gateway.prepare_inputs(&target, &dir, &claim.inputs)?;
        Some(dir)
    } else {
        None
    };
    gateway.ready(&target)?;
    ensure!(
        gateway.register(&target, &task, initial),
        LaunchError::RegistrationFailed
    );
    // The confirmed start is the irreversible boundary: after invoking start,
    // the adapter owns failure and ambiguity, so root never releases the task.
    release_guard.disarm();
    ensure!(gateway.start(&target, &task), LaunchError::StartUnconfirmed);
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
            run.task_uuid.as_ref() == Some(&task.owner.task_uuid)
                && run.uuid.as_ref() == Some(&task.owner.run_uuid)
                && gateway.may_report(&target)
                && gateway.live(&target, &task, schema.as_deref())
        }
    };
    // The same gate protects both resume admission and every delivery operation.
    let registered = task.clone();
    let bound = worker
        .with_live_remote_execution(live)
        .with_delivery(
            initial,
            task.clone(),
            claim.output_schema.clone(),
            claim.node_rules,
            // No turn of this run has begun yet.
            0,
            move |_| Some(registered.clone()),
        )
        .and_then(|worker| {
            // The prompts name the input directory while the Agent runs.
            match inputs.as_ref() {
                Some(dir) => worker.with_delivery_inputs(dir.path().to_path_buf()),
                None => Ok(worker),
            }
        })
        .and_then(|worker| {
            if command.run_mode == ConversationRunMode::Direct {
                with_direct_completion(worker, initial)
            } else {
                Ok(worker)
            }
        });
    let still_live = || {
        gateway.may_report(&target) && gateway.live(&target, &task, claim.output_schema.as_deref())
    };
    let report = |stopped: &str, reason: &str| {
        if still_live() {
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
    let mut result = run_prepared_run_foreground(&worker, &task_id, accepted);
    let run = loop {
        let current = match result {
            Ok(run) => run,
            Err(error) => {
                drop(observer);
                report("execution did not finish", FAIL_UNKNOWN);
                return Err(error);
            }
        };
        // Explicit interruptions always wait; only a manual launch can ask the
        // user to recover a runtime error. Never recover a still-running Run.
        if !is_run_continuable(&current)
            || (launch_mode == LaunchMode::Automatic
                && current.pause_reason == Some(PauseReason::RuntimeAbnormal))
        {
            break current;
        }
        let request = still_live()
            .then(|| gateway.wait_for_resume(&target, &task, &current, launch_mode))
            .flatten()
            .filter(|_| still_live());
        let Some(request) = request else {
            return Ok(Outcome {
                task,
                run: current,
                record: None,
            });
        };
        result = resume_worker(&worker, current, request);
    };
    drop(observer);
    let succeeded = run.status == RunStatus::Completed && run.outcome == Some(RunOutcome::Success);
    if !succeeded {
        report(&stopped_text(&run), failure_reason(run.outcome));
    }
    let load_record = || -> Result<Option<DeliveryRecord>> {
        let record = store.load(&task.owner, &task.remote_task_id)?;
        if let Some(row) = &record {
            ensure!(
                row.task == task && row.output_schema == claim.output_schema,
                StoreError::InvalidClaim
            );
        }
        Ok(record)
    };
    let mut record = load_record()?;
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
                && row.draft.is_some()
                && !row.stale_after_change
        })
    });
    // The claim is checked by `submit` itself, under the writer, right before transport.
    if let Some((source, revision)) = ready {
        let submitted = store.submit(
            &task,
            revision,
            || {
                still_live().then(|| SubmissionAuthority {
                    task: task.clone(),
                    source: source.clone(),
                    output_schema: claim.output_schema.clone(),
                    start_confirmed: true,
                })
            },
            |request| {
                if still_live() {
                    gateway.verify(&target, request)
                } else {
                    Err(VerificationError::Unavailable)
                }
            },
            |request| {
                if still_live() {
                    gateway.upload(&target, request)
                } else {
                    UploadReply::Rejected
                }
            },
            |request| {
                if still_live() {
                    gateway.create_defect(&target, request)
                } else {
                    CreateDefectReply::Rejected
                }
            },
            |request| {
                if still_live() {
                    gateway.send(&target, request)
                } else {
                    SubmissionReply::Rejected
                }
            },
        );
        // Settle a lost reply or explicit refusal only once. The resulting record
        // includes any confirmed uploads and new defect IDs, not just a status.
        if !submitted.is_ok_and(|submission| submission.state == SubmissionState::Accepted) {
            close_unfinished(&store, &gateway, &target, &task, revision, true)?;
        }
        record = load_record()?;
    } else if launch_mode == LaunchMode::Automatic
        && succeeded
        && record.as_ref().is_none_or(|row| row.draft.is_none())
    {
        // An automatic execution owes the server a conclusion. With nothing published
        // there is nothing to submit and nobody is waiting to confirm a draft, so the
        // task ends as a technical failure exactly once. The Run stays what it was: a
        // success whose record keeps the missing or refused result.
        let failure = record
            .as_ref()
            .and_then(|row| worker.delivery_failure(&run, row))
            .unwrap_or(DeliveryFailure::Unavailable);
        let (error, reason) = preparation_failure(failure);
        report(&error, reason);
    }
    Ok(Outcome { task, run, record })
}

fn resume_worker(worker: &App, current: RunState, request: ResumeRequest) -> Result<RunState> {
    let ResumeRequest::WithInput {
        offer,
        mut input,
        started,
    } = request
    else {
        return worker.run_continue_foreground(&current.task_id, &current.id, false);
    };
    let admission = RuntimeResumeAdmission::new(offer);
    let result = (|| {
        // Use the exact root attempt that paused. The ordinary continuation
        // checks this offer again under the attempt lock before publishing Running.
        ensure!(
            admission.kind == RuntimeResumeKind::ContinueCurrentAttempt
                && admission.locator.outer_node_id.is_none()
                && admission.locator.outer_attempt_id.is_none(),
            StoreError::InvalidSource
        );
        worker.validate_runtime_resume_source(&admission, &current, None)?;
        let _delivery = if input.input.is_some() {
            let id = input
                .prompt_id
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
            Some(worker.arm_remote_resume_delivery(&current, id)?)
        } else {
            None
        };
        super::orchestrator::run_continue_checked(
            worker,
            &current.task_id,
            &current.id,
            input,
            Some(&admission),
            Some(started.clone()),
        )
    })();
    if let Err(error) = &result {
        // Before admission the driver has not taken over the acknowledgement.
        if admission.committed_revision().is_none() {
            let _ = started.send(Err(crate::runtime_error::normalize_runtime_error(error)));
            return Ok(current);
        }
        // The admitted driver owns error reporting and has already converged
        // its own attempt. Apply the same pause policy as for the first drive.
        if let Ok(paused) = worker.run_for_continue(&current.task_id, &current.id)
            && is_run_continuable(&paused)
        {
            return Ok(paused);
        }
    }
    result
}

fn with_direct_completion(worker: App, run: &RunState) -> Result<App> {
    let completion = worker.clone_for_background();
    let label =
        direct_conversation_agent_label(&worker, &run.task_id).ok_or(StoreError::InvalidSource)?;
    Ok(
        worker.with_prompt_turn_lifecycle(Arc::new(move |context, event| {
            if let AcpPromptLifecycleEvent::Accepted { prompt_id, .. } = &event {
                let dir = completion.paths.attempt_dir(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    &context.node_id,
                    &context.attempt_id,
                );
                if crate::acp::prompt_queue::complete_accepted_prompt(&dir, prompt_id)? {
                    completion.emit_acp_session_update(context)?;
                }
                return Ok(());
            }
            if let AcpPromptLifecycleEvent::Finished {
                prompt_id: Some(logical_id),
                outcome,
            } = event
                && logical_id == INITIAL_DIRECT_TURN_ID
                && let Some(id) = completion.direct_completion_prompt(&context)
            {
                let dir = completion.paths.attempt_dir(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    &context.node_id,
                    &context.attempt_id,
                );
                // Leave queued work intact; settlement rechecks the queue under the writer.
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
