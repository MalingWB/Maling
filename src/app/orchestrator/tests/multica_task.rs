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
    Claim, Gateway, Outcome, Target, auto_submittable_draft_for_test, run,
};
use crate::config::RemoteTranscriptOrigin;
use crate::multica_delivery::{
    BlockCategory, DefectSeverity, Delivery, FoundStage, NewDefect,
    local::{
        DeliveryRecord, DeliveryStore, DeliveryTask, PendingScope, ResourceBinding, Stop,
        StoreError, Submission, SubmissionReply, SubmissionRequest, SubmissionState,
        SubmissionStep, VerificationError, VerificationEvidence, VerificationRequest,
    },
};
use crate::storage::GoldBandPaths;
use std::sync::{OnceLock, mpsc};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Ready,
    Offline,
    WrongTarget,
    LostAfterStart,
}

struct Remote {
    admission: Admission,
    paths: GoldBandPaths,
    claim: Claim,
    calls: Mutex<Vec<&'static str>>,
    releases: Mutex<usize>,
    refuse_claim: bool,
    refuse_register: bool,
    registered: OnceLock<(String, String, DeliveryTask)>,
    intent: OnceLock<Submission>,
    reply: SubmissionReply,
    verify_unavailable: bool,
    refuse_start: Option<(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>)>,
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
                flow_round: 1,
                content: command.content.clone(),
                output_schema: None,
            },
            calls: Mutex::new(Vec::new()),
            releases: Mutex::new(0),
            refuse_claim: false,
            refuse_register: false,
            registered: OnceLock::new(),
            intent: OnceLock::new(),
            reply: SubmissionReply::Accepted,
            verify_unavailable: false,
            refuse_start: None,
        }
    }

    fn release_count(&self) -> usize {
        *self.releases.lock().unwrap()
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

    fn execute(
        self: &Arc<Self>,
        app: &App,
        command: CreateConversationTaskCommand,
    ) -> anyhow::Result<Outcome> {
        self.execute_with_supplement(app, command, None)
    }

    fn execute_with_supplement(
        self: &Arc<Self>,
        app: &App,
        command: CreateConversationTaskCommand,
        supplement: Option<&str>,
    ) -> anyhow::Result<Outcome> {
        let result = run(
            app,
            self.claim.target.clone(),
            command,
            supplement,
            self.clone(),
        );
        if let Some((task_id, ..)) = self.registered.get() {
            close_fixture(&self.paths, task_id).unwrap();
        }
        result
    }
}

impl Gateway for Remote {
    fn ready(&self, target: &Target) -> bool {
        self.check_target(target);
        let mut calls = self.calls.lock().unwrap();
        if calls.is_empty() {
            calls.push("ready");
        }
        self.admission != Admission::Offline
    }

