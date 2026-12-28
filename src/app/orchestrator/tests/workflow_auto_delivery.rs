//! Structured delivery on the Workflow runtime, through a real `App` whose only
//! agent is the stdio fixture process. AUTO remote delivery is postponed: an
//! AUTO run is refused a binding. Its unbound runs keep their Stop and retry
//! fences and are covered here without a binding.
use super::delivery_support::{AGENT, close_fixture, delivery_claim, fixture_app, git_repository};
use super::*;
use crate::acp::events::AcpAttemptPaths;
use crate::app::{CONVERSATION_SOURCE_DESKTOP, CreateConversationTaskCommand};
use crate::config::ConversationRunMode;
use crate::multica_delivery::{
    Delivery,
    local::{DeliveryRecord, DeliveryStore, DeliveryTask, StoreError, SubmissionState},
};
use crate::storage::GoldBandPaths;
use crate::workflow_model_binding::TaskAuthoringWorkflow;

const REQUEST: &str = "workflow fixture request";
/// The simplified output shape: field name → type name.
const STATUS_SCHEMA: &str = r#"{ "status": "string" }"#;

struct Finished {
    paths: GoldBandPaths,
    task_id: String,
    claim: DeliveryTask,
    initial: RunState,
    result: anyhow::Result<RunState>,
    cleanup: anyhow::Result<()>,
}

/// A Worker of the Run's own workflow. Workers carry a role, so their turns
/// are runtime-managed and control output is collected after the business turn.
/// The fixture adapter cannot take a system prompt: the runtime inlines it into
/// the first prompt of a session, which is how the fixture tells nodes apart.
fn worker(id: &str, output: Option<serde_json::Value>) -> serde_json::Value {
    let mut node = serde_json::json!({
        "id": id,
        "type": "worker",
        "provider": AGENT,
        "profile": "pf-builtin-dev",
        "goal": "Complete the requested work and report the result"
    });
    if let Some(output) = output {
        node["output"] = output;
    }
    node
}

fn workflow_command(
    nodes: serde_json::Value,
    edges: serde_json::Value,
) -> CreateConversationTaskCommand {
    let mut command = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        REQUEST.into(),
        ConversationRunMode::Workflow,
    );
    command.workflow_authoring = Some(TaskAuthoringWorkflow {
        workflow: serde_json::from_value(serde_json::json!({
            "version": "0.1",
            "id": "delivery-fixture",
            "entry": "dev",
            "control": { "max_attempts": 1, "max_rounds": 1 },
            "nodes": nodes,
            "edges": edges,
        }))
        .unwrap(),
        model_bindings: Default::default(),
    });
    command
}

pub(super) fn single_worker_command(
    output: Option<serde_json::Value>,
) -> CreateConversationTaskCommand {
    workflow_command(
        serde_json::json!([worker("dev", output)]),
        serde_json::json!([{ "from": "dev", "to": "$end", "on": "success" }]),
    )
}

fn auto_command() -> CreateConversationTaskCommand {
    let mut command = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        REQUEST.into(),
        ConversationRunMode::Auto,
    );
    command.auto_config =
        Some(serde_json::from_value(serde_json::json!({ "agentType": AGENT })).unwrap());
    command
}

fn bind(app: App, run: &RunState, claim: DeliveryTask) -> App {
    app.with_delivery(
        run,
        claim.clone(),
        None,
        // The fixtures write a note, so their node requires a written result.
        crate::multica_delivery::NodeRules {
            require_output: true,
            ..Default::default()
        },
        0,
        move |live| (live.uuid.as_ref() == Some(&claim.owner.run_uuid)).then(|| claim.clone()),
    )
    .unwrap()
}

fn run_fixture(
    temp: &tempfile::TempDir,
    fixture: &str,
    command: &CreateConversationTaskCommand,
) -> Finished {
    run_fixture_with(temp, fixture, command, bind)
}

fn run_fixture_with(
    temp: &tempfile::TempDir,
    fixture: &str,
    command: &CreateConversationTaskCommand,
    configure: impl FnOnce(App, &RunState, DeliveryTask) -> App,
) -> Finished {
    git_repository(temp);
    let app = fixture_app(temp, fixture, true);
    let paths = app.paths.clone();
    let (task, prepared) = app.prepare_conversation_run(command).unwrap();
    let initial = prepared.run().clone();
    let claim = delivery_claim(&paths, &initial);
    let app = configure(app, &initial, claim.clone());
    let accepted = prepared.accept();
    let (task_id, _, _) = task.accept();
    let result = run_prepared_run_foreground(&app, &task_id, accepted);
    let cleanup = close_fixture(&paths, &task_id);
    drop(app);
    Finished {
        paths,
        task_id,
        claim,
        initial,
        result,
        cleanup,
    }
}

