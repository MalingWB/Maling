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
            cwd_scope: scope.cwd.clone(),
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
            cwd_scope: scope.cwd.clone(),
            config_fingerprint: "test-creation".into(),
            acp_commands: (0..512)
                .map(|n| AcpCommandItem {
                    name: format!("command-{n}"),
                    description: "Synthetic".into(),
                    input_hint: None,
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
