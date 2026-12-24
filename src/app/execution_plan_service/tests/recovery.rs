use super::*;
use crate::execution_plan::{ExecutionPlanSaveResult, PlanResult, acquire_dispatch_read, lock_key};
use crate::storage::fail_json_write_once;

#[test]
fn frozen_current_rechecks_task_instance_after_selection() {
    let _guard = env_guard();
    for target in [
        ExecutionPlanTarget::Current,
        ExecutionPlanTarget::CurrentAndNext,
    ] {
        let (_temp, app, task) = fixture();
        let mut request = operation(&app, &task, target);
        if !target.includes_next() {
            request.operation_id = None;
        }
        let old = request.clone();
        let edit = app.clone_for_background();
        let replacement = std::sync::Arc::new(std::sync::OnceLock::new());
        let slot = replacement.clone();
        let app = app.with_agent_selection(std::sync::Arc::new(move |_, launch, _| {
            assert!(launch.is_ok());
            slot.get_or_init(|| {
                edit.run_pause(
                    &old.task_id,
                    &old.run_id,
                    crate::domain::PauseReason::ProcessInterrupted,
                )
                .unwrap();
                edit.with_task_deletion_guard(&old.task_id, &old.task_uuid, |dir| {
                    std::fs::rename(dir, edit.paths.repo_root.join("retired"))
                })
                .unwrap()
                .unwrap();
                let mut workflow = worker_workflow(None, None);
                let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
                    unreachable!()
                };
                worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
                let created = edit
                    .create_task_from_requirement(CreateTaskInput {
                        title: Some("replacement".into()),
                        description: None,
                        requirement_file_name: None,
                        requirement_content: "other".into(),
                        workflow,
                        workflow_template_id: None,
                        origin: None,
                    })
                    .unwrap()
                    .task;
                let new = operation(&edit, &created.id, target);
                assert_eq!(new.task_id, old.task_id);
                assert_ne!(new.task_uuid, old.task_uuid);
                assert_eq!(new.run_id, old.run_id);
                new
            });
        }));
        let result = app.save_conversation_execution_plan(&request);
        let new = replacement.get().unwrap();
        let saved = view(&app, &task, &new.run_id);
        assert_eq!(
            (saved.plan_revision, saved.authoring_revision),
            (new.expected_plan_revision, new.expected_authoring_revision),
            "{result:?}"
        );
        assert!(!journal(&app, new).exists());
        assert_eq!(result.unwrap_err().code(), error::CURRENT_LOCATOR_CONFLICT);
        if target.includes_next() {
            let next = app.staged_next(&request, None).unwrap();
            let before = std::fs::read(app.paths.workflow_file(&task)).unwrap();
            let err = app
                .commit_next(&request, next.as_ref(), new.expected_plan_revision, None)
                .unwrap_err();
            assert_eq!(err.code(), error::CURRENT_LOCATOR_CONFLICT);
            assert_eq!(
                std::fs::read(app.paths.workflow_file(&task)).unwrap(),
                before
            );
            assert_eq!(
                recover(&app, &request).unwrap_err().code(),
                error::CURRENT_LOCATOR_CONFLICT
            );
            assert!(!journal(&app, new).exists());
        }
        assert_eq!(
            recover(&app, new).unwrap_err().code(),
            error::RECOVERY_REQUIRED
        );
    }
}

