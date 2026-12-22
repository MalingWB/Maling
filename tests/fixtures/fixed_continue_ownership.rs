use super::*;
use gold_band::app::RuntimeLifecycleEvent;
use gold_band::process::background_command;
use gold_band::storage::{GoldBandPaths, load_settings_file, read_json, save_settings_file};
use std::sync::mpsc;
use std::time::Duration;

const TASK: &str = "task-continue-ownership";
const RUN: &str = "run-001";
const OBSERVER: &str = "GOLD_BAND_FIXED_CONTINUE_OBSERVER";
const EXITED_DURING_HANDOFF: i32 = 71;

fn child_repo() -> Option<Utf8PathBuf> {
    let repo = Utf8PathBuf::from(std::env::var(OBSERVER).ok()?);
    assert_eq!(repo.as_std_path(), std::env::current_dir().unwrap());
    assert!(std::env::var_os("GOLD_BAND_HOME").is_none());
    assert!(
        GoldBandPaths::new(repo.clone())
            .user_gold_band_dir()
            .starts_with(&repo)
    );
    Some(repo)
}

fn isolated(test: impl FnOnce(Utf8PathBuf)) {
    // Never mutate the process-wide environment of other tests.
    if std::env::var_os("GOLD_BAND_HOME").is_some() {
        let thread = std::thread::current();
        let child = background_command(std::env::current_exe().unwrap())
            .args(["--exact", thread.name().unwrap(), "--nocapture"])
            .env_remove("GOLD_BAND_HOME")
            .output()
            .unwrap();
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{child:?}"
        );
        return;
    }
    let temp = tempdir().unwrap();
    let repo = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    assert!(
        GoldBandPaths::new(repo.clone())
            .user_gold_band_dir()
            .starts_with(&repo)
    );
    test(repo);
}

// Same entry as CLI continue --recover-interrupted. Keep a synthetic provider
// even if the regression allows this second process to execute the workflow.
#[test]
#[ignore = "child of the fixed continue ownership tests"]
fn foreign_recovery() {
    let Some(repo) = child_repo() else {
        return;
    };
    let app = app_with_provider(repo.clone(), Box::new(RecordingProvider::default()));
    app.paths.validate_project_manifest().unwrap();
    let result = app.run_continue_foreground(TASK, RUN, true);
    assert!(
        matches!(&result, Err(e) if gold_band::acp::ownership::is_busy(e)),
        "{result:?}"
    );
    // Exercise the actual binary as well. Its private settings contain zero
    // configured Agents, so even a regression cannot launch a real adapter.
    let path = app.paths.user_settings_file();
    let mut settings = load_settings_file(&path).unwrap();
    settings.agents = Some(Default::default());
    save_settings_file(&path, &settings).unwrap();
    let cli = background_command(env!("CARGO_BIN_EXE_gold-band"))
        .current_dir(&repo)
        .env(
            "GOLD_BAND_HOME",
            app.paths.user_gold_band_dir().parent().unwrap(),
        )
        .args([
            "continue",
            "--task-id",
            TASK,
            "--run-id",
            RUN,
            "--recover-interrupted",
        ])
        .output()
        .unwrap();
    assert!(
        !cli.status.success() && String::from_utf8_lossy(&cli.stderr).contains("acp.attempt-busy"),
        "{cli:?}"
    );
    println!("foreign recovery rejected as busy");
}

fn probe_foreign_recovery(
    repo: &Utf8PathBuf,
    files: [&Utf8PathBuf; 4],
) -> std::io::Result<(std::process::Output, bool)> {
    let bytes = || files.map(|p| std::fs::read(p).ok());
    let before = bytes();
    assert!(
        before[..3].iter().all(Option::is_some),
        "missing running state"
    );
    let child = background_command(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "fixed_continue_ownership::foreign_recovery",
            "--nocapture",
        ])
        .env(OBSERVER, repo.as_str())
        .current_dir(repo)
        .output()?;
    Ok((child, before == bytes()))
}

fn verify_exclusion(repo: Utf8PathBuf, stage: RunStatus, background: bool) {
    let provider = InterruptedThenContinueProvider::default();
    let app = app_with_provider(repo.clone(), Box::new(provider.clone()));
    app.paths.provision_project_manifest().unwrap();
    write_dev_only_workflow(&app, TASK);
    assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
    let run_path = app.paths.run_file(TASK, RUN);
    let round = app.paths.round_file(TASK, RUN, "round-001");
    let node = app
        .paths
        .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
    let dir = node.parent().unwrap().to_owned();
    let snapshot = dir.join("acp.snapshot.json");
    let diagnostics = (*app.provider_diagnostics()).clone();
    let (checked, result) = mpsc::channel();
    let (done, settled) = mpsc::channel();
    let once = Mutex::new(Some(checked));
    // The actual driver checks diagnostics before launch (the node is
    // paused), then again after persisting Running and before Provider entry.
    let app = app
        .with_provider_diagnostics_source(Arc::new(move || {
            if read_json::<RunState>(&run_path)?.status == RunStatus::Running
                && read_json::<NodeState>(&node)?.status == stage
                && let Some(sender) = once.lock().unwrap().take()
            {
                sender
                    .send(probe_foreign_recovery(
                        &repo,
                        [&run_path, &round, &node, &snapshot],
                    )?)
                    .unwrap();
            }
            Ok(diagnostics.clone())
        }))
        .with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(
                event,
                RuntimeLifecycleEvent::RunCompleted { .. }
                    | RuntimeLifecycleEvent::RunPaused { .. }
            ) {
                let _ = done.send(());
            }
        }));
    let launch = if background {
        app.run_continue_background(TASK, RUN, None, None)
    } else {
        app.run_continue_foreground(TASK, RUN, false)
    };
    let (child, unchanged) = result
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|e| panic!("missed {stage:?} boundary: {e}, launch={launch:?}"));
    assert!(
        child.status.success()
            && String::from_utf8_lossy(&child.stdout).contains("foreign recovery rejected as busy"),
        "foreign recovery at {stage:?}, unchanged={unchanged}: {child:?}"
    );
    assert!(unchanged, "recovery changed active snapshots");
    launch.unwrap();
    settled.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        app.read_run_status(TASK, RUN).unwrap().status,
        RunStatus::Completed
    );
    assert_eq!(provider.invocations.lock().unwrap().len(), 2);
    if !background {
        let _released = gold_band::acp::ownership::AttemptLease::try_maintenance(&dir).unwrap();
    }
}

