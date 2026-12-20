use super::*;
use gold_band::app::{RuntimeLifecycleEvent, RuntimeRecoveryCoordinator};
use gold_band::domain::PauseReason;
use gold_band::runtime::RuntimeExecutionPhase;
use std::sync::mpsc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);

fn checkpoint() -> (
    impl Fn() + Send + Sync,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (arrive, arrived) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let once = Mutex::new(Some(released));
    let wait = move || {
        if let Some(released) = once.lock().unwrap().take() {
            arrive.send(()).unwrap();
            released.recv_timeout(TIMEOUT).unwrap();
        }
    };
    (wait, arrived, release)
}

#[test]
fn suspended_completion_cannot_overwrite_the_resumed_driver_with_the_same_receipt() {
    check_suspended_completion(false);
}

#[test]
fn suspended_background_reload_failure_cannot_pause_the_resumed_driver() {
    check_suspended_completion(true);
}

fn check_suspended_completion(fail_reload: bool) {
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![document(&app)], false));
    let recovery = RuntimeRecoveryCoordinator::new(app.paths.repo_root.join("core.db"));
    recovery
        .complete_startup_recovery(Default::default())
        .unwrap();
    let control = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(provider.clone()),
    )
    .with_runtime_recovery(recovery.clone());
    let (hold_old, old_completed, release_old) = checkpoint();
    let old = app
        .with_runtime_recovery(recovery)
        .with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(event, RuntimeLifecycleEvent::NodeCompleted { .. }) {
                hold_old();
            }
        }));
    // Background continue commits admission before validating agent options on
    // its driver thread. Hold that thread until the old driver has returned.
    let (hold_new, new_admitted, release_new) = checkpoint();
    let diagnostics = control.provider_diagnostics();
    let resumed = control
        .clone_for_background()
        .with_provider_diagnostics_source(Arc::new(move || {
            hold_new();
            Ok(diagnostics.clone())
        }));
    std::thread::scope(|scope| {
        let task_for_old = &task;
        let first = scope.spawn(move || {
            if fail_reload {
                old.run_start_background(task_for_old, None)
            } else {
                old.run_start(task_for_old, None)
            }
        });
        old_completed.recv_timeout(TIMEOUT).unwrap();
        let paused = control
            .run_pause(&task, "run-001", PauseReason::ProcessInterrupted)
            .unwrap();
        let evidence = fs::read(receipt(&control, &task, &paused)).unwrap();
        let second = scope.spawn(|| resumed.run_continue_background(&task, "run-001", None, None));
        new_admitted.recv_timeout(TIMEOUT).unwrap();
        let admitted = control.run_status(&task, "run-001").unwrap();
        let revision = control
            .paths
            .execution_plan_revision_file(&task, &paused.id, 1);
        let hidden = revision.with_extension("held");
        if fail_reload {
            // Only the old driver will reload during this interval.
            fs::rename(&revision, &hidden).unwrap();
        }
        release_old.send(()).unwrap();
        first.join().unwrap().unwrap();
        if fail_reload {
            // The background App is the last owner of the lifecycle subscriber.
            // Its release fences the error handler, not just the NodeCompleted callback.
            assert_eq!(
                old_completed.recv_timeout(TIMEOUT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            fs::rename(&hidden, &revision).unwrap();
        }
        let after_old = control.run_status(&task, "run-001").unwrap();
        release_new.send(()).unwrap();
        let completed = second.join().unwrap();
        assert_eq!(
            admitted.execution.phase,
            RuntimeExecutionPhase::Transitioning
        );
        assert!(admitted.execution.revision > paused.execution.revision);
        assert_ne!(
            admitted.execution.recovery_candidate_token,
            paused.execution.recovery_candidate_token
        );
        assert_eq!(after_old.execution.revision, admitted.execution.revision);
        assert_eq!(
            after_old.execution.recovery_candidate_token,
            admitted.execution.recovery_candidate_token
        );
        assert_eq!(after_old.status, RunStatus::Running);
        let completed = completed.unwrap();
        assert_eq!(completed.outcome, Some(RunOutcome::Success));
        assert_eq!(
            completed.execution.revision,
            admitted.execution.revision + 1
        );
        assert_eq!(
            fs::read(receipt(&control, &task, &completed)).unwrap(),
            evidence
        );
        assert_eq!(provider.calls.lock().unwrap().len(), 1);
    });
}

pub(super) fn pause_at_completion(app: App, provider: &Provider) -> App {
    let control = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(provider.clone()),
    );
    app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if let RuntimeLifecycleEvent::NodeCompleted {
            task_id,
            run_id,
            node_id,
            ..
        } = event
            && node_id == "verify"
        {
            control
                .run_pause(&task_id, &run_id, PauseReason::ProcessInterrupted)
                .unwrap();
        }
    }))
}