#[test]
fn frozen_auto_task_uses_task_settings_during_interrupted_projection() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    crate::app::tests::init_auto_repo(app.paths.repo_root.as_std_path());
    let mut previous = auto_config(2);
    previous.permission_mode = Some("workspace-write".into());
    let mut reduced = previous.clone();
    reduced.permission_mode = Some("read-only".into());
    write_json(
        &app.paths
            .task_dir(&task)
            .join("authoring/conversation.json"),
        &serde_json::json!({"runMode":"auto"}),
    )
    .unwrap();
    write_json(&app.paths.task_auto_config_file(&task), &previous).unwrap();
    app.save_task_workflow(&task, compile_auto_workflow(Some(&previous)))
        .unwrap();
    fabricate_auto_run(&app, &task, "run-auto", &previous);
    let initial = view(&app, &task, "run-auto");
    let mut request = command(&initial, ExecutionPlanTarget::Next);
    request.operation_id = Some("auto-reduce".into());
    request.auto_config = Some(reduced.clone());
    fail_json_write_once(app.paths.workflow_file(&task), None);
    let err = app.save_conversation_execution_plan(&request).unwrap_err();
    assert_eq!(err.code(), error::VALIDATION_FAILED);
    assert_eq!(
        app.conversation_auto_config_for_task(&task)
            .unwrap()
            .permission_mode,
        reduced.permission_mode
    );
    assert!(super::super::json_eq(
        &app.task_workflow(&task).unwrap(),
        &compile_auto_workflow(Some(&previous))
    ));
    assert!(view(&app, &task, "run-auto").diverged);
    for session in [true, false] {
        let prepared = if session {
            app.prepare_auto_rerun(&task, false)
        } else {
            app.prepare_run(&task, None)
        }
        .unwrap();
        let run = prepared.accept().run().id.clone();
        let seen = view(&app, &task, &run);
        let actual: crate::dsl::WorkflowDsl =
            read_json(&app.paths.workflow_snapshot_file(&task, &run)).unwrap();
        assert!(
            super::super::json_eq(&actual, &compile_auto_workflow(Some(&reduced))),
            "session={session} actual={:?}",
            serde_json::to_value(&actual)
        );
        assert_eq!(
            seen.current_auto_config.unwrap().permission_mode,
            reduced.permission_mode
        );
        assert!(!seen.diverged);
    }
    assert!(recover(&app, &request).unwrap().complete);
}

#[test]
fn frozen_first_read_of_legacy_worker_has_one_durable_slot() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let mut workflow = worker_workflow(None, None);
    let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
        unreachable!()
    };
    worker.execution_slot_id = None;
    write_json(&app.paths.workflow_file(&task), &workflow).unwrap();
    let start = std::sync::Barrier::new(2);
    let read = || {
        start.wait();
        app.task_authoring_workflow(&task)
            .unwrap()
            .model_bindings
            .bindings[0]
            .execution_slot_id
            .clone()
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(read);
        let b = s.spawn(read);
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a, b);
    assert_eq!(
        a,
        app.task_authoring_workflow(&task)
            .unwrap()
            .model_bindings
            .bindings[0]
            .execution_slot_id
    );
}

#[test]
fn frozen_next_replay_rejects_a_different_interrupted_writer_at_the_same_revision() {
    let _guard = env_guard();
    for before_write in [true, false] {
        let (_temp, app, task) = fixture();
        let request = operation(&app, &task, ExecutionPlanTarget::Next);
        let workflow = app.paths.workflow_file(&task);
        let revision = app.paths.task_authoring_revision_file(&task);
        fail_json_write_once(
            if before_write {
                workflow.clone()
            } else {
                revision.clone()
            },
            None,
        );
        app.save_conversation_execution_plan(&request).unwrap_err();
        let mut other = request.clone();
        other.operation_id = Some("other".into());
        other.workflow = Some(workflow_draft(
            &view(&app, &task, &request.run_id),
            "other edit",
        ));
        fail_json_write_once(revision, None);
        app.save_conversation_execution_plan(&other).unwrap_err();
        let bytes = std::fs::read(&workflow).unwrap();
        assert_eq!(
            worker_goal(&app.task_workflow(&task).unwrap()).as_deref(),
            Some("other edit")
        );
        assert_eq!(
            recover(&app, &request).unwrap_err().code(),
            error::AUTHORING_CONFLICT
        );
        assert_eq!(std::fs::read(&workflow).unwrap(), bytes);
        assert_eq!(
            view(&app, &task, &request.run_id).authoring_revision,
            request.expected_authoring_revision
        );
        let recovered = recover(&app, &other).unwrap();
        assert!(recovered.complete);
        assert_eq!(
            recovered.authoring_revision,
            other.expected_authoring_revision + 1
        );
        assert_eq!(std::fs::read(&workflow).unwrap(), bytes);
    }
}

