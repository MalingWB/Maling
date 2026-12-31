//! Only the remote boundary is scripted. The stdio adapter consumes the actual
//! delivery prompt, and the production entry owns execution and submission.
use super::delivery_support::{
    SECTION, close_fixture, delivery_claim, fixture_app, git_repository,
};
use super::direct_delivery::direct_command;
use super::workflow_auto_delivery::single_worker_command;
use super::*;
use crate::app::CreateConversationTaskCommand;
use crate::app::multica_task::{
    Claim, Gateway, InputFile, LaunchError, LaunchMode, Outcome, ResumeRequest, Target,
    close_unfinished, failure_reason, run,
};
use crate::config::RemoteTranscriptOrigin;
use crate::multica_delivery::{
    BlockCategory, Delivery, NodeRules,
    local::{
        CreateDefectReply, CreateDefectRequest, DefectConfirmation, DeliveryRecord, DeliveryStore,
        DeliveryTask, InputsError, NodeState, PendingScope, ResourceBinding, Settlement, Stop,
        StoreError, Submission, SubmissionAuthority, SubmissionReply, SubmissionRequest,
        SubmissionState, SubmissionStep, UploadReply, UploadRequest, VerificationError,
        VerificationEvidence, VerificationRequest,
    },
};
use crate::storage::GoldBandPaths;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Ready,
    Offline,
    WrongTarget,
    LostAfterStart,
}

/// Where the remote side refuses the selected queued task.
#[derive(Clone, Copy, Debug)]
enum Refusal {
    Claim,
    Content,
    Register,
    Start,
}

impl Refusal {
    fn apply(self, remote: &mut Remote) {
        match self {
            Self::Claim => remote.refuse_claim = true,
            Self::Content => remote.claim.content.push_str(" changed"),
            Self::Register => remote.refuse_register = true,
            Self::Start => remote.refuse_start = true,
        }
    }
}

struct Remote {
    admission: Admission,
    paths: GoldBandPaths,
    claim: Claim,
    calls: Mutex<Vec<&'static str>>,
    releases: Mutex<usize>,
    automatic_claims: Mutex<usize>,
    cancel_after: Option<&'static str>,
    lose_on_resume: bool,
    resume_requests: Mutex<Vec<ResumeRequest>>,
    refuse_claim: bool,
    refuse_register: bool,
    refuse_start: bool,
    registered: OnceLock<(String, String, DeliveryTask)>,
    intent: OnceLock<Submission>,
    verify_unavailable: bool,
    /// What the conclusion's send answers.
    reply: SubmissionReply,
    /// What the task's status reads as, when the settlement asks.
    task_live: Option<bool>,
    /// The claimed node as the Issue shows it, re-read unchanged on every ask.
    node: Option<Option<NodeState>>,
    /// Whether the task's release with a summary is confirmed.
    release_ok: bool,
    /// Every summary a release carried.
    releases_with_output: Mutex<Vec<String>>,
    /// The input directory of every preparation, in order.
    prepared: Mutex<Vec<PathBuf>>,
    /// What preparing the inputs answers, when it fails.
    inputs_error: Option<InputsError>,
    /// Every failure report with its reason, in order.
    failures: Mutex<Vec<(String, String)>>,
}

impl Remote {
    fn new(app: &App, command: &CreateConversationTaskCommand) -> Self {
        Self {
            admission: Admission::Ready,
            paths: app.paths.clone(),
            claim: Claim {
                target: Target {
                    scope: PendingScope {
                        origin: RemoteTranscriptOrigin {
                            server: "https://cloud.test".into(),
                            account: "me@test".into(),
                        },
                        workspace_id: "workspace-1".into(),
                        runtime_id: "runtime-1".into(),
                    },
                    generation: 7,
                    remote_task_id: uuid::Uuid::new_v4().to_string(),
                },
                agent_id: "agent-1".into(),
                issue_id: "issue-1".into(),
                flow_run_id: "flow-1".into(),
                flow_node_id: "dev".into(),
                flow_node_run_id: Some("node-run-1".into()),
                flow_round: 1,
                content: command.content.clone(),
                output_schema: None,
                node_rules: NodeRules::default(),
                inputs: Vec::new(),
                inputs_required: false,
                // A manual launch must not auto-submit even an opt-in task.
                auto_execute: Some(true),
                project_id: Some("remote-project".into()),
            },
            calls: Mutex::new(Vec::new()),
            releases: Mutex::new(0),
            automatic_claims: Mutex::new(0),
            cancel_after: None,
            lose_on_resume: false,
            resume_requests: Mutex::new(Vec::new()),
            refuse_claim: false,
            refuse_register: false,
            refuse_start: false,
            registered: OnceLock::new(),
            intent: OnceLock::new(),
            verify_unavailable: false,
            reply: SubmissionReply::Accepted,
            task_live: None,
            node: None,
            release_ok: false,
            releases_with_output: Mutex::new(Vec::new()),
            prepared: Mutex::new(Vec::new()),
            inputs_error: None,
            failures: Mutex::new(Vec::new()),
        }
    }

    fn release_count(&self) -> usize {
        *self.releases.lock().unwrap()
    }

    /// The gateway methods invoked so far, in order.
    fn trail(&self) -> String {
        self.calls.lock().unwrap().join(" ")
    }

    fn check_target(&self, target: &Target) {
        let expected = &self.claim.target;
        assert_eq!(target.scope, expected.scope);
        assert_eq!(target.generation, expected.generation);
        assert_eq!(target.remote_task_id, expected.remote_task_id);
    }

    fn task(&self) -> &DeliveryTask {
        &self.registered.get().expect("not registered").2
    }

    fn reopen(&self) -> Option<DeliveryRecord> {
        let task = self.task();
        DeliveryStore::open(&self.paths)
            .unwrap()
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
    }

    /// The preview is independent of the prompt edited in the composer.
    fn execute(
        self: &Arc<Self>,
        app: &App,
        command: CreateConversationTaskCommand,
        mode: LaunchMode,
        preview: Option<&str>,
    ) -> anyhow::Result<Outcome> {
        let result = run(
            app,
            self.claim.target.clone(),
            mode,
            &command,
            preview.unwrap_or(&command.content),
            self.clone(),
            |worker, initial, _, _, _| {
                // An execution with inputs prepares them between claim and registration.
                let prepare = if self.claim.inputs_required {
                    "prepare "
                } else {
                    ""
                };
                assert_eq!(
                    self.trail(),
                    format!("ready claim {prepare}register start live")
                );
                let (task_id, run_id, task) = self.registered.get().unwrap();
                assert_eq!(&initial.task_id, task_id);
                assert_eq!(&initial.id, run_id);
                assert_eq!(initial.task_uuid.as_ref(), Some(&task.owner.task_uuid));
                assert_eq!(initial.uuid.as_ref(), Some(&task.owner.run_uuid));
                assert!(!self.paths.repo_root.join("wire-prompt.json").exists());
                (worker, ())
            },
        );
        if self.trail().contains("claim") {
            assert_eq!(
                *self.automatic_claims.lock().unwrap(),
                usize::from(mode == LaunchMode::Automatic)
            );
        }
        if let Some((task_id, ..)) = self.registered.get() {
            close_fixture(&self.paths, task_id).unwrap();
        }
        result
    }
}

impl Gateway for Remote {
    fn ready(&self, target: &Target) -> anyhow::Result<()> {
        self.check_target(target);
        let mut calls = self.calls.lock().unwrap();
        if calls.is_empty() {
            calls.push("ready");
        }
        anyhow::ensure!(self.admission != Admission::Offline, "offline");
        Ok(())
    }