#[test]
fn background_launch_keeps_writer_after_commit() {
    isolated(|repo| verify_exclusion(repo, RunStatus::Paused, true));
}

#[test]
fn background_driver_keeps_writer_before_provider() {
    isolated(|repo| verify_exclusion(repo, RunStatus::Running, true));
}

#[test]
fn foreground_continue_owns_attempt_before_first_progress_publication() {
    isolated(|repo| {
        use gold_band::acp::ownership::{AttemptLease, is_busy};
        let app = app_with_provider(repo, Box::new(InterruptedThenContinueProvider::default()));
        app.paths.provision_project_manifest().unwrap();
        write_dev_only_workflow(&app, TASK);
        assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
        let events = app.paths.run_events_file(TASK, RUN);
        let progress = app.paths.run_progress_file(TASK, RUN);
        let dir = app
            .paths
            .attempt_dir(TASK, RUN, "round-001", "dev", "attempt-001");
        // Hold the next event publication after the public progress snapshot.
        // No second writer should be able to change the resolved attempt here.
        let (driver, busy) = gold_band::storage::with_jsonl_file_lock(&events, || {
            let driver = std::thread::spawn(move || app.run_continue_foreground(TASK, RUN, false));
            let start = std::time::Instant::now();
            while !std::fs::read_to_string(&progress)
                .unwrap_or_default()
                .contains("continuing run")
            {
                assert!(start.elapsed() < Duration::from_secs(10) && !driver.is_finished());
                std::thread::sleep(Duration::from_millis(10));
            }
            let busy = matches!(AttemptLease::try_maintenance(&dir), Err(ref err) if is_busy(err));
            Ok((driver, busy))
        })
        .unwrap();
        assert_eq!(driver.join().unwrap().unwrap().status, RunStatus::Completed);
        assert!(
            busy,
            "maintenance admitted during the foreground continue publication"
        );
    });
}

#[test]
fn foreground_driver_keeps_writer_before_provider() {
    isolated(|repo| verify_exclusion(repo, RunStatus::Running, false));
}

fn verify_successor(repo: Utf8PathBuf, new_round: bool) {
    let interrupted = app_with_provider(
        repo.clone(),
        Box::new(InterruptedThenContinueProvider::default()),
    );
    interrupted.paths.provision_project_manifest().unwrap();
    write_dev_only_workflow(&interrupted, TASK);
    let path = interrupted.paths.workflow_file(TASK);
    let mut workflow: serde_json::Value = read_json(&path).unwrap();
    let profile = interrupted
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.name == "验收")
        .unwrap()
        .id;
    workflow["entry"] = serde_json::json!("accept");
    workflow["nodes"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"accept", "type":"worker", "provider":"claude-acp", "profile":profile,
        "output":{"kind":"json","artifact":"accept-result","schema":{"result":"boolean","reason":"String"}},
        "success_condition":{"expression":"$.result == true"}
    }));
    workflow["nodes"][0]
        .as_object_mut()
        .unwrap()
        .remove("output");
    let edges = workflow["edges"].as_array_mut().unwrap();
    edges.push(serde_json::json!({"from":"accept","to":"$end","on":"success"}));
    edges.push(if new_round {
        serde_json::json!({"from":"accept","to":"$new-round","on":"failure","new_round_entry":"dev"})
    } else {
        serde_json::json!({"from":"accept","to":"dev","on":"failure"})
    });
    std::fs::write(&path, serde_json::to_vec(&workflow).unwrap()).unwrap();
    assert_eq!(
        interrupted.run_start(TASK, None).unwrap().status,
        RunStatus::Paused
    );
    let provider = NewRoundScopedContextProvider::default();
    let app = app_with_provider(repo.clone(), Box::new(provider.clone()));
    let round_id = if new_round { "round-002" } else { "round-001" };
    let run = app.paths.run_file(TASK, RUN);
    let round = app.paths.round_file(TASK, RUN, round_id);
    let node = app
        .paths
        .node_file(TASK, RUN, round_id, "dev", "attempt-001");
    let dir = node.parent().unwrap().to_owned();
    let snapshot = dir.join("acp.snapshot.json");
    let (checked, result) = mpsc::channel();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if matches!(event, RuntimeLifecycleEvent::NodeStarted {node_id, ..} if node_id == "dev") {
            checked
                .send(probe_foreign_recovery(
                    &repo,
                    [&run, &round, &node, &snapshot],
                ))
                .unwrap();
        }
    }));
    let launch = app.run_continue_foreground(TASK, RUN, false);
    let (child, unchanged) = result
        .try_recv()
        .unwrap_or_else(|_| panic!("missed successor: {launch:?}"))
        .unwrap();
    assert!(
        child.status.success()
            && String::from_utf8_lossy(&child.stdout).contains("foreign recovery rejected as busy"),
        "foreign recovery in {round_id}/dev, unchanged={unchanged}: {child:?}"
    );
    assert!(unchanged, "foreign recovery mutated active successor");
    assert_eq!(launch.unwrap().status, RunStatus::Completed);
    assert_eq!(provider.invocations.lock().unwrap().len(), 2);
    let _released = gold_band::acp::ownership::AttemptLease::try_maintenance(&dir).unwrap();
}