#[test]
fn frozen_next_replay_preserves_published_bindings_when_catalog_changes() {
    let _guard = env_guard();
    for committed in [false, true] {
        let (_temp, app, task) = fixture();
        let mut request = operation(&app, &task, ExecutionPlanTarget::Next);
        let binding = &mut request.workflow.as_mut().unwrap().model_bindings.bindings[0];
        binding.model_id = Some("sol".into());
        binding
            .config_options
            .insert("effort".into(), "high".into());
        if committed {
            interrupt_marker(&app, &request, "committed");
        } else {
            fail_json_write_once(app.paths.task_authoring_revision_file(&task), None);
            let err = app.save_conversation_execution_plan(&request).unwrap_err();
            assert!(
                err.context().to_string().contains("injected-json-write"),
                "{err:?}"
            );
        }
        let path = app.paths.workflow_file(&task);
        let published = std::fs::read(&path).unwrap();
        assert_eq!(
            app.task_authoring_workflow(&task)
                .unwrap()
                .model_bindings
                .bindings[0]
                .config_options["effort"],
            "high"
        );
        let root = app.paths.repo_root.clone();
        drop(app);
        let app = test_app_with_named_provider_capabilities(
            root,
            "claude-acp",
            serde_json::json!({
                "configOptions":[{"id":"model","category":"model","currentValue":"sol","options":[{"value":"sol"}]}],
                "modelBoundCatalogs":{"sol":[]}
            }),
        );
        let first = recover(&app, &request).unwrap();
        assert_once(&app, &request, first);
        assert_eq!(
            std::fs::read(path).unwrap(),
            published,
            "replay changed the published definition"
        );
    }
}

fn operation(app: &App, task: &str, target: ExecutionPlanTarget) -> ExecutionPlanSaveCommand {
    let run = app
        .prepare_run(task, None)
        .unwrap()
        .accept()
        .run()
        .id
        .clone();
    let initial = view(app, task, &run);
    let mut request = command(&initial, target);
    request.operation_id = Some("save-1".into());
    request.workflow = Some(workflow_draft(&initial, "new goal"));
    request
}

fn reopen(app: App) -> App {
    let root = app.paths.repo_root.clone();
    drop(app);
    test_app_with_named_provider_capabilities(root, "claude-acp", serde_json::json!({}))
}

fn recover(app: &App, request: &ExecutionPlanSaveCommand) -> PlanResult<ExecutionPlanSaveResult> {
    app.recover_conversation_execution_plan_operation(
        &request.project_id,
        &request.task_id,
        &request.task_uuid,
        &request.run_id,
        request.operation_id.as_deref().unwrap(),
    )
}

fn journal(app: &App, request: &ExecutionPlanSaveCommand) -> Utf8PathBuf {
    app.paths.execution_plan_operation_dir(
        &request.task_id,
        &request.run_id,
        request.operation_id.as_deref().unwrap(),
    )
}

fn assert_once(app: &App, request: &ExecutionPlanSaveCommand, first: ExecutionPlanSaveResult) {
    let plan = request.expected_plan_revision + u64::from(request.target.includes_current());
    let next = request.expected_authoring_revision + u64::from(request.target.includes_next());
    for result in [
        first,
        app.save_conversation_execution_plan(request).unwrap(),
        recover(app, request).unwrap(),
    ] {
        assert!(result.complete);
        assert!(result.targets.iter().all(|target| target.committed));
        assert_eq!(
            (result.plan_revision, result.authoring_revision),
            (plan, next)
        );
    }
    let saved = view(app, &request.task_id, &request.run_id);
    assert_eq!(
        (saved.plan_revision, saved.authoring_revision),
        (plan, next)
    );
    if request.target.includes_current() {
        assert_eq!(
            worker_goal(saved.current_workflow.as_ref().unwrap()).as_deref(),
            Some("new goal")
        );
    }
    if request.target.includes_next() {
        assert_eq!(
            worker_goal(saved.next_workflow.as_ref().unwrap()).as_deref(),
            Some("new goal")
        );
    }
}