fn wire_prompts(finished: &Finished) -> Vec<serde_json::Value> {
    std::fs::read_to_string(finished.paths.repo_root.join("wire-prompts.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The business and control turns the fixture served, in order, with the node
/// each one belonged to and whether it carried the delivery section.
fn prompts(finished: &Finished) -> Vec<(String, bool)> {
    wire_prompts(finished)
        .into_iter()
        .map(|row| {
            (
                row["node"].as_str().unwrap().to_string(),
                row["delivery"].as_bool().unwrap(),
            )
        })
        .collect()
}

fn success(finished: &Finished) -> RunState {
    let run = finished.result.as_ref().unwrap();
    assert_eq!(run.status, RunStatus::Completed, "{:?}", run.pause_reason);
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    finished.cleanup.as_ref().unwrap();
    run.clone()
}

fn record(finished: &Finished) -> DeliveryRecord {
    DeliveryStore::open(&finished.paths)
        .unwrap()
        .load(&finished.claim.owner, &finished.claim.remote_task_id)
        .unwrap()
        .unwrap()
}

/// Assert that the published local draft is the `pass` the named node wrote in
/// its own delivery turn, and nothing else.
fn assert_published_pass(finished: &Finished, node: &str, outer: Option<&str>, revision: u64) {
    let record = assert_author(finished, node, outer, revision);
    assert!(!record.has_missing_result());
    assert!(
        matches!(
            &record.draft,
            Some(Delivery::Pass { note: Some(note), .. }) if note == node
        ),
        "unexpected draft: {:?}",
        record.draft
    );
}

fn assert_missing_result(
    finished: &Finished,
    node: &str,
    outer: Option<&str>,
    revision: u64,
) -> DeliveryRecord {
    let record = assert_author(finished, node, outer, revision);
    assert!(record.has_missing_result());
    assert!(record.draft.is_none());
    assert_eq!(record.submission.state, SubmissionState::None);
    assert_eq!(record.submission.step, None);
    assert!(!record.stale_after_change);
    assert!(record.created.0.is_empty());
    assert!(record.attachments.is_empty());
    record
}

fn assert_author(
    finished: &Finished,
    node: &str,
    outer: Option<&str>,
    revision: u64,
) -> DeliveryRecord {
    let record = record(finished);
    let locator = &record.source.locator;
    assert_eq!(record.revision, revision);
    assert_eq!(
        record.source.run_uuid,
        finished.initial.uuid.clone().unwrap()
    );
    assert_eq!(locator.project_id, finished.paths.project_id);
    assert_eq!(locator.task_id, finished.task_id);
    assert_eq!(locator.run_id, finished.initial.id);
    assert_eq!(locator.node_id, node);
    assert_eq!(locator.outer_node_id.as_deref(), outer);
    // A dynamic node runs inside the attempt of its outer node.
    assert_eq!(locator.branch_id, crate::acp::branches::ROOT_BRANCH_ID);
    assert_eq!(
        locator.round_id,
        finished.initial.current_round.clone().unwrap()
    );
    let outer_attempt = locator.outer_attempt_id.clone();
    assert_eq!(
        outer_attempt
            .clone()
            .unwrap_or_else(|| locator.attempt_id.clone()),
        finished.initial.current_attempt.clone().unwrap()
    );
    if let Some(outer) = outer {
        assert_eq!(outer, finished.initial.current_node.clone().unwrap());
    }
    assert_eq!(record.source.retry_attempt, 0);
    record
}

fn assert_unsettled(record: &DeliveryRecord, begins: u64) {
    assert_eq!(
        record.revision, begins,
        "only business begins may advance the revision"
    );
    assert!(!record.has_missing_result());
    assert!(
        record.draft.is_none(),
        "unexpected draft: {:?}",
        record.draft
    );
}

/// Drive a real, same-task branch on the parent's background clone. Only the
/// interleaving is synthetic: after the outer node has frozen its candidate,
/// but before the parent Run can succeed. No scheduler timing is assumed.
fn run_with_child(
    temp: &tempfile::TempDir,
    fixture: &str,
    command: &CreateConversationTaskCommand,
) -> Finished {
    let (invocations, calls) = mpsc::channel();
    let (settled, child) = mpsc::channel();
    let finished = run_fixture_with(temp, fixture, command, |app, parent, claim| {
        let app = bind(app, parent, claim);
        // Keep the child out of this subscriber's bus. The recording provider
        // gets one pre-released call and cannot wait for the parent to return.
        let mut branch = app
            .clone_for_background()
            .with_lifecycle_bus(Default::default());
        let (release, released) = mpsc::channel();
        release.send(()).unwrap();
        drop(release);
        branch.provider_override = Some(Arc::new(RetryAdmissionProvider {
            invocations,
            release: Mutex::new(released),
        }));
        let parent_uuid = parent.uuid.clone();
        let outer = parent.current_node.clone().unwrap();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::NodeCompleted {
                task_id,
                run_uuid,
                node_id,
                ..
            } = event
                && run_uuid == parent_uuid
                && node_id == outer
            {
                let workflow = single_worker_command(None)
                    .workflow_authoring
                    .unwrap()
                    .workflow;
                let result = prepare_run_snapshot(
                    &branch,
                    &task_id,
                    workflow,
                    None,
                    Default::default(),
                    None,
                    RunSnapshotScope::Task(None),
                )
                .and_then(|prepared| {
                    run_prepared_run_foreground(&branch, &task_id, prepared.accept())
                });
                let _ = settled.send(result);
            }
        }))
    });
    let child = child
        .try_recv()
        .expect("child launch at parent node completion")
        .unwrap();
    assert_eq!(child.task_uuid, finished.initial.task_uuid);
    assert_ne!(child.id, finished.initial.id);
    assert_ne!(child.uuid, finished.initial.uuid);
    assert_eq!(
        child.status,
        RunStatus::Completed,
        "child paused: {:?}",
        child.pause_reason
    );
    assert_eq!(child.outcome, Some(RunOutcome::Success));
    let call = calls.try_recv().expect("child worker reached the provider");
    assert_eq!(call.runtime_context.run_id, child.id);
    assert!(
        call.delivery.is_none(),
        "child inherited the parent's delivery capability"
    );
    success(&finished);
    finished
}