#[test]
fn successor_same_round_is_exclusive_before_provider() {
    isolated(|repo| verify_successor(repo, false));
}

#[test]
fn successor_new_round_is_exclusive_before_provider() {
    isolated(|repo| verify_successor(repo, true));
}

#[test]
fn first_start_is_exclusive_before_provider() {
    isolated(|repo| verify_initial_ownership(repo, false));
}

#[test]
fn manual_check_owns_the_attempt_until_transition() {
    isolated(|repo| verify_initial_ownership(repo, true));
}

fn pause_for_manual_check(app: &App) {
    let path = app.paths.workflow_file(TASK);
    let mut workflow: serde_json::Value = read_json(&path).unwrap();
    let dev = workflow["nodes"][0].as_object_mut().unwrap();
    dev.remove("output");
    dev.insert("manual_check".to_owned(), true.into());
    std::fs::write(&path, serde_json::to_vec(&workflow).unwrap()).unwrap();
    assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
}

#[test]
fn manual_check_background_reservation_excludes_maintenance_before_dispatch() {
    use gold_band::acp::ownership::{AttemptLease, is_busy};
    use gold_band::domain::NodeOutcome;
    isolated(|repo| {
        let provider = RecordingProvider::default();
        let app = app_with_provider(repo, Box::new(provider.clone()));
        app.paths.provision_project_manifest().unwrap();
        write_dev_only_workflow(&app, TASK);
        pause_for_manual_check(&app);
        let run = app.paths.run_file(TASK, RUN);
        let round = app.paths.round_file(TASK, RUN, "round-001");
        let node = app
            .paths
            .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
        let dir = node.parent().unwrap();
        let snapshot = dir.join("acp.snapshot.json");
        let snapshots = || [&run, &round, &node, &snapshot].map(|path| std::fs::read(path).ok());
        let reserve =
            || app.reserve_manual_check_submission(TASK, RUN, "round-001", "dev", "attempt-001");
        let submit = |lease| {
            app.submit_manual_check_background(
                TASK,
                RUN,
                "round-001",
                "dev",
                "attempt-001",
                NodeOutcome::Success,
                lease,
            )
        };
        let maintenance = AttemptLease::try_maintenance(dir).unwrap();
        let before = snapshots();
        let blocked = reserve().and_then(submit);
        assert!(
            before == snapshots(),
            "blocked background manual check mutated state: {blocked:?}"
        );
        assert!(
            blocked.as_ref().is_err_and(|err| is_busy(err)),
            "{blocked:?}"
        );
        drop(maintenance);
        let submission = reserve().unwrap();
        assert!(AttemptLease::try_maintenance(dir).is_err_and(|err| is_busy(&err)));
        assert_eq!(submit(submission).unwrap().status, RunStatus::Completed);
        assert_eq!(provider.invocations.lock().unwrap().len(), 1);
        drop(AttemptLease::try_maintenance(dir).unwrap());
    });
}

fn verify_initial_ownership(repo: Utf8PathBuf, manual: bool) {
    use gold_band::domain::NodeOutcome;
    let provider = RecordingProvider::default();
    let app = app_with_provider(repo.clone(), Box::new(provider.clone()));
    app.paths.provision_project_manifest().unwrap();
    write_dev_only_workflow(&app, TASK);
    let run = app.paths.run_file(TASK, RUN);
    let round = app.paths.round_file(TASK, RUN, "round-001");
    let node = app
        .paths
        .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
    let dir = node.parent().unwrap().to_owned();
    let snapshot = dir.join("acp.snapshot.json");
    if manual {
        pause_for_manual_check(&app);
        assert!(read_json::<NodeState>(&node).unwrap().manual_check_pending);
        let maintenance = gold_band::acp::ownership::AttemptLease::try_maintenance(&dir).unwrap();
        let before = [&run, &round, &node, &snapshot].map(|path| std::fs::read(path).ok());
        let blocked = app.submit_manual_check(
            TASK,
            RUN,
            "round-001",
            "dev",
            "attempt-001",
            NodeOutcome::Success,
        );
        assert!(
            blocked
                .as_ref()
                .is_err_and(|err| gold_band::acp::ownership::is_busy(err)),
            "manual submission during maintenance: {blocked:?}"
        );
        assert_eq!(
            before,
            [&run, &round, &node, &snapshot].map(|path| std::fs::read(path).ok()),
            "blocked manual submission must not change the current attempt"
        );
        drop(maintenance);
    }
    let (checked, result) = mpsc::channel();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if matches!(
            (manual, event),
            (false, RuntimeLifecycleEvent::NodeStarted { .. })
                | (true, RuntimeLifecycleEvent::NodeCompleted { .. })
        ) {
            checked
                .send(probe_foreign_recovery(
                    &repo,
                    [&run, &round, &node, &snapshot],
                ))
                .unwrap();
        }
    }));
    let launch = if manual {
        app.submit_manual_check(
            TASK,
            RUN,
            "round-001",
            "dev",
            "attempt-001",
            NodeOutcome::Success,
        )
    } else {
        app.run_start(TASK, None)
    };
    let (child, unchanged) = result
        .try_recv()
        .unwrap_or_else(|_| panic!("missed start: {launch:?}"))
        .unwrap();
    assert!(
        child.status.success()
            && String::from_utf8_lossy(&child.stdout).contains("foreign recovery rejected as busy"),
        "foreign recovery in initial dev, manual={manual}, unchanged={unchanged}: {child:?}"
    );
    assert!(unchanged, "foreign recovery mutated active first attempt");
    assert_eq!(launch.unwrap().status, RunStatus::Completed);
    assert_eq!(provider.invocations.lock().unwrap().len(), 1);
    let _released = gold_band::acp::ownership::AttemptLease::try_maintenance(&dir).unwrap();
}