#[test]
fn batch6_recover_stage_after_dispatch_prevented_publication() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    let reader = acquire_dispatch_read(&lock_key(&app.paths, &task, &request.run_id)).unwrap();
    let partial = app.save_conversation_execution_plan(&request).unwrap();
    assert!(!partial.complete);
    assert!(!partial.targets.iter().any(|item| item.committed));
    assert!(journal(&app, &request).join("next.staged.json").is_file());
    drop(reader);
    let app = reopen(app);
    let first = recover(&app, &request);
    assert_once(&app, &request, first.unwrap());
}

fn interrupt_marker(app: &App, request: &ExecutionPlanSaveCommand, phase: &'static str) {
    fail_json_write_once(journal(app, request).join("commit.json"), Some(phase));
    let err = app.save_conversation_execution_plan(request).unwrap_err();
    assert!(
        err.context().to_string().contains("injected-json-write"),
        "{err:?}"
    );
    let saved = view(app, &request.task_id, &request.run_id);
    assert_eq!(
        saved.plan_revision,
        request.expected_plan_revision + u64::from(request.target.includes_current())
    );
    assert_eq!(
        saved.authoring_revision,
        request.expected_authoring_revision
            + u64::from(phase == "committed" && request.target.includes_next())
    );
}

#[test]
fn batch6_recover_published_current_before_marker_without_readmission() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    interrupt_marker(&app, &request, "current-published");
    let mut app = reopen(app);
    // Already published Current must remain committed even after Agent removal.
    app.config.agents.clear();
    let first = recover(&app, &request);
    assert_once(&app, &request, first.unwrap());
}

#[test]
fn batch6_duplicate_save_resumes_after_current_marker_and_final_marker_loss() {
    for target in [
        ExecutionPlanTarget::CurrentAndNext,
        ExecutionPlanTarget::Next,
        ExecutionPlanTarget::Current,
    ] {
        let _guard = env_guard();
        let (_temp, app, task) = fixture();
        let request = operation(&app, &task, target);
        interrupt_marker(&app, &request, "committed");
        let app = reopen(app);
        let result = app.save_conversation_execution_plan(&request);
        assert_once(&app, &request, result.unwrap());
    }
}

#[test]
fn batch6_recover_orphan_revision_before_manifest_commit() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    fail_json_write_once(
        app.paths
            .execution_plan_manifest_file(&task, &request.run_id),
        None,
    );
    let partial = app.save_conversation_execution_plan(&request).unwrap();
    assert!(!partial.complete);
    assert_eq!(
        view(&app, &task, &request.run_id).plan_revision,
        request.expected_plan_revision
    );
    let path = app.paths.execution_plan_revision_file(
        &task,
        &request.run_id,
        request.expected_plan_revision + 1,
    );
    let orphan = std::fs::read(&path).unwrap();
    let app = reopen(app);
    let first = recover(&app, &request);
    assert_once(&app, &request, first.unwrap());
    assert_eq!(std::fs::read(path).unwrap(), orphan);
}

#[test]
fn batch6_next_definition_written_before_revision_is_not_a_noop() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    fail_json_write_once(app.paths.task_authoring_revision_file(&task), None);
    let partial = app.save_conversation_execution_plan(&request).unwrap();
    assert!(!partial.complete);
    assert!(partial.targets[0].committed);
    let saved = view(&app, &task, &request.run_id);
    assert_eq!(
        worker_goal(saved.next_workflow.as_ref().unwrap()).as_deref(),
        Some("new goal")
    );
    assert_eq!(
        saved.authoring_revision,
        request.expected_authoring_revision
    );
    let app = reopen(app);
    let first = recover(&app, &request);
    assert_once(&app, &request, first.unwrap());
}

#[test]
fn batch6_operation_id_cannot_be_reused_for_another_request() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    app.save_conversation_execution_plan(&request).unwrap();
    let mut changed = request.clone();
    changed.target = ExecutionPlanTarget::Current;
    let result = app.save_conversation_execution_plan(&changed);
    assert_eq!(result.unwrap_err().code(), error::RECOVERY_REQUIRED);
}