#[test]
fn manual_completion_cannot_commit_a_decision_after_pause() {
    check_manual_pause(false);
}

#[test]
fn background_manual_completion_acknowledges_pause_not_a_started_run() {
    check_manual_pause(true);
}

fn submit_review(app: &App, task: &str, run: &str, background: bool) -> anyhow::Result<RunState> {
    if background {
        let lease =
            app.reserve_manual_check_submission(task, run, "round-001", "verify", "attempt-001")?;
        app.submit_manual_check_background(
            task,
            run,
            "round-001",
            "verify",
            "attempt-001",
            NodeOutcome::Success,
            lease,
        )
    } else {
        app.submit_manual_check(
            task,
            run,
            "round-001",
            "verify",
            "attempt-001",
            NodeOutcome::Success,
        )
    }
}

#[test]
fn manual_precommit_failure_keeps_the_receipt_owner_for_resubmission() {
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![document(&app)], true));
    let review = app.run_start(&task, None).unwrap();
    let file = receipt(&app, &task, &review);
    let original = fs::read(&file).unwrap();
    let path = app
        .paths
        .node_file(&task, &review.id, "round-001", "verify", "attempt-001");
    let before: NodeState = read_json(&path).unwrap();
    assert!(before.runtime_execution_id.is_some());
    fs::remove_file(&file).unwrap();
    let failure = submit_review(&app, &task, &review.id, true).unwrap_err();
    assert_eq!(
        gold_band::runtime_error::normalize_runtime_error(&failure).code_str(),
        DependencyError::Unverified.code()
    );
    fs::write(&file, original).unwrap();
    let after: NodeState = read_json(&path).unwrap();
    assert!(after.manual_check_pending);
    assert_eq!(after.runtime_execution_id, before.runtime_execution_id);
    assert_eq!(after.finished_at, before.finished_at);
    assert_eq!(
        app.run_status(&task, &review.id).unwrap().pause_reason,
        Some(PauseReason::RuntimeAbnormal)
    );
    assert_eq!(
        submit_review(&app, &task, &review.id, true)
            .unwrap()
            .outcome,
        Some(RunOutcome::Success)
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}

fn desktop_task(app: &App, flow: WorkflowDsl) -> String {
    let (task, _) = save(app, flow);
    write_json(
        &app.paths
            .task_dir(&task)
            .join("authoring/conversation.json"),
        &json!({"version": VERSION, "source": "desktop", "runMode": "workflow",
            "titleAutoGenerated": false, "createdAt": "0Z"}),
    )
    .unwrap();
    task
}

fn desktop_review(app: &App, flow: WorkflowDsl) -> (String, RunState) {
    let task = desktop_task(app, flow);
    let review = app.run_start(&task, None).unwrap();
    assert_eq!(review.pause_reason, Some(PauseReason::WaitingForUserInput));
    (task, review)
}

fn review_locator(app: &App, run: &RunState) -> gold_band::app::intervention::InterventionLocator {
    gold_band::app::intervention::InterventionLocator {
        project_id: app.paths.project_id.clone(),
        task_id: run.task_id.clone(),
        run_id: run.id.clone(),
        round_id: "round-001".into(),
        node_id: "verify".into(),
        attempt_id: "attempt-001".into(),
        outer_node_id: None,
        outer_attempt_id: None,
    }
}

#[cfg(windows)]
#[test]
fn review_commit_round_write_failure_can_finish_without_another_review() {
    check_partial_review_commit(false, DispatchSource::Recover);
}

