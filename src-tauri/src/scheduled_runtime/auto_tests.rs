use super::*;
use crate::view_models_conversation::{
    prepare_conversation_task_vm, scheduled_content_fingerprint_for_task,
    scheduled_content_snapshot,
};
use gold_band::config::{ProviderDiagnosticSnapshot, RuntimeConfig, catalog_agent_default_config};
use gold_band::execution_plan::{ExecutionPlanPayload, compile_auto_workflow, load_current};
use gold_band::scheduler::{OverlapPolicy, ScheduleSpec};
use serde_json::json;

// Launch generations are process-wide. Desktop diagnostic tests probe the
// catalog ID concurrently while these tests publish a prepared AUTO run.
const SCHEDULED_AGENT: &str = "fixture-scheduled-auto";

fn auto_app(root: &tempfile::TempDir) -> App {
    // The real AUTO snapshot preparation requires a Git HEAD, but never runs a provider.
    for args in [
        &["init", "--quiet"][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "init",
        ],
    ] {
        assert!(
            gold_band::process::background_command("git")
                .current_dir(root.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let mut config = RuntimeConfig::default();
    let agent_id = SCHEDULED_AGENT.parse().unwrap();
    let mut agent = catalog_agent_default_config("codex-acp").unwrap();
    agent.executable_path = Some(
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    );
    let diagnostic = ProviderDiagnosticSnapshot {
        config_fingerprint: Some(agent.diagnostic_fingerprint(&agent_id).unwrap()),
        available: true,
        error: None,
        checked_at: Utc::now().to_rfc3339(),
        capabilities: Some(json!({"configOptions": [
            {"id":"mode","category":"mode","options":[
                {"value":"full-access","name":"Full"}, {"value":"read-only","name":"Read"}]},
            {"id":"model","category":"model","options":[
                {"value":"old","name":"Old"}, {"value":"new","name":"New"}]}
        ]})),
    };
    config.agents.insert(agent_id, agent);
    config
        .provider_diagnostics
        .insert(SCHEDULED_AGENT.into(), diagnostic);
    App::with_config_and_path_config(
        Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
        config,
        gold_band::storage::StoragePathConfig {
            app_key: "scheduled-auto-test",
            config_dir_name: ".gold-band",
            home_env_var: "GOLD_BAND_SCHEDULED_AUTO_TEST_HOME",
        },
    )
}

#[test]
fn scheduled_auto_reused_task_publishes_current_permission_and_model() {
    assert_reused_auto_run("new");
}

#[test]
fn scheduled_auto_reused_task_applies_permission_reduction_alone() {
    assert_reused_auto_run("old");
}

fn assert_reused_auto_run(second_model: &str) {
    let root = tempfile::tempdir().unwrap();
    let app = auto_app(&root);
    let mut definition = ScheduledTaskDefinition::new(
        &app.paths.project_id,
        "job-auto",
        "auto",
        ScheduleSpec::every(1, "hours", Utc::now()).unwrap(),
        OverlapPolicy::SkipWhenRunning,
    )
    .unwrap();
    definition.instruction = "review the workspace".into();
    let configure = |definition: &mut ScheduledTaskDefinition, model: &str, permission: &str| {
        definition.execution_config = json!({"runMode":"auto", "autoConfig":{
            "agentType":SCHEDULED_AGENT, "modelId":model, "permissionMode":permission
        }});
        let input = scheduled_create_input(&app, definition).unwrap();
        definition.content_snapshot = scheduled_content_snapshot(&app, &input).unwrap();
        definition.recompute_content_fingerprint().unwrap();
    };

    configure(&mut definition, "old", "full-access");
    let input = scheduled_create_input(&app, &definition).unwrap();
    let task = prepare_conversation_task_vm(&app, &input).unwrap();
    let first = prepare_scheduled_run(&app, task.task_id(), &definition, Some(&input)).unwrap();
    let (task_id, task_uuid, _) = task.accept();
    let first_id = first.accept().run().id.clone();
    definition.task_id = Some(task_id.clone());
    let defaults = std::fs::read(app.paths.task_auto_config_file(&task_id)).unwrap();

    configure(&mut definition, second_model, "read-only");
    let fingerprint = scheduled_content_fingerprint_for_task(&app, &task_id);
    let ScheduledExecutionAction::StartNewRun { task_id: reused } =
        scheduled_execution_action_for_fingerprint(&definition, fingerprint.as_deref())
    else {
        panic!("model and permission changes must reuse the Task")
    };
    assert_eq!(reused, task_id);
    let second = prepare_scheduled_run(&app, &reused, &definition, None).unwrap();
    let second_id = &second.run().id;
    assert_ne!(second_id, &first_id);
    let expected =
        serde_json::from_value(definition.execution_config["autoConfig"].clone()).unwrap();
    let workflow = serde_json::to_value(compile_auto_workflow(Some(&expected))).unwrap();
    let published = app.current_run_workflow(&task_id, second_id).unwrap();
    assert_eq!(serde_json::to_value(published).unwrap(), workflow);
    let snapshot: serde_json::Value =
        gold_band::storage::read_json(&app.paths.workflow_snapshot_file(&task_id, second_id))
            .unwrap();
    assert_eq!(snapshot, workflow);
    for (id, model, permission) in [
        (second_id, second_model, "read-only"),
        (&first_id, "old", "full-access"),
    ] {
        let plan = load_current(&app.paths, &task_id, id).unwrap();
        let ExecutionPlanPayload::Auto { config } = plan.payload else {
            panic!("scheduled AUTO must publish the AUTO execution plan")
        };
        assert_eq!(config.model_id.as_deref(), Some(model));
        assert_eq!(config.permission_mode.as_deref(), Some(permission));
    }
    let view = app
        .get_conversation_execution_plan(
            &app.paths.project_id,
            &task_id,
            task_uuid.as_deref().unwrap(),
            second_id,
        )
        .unwrap();
    assert!(view.diverged);
    let current = view.current_auto_config.unwrap();
    let next = view.next_auto_config.unwrap();
    assert_eq!(current.model_id.as_deref(), Some(second_model));
    assert_eq!(current.permission_mode.as_deref(), Some("read-only"));
    assert_eq!(next.model_id.as_deref(), Some("old"));
    assert_eq!(next.permission_mode.as_deref(), Some("full-access"));
    assert_eq!(
        std::fs::read(app.paths.task_auto_config_file(&task_id)).unwrap(),
        defaults
    );
}