#[test]
fn workflow_child_final_worker_runs_without_parent_delivery_authority() {
    let temp = tempdir().unwrap();
    let finished = run_with_child(&temp, "delivery-workflow", &single_worker_command(None));
    assert_published_pass(&finished, "dev", None, 2);
}

#[test]
fn workflow_claim_revoked_before_acp_session_lock_prevents_publication() {
    use crate::acp::events::BEFORE_PROMPT_SNAPSHOT;

    let temp = tempdir().unwrap();
    let current = Arc::new(Mutex::new(None));
    let configure = |app: App, parent: &RunState, claim: DeliveryTask| {
        *current.lock().unwrap() = Some(claim.clone());
        let live = current.clone();
        let app = app
            .with_delivery(
                parent,
                claim,
                None,
                crate::multica_delivery::NodeRules {
                    require_output: true,
                    ..Default::default()
                },
                0,
                move |_| live.lock().unwrap().clone(),
            )
            .unwrap();
        let revoke = current.clone();
        let parent_id = parent.id.clone();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::RunCompleted {
                run_id,
                outcome: RunOutcome::Success,
                attempt_dir: Some(dir),
                ..
            } = event
                && run_id == parent_id
            {
                // Arm only after durable success. Revoke just before acquiring
                // this attempt's session lock, not after a presumed wait time.
                let snapshot = AcpAttemptPaths::from_attempt_dir(dir.into()).snapshot;
                let revoke = revoke.clone();
                BEFORE_PROMPT_SNAPSHOT.set(Some(Box::new(move |path| {
                    assert_eq!(path, snapshot.as_path());
                    *revoke.lock().unwrap() = None;
                })));
            }
        }))
    };
    let finished = run_fixture_with(
        &temp,
        "delivery-workflow",
        &single_worker_command(None),
        configure,
    );
    assert!(
        BEFORE_PROMPT_SNAPSHOT.take().is_none(),
        "session snapshot not reached"
    );
    success(&finished);
    assert!(current.lock().unwrap().is_none(), "claim was not revoked");
    assert_unsettled(&record(&finished), 1);
}

#[test]
fn workflow_final_worker_publishes_its_delivery() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-workflow", &single_worker_command(None));
    let run = success(&finished);
    assert_eq!(run.current_node.as_deref(), Some("dev"));
    assert_eq!(prompts(&finished), [("dev".to_string(), true)]);
    assert_published_pass(&finished, "dev", None, 2);
}

#[test]
fn managed_resume_delivery_only_the_armed_workflow_prompt_publishes() {
    use crate::app::runtime_resume::RuntimeResumeInput;

    for (armed, raw) in [
        (None, false),
        (Some("other-turn"), false),
        (Some("resume-input"), false),
        (Some("resume-input"), true),
    ] {
        let temp = tempdir().unwrap();
        git_repository(&temp);
        let app = fixture_app(&temp, "direct-delivery-follow-up", true);
        let mut node = worker("dev", None);
        if raw {
            node["prompt_envelope"] = serde_json::json!("raw-agent");
            node.as_object_mut().unwrap().remove("profile");
        }
        let command = workflow_command(
            serde_json::json!([node]),
            serde_json::json!([{ "from": "dev", "to": "$end", "on": "success" }]),
        );
        let (task, prepared) = app.prepare_conversation_run(&command).unwrap();
        let claim = delivery_claim(&app.paths, prepared.run());
        let app = bind(app, prepared.run(), claim.clone());
        let accepted = prepared.accept();
        let (task_id, _, _) = task.accept();
        app.run_pause(
            &task_id,
            &accepted.run().id,
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        let paused = run_prepared_run_foreground(&app, &task_id, accepted).unwrap();
        assert!(is_run_continuable(&paused));
        super::delivery_support::prepare_paused_worker(&app, &paused);
        // A rejected preflight must neither leak authority nor block the next input.
        drop(
            app.arm_remote_resume_delivery(&paused, "resume-input")
                .unwrap(),
        );
        let (ack, started) = mpsc::channel();
        let result = {
            let _delivery = armed.map(|id| app.arm_remote_resume_delivery(&paused, id).unwrap());
            run_continue_checked(
                &app,
                &task_id,
                &paused.id,
                RuntimeResumeInput {
                    prompt_id: Some("resume-input".into()),
                    input: Some("finish the report".to_string().into()),
                    ..Default::default()
                },
                None,
                Some(ack),
            )
        };
        let cleanup = close_fixture(&app.paths, &task_id);
        let run = result.unwrap();
        cleanup.unwrap();
        assert_eq!(started.try_recv().unwrap().unwrap().uuid, paused.uuid);
        assert_eq!(run.outcome, Some(RunOutcome::Success));
        let row = DeliveryStore::open(&app.paths)
            .unwrap()
            .load(&claim.owner, &claim.remote_task_id)
            .unwrap();
        if armed == Some("resume-input") {
            let row = row.unwrap();
            assert_eq!(row.source.prompt_id, "resume-input");
            assert_eq!(row.source.locator.node_id, "dev");
            assert_eq!(
                row.source.locator.attempt_id,
                paused.current_attempt.unwrap()
            );
            assert!(matches!(row.draft, Some(Delivery::Pass { .. })));
            assert_eq!(
                app.published_delivery(&run),
                Some((row.source, row.revision))
            );
        } else {
            assert!(row.is_none());
            assert!(app.published_delivery(&run).is_none());
        }
    }
}

#[test]
fn workflow_output_finalize_turn_carries_no_delivery_section() {
    let temp = tempdir().unwrap();
    let command = single_worker_command(Some(serde_json::json!({
        "kind": "json", "artifact": "implementation-result"
    })));
    let finished = run_fixture(&temp, "delivery-workflow-output", &command);
    success(&finished);
    assert_eq!(
        prompts(&finished),
        [("dev".to_string(), true), ("dev".to_string(), false)]
    );
    assert_published_pass(&finished, "dev", None, 2);
}

fn continued_worker_command() -> CreateConversationTaskCommand {
    let mut dev = worker(
        "dev",
        Some(serde_json::json!({
            "kind": "json", "artifact": "implementation-result", "schema": {"result": "boolean"}
        })),
    );
    dev["success_condition"] = serde_json::json!({"expression": "$.result == true"});
    workflow_command(
        serde_json::json!([dev]),
        serde_json::json!([
            { "from": "dev", "to": "$end", "on": "success" },
            { "from": "dev", "to": "dev", "on": "failure", "session": "continue" }
        ]),
    )
}

#[test]
fn workflow_continued_worker_cannot_publish_the_previous_attempts_result() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(
        &temp,
        "delivery-workflow-continue-missing",
        &continued_worker_command(),
    );
    let run = success(&finished);
    assert_eq!(run.current_attempt.as_deref(), Some("attempt-002"));
    let saved = record(&finished);
    assert_eq!(saved.source.locator.attempt_id, "attempt-002");
    assert_eq!(saved.revision, 3);
    assert!(saved.has_missing_result());
    assert!(saved.draft.is_none());
}