#[cfg(windows)]
#[test]
fn review_commit_run_write_failure_can_finish_without_another_review() {
    check_partial_review_commit(true, DispatchSource::Recover);
}

#[cfg(windows)]
#[test]
fn final_boundary_foreground_continue_advances_a_committed_review() {
    check_partial_review_commit(false, DispatchSource::Continue);
}

#[cfg(windows)]
#[test]
fn final_boundary_background_continue_advances_a_committed_review() {
    check_partial_review_commit(true, DispatchSource::ContinueBackground);
}

#[cfg(windows)]
fn check_partial_review_commit(block_run: bool, source: DispatchSource) {
    use std::os::windows::fs::OpenOptionsExt;
    let (_dir, app, provider) = fixture(false);
    let (task, review) = desktop_review(&app, workflow(&app, vec![document(&app)], true));
    let evidence = fs::read(receipt(&app, &task, &review)).unwrap();
    let target = if block_run {
        app.paths.run_file(&task, &review.id)
    } else {
        app.paths.round_file(&task, &review.id, "round-001")
    };
    // Let the node commit, but deny atomic replacement of the next file.
    let hold = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(target)
        .unwrap();
    let result = submit_review(&app, &task, &review.id, true);
    drop(hold);
    result.unwrap_err();
    let node: NodeState =
        read_json(
            &app.paths
                .node_file(&task, &review.id, "round-001", "verify", "attempt-001"),
        )
        .unwrap();
    assert_eq!(node.outcome, Some(NodeOutcome::Success));
    assert!(!node.manual_check_pending);
    let offer = app
        .inspect_runtime_resume(review_locator(&app, &review))
        .unwrap()
        .offer;
    let done = match source {
        DispatchSource::Recover => {
            app.execute_runtime_resume(offer, Default::default())
                .unwrap()
                .1
        }
        DispatchSource::Continue => app.run_continue(&task, &review.id, None, None).unwrap(),
        DispatchSource::ContinueBackground => app
            .run_continue_background(&task, &review.id, None, None)
            .unwrap(),
        _ => unreachable!(),
    };
    assert_eq!(done.outcome, Some(RunOutcome::Success));
    assert_eq!(fs::read(receipt(&app, &task, &done)).unwrap(), evidence);
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}

#[test]
fn review_commit_recovery_does_not_admit_an_ordinary_worker_failure() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Provider {
        fail_once: true,
        ..Default::default()
    };
    let app = support::app_with_available_claude_provider(
        Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap(),
        Box::new(provider.clone()),
    );
    let app = pause_at_completion(app, &provider);
    let task = desktop_task(&app, workflow(&app, vec![], false));
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
    let path = app
        .paths
        .node_file(&task, &run.id, "round-001", "verify", "attempt-001");
    let mut node: NodeState = read_json(&path).unwrap();
    assert_eq!(node.outcome, Some(NodeOutcome::Failure));
    // A configured review flag alone is never evidence of a submitted decision.
    node.resolved_config
        .insert("manualCheck".into(), true.into());
    write_json(&path, &node).unwrap();
    assert!(
        app.inspect_runtime_resume(review_locator(&app, &run))
            .is_err()
    );
    assert!(
        app.run_recover_completed_background(
            &task,
            &run.id,
            "round-001",
            "verify",
            "attempt-001",
            run.execution.revision,
        )
        .is_err()
    );
    assert_eq!(
        app.run_status(&task, &run.id).unwrap().execution,
        run.execution
    );
}

