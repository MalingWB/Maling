//! Structured delivery on the Workflow and AUTO runtimes, through a real `App`
//! whose only agent is the stdio fixture process.
use super::delivery_support::{
    AGENT, SECTION, close_fixture, delivery_claim, fixture_app, git_repository,
};
use super::*;
use crate::acp::events::AcpAttemptPaths;
use crate::app::{CONVERSATION_SOURCE_DESKTOP, CreateConversationTaskCommand};
use crate::config::ConversationRunMode;
use crate::multica_delivery::{
    Delivery,
    local::{DeliveryRecord, DeliveryStore, DeliveryTask},
};
use crate::storage::GoldBandPaths;
use crate::workflow_model_binding::TaskAuthoringWorkflow;

const REQUEST: &str = "workflow fixture request";
/// The simplified output shape: field name → type name.
const STATUS_SCHEMA: &str = r#"{ "status": "string" }"#;

// The legacy resolver registers eligibility even if it returns no section.
// Checking just the wire would miss that side effect on a background clone.
#[derive(Default)]
struct LegacyProbe(std::sync::OnceLock<()>);

impl crate::app::upstream::CompletionProtocolSectionResolver for LegacyProbe {
    fn completion_protocol_section(
        &self,
        _: &str,
        _: &str,
        _: crate::app::upstream::CompletionProtocolDesignation,
    ) -> Option<crate::provider::PromptHiddenSection> {
        let _ = self.0.set(());
        None
    }
}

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

fn single_worker_command(output: Option<serde_json::Value>) -> CreateConversationTaskCommand {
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
    app.with_delivery(run, claim.clone(), None, 0, move |live| {
        (live.uuid.as_ref() == Some(&claim.owner.run_uuid)).then(|| claim.clone())
    })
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
    if let Err(error) = &finished.cleanup {
        eprintln!("{error:#}");
    }
    let settled = finished.result.as_ref().is_ok_and(|run| {
        run.status == RunStatus::Completed && run.outcome == Some(RunOutcome::Success)
    });
    if !settled {
        eprintln!(
            "run (status, outcome, pause, phase, error)={:?}",
            finished.result.as_ref().map(|run| {
                (
                    &run.status,
                    &run.outcome,
                    &run.pause_reason,
                    &run.execution.phase,
                )
            }),
        );
        if let Err(error) = &finished.result {
            eprintln!("run error: {error:#}");
        }
        if let Ok(events) = std::fs::read_to_string(
            finished
                .paths
                .run_events_file(&finished.task_id, &finished.initial.id),
        ) {
            for line in events.lines().rev().take(4) {
                eprintln!("run event: {line}");
            }
        }
    }
    let run = finished.result.as_ref().unwrap();
    assert_eq!(run.status, RunStatus::Completed);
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
    let record = record(finished);
    let locator = &record.source.locator;
    assert_eq!(record.revision, revision);
    assert!(
        matches!(
            &record.draft,
            Some(Delivery::Pass { note: Some(note), .. }) if note == node
        ),
        "unexpected draft: {:?}",
        record.draft
    );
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
}

fn assert_no_draft(finished: &Finished) {
    let record = record(finished);
    assert_eq!(record.revision, 1, "nothing began a second turn");
    assert!(
        record.draft.is_none(),
        "unexpected draft: {:?}",
        record.draft
    );
}

fn dynamic_attempt(finished: &Finished, published: &DeliveryRecord) -> AcpAttemptPaths {
    let locator = &published.source.locator;
    AcpAttemptPaths::from_attempt_dir(finished.paths.dynamic_node_attempt_dir(
        &finished.task_id,
        &locator.run_id,
        &locator.round_id,
        locator.outer_node_id.as_deref().unwrap(),
        locator.outer_attempt_id.as_deref().unwrap(),
        &locator.node_id,
        &locator.attempt_id,
    ))
}