    fn claim_queued(&self, target: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        self.check_target(target);
        self.calls.lock().unwrap().push("claim");
        if self.refuse_claim {
            return Err(LaunchError::NotClaimable.into());
        }
        let mut claim = self.claim.clone();
        if self.admission == Admission::WrongTarget {
            claim.target.remote_task_id = uuid::Uuid::new_v4().to_string();
        }
        Ok(claim)
    }

    fn claim_queued_auto(&self, target: &Target) -> anyhow::Result<Claim> {
        *self.automatic_claims.lock().unwrap() += 1;
        self.claim_queued(target, None)
    }

    fn wait_for_resume(
        &self,
        target: &Target,
        task: &DeliveryTask,
        run: &RunState,
        mode: LaunchMode,
    ) -> Option<ResumeRequest> {
        self.check_target(target);
        assert_eq!(task, self.task());
        assert_eq!(run.uuid.as_ref(), Some(&task.owner.run_uuid));
        assert!(crate::app::is_run_continuable(run));
        assert!(
            mode == LaunchMode::Manual || run.pause_reason == Some(PauseReason::ProcessInterrupted)
        );
        self.calls.lock().unwrap().push("wait");
        self.resume_requests
            .lock()
            .unwrap()
            .pop()
            .or_else(|| self.lose_on_resume.then_some(ResumeRequest::Continue))
    }

    fn may_report(&self, target: &Target) -> bool {
        self.check_target(target);
        !self
            .cancel_after
            .is_some_and(|call| self.calls.lock().unwrap().contains(&call))
    }

    fn release(&self, target: &Target) -> bool {
        self.check_target(target);
        *self.releases.lock().unwrap() += 1;
        true
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        self.check_target(target);
        let mut expected = delivery_claim(&self.paths, run);
        expected.remote_task_id = target.remote_task_id.clone();
        assert_eq!(task, &expected);
        assert_eq!(run.execution.remote_managed, Some(true));
        if self.refuse_register {
            self.calls.lock().unwrap().push("register");
            return false;
        }
        self.registered
            .set((run.task_id.clone(), run.id.clone(), task.clone()))
            .unwrap();
        self.calls.lock().unwrap().push("register");
        true
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        self.check_target(target);
        assert_eq!(task, self.task());
        assert!(!self.paths.repo_root.join("wire-prompt.json").exists());
        assert!(!self.paths.repo_root.join("wire-prompts.jsonl").exists());
        self.calls.lock().unwrap().push("start");
        !self.refuse_start
    }

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        self.check_target(target);
        assert_eq!(task, self.task());
        assert_eq!(schema, self.claim.output_schema.as_deref());
        let mut calls = self.calls.lock().unwrap();
        if calls.last() == Some(&"start") {
            calls.push("live");
        }
        self.admission != Admission::LostAfterStart
            && !(self.lose_on_resume && calls.contains(&"wait"))
    }

    fn upload(&self, _: &Target, _: UploadRequest<'_>) -> UploadReply {
        self.calls.lock().unwrap().push("upload");
        UploadReply::Unknown
    }

    fn create_defect(
        &self,
        target: &Target,
        request: CreateDefectRequest<'_>,
    ) -> CreateDefectReply {
        self.check_target(target);
        assert_eq!(request.task, self.task());
        assert_eq!(request.ordinal, 0);
        assert_eq!(request.defect.title, "Fixture defect");
        self.calls.lock().unwrap().push("create");
        CreateDefectReply::Confirmed(DefectConfirmation {
            task: request.task.clone(),
            revision: request.revision,
            operation_id: request.operation_id,
            ordinal: request.ordinal,
            defect_id: uuid::Uuid::new_v4(),
        })
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        self.check_target(target);
        assert_eq!(request.task, self.task());
        let persisted = self.reopen().unwrap();
        assert_eq!(persisted.task, *request.task);
        assert_eq!(persisted.revision, request.revision);
        let mut expected = persisted.draft.clone().unwrap();
        if let Delivery::Fail {
            defects, bug_ids, ..
        } = &mut expected
            && !defects.is_empty()
        {
            let [crate::multica_delivery::local::CreatedFact::Defect { defect_id, .. }] =
                persisted.created.0.as_slice()
            else {
                panic!("the confirmed defect must be durable before the conclusion");
            };
            defects.clear();
            bug_ids.push(uuid::Uuid::parse_str(defect_id).unwrap());
        }
        assert_eq!(&expected, request.delivery);
        // The conclusion is sent only while the row says so and names this step.
        let sending = persisted.submission.clone();
        assert_eq!(sending.state, SubmissionState::Sending);
        assert_eq!(sending.step, Some(SubmissionStep::Conclusion));
        self.intent.set(sending).expect("duplicate submission");
        self.calls.lock().unwrap().push("send");
        self.reply
    }

    fn task_live(&self, target: &Target) -> Option<bool> {
        self.check_target(target);
        self.calls.lock().unwrap().push("task_live");
        self.task_live
    }

    fn node_state(&self, target: &Target, task: &DeliveryTask) -> Option<Option<NodeState>> {
        self.check_target(target);
        assert_eq!(task, self.task());
        self.calls.lock().unwrap().push("node");
        self.node.clone()
    }

    fn pause(&self) {
        self.calls.lock().unwrap().push("pause");
    }

    fn release_with_output(&self, target: &Target, output: &str) -> bool {
        self.check_target(target);
        self.releases_with_output
            .lock()
            .unwrap()
            .push(output.to_owned());
        self.calls.lock().unwrap().push("complete");
        self.release_ok
    }

    fn prepare_inputs(
        &self,
        target: &Target,
        dir: &crate::multica_delivery::local::InputDir,
        inputs: &[InputFile],
    ) -> Result<(), InputsError> {
        self.check_target(target);
        self.calls.lock().unwrap().push("prepare");
        assert_eq!(inputs, self.claim.inputs.as_slice());
        self.prepared.lock().unwrap().push(dir.path().to_path_buf());
        if let Some(error) = self.inputs_error {
            return Err(error);
        }
        // Stand in for the download: every input lands under its name, sized as named.
        for input in inputs {
            dir.write(&input.name, input.bytes, &mut input.id.as_bytes())?;
        }
        Ok(())
    }

    fn fail(&self, target: &Target, task: &DeliveryTask, error: &str, reason: &str) -> bool {
        self.check_target(target);
        assert_eq!(task, self.task());
        assert!(!error.trim().is_empty(), "the report names what stopped");
        self.failures
            .lock()
            .unwrap()
            .push((error.to_owned(), reason.to_owned()));
        self.calls.lock().unwrap().push("fail");
        true
    }

    fn verify(
        &self,
        target: &Target,
        request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        self.check_target(target);
        assert_eq!(request.task, self.task());
        self.calls.lock().unwrap().push("verify");
        if self.verify_unavailable {
            return Err(VerificationError::Unavailable);
        }
        Ok(VerificationEvidence {
            task: request.task.clone(),
            revision: request.revision,
            bindings: request
                .references
                .iter()
                .map(|reference| ResourceBinding {
                    reference: *reference,
                    issue_id: self.claim.issue_id.clone(),
                })
                .collect(),
        })
    }
}

fn configured_remote(
    fixture: &str,
    command: CreateConversationTaskCommand,
    configure: impl FnOnce(&mut Remote),
) -> (
    tempfile::TempDir,
    App,
    CreateConversationTaskCommand,
    Arc<Remote>,
) {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, fixture, false);
    let mut remote = Remote::new(&app, &command);
    configure(&mut remote);
    let remote = Arc::new(remote);
    (temp, app, command, remote)
}

fn execute_automatic(
    fixture: &str,
    configure: impl FnOnce(&mut Remote),
) -> (tempfile::TempDir, Arc<Remote>, Outcome) {
    let (temp, app, command, remote) = configured_remote(fixture, direct_command(), configure);
    let outcome = remote
        .execute(&app, command, LaunchMode::Automatic, None)
        .unwrap();
    (temp, remote, outcome)
}