#[test]
fn prepared_run_owns_the_attempt_until_abort() {
    isolated(|repo| {
        let app = app_with_provider(repo.clone(), Box::new(RecordingProvider::default()));
        app.paths.provision_project_manifest().unwrap();
        write_dev_only_workflow(&app, TASK);
        let prepared = app.prepare_run(TASK, None).unwrap();
        let run = app.paths.run_file(TASK, RUN);
        let round = app.paths.round_file(TASK, RUN, "round-001");
        let node = app
            .paths
            .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
        let snapshot = node.parent().unwrap().join("acp.snapshot.json");
        let (child, unchanged) =
            probe_foreign_recovery(&repo, [&run, &round, &node, &snapshot]).unwrap();
        assert!(
            child.status.success()
                && String::from_utf8_lossy(&child.stdout)
                    .contains("foreign recovery rejected as busy"),
            "foreign recovery during prepare, unchanged={unchanged}: {child:?}"
        );
        assert!(unchanged, "foreign recovery mutated the prepared Run");
        drop(prepared);
        assert!(!app.paths.run_dir(TASK, RUN).try_exists().unwrap());
    });
}

#[test]
fn local_stop_can_share_writer_and_supersede_a_committed_continue() {
    isolated(verify_local_stop);
}

fn verify_local_stop(repo: Utf8PathBuf) {
    use gold_band::acp::ownership::{AttemptLease, is_busy};
    let provider = InterruptedThenContinueProvider::default();
    let app = app_with_provider(repo, Box::new(provider.clone()));
    write_dev_only_workflow(&app, TASK);
    assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
    let stop = app.clone_for_background();
    let dir = app
        .paths
        .attempt_dir(TASK, RUN, "round-001", "dev", "attempt-001");
    let diagnostics = (*app.provider_diagnostics()).clone();
    let (sent, received) = mpsc::channel();
    let once = Mutex::new(Some(sent));
    let app = app.with_provider_diagnostics_source(Arc::new(move || {
        if stop.read_run_status(TASK, RUN)?.status == RunStatus::Running
            && let Some(report) = once.lock().unwrap().take()
        {
            assert!(matches!(AttemptLease::try_maintenance(&dir), Err(e) if is_busy(&e)));
            // This stop takes another local writer through interrupted_writers.
            report
                .send(stop.run_pause(TASK, RUN, PauseReason::ProcessInterrupted))
                .unwrap();
        }
        Ok(diagnostics.clone())
    }));
    assert!(app.run_continue_background(TASK, RUN, None, None).is_err());
    let paused = received
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    let current = app.read_run_status(TASK, RUN).unwrap();
    assert_eq!(current.pause_reason, Some(PauseReason::ProcessInterrupted));
    assert_eq!(current.execution.revision, paused.execution.revision);
    assert_eq!(provider.invocations.lock().unwrap().len(), 1);
}

#[test]
#[ignore = "child host that exits before Provider entry"]
fn exit_after_commit() {
    let Some(repo) = child_repo() else {
        return;
    };
    let app = app_with_provider(repo, Box::new(RecordingProvider::default()));
    app.paths.validate_project_manifest().unwrap();
    let path = app.paths.run_file(TASK, RUN);
    let diagnostics = (*app.provider_diagnostics()).clone();
    let app = app.with_provider_diagnostics_source(Arc::new(move || {
        if read_json::<RunState>(&path)?.status == RunStatus::Running {
            std::process::exit(EXITED_DURING_HANDOFF);
        }
        Ok(diagnostics.clone())
    }));
    let result = app.run_continue_background(TASK, RUN, None, None);
    panic!("missed handoff: {result:?}");
}

fn interrupt_continue_after_commit(app: &App) {
    let repo = &app.paths.repo_root;
    let child = background_command(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "fixed_continue_ownership::exit_after_commit",
            "--nocapture",
        ])
        .env(OBSERVER, repo.as_str())
        .current_dir(repo)
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(EXITED_DURING_HANDOFF),
        "{child:?}"
    );
    assert_eq!(
        app.read_run_status(TASK, RUN).unwrap().status,
        RunStatus::Running
    );
}

#[test]
fn interrupted_continue_is_recoverable_after_host_exit() {
    isolated(|repo| {
        let provider = InterruptedThenContinueProvider::default();
        let app = app_with_provider(repo, Box::new(provider.clone()));
        app.paths.provision_project_manifest().unwrap();
        write_dev_only_workflow(&app, TASK);
        assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
        interrupt_continue_after_commit(&app);
        let run = app.run_continue_foreground(TASK, RUN, true).unwrap();
        assert_eq!(run.status, RunStatus::Completed);
        assert_eq!(provider.invocations.lock().unwrap().len(), 2);
    });
}

#[path = "acp_incident.rs"]
mod acp_incident;