/// The latest ACP prompt of the attempt a dynamic node ran in.
fn latest_dynamic_prompt(finished: &Finished) -> crate::acp::events::AcpPromptRetryState {
    let attempt = dynamic_attempt(finished, &record(finished));
    crate::acp::events::with_prompt_snapshot(&attempt.snapshot, |prompt, _| Ok(prompt)).unwrap()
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
    let legacy = Arc::new(LegacyProbe::default());
    let finished = run_fixture_with(temp, fixture, command, |app, parent, claim| {
        let app = bind(
            app.with_completion_protocol_section_resolver(legacy.clone()),
            parent,
            claim,
        );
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
                    RunSnapshotScope::Branch(None),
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
        "child paused: {:?}; run event: {:?}",
        child.pause_reason,
        std::fs::read_to_string(finished.paths.run_events_file(&finished.task_id, &child.id))
            .ok()
            .and_then(|events| events.lines().rev().find_map(|line| {
                let event = serde_json::from_str::<serde_json::Value>(line).ok()?;
                event["data"]["controlFailure"]["runtimeError"]["diagnostic"]
                    .as_str()
                    .map(str::to_owned)
            }))
    );
    assert_eq!(child.outcome, Some(RunOutcome::Success));
    let call = calls.try_recv().expect("child worker reached the provider");
    assert_eq!(call.runtime_context.run_id, child.id);
    assert!(
        call.delivery.is_none(),
        "child inherited the parent's delivery capability"
    );
    success(&finished);
    assert!(
        legacy.0.get().is_none(),
        "bound execution used the legacy resolver"
    );
    finished
}

#[test]
fn workflow_child_final_worker_runs_without_parent_delivery_authority() {
    let temp = tempdir().unwrap();
    let finished = run_with_child(&temp, "delivery-workflow", &single_worker_command(None));
    assert_published_pass(&finished, "dev", None, 2);
}

#[test]
fn auto_child_success_does_not_consume_the_frozen_parent_delivery() {
    let temp = tempdir().unwrap();
    // A static child cannot author for AUTO, isolating settlement from the
    // Workflow final-worker eligibility check.
    let finished = run_with_child(&temp, "delivery-auto", &auto_command());
    assert_published_pass(&finished, "bootstrap", Some("ai-dynamic"), 2);
}

#[test]
fn auto_duplicate_end_is_rejected_before_session_admission() {
    use crate::acp::events::BEFORE_PROMPT_SNAPSHOT;

    let temp = tempdir().unwrap();
    let (armed, ready) = mpsc::channel();
    let finished = run_fixture_with(
        &temp,
        "delivery-auto",
        &auto_command(),
        |app, run, claim| {
            let paths = app.paths.clone();
            let target = run.id.clone();
            bind(app, run, claim).with_inline_lifecycle_subscriber(Arc::new(move |event| {
                if let RuntimeLifecycleEvent::RunCompleted {
                    task_id,
                    run_id,
                    round_id,
                    node_id,
                    attempt_id,
                    outcome: RunOutcome::Success,
                    ..
                } = event
                    && run_id == target
                {
                    // Corrupt only the terminal evidence. Reading the graph still works,
                    // but a map keyed by node alone would collapse these two proposals.
                    let path = paths.dynamic_graph_file(
                        &task_id,
                        &run_id,
                        &round_id,
                        &node_id,
                        &attempt_id,
                    );
                    let mut graph: DynamicGraphState = read_json(&path).unwrap();
                    assert_eq!(graph.proposals.len(), 1);
                    let mut duplicate = graph.proposals[0].clone();
                    assert_eq!(
                        duplicate.validation_status,
                        DynamicProposalValidationStatus::Accepted
                    );
                    duplicate.id.push_str("-duplicate");
                    graph.proposals.push(duplicate);
                    crate::dynamic_store::validate_dynamic_graph(&graph).unwrap();
                    write_json(&path, &graph).unwrap();
                    BEFORE_PROMPT_SNAPSHOT.set(Some(Box::new(|_| {})));
                    armed.send(()).unwrap();
                }
            }))
        },
    );
    let skipped_snapshot = BEFORE_PROMPT_SNAPSHOT.take().is_some();
    success(&finished);
    ready
        .try_recv()
        .expect("duplicate End injected at Run completion");
    assert_no_draft(&finished);
    assert!(skipped_snapshot, "ambiguous End reached ACP admission");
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
            .with_delivery(parent, claim, None, 0, move |_| {
                live.lock().unwrap().clone()
            })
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
    assert_no_draft(&finished);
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

#[test]
fn workflow_continued_worker_publishes_only_its_second_attempt() {
    let temp = tempdir().unwrap();
    let mut dev = worker(
        "dev",
        Some(serde_json::json!({
            "kind": "json", "artifact": "implementation-result", "schema": {"result": "boolean"}
        })),
    );
    dev["success_condition"] = serde_json::json!({"expression": "$.result == true"});
    let command = workflow_command(
        serde_json::json!([dev]),
        serde_json::json!([
            { "from": "dev", "to": "$end", "on": "success" },
            { "from": "dev", "to": "dev", "on": "failure", "session": "continue" }
        ]),
    );
    let finished = run_fixture(&temp, "delivery-workflow-continue", &command);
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

#[test]
fn workflow_current_plan_edit_after_dispatch_publishes_only_the_new_successor() {
    use crate::execution_plan::{
        ExecutionPlanSaveCommand, ExecutionPlanTarget, WorkflowAuthoringDraft,
    };

    let temp = tempdir().unwrap();
    let (saved, receipt) = mpsc::channel();
    let configure = |app: App, run: &RunState, claim: DeliveryTask| {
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
                let result = editor.save_conversation_execution_plan(&ExecutionPlanSaveCommand {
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
                let _ = saved.send((view.plan_revision, result));
            }
        }))
    };
    let finished = run_fixture_with(
        &temp,
        "delivery-workflow",
        &single_worker_command(None),
        configure,
    );
    let (previous, result) = receipt.try_recv().expect("plan edit at dev NodeStarted");
    let saved = result.expect("edit running remote Workflow");
    assert!(saved.complete);
    assert_eq!(saved.plan_revision, previous + 1);
    assert!(matches!(saved.targets.as_slice(), [target]
        if target.target == ExecutionPlanTarget::Current && target.committed));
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
    assert_no_draft(&finished);
}

#[test]
fn auto_bootstrap_end_publishes_the_outer_delivery() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto", &auto_command());
    success(&finished);
    assert_eq!(prompts(&finished), [("bootstrap".to_string(), true)]);
    assert_published_pass(&finished, "bootstrap", Some("ai-dynamic"), 2);
    let locator = &record(&finished).source.locator;
    assert_eq!(locator.outer_attempt_id.as_deref(), Some("attempt-001"));
    assert_eq!(locator.attempt_id, "attempt-001");
}

