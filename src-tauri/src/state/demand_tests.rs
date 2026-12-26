use super::*;
use gold_band::config::{AcpAdapterConfig, ConversationWorkspaceEntry};

fn fixture(root: &Utf8Path, mode: &str) -> ManagedAgentConfig {
    ManagedAgentConfig::new(
        AcpAdapterConfig {
            command: "node".into(),
            args: vec![
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../tests/fixtures/acp-demand.mjs"
                )
                .into(),
                root.join("counter.jsonl").into_string(),
                mode.into(),
            ],
            display_name: "Synthetic".into(),
            env: BTreeMap::new(),
        },
        ".synthetic",
        vec![],
    )
}

fn test_state(root: &Utf8Path) -> DesktopState {
    let mut config = RuntimeConfig::default();
    config.agents = ["empty", "failure"]
        .into_iter()
        .map(|mode| {
            (
                format!("fixture-{mode}").parse().unwrap(),
                fixture(root, mode),
            )
        })
        .collect();
    config.onboarding = Some(gold_band::onboarding::model::OnboardingState::ExistingInstall);
    DesktopState::new(DesktopContext {
        repo_root: root.to_owned(),
        config,
        recent_workspaces: vec![],
        needs_workspace: false,
        connection_mcp_endpoint: None,
    })
}

// A caller-provided channel home takes precedence over a temporary repo.
// These cases write or obstruct the same user-level diagnostic files.
fn with_test_state(test: impl FnOnce(&Utf8Path, DesktopState)) {
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        assert!(paths.agent_diagnostics_file().starts_with(root));
        assert!(paths.agent_command_catalogs_file().starts_with(root));
        test(root, test_state(root));
    });
}

fn with_async_test_state(test: impl AsyncFnOnce(&Utf8Path, Arc<DesktopState>)) {
    with_test_state(|root, state| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test(root, Arc::new(state)));
    });
}

fn scope(root: &Utf8Path) -> StateConfig {
    let second = root.join("other");
    std::fs::create_dir_all(&second).unwrap();
    let mut config = StateConfig::default();
    config.conversation_workspaces = [root, &second]
        .into_iter()
        .map(|path| ConversationWorkspaceEntry {
            project_id: project_id(path),
            workspace_path: path.to_string(),
            name: "Synthetic".into(),
            added_at: current_timestamp(),
        })
        .collect();
    config.last_conversation_workspace = Some(project_id(&second));
    config
}

fn counts(root: &Utf8Path) -> (usize, usize) {
    let lines = std::fs::read_to_string(root.join("counter.jsonl")).unwrap();
    (
        lines.matches("\"spawn\"").count(),
        lines.matches("\"session/new\"").count(),
    )
}

#[test]
fn cancelling_four_stalled_doctors_releases_slots_for_next_agent() {
    use std::time::{Duration, Instant};
    use tauri::Manager;

    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        assert!(paths.agent_diagnostics_file().starts_with(root));
        let blocked = ["pressure-a", "pressure-b", "pressure-c", "pressure-d"];
        let mut config = RuntimeConfig::default();
        config.agents = blocked
            .into_iter()
            .chain(["healthy"])
            .map(|name| {
                let dir = root.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                let mode = if name == "healthy" {
                    "empty"
                } else {
                    "backpressure"
                };
                (name.parse().unwrap(), fixture(&dir, mode))
            })
            .collect();
        config.onboarding = Some(gold_band::onboarding::model::OnboardingState::ExistingInstall);
        let app = tauri::test::mock_app();
        app.manage(DesktopState::new(DesktopContext {
            repo_root: root.to_owned(),
            config,
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        let state = app.state::<DesktopState>();
        let start = |name: &str| {
            tauri::async_runtime::spawn(DesktopState::probe(
                app.handle().clone(),
                name.parse().unwrap(),
                Reason::Manual,
                name.into(),
                None,
                None,
                None,
                None,
            ))
        };
        let requests = blocked.map(start);
        let ready = Instant::now() + Duration::from_secs(10);
        while !blocked.iter().all(|name| {
            std::fs::read_to_string(root.join(name).join("counter.jsonl"))
                .is_ok_and(|s| s.contains("\"blocked\""))
        }) {
            assert!(
                Instant::now() < ready,
                "adapters did not reach the write barrier"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let active = || {
            state
                .agent_diagnostic_runs
                .book
                .lock()
                .unwrap()
                .active
                .len()
        };
        assert_eq!(active(), 4);
        let next = start("healthy");
        for name in blocked {
            state.cancel_agent_probe(name);
        }
        for request in requests {
            assert!(matches!(
                tauri::async_runtime::block_on(request).unwrap(),
                Outcome::Cancelled
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let next_started = || root.join("healthy/counter.jsonl").exists();
        while (!next_started() || active() != 0) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let before_rescue = (next_started(), active());
        for name in blocked {
            std::fs::write(root.join(name).join("counter.jsonl.release"), []).unwrap();
        }
        assert!(matches!(
            tauri::async_runtime::block_on(next).unwrap(),
            Outcome::Updated
        ));
        assert_eq!(counts(&root.join("healthy")), (1, 1));
        assert_eq!(
            before_rescue,
            (true, 0),
            "cancelled workers held diagnostic slots"
        );
    });
}

#[test]
fn demand_catalog_reads_once_at_first_use_after_desktop_creation() {
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let path = paths.agent_command_catalogs_file();
        assert!(path.starts_with(root));
        let id: ManagedAgentId = "fixture-empty".parse().unwrap();
        let scope = Scope::new(&project_id(root), root);
        let mut row = AcpCommandCatalog {
            agent_type: id.as_str().into(),
            project_id: scope.project.clone(),
            cwd_scope: scope.cwd_key.clone(),
            config_fingerprint: "test-first-read".into(),
            acp_commands: vec![],
            updated_at: "1Z".into(),
        };
        write_json(&path, &[&row]).unwrap();
        let state = test_state(root);
        activate_agent_launch(&id, Some(&row.config_fingerprint));
        row.updated_at = "2Z".into();
        write_json(&path, &[&row]).unwrap();
        let read = || state.read_agent_catalog(&id, &scope, false).unwrap();
        assert_eq!(read().updated_at.as_deref(), Some("2Z"));
        row.updated_at = "3Z".into();
        write_json(&path, &[&row]).unwrap();
        assert_eq!(read().updated_at.as_deref(), Some("2Z"));
    });
}

#[test]
#[ignore = "explicit release benchmark"]
fn demand_catalog_creation_benchmark() {
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let path = paths.agent_command_catalogs_file();
        assert!(path.starts_with(root));
        let id: ManagedAgentId = "fixture-empty".parse().unwrap();
        let scope = Scope::new(&project_id(root), root);
        let row = AcpCommandCatalog {
            agent_type: id.as_str().into(),
            project_id: scope.project.clone(),
            cwd_scope: scope.cwd_key.clone(),
            config_fingerprint: "test-creation".into(),
            acp_commands: (0..512)
                .map(|n| AcpCommandItem {
                    name: format!("command-{n}"),
                    description: "Synthetic".into(),
                    input_hint: None,
                    skill_source: None,
                })
                .collect(),
            updated_at: "1Z".into(),
        };
        activate_agent_launch(&id, Some(&row.config_fingerprint));
        let mut rows = vec![row.clone()];
        for n in 1..256 {
            rows.push(AcpCommandCatalog {
                project_id: format!("project-{n}"),
                ..row.clone()
            });
        }
        write_json(&path, &rows).unwrap();
        drop(rows);
        let mut creation = Vec::new();
        let mut query = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            let state = test_state(root);
            creation.push(start.elapsed().as_micros());
            let start = std::time::Instant::now();
            let view = state.read_agent_catalog(&id, &scope, false).unwrap();
            query.push(start.elapsed().as_micros());
            assert_eq!(view.acp_commands.as_ref(), Some(&row.acp_commands));
        }
        creation.sort();
        query.sort();
        eprintln!(
            "catalogs=256 rows=512 bytes={} creation_p95_us={} first_read_p95_us={}",
            std::fs::metadata(path).unwrap().len(),
            creation[18],
            query[18],
        );
    });
}

#[test]
fn demand_cancel_before_async_dispatch_prevents_provider_start() {
    use tauri::Manager;
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        assert!(paths.agent_diagnostics_file().starts_with(root));
        let app = tauri::test::mock_app();
        app.manage(test_state(root));
        let state = app.state::<DesktopState>();
        let request = uuid::Uuid::new_v4().to_string();
        // Tauri schedules the async command but handles the last consumer's
        // cancellation synchronously. Delay the first poll deterministically.
        let pending = DesktopState::probe(
            app.handle().clone(),
            "fixture-empty".parse().unwrap(),
            Reason::Management,
            request.clone(),
            None,
            None,
            None,
            None,
        );
        state.cancel_agent_probe(&request);
        let result = tauri::async_runtime::block_on(pending);
        assert!(
            matches!(result, Outcome::Cancelled) && !root.join("counter.jsonl").exists(),
            "released demand completed with {result:?}, provider started = {}",
            root.join("counter.jsonl").exists()
        );
        let book = state.agent_diagnostic_runs.book.lock().unwrap();
        assert!(book.active.is_empty());
    });
}