mod repaired_timeline {
    use super::*;
    use camino::Utf8Path;
    use gold_band::acp::{
        branches::{ROOT_BRANCH_ID, branch_timeline_path},
        evidence::collect,
        ownership::AttemptLease,
        timeline::maintenance::{self, LogKind, LogTarget, MaintenanceError},
    };
    use gold_band::app::intervention::InterventionLocator;
    use gold_band::app::runtime_resume::RuntimeResumeKind;
    use gold_band::domain::NodeOutcome;
    use gold_band::storage::write_json;
    use std::{fs, io::Write, sync::atomic::AtomicBool};

    const BRANCH: &str = "agent-abcdef0123456789abcdef0123456789";

    pub(super) fn repair(app: &App, dir: &Utf8Path, branch: &str) -> anyhow::Result<bool> {
        let run = app.read_run_status(TASK, RUN)?;
        let scope = gold_band::acp::ownership::scope_digest(
            &app.paths.project_id,
            run.task_uuid.as_deref(),
            dir,
            branch,
        )?;
        let lease = AttemptLease::try_maintenance(dir)?;
        let target = LogTarget {
            lease: &lease,
            branch_id: branch,
            scope_digest: &scope,
            kind: LogKind::Timeline,
        };
        let evidence = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
        let view = maintenance::inspect(&target, evidence, &AtomicBool::new(false))?;
        assert!(view.can_repair, "{branch}: {view:?}");
        Ok(maintenance::repair(&target, &view.token.unwrap(), evidence)?.history_only)
    }

    pub(super) fn repair_branch_then_root(app: &App, dir: &Utf8Path) -> (Utf8PathBuf, Vec<u8>) {
        let branch = branch_timeline_path(dir, BRANCH);
        let root = branch_timeline_path(dir, ROOT_BRANCH_ID);
        let mut row = acp_incident::sample_patch(1, "first");
        row.item.raw =
            Some(serde_json::json!({"_meta":{"goldBandConversation":{"branchId":BRANCH}}}));
        gold_band::storage::append_jsonl(&branch, &row).unwrap();
        let first = fs::read(&branch).unwrap();
        let mut next = acp_incident::sample_patch(2, "second");
        next.item.raw = row.item.raw;
        gold_band::storage::append_jsonl(&branch, &next).unwrap();
        gold_band::storage::append_jsonl(&root, &acp_incident::sample_patch(3, "root")).unwrap();
        gold_band::storage::append_jsonl(&root, &acp_incident::sample_patch(4, "last")).unwrap();
        for (id, path) in [(BRANCH, &branch), (ROOT_BRANCH_ID, &root)] {
            gold_band::acp::timeline::read_indexed_runtime_restore(path).unwrap();
            fs::File::options()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(&[0; 64])
                .unwrap();
            assert!(!repair(app, dir, id).unwrap());
        }
        (branch, first)
    }

    pub(super) fn protected_files(app: &App, node: &Utf8Path) -> [Utf8PathBuf; 12] {
        let dir = node.parent().unwrap();
        [
            app.paths.run_file(TASK, RUN),
            app.paths.round_file(TASK, RUN, "round-001"),
            node.to_owned(),
            app.paths.run_events_file(TASK, RUN),
            app.paths.run_progress_file(TASK, RUN),
            dir.join("acp.snapshot.json"),
            dir.join("acp.timeline.jsonl"),
            dir.join("acp.timeline.index.json"),
            branch_timeline_path(dir, BRANCH),
            branch_timeline_path(dir, BRANCH).with_extension("index.json"),
            dir.join("acp.turn-file-mutations.jsonl"),
            dir.join("acp.timeline.maintenance.json"),
        ]
    }

