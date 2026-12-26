//! The real desktop commands and the pool share a process. Each scenario
//! gets its own home and child process so no global gate leaks to other tests.
use super::*;
use crate::state::{DesktopContext, tests::with_isolated_home};
use gold_band::{
    acp::connection::{
        AcpConnectionUnavailable, AdapterConnectionKey, AdapterConnectionManager,
        AdapterConnectionUse, AdapterInitializationData,
    },
    config::{RuntimeConfig, register_desktop_launches},
    storage::{GoldBandPaths, load_settings_file, save_settings_file},
};
use std::{sync::mpsc, time::Instant};

const PROVIDER: &str = "config-barrier";
const OTHER: &str = "config-control";
const WATCHDOG: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Checked,
    Detached,
}

struct Pause {
    stage: Stage,
    reached: mpsc::Sender<()>,
    resume: mpsc::Receiver<()>,
}

static PAUSE: Mutex<Option<Pause>> = Mutex::new(None);

pub(super) fn pause_at(id: &ManagedAgentId, stage: Stage) {
    if id.as_str() != PROVIDER {
        return;
    }
    let pause = PAUSE.lock().unwrap().take_if(|pause| pause.stage == stage);
    if let Some(pause) = pause {
        pause.reached.send(()).unwrap();
        pause
            .resume
            .recv_timeout(WATCHDOG)
            .expect("test never resumed save");
    }
}

struct Fixture {
    app: tauri::App<tauri::test::MockRuntime>,
    root: Utf8PathBuf,
    adapter: AcpAdapterConfig,
}

impl Fixture {
    fn new(paths: &GoldBandPaths) -> Self {
        Self::configured(paths, false)
    }