#[test]
fn review_commit_failure_edge_resumes_only_the_successor_on_desktop() {
    let (_dir, app, provider) = fixture(false);
    let mut flow = two_steps(&app, true);
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut flow.nodes[0] else {
        unreachable!()
    };
    worker.dependencies.push(document(&app));
    flow.edges[0].to = "$end".into();
    flow.edges
        .push(serde_json::from_value(json!({"from":"verify","to":"read","on":"failure"})).unwrap());
    let (finished, done) = mpsc::channel();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if matches!(event, RuntimeLifecycleEvent::RunCompleted { .. }) {
            let _ = finished.send(());
        }
    }));
    let (task, review) = desktop_review(&app, flow);
    // A rejection must not require proof of successful delivery, on either
    // the original submission or subsequent recovery of its failure edge.
    fs::remove_file(receipt(&app, &task, &review)).unwrap();
    let blocked = app.paths.node_dir(&task, &review.id, "round-001", "read");
    fs::write(&blocked, "not a directory").unwrap();
    app.submit_manual_check(
        &task,
        &review.id,
        "round-001",
        "verify",
        "attempt-001",
        NodeOutcome::Failure,
    )
    .unwrap_err();
    fs::remove_file(blocked).unwrap();
    let paused = app.run_status(&task, &review.id).unwrap();
    assert_eq!(paused.pause_reason, Some(PauseReason::RuntimeAbnormal));
    let node: NodeState =
        read_json(
            &app.paths
                .node_file(&task, &review.id, "round-001", "verify", "attempt-001"),
        )
        .unwrap();
    assert_eq!(node.outcome, Some(NodeOutcome::Failure));
    assert!(!node.manual_check_pending);
    let offer = app
        .inspect_runtime_resume(review_locator(&app, &paused))
        .unwrap()
        .offer;
    let (_, successor) = app
        .execute_runtime_resume(offer, Default::default())
        .unwrap();
    assert_eq!(successor.current_node.as_deref(), Some("read"));
    done.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(
        app.run_status(&task, &review.id).unwrap().outcome,
        Some(RunOutcome::Success)
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 2);
}

fn check_manual_pause(background: bool) {
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![document(&app)], true));
    let app = pause_at_completion(app, &provider);
    let review = app.run_start(&task, None).unwrap();
    let result = submit_review(&app, &task, &review.id, background).unwrap();
    let paused = app.run_status(&task, &review.id).unwrap();
    assert_eq!(paused.pause_reason, Some(PauseReason::ProcessInterrupted));
    assert_eq!(result.status, paused.status);
    assert_eq!(result.pause_reason, paused.pause_reason);
    assert_eq!(result.execution, paused.execution);
    assert_eq!(
        app.run_continue(&task, &review.id, None, None)
            .unwrap()
            .outcome,
        Some(RunOutcome::Success)
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}

#[cfg(windows)]
#[test]
fn failed_continue_write_keeps_the_signed_execution_retryable() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![document(&app)], false));
    let app = pause_at_completion(app, &provider);
    app.run_start(&task, None).unwrap();
    let paused = app.run_status(&task, "run-001").unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    let path = app
        .paths
        .node_file(&task, &paused.id, "round-001", "verify", "attempt-001");
    let before: NodeState = read_json(&path).unwrap();
    assert!(before.runtime_execution_id.is_some());
    // Permit reads and writes but deny atomic replacement of run.json alone.
    let hold = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(app.paths.run_file(&task, &paused.id))
        .unwrap();
    let error = app.run_continue(&task, &paused.id, None, None).unwrap_err();
    drop(hold);
    assert!(
        error.downcast_ref::<std::io::Error>().is_some(),
        "{error:#}"
    );
    assert_eq!(
        app.run_status(&task, &paused.id)
            .unwrap()
            .execution
            .revision,
        paused.execution.revision
    );
    let after: NodeState = read_json(&path).unwrap();
    assert_eq!(after.runtime_execution_id, before.runtime_execution_id);
    assert_eq!(
        app.run_continue(&task, &paused.id, None, None)
            .unwrap()
            .outcome,
        Some(RunOutcome::Success)
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}

fn require_next_document(app: &App, task: &str, run_id: &str, dep: WorkflowDependency) {
    use gold_band::execution_plan::{
        ExecutionPlanSaveCommand, ExecutionPlanTarget, WorkflowAuthoringDraft,
    };
    let run = app.run_status(task, run_id).unwrap();
    let view = app
        .get_conversation_execution_plan(
            &app.paths.project_id,
            task,
            run.task_uuid.as_deref().unwrap(),
            run_id,
        )
        .unwrap();
    let mut flow = view.current_workflow.unwrap();
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut flow.nodes[1] else {
        panic!()
    };
    worker.dependencies.push(dep);
    let mut bindings = view.current_model_bindings;
    migrate_authoring_workflow(&mut flow, &mut bindings, None).unwrap();
    app.save_conversation_execution_plan(&ExecutionPlanSaveCommand {
        project_id: view.project_id,
        task_id: view.task_id,
        task_uuid: view.task_uuid,
        run_id: view.run_id,
        operation_id: None,
        target: ExecutionPlanTarget::Current,
        expected_plan_revision: view.plan_revision,
        expected_authoring_revision: view.authoring_revision,
        expected_run_status: view.run_status,
        expected_current_round: view.current_round,
        expected_current_node: view.current_node,
        expected_current_attempt: view.current_attempt,
        workflow: Some(WorkflowAuthoringDraft {
            workflow: flow,
            model_bindings: bindings,
        }),
        auto_config: None,
    })
    .unwrap();
}