enum SelectionInterleave {
    None,
    Dispatch,
    Replace(fn(&ManagedAgentId)),
    Refresh,
    EarlierDoctor,
    WaitersFull,
    ResetStagingFailure { manual: bool },
}

fn check_selection_launch(interleave: SelectionInterleave) {
    use gold_band::workflow_model_binding::WorkflowModelBindingError;
    use tauri::Manager;

    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let id: ManagedAgentId = "fixture-selection".parse().unwrap();
        let executable = root.join("fixture-selection.exe");
        std::fs::write(&executable, b"synthetic").unwrap();
        let mut agent = fixture(root, "empty");
        agent.adapter.command = executable.to_string();
        let mut context = test_state(root).context().unwrap();
        context.config.agents = BTreeMap::from([(id.clone(), agent)]);
        let launch = context.app().resolve_agent_launch(id.as_str()).unwrap();
        let fingerprint = launch.fingerprint;
        let original = activate_agent_launch(&id, Some(&fingerprint));
        let health =
            crate::onboarding::setup_diagnostic(fingerprint.clone(), serde_json::json!({}));
        let models = AgentModelCatalogs {
            config_fingerprint: fingerprint.clone(),
            catalogs: Default::default(),
        };
        let commands = AcpCommandCatalog {
            agent_type: id.as_str().into(),
            project_id: project_id(root),
            cwd_scope: Scope::new(&project_id(root), root).cwd_key,
            config_fingerprint: fingerprint.clone(),
            acp_commands: vec![],
            updated_at: current_timestamp(),
        };
        let files = [
            paths.agent_diagnostics_file(),
            paths.agent_model_catalogs_file(),
            paths.agent_command_catalogs_file(),
        ];
        assert!(files.iter().all(|file| file.starts_with(root)));
        write_json(&files[0], &BTreeMap::from([(id.clone(), health)])).unwrap();
        write_json(&files[1], &BTreeMap::from([(id.clone(), models)])).unwrap();
        write_json(&files[2], &[commands]).unwrap();
        let bytes = || files.each_ref().map(|file| std::fs::read(file).unwrap());
        let mut before = bytes();
        let desktop = tauri::test::mock_app();
        desktop.manage(DesktopState::new(context));
        let state = desktop.state::<DesktopState>();
        let (tx, rx) = std::sync::mpsc::channel();
        let app =
            state
                .app()
                .unwrap()
                .with_agent_selection(Arc::new(move |agent, result, paths| {
                    tx.send((agent, result, paths.clone())).unwrap();
                }));
        let task = "task-007";
        write_json(
            &app.paths.workflow_file(task),
            &serde_json::json!({
                "workflow": {
                    "version": gold_band::domain::VERSION, "id": "test", "entry": "dev",
                    "nodes": [{"type": "worker", "id": "dev", "executionSlotId": "slot"}],
                    "edges": []
                },
                "modelBindings": {"bindings": [{"executionSlotId": "slot", "agentId": id.as_str()}]}
            }),
        )
        .unwrap();
        if matches!(interleave, SelectionInterleave::Dispatch) {
            // A dynamic worker first becomes a selection at provider dispatch.
            app.provider_info(id.as_str()).unwrap();
            assert!(rx.try_recv().is_err());
            app.provider_for_id(id.as_str()).unwrap();
        } else {
            app.executable_task_workflow(task).unwrap();
        }
        let (first, resolved, first_scope) =
            rx.try_recv().expect("lost successful launch selection");
        assert_eq!(first, id);
        assert_eq!(first_scope.repo_root, app.paths.repo_root);
        let admitted = resolved.ok().unwrap();
        assert_eq!(admitted.fingerprint, fingerprint);
        let uninstall_and_select = || {
            std::fs::remove_file(&executable).unwrap();
            assert!(app.provider_diagnostics()[id.as_str()].available);
            app.task_authoring_workflow(task).unwrap();
            assert!(
                rx.try_recv().is_err(),
                "ordinary reads triggered a selection"
            );
            if matches!(interleave, SelectionInterleave::Dispatch) {
                assert!(app.provider_for_id(id.as_str()).is_err());
                return;
            }
            let error = app.executable_task_workflow(task).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<WorkflowModelBindingError>(),
                Some(WorkflowModelBindingError::AgentUnavailable { agent_id, .. }) if agent_id == id.as_str()
            ));
        };
        let earlier_doctor = matches!(interleave, SelectionInterleave::EarlierDoctor);
        let manual = matches!(
            interleave,
            SelectionInterleave::ResetStagingFailure { manual: true }
        );
        if earlier_doctor {
            // Doctor has already resolved the old executable. Its successful
            // reply arrives after the next workflow detects the uninstall.
            let reply = state
                .refresh_agent_diagnostic_with_probe(&id, |_, _| {
                    uninstall_and_select();
                    Ok(ProviderDoctorProbe {
                        doctor: DoctorResult {
                            available: true,
                            error: None,
                            capabilities: Some(serde_json::json!({"source": "earlier-doctor"})),
                        },
                        config_fingerprint: None,
                        commands: Ok(None),
                    })
                })
                .unwrap();
            assert!(reply.available);
            assert!(!executable.exists());
        } else {
            uninstall_and_select();
        }
        let (selected, result, selected_scope) =
            rx.try_recv().expect("lost failed launch selection");
        assert_eq!(selected, id);
        assert!(rx.try_recv().is_err());
        // The callback must use the result it received, even if a later
        // resolution would now succeed at the same path.
        if !earlier_doctor && !manual {
            std::fs::write(&executable, b"restored").unwrap();
        }
        let mut reservations = Vec::new();
        let mut blocked = None;
        let generation = match interleave {
            SelectionInterleave::None
            | SelectionInterleave::Dispatch
            | SelectionInterleave::EarlierDoctor => None,
            SelectionInterleave::WaitersFull => {
                // Saturate pending demand without dispatching a single process.
                let other = "fixture-unrelated".parse().unwrap();
                let reserve = |n| {
                    state
                        .agent_diagnostic_runs
                        .reserve(&other, format!("pending-{n}"), false)
                };
                reservations.extend((0..256).map(|n| reserve(n).unwrap()));
                assert!(matches!(reserve(256), Err(Outcome::Skipped)));
                None
            }
            SelectionInterleave::ResetStagingFailure { .. } => {
                // Obstruct the staging directory after loading the old observations.
                // All three original files stay intact in this child's temporary home.
                state.ensure_agent_command_catalogs_loaded();
                let parent = files[0].parent().unwrap();
                assert!(parent.starts_with(root) && parent != root);
                let saved = root.join("saved-observations");
                std::fs::rename(parent, &saved).unwrap();
                std::fs::write(parent, b"prevent temporary file creation").unwrap();
                blocked = Some((parent, saved));
                None
            }
            SelectionInterleave::Replace(replace) => {
                replace(&id);
                let generation = activate_agent_launch(&id, Some(&fingerprint));
                assert_ne!(generation, original);
                Some(generation)
            }
            SelectionInterleave::Refresh => {
                assert!(result.is_err());
                let fresh = state
                    .refresh_agent_diagnostic_with_probe(&id, |_, _| {
                        Ok(ProviderDoctorProbe {
                            doctor: DoctorResult {
                                available: true,
                                error: None,
                                capabilities: Some(serde_json::json!({
                                    "configOptions": [
                                        { "id": "model", "category": "model", "currentValue": "sample",
                                          "options": [{ "value": "sample" }] },
                                        { "id": "context", "category": "model_config",
                                          "options": [{ "value": "1m" }] }
                                    ]
                                })),
                            },
                            config_fingerprint: None,
                            commands: Ok(Some(vec![AcpCommandItem {
                                name: "fresh".into(),
                                description: "Synthetic".into(),
                                input_hint: None,
                                skill_source: None,
                            }])),
                        })
                    })
                    .unwrap();
                assert!(fresh.available);
                assert_eq!(
                    fresh.config_fingerprint.as_deref(),
                    Some(fingerprint.as_str())
                );
                assert_eq!(
                    current_agent_launch_generation(&id, &fingerprint),
                    Some(original)
                );
                let published = bytes();
                assert!(before.iter().zip(&published).all(|(old, new)| old != new));
                before = published;
                Some(original)
            }
        };
        let outcome = tauri::async_runtime::block_on(DesktopState::probe(
            desktop.handle().clone(),
            selected,
            if manual {
                Reason::Manual
            } else {
                Reason::Selection
            },
            "selection-launch".into(),
            None,
            Some(selected_scope.project_id),
            Some(selected_scope.repo_root.to_string()),
            // Manual Doctor resolves independently while the selection callback
            // is still pending. Its confirmed uninstall must revoke admission.
            (!manual).then_some(result),
        ));
        drop(reservations);
        if let Some((parent, saved)) = blocked {
            std::fs::remove_file(parent).unwrap();
            std::fs::rename(saved, parent).unwrap();
            assert!(before == bytes(), "failed staging changed the originals");
            assert!(!admitted.is_current_request(&app.config.agents[&id], false, false));
            assert!(
                matches!(&outcome, Outcome::Failed { error } if error.code == "agent.observation-write-failed"),
                "{outcome:?}"
            );
        }
        assert_eq!(
            current_agent_launch_generation(&id, &fingerprint),
            generation,
            "{outcome:?}"
        );
        assert!(!root.join("counter.jsonl").exists());
        if matches!(interleave, SelectionInterleave::ResetStagingFailure { .. }) {
            assert!(!app.provider_diagnostics().contains_key(id.as_str()));
            assert!(
                state
                    .read_agent_catalog(&id, &Scope::new(&project_id(root), root), false)
                    .unwrap()
                    .acp_commands
                    .is_none()
            );
            return;
        }
        let health = state.agent_diagnostics().unwrap();
        if generation.is_some() {
            assert!(matches!(outcome, Outcome::Superseded), "{outcome:?}");
            assert!(health[&id].available);
            assert!(
                before == bytes(),
                "late failure replaced newer observations"
            );
        } else {
            assert!(matches!(outcome, Outcome::Failed { .. }), "{outcome:?}");
            assert!(!health[&id].available);
            assert!(health[&id].config_fingerprint.is_none());
            assert!(health[&id].error.is_some());
            assert!(!app.provider_diagnostics().contains_key(id.as_str()));
            assert!(
                !read_json::<BTreeMap<ManagedAgentId, AgentDiagnosticState>>(&files[0]).unwrap()
                    [&id]
                    .available
            );
            assert!(
                read_json::<BTreeMap<ManagedAgentId, AgentModelCatalogs>>(&files[1])
                    .unwrap()
                    .is_empty()
            );
            assert!(
                read_json::<Vec<AcpCommandCatalog>>(&files[2])
                    .unwrap()
                    .is_empty()
            );
        }
    });
}