#[test]
fn batch6_competing_publication_must_not_be_adopted_or_overwritten() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    let reader = acquire_dispatch_read(&lock_key(&app.paths, &task, &request.run_id)).unwrap();
    assert!(
        !app.save_conversation_execution_plan(&request)
            .unwrap()
            .complete
    );
    drop(reader);
    let mut different = request.clone();
    different.workflow = Some(workflow_draft(
        &view(&app, &task, &request.run_id),
        "competing",
    ));
    assert_eq!(
        app.save_conversation_execution_plan(&different)
            .unwrap_err()
            .code(),
        error::RECOVERY_REQUIRED
    );
    different.operation_id = None;
    different.target = ExecutionPlanTarget::Current;
    app.save_conversation_execution_plan(&different).unwrap();
    assert_eq!(
        recover(&app, &request).unwrap_err().code(),
        error::RECOVERY_REQUIRED
    );
    let saved = view(&app, &task, &request.run_id);
    assert_eq!(
        worker_goal(saved.current_workflow.as_ref().unwrap()).as_deref(),
        Some("competing")
    );
    assert_eq!(
        saved.authoring_revision,
        request.expected_authoring_revision
    );
}

#[test]
fn batch6_unpublished_stage_rechecks_next_and_agent_admission() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    let reader = acquire_dispatch_read(&lock_key(&app.paths, &task, &request.run_id)).unwrap();
    assert!(
        !app.save_conversation_execution_plan(&request)
            .unwrap()
            .complete
    );
    drop(reader);
    let mut app = reopen(app);
    let agents = std::mem::take(&mut app.config.agents);
    assert!(recover(&app, &request).is_err());
    app.config.agents = agents;
    let mut other = request.clone();
    other.target = ExecutionPlanTarget::Next;
    other.operation_id = None;
    app.save_conversation_execution_plan(&other).unwrap();
    assert_eq!(
        recover(&app, &request).unwrap_err().code(),
        error::AUTHORING_CONFLICT
    );
    assert_eq!(
        view(&app, &task, &request.run_id).plan_revision,
        request.expected_plan_revision
    );
}

#[test]
fn batch6_parallel_replays_share_one_result() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    app.save_conversation_execution_plan(&request)
                })
            })
            .collect();
        for worker in workers {
            let saved = worker.join().unwrap().unwrap();
            assert!(saved.complete);
            assert_eq!(saved.plan_revision, request.expected_plan_revision + 1);
            assert_eq!(
                saved.authoring_revision,
                request.expected_authoring_revision + 1
            );
        }
    });
    assert_once(&app, &request, recover(&app, &request).unwrap());
}

#[test]
fn batch6_unchanged_next_does_not_gain_a_revision_on_recovery() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let mut request = operation(&app, &task, ExecutionPlanTarget::Next);
    request.workflow = Some(workflow_draft(
        &view(&app, &task, &request.run_id),
        "do work",
    ));
    fail_json_write_once(
        journal(&app, &request).join("commit.json"),
        Some("committed"),
    );
    assert!(app.save_conversation_execution_plan(&request).is_err());
    let app = reopen(app);
    for _ in 0..2 {
        let saved = recover(&app, &request).unwrap();
        assert!(saved.complete);
        assert_eq!(
            saved.authoring_revision,
            request.expected_authoring_revision
        );
    }
}

#[test]
fn batch6_incomplete_stage_does_not_publish_or_prevent_a_clean_retry() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let request = operation(&app, &task, ExecutionPlanTarget::CurrentAndNext);
    for path in [
        "request.json",
        "current.staged.json",
        "next.staged.json",
        "commit.json",
    ] {
        fail_json_write_once(journal(&app, &request).join(path), None);
        assert!(app.save_conversation_execution_plan(&request).is_err());
        assert_eq!(
            recover(&app, &request).unwrap_err().code(),
            error::RECOVERY_REQUIRED
        );
        let saved = view(&app, &task, &request.run_id);
        assert_eq!(saved.plan_revision, request.expected_plan_revision);
        assert_eq!(
            saved.authoring_revision,
            request.expected_authoring_revision
        );
    }
    let first = app.save_conversation_execution_plan(&request).unwrap();
    assert_once(&app, &request, first);
}