    fn configured(paths: &GoldBandPaths, block_close: bool) -> Self {
        let root = paths.repo_root.clone();
        let file = paths.user_settings_file();
        assert!(file.starts_with(&root));
        let mut adapter = AcpAdapterConfig {
            command: "node".into(),
            args: vec![
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../tests/fixtures/acp-demand.mjs"
                )
                .into(),
                root.join("counter.jsonl").into_string(),
                "silent".into(),
            ],
            display_name: "Synthetic".into(),
            env: BTreeMap::new(),
        };
        if block_close {
            // Keep the real session/close outstanding until the readers have
            // taken their snapshots. The marker belongs to this isolated home.
            // The raw ACP launcher splits arguments on whitespace. Run a file
            // relative to the workspace so even homes with spaces work.
            let script = "controlled-close.cjs";
            fs::write(
                root.join(script),
                r#"
                const fs = require('node:fs');
                require('node:readline').createInterface({input: process.stdin}).on('line', line => {
                    const frame = JSON.parse(line);
                    if (frame.method !== 'session/close') return;
                    fs.writeFileSync('closing', frame.params.sessionId);
                    const timer = setInterval(() => {
                        if (!fs.existsSync('release')) return;
                        clearInterval(timer);
                        const reply = fs.existsSync('reject')
                          ? {error:{code:-32000,message:'fixture rejection'}} : {result:{}};
                        console.log(JSON.stringify({jsonrpc:'2.0',id:frame.id,...reply}));
                    }, 5);
                });
                "#,
            )
            .unwrap();
            adapter.args = vec![script.into()];
        }
        let agent = ManagedAgentConfig::new(adapter.clone(), ".fixture", vec![]);
        let id = PROVIDER.parse::<ManagedAgentId>().unwrap();
        let mut agents = BTreeMap::from([(id, agent.clone())]);
        if block_close {
            agents.insert(OTHER.parse().unwrap(), agent);
        }
        register_desktop_launches(agents.keys()).unwrap();
        let mut settings = load_settings_file(&file).unwrap();
        settings.agents = Some(agents);
        save_settings_file(&file, &settings).unwrap();
        let app = tauri::test::mock_app();
        app.manage(crate::onboarding::SetupController::default());
        app.manage(DesktopState::new(DesktopContext {
            repo_root: root.clone(),
            config: RuntimeConfig::default().apply_settings(&settings),
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        Self { app, root, adapter }
    }

    fn borrow(&self, provider: &str) -> anyhow::Result<AdapterConnectionUse> {
        AdapterConnectionManager::shared().get_or_spawn(
            provider,
            &self.adapter,
            self.root.clone(),
            false,
            false,
        )
    }

    fn delete_with_pending_close(
        &self,
    ) -> tauri::async_runtime::JoinHandle<CommandResult<AgentRegistryVm>> {
        let connection = self.borrow(PROVIDER).unwrap();
        AdapterConnectionManager::shared().register_attempt_session(
            &self.root,
            AdapterConnectionKey::new(PROVIDER, self.root.clone()),
            connection.generation(),
            "idle".into(),
            1,
        );
        drop(connection);
        let deleting =
            tauri::async_runtime::spawn(delete_agent(self.app.handle().clone(), PROVIDER.into()));
        let deadline = Instant::now() + WATCHDOG;
        while fs::read_to_string(self.root.join("closing"))
            .as_deref()
            .ok()
            != Some("idle")
        {
            assert!(
                Instant::now() < deadline,
                "session/close was never requested"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        deleting
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for provider in [PROVIDER, OTHER] {
            let closed = client::close_provider_connections_bounded(provider);
            if !std::thread::panicking() {
                closed.unwrap();
            }
        }
    }
}

fn edit_during_initialization(delete: bool) {
    with_isolated_home(|paths| {
        let fixture = Fixture::new(paths);
        let file = paths.user_settings_file();
        let before = fs::read(&file).unwrap();
        let connection = fixture.borrow(PROVIDER).unwrap();
        let handle = fixture.app.handle().clone();
        connection
            .initialize_once(|| {
                assert!(!client::has_active_prompts_in_provider(PROVIDER));
                let result = if delete {
                    tauri::async_runtime::block_on(delete_agent(handle, PROVIDER.to_owned()))
                } else {
                    let input = serde_json::from_value(serde_json::json!({
                        "displayName":"Replacement",
                        "command":fixture.root.join("not-installed"),
                        "primaryAgentDir":".fixture"
                    }))
                    .unwrap();
                    tauri::async_runtime::block_on(update_agent(handle, PROVIDER.to_owned(), input))
                };
                assert_eq!(
                    result
                        .err()
                        .expect("edit accepted a borrowed connection")
                        .code,
                    "acp.active-prompt-blocks-config-save"
                );
                Ok(AdapterInitializationData {
                    capabilities: serde_json::json!({}),
                    auth_methods: Vec::new(),
                })
            })
            .unwrap();
        assert_eq!(fs::read(&file).unwrap(), before);
        assert!(!connection.is_exited());
        let prompt = connection.begin_prompt("uninterrupted").unwrap();
        assert_eq!(
            fixture.borrow(PROVIDER).unwrap().generation(),
            connection.generation()
        );
        drop(prompt);
        drop(connection);
        tauri::async_runtime::block_on(delete_agent(fixture.app.handle().clone(), PROVIDER.into()))
            .unwrap();
    });
}

#[test]
fn agent_config_update_respects_initializing_borrower() {
    edit_during_initialization(false);
}

#[test]
fn agent_config_delete_respects_initializing_borrower() {
    edit_during_initialization(true);
}

#[cfg(windows)]
#[test]
fn agent_config_failed_delete_reopens_admission_for_the_stored_agent() {
    use std::os::windows::fs::OpenOptionsExt;
    with_isolated_home(|paths| {
        let fixture = Fixture::new(paths);
        let state = fixture.app.state::<DesktopState>();
        let app = state.app().unwrap();
        let id = PROVIDER.parse::<ManagedAgentId>().unwrap();
        let config = &app.config.agents[&id];
        let initial = app.resolve_agent_launch(PROVIDER).unwrap();
        gold_band::config::activate_agent_launch(&id, Some(&initial.fingerprint));
        let prior = app.resolve_agent_launch(PROVIDER).unwrap();
        let current = || {
            let launch = app.resolve_agent_launch(PROVIDER).unwrap();
            launch.is_current_request(
                config,
                app.config.use_local_claude,
                app.config.require_local_claude_executable,
            )
        };
        assert!(current());
        let original = fixture.borrow(PROVIDER).unwrap().generation();
        let file = paths.user_settings_file();
        let before = fs::read(&file).unwrap();
        // A reader permits loading and comparing settings, but prevents the
        // atomic replacement after provider shutdown.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&file)
            .unwrap();
        let result = tauri::async_runtime::block_on(delete_agent(
            fixture.app.handle().clone(),
            PROVIDER.into(),
        ));
        drop(held);
        assert!(result.is_err());
        assert_eq!(fs::read(file).unwrap(), before);
        assert_ne!(fixture.borrow(PROVIDER).unwrap().generation(), original);
        assert!(current(), "the persisted agent has lost launch admission");
        assert!(!prior.is_current_request(
            config,
            app.config.use_local_claude,
            app.config.require_local_claude_executable,
        ));
    });
}

#[test]
fn agent_config_display_change_does_not_interrupt_a_prompt() {
    with_isolated_home(|paths| {
        let fixture = Fixture::new(paths);
        let connection = fixture.borrow(PROVIDER).unwrap();
        let _prompt = connection.begin_prompt("active").unwrap();
        let input = serde_json::from_value(serde_json::json!({
            "displayName":"Renamed",
            "command":fixture.adapter.command,
            "args":fixture.adapter.args,
            "primaryAgentDir":".fixture"
        }))
        .unwrap();
        let registry = tauri::async_runtime::block_on(update_agent(
            fixture.app.handle().clone(),
            PROVIDER.to_owned(),
            input,
        ))
        .unwrap();
        assert!(
            registry
                .agents
                .iter()
                .any(|a| a.agent_type == PROVIDER && a.display_name == "Renamed")
        );
        assert_eq!(connection.active_prompt_count(), 1);
        assert_eq!(
            fixture.borrow(PROVIDER).unwrap().generation(),
            connection.generation()
        );
    });
}

fn admission_during_delete(stage: Stage) {
    with_isolated_home(|paths| {
        let fixture = Fixture::new(paths);
        // Keep an idle entry for the reuse race, but no foreground borrower.
        let original = fixture.borrow(PROVIDER).unwrap().generation();
        let (reached, waiting) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        *PAUSE.lock().unwrap() = Some(Pause {
            stage,
            reached,
            resume: release,
        });
        let deleting = tauri::async_runtime::spawn(delete_agent(
            fixture.app.handle().clone(),
            PROVIDER.into(),
        ));
        waiting
            .recv_timeout(WATCHDOG)
            .expect("delete did not reach barrier");
        let raced = fixture.borrow(PROVIDER);
        let prompt = raced
            .as_ref()
            .ok()
            .map(|connection| connection.begin_prompt("race").unwrap());
        let other = fixture.borrow(OTHER).unwrap();
        resume.send(()).unwrap();
        let result = tauri::async_runtime::block_on(deleting).unwrap().unwrap();
        assert!(result.agents.iter().all(|a| a.agent_type != PROVIDER));
        assert!(!other.is_exited());
        if let Ok(connection) = &raced {
            panic!(
                "old provider admitted during {stage:?}: original={original} admitted={} prompt={} exited={}",
                connection.generation(),
                prompt.is_some(),
                connection.is_exited()
            );
        }
        let error = raced.err().unwrap();
        assert_eq!(
            error.downcast_ref(),
            Some(&AcpConnectionUnavailable::Draining)
        );
    });
}

#[test]
fn agent_config_delete_blocks_reuse_after_final_check() {
    admission_during_delete(Stage::Checked);
}

#[test]
fn agent_config_delete_blocks_old_spawn_after_detach() {
    admission_during_delete(Stage::Detached);
}

#[test]
fn agent_config_close_allows_unrelated_registry_and_settings_reads() {
    with_isolated_home(|paths| {
        let fixture = Fixture::configured(paths, true);
        let deleting = fixture.delete_with_pending_close();
        let blocked = fixture.borrow(PROVIDER).err();
        let (done, reads) = mpsc::channel();
        let handle = fixture.app.handle().clone();
        let file = paths.user_settings_file();
        let registry_done = done.clone();
        let registry = std::thread::spawn(move || {
            let start = Instant::now();
            let view = registry_snapshot(&handle.state::<DesktopState>()).unwrap();
            assert!(view.agents.iter().any(|a| a.agent_type == OTHER));
            let before = view.agents.iter().any(|a| a.agent_type == PROVIDER);
            registry_done
                .send(("registry", before, start.elapsed()))
                .unwrap();
        });
        let settings = std::thread::spawn(move || {
            let start = Instant::now();
            let agents = load_settings_file(&file).unwrap().agents.unwrap();
            assert!(agents.keys().any(|id| id.as_str() == OTHER));
            let before = agents.keys().any(|id| id.as_str() == PROVIDER);
            done.send(("settings", before, start.elapsed())).unwrap();
        });
        // A deadline only rescues the old implementation. The oracle is which
        // configuration both readers observed, before or after the deletion.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed = Vec::new();
        while observed.len() < 2 {
            let Ok(read) = reads.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            observed.push(read);
        }
        let before_release = observed.len();
        fs::write(fixture.root.join("release"), b"").unwrap();
        let saved = tauri::async_runtime::block_on(deleting).unwrap().unwrap();
        registry.join().unwrap();
        settings.join().unwrap();
        observed.extend(reads);
        eprintln!("agent_close readers_before_release={before_release} reads={observed:?}");
        assert!(saved.agents.iter().all(|a| a.agent_type != PROVIDER));
        assert_eq!(
            blocked.as_ref().and_then(|error| error.downcast_ref()),
            Some(&AcpConnectionUnavailable::Draining)
        );
        assert!(
            observed.iter().all(|(_, before, _)| *before),
            "{observed:?}"
        );
        assert_eq!(before_release, 2);
    });
}

#[test]
fn agent_config_close_cannot_revoke_a_recreated_launch() {
    with_isolated_home(|paths| {
        let fixture = Fixture::configured(paths, true);
        let original = fs::read(paths.user_settings_file()).unwrap();
        let id = PROVIDER.parse::<ManagedAgentId>().unwrap();
        let deleting = fixture.delete_with_pending_close();
        // Same ID and settings, different launch ownership.
        gold_band::config::activate_agent_launch(&id, None);
        let current = gold_band::config::activate_agent_launch(&id, Some("replacement"));
        fs::write(fixture.root.join("release"), b"").unwrap();
        let result = tauri::async_runtime::block_on(deleting).unwrap();
        assert_eq!(
            gold_band::config::agent_launch_projection(&id, Some("replacement")),
            (current, true)
        );
        assert_eq!(result.err().unwrap().code, "setup.configuration-conflict");
        assert_eq!(fs::read(paths.user_settings_file()).unwrap(), original);
        assert!(fixture.borrow(PROVIDER).is_ok());
    });
}

#[test]
fn agent_config_close_rechecks_saved_settings_before_revoking_the_launch() {
    with_isolated_home(|paths| {
        let fixture = Fixture::configured(paths, true);
        let id = PROVIDER.parse::<ManagedAgentId>().unwrap();
        let current = gold_band::config::activate_agent_launch(&id, Some("initial"));
        let file = paths.user_settings_file();
        let mut edit = load_settings_file(&file).unwrap();
        edit.agents
            .as_mut()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .adapter
            .display_name = "Concurrent".into();
        let deleting = fixture.delete_with_pending_close();
        let (sent, written) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            sent.send(save_settings_file(&file, &edit)).unwrap();
        });
        let before = written.recv_timeout(Duration::from_secs(2)).ok();
        fs::write(fixture.root.join("release"), b"").unwrap();
        let result = tauri::async_runtime::block_on(deleting).unwrap();
        writer.join().unwrap();
        let saved = before.unwrap_or_else(|| written.recv().unwrap());
        assert!(saved.is_ok(), "concurrent save lost the race: {saved:?}");
        assert_eq!(result.err().unwrap().code, "setup.configuration-conflict");
        let agents = load_settings_file(&paths.user_settings_file())
            .unwrap()
            .agents
            .unwrap();
        assert_eq!(agents[&id].adapter.display_name, "Concurrent");
        assert_eq!(
            gold_band::config::agent_launch_projection(&id, Some("initial")),
            (current, true)
        );
        assert!(fixture.borrow(PROVIDER).is_ok());
    });
}

#[test]
fn agent_config_close_allows_unrelated_save_and_rechecks_file_revision() {
    with_isolated_home(|paths| {
        let fixture = Fixture::configured(paths, true);
        let id = PROVIDER.parse::<ManagedAgentId>().unwrap();
        let current = gold_band::config::activate_agent_launch(&id, Some("initial"));
        let edit = serde_json::from_value(serde_json::json!({
            "displayName": "Renamed",
            "command": fixture.adapter.command,
            "args": fixture.adapter.args,
            "primaryAgentDir": ".fixture"
        }))
        .unwrap();
        let deleting = fixture.delete_with_pending_close();
        let handle = fixture.app.handle().clone();
        let (sent, written) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let start = Instant::now();
            let saved = save_agent_change(&handle, OTHER.into(), Some(edit), false);
            sent.send((saved, start.elapsed())).unwrap();
        });
        let before = written.recv_timeout(Duration::from_secs(2));
        fs::write(fixture.root.join("release"), b"").unwrap();
        let result = tauri::async_runtime::block_on(deleting).unwrap();
        writer.join().unwrap();
        let (saved, elapsed) = before.expect("unrelated save blocked on session/close");
        saved.unwrap();
        eprintln!("agent_close unrelated_save_ns={}", elapsed.as_nanos());

        // The target Agent is unchanged. Only the settings file revision
        // distinguishes the newer save from the deleting command's edit base.
        assert_eq!(result.err().unwrap().code, "setup.configuration-conflict");
        let agents = load_settings_file(&paths.user_settings_file())
            .unwrap()
            .agents
            .unwrap();
        assert!(agents.contains_key(&id));
        let other = OTHER.parse::<ManagedAgentId>().unwrap();
        assert_eq!(agents[&other].adapter.display_name, "Renamed");
        assert_eq!(
            gold_band::config::agent_launch_projection(&id, Some("initial")),
            (current, true)
        );
        assert!(fixture.borrow(PROVIDER).is_ok());
    });
}