#[test]
fn selection_launch_cold_failure_fences_late_success_even_during_cooldown() {
    use gold_band::config::{agent_launch_projection, register_desktop_launches};
    use tauri::Manager;

    with_test_state(|root, state| {
        let id: ManagedAgentId = "fixture-cold-launch".parse().unwrap();
        let executable = root.join("fixture-cold-launch.exe");
        std::fs::write(&executable, b"synthetic").unwrap();
        let mut agent = fixture(root, "empty");
        agent.adapter.command = executable.to_string();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), agent);
        register_desktop_launches([&id]).unwrap();
        // Last process also failed. Its cooling observation can suppress
        // another write, but a confirmed uninstall must fence this process.
        state.agent_diagnostics.lock().unwrap().insert(
            id.clone(),
            ProviderDiagnosticSnapshot {
                config_fingerprint: None,
                available: false,
                error: None,
                checked_at: current_timestamp(),
                capabilities: None,
            },
        );
        let desktop = tauri::test::mock_app();
        desktop.manage(state);
        let state = desktop.state::<DesktopState>();
        let (tx, rx) = std::sync::mpsc::channel();
        let app = state
            .app()
            .unwrap()
            .with_agent_selection(Arc::new(move |_, result, _| {
                tx.send(result).unwrap();
            }));
        let initial = agent_launch_projection(&id, None);
        let late = app.resolve_selected_agent_launch(id.as_str()).unwrap();
        assert!(rx.try_recv().unwrap().is_ok());
        std::fs::remove_file(&executable).unwrap();
        assert!(app.resolve_selected_agent_launch(id.as_str()).is_err());
        let failure = rx.try_recv().unwrap();
        assert!(failure.is_err());
        let outcome = tauri::async_runtime::block_on(DesktopState::probe(
            desktop.handle().clone(),
            id.clone(),
            Reason::Selection,
            "cold-failure".into(),
            None,
            Some(app.paths.project_id.clone()),
            Some(app.paths.repo_root.to_string()),
            Some(failure),
        ));
        assert!(matches!(outcome, Outcome::Skipped), "{outcome:?}");
        assert!(!late.is_current_request(&app.config.agents[&id], false, false));
        assert!(agent_launch_projection(&id, None).0 > initial.0);
        assert!(!app.paths.agent_diagnostics_file().exists());
        assert!(!root.join("counter.jsonl").exists());
    });
}