#[test]
fn auto_single_successor_ends_with_its_own_delivery() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-single", &auto_command());
    success(&finished);
    // The bootstrap turn opened a draft that the successor's turn replaced:
    // only the turn whose End proposal closed the dynamic run may publish.
    assert_eq!(
        prompts(&finished),
        [
            ("bootstrap".to_string(), true),
            ("worker-1".to_string(), true),
            ("worker-1".to_string(), false)
        ]
    );
    assert_published_pass(&finished, "worker-1", Some("ai-dynamic"), 3);
}

#[test]
fn auto_successor_finalize_retries_only_the_failed_control() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-single-finalize503", &auto_command());
    success(&finished);
    // Exactly two business begins and one publish, with no retry of the author.
    assert_published_pass(&finished, "worker-1", Some("ai-dynamic"), 3);
    assert_successor_finalize_retry(&finished, &record(&finished), 0);
}

#[test]
fn auto_successor_finalize_retry_preserves_the_reminder_budget() {
    use crate::provider::MAX_ARTIFACT_FINALIZE_REMINDERS;

    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-single-reminder503", &auto_command());
    finished.cleanup.as_ref().unwrap();
    let run = finished.result.as_ref().unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.outcome, None);
    assert_eq!(run.pause_reason, Some(PauseReason::RuntimeAbnormal));

    let record = record(&finished);
    let locator = &record.source.locator;
    assert_eq!(locator.node_id, "worker-1");
    assert_eq!(record.source.retry_attempt, 0);
    assert_eq!(record.revision, 2, "two business begins, no publication");
    assert!(record.draft.is_none());
    assert_successor_finalize_retry(&finished, &record, MAX_ARTIFACT_FINALIZE_REMINDERS);

    // A pause on the original 503 is not reminder exhaustion. The leaf owns
    // the structured error, while the outer Run aggregates its pause reason.
    let graph: DynamicGraphState = read_json(&finished.paths.dynamic_graph_file(
        &finished.task_id,
        &run.id,
        &locator.round_id,
        locator.outer_node_id.as_deref().unwrap(),
        locator.outer_attempt_id.as_deref().unwrap(),
    ))
    .unwrap();
    let leaf = graph
        .nodes
        .iter()
        .find(|n| n.id == locator.node_id)
        .unwrap();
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

