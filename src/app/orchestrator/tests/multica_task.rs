//! Only the remote boundary is scripted. The stdio adapter consumes the actual
//! delivery prompt, and the production entry owns execution and submission.
use super::delivery_support::{
    SECTION, close_fixture, delivery_claim, fixture_app, git_repository,
};
use super::direct_delivery::direct_command;
use super::workflow_auto_delivery::single_worker_command;
use super::*;
use crate::app::CreateConversationTaskCommand;
use crate::app::multica_task::{Claim, Gateway, Outcome, Target, run};
use crate::config::RemoteTranscriptOrigin;
use crate::multica_delivery::{
    Delivery,
    local::{
        DeliveryRecord, DeliveryStore, DeliveryTask, PendingScope, Submission, SubmissionMode,
        SubmissionReply, SubmissionRequest, SubmissionState, SubmissionStep,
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
    registered: OnceLock<(String, String, DeliveryTask)>,
    intent: OnceLock<Submission>,
    reply: SubmissionReply,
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
            registered: OnceLock::new(),
            intent: OnceLock::new(),
            reply: SubmissionReply::Accepted,
            refuse_start: None,
        }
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
        (calls.as_slice() == ["ready", "claim"]).then(|| {
            let mut claim = self.claim.clone();
            if self.admission == Admission::WrongTarget {
                claim.target.remote_task_id = uuid::Uuid::new_v4().to_string();
            }
            claim
        })
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        self.check_target(target);
        let mut expected = delivery_claim(&self.paths, run);
        expected.remote_task_id = target.remote_task_id.clone();
        assert_eq!(task, &expected);
        assert_eq!(run.execution.remote_managed, Some(true));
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
        let intent = persisted.submission.unwrap();
        assert_eq!(intent.operation_id, request.operation_id);
        assert_eq!(intent.revision, request.revision);
        assert_eq!(intent.mode, SubmissionMode::Automatic);
        assert_eq!(intent.step, SubmissionStep::Conclusion);
        assert_eq!(intent.state, SubmissionState::Intent);
        self.intent.set(intent).expect("duplicate submission");
        self.calls.lock().unwrap().push("send");
        self.reply
    }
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
    let mut expected = remote.intent.get().unwrap().clone();
    expected.state = match reply {
        SubmissionReply::Accepted => SubmissionState::Accepted,
        SubmissionReply::Unknown => SubmissionState::Unknown,
        SubmissionReply::Rejected => unreachable!(),
    };
    assert_eq!(record.submission.as_ref(), Some(&expected));
    if reply == SubmissionReply::Unknown {
        assert_eq!(
            remote.reopen().unwrap().submission.as_ref(),
            Some(&expected)
        );
        assert!(remote.execute(&app, command).is_err());
    }
    let reopened = remote.reopen().unwrap();
    assert_eq!(reopened.task, record.task);
    assert_eq!(reopened.source, record.source);
    assert_eq!(reopened.draft, record.draft);
    assert_eq!(reopened.submission, Some(expected));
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
    assert!(record.has_missing_result() && record.draft.is_none() && record.submission.is_none());
    let reopened = remote.reopen().unwrap();
    assert!(
        reopened.has_missing_result() && reopened.draft.is_none() && reopened.submission.is_none()
    );
    assert_eq!(
        *remote.calls.lock().unwrap(),
        ["ready", "claim", "register", "start", "live"]
    );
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