fn two_steps(app: &App, manual_first: bool) -> WorkflowDsl {
    let mut flow = workflow(app, vec![], manual_first);
    let mut second = flow.nodes[0].clone();
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut second else {
        panic!()
    };
    worker.id = "read".into();
    worker.manual_check = Some(false);
    flow.nodes.push(second);
    flow.edges[0].to = "read".into();
    flow.edges
        .push(serde_json::from_value(json!({"from":"read","to":"$end","on":"success"})).unwrap());
    flow
}

#[test]
fn recover_completed_dispatches_the_plan_published_during_preflight() {
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, two_steps(&app, false));
    let paused = pause_at_completion(app, &provider);
    paused.run_start(&task, None).unwrap();
    let run = paused.run_status(&task, "run-001").unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    let control = support::app_with_available_claude_provider(
        paused.paths.repo_root.clone(),
        Box::new(provider.clone()),
    );
    let document = document(&control);
    let path = resources::resolve(&control.paths, &document).unwrap();
    let diagnostics = control.provider_diagnostics();
    let (hold, started, release) = checkpoint();
    let (settle, settled) = mpsc::channel();
    let app = control
        .clone_for_background()
        .with_provider_diagnostics_source(Arc::new(move || {
            hold();
            Ok(diagnostics.clone())
        }))
        .with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(
                event,
                RuntimeLifecycleEvent::RunCompleted { .. }
                    | RuntimeLifecycleEvent::RunPaused { .. }
            ) {
                let _ = settle.send(());
            }
        }));
    std::thread::scope(|scope| {
        let recovery = scope.spawn(|| {
            app.run_recover_completed_background(
                &task,
                &run.id,
                "round-001",
                "verify",
                "attempt-001",
                run.execution.revision,
            )
        });
        started.recv_timeout(TIMEOUT).unwrap();
        require_next_document(&control, &task, &run.id, document);
        release.send(()).unwrap();
        recovery.join().unwrap().unwrap();
    });
    settled.recv_timeout(TIMEOUT).unwrap();
    let prompts = provider.calls.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains(path.file_name().unwrap()),
        "recovery dispatched a stale worker"
    );
    let completed = control.run_status(&task, &run.id).unwrap();
    assert_eq!(completed.outcome, Some(RunOutcome::Success));
    assert!(receipt(&control, &task, &completed).is_file());
}

#[derive(Clone, Copy, Debug)]
enum DispatchSource {
    Start,
    Review,
    ReviewBackground,
    Continue,
    ContinueBackground,
    Recover,
}