#[test]
fn workflow_continued_worker_publishes_only_its_second_attempt() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(
        &temp,
        "delivery-workflow-continue",
        &continued_worker_command(),
    );
    let run = success(&finished);
    assert_eq!(run.current_attempt.as_deref(), Some("attempt-002"));

    // Each attempt has a business turn and a hidden finalize on the same session.
    let wire = wire_prompts(&finished);
    let session = wire[0]["sessionId"].as_str().unwrap();
    assert!(!session.is_empty());
    assert_eq!(
        wire,
        [true, false, true, false].map(|delivery| {
            serde_json::json!({"node":"dev", "sessionId":session, "delivery":delivery})
        })
    );
    let record = record(&finished);
    assert_eq!(record.revision, 3, "two begins and only one publish");
    assert_eq!(record.source.retry_attempt, 0);
    assert_eq!(record.source.locator.node_id, "dev");
    assert_eq!(record.source.locator.attempt_id, "attempt-002");
    assert!(matches!(
        &record.draft,
        Some(Delivery::Pass { note: Some(note), .. }) if note == "attempt-002"
    ));
}

#[test]
fn workflow_orchestrator_repair_turn_proves_control_and_keeps_the_draft() {
    let temp = tempdir().unwrap();
    let command = single_worker_command(Some(serde_json::json!({
        "kind": "json", "artifact": "implementation-result",
        "schema": serde_json::from_str::<serde_json::Value>(STATUS_SCHEMA).unwrap()
    })));
    let finished = run_fixture(&temp, "delivery-workflow-repair", &command);
    success(&finished);
    // The provider's own finalize turn and the orchestrator's repair turn each
    // collect control output; neither may be taken for the delivery turn.
    assert_eq!(
        prompts(&finished),
        [
            ("dev".to_string(), true),
            ("dev".to_string(), false),
            ("dev".to_string(), false)
        ]
    );
    assert_published_pass(&finished, "dev", None, 2);
}

#[test]
fn workflow_repair_turn_auto_retry_publishes_once() {
    let temp = tempdir().unwrap();
    let command = single_worker_command(Some(serde_json::json!({
        "kind": "json", "artifact": "implementation-result",
        "schema": serde_json::from_str::<serde_json::Value>(STATUS_SCHEMA).unwrap()
    })));
    let finished = run_fixture(&temp, "delivery-workflow-repair-retry", &command);
    let run = success(&finished);
    // The orchestrator's repair turn is a hidden control turn of its own. Its
    // first attempt ends with a transient failure; the resend is never taken for
    // the business turn that owns the delivery, and that turn publishes once.
    assert_eq!(
        prompts(&finished),
        [
            ("dev".to_string(), true),
            ("dev".to_string(), false),
            ("dev".to_string(), false),
            ("dev".to_string(), false)
        ]
    );
    assert_published_pass(&finished, "dev", None, 2);
    let locator = &record(&finished).source.locator;
    let attempt = AcpAttemptPaths::from_attempt_dir(finished.paths.attempt_dir(
        &finished.task_id,
        &run.id,
        &locator.round_id,
        &locator.node_id,
        &locator.attempt_id,
    ));
    // The provider sends the control turn of a Worker under an identity of its
    // own, and again under a new one once the first ended. The scheduler's retry
    // is that new control turn: it is not another attempt of the business turn,
    // and it is the turn whose completion lets the business draft publish.
    let retry =
        crate::acp::events::with_prompt_snapshot(&attempt.snapshot, |retry, _| Ok(retry)).unwrap();
    assert!(retry.hidden_from_chat);
    assert_ne!(retry.prompt_id, record(&finished).source.prompt_id);
    assert_eq!(retry.retry_attempt, 0);
}

