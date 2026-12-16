//! The real desktop commands and the pool share a process. Each scenario
//! gets its own home and child process so no global gate leaks to other tests.
use super::*;
use crate::state::{DesktopContext, tests::with_isolated_home};
use gold_band::{
    acp::connection::{
        AcpConnectionUnavailable, AdapterConnectionManager, AdapterConnectionUse,
        AdapterInitializationData,
    },
    config::{RuntimeConfig, register_desktop_launches},
    storage::{GoldBandPaths, load_settings_file, save_settings_file},
};
use std::sync::mpsc;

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
        let root = paths.repo_root.clone();
        let file = paths.user_settings_file();
        assert!(file.starts_with(&root));
        let adapter = AcpAdapterConfig {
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
        let agent = ManagedAgentConfig::new(adapter.clone(), ".fixture", vec![]);
        let id = PROVIDER.parse::<ManagedAgentId>().unwrap();
        register_desktop_launches([&id]).unwrap();
        let mut settings = load_settings_file(&file).unwrap();
        settings.agents = Some([(id, agent)].into());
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