fn is_invalid_claim(result: &anyhow::Result<Outcome>) -> bool {
    matches!(
        result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<StoreError>()),
        Some(StoreError::InvalidClaim)
    )
}

#[test]
fn automatic_runtime_failure_reports_once_instead_of_waiting() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery-error", direct_command(), |_| {});
    let result = remote.execute(&app, command, LaunchMode::Automatic, None);
    if let Ok(outcome) = &result {
        assert_ne!(
            (outcome.run.status, outcome.run.outcome),
            (RunStatus::Completed, Some(RunOutcome::Success))
        );
    }
    assert_eq!(
        remote.release_count(),
        0,
        "a started execution is never released"
    );
    assert_eq!(remote.trail(), "ready claim register start live fail");
    let reasons: Vec<String> = remote
        .failures
        .lock()
        .unwrap()
        .iter()
        .map(|(_, reason)| reason.clone())
        .collect();
    // A technical failure the server does not retry on its own.
    assert_eq!(reasons, ["agent_error.unknown"]);
}

#[test]
fn managed_resume_error_drops_observer_before_reporting_failure() {
    struct Observer<'a>(&'a Remote);
    impl Drop for Observer<'_> {
        fn drop(&mut self) {
            self.0.calls.lock().unwrap().push("drop_observer");
        }
    }

    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |r| {
            r.resume_requests
                .get_mut()
                .unwrap()
                .push(ResumeRequest::Continue);
        });
    let result = run(
        &app,
        remote.claim.target.clone(),
        LaunchMode::Manual,
        &command,
        &command.content,
        remote.clone(),
        |worker, initial, _, _, _| {
            worker
                .run_pause(
                    &initial.task_id,
                    &initial.id,
                    PauseReason::ProcessInterrupted,
                )
                .unwrap();
            // A competing continuation makes the real foreground resume return Err.
            let lease =
                FixedRunContinueLease::acquire(&worker, &initial.task_id, &initial.id).unwrap();
            (worker, (Observer(&remote), lease))
        },
    );
    close_fixture(&app.paths, &remote.registered.get().unwrap().0).unwrap();
    let error = result.err().expect("the competing resume must be rejected");
    assert_eq!(
        normalize_runtime_error(&error).code_str(),
        "runtime.continue-already-active"
    );
    assert_eq!(
        remote.failures.lock().unwrap().as_slice(),
        &[(
            "execution did not finish".to_owned(),
            "agent_error.unknown".to_owned()
        )]
    );
    assert_eq!(
        remote.trail(),
        "ready claim register start live wait drop_observer fail"
    );
}

#[test]
fn recoverable_pauses_wait_and_never_fail_a_stopped_or_revoked_task() {
    // Stop after the launch acknowledgement but before the provider starts. The
    // canonical pause fences the initial dispatch, so no timing or sleep is needed.
    for (mode, reason, lose_on_resume) in [
        (LaunchMode::Manual, PauseReason::RuntimeAbnormal, false),
        (LaunchMode::Manual, PauseReason::ProcessInterrupted, true),
        (
            LaunchMode::Automatic,
            PauseReason::ProcessInterrupted,
            false,
        ),
        (LaunchMode::Automatic, PauseReason::ProcessInterrupted, true),
    ] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery", direct_command(), |r| {
                r.lose_on_resume = lose_on_resume;
            });
        let outcome = run(
            &app,
            remote.claim.target.clone(),
            mode,
            &command,
            &command.content,
            remote.clone(),
            |worker, initial, _, _, _| {
                worker
                    .run_pause(&initial.task_id, &initial.id, reason)
                    .unwrap();
                (worker, ())
            },
        )
        .unwrap();
        close_fixture(&app.paths, &outcome.run.task_id).unwrap();
        assert_eq!(outcome.run.status, RunStatus::Paused);
        assert_eq!(outcome.run.pause_reason, Some(reason));
        assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
        assert_eq!(remote.trail(), "ready claim register start live wait");
        assert_eq!(remote.release_count(), 0);
        assert!(remote.failures.lock().unwrap().is_empty());
    }
}

#[test]
fn stopped_managed_direct_can_identify_the_exact_attempt_for_composer_resume() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let outcome = run(
        &app,
        remote.claim.target.clone(),
        LaunchMode::Manual,
        &command,
        &command.content,
        remote.clone(),
        |worker, initial, _, _, _| {
            worker
                .run_pause(
                    &initial.task_id,
                    &initial.id,
                    PauseReason::ProcessInterrupted,
                )
                .unwrap();
            (worker, ())
        },
    )
    .unwrap();
    let stopped = &outcome.run;
    assert_eq!(stopped.status, RunStatus::Paused);
    assert_eq!(stopped.execution.remote_managed, Some(true));
    let offer = app
        .runtime_resume_offer_for_run(stopped)
        .expect("the managed Direct attempt must be addressable");
    assert_eq!(offer.source_identity.run_uuid, outcome.task.owner.run_uuid);
    assert_eq!(
        offer.source_identity.task_uuid,
        outcome.task.owner.task_uuid
    );
    assert_eq!(
        offer.locator.attempt_id,
        *stopped.current_attempt.as_ref().unwrap()
    );
    let mut local = stopped.clone();
    local.execution.remote_managed = Some(false);
    assert!(app.runtime_resume_offer_for_run(&local).is_none());
    // The offer identifies a pause but does not itself confer remote authority.
    assert!(app.run_for_continue(&stopped.task_id, &stopped.id).is_err());
    close_fixture(&app.paths, &stopped.task_id).unwrap();
}

#[test]
fn stopped_before_acp_reference_rejects_input_without_losing_the_pause() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let (started, ack) = std::sync::mpsc::channel();
    let result = run(
        &app,
        remote.claim.target.clone(),
        LaunchMode::Manual,
        &command,
        &command.content,
        remote.clone(),
        |worker, initial, _, _, _| {
            let paused = worker
                .run_pause(
                    &initial.task_id,
                    &initial.id,
                    PauseReason::ProcessInterrupted,
                )
                .unwrap();
            let offer = worker.runtime_resume_offer_for_run(&paused).unwrap();
            remote
                .resume_requests
                .lock()
                .unwrap()
                .push(ResumeRequest::WithInput {
                    offer,
                    input: crate::app::runtime_resume::RuntimeResumeInput {
                        prompt_id: Some("resume-before-session".into()),
                        input: Some("继续".to_string().into()),
                        ..Default::default()
                    },
                    started,
                });
            (worker, ())
        },
    );
    assert!(ack.try_recv().unwrap().is_err());
    let (task, run_id, _) = remote.registered.get().unwrap();
    assert_eq!(
        app.run_status(task, run_id).unwrap().status,
        RunStatus::Paused
    );
    assert!(remote.failures.lock().unwrap().is_empty());
    assert_eq!(result.unwrap().run.status, RunStatus::Paused);
    assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
}

