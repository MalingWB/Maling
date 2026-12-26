use super::*;
use crate::config::{
    ManagedAgentId, activate_agent_launch, agent_launch_projection, catalog_agent_default_config,
    invalidate_changed_agent_launch,
};
use crate::workflow_model_binding::WorkflowModelBindingError;
use std::sync::{Arc, mpsc};

const SELECTED: &str = "claude-acp";

// Hold the original request across a real configuration change, including
// the case where no executable or Doctor result supplied a fingerprint.
fn replace_failed_selection(mut app: App) -> (App, mpsc::Receiver<ManagedAgentId>) {
    let id = SELECTED.parse::<ManagedAgentId>().unwrap();
    app.config.provider_diagnostics.clear();
    app.config.agents.get_mut(&id).unwrap().executable_path =
        Some(app.paths.repo_root.join("missing-agent.exe").into_string());
    let generation = activate_agent_launch(&id, Some("prior-launch"));
    assert_ne!(generation, 0);
    let (sent, seen) = mpsc::channel();
    let app = app.with_agent_selection(Arc::new(move |agent, resolution, _| {
        assert_eq!(agent.as_str(), SELECTED);
        assert!(resolution.is_err(), "fixture must fail executable lookup");
        invalidate_changed_agent_launch(&agent, None).unwrap();
        assert!(agent_launch_projection(&agent, None).0 > generation);
        sent.send(agent).unwrap();
    }));
    (app, seen)
}

fn assert_selected_once(seen: mpsc::Receiver<ManagedAgentId>) {
    let id = SELECTED.parse::<ManagedAgentId>().unwrap();
    activate_agent_launch(&id, None);
    assert_eq!(seen.try_iter().collect::<Vec<_>>(), [id]);
}

fn reject_auto_run(config: ConversationAutoConfig) {
    let guard = env_guard();
    let (_temp, mut app, task) = fixture();
    write_json(&app.paths.task_auto_config_file(&task), &config).unwrap();
    add_candidate(&mut app);
    let (app, seen) = replace_failed_selection(app);
    let result = app.prepare_auto_run_in_worktree_at(&task, config, "a".repeat(40));
    assert_selected_once(seen);
    let published = app.paths.run_dir(&task, "run-001").exists();
    let error = result.err();
    drop(guard);
    assert!(!published, "a revoked request published an AUTO run");
    let error = error.expect("expected a structured publication error");
    assert_eq!(error.to_string(), error::AGENT_IDENTITY_CHANGED);
}

#[test]
fn batch3_auto_fixed_failed_selection_cannot_publish_after_replacement() {
    reject_auto_run(auto_config(2));
}

fn add_candidate(app: &mut App) {
    let mut candidate = catalog_agent_default_config("codex-acp").unwrap();
    candidate.executable_path = Some(
        app.paths
            .repo_root
            .join("missing-candidate.exe")
            .into_string(),
    );
    app.config
        .agents
        .insert("codex-acp".parse().unwrap(), candidate);
}

fn bootstrap_config() -> ConversationAutoConfig {
    serde_json::from_value(serde_json::json!({
        "agentStrategy": "dynamic", "agentType": "codex-acp", "bootstrapAgentType": SELECTED,
        "routingPrompt": "route",
        "availableAgents": [{"provider": SELECTED}, {"provider": "codex-acp"}]
    }))
    .unwrap()
}

#[test]
fn batch3_auto_bootstrap_failed_selection_cannot_publish_after_replacement() {
    reject_auto_run(bootstrap_config());
}

#[test]
fn batch3_unobserved_candidate_replacement_does_not_block_bootstrap_without_doctor() {
    let _guard = env_guard();
    let (_temp, mut app, task) = fixture();
    let config = bootstrap_config();
    write_json(&app.paths.task_auto_config_file(&task), &config).unwrap();
    app.config.provider_diagnostics.clear();
    add_candidate(&mut app);
    let candidate = "codex-acp".parse::<ManagedAgentId>().unwrap();
    let changed = candidate.clone();
    activate_agent_launch(&candidate, Some("old-candidate"));
    let (sent, seen) = mpsc::channel();
    let app = app.with_agent_selection(Arc::new(move |agent, resolution, _| {
        assert_eq!(agent.as_str(), SELECTED);
        assert!(resolution.is_ok());
        invalidate_changed_agent_launch(&changed, None).unwrap();
        sent.send(agent).unwrap();
    }));
    let result = app.prepare_auto_run_in_worktree_at(&task, config, "a".repeat(40));
    activate_agent_launch(&candidate, None);
    assert_eq!(
        seen.try_iter().collect::<Vec<_>>(),
        [SELECTED.parse::<ManagedAgentId>().unwrap()]
    );
    let prepared = result.unwrap();
    assert!(app.paths.run_file(&task, &prepared.run().id).exists());
}

#[test]
fn batch3_worker_failed_selection_cannot_grant_a_binding() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let (app, seen) = replace_failed_selection(app);
    let result = app.prepare_run_in_worktree_at(&task, None, "a".repeat(40));
    assert_selected_once(seen);
    assert!(!app.paths.run_dir(&task, "run-001").exists());
    let error = result.err().expect("an unavailable Worker was injected");
    assert!(matches!(
        error.downcast_ref::<WorkflowModelBindingError>(),
        Some(WorkflowModelBindingError::AgentUnavailable { agent_id, .. }) if agent_id == SELECTED
    ));
}

#[test]
fn batch3_current_failed_selection_cannot_publish_after_replacement() {
    let guard = env_guard();
    let (_temp, app, task) = fixture();
    let run = "run-auto";
    fabricate_auto_run(&app, &task, run, &auto_config(2));
    let initial = view(&app, &task, run);
    let mut save = command(&initial, ExecutionPlanTarget::Current);
    save.expected_current_node = Some("ai-dynamic".into());
    save.auto_config = Some(auto_config(9));
    let (app, seen) = replace_failed_selection(app);
    let result = app.save_conversation_execution_plan(&save);
    assert_selected_once(seen);
    let revision = view(&app, &task, run).plan_revision;
    drop(guard);
    assert_eq!(revision, initial.plan_revision);
    let error = result.unwrap_err();
    assert_eq!(error.code(), error::AGENT_IDENTITY_CHANGED);
    assert_eq!(error.context()["agentId"], SELECTED);
}