    fn claim_queued(&self, target: &Target) -> Option<Claim> {
        self.check_target(target);
        let mut calls = self.calls.lock().unwrap();
        calls.push("claim");
        // A second remote claim is observable even if the server rejects it.
        if self.refuse_claim || calls.as_slice() != ["ready", "claim"] {
            return None;
        }
        let mut claim = self.claim.clone();
        if self.admission == Admission::WrongTarget {
            claim.target.remote_task_id = uuid::Uuid::new_v4().to_string();
        }
        Some(claim)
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
        if let Some((entered, release)) = &self.refuse_start {
            entered.send(()).unwrap();
            release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            return false;
        }
        true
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
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        self.check_target(target);
        assert_eq!(request.task, self.task());
        let persisted = self.reopen().unwrap();
        assert_eq!(persisted.task, *request.task);
        assert_eq!(persisted.revision, request.revision);
        assert_eq!(persisted.draft.as_ref(), Some(request.delivery));
        // The conclusion is sent only while the row says so and names this step.
        let sending = persisted.submission.clone();
        assert_eq!(sending.state, SubmissionState::Sending);
        assert_eq!(sending.step, Some(SubmissionStep::Conclusion));
        self.intent.set(sending).expect("duplicate submission");
        self.calls.lock().unwrap().push("send");
        self.reply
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
    configure: impl FnOnce(&mut Remote),
) -> (
    tempfile::TempDir,
    App,
    CreateConversationTaskCommand,
    Arc<Remote>,
) {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, "direct-delivery", false);
    let command = direct_command();
    let mut remote = Remote::new(&app, &command);
    configure(&mut remote);
    let remote = Arc::new(remote);
    (temp, app, command, remote)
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

fn submitted(fixture: &str, command: CreateConversationTaskCommand, reply: SubmissionReply) {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, fixture, false);
    let mut remote = Remote::new(&app, &command);
    remote.reply = reply;
    let remote = Arc::new(remote);
    let outcome = remote.execute(&app, command.clone()).unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert_eq!(&outcome.task, remote.task());
    let record = outcome.record.unwrap();
    assert_eq!(record.task, outcome.task);
    assert_eq!(record.revision, 2);
    assert_eq!(record.source.run_uuid, outcome.task.owner.run_uuid);
    assert_eq!(record.source.locator.run_id, outcome.run.id);
    assert_eq!(record.source.locator.task_id, outcome.run.task_id);
    let workflow = fixture == "delivery-workflow";
    if workflow {
        assert_eq!(record.source.locator.node_id, "dev");
    }
    assert_eq!(
        record.draft,
        Some(Delivery::Pass {
            fields: Default::default(),
            note: workflow.then(|| "dev".to_string()),
        })
    );
    let (state, detail) = match reply {
        SubmissionReply::Accepted => (SubmissionState::Accepted, None),
        SubmissionReply::Unknown => (SubmissionState::Unknown, Some(Stop::SendUnknown)),
        SubmissionReply::Rejected => unreachable!(),
    };
    let submission = &record.submission;
    assert_eq!(submission.state, state);
    // Settlement keeps the stopped step only when the submission did not complete.
    assert_eq!(
        submission.step,
        (reply == SubmissionReply::Unknown).then_some(SubmissionStep::Conclusion)
    );
    assert_eq!(submission.detail, detail);
    assert_eq!(submission.manually_checked_at, None);
    assert_eq!(submission.note, None);
    if reply == SubmissionReply::Unknown {
        assert_eq!(remote.reopen().unwrap().submission, *submission);
        assert!(remote.execute(&app, command).is_err());
    }
    let reopened = remote.reopen().unwrap();
    assert_eq!(reopened.task, record.task);
    assert_eq!(reopened.source, record.source);
    assert_eq!(reopened.draft, record.draft);
    assert_eq!(reopened.submission, record.submission);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live", "send"]
    );
}

#[test]
fn direct_submits_the_stdio_delivery_and_persists_acceptance() {
    submitted(
        "direct-delivery",
        direct_command(),
        SubmissionReply::Accepted,
    );
}

#[test]
fn workflow_submits_the_final_worker_delivery_and_persists_acceptance() {
    submitted(
        "delivery-workflow",
        single_worker_command(None),
        SubmissionReply::Accepted,
    );
}

#[test]
fn unknown_submission_is_not_reclaimed_or_replayed() {
    submitted(
        "direct-delivery",
        direct_command(),
        SubmissionReply::Unknown,
    );
}

#[test]
fn offline_or_wrong_target_stops_before_registration_and_start() {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, "direct-delivery", false);
    for (admission, expected) in [
        (Admission::Offline, &["ready"][..]),
        (Admission::WrongTarget, &["ready", "claim"][..]),
    ] {
        let command = direct_command();
        let mut remote = Remote::new(&app, &command);
        remote.admission = admission;
        let remote = Arc::new(remote);
        assert!(remote.execute(&app, command).is_err());
        assert_eq!(remote.calls.lock().unwrap().as_slice(), expected);
        assert!(remote.registered.get().is_none());
        assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
    }
}

#[test]
fn concurrent_target_is_not_reclaimed_and_failed_start_never_executes() {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, "direct-delivery", false);
    let command = direct_command();
    let (entered, waiting) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let mut remote = Remote::new(&app, &command);
    remote.refuse_start = Some((entered, Mutex::new(resume)));
    let remote = Arc::new(remote);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| remote.execute(&app, command.clone()));
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        let duplicate = run(
            &app,
            remote.claim.target.clone(),
            command.clone(),
            None,
            remote.clone(),
        );
        release.send(()).unwrap();
        assert!(first.join().unwrap().is_err());
        assert!(duplicate.is_err());
    });
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start"]
    );
    assert_eq!(remote.release_count(), 0);
    assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
    assert!(remote.reopen().is_none());
}