#[test]
fn stopped_direct_resumes_with_the_composer_message_and_keeps_submission_mode() {
    use crate::app::runtime_resume::{RuntimeResumeBoundary, RuntimeResumeInput};
    for mode in [LaunchMode::Manual, LaunchMode::Automatic] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery-follow-up", direct_command(), |r| {
                r.claim.node_rules.require_output = true
            });
        let (started, ack) = std::sync::mpsc::channel();
        let (rejected, refusal) = std::sync::mpsc::channel();
        let message = "继续，补充测试后再提交";
        let outcome = run(
            &app,
            remote.claim.target.clone(),
            mode,
            &command,
            &command.content,
            remote.clone(),
            |worker, initial, _, _, _| {
                let paused = worker
                    .run_pause(
                        &initial.task_id,
                        &initial.id,
                        PauseReason::ProcessInterrupted,
                    )
                    .unwrap();
                super::delivery_support::prepare_paused_worker(&worker, &paused);
                let offer = worker.runtime_resume_offer_for_run(&paused).unwrap();
                let mut stale = offer.clone();
                stale.boundary = RuntimeResumeBoundary::RunExecution {
                    revision: paused.execution.revision + 1,
                };
                let request = |offer, text: &str, started| ResumeRequest::WithInput {
                    offer,
                    input: RuntimeResumeInput {
                        prompt_id: Some("resume-input".into()),
                        input: Some(text.to_owned().into()),
                        ..Default::default()
                    },
                    started,
                };
                // pop() observes the stale send first. It must not consume the live pause.
                remote.resume_requests.lock().unwrap().extend([
                    request(offer, message, started),
                    request(stale, "outdated instruction", rejected),
                ]);
                (worker, ())
            },
        )
        .unwrap();
        close_fixture(&app.paths, &outcome.run.task_id).unwrap();
        assert!(refusal.try_recv().unwrap().is_err());
        let launched = ack
            .try_recv()
            .expect("worker launch acknowledgement")
            .unwrap();
        assert_eq!(launched.status, RunStatus::Running);
        assert_eq!(launched.uuid, outcome.run.uuid);
        assert_eq!(
            outcome.run.outcome,
            Some(RunOutcome::Success),
            "{:?}",
            outcome.run.pause_reason
        );
        let wire = std::fs::read_to_string(app.paths.repo_root.join("wire-prompt.json")).unwrap();
        assert!(wire.contains(message) && wire.contains(SECTION));
        assert!(!wire.contains("outdated instruction"));
        let record = outcome.record.expect("delivery from the resumed prompt");
        assert!(record.draft.is_some());
        assert_eq!(record.source.prompt_id, "resume-input");
        assert_eq!(
            record.submission.state,
            if mode == LaunchMode::Automatic {
                SubmissionState::Accepted
            } else {
                SubmissionState::None
            }
        );
        assert!(remote.failures.lock().unwrap().is_empty());
        assert_eq!(
            remote
                .trail()
                .split_whitespace()
                .filter(|step| *step == "claim")
                .count(),
            1
        );
    }
}

#[test]
fn managed_direct_consumes_queued_input_before_delivery() {
    use crate::acp::prompt_queue::{enqueue_prompt, load_prompt_queue};
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery-follow-up", direct_command(), |r| {
            r.claim.node_rules.require_output = true;
        });
    let message = "Please add a regression test";
    let queued = OnceLock::new();
    let outcome = run(
        &app,
        remote.claim.target.clone(),
        LaunchMode::Automatic,
        &command,
        &command.content,
        remote.clone(),
        |worker, initial, _, _, _| {
            assert_eq!(initial.status, RunStatus::Running);
            let cursor = initial.current_execution_locator().unwrap();
            let dir = worker.paths.attempt_dir(
                &initial.task_id,
                &initial.id,
                &cursor.round_id,
                &cursor.node_id,
                &cursor.attempt_id,
            );
            let item = enqueue_prompt(&dir, message.to_owned(), vec![]).unwrap();
            queued.set((dir, item.prompt_id)).unwrap();
            (worker, ())
        },
    )
    .unwrap();
    close_fixture(&app.paths, &outcome.run.task_id).unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let (dir, prompt_id) = queued.into_inner().unwrap();
    assert!(
        load_prompt_queue(&dir).unwrap().items.is_empty(),
        "queue not consumed"
    );
    let wire = std::fs::read_to_string(app.paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains(message) && wire.contains(SECTION));
    let record = outcome.record.unwrap();
    assert_eq!(record.source.prompt_id, prompt_id);
    assert_eq!(record.submission.state, SubmissionState::Accepted);
    assert!(remote.failures.lock().unwrap().is_empty());
}

#[test]
fn managed_direct_does_not_dispatch_held_input_or_wake_a_pause() {
    use crate::acp::prompt_queue::{
        DispatchMode, enqueue_prompt, load_prompt_queue, set_dispatch_mode,
    };
    for paused in [true, false] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery", direct_command(), |_| {});
        let queued = OnceLock::new();
        let outcome = run(
            &app,
            remote.claim.target.clone(),
            LaunchMode::Manual,
            &command,
            &command.content,
            remote.clone(),
            |worker, initial, _, _, _| {
                let cursor = initial.current_execution_locator().unwrap();
                let dir = worker.paths.attempt_dir(
                    &initial.task_id,
                    &initial.id,
                    &cursor.round_id,
                    &cursor.node_id,
                    &cursor.attempt_id,
                );
                let item = enqueue_prompt(&dir, "held message".to_string(), vec![]).unwrap();
                if paused {
                    worker
                        .run_pause(
                            &initial.task_id,
                            &initial.id,
                            PauseReason::ProcessInterrupted,
                        )
                        .unwrap();
                } else {
                    set_dispatch_mode(&dir, DispatchMode::Manual).unwrap();
                }
                queued.set((dir, item)).unwrap();
                (worker, ())
            },
        )
        .unwrap();
        close_fixture(&app.paths, &outcome.run.task_id).unwrap();
        let (dir, item) = queued.into_inner().unwrap();
        assert_eq!(load_prompt_queue(&dir).unwrap().items, [item]);
        assert_eq!(outcome.run.status == RunStatus::Paused, paused);
        assert!(!outcome.record.is_some_and(|row| row.draft.is_some()));
        assert!(remote.failures.lock().unwrap().is_empty());
    }
}

#[test]
fn automatic_claim_requires_an_explicit_opt_in_and_remote_project() {
    for (flag, project) in [
        (None, Some("project")),
        (Some(false), Some("project")),
        (Some(true), None),
        (Some(true), Some("  ")),
    ] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery", direct_command(), |r| {
                r.claim.auto_execute = flag;
                r.claim.project_id = project.map(str::to_owned);
            });
        assert!(is_invalid_claim(&remote.execute(
            &app,
            command,
            LaunchMode::Automatic,
            None
        )));
        assert_eq!(remote.trail(), "ready claim");
        assert_eq!(remote.release_count(), 1);
        assert!(remote.registered.get().is_none());
    }
}

#[test]
fn cancellation_between_verification_and_send_fences_conclusion_and_failure() {
    let (_temp, remote, outcome) =
        execute_automatic("direct-delivery-fail", |r| r.cancel_after = Some("verify"));
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert_eq!(remote.trail(), "ready claim register start live verify");
    assert!(remote.intent.get().is_none());
    assert!(remote.failures.lock().unwrap().is_empty());
}

/// The server retries six reasons automatically and its own `timeout` is one of them.
/// A killed run is an Agent timeout; every other technical failure is an unknown error.
#[test]
fn failure_reason_keeps_local_failures_out_of_the_retried_timeout() {
    for (outcome, reason) in [
        (Some(RunOutcome::Killed), "agent_error.agent_timeout"),
        (Some(RunOutcome::Failure), "agent_error.unknown"),
        (Some(RunOutcome::Success), "agent_error.unknown"),
        (None, "agent_error.unknown"),
    ] {
        assert_eq!(failure_reason(outcome), reason);
        assert_ne!(failure_reason(outcome), "timeout");
    }
}

