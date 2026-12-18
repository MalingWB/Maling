use camino::Utf8PathBuf;
use gold_band::cli::CliExitStatus;
use gold_band::domain::{RunStatus, VERSION};
use gold_band::runtime::{RunState, RuntimeExecutionPhase};
use gold_band::storage::{GoldBandPaths, StoragePathConfig, write_json};

#[test]
fn remote_managed_cli_rejects_recovery_before_pausing_the_run() {
    let temp = tempfile::tempdir().unwrap();
    let repo = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    let paths = GoldBandPaths::new_with_path_config(
        repo.clone(),
        StoragePathConfig {
            app_key: "gold-band",
            config_dir_name: ".gold-band",
            home_env_var: "GOLD_BAND_REMOTE_CLI_TEST_HOME",
        },
    );
    let home = paths.user_gold_band_dir();
    assert!(home.starts_with(&repo));
    paths.provision_project_manifest().unwrap();
    let mut run = RunState {
        version: VERSION.into(),
        id: "run-001".into(),
        task_id: "task-001".into(),
        task_uuid: Some("task-instance".into()),
        uuid: Some("run-instance".into()),
        status: RunStatus::Running,
        outcome: None,
        started_at: "2026-12-01T12:00:00Z".into(),
        updated_at: "2026-12-01T12:00:00Z".into(),
        workflow_snapshot: "workflow.snapshot.json".into(),
        current_round: Some("round-001".into()),
        current_node: Some("worker".into()),
        current_attempt: Some("attempt-001".into()),
        new_rounds_opened: 0,
        pause_reason: None,
        last_executed_node: None,
        worktree: None,
        rerun: None,
        execution: Default::default(),
        connection_specs: Vec::new(),
    };
    run.reconcile_legacy_execution();
    run.transition_current_execution(RuntimeExecutionPhase::RunningNode, "2026-12-01T12:00:01Z")
        .unwrap();
    run.execution.remote_managed = Some(true);
    let path = paths.run_file(&run.task_id, &run.id);
    write_json(&path, &run).unwrap();
    let before = std::fs::read(&path).unwrap();
    let output = gold_band::process::background_command(env!("CARGO_BIN_EXE_gold-band"))
        .current_dir(repo)
        .env("GOLD_BAND_HOME", home.parent().unwrap())
        .args([
            "continue",
            "--task-id",
            &run.task_id,
            "--run-id",
            &run.id,
            "--recover-interrupted",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(i32::from(CliExitStatus::CommandFailed.code())),
        "{stderr}"
    );
    assert!(
        stderr.contains("InterventionRuntimeStateMismatch"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