#[test]
fn selection_launch_dynamic_dispatch_reports_the_resolved_agent_and_uninstall() {
    check_selection_launch(SelectionInterleave::Dispatch);
}

#[test]
fn selection_launch_uninstalled_agent_invalidates_only_on_execution() {
    check_selection_launch(SelectionInterleave::None);
}

#[test]
fn selection_launch_same_generation_newer_success() {
    check_selection_launch(SelectionInterleave::Refresh);
}

#[test]
fn selection_launch_late_failure_cannot_replace_a_new_generation() {
    check_selection_launch(SelectionInterleave::Replace(|id| {
        activate_agent_launch(id, Some("another-launch"));
    }));
}

#[test]
fn selection_launch_late_failure_cannot_replace_a_recreated_agent() {
    check_selection_launch(SelectionInterleave::Replace(|id| {
        activate_agent_launch(id, None);
    }));
}

#[test]
fn demand_registry_events_require_an_actual_publication() {
    use tauri::{Listener, Manager};
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let path = paths.agent_diagnostics_file();
        assert!(path.starts_with(root));
        let app = tauri::test::mock_app();
        app.manage(test_state(root));
        let (tx, rx) = std::sync::mpsc::channel();
        app.listen("gold-band://agent-registry-updated", move |event| {
            let value = serde_json::from_str::<serde_json::Value>(event.payload()).unwrap();
            tx.send(value).unwrap();
        });
        let request = |id: &str, reason: Reason, model: Option<String>| {
            tauri::async_runtime::block_on(DesktopState::probe(
                app.handle().clone(),
                id.parse().unwrap(),
                reason,
                format!("request-{reason:?}-{id}"),
                model,
                None,
                None,
                None,
            ))
        };
        // Force the atomic health write to fail without failing the Doctor.
        std::fs::create_dir_all(&path).unwrap();
        assert!(matches!(
            request("fixture-empty", Reason::Manual, None),
            Outcome::Failed { error } if error.code == "agent.observation-write-failed"
        ));
        assert!(rx.try_recv().is_err(), "uncommitted health was broadcast");
        std::fs::remove_dir(&path).unwrap();
        assert!(matches!(
            request("fixture-empty", Reason::Manual, None),
            Outcome::Updated
        ));
        assert_eq!(rx.try_recv().unwrap()["diagnostic"]["available"], true);
        assert!(matches!(
            request("fixture-empty", Reason::Model, Some("unknown".into())),
            Outcome::Failed { .. }
        ));
        assert!(rx.try_recv().is_err(), "failed model probe was broadcast");
        assert!(matches!(
            request("fixture-failure", Reason::Manual, None),
            Outcome::Failed { .. }
        ));
        assert_eq!(rx.try_recv().unwrap()["diagnostic"]["available"], false);
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn demand_idle_after_cold_start() {
    with_test_state(|root, state| {
        let paths = GoldBandPaths::new(root.to_owned());
        let workspaces = scope(root);
        assert!(paths.user_state_file().starts_with(root));
        write_json(&paths.user_state_file(), &workspaces).unwrap();
        let state = Arc::new(state);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(state.run_cold_start());
        let cold = counts(root);
        assert_eq!(
            cold,
            (2, 1),
            "one Doctor per missing Agent and no automatic retry"
        );
        let before = std::fs::metadata(paths.agent_command_catalogs_file())
            .unwrap()
            .modified()
            .unwrap();
        runtime.block_on(async {
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(48 * 3600)).await;
            state.run_cold_start().await;
        });
        let reloaded = Arc::new(test_state(root));
        runtime.block_on(reloaded.run_cold_start());
        assert_eq!(
            before,
            std::fs::metadata(paths.agent_command_catalogs_file())
                .unwrap()
                .modified()
                .unwrap()
        );
        let after = counts(root);
        eprintln!("cold={cold:?} after_idle={after:?}");
        assert_eq!(
            cold, after,
            "idle must not spawn adapters or create sessions"
        );
    });
}