#[test]
fn confirmed_start_lost_authority_preserves_registered_ids_without_execution() {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, "direct-delivery", false);
    let command = direct_command();
    let mut remote = Remote::new(&app, &command);
    remote.admission = Admission::LostAfterStart;
    let remote = Arc::new(remote);
    let result = remote.execute(&app, command);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live"]
    );
    assert!(
        !app.paths
            .repo_root
            .join("wire-prompt.json")
            .try_exists()
            .unwrap()
    );
    assert!(remote.intent.get().is_none());

    // A confirmed start names this exact local pair even if the first live check fails.
    let (task_id, run_id, registered) = remote.registered.get().unwrap();
    let task = read_json::<crate::runtime::TaskState>(&app.paths.task_file(task_id));
    let run = read_json::<RunState>(&app.paths.run_file(task_id, run_id));
    assert!(
        task.is_ok() && run.is_ok(),
        "registered Task / Run lost: {:?} / {:?}",
        task.as_ref().err(),
        run.as_ref().err()
    );
    let (task, run) = (task.unwrap(), run.unwrap());
    assert_eq!(&task.id, task_id);
    assert_eq!(task.uuid.as_ref(), Some(&registered.owner.task_uuid));
    assert_eq!(&run.id, run_id);
    assert_eq!(run.task_id, task.id);
    assert_eq!(run.task_uuid, task.uuid);
    assert_eq!(run.uuid.as_ref(), Some(&registered.owner.run_uuid));
    assert_ne!(run.status, RunStatus::Running);
    assert_ne!(run.outcome, Some(RunOutcome::Success));
    if let Ok(outcome) = result {
        assert_eq!(&outcome.task, registered);
        assert_eq!(outcome.run.uuid, run.uuid);
        assert_eq!(outcome.run.status, run.status);
        assert_eq!(outcome.run.outcome, run.outcome);
    }
}

#[test]
fn successful_direct_without_a_draft_never_sends() {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, "role-command", false);
    let command = direct_command();
    let remote = Arc::new(Remote::new(&app, &command));
    let outcome = remote.execute(&app, command).unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert!(record.has_missing_result() && record.draft.is_none());
    assert_eq!(record.submission.state, SubmissionState::None);
    let reopened = remote.reopen().unwrap();
    assert!(reopened.has_missing_result() && reopened.draft.is_none());
    assert_eq!(reopened.submission.state, SubmissionState::None);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live"]
    );
    assert_eq!(remote.release_count(), 0);
}

#[test]
fn direct_appends_user_supplement_after_claim_content_validation() {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, "direct-delivery", false);
    let command = direct_command();
    let previewed = command.content.clone();
    let remote = Arc::new(Remote::new(&app, &command));
    let outcome = remote
        .execute_with_supplement(&app, command, Some("supplement note"))
        .unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let blocks: serde_json::Value =
        read_json(&app.paths.repo_root.join("wire-prompt.json")).unwrap();
    let wire = blocks[0]["text"].as_str().unwrap();
    let hidden = format!("\n\n<hidden data-gold-band-hidden=\"true\" title=\"{SECTION}\">");
    let (public, hidden_section) = wire.split_once(&hidden).expect("hidden delivery block");
    assert!(public.contains(&format!("{previewed}\n\nsupplement note")));
    assert!(!hidden_section.contains("supplement note"));
}

#[test]
fn claimed_content_mismatch_releases_without_register_or_start() {
    let (_temp, app, command, remote) = configured_remote(|remote| {
        remote.claim.content = format!("{} changed", remote.claim.content);
    });
    let result = remote.execute(&app, command);
    assert!(is_invalid_claim(&result), "{:?}", result.as_ref().err());
    assert_eq!(remote.release_count(), 1);
    assert_eq!(*remote.calls.lock().unwrap(), ["ready", "claim"]);
    assert!(remote.registered.get().is_none());
    assert!(remote.intent.get().is_none());
}

#[test]
fn register_refusal_releases_without_start_or_send() {
    let (_temp, app, command, remote) = configured_remote(|remote| remote.refuse_register = true);
    let result = remote.execute(&app, command);
    assert!(is_invalid_claim(&result), "{:?}", result.as_ref().err());
    assert_eq!(remote.release_count(), 1);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register"]
    );
    assert!(remote.registered.get().is_none());
    assert!(remote.intent.get().is_none());
}

#[test]
fn failed_start_does_not_release_a_confirmed_claim() {
    let (entered, _waiting) = mpsc::channel::<()>();
    let (resume, waiting_resume) = mpsc::channel::<()>();
    resume.send(()).unwrap();
    let (_temp, app, command, remote) = configured_remote(move |remote| {
        remote.refuse_start = Some((entered, Mutex::new(waiting_resume)));
    });
    let result = run(
        &app,
        remote.claim.target.clone(),
        command,
        None,
        remote.clone(),
    );
    assert!(is_invalid_claim(&result), "{:?}", result.as_ref().err());
    assert_eq!(remote.release_count(), 0);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start"]
    );
    assert!(remote.registered.get().is_some());
    assert!(remote.intent.get().is_none());
    assert!(!app.paths.repo_root.join("wire-prompt.json").exists());
}