#[test]
fn workflow_only_the_final_worker_owns_the_delivery() {
    let temp = tempdir().unwrap();
    let command = workflow_command(
        serde_json::json!([worker("dev", None), worker("review", None)]),
        serde_json::json!([
            { "from": "dev", "to": "review", "on": "success" },
            { "from": "review", "to": "$end", "on": "success" }
        ]),
    );
    let finished = run_fixture(&temp, "delivery-workflow", &command);
    success(&finished);
    assert_eq!(
        prompts(&finished),
        [("dev".to_string(), false), ("review".to_string(), true)]
    );
    assert_published_pass(&finished, "review", None, 2);
}

/// No profile or goal opts in. A control turn between business turns must not
/// receive the workspace, while the author can select files from both Workers.
fn shared_fixture(
    temp: &tempfile::TempDir,
    script: &str,
    current: impl Fn() -> bool + Send + Sync + 'static,
) -> Finished {
    let dev = worker(
        "dev",
        Some(serde_json::json!({"kind":"json","artifact":"implementation-result"})),
    );
    let command = workflow_command(
        serde_json::json!([dev, worker("check", None), worker("review", None)]),
        serde_json::json!([
            {"from":"dev", "to":"check", "on":"success"},
            {"from":"check", "to":"review", "on":"success"},
            {"from":"review", "to":"$end", "on":"success"}
        ]),
    );
    run_fixture_with(temp, script, &command, |app, run, claim| {
        let schema =
            br#"[{"key":"report","type":"file","required":true},{"key":"checks","type":"file"}]"#;
        app.with_delivery(
            run,
            claim.clone(),
            Some(schema.to_vec()),
            crate::multica_delivery::NodeRules::default(),
            0,
            move |live| {
                (live.uuid.as_ref() == Some(&claim.owner.run_uuid) && current())
                    .then(|| claim.clone())
            },
        )
        .unwrap()
    })
}

#[test]
fn workflow_rechecks_claim_before_sending_shared_files() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = tempdir().unwrap();
    let checks = Arc::new(AtomicUsize::new(0));
    let observed = checks.clone();
    let finished = shared_fixture(&temp, "delivery-workflow-shared", move || {
        // Admit binding and the first prepare-time check, then revoke the claim.
        observed.fetch_add(1, Ordering::SeqCst) < 2
    });
    let wire = finished.paths.repo_root.join("wire-prompts.jsonl");
    assert!(
        !wire.try_exists().unwrap() || wire_prompts(&finished).is_empty(),
        "stale dev prompt reached the wire: {:?}",
        prompts(&finished)
    );
    assert!(
        checks.load(Ordering::SeqCst) >= 3,
        "claim was not rechecked"
    );
    finished.cleanup.unwrap();
}

#[test]
fn workflow_unmarked_workers_share_files_across_retries_but_only_the_author_publishes() {
    let temp = tempdir().unwrap();
    let finished = shared_fixture(&temp, "delivery-workflow-shared-retry", || true);
    success(&finished);
    let wire = wire_prompts(&finished);
    assert_eq!(
        prompts(&finished),
        [
            ("dev".to_string(), false),
            ("dev".to_string(), false),
            ("dev".to_string(), false),
            ("check".to_string(), false),
            ("review".to_string(), true)
        ]
    );
    let shared = std::path::Path::new(wire[0]["shared"].as_str().unwrap());
    for row in [&wire[1], &wire[3], &wire[4]] {
        assert_eq!(row["shared"], wire[0]["shared"]);
    }
    assert!(wire[2]["shared"].is_null(), "hidden finalize");
    let author = std::path::Path::new(wire[4]["directory"].as_str().unwrap());
    assert_ne!(Some(author), shared.parent());
    assert!(!shared.exists());
    assert!(!author.exists());
    // The retried author publishes its own current result, never the stale
    // first attempt, over the files the earlier unmarked workers shared.
    let published = assert_author(&finished, "review", None, 2);
    assert!(!published.has_missing_result());
    assert!(
        matches!(
            &published.draft,
            Some(Delivery::Pass { note: Some(note), .. }) if note == "current"
        ),
        "unexpected draft: {:?}",
        published.draft
    );
    let saved = record(&finished);
    assert_eq!(saved.attachments.len(), 2);
    let store = DeliveryStore::open(&finished.paths).unwrap();
    let open = |field: &str| {
        store.open_attachment(
            &finished.claim.owner,
            &finished.claim.remote_task_id,
            saved.revision,
            field,
        )
    };
    for (field, expected) in [("report", "verified"), ("checks", "checked")] {
        assert_eq!(
            std::io::read_to_string(open(field).unwrap()).unwrap(),
            expected
        );
    }
    assert!(matches!(open("unused.txt"), Err(StoreError::NotFound)));
}