#[test]
fn demand_setup_health_reuses_the_first_hour_without_another_doctor() {
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        assert!(paths.agent_diagnostics_file().starts_with(root));
        let id: ManagedAgentId = "fixture-empty".parse().unwrap();
        let launch = test_state(root)
            .app()
            .unwrap()
            .resolve_agent_launch(id.as_str())
            .unwrap();
        let snapshot =
            crate::onboarding::setup_diagnostic(launch.fingerprint, serde_json::json!({}));
        let checked = snapshot
            .checked_at
            .strip_suffix('Z')
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(probes::reusable(&snapshot, checked + 3_599));
        assert!(!probes::reusable(&snapshot, checked + 3_600));
        write_json(
            &paths.agent_diagnostics_file(),
            &BTreeMap::from([(id.clone(), snapshot)]),
        )
        .unwrap();
        let state = Arc::new(test_state(root));
        let (config, event) = state.agent_observation(&id).unwrap().unwrap();
        assert_eq!(config.adapter.display_name, "Synthetic");
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::to_value(state.agent_diagnostics().unwrap().get(&id)).unwrap()
        );
        assert!(
            state
                .agent_observation(&"absent".parse().unwrap())
                .unwrap()
                .is_none()
        );
        for reason in [Reason::Startup, Reason::Management, Reason::Selection] {
            assert!(matches!(
                state.start_test_probe(&id, reason, Target::Health, "fresh-setup"),
                Err(Outcome::Skipped)
            ));
        }
        assert!(!root.join("counter.jsonl").exists());
    });
}

#[test]
fn demand_releasing_health_keeps_the_joined_menu_without_overwriting_fresh_health() {
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let id: ManagedAgentId = "fixture-empty".parse().unwrap();
        let launch = test_state(root)
            .app()
            .unwrap()
            .resolve_agent_launch(id.as_str())
            .unwrap();
        let snapshot =
            crate::onboarding::setup_diagnostic(launch.fingerprint, serde_json::json!({}));
        let path = paths.agent_diagnostics_file();
        assert!(path.starts_with(root));
        write_json(&path, &BTreeMap::from([(id.clone(), snapshot)])).unwrap();
        let before = std::fs::read(&path).unwrap();
        let state = Arc::new(test_state(root));
        let held = state.agent_diagnostic_guard(&id).unwrap();
        let check = state
            .start_test_probe(&id, Reason::Manual, Target::Health, "check")
            .unwrap();
        let target = Target::Commands(Scope::new(&project_id(root), root));
        let menu = state
            .start_test_probe(&id, Reason::Menu, target, "menu")
            .unwrap();
        state.cancel_agent_probe("check");
        drop(held);
        tauri::async_runtime::block_on(async {
            assert!(matches!(check.wait().await, Outcome::Cancelled));
            let result = menu.wait().await;
            assert!(matches!(result, Outcome::Updated), "{result:?}");
        });
        assert_eq!(counts(root), (1, 1));
        assert_eq!(std::fs::read(path).unwrap(), before);
        let view = state.agent_command_catalog(&id, root).unwrap().unwrap();
        assert_eq!(view.acp_commands, Some(vec![]));
    });
}

#[test]
fn demand_unknown_is_not_empty() {
    with_test_state(|root, state| {
        let id = "fixture-empty".parse().unwrap();
        let vm = state.agent_command_catalog(&id, root).unwrap().unwrap();
        let wire = serde_json::to_value(vm).unwrap();
        assert!(
            wire["acpCommands"].is_null() && wire["updatedAt"].is_null(),
            "{wire}"
        );
    });
}

#[test]
fn demand_no_notification_keeps_commands() {
    with_test_state(|root, state| {
        let id = ManagedAgentId::from_str("fixture-silent").unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "silent"));
        let expected = vec![AcpCommandItem {
            name: "prior".into(),
            description: String::new(),
            input_hint: None,
            skill_source: None,
        }];
        state
            .record_agent_commands(&id, root, expected.clone())
            .unwrap();
        assert!(state.refresh_agent_diagnostic(&id).unwrap().available);
        let vm = state.agent_command_catalog(&id, root).unwrap().unwrap();
        assert_eq!(vm.acp_commands, Some(expected));
    });
}

#[test]
fn demand_display_changes_do_not_reject_inflight() {
    with_test_state(|root, state| {
        let id = ManagedAgentId::from_str("fixture-display").unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "empty"));
        state
            .refresh_agent_diagnostic_with_probe(&id, |app, id| {
                let result = app.provider_doctor_probe(id.as_str())?;
                assert!(result.doctor.available);
                state
                    .context
                    .lock()
                    .unwrap()
                    .config
                    .agents
                    .get_mut(id)
                    .unwrap()
                    .icon = "changed".into();
                Ok(result)
            })
            .unwrap();
    });
}

#[test]
fn demand_failed_health_write_is_not_published() {
    with_test_state(|root, state| {
        let id = ManagedAgentId::from_str("fixture-failed").unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "empty"));
        std::fs::create_dir_all(GoldBandPaths::new(root.to_owned()).agent_diagnostics_file())
            .unwrap();
        assert!(state.refresh_agent_diagnostic(&id).is_err());
        assert!(!state.agent_diagnostics().unwrap().contains_key(&id));
    });
}

#[test]
#[ignore = "explicit release benchmark"]
fn demand_projection_benchmark() {
    use std::time::Instant;
    with_test_state(|root, state| {
        let id = ManagedAgentId::from_str("fixture-empty").unwrap();
        for size in [100, 500, 1000] {
            let mut source_bytes = 0;
            for i in 0..size {
                let path = root.join(format!(".synthetic/skills/skill-{i}"));
                std::fs::create_dir_all(&path).unwrap();
                let body = format!("---\nname: skill-{i}\ndescription: Synthetic\n---\n");
                source_bytes += body.len();
                std::fs::write(path.join("SKILL.md"), body).unwrap();
            }
            let mut times = vec![];
            for _ in 0..20 {
                let start = Instant::now();
                let vm = state.agent_command_catalog(&id, root).unwrap().unwrap();
                times.push(start.elapsed().as_micros());
                assert!(
                    serde_json::to_value(vm).unwrap()["skillCommands"]
                        .as_array()
                        .unwrap()
                        .len()
                        >= size.min(512)
                );
            }
            times.sort();
            eprintln!(
                "skills={size} header_bytes={source_bytes} p95_us={}",
                times[18]
            );
        }
    });
}