#[test]
fn manual_runs_leave_every_conclusion_in_the_original_session_without_submission() {
    for (fixture, command) in [
        ("direct-delivery", direct_command()),
        ("delivery-workflow", single_worker_command(None)),
        ("direct-delivery-fail", direct_command()),
        ("direct-delivery-fail-defects", direct_command()),
        ("direct-delivery-blocked", direct_command()),
    ] {
        // The Workflow fixture targets a free-output node; the others take bare conclusions.
        let (_temp, app, command, remote) = configured_remote(fixture, command, |remote| {
            remote.claim.node_rules.require_output = fixture == "delivery-workflow";
        });
        let outcome = remote
            .execute(&app, command, LaunchMode::Manual, None)
            .unwrap();
        assert_eq!(outcome.run.status, RunStatus::Completed, "{fixture}");
        assert_eq!(outcome.run.outcome, Some(RunOutcome::Success), "{fixture}");
        let record = outcome.record.unwrap();
        assert_eq!(remote.reopen().unwrap(), record, "{fixture}");
        assert_eq!(record.task, outcome.task);
        assert_eq!(record.source.locator.task_id, outcome.run.task_id);
        assert_eq!(record.source.locator.run_id, outcome.run.id);
        assert_eq!(record.revision, 2);
        assert_eq!(record.submission.state, SubmissionState::None, "{fixture}");
        assert!(!record.stale_after_change);
        assert_eq!(remote.release_count(), 0);
        assert_eq!(
            remote.trail(),
            "ready claim register start live",
            "{fixture}"
        );
        match (fixture, record.draft) {
            ("direct-delivery" | "delivery-workflow", Some(Delivery::Pass { .. })) => {}
            ("direct-delivery-fail", Some(Delivery::Fail { bug_ids, .. })) => {
                assert_eq!(bug_ids.len(), 1)
            }
            ("direct-delivery-fail-defects", Some(Delivery::Fail { defects, .. })) => {
                assert_eq!(defects.len(), 1)
            }
            ("direct-delivery-blocked", Some(Delivery::Blocked { .. })) => {}
            (_, draft) => panic!("{fixture}: unexpected draft {draft:?}"),
        }
    }
}

/// The automatic entry submits the draft its own Run published and reports the
/// durable submission back. The claimed task is never released on this path.
fn assert_submitted(fixture: &str, command: CreateConversationTaskCommand, node: Option<&str>) {
    // The Workflow fixture writes its node name as a note. A node takes a note
    // without field definitions only when it requires a written result.
    let (_temp, app, command, remote) = configured_remote(fixture, command, |remote| {
        remote.claim.node_rules.require_output = node.is_some();
    });
    let outcome = remote
        .execute(&app, command, LaunchMode::Automatic, None)
        .unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert_eq!(remote.release_count(), 0);
    assert_eq!(&outcome.task, remote.task());
    let record = outcome.record.unwrap();
    assert_eq!(record.task, outcome.task);
    assert_eq!(record.revision, 2);
    assert_eq!(record.source.run_uuid, outcome.task.owner.run_uuid);
    assert_eq!(record.source.locator.run_id, outcome.run.id);
    assert_eq!(record.source.locator.task_id, outcome.run.task_id);
    if let Some(node) = node {
        assert_eq!(record.source.locator.node_id, node);
    }
    assert_eq!(
        record.draft,
        Some(Delivery::Pass {
            fields: Default::default(),
            note: node.map(str::to_string),
        })
    );
    assert_eq!(record.submission.state, SubmissionState::Accepted);
    // Settlement clears the stopped step once the submission completed.
    assert_eq!(record.submission.step, None);
    assert_eq!(record.submission.detail, None);
    assert_eq!(remote.reopen().unwrap().submission, record.submission);
    assert_eq!(remote.trail(), "ready claim register start live send");
}

#[test]
fn automatic_direct_and_workflow_runs_submit_the_published_delivery() {
    assert_submitted("direct-delivery", direct_command(), None);
    assert_submitted(
        "delivery-workflow",
        single_worker_command(None),
        Some("dev"),
    );
}

#[test]
fn offline_or_wrong_target_stops_before_registration_and_start() {
    for (admission, expected) in [
        (Admission::Offline, "ready"),
        (Admission::WrongTarget, "ready claim"),
    ] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery", direct_command(), |remote| {
                remote.admission = admission;
            });
        assert!(
            remote
                .execute(&app, command, LaunchMode::Manual, None)
                .is_err()
        );
        assert_eq!(remote.trail(), expected);
        assert!(remote.registered.get().is_none());
        assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
    }
}

/// A target whose queue reservation is still held is refused before the gateway
/// is consulted, and nothing is released.
#[test]
fn reserved_queued_target_is_refused_before_the_gateway() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let held = DeliveryStore::open(&app.paths)
        .unwrap()
        .reserve_queued(
            &remote.claim.target.scope,
            &remote.claim.target.remote_task_id,
        )
        .unwrap();
    let error = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .err()
        .expect("a target with a held reservation is refused");
    assert!(
        matches!(
            error.downcast_ref::<StoreError>(),
            Some(StoreError::Conflict)
        ),
        "{error:#}"
    );
    assert!(remote.trail().is_empty());
    assert_eq!(remote.release_count(), 0);
    assert!(remote.registered.get().is_none());
    drop(held);
}

/// A claimed task that was never confirmed started goes back to the remote
/// queue. One that was never claimed, or whose start was confirmed, is not.
#[test]
fn claimed_task_is_released_only_between_claim_and_confirmed_start() {
    for (refusal, releases, calls) in [
        (Refusal::Claim, 0, "ready claim"),
        (Refusal::Content, 1, "ready claim"),
        (Refusal::Register, 1, "ready claim register"),
        (Refusal::Start, 0, "ready claim register start"),
    ] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery", direct_command(), |remote| {
                refusal.apply(remote);
            });
        let result = remote.execute(&app, command, LaunchMode::Manual, None);
        let expected = match refusal {
            Refusal::Claim => LaunchError::NotClaimable,
            Refusal::Content => LaunchError::TaskChanged,
            Refusal::Register => LaunchError::RegistrationFailed,
            Refusal::Start => LaunchError::StartUnconfirmed,
        };
        assert_eq!(
            result.err().unwrap().downcast_ref::<LaunchError>(),
            Some(&expected)
        );
        assert_eq!(remote.release_count(), releases, "{refusal:?}");
        assert_eq!(remote.trail(), calls, "{refusal:?}");
        assert_eq!(
            remote.registered.get().is_some(),
            matches!(refusal, Refusal::Start),
            "{refusal:?}"
        );
        assert!(remote.intent.get().is_none());
        assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
    }
}

#[test]
fn claim_lost_after_the_confirmed_start_keeps_the_registered_run_without_execution() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |remote| {
            remote.admission = Admission::LostAfterStart
        });
    let result = run(
        &app,
        remote.claim.target.clone(),
        LaunchMode::Manual,
        &command,
        &command.content,
        remote.clone(),
        |_, _, _, _, _| -> (App, ()) {
            panic!("a failed delivery binding cannot return a locator")
        },
    );
    assert!(is_invalid_claim(&result), "{:?}", result.as_ref().err());
    assert_eq!(remote.trail(), "ready claim register start live");
    assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
    assert!(remote.intent.get().is_none());
    // The confirmed start already named this local pair: the binding failure
    // must leave it readable and not successful.
    let (task_id, run_id, registered) = remote.registered.get().unwrap();
    let task = read_json::<crate::runtime::TaskState>(&app.paths.task_file(task_id)).unwrap();
    let run = read_json::<RunState>(&app.paths.run_file(task_id, run_id)).unwrap();
    assert_eq!(task.uuid.as_ref(), Some(&registered.owner.task_uuid));
    assert_eq!(run.uuid.as_ref(), Some(&registered.owner.run_uuid));
    assert_ne!(run.status, RunStatus::Running);
    assert_ne!(run.outcome, Some(RunOutcome::Success));
}