fn assert_successor_finalize_retry(finished: &Finished, record: &DeliveryRecord, reminders: u32) {
    let wire = wire_prompts(finished);
    let controls = 1 + reminders as usize + 1; // initial finalize, reminders, one retry
    assert_eq!(wire.len(), 2 + controls, "unexpected wire turns: {wire:?}");
    assert_eq!(wire[0]["node"], "bootstrap");
    assert_eq!(wire[0]["delivery"], true);
    let session = wire[1]["sessionId"].as_str().unwrap();
    assert!(!session.is_empty());
    for (index, row) in wire[1..].iter().enumerate() {
        assert_eq!(row["node"], "worker-1");
        assert_eq!(row["sessionId"], session);
        assert_eq!(row["delivery"], index == 0);
    }
    let input =
        |name: &str| read_json::<serde_json::Value>(&finished.paths.repo_root.join(name)).unwrap();
    assert_eq!(
        input("wire-control-retry.json"),
        input("wire-finalize-resend.json"),
        "retry changed the finalize input"
    );
    let attempt = dynamic_attempt(finished, record);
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
    assert_ne!(event_id, record.source.prompt_event_id);
    let event = crate::acp::timeline::read_indexed_timeline_item(&attempt.timeline, event_id)
        .unwrap()
        .unwrap()
        .event;
    let raw = event.raw.unwrap();
    assert_eq!(raw["promptId"], finalize.prompt_id);
    assert_eq!(raw["hiddenFromChat"], true);
    assert_eq!(raw["reason"], "artifactFinalize");
}

#[test]
fn auto_single_continued_successor_ends_with_its_own_delivery() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-single-continue", &auto_command());
    success(&finished);
    // Compare the session IDs actually used by session/prompt, not just the
    // requested continuation in bootstrap's proposal. Only ownership changes.
    let wire = wire_prompts(&finished);
    let session = wire[0]["sessionId"].as_str().unwrap();
    assert!(!session.is_empty());
    assert_eq!(
        wire,
        [
            serde_json::json!({"node":"bootstrap", "sessionId":session, "delivery":true}),
            serde_json::json!({"node":"worker-1", "sessionId":session, "delivery":true}),
            serde_json::json!({"node":"worker-1", "sessionId":session, "delivery":false}),
        ]
    );
    assert_published_pass(&finished, "worker-1", Some("ai-dynamic"), 3);
    let finalize = latest_dynamic_prompt(&finished);
    assert!(finalize.hidden_from_chat);
    assert!(finalize.prompt_id.starts_with("artifact-finalize-"));
}

#[test]
fn auto_bootstrap_end_without_a_draft_publishes_nothing() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-missing", &auto_command());
    success(&finished);
    assert_eq!(prompts(&finished), [("bootstrap".to_string(), true)]);
    assert_no_draft(&finished);
}