#[test]
#[ignore = "explicit release benchmark"]
fn demand_catalog_write_benchmark() {
    with_test_state(|root, state| {
        let id = ManagedAgentId::from_str("fixture-empty").unwrap();
        let counters = Arc::new(AtomicUsize::new(0));
        let seen = counters.clone();
        state.set_agent_command_update(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        for size in [1, 256] {
            let items = (0..if size == 1 { 8 } else { 512 })
                .map(|i| AcpCommandItem {
                    name: format!("command-{i}"),
                    description: "Synthetic".into(),
                    input_hint: None,
                    skill_source: None,
                })
                .collect::<Vec<_>>();
            let vm = state
                .record_agent_commands(&id, root, items.clone())
                .unwrap();
            for n in 1..size {
                let mut copy = vm.clone();
                copy.project_id = format!("other-{n}");
                Arc::make_mut(&mut *state.agent_command_catalogs.lock().unwrap())
                    .insert(format!("other-{n}"), Arc::new(copy));
            }
            let mut next = items.clone();
            next[0].description = "Changed".into();
            let events = counters.load(Ordering::SeqCst);
            let now = std::time::Instant::now();
            state
                .record_agent_commands(&id, root, next.clone())
                .unwrap();
            let elapsed = now.elapsed().as_micros();
            let path = GoldBandPaths::new(root.to_owned()).agent_command_catalogs_file();
            let metadata = std::fs::metadata(&path).unwrap();
            let bytes = metadata.len();
            let original = std::fs::read(&path).unwrap();
            let same = std::time::Instant::now();
            state
                .record_agent_commands(&id, root, next.clone())
                .unwrap();
            let same_us = same.elapsed().as_micros();
            // The real observer already carries a verified launch and workspace.
            // Record this path separately from the fixture's resolve + readback.
            let scope = Scope::new(&vm.project_id, root);
            let generation = current_agent_launch_generation(&id, &vm.config_fingerprint).unwrap();
            let direct = std::time::Instant::now();
            let outcome = state
                .publish_commands(
                    &id,
                    &scope,
                    &vm.config_fingerprint,
                    generation,
                    next,
                    |_| true,
                )
                .unwrap();
            let direct_us = direct.elapsed().as_micros();
            assert!(matches!(outcome, Outcome::Unchanged));
            assert_eq!(
                std::fs::metadata(&path).unwrap().modified().unwrap(),
                metadata.modified().unwrap()
            );
            assert!(std::fs::read(&path).unwrap() == original);
            let count = counters.load(Ordering::SeqCst) - events;
            eprintln!(
                "catalogs={size} bytes={bytes} micros={elapsed} same_us={same_us} direct_same_us={direct_us} events={count}"
            );
            assert_eq!(count, 1);
        }
    });
}

#[test]
#[ignore = "explicit release benchmark of contending catalog publishers"]
fn demand_catalog_contention_benchmark() {
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let state = test_state(root);
        let scope = Scope::new(&project_id(root), root);
        let items = (0..512)
            .map(|i| AcpCommandItem {
                name: format!("command-{i}"),
                description: "Synthetic".into(),
                input_hint: None,
                skill_source: None,
            })
            .collect::<Vec<_>>();
        let publishers = (0..4)
            .map(|n| {
                let id: ManagedAgentId = format!("publisher-{n}").parse().unwrap();
                state
                    .context
                    .lock()
                    .unwrap()
                    .config
                    .agents
                    .insert(id.clone(), fixture(root, "empty"));
                let row = state
                    .record_agent_commands(&id, root, items.clone())
                    .unwrap();
                let generation =
                    current_agent_launch_generation(&id, &row.config_fingerprint).unwrap();
                (id, row, generation)
            })
            .collect::<Vec<_>>();
        {
            let mut snapshot = state.agent_command_catalogs.lock().unwrap();
            for n in publishers.len()..256 {
                let mut row = publishers[0].1.clone();
                row.project_id = format!("other-{n}");
                Arc::make_mut(&mut *snapshot).insert(row.project_id.clone(), Arc::new(row));
            }
        }
        eprintln!("contention_begin");
        for round in 0..5 {
            let ready = std::sync::Barrier::new(publishers.len());
            std::thread::scope(|threads| {
                let (ready, state, scope) = (&ready, &state, &scope);
                for (id, row, generation) in &publishers {
                    threads.spawn(move || {
                        let mut next = row.acp_commands.clone();
                        next[0].description = format!("round-{round}");
                        ready.wait();
                        let result = state
                            .publish_commands(
                                id,
                                scope,
                                &row.config_fingerprint,
                                *generation,
                                next,
                                |_| true,
                            )
                            .unwrap();
                        assert!(matches!(result, Outcome::Updated));
                    });
                }
            });
            let rows =
                read_json::<Vec<AcpCommandCatalog>>(&paths.agent_command_catalogs_file()).unwrap();
            assert_eq!(rows.len(), 256);
            for (id, _, _) in &publishers {
                assert!(rows.iter().any(|row| {
                    row.agent_type == id.as_str()
                        && row.project_id == scope.project
                        && row.acp_commands[0].description == format!("round-{round}")
                }));
            }
        }
        eprintln!("contention_end");
    });
}

#[test]
fn batch4_selection_doctor_and_commands_belong_to_the_selected_workspace() {
    use tauri::Manager;
    with_test_state(|root, state| {
        let id: ManagedAgentId = "fixture-secondary-cwd".parse().unwrap();
        let workspaces = scope(root);
        let second = root.join("other");
        let registered = GoldBandPaths::new(root.to_owned()).user_state_file();
        assert!(registered.starts_with(root));
        write_json(&registered, &workspaces).unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "cwd"));
        let desktop = tauri::test::mock_app();
        desktop.manage(state);
        let state = desktop.state::<DesktopState>();
        let (tx, rx) = std::sync::mpsc::channel();
        let app =
            state
                .app()
                .unwrap()
                .with_agent_selection(Arc::new(move |agent, result, paths| {
                    tx.send((agent, result, paths.clone())).unwrap();
                }));
        let selected = app.with_repo_root(second.clone(), app.config.clone());
        selected.resolve_selected_agent_launch(id.as_str()).unwrap();
        let (agent, launch, scope) = rx.try_recv().unwrap();
        let outcome = tauri::async_runtime::block_on(DesktopState::probe(
            desktop.handle().clone(),
            agent,
            Reason::Selection,
            "selection-cwd".into(),
            None,
            Some(scope.project_id),
            Some(scope.repo_root.to_string()),
            Some(launch),
        ));
        assert!(matches!(outcome, Outcome::Updated), "{outcome:?}");
        let trace = std::fs::read_to_string(root.join("counter.jsonl")).unwrap();
        assert!(
            trace.contains(&serde_json::to_string(second.as_str()).unwrap()),
            "{trace}"
        );
        let here = Scope::new(&project_id(root), root);
        let other = Scope::new(&project_id(&second), &second);
        assert_eq!(
            state
                .read_agent_catalog(&id, &other, false)
                .unwrap()
                .acp_commands,
            Some(vec![])
        );
        assert!(
            state
                .read_agent_catalog(&id, &here, false)
                .unwrap()
                .acp_commands
                .is_none()
        );
    });
}