fn check_reservation_failure(source: DispatchSource) {
    let (_dir, app, provider) = fixture(false);
    let manual = matches!(
        source,
        DispatchSource::Review | DispatchSource::ReviewBackground
    );
    let (task, _) = save(&app, two_steps(&app, manual));
    let blocker = app.paths.node_dir(&task, "run-001", "round-001", "read");
    let run = if matches!(source, DispatchSource::Start) {
        None
    } else {
        let initial = support::app_with_available_claude_provider(
            app.paths.repo_root.clone(),
            Box::new(provider.clone()),
        );
        let initial = if manual {
            initial
        } else {
            pause_at_completion(initial, &provider)
        };
        initial.run_start(&task, None).unwrap();
        let run = initial.run_status(&task, "run-001").unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        Some(run)
    };
    let app = if run.is_none() {
        let blocked = blocker.clone();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(event, RuntimeLifecycleEvent::NodeCompleted {node_id, ..} if node_id == "verify") {
                fs::write(&blocked, "not a directory").unwrap();
            }
        }))
    } else {
        fs::write(&blocker, "not a directory").unwrap();
        app
    };
    let result = match source {
        DispatchSource::Start => app.run_start(&task, None),
        DispatchSource::Review | DispatchSource::ReviewBackground => submit_review(
            &app,
            &task,
            "run-001",
            matches!(source, DispatchSource::ReviewBackground),
        ),
        DispatchSource::Continue => app.run_continue(&task, "run-001", None, None),
        DispatchSource::ContinueBackground => {
            app.run_continue_background(&task, "run-001", None, None)
        }
        DispatchSource::Recover => app.run_recover_completed_background(
            &task,
            "run-001",
            "round-001",
            "verify",
            "attempt-001",
            run.unwrap().execution.revision,
        ),
    };
    assert!(result.is_err(), "{source:?}: {result:?}");
    let failed = app.run_status(&task, "run-001").unwrap();
    assert_eq!(failed.current_node.as_deref(), Some("verify"));
    let state: NodeState =
        read_json(
            &app.paths
                .node_file(&task, &failed.id, "round-001", "verify", "attempt-001"),
        )
        .unwrap();
    assert_eq!(state.status, RunStatus::Completed);
    assert_eq!(state.outcome, Some(NodeOutcome::Success));
    assert!(!state.manual_check_pending);
    assert_eq!(
        failed.status,
        RunStatus::Paused,
        "{source:?}: stranded at {:?} r{}",
        failed.execution.phase,
        failed.execution.revision
    );
    assert_eq!(failed.pause_reason, Some(PauseReason::RuntimeAbnormal));
    assert_eq!(failed.execution.phase, RuntimeExecutionPhase::Paused);
    let round: RoundState =
        read_json(&app.paths.round_file(&task, &failed.id, "round-001")).unwrap();
    assert_eq!(round.status, RunStatus::Paused);
    assert_eq!(round.trace.len(), 1);
    fs::remove_file(blocker).unwrap();
    let done = app.run_continue(&task, &failed.id, None, None).unwrap();
    assert_eq!(done.outcome, Some(RunOutcome::Success));
    assert_eq!(provider.calls.lock().unwrap().len(), 2);
}

#[test]
fn start_reservation_failure_is_retryable() {
    check_reservation_failure(DispatchSource::Start);
}
#[test]
fn manual_reservation_failure_is_retryable() {
    check_reservation_failure(DispatchSource::Review);
}
#[test]
fn manual_background_reservation_failure_is_retryable() {
    check_reservation_failure(DispatchSource::ReviewBackground);
}
#[test]
fn continue_reservation_failure_is_retryable() {
    check_reservation_failure(DispatchSource::Continue);
}
#[test]
fn continue_background_reservation_failure_is_retryable() {
    check_reservation_failure(DispatchSource::ContinueBackground);
}
#[test]
fn recover_reservation_failure_is_retryable() {
    check_reservation_failure(DispatchSource::Recover);
}

#[test]
fn manual_completion_dispatches_the_hot_edited_next_worker() {
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, two_steps(&app, true));
    let dep = document(&app);
    let path = resources::resolve(&app.paths, &dep).unwrap();
    let control = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(provider.clone()),
    );
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if let RuntimeLifecycleEvent::NodeCompleted {
            task_id,
            run_id,
            node_id,
            ..
        } = event
            && node_id == "verify"
        {
            require_next_document(&control, &task_id, &run_id, dep.clone());
        }
    }));
    let review = app.run_start(&task, None).unwrap();
    let done = app
        .submit_manual_check(
            &task,
            &review.id,
            "round-001",
            "verify",
            "attempt-001",
            NodeOutcome::Success,
        )
        .unwrap();
    let latest = app.current_run_workflow(&task, &done.id).unwrap();
    assert!(
        matches!(&latest.nodes[1], gold_band::dsl::NodeDsl::Worker(worker) if worker.dependencies.len() == 1)
    );
    let prompts = provider.calls.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains(path.file_name().unwrap()),
        "hot-edited requirement never reached the successor"
    );
    assert_eq!(done.outcome, Some(RunOutcome::Success));
    assert!(receipt(&app, &task, &done).is_file());
}