#[test]
fn auto_stop_during_retry_fence_records_no_retry() {
    use crate::acp::events::AFTER_FAILED_RETRY_SNAPSHOT;
    use crate::app::AcpPromptLifecycleEvent;

    let temp = tempdir().unwrap();
    let (stopped, receipt) = mpsc::channel();
    let configure = move |app: App, run: &RunState, claim| {
        let app = bind(app, run, claim);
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
    assert_eq!(prompts(&finished), [("bootstrap".to_string(), true)]);
    let record = record(&finished);
    assert_eq!(path, dynamic_attempt(&finished, &record).snapshot);
    assert_eq!(record.revision, 1);
    assert!(record.draft.is_none());

    let locator = &record.source.locator;
    let events = std::fs::read_to_string(finished.paths.dynamic_events_file(
        &finished.task_id,
        &run.id,
        &locator.round_id,
        locator.outer_node_id.as_deref().unwrap(),
        locator.outer_attempt_id.as_deref().unwrap(),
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

#[test]
fn auto_auto_retry_publishes_only_the_current_delivery() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-retry", &auto_command());
    success(&finished);
    assert_eq!(
        prompts(&finished),
        [
            ("bootstrap".to_string(), true),
            ("bootstrap".to_string(), true)
        ]
    );
    let record = record(&finished);
    // The resend is the second attempt of the same visible turn: one more
    // begin, a fresh directory, and a single publication.
    assert_eq!(record.source.retry_attempt, 1);
    assert_eq!(record.revision, 3, "two begins and only one publish");
    assert!(
        matches!(
            &record.draft,
            Some(Delivery::Pass { note: Some(note), .. }) if note == "current"
        ),
        "unexpected retry draft: {:?}",
        record.draft
    );
    let hidden = format!("\n\n<hidden data-gold-band-hidden=\"true\" title=\"{SECTION}\">");
    let wire_input = |file: &str| {
        let blocks: Vec<serde_json::Value> =
            read_json(&finished.paths.repo_root.join(file)).unwrap();
        let (before_delivery, section) = blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .find_map(|text| text.split_once(hidden.as_str()))
            .expect("hidden delivery section");
        let directory = section
            .trim_start()
            .lines()
            .next()
            .and_then(|line| line.split('`').nth(1))
            .expect("delivery directory in the hidden section");
        // The retried bootstrap must not see its own newly opened session as
        // an additional continuation option, even if other runtime data changes.
        let (context, input) = before_delivery
            .rsplit_once("</hidden>")
            .expect("AUTO runtime context");
        let (sessions, _) = context
            .split_once("Resumable session nodes in the current chain:")
            .and_then(|(_, rest)| rest.split_once("## Runtime limits"))
            .expect("AUTO resumable session list");
        assert!(input.contains(REQUEST));
        (
            directory.to_string(),
            input.to_string(),
            sessions.to_string(),
        )
    };
    let (first_dir, first_input, first_sessions) = wire_input("wire-first-prompt.json");
    let (retry_dir, retry_input, retry_sessions) = wire_input("wire-prompt.json");
    assert_ne!(
        first_dir, retry_dir,
        "the automatic retry must get a fresh directory"
    );
    assert_eq!(first_input, retry_input, "retry changed the business input");
    assert_eq!(first_sessions.trim(), "- none");
    assert_eq!(
        first_sessions, retry_sessions,
        "retry changed resumable sessions"
    );
}

#[test]
fn auto_control_turn_auto_retry_keeps_the_business_delivery() {
    let temp = tempdir().unwrap();
    let finished = run_fixture(&temp, "delivery-auto-repair-retry", &auto_command());
    success(&finished);
    // The bootstrap turn delivers and then proposes an output the runtime
    // cannot accept. Its repair is a hidden control turn the scheduler sends
    // under its own identity: a transient failure of that turn is retried the
    // same way, without reopening the business turn that owns the delivery.
    assert_eq!(
        prompts(&finished),
        [
            ("bootstrap".to_string(), true),
            ("bootstrap".to_string(), false),
            ("bootstrap".to_string(), false)
        ]
    );
    assert_published_pass(&finished, "bootstrap", Some("ai-dynamic"), 2);
    let retry = latest_dynamic_prompt(&finished);
    assert!(retry.hidden_from_chat);
    assert!(retry.prompt_id.ends_with("-dynamic-repair-1"));
    assert_eq!(retry.retry_attempt, 1);
}

#[test]
fn unbound_remote_runs_carry_no_delivery_section() {
    for (fixture, command) in [
        ("delivery-workflow", single_worker_command(None)),
        ("delivery-auto", auto_command()),
    ] {
        let temp = tempdir().unwrap();
        let legacy = Arc::new(LegacyProbe::default());
        let finished = run_fixture_with(&temp, fixture, &command, |app, _, _| {
            app.with_completion_protocol_section_resolver(legacy.clone())
        });
        success(&finished);
        assert!(
            legacy.0.get().is_some(),
            "unbound {fixture} skipped the legacy resolver"
        );
        assert!(
            prompts(&finished).iter().all(|(_, delivery)| !delivery),
            "{fixture}"
        );
        assert!(
            !finished
                .paths
                .user_gold_band_dir()
                .join("multica-delivery")
                .exists(),
            "{fixture}"
        );
    }
}
