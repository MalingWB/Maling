// Run explicitly with a private GOLD_BAND_HOME and a sibling CLI build.
// No workflow snapshot is supplied, so even the released control cannot
// invoke a provider or execute any user commands.
#[test]
#[ignore = "requires isolated desktop test host and a built CLI"]
fn desktop_execution_blocks_foreign_cli_recovery_until_release() {
    use camino::Utf8PathBuf;
    use gold_band::{
        acp::{
            events::{self, AcpPromptSubmission, AcpTurnExecutionClaim},
            ownership::AttemptLease,
        },
        app::App,
        domain::{RunStatus, VERSION},
        process::background_command,
        storage::write_json,
    };
    use serde_json::json;
    let exe = std::env::var_os("ACP_ISOLATED_CLI_EXE").expect("isolated CLI");
    let home = std::env::var_os("GOLD_BAND_HOME").expect("isolated home");
    let temp = tempfile::tempdir().unwrap();
    let repo = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let app = App::new(repo.clone());
    assert!(app.paths.runtime_root.as_std_path().starts_with(&home));
    app.paths.provision_project_manifest().unwrap();
    let run = app.paths.run_file("task-001", "run-001");
    let round = app.paths.round_file("task-001", "run-001", "round-001");
    let node = app
        .paths
        .node_file("task-001", "run-001", "round-001", "worker", "attempt-001");
    let start = "2026-08-10T00:00:00Z";
    write_json(&run,&json!({"version":VERSION,"id":"run-001","task_id":"task-001","status":"running","started_at":start,"updated_at":start,"workflow_snapshot":"workflow.snapshot.json","current_round":"round-001","current_node":"worker","current_attempt":"attempt-001","new_rounds_opened":0})).unwrap();
    write_json(&round,&json!({"version":VERSION,"id":"round-001","run_id":"run-001","index":1,"status":"running","trigger":"initial","started_at":start,"trace":[{"sequence":1,"node_id":"worker","attempt_id":"attempt-001","entered_at":start}]})).unwrap();
    write_json(&node,&json!({"version":VERSION,"node_id":"worker","node_type":"worker","run_id":"run-001","round_id":"round-001","attempt_id":"attempt-001","status":"running","started_at":start,"manual_check_pending":false,"runtime_execution_id":"exec","resolved_config":{}})).unwrap();
    let invoke = || {
        background_command(&exe)
            .current_dir(&repo)
            .args([
                "continue",
                "--task-id",
                "task-001",
                "--run-id",
                "run-001",
                "--recover-interrupted",
            ])
            .output()
            .unwrap()
    };
    assert_eq!(
        app.run_status("task-001", "run-001").unwrap().status,
        RunStatus::Running
    );
    let snapshot = || [&run, &round, &node].map(|p| std::fs::read(p).unwrap());
    let dir = node.parent().unwrap();
    let path = dir.join("acp.snapshot.json");
    let verify = |stage: &str| {
        let before = snapshot();
        let lifecycle = std::fs::read(&path).ok();
        let busy = invoke();
        assert!(!busy.status.success());
        assert_eq!(
            app.read_run_status("task-001", "run-001").unwrap().status,
            RunStatus::Running,
            "foreign recovery paused an active host at {stage}"
        );
        assert_eq!(before, snapshot());
        assert_eq!(lifecycle, std::fs::read(&path).ok());
        let error = String::from_utf8_lossy(&busy.stderr);
        assert!(error.contains("acp.attempt-busy"), "{stage}: {error}");
    };
    let owner = AttemptLease::try_write(dir).unwrap();
    verify("before registration");
    let submission = AcpPromptSubmission {
        turn_id: "turn-cli".into(),
        operation_id: "submit-cli".into(),
        adapter_id: "fixture".into(),
        adapter_display_name: "test".into(),
        cwd: dir.to_string(),
        input: "fixture".to_owned().into(),
        attachment_paths: vec![],
        admitted_at: start.into(),
    };
    let started = events::begin_session_turn(&path, &submission)
        .unwrap()
        .into_header();
    drop(owner);
    verify("admitted");
    let AcpTurnExecutionClaim::Claimed(executor) = events::claim_session_turn_for_execution(
        &path,
        &submission.turn_id,
        started.revision,
        &submission.operation_id,
    )
    .unwrap() else {
        panic!("claim rejected")
    };
    verify("executing");
    let closing = AttemptLease::try_write(dir).unwrap();
    events::release_session_execution(&path, &executor);
    verify("closing");
    drop(closing);
    let released = invoke();
    assert!(!released.status.success());
    assert_eq!(
        app.run_status("task-001", "run-001").unwrap().status,
        RunStatus::Paused
    );
}