#[test]
fn batch4_withdrawing_the_selected_workspace_during_doctor_prevents_publication() {
    use std::time::{Duration, Instant};
    use tauri::Manager;
    with_test_state(|root, state| {
        let id: ManagedAgentId = "fixture-withdrawn-workspace".parse().unwrap();
        let workspaces = scope(root);
        let second = root.join("other");
        let app = state.app().unwrap();
        app.with_state(|registry| {
            registry.conversation_workspaces = workspaces.conversation_workspaces;
            (true, ())
        })
        .unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "hold-session"));
        let desktop = tauri::test::mock_app();
        desktop.manage(state);
        let state = desktop.state::<DesktopState>();
        let ctx = state.context().unwrap();
        let selected = ctx.app().with_repo_root(second.clone(), ctx.config.clone());
        let launch = selected.resolve_agent_launch(id.as_str()).unwrap();
        let request = tauri::async_runtime::spawn(DesktopState::probe(
            desktop.handle().clone(),
            id.clone(),
            Reason::Selection,
            "withdrawal".into(),
            None,
            Some(selected.paths.project_id.clone()),
            Some(second.to_string()),
            Some(Ok(launch)),
        ));
        let counter = root.join("counter.jsonl");
        let until = Instant::now() + Duration::from_secs(15);
        while !std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .contains("session/new")
        {
            assert!(Instant::now() < until, "Doctor never reached session/new");
            std::thread::sleep(Duration::from_millis(10));
        }
        app.with_state(|registry| {
            registry
                .conversation_workspaces
                .retain(|e| e.project_id != selected.paths.project_id);
            (true, ())
        })
        .unwrap();
        std::fs::write(root.join("counter.jsonl.release"), []).unwrap();
        let outcome = tauri::async_runtime::block_on(request).unwrap();
        assert!(matches!(outcome, Outcome::Superseded), "{outcome:?}");
        assert!(!state.agent_diagnostics.lock().unwrap().contains_key(&id));
        assert!(
            !state
                .agent_command_catalogs
                .lock()
                .unwrap()
                .values()
                .any(|row| row.agent_type == id.as_str())
        );
        assert!(!app.paths.agent_diagnostics_file().exists());
    });
}

#[test]
fn batch4_changed_successful_launch_fences_old_health_when_reset_staging_fails() {
    use tauri::Manager;
    super::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let id: ManagedAgentId = "fixture-staging-change".parse().unwrap();
        let mut context = test_state(root).context().unwrap();
        context
            .config
            .agents
            .insert(id.clone(), fixture(root, "empty"));
        let previous = context.app().resolve_agent_launch(id.as_str()).unwrap();
        let original = activate_agent_launch(&id, Some(&previous.fingerprint));
        let previous = context.app().resolve_agent_launch(id.as_str()).unwrap();
        let health = crate::onboarding::setup_diagnostic(
            previous.fingerprint.clone(),
            serde_json::json!({}),
        );
        let file = paths.agent_diagnostics_file();
        write_json(&file, &BTreeMap::from([(id.clone(), health)])).unwrap();
        let agent = context.config.agents.get_mut(&id).unwrap();
        agent.executable_path = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let desktop = tauri::test::mock_app();
        desktop.manage(DesktopState::new(context));
        let state = desktop.state::<DesktopState>();
        state.ensure_agent_command_catalogs_loaded();
        let (tx, rx) = std::sync::mpsc::channel();
        let app = state
            .app()
            .unwrap()
            .with_agent_selection(Arc::new(move |_, result, _| {
                tx.send(result).unwrap();
            }));
        let new = app.resolve_selected_agent_launch(id.as_str()).unwrap();
        assert_ne!(new.fingerprint, previous.fingerprint);
        assert_eq!(
            current_agent_launch_generation(&id, &previous.fingerprint),
            Some(original)
        );
        let parent = file.parent().unwrap();
        assert!(parent.starts_with(root) && parent != root);
        let saved = root.join("saved-observations");
        std::fs::rename(parent, &saved).unwrap();
        std::fs::write(parent, b"prevent temporary file creation").unwrap();
        let outcome = tauri::async_runtime::block_on(DesktopState::probe(
            desktop.handle().clone(),
            id.clone(),
            Reason::Selection,
            "selection-staging".into(),
            None,
            Some(app.paths.project_id.clone()),
            Some(root.to_string()),
            Some(rx.try_recv().unwrap()),
        ));
        std::fs::remove_file(parent).unwrap();
        std::fs::rename(saved, parent).unwrap();
        assert!(
            matches!(&outcome, Outcome::Failed { error } if error.code == "agent.observation-write-failed"),
            "{outcome:?}"
        );
        assert_eq!(
            current_agent_launch_generation(&id, &previous.fingerprint),
            None
        );
        assert!(!state.agent_diagnostics().unwrap().contains_key(&id));
        assert!(!previous.is_current_request(&app.config.agents[&id], false, false));
        assert!(!root.join("counter.jsonl").exists());
    });
}

#[test]
fn selection_scope_sends_the_absolute_workspace_path_to_the_adapter() {
    use tauri::{Listener, Manager};

    with_test_state(|root, state| {
        let id: ManagedAgentId = "fixture-probe-cwd".parse().unwrap();
        let directory = root.join("MixedCase");
        std::fs::create_dir(&directory).unwrap();
        let cwd = directory.join("..");
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "cwd"));
        let launch = state
            .app()
            .unwrap()
            .resolve_agent_launch(id.as_str())
            .unwrap();
        activate_agent_launch(&id, Some(&launch.fingerprint));
        state.agent_diagnostics.lock().unwrap().insert(
            id.clone(),
            crate::onboarding::setup_diagnostic(launch.fingerprint, serde_json::json!({})),
        );
        let app = tauri::test::mock_app();
        let (tx, rx) = std::sync::mpsc::channel::<serde_json::Value>();
        app.listen(
            crate::commands::AGENT_COMMANDS_UPDATED_EVENT,
            move |event| {
                tx.send(serde_json::from_str(event.payload()).unwrap())
                    .unwrap();
            },
        );
        let handle = app.handle().clone();
        state.set_agent_command_update(move |update| {
            crate::commands::emit_agent_commands_updated(&handle, update);
        });
        app.manage(state);
        let outcome = tauri::async_runtime::block_on(DesktopState::probe(
            app.handle().clone(),
            id.clone(),
            Reason::Menu,
            "command-cwd".into(),
            None,
            Some(project_id(root)),
            Some(cwd.to_string()),
            None,
        ));
        let state = app.state::<DesktopState>();
        // Release the mock handle captured by the desktop's callback.
        state.agent_command_update.lock().unwrap().take();
        assert!(matches!(outcome, Outcome::Updated), "{outcome:?}");
        let trace = std::fs::read_to_string(root.join("counter.jsonl")).unwrap();
        assert!(
            trace.contains(&serde_json::to_string(cwd.as_str()).unwrap()),
            "{trace}"
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            serde_json::json!({
                "agentType": id.as_str(), "projectId": project_id(root), "workspacePath": cwd
            })
        );
        let scope = state.command_scope(Some(&project_id(root)), root).unwrap();
        assert_eq!(
            state
                .read_agent_catalog(&id, &scope, false)
                .unwrap()
                .acp_commands,
            Some(vec![])
        );
    });
}