    fn check_completed_resume(branch_id: &str) {
        isolated(|repo| {
            let provider = InterruptedThenContinueProvider::default();
            let app = app_with_provider(repo, Box::new(provider.clone()));
            app.paths.provision_project_manifest().unwrap();
            write_dev_only_workflow(&app, TASK);
            assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
            // The worker committed success before the outer workflow advanced.
            let mut run = app.read_run_status(TASK, RUN).unwrap();
            let node_path = app
                .paths
                .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
            let dir = node_path.parent().unwrap();
            let mut node: NodeState = read_json(&node_path).unwrap();
            node.status = RunStatus::Completed;
            node.outcome = Some(NodeOutcome::Success);
            node.finished_at = Some(run.updated_at.clone());
            node.runtime_execution_id = None;
            write_json(&node_path, &node).unwrap();
            let mut task = gold_band::runtime::TaskState::new(TASK);
            task.uuid = Some("recovery-task-uuid".into());
            write_json(&app.paths.task_file(TASK), &task).unwrap();
            run.task_uuid = task.uuid;
            run.uuid = Some("recovery-run-uuid".into());
            write_json(&app.paths.run_file(TASK, RUN), &run).unwrap();
            write_json(
                &app.paths.task_dir(TASK).join("authoring/conversation.json"),
                &serde_json::json!({"runMode":"workflow"}),
            )
            .unwrap();
            repair_branch_then_root(&app, dir);
            let offer = app
                .inspect_runtime_resume(InterventionLocator {
                    project_id: app.paths.project_id.clone(),
                    task_id: TASK.into(),
                    run_id: RUN.into(),
                    round_id: node.round_id,
                    node_id: node.node_id,
                    attempt_id: node.attempt_id,
                    outer_node_id: None,
                    outer_attempt_id: None,
                })
                .unwrap()
                .offer;
            assert_eq!(offer.kind, RuntimeResumeKind::RecoverCompletedAttempt);

            let journal = branch_timeline_path(dir, branch_id);
            let intact = fs::read(&journal).unwrap();
            let first = intact.iter().position(|byte| *byte == b'\n').unwrap();
            fs::write(&journal, &intact[..=first]).unwrap();
            let files = protected_files(&app, &node_path);
            let bytes = || files.each_ref().map(|file| fs::read(file).ok());
            let before = bytes();
            let result = app.execute_runtime_resume(offer.clone(), Default::default());
            assert!(before == bytes(), "recovery changed state: {result:?}");
            let error = result.unwrap_err();
            assert_eq!(
                error.details["commandCode"],
                MaintenanceError::HistoryOnly.code()
            );
            let error = app.run_continue_foreground(TASK, RUN, false).unwrap_err();
            assert_eq!(error.downcast_ref(), Some(&MaintenanceError::HistoryOnly));
            assert!(before == bytes(), "continue changed state: {error:?}");

            fs::write(journal, intact).unwrap();
            let (_, recovered) = app
                .execute_runtime_resume(offer, Default::default())
                .unwrap();
            assert_eq!(recovered.status, RunStatus::Completed);
            assert_eq!(recovered.outcome, Some(RunOutcome::Success));
            assert_eq!(provider.invocations.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn completed_resume_rejects_repaired_root_rollback() {
        check_completed_resume(ROOT_BRANCH_ID);
    }

    #[test]
    fn completed_resume_rejects_older_repaired_branch_rollback() {
        check_completed_resume(BRANCH);
    }

    fn check_invalid_resume(rollback: Option<&str>, reason: PauseReason) {
        isolated(|repo| {
            let provider = InterruptedThenContinueProvider::default();
            let app = app_with_provider(repo, Box::new(provider.clone()));
            app.paths.provision_project_manifest().unwrap();
            write_dev_only_workflow(&app, TASK);
            let mut run = app.run_start(TASK, None).unwrap();
            assert_eq!(run.status, RunStatus::Paused);
            let file = app
                .paths
                .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
            let dir = file.parent().unwrap();
            let mut node: NodeState = read_json(&file).unwrap();
            node.status = RunStatus::Completed;
            node.outcome = Some(NodeOutcome::Invalid);
            node.finished_at = Some(run.updated_at.clone());
            node.runtime_execution_id = None;
            write_json(&file, &node).unwrap();
            let artifact = app.paths.artifact_file(
                TASK,
                RUN,
                &node.round_id,
                &node.node_id,
                &node.attempt_id,
                node.resolved_config["outputArtifact"].as_str().unwrap(),
            );
            write_json(&artifact, &serde_json::json!({"ok":true})).unwrap();
            run.pause_reason = Some(reason);
            write_json(&app.paths.run_file(TASK, RUN), &run).unwrap();
            repair_branch_then_root(&app, dir);
            let files = protected_files(&app, &file);
            let bytes = || files.each_ref().map(|file| fs::read(file).ok());
            if rollback.is_none() && reason == PauseReason::ProcessInterrupted {
                let before = bytes();
                let maintenance = AttemptLease::try_maintenance(dir).unwrap();
                app.run_continue(TASK, RUN, None, None).unwrap_err();
                assert!(before == bytes(), "busy attempt was modified");
                drop(maintenance);
                fs::remove_file(&artifact).unwrap();
                app.run_continue(TASK, RUN, None, None).unwrap_err();
                assert!(before == bytes(), "missing output was published");
                write_json(&artifact, &serde_json::json!({"ok":true})).unwrap();
            }
            if let Some(branch_id) = rollback {
                let journal = branch_timeline_path(dir, branch_id);
                let intact = fs::read(&journal).unwrap();
                let first = intact.iter().position(|byte| *byte == b'\n').unwrap();
                fs::write(&journal, &intact[..=first]).unwrap();
                let before = bytes();
                let error = app.run_continue(TASK, RUN, None, None).unwrap_err();
                assert_eq!(error.downcast_ref(), Some(&MaintenanceError::HistoryOnly));
                let current: NodeState = read_json(&file).unwrap();
                assert_eq!(current.outcome, Some(NodeOutcome::Invalid));
                assert!(
                    before == bytes(),
                    "rollback changed protected files: {reason:?}"
                );
                fs::write(&journal, &intact).unwrap();
            }
            let before = bytes();
            let result = app.run_continue(TASK, RUN, None, None);
            if reason == PauseReason::ErrorBlocked {
                result.unwrap_err();
                assert!(
                    before == bytes(),
                    "blocked run changed despite intact history"
                );
            } else {
                let resumed = result.unwrap();
                assert_eq!(resumed.status, RunStatus::Completed);
                assert_eq!(resumed.outcome, Some(RunOutcome::Success));
            }
            assert_eq!(provider.invocations.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn frozen_invalid_resume_rejects_repaired_root_rollback() {
        check_invalid_resume(Some(ROOT_BRANCH_ID), PauseReason::ErrorBlocked);
    }

    #[test]
    fn frozen_invalid_resume_rejects_older_repaired_branch_rollback() {
        check_invalid_resume(Some(BRANCH), PauseReason::ProcessInterrupted);
    }

    #[test]
    fn frozen_invalid_resume_cannot_bypass_error_blocked() {
        check_invalid_resume(None, PauseReason::ErrorBlocked);
    }

    #[test]
    fn frozen_invalid_resume_consumes_corrected_output_once() {
        check_invalid_resume(None, PauseReason::ProcessInterrupted);
    }

    #[test]
    fn recover_interrupted_rejects_rollback_before_publishing_pause() {
        isolated(|repo| {
            let provider = InterruptedThenContinueProvider::default();
            let app = app_with_provider(repo, Box::new(provider.clone()));
            app.paths.provision_project_manifest().unwrap();
            write_dev_only_workflow(&app, TASK);
            assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
            let node = app
                .paths
                .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
            let (branch, first) = repair_branch_then_root(&app, node.parent().unwrap());
            interrupt_continue_after_commit(&app);
            fs::write(branch, first).unwrap();
            let files = protected_files(&app, &node);
            let bytes = || files.each_ref().map(|file| fs::read(file).ok());
            let before = bytes();
            let result = app.run_continue_foreground(TASK, RUN, true);
            let after = app.read_run_status(TASK, RUN).unwrap();
            assert!(
                before == bytes(),
                "recover-interrupted changed state to {:?} at revision {}: {result:?}",
                after.status,
                after.execution.revision
            );
            assert_eq!(
                result.unwrap_err().downcast_ref(),
                Some(&MaintenanceError::HistoryOnly)
            );
            assert_eq!(provider.invocations.lock().unwrap().len(), 1);
        });
    }
}

mod manual_check_admission {
    use super::repaired_timeline::{protected_files, repair};
    use super::*;
    use camino::Utf8Path;
    #[cfg(windows)]
    use gold_band::acp::timeline::maintenance::{self, LogKind};
    use gold_band::acp::{
        branches::{ROOT_BRANCH_ID, branch_timeline_path},
        ownership::AttemptLease,
        timeline::maintenance::MaintenanceError,
    };
    use gold_band::app::intervention::{
        InterventionAction, InterventionCommand, InterventionCommandService, InterventionErrorCode,
        InterventionLocator, InterventionRequestIdentity,
    };
    use gold_band::domain::NodeOutcome;
    use std::fs;

    fn check_denied<T>(expected: MaintenanceError, inject: impl FnOnce(&App, &Utf8Path) -> T) {
        isolated(|repo| {
            let provider = RecordingProvider::default();
            let app = app_with_provider(repo, Box::new(provider.clone()));
            app.paths.provision_project_manifest().unwrap();
            write_dev_only_workflow(&app, TASK);
            pause_for_manual_check(&app);
            let node = app
                .paths
                .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
            let dir = node.parent().unwrap();
            let service = InterventionCommandService::new(&app);
            let locator = InterventionLocator {
                project_id: app.paths.project_id.clone(),
                task_id: TASK.into(),
                run_id: RUN.into(),
                round_id: "round-001".into(),
                node_id: "dev".into(),
                attempt_id: "attempt-001".into(),
                outer_node_id: None,
                outer_attempt_id: None,
            };
            let snapshot = service
                .inspect(locator.clone(), InterventionRequestIdentity::ManualCheck)
                .unwrap();
            let _fault = inject(&app, dir);
            // Keep deferred publication recovery outside the assertions.
            let _writer = AttemptLease::try_write(dir).unwrap();
            let files = protected_files(&app, &node);
            let bytes = || files.each_ref().map(|file| fs::read(file).ok());
            let before = bytes();
            let reserved = app
                .reserve_manual_check_submission(TASK, RUN, "round-001", "dev", "attempt-001")
                .map(drop);
            let prepared = service
                .prepare_manual_check(InterventionCommand {
                    locator,
                    request: snapshot.request,
                    expected_state: snapshot.expected_state,
                    action: InterventionAction::ManualCheck {
                        outcome: NodeOutcome::Failure,
                    },
                    expires_at_ms: snapshot.expires_at_ms,
                })
                .map(drop);
            let submitted = app
                .submit_manual_check(
                    TASK,
                    RUN,
                    "round-001",
                    "dev",
                    "attempt-001",
                    NodeOutcome::Success,
                )
                .map(|run| run.status);
            assert!(
                before == bytes(),
                "manual check changed state despite {expected}: {reserved:?}, {prepared:?}, {submitted:?}"
            );
            let error = prepared.unwrap_err();
            assert_eq!(
                error.code,
                InterventionErrorCode::InterventionRuntimeStateMismatch,
                "reservation: {reserved:?}, submission: {submitted:?}, intervention: {error:?}"
            );
            assert_eq!(error.details["commandCode"], expected.code());
            let cause = reserved.unwrap_err();
            assert_eq!(cause.downcast_ref(), Some(&expected));
            if expected == MaintenanceError::IoFailed {
                assert!(cause.downcast_ref::<std::io::Error>().is_some());
            }
            assert_eq!(submitted.unwrap_err().downcast_ref(), Some(&expected));
            assert_eq!(provider.invocations.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn history_only_incident() {
        check_denied(MaintenanceError::HistoryOnly, |app, dir| {
            let (prompt, _) = acp_incident::seed(dir);
            acp_incident::record_mutation(dir, &prompt);
            assert!(repair(app, dir, ROOT_BRANCH_ID).unwrap());
        });
    }

    #[cfg(windows)]
    #[test]
    fn pending_index_publication() {
        use std::os::windows::fs::OpenOptionsExt;
        check_denied(MaintenanceError::MaintenancePending, |app, dir| {
            acp_incident::seed(dir);
            let _held = fs::File::options()
                .read(true)
                .share_mode(1)
                .open(dir.join("acp.timeline.index.json"))
                .unwrap();
            assert!(repair(app, dir, ROOT_BRANCH_ID).is_err());
            assert!(
                maintenance::status(dir, ROOT_BRANCH_ID, LogKind::Timeline)
                    .unwrap()
                    .pending
            );
        });
    }

    #[test]
    fn repaired_root_rollback() {
        check_denied(MaintenanceError::HistoryOnly, |app, dir| {
            acp_incident::seed(dir);
            assert!(!repair(app, dir, ROOT_BRANCH_ID).unwrap());
            let path = branch_timeline_path(dir, ROOT_BRANCH_ID);
            let bytes = fs::read(&path).unwrap();
            let first = bytes.iter().position(|byte| *byte == b'\n').unwrap();
            fs::write(path, &bytes[..=first]).unwrap();
        });
    }

    fn repair_branch_then_root(app: &App, dir: &Utf8Path) -> (Utf8PathBuf, Vec<u8>) {
        let (branch, first) = super::repaired_timeline::repair_branch_then_root(app, dir);
        // Intact repairs still permit a reservation.
        drop(
            app.reserve_manual_check_submission(TASK, RUN, "round-001", "dev", "attempt-001")
                .unwrap(),
        );
        (branch, first)
    }

    #[test]
    fn older_repaired_branch_rollback() {
        check_denied(MaintenanceError::HistoryOnly, |app, dir| {
            let (branch, first) = repair_branch_then_root(app, dir);
            fs::write(branch, first).unwrap();
        });
    }

    #[cfg(windows)]
    #[test]
    fn unreadable_repaired_branch_index() {
        use std::os::windows::fs::OpenOptionsExt;
        check_denied(MaintenanceError::IoFailed, |app, dir| {
            let (branch, _) = repair_branch_then_root(app, dir);
            fs::File::options()
                .read(true)
                .share_mode(0)
                .open(branch.with_extension("index.json"))
                .unwrap()
        });
    }
}

#[test]
fn history_only_incident_rejects_cli_continue() {
    use gold_band::acp::{
        evidence::collect,
        ownership::AttemptLease,
        timeline::maintenance::{
            LogKind, LogTarget, MaintenanceError, RepairState, inspect, repair,
        },
    };
    use std::{fs, sync::atomic::AtomicBool};

    isolated(|repo| {
        let provider = InterruptedThenContinueProvider::default();
        let app = app_with_provider(repo.clone(), Box::new(provider.clone()));
        app.paths.provision_project_manifest().unwrap();
        write_dev_only_workflow(&app, TASK);
        assert_eq!(app.run_start(TASK, None).unwrap().status, RunStatus::Paused);
        let node = app
            .paths
            .node_file(TASK, RUN, "round-001", "dev", "attempt-001");
        let dir = node.parent().unwrap();
        let (prompt, _) = acp_incident::seed(dir);
        acp_incident::record_mutation(dir, &prompt);
        let journal = dir.join("acp.turn-file-mutations.jsonl");
        let log = dir.join("acp.timeline.jsonl");
        let original = fs::read(&log).unwrap();
        {
            let lease = AttemptLease::try_maintenance(dir).unwrap();
            let target = LogTarget {
                lease: &lease,
                branch_id: "root",
                scope_digest: "8798db48f2d1749f945a887c20219a537b7d6d93fd25b5a49549cc5863223cad",
                kind: LogKind::Timeline,
            };
            let evidence = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
            let checked = inspect(&target, evidence, &AtomicBool::new(false)).unwrap();
            assert_eq!(
                (checked.retained_records, checked.latest_seq),
                (510, 11_317)
            );
            assert!(checked.history_only && checked.can_repair);
            let token = checked.token.unwrap();
            for state in [RepairState::Repaired, RepairState::AlreadyCompleted] {
                let result = repair(&target, &token, evidence).unwrap();
                assert_eq!(result.state, state);
                assert!(result.history_only);
            }
        }
        assert!(fs::read(&log).unwrap() == original[..2_300_802]);
        let files = [
            app.paths.run_file(TASK, RUN),
            app.paths.round_file(TASK, RUN, "round-001"),
            node.clone(),
            dir.join("acp.snapshot.json"),
            log,
            journal,
        ];
        let bytes = || files.each_ref().map(|file| fs::read(file).ok());
        let before = bytes();
        let err = app.run_continue_foreground(TASK, RUN, false).unwrap_err();
        assert_eq!(
            err.downcast_ref(),
            Some(&MaintenanceError::HistoryOnly),
            "{err:?}"
        );
        assert_eq!(provider.invocations.lock().unwrap().len(), 1);
        assert!(bytes() == before);

        // A real CLI restart sees only a non-executable synthetic adapter,
        // even if a regression lets the request reach provider launch.
        let path = app.paths.user_settings_file();
        let mut settings = load_settings_file(&path).unwrap();
        let mut agent = gold_band::config::catalog_agent_default_config("claude-acp").unwrap();
        let fake = repo.join("disabled-adapter.exe");
        fs::write(&fake, b"not executable").unwrap();
        agent.executable_path = Some(fake.to_string());
        settings.agents = Some([("claude-acp".parse().unwrap(), agent)].into());
        save_settings_file(&path, &settings).unwrap();
        let cli = background_command(env!("CARGO_BIN_EXE_gold-band"))
            .current_dir(&repo)
            .env(
                "GOLD_BAND_HOME",
                app.paths.user_gold_band_dir().parent().unwrap(),
            )
            .args(["continue", "--task-id", TASK, "--run-id", RUN])
            .output()
            .unwrap();
        assert_eq!(cli.status.code(), Some(3), "{cli:?}");
        assert!(
            String::from_utf8_lossy(&cli.stderr).contains("acp.log-history-only"),
            "{cli:?}"
        );
        assert!(bytes() == before);
    });
}