/// An automatic execution owes the server a conclusion. When the Run succeeds with
/// nothing it could submit, the entry ends the task as a technical failure exactly
/// once, with the reason the server does not retry; the Run itself stays a success.
fn assert_preparation_failure(
    fixture: &str,
    command: CreateConversationTaskCommand,
    configure: impl FnOnce(&mut Remote),
    diagnostic: &str,
    reason: &str,
) {
    let (_temp, app, command, remote) = configured_remote(fixture, command, configure);
    let outcome = remote
        .execute(&app, command, LaunchMode::Automatic, None)
        .unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(&record.task, remote.task());
    assert!(record.draft.is_none(), "a result was published after all");
    assert_eq!(record.submission.state, SubmissionState::None);
    assert_eq!(remote.reopen().unwrap(), record);
    assert_eq!(remote.trail(), "ready claim register start live fail");
    let failures = remote.failures.lock().unwrap();
    let [(error, failure_reason)] = failures.as_slice() else {
        panic!("expected one failure report, got {failures:?}");
    };
    assert_eq!(failure_reason, reason);
    assert_eq!(error, diagnostic);
    assert!(remote.intent.get().is_none());
    assert_eq!(remote.release_count(), 0);
}

#[test]
fn automatic_run_without_a_result_reports_an_empty_output_failure_once() {
    assert_preparation_failure(
        "role-command",
        direct_command(),
        |_| {},
        "[delivery.missing_result]",
        "agent_error.empty_or_unparseable_output",
    );
}

#[test]
fn automatic_run_reports_nonfile_result() {
    assert_preparation_failure(
        "direct-delivery-nonfile",
        direct_command(),
        |_| {},
        "[delivery.invalid_result]",
        "agent_error.empty_or_unparseable_output",
    );
}

fn require_pass_rate(remote: &mut Remote) {
    remote.claim.output_schema =
        Some(br#"[{"key":"pass_rate","type":"number","required":true}]"#.to_vec());
}

#[test]
fn automatic_run_reports_the_missing_schema_field() {
    assert_preparation_failure(
        "delivery-workflow",
        single_worker_command(None),
        require_pass_rate,
        "[delivery.schema_mismatch] field=pass_rate",
        "agent_error.empty_or_unparseable_output",
    );
}

#[test]
fn automatic_run_omits_unsafe_schema_keys_from_the_report() {
    assert_preparation_failure(
        "direct-delivery",
        direct_command(),
        |remote| {
            remote.claim.output_schema =
                Some(br#"[{"key":"rate http=422","type":"number","required":true}]"#.to_vec());
        },
        "[delivery.schema_mismatch]",
        "agent_error.empty_or_unparseable_output",
    );
}

#[test]
fn automatic_run_reports_missing_free_output_text() {
    assert_preparation_failure(
        "direct-delivery",
        direct_command(),
        |remote| remote.claim.node_rules.require_output = true,
        "[delivery.missing_note] field=note",
        "agent_error.empty_or_unparseable_output",
    );
}

#[test]
fn automatic_run_reports_node_cannot_fail() {
    assert_preparation_failure(
        "direct-delivery-fail",
        direct_command(),
        |remote| remote.claim.node_rules.can_fail = false,
        "[delivery.node_cannot_fail]",
        "agent_error.empty_or_unparseable_output",
    );
}

#[test]
fn automatic_run_reports_output_too_long() {
    assert_preparation_failure(
        "direct-delivery-long",
        direct_command(),
        |remote| remote.claim.node_rules.require_output = true,
        "[delivery.output_too_long]",
        "agent_error.empty_or_unparseable_output",
    );
}

#[test]
fn automatic_run_reports_a_missing_attachment_as_unknown() {
    assert_preparation_failure(
        "delivery-workflow-shared-absent",
        single_worker_command(None),
        |remote| {
            remote.claim.output_schema = Some(
                br#"[{"key":"report","type":"file"},{"key":"checks","type":"file"}]"#.to_vec(),
            );
        },
        "[delivery.attachment_failed]",
        "agent_error.unknown",
    );
}

/// A manual launch keeps the decision with the user: an empty result is not reported.
#[test]
fn manual_run_without_a_result_reports_nothing() {
    let (_temp, app, command, remote) = configured_remote("role-command", direct_command(), |_| {});
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert!(record.has_missing_result() && record.draft.is_none());
    assert_eq!(record.submission.state, SubmissionState::None);
    assert_eq!(remote.trail(), "ready claim register start live");
    assert!(remote.failures.lock().unwrap().is_empty());
    assert_eq!(remote.release_count(), 0);
}

/// Without output or attachment support the prompt requests only a conclusion.
/// An extra note must be discarded before publication, not rejected or sent.
#[test]
fn node_without_output_publishes_only_a_bare_conclusion() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert!(matches!(
        outcome.record.unwrap().draft,
        Some(Delivery::Pass { fields, note }) if fields.is_empty() && note.is_none()
    ));
    let wire = std::fs::read_to_string(app.paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(
        wire.contains("this node accepts no output, so write no `note` and no `fields`"),
        "{wire}"
    );
    assert!(!wire.contains("`fields` is an object"), "{wire}");
    assert_eq!(remote.trail(), "ready claim register start live");

    // The Workflow fixture always writes a note, even on a node without output.
    assert_submitted("delivery-workflow", single_worker_command(None), None);
}

#[test]
fn manual_run_with_a_missing_schema_field_neither_publishes_nor_reports_failure() {
    let (_temp, app, command, remote) = configured_remote(
        "delivery-workflow",
        single_worker_command(None),
        require_pass_rate,
    );
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert!(
        record.draft.is_none(),
        "output the node refuses was published: {:?}",
        record.draft
    );
    // The Agent did write a result: it was refused, not missing.
    assert!(!record.has_missing_result());
    assert_eq!(record.submission.state, SubmissionState::None);
    assert_eq!(remote.trail(), "ready claim register start live");
    assert!(remote.failures.lock().unwrap().is_empty());
}

/// The server refuses "fail" on a node with a single round. The prompt withholds that
/// choice, and a draft that uses it is never published or sent.
#[test]
fn single_round_node_is_not_offered_fail_and_its_fail_draft_stays_unpublished() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery-fail", direct_command(), |remote| {
            remote.claim.node_rules.can_fail = false;
        });
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert!(
        record.draft.is_none(),
        "refused conclusion published: {:?}",
        record.draft
    );
    assert_eq!(record.submission.state, SubmissionState::None);
    assert_eq!(remote.trail(), "ready claim register start live");
    let wire = std::fs::read_to_string(app.paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains("does not accept `fail`"), "{wire}");
}

/// A node that requires a written result rejects a draft without a note before publication.
#[test]
fn node_requiring_output_rejects_a_draft_without_a_note() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |remote| {
            remote.claim.node_rules.require_output = true;
        });
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert!(
        record.draft.is_none(),
        "noteless draft published: {:?}",
        record.draft
    );
    assert_eq!(remote.trail(), "ready claim register start live");
    let wire = std::fs::read_to_string(app.paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains("must include a nonblank `note`"), "{wire}");
}

/// A conclusion longer than the server accepts is not published either. The node takes
/// a note, so the length is the only rule the draft breaks.
#[test]
fn oversized_output_is_not_published() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery-long", direct_command(), |remote| {
            remote.claim.node_rules.require_output = true;
        });
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert!(record.draft.is_none(), "oversized draft published");
    assert_eq!(remote.trail(), "ready claim register start live");
}

/// With the default rules nothing is withheld: the same fixtures publish as before.
#[test]
fn default_rules_keep_fail_and_noteless_pass_publishable() {
    let (_, _, outcome) = execute_automatic("direct-delivery-fail", |_| {});
    assert!(matches!(
        outcome.record.unwrap().draft,
        Some(Delivery::Fail { .. })
    ));
    let (_, _, outcome) = execute_automatic("direct-delivery", |_| {});
    assert!(matches!(
        outcome.record.unwrap().draft,
        Some(Delivery::Pass { .. })
    ));
}