#[test]
fn batch6_replay_preserves_generated_worker_slot() {
    let _guard = env_guard();
    let (_temp, app, task) = fixture();
    let mut request = operation(&app, &task, ExecutionPlanTarget::Next);
    let draft = request.workflow.as_mut().unwrap();
    let NodeDsl::Worker(worker) = &mut draft.workflow.nodes[0] else {
        unreachable!()
    };
    worker.execution_slot_id = None;
    worker.provider = Some("claude-acp".to_owned());
    draft.model_bindings = WorkflowModelBindings::default();
    interrupt_marker(&app, &request, "committed");
    let path = app.paths.workflow_file(&task);
    let saved = std::fs::read(&path).unwrap();
    let app = reopen(app);
    let result = recover(&app, &request);
    assert_once(&app, &request, result.unwrap());
    assert_eq!(std::fs::read(path).unwrap(), saved);
}

#[test]
fn batch6_unpublished_current_reuses_generated_slots_across_targets() {
    let _guard = env_guard();
    for target in [
        ExecutionPlanTarget::Current,
        ExecutionPlanTarget::CurrentAndNext,
    ] {
        let (_temp, app, task) = fixture();
        let mut request = operation(&app, &task, target);
        let draft = request.workflow.as_mut().unwrap();
        let NodeDsl::Worker(worker) = &mut draft.workflow.nodes[0] else {
            unreachable!()
        };
        worker.execution_slot_id = Some(" ".to_owned());
        worker.provider = Some("claude-acp".to_owned());
        draft.model_bindings = WorkflowModelBindings::default();
        let reader = acquire_dispatch_read(&lock_key(&app.paths, &task, &request.run_id)).unwrap();
        let result = app.save_conversation_execution_plan(&request);
        if target.includes_next() {
            assert!(!result.unwrap().complete);
        } else {
            assert!(result.is_err());
        }
        drop(reader);
        let app = reopen(app);
        let first = app.save_conversation_execution_plan(&request).unwrap();
        assert_once(&app, &request, first);
        let saved = view(&app, &task, &request.run_id);
        let NodeDsl::Worker(current) = &saved.current_workflow.as_ref().unwrap().nodes[0] else {
            unreachable!()
        };
        assert!(
            current
                .execution_slot_id
                .as_deref()
                .is_some_and(|slot| !slot.trim().is_empty())
        );
        if target.includes_next() {
            let NodeDsl::Worker(next) = &saved.next_workflow.as_ref().unwrap().nodes[0] else {
                unreachable!()
            };
            assert_eq!(current.execution_slot_id, next.execution_slot_id);
            assert!(!saved.diverged);
        }
    }
}

#[test]
fn batch6_auto_recovery_resumes_at_each_authoring_write() {
    let _guard = env_guard();
    for step in [
        "publishing-next",
        "config",
        "projection",
        "revision",
        "committed",
    ] {
        let (_temp, app, task) = fixture();
        let run = "run-auto";
        fabricate_auto_run(&app, &task, run, &auto_config(2));
        let initial = view(&app, &task, run);
        let mut request = command(&initial, ExecutionPlanTarget::CurrentAndNext);
        request.operation_id = Some("auto-save".to_owned());
        request.auto_config = Some(auto_config(9));
        let path = match step {
            "config" => app.paths.task_auto_config_file(&task),
            "projection" => app.paths.workflow_file(&task),
            "revision" => app.paths.task_authoring_revision_file(&task),
            _ => journal(&app, &request).join("commit.json"),
        };
        fail_json_write_once(
            path,
            matches!(step, "publishing-next" | "committed").then_some(step),
        );
        let interrupted = app.save_conversation_execution_plan(&request);
        assert!(
            interrupted.is_err() || !interrupted.unwrap().complete,
            "{step}"
        );
        let app = reopen(app);
        for result in [
            recover(&app, &request),
            app.save_conversation_execution_plan(&request),
        ] {
            let result = result.unwrap();
            assert!(result.complete);
            assert_eq!(result.plan_revision, initial.plan_revision + 1);
            assert_eq!(
                result.authoring_revision,
                initial.authoring_revision + 1,
                "{step}"
            );
        }
        let saved = view(&app, &task, run);
        assert_eq!(
            saved.next_auto_config.unwrap().control.unwrap().max_fanout,
            9
        );
        assert!(!saved.diverged);
    }
}
