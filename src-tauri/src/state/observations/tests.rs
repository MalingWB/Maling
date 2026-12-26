use super::*;
use std::sync::mpsc;
use std::time::Duration;

const FINGERPRINT: &str = "synthetic";

// Pause only the publishing thread at filesystem resolution. A local project
// can then reproduce the lock contention of a slow share without any network.
thread_local! {
    static DIRECTORY_CHECK: std::cell::RefCell<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn normalize_workspace_path(path: &Utf8Path) -> String {
    if let Some((ready, release)) = DIRECTORY_CHECK.take() {
        ready.send(()).unwrap();
        release.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    gold_band::storage::normalize_workspace_path(path)
}

fn fixture(root: &Utf8Path, name: &str) -> (DesktopState, LiveKey) {
    assert!(
        GoldBandPaths::new(root.to_owned())
            .agent_diagnostics_file()
            .starts_with(root)
    );
    let id: ManagedAgentId = name.parse().unwrap();
    let mut config = RuntimeConfig::default();
    let agent = config.agents.values().next().unwrap().clone();
    config.agents = BTreeMap::from([(id.clone(), agent)]);
    let state = DesktopState::new(DesktopContext {
        repo_root: root.to_owned(),
        config,
        recent_workspaces: vec![],
        needs_workspace: false,
        connection_mcp_endpoint: None,
    });
    let scope = state.command_scope(Some(&project_id(root)), root).unwrap();
    let generation = activate_agent_launch(&id, Some(FINGERPRINT));
    (state, LiveKey(id, generation, Target::Commands(scope)))
}

fn synthetic_doctor() -> ProviderDoctorProbe {
    ProviderDoctorProbe {
        doctor: DoctorResult {
            available: true,
            error: None,
            capabilities: Some(serde_json::json!({
                "configOptions": [
                    { "id": "model", "category": "model", "currentValue": "sample",
                      "options": [{ "value": "sample" }] },
                    { "id": "context", "category": "model_config", "options": [{ "value": "1m" }] }
                ]
            })),
        },
        config_fingerprint: None,
        commands: Ok(None),
    }
}

#[test]
fn observation_publication_reset_stages_all_domains_and_rebases_without_losing_updates() {
    crate::state::tests::with_isolated_home(|paths| {
        let (state, key) = fixture(&paths.repo_root, "publication-reset");
        let id = &key.0;
        let other: ManagedAgentId = "publication-retained".parse().unwrap();
        let row = |agent: &ManagedAgentId| AcpCommandCatalog {
            agent_type: agent.as_str().into(),
            project_id: paths.project_id.clone(),
            cwd_scope: paths.repo_root.to_string(),
            config_fingerprint: FINGERPRINT.into(),
            acp_commands: commands(agent.as_str()),
            updated_at: "2Z".into(),
        };
        state.agent_diagnostics.lock().unwrap().insert(
            id.clone(),
            ProviderDiagnosticSnapshot {
                config_fingerprint: Some(FINGERPRINT.into()),
                available: true,
                error: None,
                checked_at: "1Z".into(),
                capabilities: None,
            },
        );
        state.agent_model_catalogs.lock().unwrap().insert(
            id.clone(),
            AgentModelCatalogs {
                config_fingerprint: FINGERPRINT.into(),
                catalogs: Default::default(),
            },
        );
        let files = [
            paths.agent_command_catalogs_file(),
            paths.agent_diagnostics_file(),
            paths.agent_model_catalogs_file(),
        ];
        let parent = files[0].parent().unwrap();
        std::fs::create_dir_all(parent).unwrap();
        let count = || std::fs::read_dir(parent).unwrap().count();
        let initial = count();
        std::thread::scope(|threads| {
            // Pause the worker at snapshot acquisition. Holding the commit
            // guard must not prevent it from syncing all three candidates.
            let mut catalogs = state.agent_command_catalogs.lock().unwrap();
            Arc::make_mut(&mut *catalogs).insert("old".into(), Arc::new(row(id)));
            let (ready, waiting) = mpsc::channel();
            let state = &state;
            let worker = threads.spawn(move || {
                let (_guard, reset) = state
                    .observation_change_guard(id, paths, || {
                        ready.send(()).unwrap();
                        true
                    })
                    .unwrap();
                state
                    .reset_agent_observations_at(id, paths, reset.unwrap())
                    .unwrap();
            });
            waiting.recv_timeout(Duration::from_secs(3)).unwrap();
            let start = std::time::Instant::now();
            let guard = loop {
                if let Ok(guard) = state.agent_config_diagnostic_commit_lock.try_lock() {
                    break guard;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "preparation retained commit lock"
                );
                std::thread::yield_now();
            };
            drop(catalogs);
            while count() < initial + 3 && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let staged = count() - initial;
            let visible = files.iter().any(|f| f.exists());
            let version = current_agent_launch_generation(id, FINGERPRINT);
            // A different Agent publishes while the invalidation is staged.
            let mut catalogs = state.agent_command_catalogs.lock().unwrap();
            Arc::make_mut(&mut *catalogs).insert("new".into(), Arc::new(row(&other)));
            prepare_file(&files[0], &catalogs)
                .unwrap()
                .persist(&files[0])
                .unwrap();
            drop(catalogs);
            drop(guard);
            worker.join().unwrap();
            assert_eq!(staged, 3);
            assert!(!visible);
            assert_eq!(version, Some(key.1));
        });
        let saved: Vec<AcpCommandCatalog> = read_json(&files[0]).unwrap();
        assert_eq!(saved, vec![row(&other)]);
        assert_eq!(state.agent_command_catalogs.lock().unwrap().len(), 1);
        for path in &files[1..] {
            assert_eq!(
                read_json::<serde_json::Value>(path).unwrap(),
                serde_json::json!({})
            );
        }
        assert_eq!(count(), initial + 3);
        assert_eq!(current_agent_launch_generation(id, FINGERPRINT), None);
    });
}

#[test]
fn observation_publication_prepares_health_and_models_without_commit_lock_then_merges() {
    crate::state::tests::with_isolated_home(|paths| {
        check_prepares_health_and_models_without_commit_lock_then_merges(&paths.repo_root)
    });
}

fn check_prepares_health_and_models_without_commit_lock_then_merges(root: &Utf8Path) {
    let (state, first) = fixture(root, "publication-health-a");
    let second: ManagedAgentId = "publication-health-b".parse().unwrap();
    {
        let mut ctx = state.context.lock().unwrap();
        let agent = ctx.config.agents.get_mut(&first.0).unwrap();
        agent.adapter.command = "node".into();
        let agent = agent.clone();
        ctx.config.agents.insert(second.clone(), agent);
    }
    let ids = [first.0, second];
    let paths = state.app().unwrap().paths;
    let health = paths.agent_diagnostics_file();
    let models = paths.agent_model_catalogs_file();
    let parent = health.parent().unwrap();
    std::fs::create_dir_all(parent).unwrap();
    let baseline = std::fs::read_dir(parent).unwrap().count();
    std::thread::scope(|threads| {
        let (ready, waiting) = mpsc::channel();
        let mut release = Vec::new();
        for id in &ids {
            let (signal, proceed) = mpsc::channel();
            release.push(signal);
            let ready = ready.clone();
            let state = &state;
            threads.spawn(move || {
                state
                    .refresh_agent_diagnostic_with_probe(id, |_, _| {
                        ready.send(()).unwrap();
                        proceed.recv().unwrap();
                        Ok(synthetic_doctor())
                    })
                    .unwrap();
            });
        }
        drop(ready);
        for _ in &ids {
            waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        let guard = state.agent_config_diagnostic_commit_guard().unwrap();
        for signal in release {
            signal.send(()).unwrap();
        }
        // Both workers have the same empty base. They must prepare their two
        // files each before acquiring the guard, then rebase the second pair.
        let started = std::time::Instant::now();
        let prepared = loop {
            let count = std::fs::read_dir(parent).unwrap().count();
            if count == baseline + 4 || started.elapsed() >= Duration::from_secs(3) {
                break count;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let visible = health.exists() || models.exists();
        drop(guard);
        assert_eq!(prepared, baseline + 4);
        assert!(!visible);
    });
    let saved: BTreeMap<ManagedAgentId, AgentDiagnosticState> = read_json(&health).unwrap();
    let catalogs: BTreeMap<ManagedAgentId, AgentModelCatalogs> = read_json(&models).unwrap();
    assert_eq!(saved, *state.agent_diagnostics.lock().unwrap());
    assert_eq!(catalogs, *state.agent_model_catalogs.lock().unwrap());
    for id in ids {
        assert!(saved[&id].available);
        assert!(catalogs[&id].catalogs.contains_key("sample"));
    }
    assert_eq!(std::fs::read_dir(parent).unwrap().count(), baseline + 2);
}

#[test]
fn observation_publication_model_failure_preserves_saved_health() {
    crate::state::tests::with_isolated_home(|paths| {
        check_model_failure_preserves_saved_health(&paths.repo_root)
    });
}

fn check_model_failure_preserves_saved_health(root: &Utf8Path) {
    let (state, key) = fixture(root, "publication-model-failure");
    state
        .context
        .lock()
        .unwrap()
        .config
        .agents
        .get_mut(&key.0)
        .unwrap()
        .adapter
        .command = "node".into();
    let paths = state.app().unwrap().paths;
    std::fs::create_dir_all(paths.agent_model_catalogs_file()).unwrap();
    let result = state.refresh_agent_diagnostic_with_probe(&key.0, |_, _| Ok(synthetic_doctor()));
    assert!(result.is_err());
    let rows: BTreeMap<ManagedAgentId, AgentDiagnosticState> =
        read_json(&paths.agent_diagnostics_file()).unwrap();
    assert_eq!(rows, *state.agent_diagnostics.lock().unwrap());
    assert!(rows[&key.0].available);
    assert!(
        !state
            .agent_model_catalogs
            .lock()
            .unwrap()
            .contains_key(&key.0)
    );
}

fn commands(name: &str) -> Vec<AcpCommandItem> {
    vec![AcpCommandItem {
        name: name.into(),
        description: "Synthetic".into(),
        input_hint: None,
        skill_source: None,
    }]
}

fn live(items: Vec<AcpCommandItem>) -> Candidate {
    Candidate {
        fingerprint: FINGERPRINT.into(),
        value: Value::Commands(items),
        valid: Arc::new(|| true),
    }
}

#[test]
fn selection_launch_workspace_io_does_not_block_other_agent_commits() {
    crate::state::tests::with_isolated_home(|paths| {
        let (state, key) = fixture(&paths.repo_root, "publication-slow-directory");
        let Target::Commands(scope) = &key.2 else {
            unreachable!()
        };
        std::thread::scope(|threads| {
            let (ready, waiting) = mpsc::channel();
            let (release, proceed) = mpsc::channel();
            let state = &state;
            let worker = threads.spawn(move || {
                DIRECTORY_CHECK.set(Some((ready, proceed)));
                state
                    .publish_commands(&key.0, scope, FINGERPRINT, key.1, commands("ok"), |_| true)
                    .unwrap()
            });
            waiting.recv_timeout(Duration::from_secs(10)).unwrap();
            let locks = (
                state.agent_config_diagnostic_commit_lock.try_lock().is_ok(),
                state.context.try_lock().is_ok(),
            );
            release.send(()).unwrap();
            assert!(matches!(worker.join().unwrap(), Outcome::Updated));
            assert_eq!(locks, (true, true), "commit and context lock availability");
        });
    });
}

#[test]
fn observation_publication_atomic_against_admission() {
    crate::state::tests::with_isolated_home(|paths| {
        check_atomic_against_admission(&paths.repo_root)
    });
}

fn check_atomic_against_admission(root: &Utf8Path) {
    let (state, key) = fixture(root, "publication-race");
    let Target::Commands(scope) = &key.2 else {
        unreachable!()
    };
    let calls = std::cell::Cell::new(0);
    let superseded = std::cell::Cell::new(false);
    let result = state
        .publish_commands(&key.0, scope, FINGERPRINT, key.1, commands("old"), |_| {
            let snapshot = !superseded.get();
            calls.set(calls.get() + 1);
            // Interleave an empty notification immediately after the last
            // eligibility snapshot, before either file or memory becomes visible.
            if calls.get() == 2
                && let Ok(mut queue) = state.live_observations.try_lock()
            {
                queue.push(key.clone(), live(vec![])).unwrap();
                superseded.set(true);
            }
            snapshot
        })
        .unwrap();
    assert_eq!(calls.get(), 2);
    assert!(!superseded.get() || matches!(result, Outcome::Superseded));
    assert!(state.live_observations.try_lock().is_ok());
}

#[test]
fn observation_publication_same_and_empty_displace_doctor_without_cancelling_health() {
    crate::state::tests::with_isolated_home(|paths| {
        tauri::async_runtime::block_on(
            check_same_and_empty_displace_doctor_without_cancelling_health(&paths.repo_root),
        )
    });
}

async fn check_same_and_empty_displace_doctor_without_cancelling_health(root: &Utf8Path) {
    let (state, key) = fixture(root, "publication-doctor");
    let Target::Commands(scope) = &key.2 else {
        unreachable!()
    };
    let previous = commands("trusted");
    let publish = |items| {
        state
            .publish_commands(&key.0, scope, FINGERPRINT, key.1, items, |_| true)
            .unwrap()
    };
    assert!(matches!(publish(previous.clone()), Outcome::Updated));
    let received = Arc::new(AtomicUsize::new(0));
    let events = received.clone();
    state.set_agent_command_update(move |_| {
        events.fetch_add(1, Ordering::SeqCst);
    });
    for (index, items) in [previous, vec![]].into_iter().enumerate() {
        let (started, blocked) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let runs = &state.agent_diagnostic_runs;
        let probe = |target| probes::Key {
            agent: key.0.clone(),
            generation: key.1,
            target,
        };
        let health = runs.request(
            probe(Target::Health),
            scope.clone(),
            "health".into(),
            true,
            move |control| {
                started.send(control).unwrap();
                released.recv().unwrap();
                probes::Report {
                    primary: Outcome::Updated,
                    commands: Outcome::Superseded,
                }
            },
        );
        let control = blocked.recv_timeout(Duration::from_secs(3)).unwrap();
        let menu = runs.request(
            probe(key.2.clone()),
            scope.clone(),
            "menu".into(),
            false,
            |_| unreachable!(),
        );
        assert!(state.accept_live(key.clone(), live(items.clone())).unwrap());
        assert!(control.current());
        assert!(!control.commands_current());
        assert!(matches!(menu.wait().await, Outcome::Superseded));
        let (bound, seq, value) = state.live_observations.lock().unwrap().pop().unwrap();
        let result = state.commit_live(&bound, seq, value).unwrap();
        assert!(matches!(
            (index, result),
            (0, Outcome::Unchanged) | (1, Outcome::Updated)
        ));
        assert!(state.live_observations.lock().unwrap().pop().is_none());
        let late = state
            .publish_commands(&key.0, scope, FINGERPRINT, key.1, commands("late"), |_| {
                control.commands_current()
            })
            .unwrap();
        assert!(matches!(late, Outcome::Superseded));
        release.send(()).unwrap();
        assert!(matches!(health.wait().await, Outcome::Updated));
        let vm = state.read_agent_catalog(&key.0, scope, false).unwrap();
        assert_eq!(vm.acp_commands, Some(items));
        assert_eq!(received.load(Ordering::SeqCst), index);
    }
}

#[test]
fn observation_publication_discards_stale_generation_and_out_of_order_session() {
    crate::state::tests::with_isolated_home(|paths| {
        check_discards_stale_generation_and_out_of_order_session(&paths.repo_root)
    });
}

fn check_discards_stale_generation_and_out_of_order_session(root: &Utf8Path) {
    let (state, key) = fixture(root, "publication-stale");
    let Target::Commands(scope) = &key.2 else {
        unreachable!()
    };
    assert!(
        state
            .accept_live(key.clone(), live(commands("old")))
            .unwrap()
    );
    let (bound, seq, first) = state.live_observations.lock().unwrap().pop().unwrap();
    for _ in 0..100 {
        assert!(
            !state
                .accept_live(key.clone(), live(commands("new")))
                .unwrap()
        );
    }
    assert_eq!(state.live_observations.lock().unwrap().pending.len(), 1);
    assert!(matches!(
        state.commit_live(&bound, seq, first).unwrap(),
        Outcome::Superseded
    ));
    let (bound, seq, last) = state.live_observations.lock().unwrap().pop().unwrap();
    assert!(matches!(
        state.commit_live(&bound, seq, last).unwrap(),
        Outcome::Updated
    ));
    let vm = state.read_agent_catalog(&key.0, scope, false).unwrap();
    assert_eq!(vm.acp_commands, Some(commands("new")));
    let mut expired = live(vec![]);
    expired.valid = Arc::new(|| false);
    assert!(!state.accept_live(key.clone(), expired).unwrap());
    assert!(!state.accept_live(key.clone(), live(vec![])).unwrap());
    let (bound, seq, last) = state.live_observations.lock().unwrap().pop().unwrap();
    let current = {
        state.reset_agent_observations(&key.0).unwrap();
        activate_agent_launch(&key.0, Some("changed"));
        state.reset_agent_observations(&key.0).unwrap();
        activate_agent_launch(&key.0, Some(FINGERPRINT))
    };
    assert_ne!(key.1, current);
    assert!(matches!(
        state.commit_live(&bound, seq, last).unwrap(),
        Outcome::Superseded
    ));
    assert_eq!(
        state
            .read_agent_catalog(&key.0, scope, false)
            .unwrap()
            .acp_commands,
        None
    );
    assert!(
        command_catalogs(&state.context().unwrap())
            .lock()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn observation_publication_reconfiguration_releases_full_capacity() {
    crate::state::tests::with_isolated_home(|paths| {
        check_reconfiguration_releases_full_capacity(&paths.repo_root)
    });
}

fn check_reconfiguration_releases_full_capacity(root: &Utf8Path) {
    let (state, key) = fixture(root, "publication-capacity");
    let other = LiveKey("unrelated".parse().unwrap(), key.1, key.2.clone());
    let in_flight = {
        let mut queue = state.live_observations.lock().unwrap();
        for index in 0..DIRECTORY_LIMIT - 1 {
            let scope = Scope::new(&format!("project-{index}"), root);
            let old = LiveKey(key.0.clone(), key.1, Target::Commands(scope));
            queue.push(old, live(vec![])).unwrap();
        }
        queue.push(other.clone(), live(vec![])).unwrap();
        assert!(queue.push(key.clone(), live(vec![])).is_err());
        queue.pop().unwrap()
    };
    let generation = {
        state.reset_agent_observations(&key.0).unwrap();
        activate_agent_launch(&key.0, Some(FINGERPRINT))
    };
    let current = LiveKey(key.0, generation, key.2);
    assert_ne!(generation, key.1);
    // The old in-flight worker is still responsible for draining new work.
    assert!(!state.accept_live(current.clone(), live(vec![])).unwrap());
    let mut queue = state.live_observations.lock().unwrap();
    assert!(!queue.current(&in_flight.0, in_flight.1));
    assert_eq!(queue.latest.len(), 2);
    assert_eq!(queue.pending.len(), 2);
    assert!(queue.pop().unwrap().0 == other);
    assert!(queue.pop().unwrap().0 == current);
}

#[test]
fn observation_publication_rejects_unregistered_workspaces_and_git_aliases() {
    crate::state::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let (state, key) = fixture(root, "publication-scope");
        let other = root.join("unregistered");
        let worktree = root.join("registered");
        std::fs::create_dir_all(&other).unwrap();
        let git = |args: &[&str]| {
            let output = gold_band::process::background_command("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--quiet"]);
        git(&[
            "worktree",
            "add",
            "--orphan",
            "-b",
            "temporary",
            worktree.as_str(),
        ]);
        std::fs::write(
            other.join(".git"),
            format!(
                "gitdir: {}\n",
                root.join(".git").as_str().replace('\\', "/")
            ),
        )
        .unwrap();
        let project = project_id(root);
        assert!(state.command_scope(Some(&project), &worktree).is_ok());
        assert!(state.command_scope(Some(&project), &other).is_err());
        assert!(
            state
                .command_scope(Some(&project_id(&other)), &other)
                .is_err()
        );
        let forged = Scope::new(&project, &other);
        let result = state
            .publish_commands(
                &key.0,
                &forged,
                FINGERPRINT,
                key.1,
                commands("untrusted"),
                |_| true,
            )
            .unwrap();
        assert!(matches!(result, Outcome::Superseded));
        assert!(
            !GoldBandPaths::new(root.to_owned())
                .agent_command_catalogs_file()
                .exists()
        );
    });
}

#[test]
fn observation_publication_merges_concurrent_projects_and_rechecks_registration() {
    crate::state::tests::with_isolated_home(|paths| {
        let root = paths.repo_root.as_path();
        let (state, key) = fixture(root, "publication-projects");
        let Target::Commands(first) = &key.2 else {
            unreachable!()
        };
        let other = root.join("secondary");
        std::fs::create_dir_all(&other).unwrap();
        let app = state.app().unwrap();
        assert!(app.paths.user_state_file().starts_with(root));
        let secondary = project_id(&other);
        app.with_state(|registry| {
            registry
                .conversation_workspaces
                .push(gold_band::config::ConversationWorkspaceEntry {
                    project_id: secondary.clone(),
                    workspace_path: other.to_string(),
                    name: "Synthetic".into(),
                    added_at: current_timestamp(),
                });
            (true, ())
        })
        .unwrap();
        let second = state.command_scope(Some(&secondary), &other).unwrap();
        let start = std::sync::Barrier::new(2);
        let publish = |scope: &Scope, name: &str| {
            start.wait();
            let outcome = state
                .publish_commands(&key.0, scope, FINGERPRINT, key.1, commands(name), |_| true)
                .unwrap();
            assert!(matches!(outcome, Outcome::Updated));
        };
        std::thread::scope(|threads| {
            threads.spawn(|| publish(first, "first"));
            threads.spawn(|| publish(&second, "second"));
        });
        let path = app.paths.agent_command_catalogs_file();
        let rows: Vec<AcpCommandCatalog> = read_json(&path).unwrap();
        assert_eq!(rows.len(), 2);
        for (scope, name) in [(first, "first"), (&second, "second")] {
            let row = rows
                .iter()
                .find(|row| row.project_id == scope.project)
                .unwrap();
            assert_eq!(row.acp_commands, commands(name));
            assert_eq!(
                state
                    .read_agent_catalog(&key.0, scope, false)
                    .unwrap()
                    .acp_commands,
                Some(commands(name))
            );
        }
        // The registration changes between the directory checks and the CAS.
        // Publication must compare against the previously verified path.
        let (_, checked) =
            DesktopState::verify_command_scope(&state.context().unwrap(), Some(&secondary), &other)
                .unwrap();
        app.with_state(|registry| {
            registry.conversation_workspaces[0].workspace_path = root.to_string();
            (true, ())
        })
        .unwrap();
        let result = state
            .publish_in_scope(&key.0, &second, paths, checked, || {
                panic!("changed registration admitted")
            })
            .unwrap();
        assert!(matches!(result, Some(Outcome::Superseded)));
        assert!(state.command_scope(Some(&secondary), root).is_err());
        let before = std::fs::read(&path).unwrap();
        let stale = state
            .publish_commands(&key.0, &second, FINGERPRINT, key.1, vec![], |_| true)
            .unwrap();
        assert!(matches!(stale, Outcome::Superseded));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    });
}