#[test]
fn direct_checks_the_original_preview_but_executes_the_edited_prompt() {
    let (_temp, app, mut command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let previewed = command.content.clone();
    command.content = "user edit\n\nhandoff\n\nadditional instructions".into();
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, Some(&previewed))
        .unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let blocks: serde_json::Value =
        read_json(&app.paths.repo_root.join("wire-prompt.json")).unwrap();
    let wire = blocks[0]["text"].as_str().unwrap();
    let hidden = format!("\n\n<hidden data-gold-band-hidden=\"true\" title=\"{SECTION}\">");
    let (public, hidden_section) = wire.split_once(&hidden).expect("hidden delivery block");
    assert!(public.contains("user edit\n\nhandoff\n\nadditional instructions"));
    assert!(!public.contains(&previewed));
    assert!(!hidden_section.contains("additional instructions"));
}

#[test]
fn fail_without_proposed_defects_submits_after_verifying_references() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery-fail", |_| {});
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(&record.task, remote.task());
    let Some(Delivery::Fail {
        defects, bug_ids, ..
    }) = record.draft.as_ref()
    else {
        panic!("expected Fail draft, got {:?}", record.draft);
    };
    assert!(defects.is_empty());
    assert_eq!(bug_ids.len(), 1);
    assert_eq!(record.submission.state, SubmissionState::Accepted);
    assert_eq!(record.submission.step, None);
    assert_eq!(
        remote.trail(),
        "ready claim register start live verify send"
    );
}

#[test]
fn automatic_fail_creates_proposed_defects_before_submitting_their_ids() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery-fail-defects", |_| {});
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(&record.task, remote.task());
    let Some(Delivery::Fail { defects, .. }) = record.draft.as_ref() else {
        panic!("expected Fail draft, got {:?}", record.draft);
    };
    assert_eq!(defects.len(), 1);
    assert_eq!(record.submission.state, SubmissionState::Accepted);
    assert_eq!(record.created.0.len(), 1);
    assert_eq!(record, remote.reopen().unwrap());
    assert_eq!(
        remote.trail(),
        "ready claim register start live create send"
    );
}

#[test]
fn blocked_delivery_submits_and_persists_acceptance() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery-blocked", |_| {});
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(&record.task, remote.task());
    assert!(matches!(
        record.draft.as_ref(),
        Some(Delivery::Blocked {
            category: BlockCategory::Upstream,
            ..
        })
    ));
    assert_eq!(record.submission.state, SubmissionState::Accepted);
    assert_eq!(record.submission.step, None);
    assert_eq!(remote.trail(), "ready claim register start live send");
}

/// A stop before any transport is a failed submission the user can find in the
/// pending list, not a lost draft: the execution itself stays successful.
#[test]
fn automatic_submission_failure_keeps_execution_success_and_records_the_stop() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery-fail", |remote| {
        remote.verify_unavailable = true;
    });
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(&record.task, remote.task());
    assert!(matches!(
        record.draft.as_ref(),
        Some(Delivery::Fail { defects, .. }) if defects.is_empty()
    ));
    let submission = &record.submission;
    assert_eq!(submission.state, SubmissionState::Failed);
    assert_eq!(submission.step, Some(SubmissionStep::Verify));
    assert_eq!(submission.detail, Some(Stop::VerificationUnavailable));
    // The entry reloads the canonical record instead of failing the Run.
    assert_eq!(remote.reopen().unwrap().submission, record.submission);
    assert_eq!(remote.trail(), "ready claim register start live verify");
}

/// A validation refusal allows correction; a conflict only checks whether the task ended.
#[test]
fn automatic_validation_rejection_and_conflict_never_fail_or_release_the_task() {
    for (http, trail, replaceable) in [
        (422, "ready claim register start live send", true),
        (409, "ready claim register start live send task_live", false),
    ] {
        let (_temp, remote, outcome) = execute_automatic("direct-delivery", |remote| {
            remote.reply = SubmissionReply::ConclusionRejected {
                http,
                server_code: None,
            };
            remote.task_live = Some(true);
        });
        assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
        assert_eq!(remote.release_count(), 0);
        assert_eq!(remote.trail(), trail, "HTTP {http}");
        assert!(remote.failures.lock().unwrap().is_empty());
        assert!(remote.releases_with_output.lock().unwrap().is_empty());
        let record = outcome.record.unwrap();
        assert_eq!(&record.task, remote.task());
        assert_eq!(record.submission.state, SubmissionState::Failed);
        assert_eq!(record.submission.step, Some(SubmissionStep::Conclusion));
        assert_eq!(
            record.submission.detail,
            Some(Stop::SendRejected {
                http: Some(http),
                server_code: None,
            })
        );
        assert!(record.draft.is_some());
        assert_eq!(record.replaceable(), replaceable, "HTTP {http}");
        assert_eq!(remote.reopen().unwrap(), record);
    }
}

/// A manual launch never reports: a refused conclusion stays with the user. The
/// same row, closed as automatic, is reported exactly once and then left alone.
#[test]
fn manual_launch_leaves_a_refused_conclusion_to_the_user() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert!(remote.failures.lock().unwrap().is_empty());
    // The user's own submission of that draft is refused by the server.
    let store = DeliveryStore::open(&app.paths).unwrap();
    let row = remote.reopen().unwrap();
    let authority = SubmissionAuthority {
        task: row.task.clone(),
        source: row.source.clone(),
        output_schema: row.output_schema.clone(),
        start_confirmed: true,
    };
    let refused = store
        .submit(
            &row.task,
            row.revision,
            || Some(authority.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(
        refused.detail,
        Some(Stop::SendRejected {
            http: None,
            server_code: None,
        })
    );
    let target = remote.claim.target.clone();
    let gateway: Arc<dyn Gateway> = remote.clone();
    // Manual: nothing is reported and the row stays as it stopped.
    assert!(
        close_unfinished(&store, &gateway, &target, &row.task, row.revision, false)
            .unwrap()
            .is_none()
    );
    assert_eq!(remote.reopen().unwrap().submission, refused);
    assert!(remote.failures.lock().unwrap().is_empty());
    // Automatic: one report, then the row is closed where it stopped.
    let (closed, settlement) =
        close_unfinished(&store, &gateway, &target, &row.task, row.revision, true)
            .unwrap()
            .unwrap();
    assert_eq!(settlement, Settlement::RemoteEnded);
    assert_eq!(closed.state, SubmissionState::Failed);
    assert_eq!(closed.step, Some(SubmissionStep::Conclusion));
    assert_eq!(closed.detail, Some(Stop::RemoteEnded));
    assert_eq!(remote.trail(), "ready claim register start live fail");
    assert_eq!(
        *remote.failures.lock().unwrap(),
        [(
            "conclusion rejected".to_owned(),
            "agent_error.unknown".to_owned()
        )]
    );
    // Closed: a second call reports nothing more.
    assert!(
        close_unfinished(&store, &gateway, &target, &row.task, row.revision, true)
            .unwrap()
            .is_none()
    );
    assert_eq!(remote.failures.lock().unwrap().len(), 1);
    assert_eq!(remote.reopen().unwrap().submission, closed);
}

/// An automatic execution whose conclusion's answer was lost is settled against the
/// remote. A node that already holds the conclusion closes the row as accepted,
/// after one read; nothing is reported or released.
#[test]
fn automatic_lost_answer_is_accepted_when_the_node_holds_the_conclusion() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery", |remote| {
        remote.reply = SubmissionReply::Unknown;
        remote.task_live = Some(true);
        remote.node = Some(Some(NodeState {
            task_id: Some(remote.claim.target.remote_task_id.clone()),
            state: "done".into(),
            round: Some(1),
            conclusion: Some("passed".into()),
            ..NodeState::default()
        }));
    });
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(record.submission.state, SubmissionState::Accepted);
    assert_eq!(record.submission.step, None);
    assert_eq!(record.submission.detail, None);
    assert_eq!(
        remote.trail(),
        "ready claim register start live send task_live node"
    );
    assert_eq!(remote.reopen().unwrap().submission, record.submission);
    assert!(remote.failures.lock().unwrap().is_empty());
    assert!(remote.releases_with_output.lock().unwrap().is_empty());
}