#[test]
fn unclaimed_queued_task_is_not_released() {
    let (_temp, app, command, remote) = configured_remote(|remote| remote.refuse_claim = true);
    let result = remote.execute(&app, command);
    assert!(is_invalid_claim(&result), "{:?}", result.as_ref().err());
    assert_eq!(remote.release_count(), 0);
    assert_eq!(*remote.calls.lock().unwrap(), ["ready", "claim"]);
    assert!(remote.registered.get().is_none());
}

#[test]
fn successful_run_never_releases_the_claimed_task() {
    let (_temp, app, command, remote) = configured_remote(|_| {});
    let outcome = remote.execute(&app, command).unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert_eq!(remote.release_count(), 0);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live", "send"]
    );
}

fn execute(
    fixture: &str,
    configure: impl FnOnce(&mut Remote),
) -> (tempfile::TempDir, Arc<Remote>, Outcome) {
    let temp = tempdir().unwrap();
    git_repository(&temp);
    let app = fixture_app(&temp, fixture, false);
    let command = direct_command();
    let mut remote = Remote::new(&app, &command);
    configure(&mut remote);
    let remote = Arc::new(remote);
    let outcome = remote.execute(&app, command).unwrap();
    (temp, remote, outcome)
}

#[test]
fn auto_submittable_covers_each_draft_conclusion() {
    let pass = Delivery::Pass {
        fields: Default::default(),
        note: None,
    };
    let fail = Delivery::Fail {
        fields: Default::default(),
        note: None,
        reason: "failed".into(),
        defects: Vec::new(),
        bug_ids: Vec::new(),
    };
    let fail_with_defect = Delivery::Fail {
        fields: Default::default(),
        note: None,
        reason: "failed".into(),
        defects: vec![NewDefect {
            title: "Fixture defect".into(),
            severity: DefectSeverity::Major,
            found_stage: FoundStage::Test,
        }],
        bug_ids: Vec::new(),
    };
    let blocked = Delivery::Blocked {
        category: BlockCategory::Upstream,
        reason: "blocked".into(),
    };
    assert!(auto_submittable_draft_for_test(Some(&pass)));
    assert!(auto_submittable_draft_for_test(Some(&fail)));
    assert!(!auto_submittable_draft_for_test(Some(&fail_with_defect)));
    assert!(auto_submittable_draft_for_test(Some(&blocked)));
    assert!(!auto_submittable_draft_for_test(None));
}

#[test]
fn fail_without_proposed_defects_submits_after_verifying_references() {
    let (_temp, remote, outcome) = execute("direct-delivery-fail", |_| {});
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
    let reopened = remote.reopen().unwrap();
    assert_eq!(reopened.submission, record.submission);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        [
            "ready", "claim", "register", "start", "live", "verify", "send"
        ]
    );
}

#[test]
fn fail_with_proposed_defects_waits_for_manual_confirmation() {
    let (_temp, remote, outcome) = execute("direct-delivery-fail-defects", |_| {});
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    let record = outcome.record.unwrap();
    assert_eq!(&record.task, remote.task());
    let Some(Delivery::Fail { defects, .. }) = record.draft.as_ref() else {
        panic!("expected Fail draft, got {:?}", record.draft);
    };
    assert_eq!(defects.len(), 1);
    assert_eq!(record.submission.state, SubmissionState::None);
    assert_eq!(record.confirmed_revision, None);
    let reopened = remote.reopen().unwrap();
    assert_eq!(reopened.draft, record.draft);
    assert_eq!(reopened.submission.state, SubmissionState::None);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live"]
    );
}

#[test]
fn blocked_delivery_submits_and_persists_acceptance() {
    let (_temp, remote, outcome) = execute("direct-delivery-blocked", |_| {});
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
    let reopened = remote.reopen().unwrap();
    assert_eq!(reopened.draft, record.draft);
    assert_eq!(reopened.submission, record.submission);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live", "send"]
    );
}

/// A stop before any transport is a failed submission the user can find in the
/// pending list, not a lost draft: the execution itself stays successful.
#[test]
fn automatic_submission_failure_keeps_execution_success_and_records_the_stop() {
    let (_temp, remote, outcome) = execute("direct-delivery-fail", |remote| {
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
    let reopened = remote.reopen().unwrap();
    assert_eq!(reopened.draft, record.draft);
    assert_eq!(reopened.submission, record.submission);
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live", "verify"]
    );
}