#[test]
fn demand_hundred_real_requests_and_skill_edits_spawn_one_adapter() {
    with_async_test_state(async |root, state| {
        let id: ManagedAgentId = "fixture-hundred".parse().unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "empty"));
        let held = state.agent_diagnostic_guard(&id).unwrap();
        let callers = (0..100)
            .map(|n| {
                state
                    .start_test_probe(&id, Reason::Manual, Target::Health, &n.to_string())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        drop(held);
        for ticket in callers {
            assert!(matches!(ticket.wait().await, Outcome::Updated));
        }
        assert_eq!(counts(root), (1, 1));
        let scope = Scope::new(&project_id(root), root);
        let path = GoldBandPaths::new(root.to_owned()).agent_command_catalogs_file();
        let first = std::fs::metadata(&path).unwrap().modified().unwrap();
        let contents = std::fs::read(&path).unwrap();
        let initial = state.read_agent_catalog(&id, &scope, false).unwrap();
        assert_eq!(initial.acp_commands, Some(vec![]));
        let skill = root.join(".synthetic/skills/local/SKILL.md");
        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        for description in ["First", "Second", "Third"] {
            std::fs::write(
                &skill,
                format!("---\nname: local\ndescription: {description}\n---\n"),
            )
            .unwrap();
            let view = state.read_agent_catalog(&id, &scope, true).unwrap();
            assert!(
                view.skill_commands
                    .iter()
                    .any(|c| c.name == "local" && c.description == description)
            );
            assert_eq!(view.updated_at, initial.updated_at);
            assert!(matches!(
                state.start_test_probe(&id, Reason::Menu, Target::Commands(scope.clone()), "menu"),
                Err(Outcome::Unchanged)
            ));
        }
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), first);
        assert_eq!(std::fs::read(path).unwrap(), contents);
        assert_eq!(counts(root), (1, 1));
    });
}

#[test]
fn demand_missing_commands_cool_down_but_manual_retry_is_independent() {
    with_async_test_state(async |root, state| {
        let id: ManagedAgentId = "fixture-cooldown".parse().unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "silent"));
        let target = Target::Commands(Scope::new(&project_id(root), root));
        let health = state
            .start_test_probe(&id, Reason::Manual, Target::Health, "health")
            .unwrap();
        assert!(matches!(health.wait().await, Outcome::Updated));
        let time = state.agent_diagnostics().unwrap()[&id].checked_at.clone();
        for (request, reason) in [
            ("auto", Reason::Menu),
            ("retry", Reason::Retry),
            ("auto-2", Reason::Menu),
        ] {
            let result = state
                .start_test_probe(&id, reason, target.clone(), request)
                .unwrap()
                .wait()
                .await;
            if reason == Reason::Retry {
                assert!(matches!(result, Outcome::Missing));
            } else {
                assert!(matches!(result, Outcome::Skipped));
            }
        }
        assert_eq!(counts(root), (2, 2));
        assert_eq!(state.agent_diagnostics().unwrap()[&id].checked_at, time);
        assert!(
            state
                .agent_command_catalog(&id, root)
                .unwrap()
                .unwrap()
                .updated_at
                .is_none()
        );
    });
}

#[test]
fn demand_command_persist_failure_does_not_erase_health() {
    with_async_test_state(async |root, state| {
        let id: ManagedAgentId = "fixture-write".parse().unwrap();
        state
            .context
            .lock()
            .unwrap()
            .config
            .agents
            .insert(id.clone(), fixture(root, "empty"));
        let path = GoldBandPaths::new(root.to_owned()).agent_command_catalogs_file();
        std::fs::create_dir_all(&path).unwrap();
        let health = state
            .start_test_probe(&id, Reason::Manual, Target::Health, "health")
            .unwrap();
        assert!(matches!(health.wait().await, Outcome::Updated));
        let target = Target::Commands(Scope::new(&project_id(root), root));
        let request = state
            .start_test_probe(&id, Reason::Retry, target.clone(), "retry")
            .unwrap();
        assert!(
            matches!(request.wait().await,Outcome::Failed{error} if error.code=="agent.observation-write-failed")
        );
        assert!(state.agent_diagnostics().unwrap()[&id].available);
        assert!(state.agent_command_catalogs.lock().unwrap().is_empty());
        std::fs::remove_dir(path).unwrap();
        let request = state
            .start_test_probe(&id, Reason::Retry, target, "retry")
            .unwrap();
        assert!(matches!(request.wait().await, Outcome::Updated));
        assert_eq!(counts(root), (3, 3));
    });
}

#[test]
fn model_unavailable_before_diagnosis_returns_the_localized_acp_code() {
    with_async_test_state(async |root, state| {
        let id: ManagedAgentId = "fixture-empty".parse().unwrap();
        let outcome = state.start_test_probe(
            &id,
            Reason::Model,
            Target::Model("missing".into()),
            "model-unavailable",
        );
        let Err(Outcome::Failed { error }) = outcome else {
            panic!("a model request without a healthy launch must terminate before execution")
        };
        assert_eq!(error.code, "acp.model-config-unavailable");
        assert!(!root.join("counter.jsonl").exists());
    });
}

#[test]
fn model_unavailable_from_a_healthy_adapter_preserves_the_acp_code() {
    with_async_test_state(async |root, state| {
        let id: ManagedAgentId = "fixture-empty".parse().unwrap();
        let health = state
            .start_test_probe(&id, Reason::Manual, Target::Health, "health")
            .unwrap();
        assert!(matches!(health.wait().await, Outcome::Updated));
        let model = state
            .start_test_probe(&id, Reason::Model, Target::Model("missing".into()), "model")
            .unwrap();
        let outcome = model.wait().await;
        let Outcome::Failed { error } = outcome else {
            panic!("expected a model discovery error, got {outcome:?}");
        };
        assert_eq!(error.code, "acp.model-config-unavailable");
        assert!(state.agent_diagnostics().unwrap()[&id].available);
        assert_eq!(counts(root), (2, 2));
    });
}

#[test]
fn selection_launch_failure_revokes_health_when_diagnostic_waiters_are_full() {
    check_selection_launch(SelectionInterleave::WaitersFull);
}

#[test]
fn selection_launch_failure_revokes_health_when_reset_staging_fails() {
    check_selection_launch(SelectionInterleave::ResetStagingFailure { manual: false });
}

#[test]
fn selection_launch_manual_failure_revokes_health_when_reset_staging_fails() {
    check_selection_launch(SelectionInterleave::ResetStagingFailure { manual: true });
}

#[test]
fn selection_launch_uninstall_outweighs_late_success_from_an_earlier_doctor() {
    check_selection_launch(SelectionInterleave::EarlierDoctor);
}