#[test]
fn automatic_lost_answer_neither_accepts_nor_releases_another_tasks_result() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery", |remote| {
        remote.reply = SubmissionReply::Unknown;
        remote.task_live = Some(true);
        remote.node = Some(Some(NodeState {
            task_id: Some("replacement-task".into()),
            state: "done".into(),
            round: Some(1),
            conclusion: Some("passed".into()),
            ..NodeState::default()
        }));
        remote.release_ok = true;
    });
    let submission = outcome.record.unwrap().submission;
    assert_eq!(submission.state, SubmissionState::Unknown);
    assert_eq!(submission.detail, Some(Stop::SendUnknown));
    assert_eq!(remote.reopen().unwrap().submission, submission);
    assert_eq!(
        remote.trail(),
        "ready claim register start live send task_live node"
    );
    assert!(remote.failures.lock().unwrap().is_empty());
    assert!(remote.releases_with_output.lock().unwrap().is_empty());
}

/// The same execution with a node that does not hold the conclusion once the window
/// closed: the task is handed back with the summary of what was sent, the row is
/// closed as released, and no failure is reported for a success.
#[test]
fn automatic_lost_answer_releases_the_task_with_a_summary_when_nothing_landed() {
    let (_temp, remote, outcome) = execute_automatic("direct-delivery", |remote| {
        remote.reply = SubmissionReply::Unknown;
        remote.task_live = Some(true);
        remote.node = Some(Some(NodeState {
            state: "running".into(),
            task_id: Some(remote.claim.target.remote_task_id.clone()),
            round: Some(1),
            ..NodeState::default()
        }));
        remote.release_ok = true;
    });
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(record.submission.state, SubmissionState::Unknown);
    assert_eq!(record.submission.detail, Some(Stop::Released));
    // Three reads separated by gateway pauses, then one last status check before release.
    assert_eq!(
        remote.trail(),
        "ready claim register start live send task_live node pause node pause node task_live complete"
    );
    let releases = remote.releases_with_output.lock().unwrap();
    assert_eq!(releases.len(), 1);
    for expected in [
        "结论：通过\n",
        "停在：提交结论\n",
        "停因：delivery.send_unknown\n",
    ] {
        assert!(releases[0].contains(expected), "{}", releases[0]);
    }
    assert!(releases[0].ends_with("请在 Multica 核实后处理。\n"));
    drop(releases);
    assert!(remote.failures.lock().unwrap().is_empty());
    assert_eq!(remote.reopen().unwrap().submission, record.submission);
}

/// A task that names its inputs gets them between the claim and the registration;
/// the prompt names their directory as read-only input, and the directory goes
/// with the execution. A task that names none never asks (every other test here).
#[test]
fn inputs_are_prepared_before_registration_and_named_in_the_prompt() {
    let input = |id: &str, name: &str, bytes: Option<u64>| InputFile {
        id: id.into(),
        name: name.into(),
        bytes,
    };
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |remote| {
            remote.claim.inputs_required = true;
            remote.claim.inputs = vec![
                // Sized as named: the stand-in download writes the ID as the body.
                input("attachment-1", "spec.md", Some(12)),
                input("attachment-2", "report.pdf", None),
            ];
        });
    let outcome = remote
        .execute(&app, command, LaunchMode::Manual, None)
        .unwrap();
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert_eq!(remote.trail(), "ready claim prepare register start live");
    let prepared = remote.prepared.lock().unwrap();
    assert_eq!(prepared.len(), 1);
    let dir = &prepared[0];
    assert!(
        dir.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("inputs-")
    );
    let blocks: serde_json::Value =
        read_json(&app.paths.repo_root.join("wire-prompt.json")).unwrap();
    let text = blocks[0]["text"].as_str().unwrap();
    assert_eq!(text.matches(dir.to_str().unwrap()).count(), 1, "{text}");
    for marker in [
        "Input files of this task (read-only)",
        "upstream deliveries",
        "do not modify them or write into this directory",
    ] {
        assert!(text.contains(marker), "missing {marker}");
    }
    // The execution is over, and so is its input directory.
    assert!(!dir.exists());
}

/// Inputs that cannot be had stop the execution before anything starts; the
/// claimed task goes back to the queue and nothing is registered.
#[test]
fn inputs_that_cannot_be_prepared_release_the_claimed_task() {
    for (error, reason) in [
        (InputsError::NotLoaded, "not_loaded"),
        (InputsError::Unavailable, "unavailable"),
    ] {
        let (_temp, app, command, remote) =
            configured_remote("direct-delivery", direct_command(), |remote| {
                remote.claim.inputs_required = true;
                remote.claim.inputs = vec![InputFile {
                    id: "attachment-1".into(),
                    name: "spec.md".into(),
                    bytes: None,
                }];
                remote.inputs_error = Some(error);
            });
        let result = remote.execute(&app, command, LaunchMode::Manual, None);
        let failure = result.err().expect("no execution without its inputs");
        assert_eq!(
            failure.downcast_ref::<InputsError>(),
            Some(&error),
            "{reason}"
        );
        assert_eq!(remote.trail(), "ready claim prepare");
        assert_eq!(remote.release_count(), 1);
        assert!(remote.registered.get().is_none());
    }
}

#[test]
fn managed_resume_delivery_failed_direct_turn_finishes_without_a_frozen_draft() {
    let (_temp, app, command, remote) =
        configured_remote("direct-delivery", direct_command(), |_| {});
    let (events, received) = std::sync::mpsc::channel();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if let RuntimeLifecycleEvent::AcpTurnFinished {
            turn_id, outcome, ..
        } = event
        {
            events.send((turn_id, outcome)).unwrap();
        }
    }));
    let outcome = run(
        &app,
        remote.claim.target.clone(),
        LaunchMode::Manual,
        &command,
        &command.content,
        remote.clone(),
        |worker, initial, _, _, _| {
            let paused = worker
                .run_pause(
                    &initial.task_id,
                    &initial.id,
                    PauseReason::ProcessInterrupted,
                )
                .unwrap();
            let cursor = paused.current_execution_locator().unwrap();
            let scope = worker
                .arm_remote_resume_delivery(&paused, "resume-input")
                .unwrap();
            // The Run's logical finish is independent of whether a draft could freeze.
            worker
                .notify_prompt_turn_finished(
                    AcpLiveEventContext {
                        task_id: paused.task_id.clone(),
                        task_uuid: paused.task_uuid.clone(),
                        run_id: paused.id.clone(),
                        round_id: cursor.round_id,
                        node_id: cursor.node_id,
                        attempt_id: cursor.attempt_id,
                        outer_node_id: None,
                        outer_attempt_id: None,
                    },
                    Some(crate::app::INITIAL_DIRECT_TURN_ID.into()),
                    crate::app::AcpTurnOutcome::Failed,
                )
                .unwrap();
            assert!(worker.published_delivery(&paused).is_none());
            drop(scope);
            (worker, ())
        },
    )
    .unwrap();
    close_fixture(&app.paths, &outcome.run.task_id).unwrap();
    assert!(outcome.record.is_none());
    assert_eq!(
        received.try_iter().collect::<Vec<_>>(),
        [(
            "resume-input".to_string(),
            crate::app::AcpTurnOutcome::Failed
        )]
    );
}