fn dynamic_parent(app: &App, provider: &Provider) -> String {
    init_git(app);
    let (child, _) = save(app, two_steps(app, false));
    let workflow_id = app.executable_task_workflow(&child).unwrap().id;
    *provider.dynamic_child.lock().unwrap() = Some(workflow_id.clone());
    let workflow = serde_json::from_value(json!({
        "version":VERSION,"id":"dynamic-flow","entry":"router","control":{"max_attempts":1,"max_rounds":1},
        "nodes":[{"id":"router","type":"ai-dynamic","agentStrategy":{"mode":"fixed","provider":"claude-acp","model":"deepseek"},
            "control":{"maxDynamicNodes":10,"maxFanout":2,"maxDepth":4,"maxParallel":2,"maxGroupDepth":2,"maxWorkflowInvocations":2,"allowNestedDynamic":false},
            "allowedWorkflows":[{"workflowId":workflow_id}]}],
        "edges":[{"from":"router","to":"$end","on":"success"}]
    })).unwrap();
    app.create_task_from_requirement(CreateTaskInput {
        title: None,
        description: None,
        requirement_file_name: None,
        requirement_content: "route".into(),
        workflow,
        workflow_template_id: None,
        origin: None,
    })
    .unwrap()
    .task
    .id
}

#[test]
fn child_continue_reservation_failure_is_retryable() {
    let (_dir, app, provider) = fixture(false);
    let task = dynamic_parent(&app, &provider);
    let initial = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(provider.clone()),
    );
    let parent = pause_at_completion(initial, &provider)
        .run_start(&task, None)
        .unwrap();
    let child = app.run_status(&task, "run-002").unwrap();
    assert_eq!(parent.status, RunStatus::Paused);
    assert_eq!(child.status, RunStatus::Paused);
    assert_eq!(child.current_node.as_deref(), Some("verify"));
    let blocker = app.paths.node_dir(&task, &child.id, "round-001", "read");
    fs::write(&blocker, "not a directory").unwrap();
    let _ = app.run_continue(&task, &parent.id, None, None);
    let failed = app.run_status(&task, &child.id).unwrap();
    assert!(failed.execution.revision > child.execution.revision);
    assert_eq!(failed.status, RunStatus::Paused);
    assert_eq!(failed.pause_reason, Some(PauseReason::RuntimeAbnormal));
    fs::remove_file(blocker).unwrap();
    assert_eq!(
        app.run_continue(&task, &child.id, None, None)
            .unwrap()
            .outcome,
        Some(RunOutcome::Success)
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 3);
}

#[test]
fn child_resume_checks_the_hot_edited_plan_before_admission() {
    let (_dir, app, provider) = fixture(false);
    let task = dynamic_parent(&app, &provider);
    let dep = document(&app);
    let control = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(provider.clone()),
    );
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if let RuntimeLifecycleEvent::NodeCompleted {
            task_id,
            run_id,
            node_id,
            ..
        } = event
            && run_id == "run-002"
        {
            match node_id.as_str() {
                "verify" => require_next_document(&control, &task_id, &run_id, dep.clone()),
                "read" => {
                    control
                        .run_pause(&task_id, &run_id, PauseReason::ProcessInterrupted)
                        .unwrap();
                }
                _ => {}
            }
        }
    }));
    let parent = app.run_start(&task, None).unwrap();
    assert_eq!(parent.status, RunStatus::Paused);
    let child = app.run_status(&task, "run-002").unwrap();
    assert_eq!(child.status, RunStatus::Paused);
    assert_eq!(child.current_node.as_deref(), Some("read"));
    let path = receipt(&app, &task, &child);
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let result = app.run_continue(&task, &parent.id, None, None);
    let rejected = app.run_status(&task, &child.id).unwrap();
    assert_eq!(
        rejected.execution.revision, child.execution.revision,
        "child admitted before receipt verification: {result:?}"
    );
    assert_eq!(rejected.pause_reason, child.pause_reason);
    fs::write(path, original).unwrap();
    assert_eq!(
        app.run_continue(&task, &child.id, None, None)
            .unwrap()
            .outcome,
        Some(RunOutcome::Success)
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 3);
}