#[test]
fn workflow_ignores_forged_shared_result_when_author_writes_nothing() {
    let temp = tempdir().unwrap();
    let finished = shared_fixture(&temp, "delivery-workflow-shared-missing", || true);
    success(&finished);
    assert_missing_result(&finished, "review", None, 2);
}

#[test]
fn workflow_missing_shared_attachment_does_not_publish_a_partial_or_missing_result() {
    let temp = tempdir().unwrap();
    let finished = shared_fixture(&temp, "delivery-workflow-shared-absent", || true);
    success(&finished);
    let saved = record(&finished);
    assert_unsettled(&saved, 1);
    assert!(saved.attachments.is_empty());
}

/// Publication reads the latest plan. A Worker appended after dispatch becomes
/// the author: the superseded one neither publishes nor leaves the Run paused
/// with an invalid source.
#[test]
fn workflow_current_plan_edit_after_dispatch_publishes_only_the_new_successor() {
    use crate::execution_plan::{
        ExecutionPlanSaveCommand, ExecutionPlanTarget, WorkflowAuthoringDraft,
    };

    let temp = tempdir().unwrap();
    let (edited, receipt) = mpsc::channel();
    let finished = run_fixture_with(
        &temp,
        "delivery-workflow",
        &single_worker_command(None),
        |app, run, claim| {
            let app = bind(app, run, claim);
            let editor = app
                .clone_for_background()
                .with_lifecycle_bus(Default::default());
            let target = run.uuid.clone();
            app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
                if let RuntimeLifecycleEvent::NodeStarted {
                    project_id,
                    task_id,
                    task_uuid: Some(task_uuid),
                    run_id,
                    run_uuid,
                    node_id,
                    ..
                } = event
                    && run_uuid == target
                    && node_id == "dev"
                {
                    // Dispatch already selected dev → $end. Only the next decision
                    // should see the new edge, not the pending send of this attempt.
                    let view = editor
                        .get_conversation_execution_plan(&project_id, &task_id, &task_uuid, &run_id)
                        .unwrap();
                    let mut workflow = view.current_workflow.unwrap();
                    workflow
                        .nodes
                        .push(serde_json::from_value(worker("review", None)).unwrap());
                    workflow.edges = vec![
                        dispatch_plan_edge("dev", "review"),
                        dispatch_plan_edge("review", "$end"),
                    ];
                    let saved =
                        editor.save_conversation_execution_plan(&ExecutionPlanSaveCommand {
                            project_id,
                            task_id,
                            task_uuid,
                            run_id,
                            operation_id: None,
                            target: ExecutionPlanTarget::Current,
                            expected_plan_revision: view.plan_revision,
                            expected_authoring_revision: view.authoring_revision,
                            expected_run_status: view.run_status,
                            expected_current_round: view.current_round,
                            expected_current_node: view.current_node,
                            expected_current_attempt: view.current_attempt,
                            workflow: Some(WorkflowAuthoringDraft {
                                workflow,
                                model_bindings: view.current_model_bindings,
                            }),
                            auto_config: None,
                        });
                    let _ = edited.send((view.plan_revision, saved));
                }
            }))
        },
    );
    let (previous, result) = receipt.try_recv().expect("plan edit at dev NodeStarted");
    let saved = result.expect("edit running remote Workflow");
    assert!(saved.complete);
    assert_eq!(saved.plan_revision, previous + 1);
    assert!(matches!(saved.targets.as_slice(), [target]
        if target.target == ExecutionPlanTarget::Current && target.committed));
    // The Run ends at the new successor; only its draft is published.
    let run = success(&finished);
    assert_eq!(run.current_node.as_deref(), Some("review"));
    assert_eq!(
        prompts(&finished),
        [("dev".to_string(), true), ("review".to_string(), true)]
    );
    assert_published_pass(&finished, "review", None, 3);
}

#[test]
fn workflow_turn_ending_without_a_draft_publishes_nothing() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(
        &temp,
        "delivery-workflow-missing",
        &single_worker_command(None),
    );
    success(&finished);
    assert_eq!(prompts(&finished), [("dev".to_string(), true)]);
    assert_missing_result(&finished, "dev", None, 2);
}

/// A run without a binding gets no delivery section and opens no store. AUTO
/// remote delivery is offline: a prepared AUTO run is refused a binding outright,
/// before any store is opened.
#[test]
fn unbound_runs_carry_no_delivery_section() {
    for (fixture, command) in [
        ("delivery-workflow", single_worker_command(None)),
        ("delivery-auto", auto_command()),
    ] {
        let temp = tempdir().unwrap();
        let finished = run_fixture_with(&temp, fixture, &command, |app, run, claim| {
            if fixture == "delivery-auto" {
                let error = app
                    .clone_for_background()
                    .with_delivery(
                        run,
                        claim,
                        None,
                        crate::multica_delivery::NodeRules::default(),
                        0,
                        |_| None,
                    )
                    .err()
                    .expect("an AUTO run must not be bound to a remote delivery");
                assert!(matches!(
                    error.downcast_ref::<StoreError>(),
                    Some(StoreError::InvalidSource)
                ));
            }
            app
        });
        success(&finished);
        assert_no_delivery(&finished);
    }
}