#[test]
fn agent_config_close_rejection_keeps_the_agent_and_releases_admission() {
    with_isolated_home(|paths| {
        let fixture = Fixture::configured(paths, true);
        let original = fs::read(paths.user_settings_file()).unwrap();
        let deleting = fixture.delete_with_pending_close();
        fs::write(fixture.root.join("reject"), b"").unwrap();
        fs::write(fixture.root.join("release"), b"").unwrap();
        assert!(tauri::async_runtime::block_on(deleting).unwrap().is_err());
        assert_eq!(fs::read(paths.user_settings_file()).unwrap(), original);
        assert!(fixture.borrow(PROVIDER).is_ok());
    });
}

#[test]
fn agent_config_registry_orders_snapshots_and_events_at_the_same_boundary() {
    use tauri::Listener;
    with_isolated_home(|paths| {
        let fixture = Fixture::new(paths);
        let app = &fixture.app;
        let id = PROVIDER.parse().unwrap();
        let (tx, rx) = mpsc::channel::<serde_json::Value>();
        app.listen(AGENT_REGISTRY_UPDATED_EVENT, move |event| {
            tx.send(serde_json::from_str(event.payload()).unwrap())
                .unwrap();
        });
        let state = app.state::<DesktopState>();
        let snapshot = || serde_json::to_value(registry_snapshot(&state).unwrap()).unwrap();
        let first = snapshot();
        emit_agent_registry_updated(app.handle(), &id);
        let edit = serde_json::from_value(serde_json::json!({
            "displayName": "Renamed",
            "command": fixture.adapter.command,
            "args": fixture.adapter.args,
            "primaryAgentDir": ".fixture"
        }))
        .unwrap();
        let saved = save_agent_change(app.handle(), PROVIDER.into(), Some(edit), false).unwrap();
        let saved = serde_json::to_value(saved).unwrap();
        emit_agent_registry_updated(app.handle(), &id);
        let last = snapshot();
        // Consume both queued events after taking the later IPC snapshot.
        let before = rx.recv_timeout(WATCHDOG).unwrap();
        let after = rx.recv_timeout(WATCHDOG).unwrap();
        assert_eq!(before["displayName"], "Synthetic");
        assert_eq!(after["displayName"], "Renamed");
        assert_eq!(before["launchGeneration"], after["launchGeneration"]);
        for view in [&first, &saved, &last] {
            assert_eq!(
                view["observationRevision"],
                view["agents"][0]["observationRevision"]
            );
        }
        let revisions = [&first, &before, &saved, &after, &last]
            .map(|view| view["observationRevision"].as_u64().unwrap());
        assert!(revisions[0] > 0 && revisions.windows(2).all(|pair| pair[0] < pair[1]));
    });
}