/// No turn carried a delivery section and no delivery store was opened.
fn assert_no_delivery(finished: &Finished) {
    assert!(
        prompts(&finished).iter().all(|(_, delivery)| !delivery),
        "delivery section on the wire: {:?}",
        prompts(&finished)
    );
    assert!(
        !finished
            .paths
            .user_gold_band_dir()
            .join("multica-delivery")
            .exists()
    );
}

/// An unbound AUTO run of the given fixture script.
fn run_auto(temp: &tempfile::TempDir, script: &str) -> Finished {
    run_fixture_with(temp, script, &auto_command(), |app, _, _| app)
}

/// The top-level dynamic graph of a finished AUTO run, read from the Run cursor.
fn dynamic_graph(finished: &Finished) -> DynamicGraphState {
    let run = &finished.initial;
    read_json(&finished.paths.dynamic_graph_file(
        &finished.task_id,
        &run.id,
        run.current_round.as_deref().unwrap(),
        run.current_node.as_deref().unwrap(),
        run.current_attempt.as_deref().unwrap(),
    ))
    .unwrap()
}

fn dynamic_node<'a>(graph: &'a DynamicGraphState, id: &str) -> &'a DynamicNodeState {
    graph
        .nodes
        .iter()
        .find(|node| node.id == id)
        .unwrap_or_else(|| panic!("dynamic node `{id}` missing from the graph"))
}

/// The ACP attempt of a dynamic node of the Run's top-level graph.
fn dynamic_node_attempt(finished: &Finished, node: &DynamicNodeState) -> AcpAttemptPaths {
    let run = &finished.initial;
    AcpAttemptPaths::from_attempt_dir(finished.paths.dynamic_node_attempt_dir(
        &finished.task_id,
        &run.id,
        run.current_round.as_deref().unwrap(),
        run.current_node.as_deref().unwrap(),
        run.current_attempt.as_deref().unwrap(),
        &node.id,
        &dynamic_attempt_id(node),
    ))
}

/// The latest ACP prompt of an attempt.
fn latest_prompt(attempt: &AcpAttemptPaths) -> crate::acp::events::AcpPromptRetryState {
    crate::acp::events::with_prompt_snapshot(&attempt.snapshot, |prompt, _| Ok(prompt)).unwrap()
}

/// The wire shape of a retried finalize of the AUTO successor: one business turn
/// per node, then `1 + reminders + 1` finalize turns on the successor's own
/// session, and the resend is the same request as the failed one.
fn assert_successor_finalize_retry(finished: &Finished, reminders: u32) {
    let wire = wire_prompts(finished);
    let controls = 1 + reminders as usize + 1; // initial finalize, reminders, one retry
    assert_eq!(wire.len(), 2 + controls, "unexpected wire turns: {wire:?}");
    assert_eq!(wire[0]["node"], "bootstrap");
    let session = wire[1]["sessionId"].as_str().unwrap();
    assert!(!session.is_empty());
    for row in &wire[1..] {
        assert_eq!(row["node"], "worker-1");
        assert_eq!(row["sessionId"], session);
    }
    let input =
        |name: &str| read_json::<serde_json::Value>(&finished.paths.repo_root.join(name)).unwrap();
    assert_eq!(
        input("wire-control-retry.json"),
        input("wire-finalize-resend.json"),
        "retry changed the finalize input"
    );
    let attempt =
        dynamic_node_attempt(finished, dynamic_node(&dynamic_graph(finished), "worker-1"));
    let (finalize, header) =
        crate::acp::events::with_prompt_snapshot(&attempt.snapshot, |prompt, header| {
            Ok((prompt, header))
        })
        .unwrap();
    assert_eq!(finalize.prompt_event_id, header.prompt_event_id);
    assert!(finalize.hidden_from_chat);
    assert!(finalize.prompt_id.starts_with("artifact-finalize-"));
    assert_eq!(finalize.retry_attempt, 1);
    // Completion clears the transient retry badge. Resolve the durable retry's
    // event ID in the timeline to verify which turn actually completed.
    let event_id = finalize.prompt_event_id.as_deref().unwrap();
    let event = crate::acp::timeline::read_indexed_timeline_item(&attempt.timeline, event_id)
        .unwrap()
        .unwrap()
        .event;
    let raw = event.raw.unwrap();
    assert_eq!(raw["promptId"], finalize.prompt_id);
    assert_eq!(raw["hiddenFromChat"], true);
    assert_eq!(raw["reason"], "artifactFinalize");
}

/// Unbound AUTO. The successor's business turn succeeds and its Provider-derived
/// finalize then fails once with a transient error: only that hidden control is
/// resent, on the same session and with the same input.
#[test]
fn auto_unbound_successor_finalize_retries_only_the_failed_control() {
    let temp = tempdir().unwrap();
    let finished = run_auto(&temp, "delivery-auto-single-finalize503");
    success(&finished);
    assert_no_delivery(&finished);
    assert_successor_finalize_retry(&finished, 0);
}

/// Unbound AUTO. The last legitimate finalize reminder fails: exactly one resend
/// follows, the reminder budget is not reset, and the leaf pauses with a manual
/// structured error instead of retrying the original 503.
#[test]
fn auto_unbound_successor_finalize_retry_preserves_the_reminder_budget() {
    use crate::provider::MAX_ARTIFACT_FINALIZE_REMINDERS;

    let temp = tempdir().unwrap();
    let finished = run_auto(&temp, "delivery-auto-single-reminder503");
    finished.cleanup.as_ref().unwrap();
    let run = finished.result.as_ref().unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.outcome, None);
    assert_eq!(run.pause_reason, Some(PauseReason::RuntimeAbnormal));
    assert_no_delivery(&finished);
    assert_successor_finalize_retry(&finished, MAX_ARTIFACT_FINALIZE_REMINDERS);

    // A pause on the original 503 is not reminder exhaustion. The leaf owns the
    // structured error, while the outer Run aggregates its pause reason.
    let graph = dynamic_graph(&finished);
    let leaf = dynamic_node(&graph, "worker-1");
    assert_eq!(leaf.status, DynamicNodeStatus::Paused);
    assert_eq!(leaf.pause_reason, run.pause_reason);
    let error = leaf.runtime_error.as_ref().unwrap();
    assert_eq!(
        error.code_str(),
        "provider.artifact-finalize-reminders-exhausted"
    );
    assert_eq!(error.recovery, crate::runtime_error::RecoveryMode::Manual);
    assert!(error.retry_policy.is_none());
    assert_eq!(
        error.params["maxReminders"],
        MAX_ARTIFACT_FINALIZE_REMINDERS
    );
}

/// Unbound AUTO. A Stop that lands while the scheduler holds the failed retry
/// snapshot wins: the leaf pauses without recording or sending a retry.
#[test]
fn auto_unbound_stop_during_retry_fence_records_no_retry() {
    use crate::acp::events::AFTER_FAILED_RETRY_SNAPSHOT;
    use crate::app::AcpPromptLifecycleEvent;

    let temp = tempdir().unwrap();
    let (stopped, receipt) = mpsc::channel();
    let configure = move |app: App, run: &RunState, _claim: DeliveryTask| {
        let stop = Arc::new(app.clone_for_background());
        let target = run.id.clone();
        app.with_prompt_turn_lifecycle(Arc::new(move |ctx, event| {
            // Accepted and the scheduler's retry fence run on the same leaf thread.
            if matches!(event, AcpPromptLifecycleEvent::Accepted { .. })
                && ctx.run_id == target
                && ctx.node_id == "bootstrap"
            {
                let stop = stop.clone();
                let stopped = stopped.clone();
                AFTER_FAILED_RETRY_SNAPSHOT.set(Some(Box::new(move |path| {
                    let result =
                        stop.run_pause(&ctx.task_id, &ctx.run_id, PauseReason::ProcessInterrupted);
                    let _ = stopped.send((path.to_owned(), result));
                })));
            }
            Ok(())
        }))
    };
    let finished = run_fixture_with(&temp, "delivery-auto-retry", &auto_command(), configure);
    finished.cleanup.as_ref().unwrap();
    let timeout = Duration::from_secs(5);
    let (path, result) = receipt
        .recv_timeout(timeout)
        .expect("retry fence not reached");
    let paused = result.unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::ProcessInterrupted));
    // Foreground may notice Stop before the detached leaf returns. Its App owns
    // the last callback sender until it has finished writing dynamic events.
    assert!(matches!(
        receipt.recv_timeout(timeout),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let run = finished.result.as_ref().unwrap();
    assert_eq!(run.id, paused.id);
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.pause_reason, paused.pause_reason);
    assert_eq!(run.outcome, None);
    assert_eq!(prompts(&finished), [("bootstrap".to_string(), false)]);
    assert_no_delivery(&finished);
    let graph = dynamic_graph(&finished);
    assert_eq!(
        path,
        dynamic_node_attempt(&finished, dynamic_node(&graph, "bootstrap")).snapshot
    );

    let events = std::fs::read_to_string(finished.paths.dynamic_events_file(
        &finished.task_id,
        &run.id,
        finished.initial.current_round.as_deref().unwrap(),
        finished.initial.current_node.as_deref().unwrap(),
        finished.initial.current_attempt.as_deref().unwrap(),
    ))
    .unwrap();
    let mut calls = 0;
    for line in events.lines() {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        let kind = event["type"].as_str().unwrap();
        if kind == "dynamic_worker_provider_begin" {
            calls += 1;
        }
        assert_ne!(
            kind, "dynamic_runtime_auto_retry",
            "retry after Stop: {line}"
        );
    }
    assert_eq!(calls, 1);
}

/// Unbound AUTO. A transient failure of the scheduler's own repair turn is
/// retried under that control's identity; the business turn is not repeated.
#[test]
fn auto_unbound_repair_retry_does_not_repeat_the_business_turn() {
    let temp = tempdir().unwrap();
    let finished = run_auto(&temp, "delivery-auto-repair-retry");
    success(&finished);
    // The bootstrap turn proposes an output the runtime cannot accept. Its
    // repair is a hidden control turn the scheduler sends under its own
    // identity: a transient failure of that turn is retried the same way.
    assert_eq!(
        prompts(&finished),
        [
            ("bootstrap".to_string(), false),
            ("bootstrap".to_string(), false),
            ("bootstrap".to_string(), false)
        ]
    );
    assert_no_delivery(&finished);
    let retry = latest_prompt(&dynamic_node_attempt(
        &finished,
        dynamic_node(&dynamic_graph(&finished), "bootstrap"),
    ));
    assert!(retry.hidden_from_chat);
    assert!(retry.prompt_id.ends_with("-dynamic-repair-1"));
    assert_eq!(retry.retry_attempt, 1);
}
