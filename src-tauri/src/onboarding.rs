use crate::{
    commands::{CommandResult, command_error, emit_agent_registry_updated},
    state::{DesktopState, Outcome, for_each_diagnostic_agent},
    view_models::{ManagedAgentVm, managed_agent_vm},
};
use gold_band::{
    config::{
        AgentLaunchProbe, ManagedAgentId, ProviderDiagnosticSnapshot, ResolvedAgentLaunch,
        activate_agent_launch, current_agent_launch_generation,
    },
    onboarding::{
        defaults::{ApplyDefaultSetup, DefaultSetupPreview, DefaultSetupSelection},
        discovery::{
            CandidateDetection, IsolatedProbeDirectory, PreparedAdapter, SetupCandidate,
            SetupLaunchKind, SetupUnavailableReason, candidate_detection, candidates, launch_kind,
            prepared_adapter,
        },
        environment::{
            EnvironmentCheck, EnvironmentPolicy, EnvironmentReport, LocalEnvironmentRunner,
            check_environment, environment_policy,
        },
        model::{DefaultExecutionProfile, OnboardingState, SetupError, fingerprint},
    },
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{AppHandle, Manager, State, ipc::Channel};

#[derive(Default)]
pub struct SetupController {
    active: Mutex<Option<Arc<SetupRun>>>,
    environment: Mutex<Option<SetupEnvironment>>,
}

struct SetupEnvironment {
    request_id: String,
    cancelled: Arc<AtomicBool>,
    report: Option<EnvironmentReport>,
}

pub struct SetupRun {
    pub generation: String,
    pub cancelled: Arc<AtomicBool>,
    aborted: tokio::sync::Notify,
    npx_launchable: bool,
    suppressed: Mutex<BTreeSet<ManagedAgentId>>,
    channel: Channel<SetupEvent>,
}

impl SetupController {
    fn begin_environment(&self, request_id: String) -> anyhow::Result<Arc<AtomicBool>> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut environment = self
            .environment
            .lock()
            .map_err(|_| SetupError::new("setup.probe-failed"))?;
        if let Some(previous) = environment.replace(SetupEnvironment {
            request_id,
            cancelled: cancelled.clone(),
            report: None,
        }) {
            previous.cancelled.store(true, Ordering::Release);
        }
        drop(environment);
        if let Some(run) = self
            .active
            .lock()
            .map_err(|_| SetupError::new("setup.probe-failed"))?
            .as_ref()
        {
            run.cancel();
        }
        Ok(cancelled)
    }

    fn complete_environment(
        &self,
        request_id: &str,
        report: EnvironmentReport,
    ) -> anyhow::Result<()> {
        let mut environment = self
            .environment
            .lock()
            .map_err(|_| SetupError::new("setup.probe-failed"))?;
        if let Some(current) = environment.as_mut().filter(|current| {
            current.request_id == request_id && !current.cancelled.load(Ordering::Acquire)
        }) {
            current.report = Some(report);
        }
        Ok(())
    }

    fn checked_environment(&self) -> anyhow::Result<EnvironmentReport> {
        let environment = self
            .environment
            .lock()
            .map_err(|_| SetupError::new("setup.probe-failed"))?;
        let report = environment
            .as_ref()
            .filter(|current| !current.cancelled.load(Ordering::Acquire))
            .and_then(|current| current.report.as_ref())
            .ok_or_else(|| SetupError::new("setup.environment-check-required"))?;
        Ok(report.clone())
    }

    fn cancel_environment(&self, request_id: &str) -> anyhow::Result<()> {
        let mut environment = self
            .environment
            .lock()
            .map_err(|_| SetupError::new("setup.probe-failed"))?;
        if environment
            .as_ref()
            .is_some_and(|current| current.request_id == request_id)
            && let Some(current) = environment.take()
        {
            current.cancelled.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn current(&self, generation: &str) -> anyhow::Result<Arc<SetupRun>> {
        self.active
            .lock()
            .map_err(|_| SetupError::new("setup.probe-failed"))?
            .as_ref()
            .filter(|run| run.generation == generation && !run.cancelled.load(Ordering::Acquire))
            .cloned()
            .ok_or_else(|| SetupError::new("setup.probe-cancelled").into())
    }

    pub fn invalidate_agent(&self, id: &ManagedAgentId) {
        if let Ok(active) = self.active.lock()
            && let Some(run) = active.as_ref()
        {
            if let Ok(mut suppressed) = run.suppressed.lock() {
                suppressed.insert(id.clone());
            }
            publish(
                run,
                &run.channel,
                SetupEvent::Withdrawn {
                    generation: run.generation.clone(),
                    agent_id: id.as_str().into(),
                },
            );
        }
    }

    pub fn cancel_all(&self) {
        if let Ok(mut active) = self.active.lock()
            && let Some(run) = active.take()
        {
            run.cancel();
        }
        if let Ok(mut environment) = self.environment.lock()
            && let Some(current) = environment.take()
        {
            current.cancelled.store(true, Ordering::Release);
        }
    }
}

impl SetupRun {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.aborted.notify_waiters();
    }

    fn allows(&self, id: &ManagedAgentId) -> bool {
        !self.cancelled.load(Ordering::Acquire)
            && self
                .suppressed
                .lock()
                .is_ok_and(|suppressed| !suppressed.contains(id))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    pub platform: &'static str,
    pub state: OnboardingState,
    pub environment_policy: EnvironmentPolicy,
    pub onboarding_guide_url: Option<&'static str>,
    pub git_minimum_version: &'static str,
    pub default_execution_profile: Option<DefaultExecutionProfile>,
    pub language: gold_band::config::DesktopLanguage,
    pub appearance: gold_band::config::AppearancePreference,
}

/// Only selection capabilities cross the setup channel; launch environment and
/// credential-bearing Agent metadata stay in the Agent management domain.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupAgentVm {
    pub agent_type: String,
    pub display_name: String,
    pub icon_key: String,
    pub supported_models: Option<Vec<crate::view_models::AcpModeVm>>,
    pub supported_modes: Option<Vec<crate::view_models::AcpModeVm>>,
    pub config_options: Option<Vec<crate::view_models::AcpSelectConfigOptionVm>>,
    pub model_bound_catalogs:
        Option<BTreeMap<String, Vec<crate::view_models::AcpSelectConfigOptionVm>>>,
}

impl From<ManagedAgentVm> for SetupAgentVm {
    fn from(agent: ManagedAgentVm) -> Self {
        Self {
            agent_type: agent.agent_type,
            display_name: agent.display_name,
            icon_key: agent.icon_key,
            supported_models: agent.supported_models,
            supported_modes: agent.supported_modes,
            config_options: agent.config_options,
            model_bound_catalogs: agent.model_bound_catalogs,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum SetupEvent {
    Checking {
        generation: String,
        agent_id: String,
        label: String,
    },
    Ready {
        generation: String,
        agent: SetupAgentVm,
    },
    Unavailable {
        generation: String,
        agent_id: String,
        label: String,
        icon_key: String,
        reason: SetupUnavailableReason,
    },
    Withdrawn {
        generation: String,
        agent_id: String,
    },
    Finished {
        generation: String,
        next_cursor: Option<String>,
    },
    Failed {
        generation: String,
        code: String,
        params: serde_json::Value,
    },
}

fn publish(run: &SetupRun, channel: &Channel<SetupEvent>, event: SetupEvent) {
    if !run.cancelled.load(Ordering::Acquire) && channel.send(event).is_err() {
        run.cancel();
    }
}

#[tauri::command]
pub fn get_onboarding_status(state: State<'_, DesktopState>) -> CommandResult<SetupStatus> {
    let context = state.context().map_err(command_error)?;
    let paths = gold_band::storage::GoldBandPaths::new(context.repo_root);
    let settings = gold_band::storage::load_settings_file(&paths.user_settings_file())
        .map_err(command_error)?;
    Ok(SetupStatus {
        platform: crate::view_models::DESKTOP_PLATFORM,
        state: settings
            .onboarding
            .unwrap_or(OnboardingState::ExistingInstall),
        environment_policy: environment_policy().clone(),
        onboarding_guide_url: crate::channel::current_channel_config().onboarding_guide_url,
        git_minimum_version: gold_band::git::MINIMUM_SUPPORTED_GIT_VERSION,
        default_execution_profile: settings.default_execution_profile,
        language: context.config.desktop_language,
        appearance: context.config.appearance,
    })
}

#[tauri::command]
pub async fn check_setup_environment(
    controller: State<'_, SetupController>,
    state: State<'_, DesktopState>,
    request_id: String,
    on_checked: Channel<EnvironmentCheck>,
) -> CommandResult<EnvironmentReport> {
    let cancelled = {
        let _commit = state
            .agent_config_diagnostic_commit_guard()
            .map_err(command_error)?;
        state.ensure_diagnostic_admission().map_err(command_error)?;
        let cancelled = controller
            .begin_environment(request_id.clone())
            .map_err(command_error)?;
        if let Err(error) = state.ensure_diagnostic_admission() {
            controller
                .cancel_environment(&request_id)
                .map_err(command_error)?;
            return Err(command_error(error));
        }
        cancelled
    };
    let report = tauri::async_runtime::spawn_blocking(move || {
        check_environment(
            &LocalEnvironmentRunner::default(),
            environment_policy(),
            &cancelled,
            |check| {
                if on_checked.send(check.clone()).is_err() {
                    cancelled.store(true, Ordering::Release);
                }
            },
        )
    })
    .await
    .map_err(|error| command_error(error.into()))?;
    controller
        .complete_environment(&request_id, report.clone())
        .map_err(command_error)?;
    Ok(report)
}

#[tauri::command]
pub fn cancel_setup_environment(
    controller: State<'_, SetupController>,
    request_id: String,
) -> CommandResult<()> {
    controller
        .cancel_environment(&request_id)
        .map_err(command_error)
}

#[tauri::command]
pub fn skip_setup_git(state: State<'_, DesktopState>) -> CommandResult<()> {
    let app = state.app().map_err(command_error)?;
    let settings =
        gold_band::onboarding::initialization::skip_git(&app.paths).map_err(command_error)?;
    state
        .update_settings_config(&settings)
        .map_err(command_error)
}

#[tauri::command]
pub async fn defer_setup(handle: AppHandle) -> CommandResult<()> {
    // Configuration writes and runtime startup touch disk; keep them off the IPC thread.
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<DesktopState>();
        // Deferring is only valid once the current environment check has completed.
        handle
            .state::<SetupController>()
            .checked_environment()
            .map_err(command_error)?;
        let app = state.app().map_err(command_error)?;
        let settings =
            gold_band::onboarding::initialization::defer(&app.paths).map_err(command_error)?;
        state
            .update_settings_config(&settings)
            .map_err(command_error)?;
        crate::start_business_runtime(handle);
        Ok(())
    })
    .await
    .map_err(|error| command_error(error.into()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::onboarding::environment::{
        EnvironmentError, EnvironmentStatus, EnvironmentTool,
    };

    #[test]
    fn withdrawing_setup_model_ends_its_blocked_probe_without_cancelling_setup() {
        use gold_band::{
            config::{
                AcpAdapterConfig, ManagedAgentConfig, RuntimeConfig, register_desktop_launches,
            },
            storage::{load_settings_file, save_settings_file, write_json},
        };
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };
        crate::state::tests::with_isolated_home(|paths| {
            let root = paths.repo_root.as_path();
            let counter = root.join("setup.jsonl");
            let id: ManagedAgentId = "setup-pressure".parse().unwrap();
            register_desktop_launches([&id]).unwrap();
            let agent = ManagedAgentConfig::new(
                AcpAdapterConfig {
                    command: "node".into(),
                    args: vec![
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/../tests/fixtures/acp-demand.mjs"
                        )
                        .into(),
                        counter.to_string(),
                        "backpressure".into(),
                    ],
                    display_name: "Synthetic".into(),
                    env: BTreeMap::new(),
                },
                ".synthetic",
                vec![],
            );
            let file = paths.user_settings_file();
            assert!(file.starts_with(root));
            let mut settings = load_settings_file(&file).unwrap();
            settings.agents = Some([(id.clone(), agent.clone())].into());
            save_settings_file(&file, &settings).unwrap();
            let config = RuntimeConfig::default().apply_settings(&settings);
            let launch = agent
                .resolve_launch(
                    &id,
                    config.use_local_claude,
                    config.require_local_claude_executable,
                )
                .unwrap();
            let generation = activate_agent_launch(&id, Some(&launch.fingerprint));
            let diagnostic = setup_diagnostic(launch.fingerprint, serde_json::json!({}));
            write_json(
                &paths.agent_diagnostics_file(),
                &BTreeMap::from([(id.clone(), diagnostic)]),
            )
            .unwrap();
            let state = DesktopState::new(crate::state::DesktopContext {
                repo_root: root.to_owned(),
                config,
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            });
            let run = SetupRun {
                generation: "isolated".into(),
                cancelled: Arc::new(AtomicBool::new(false)),
                aborted: tokio::sync::Notify::new(),
                npx_launchable: false,
                suppressed: Mutex::default(),
                channel: Channel::new(|_| Ok(())),
            };
            let current = AtomicBool::new(true);
            let (tx, rx) = mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    tx.send(execute_setup_model(
                        &state,
                        &run,
                        id.clone(),
                        generation,
                        "target".into(),
                        &|| current.load(Ordering::Acquire),
                    ))
                    .unwrap();
                });
                let start = Instant::now();
                while !std::fs::read_to_string(&counter).is_ok_and(|s| s.contains("\"blocked\"")) {
                    assert!(
                        Instant::now().duration_since(start) < Duration::from_secs(10),
                        "setup did not reach adapter write: {:?}",
                        rx.try_recv()
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                current.store(false, Ordering::Release);
                let result = rx.recv_timeout(Duration::from_secs(3));
                std::fs::write(root.join("setup.jsonl.release"), []).unwrap();
                assert!(run.allows(&id));
                assert_eq!(
                    result
                        .expect("setup model still owns its slot")
                        .unwrap_err()
                        .code,
                    "setup.probe-cancelled"
                );
            });
        });
    }

    #[test]
    fn legacy_doctor_models_do_not_become_setup_model_choices() {
        let agent_id: ManagedAgentId = "setup-legacy-doctor".parse().unwrap();
        let config = gold_band::config::ManagedAgentConfig::from_catalog(
            gold_band::agent_catalog::builtin_agent("claude-acp").unwrap(),
        );
        let runtime = gold_band::config::RuntimeConfig::default();
        let candidate = SetupCandidate {
            id: agent_id.clone(),
            expected_fingerprint: Some(fingerprint(&config).unwrap()),
            config,
        };
        let launch = candidate
            .config
            .resolve_launch(
                &agent_id,
                runtime.use_local_claude,
                runtime.require_local_claude_executable,
            )
            .unwrap();
        let diagnostic = ProviderDiagnosticSnapshot {
            available: true,
            checked_at: "2026-11-02T00:00:00Z".into(),
            error: None,
            config_fingerprint: Some(launch.fingerprint.clone()),
            capabilities: Some(serde_json::json!({
                "models": {
                    "currentModelId": "legacy-model",
                    "availableModels": [{"modelId": "legacy-model", "name": "Legacy model"}]
                },
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [{"id": "default", "name": "Default"}]
                }
            })),
        };
        assert!(matches!(
            candidate_detection(&candidate, Some(&launch), Some(&diagnostic)),
            CandidateDetection::Reuse(_)
        ));
        let root = tempfile::tempdir().unwrap();
        let mut changed = runtime.clone();
        changed.use_local_claude = !runtime.use_local_claude;
        let state = DesktopState::new(crate::state::DesktopContext {
            repo_root: camino::Utf8PathBuf::from_path_buf(root.path().into()).unwrap(),
            config: changed,
            recent_workspaces: Vec::new(),
            needs_workspace: false,
            connection_mcp_endpoint: None,
        });
        let current = state.agent_launch_options().unwrap();
        assert_eq!(
            current,
            (
                !runtime.use_local_claude,
                runtime.require_local_claude_executable
            )
        );
        assert!(reuse_setup_agent(&candidate, current, &launch, &diagnostic).is_err());
        assert!(current_agent_launch_generation(&agent_id, &launch.fingerprint).is_none());
        let options = (
            runtime.use_local_claude,
            runtime.require_local_claude_executable,
        );
        let agent = reuse_setup_agent(&candidate, options, &launch, &diagnostic).unwrap();
        activate_agent_launch(&agent_id, None);
        let payload = serde_json::to_value(agent).unwrap();
        assert!(payload["supportedModels"].is_null());
        assert!(payload["configOptions"].is_null());
        assert_eq!(payload["supportedModes"][0]["id"], "default");
    }

    #[test]
    fn unavailable_agent_event_carries_identity_and_a_structured_reason() {
        let payload = serde_json::to_value(SetupEvent::Unavailable {
            generation: "test-generation".into(),
            agent_id: "claude-acp".into(),
            label: "Claude".into(),
            icon_key: "claude".into(),
            reason: SetupUnavailableReason::RuntimeRequired {
                tool: EnvironmentTool::Npx,
            },
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "type": "unavailable",
                "generation": "test-generation",
                "agentId": "claude-acp",
                "label": "Claude",
                "iconKey": "claude",
                "reason": {"kind": "runtime-required", "tool": "npx"}
            })
        );

        let payload = serde_json::to_value(SetupEvent::Unavailable {
            generation: "test-generation".into(),
            agent_id: "qwen-code".into(),
            label: "Qwen Code".into(),
            icon_key: "qwen-code".into(),
            reason: SetupUnavailableReason::DoctorFailed {
                launch: SetupLaunchKind::Npx,
                error: Some(gold_band::config::DiagnosticError {
                    code: "acp.session-request-failed".into(),
                    params: serde_json::json!({"method": "session/new"}),
                    raw: Some(serde_json::json!({"message": "Authentication required"})),
                }),
            },
        })
        .unwrap();
        assert_eq!(
            payload["reason"],
            serde_json::json!({
                "kind": "doctor-failed",
                "launch": "npx",
                "error": {
                    "code": "acp.session-request-failed",
                    "params": {"method": "session/new"},
                    "raw": {"message": "Authentication required"}
                }
            })
        );

        assert_eq!(
            serde_json::to_value(SetupEvent::Withdrawn {
                generation: "test-generation".into(),
                agent_id: "codex-acp".into(),
            })
            .unwrap(),
            serde_json::json!({
                "type": "withdrawn",
                "generation": "test-generation",
                "agentId": "codex-acp"
            })
        );
    }

    #[test]
    fn environment_failures_do_not_block_detection_and_keep_the_report() {
        let report = EnvironmentReport::from_checks(vec![
            EnvironmentCheck {
                tool: EnvironmentTool::Node,
                status: EnvironmentStatus::Timeout,
                version: None,
                executable_path: Some("fixture with spaces/node.exe".into()),
                node_executable_path: None,
                node_version: None,
                error: Some(EnvironmentError {
                    code: "setup.probe-timeout".into(),
                    params: serde_json::json!({"tool": "node"}),
                }),
            },
            EnvironmentCheck {
                tool: EnvironmentTool::Npx,
                status: EnvironmentStatus::Missing,
                version: None,
                executable_path: None,
                node_executable_path: None,
                node_version: None,
                error: Some(EnvironmentError {
                    code: "setup.runtime-missing".into(),
                    params: serde_json::json!({"tool": "npx"}),
                }),
            },
        ]);
        assert!(!report.npx_launchable);
        let controller = SetupController::default();
        controller.begin_environment("limited".into()).unwrap();
        controller
            .complete_environment("limited", report.clone())
            .unwrap();

        let checked = controller.checked_environment().unwrap();

        assert_eq!(
            serde_json::to_value(checked).unwrap(),
            serde_json::to_value(report).unwrap()
        );
    }

    #[test]
    fn completed_environment_is_reused_until_explicit_refresh_or_exit() {
        let controller = SetupController::default();
        assert!(
            controller
                .checked_environment()
                .unwrap_err()
                .to_string()
                .contains("environment-check-required")
        );
        let first = controller.begin_environment("first".into()).unwrap();
        assert!(controller.checked_environment().is_err());
        let report = EnvironmentReport {
            npx_launchable: true,
            checks: vec![],
        };
        controller
            .complete_environment("first", report.clone())
            .unwrap();
        for _ in 0..3 {
            assert_eq!(
                serde_json::to_value(controller.checked_environment().unwrap()).unwrap(),
                serde_json::to_value(&report).unwrap()
            );
        }
        let second = controller.begin_environment("second".into()).unwrap();
        assert!(first.load(Ordering::Acquire));
        assert!(controller.checked_environment().is_err());
        controller
            .complete_environment("first", report.clone())
            .unwrap();
        assert!(controller.checked_environment().is_err());
        controller.complete_environment("second", report).unwrap();
        controller.cancel_environment("first").unwrap();
        assert!(controller.checked_environment().unwrap().npx_launchable);
        controller.cancel_environment("second").unwrap();
        assert!(second.load(Ordering::Acquire));
        assert!(controller.checked_environment().is_err());
    }

    #[test]
    fn cancelled_environment_cannot_be_restored_by_a_late_result() {
        let controller = SetupController::default();
        let cancelled = controller.begin_environment("cancelled".into()).unwrap();
        controller.cancel_environment("cancelled").unwrap();
        controller
            .complete_environment(
                "cancelled",
                EnvironmentReport {
                    npx_launchable: true,
                    checks: vec![],
                },
            )
            .unwrap();
        assert!(cancelled.load(Ordering::Acquire));
        assert!(controller.checked_environment().is_err());
    }

    #[test]
    fn explicit_refresh_replaces_a_previous_pass_with_its_failed_report() {
        let controller = SetupController::default();
        controller.begin_environment("passed".into()).unwrap();
        controller
            .complete_environment(
                "passed",
                EnvironmentReport {
                    npx_launchable: true,
                    checks: vec![],
                },
            )
            .unwrap();
        controller.begin_environment("failed".into()).unwrap();
        controller
            .complete_environment(
                "failed",
                EnvironmentReport {
                    npx_launchable: false,
                    checks: vec![],
                },
            )
            .unwrap();
        assert!(!controller.checked_environment().unwrap().npx_launchable);
        controller.cancel_all();
        assert!(
            controller
                .checked_environment()
                .unwrap_err()
                .to_string()
                .contains("environment-check-required")
        );
    }
}

fn probe_candidate(
    handle: &AppHandle,
    run: &Arc<SetupRun>,
    candidate: &SetupCandidate,
    isolated: Option<IsolatedProbeDirectory>,
    on_event: &Channel<SetupEvent>,
    launch: anyhow::Result<ResolvedAgentLaunch>,
    probe_version: AgentLaunchProbe<'_>,
    current: &(dyn Fn() -> bool + Sync),
) -> anyhow::Result<()> {
    let state = handle.state::<DesktopState>();
    let active = || current() && run.allows(&candidate.id);
    if !active() {
        return Err(SetupError::new("setup.probe-cancelled").into());
    }
    let cwd = match isolated {
        Some(directory) => directory,
        None => IsolatedProbeDirectory::new()?,
    };
    let app = state.app()?;
    // Keep the discovery reason (missing runtime vs missing installation) when
    // the candidate cannot be resolved. Never publish a result without ownership.
    let prepared = match &launch {
        Ok(launch) => gold_band::onboarding::discovery::prepare_adapter(
            candidate,
            launch.adapter.clone(),
            cwd.0.as_std_path(),
            run.npx_launchable,
        ),
        Err(_) => prepared_adapter(candidate, cwd.0.as_std_path(), run.npx_launchable),
    }?;
    if !active() {
        return Err(SetupError::new("setup.probe-cancelled").into());
    }
    let adapter = match prepared {
        PreparedAdapter::Ready(adapter) => adapter,
        PreparedAdapter::Unavailable(reason) => {
            publish_candidate_unavailable(run, candidate, on_event, reason);
            return Ok(());
        }
    };
    publish(
        run,
        on_event,
        SetupEvent::Checking {
            generation: run.generation.clone(),
            agent_id: candidate.id.as_str().into(),
            label: candidate.config.adapter.display_name.clone(),
        },
    );
    let launch = launch?;
    if !active() {
        return Err(SetupError::new("setup.probe-cancelled").into());
    }
    if !probe_version.is_current(Some(&launch.fingerprint))
        || !launch.is_current_request(
            &candidate.config,
            app.config.use_local_claude,
            app.config.require_local_claude_executable,
        )
    {
        return Err(SetupError::new("setup.configuration-conflict").into());
    }
    tracing::debug!(
        agent_type = candidate.id.as_str(),
        reason = "Setup",
        "agent probe started"
    );
    let result = gold_band::acp::client::doctor_prepared_with_control(
        &candidate.id,
        &adapter,
        cwd.0.clone(),
        app.paths.doctor_acp_dir(&candidate.id),
        Some(&|| !active()),
    );
    let _commit = state.agent_config_diagnostic_commit_guard()?;
    if !active() {
        return Err(SetupError::new("setup.probe-cancelled").into());
    }
    let probe = result?;
    if !probe_version.is_current(Some(&launch.fingerprint)) {
        return Err(SetupError::new("setup.configuration-conflict").into());
    }
    let diagnostic = setup_diagnostic(launch.fingerprint.clone(), probe.capabilities);
    state.persist_setup_success(candidate, &launch, diagnostic, &run.cancelled)?;
    let (config, diagnostic) = state
        .agent_observation_locked(&candidate.id)?
        .ok_or_else(|| SetupError::new("setup.agent-unavailable"))?;
    if active() {
        publish(
            run,
            on_event,
            SetupEvent::Ready {
                generation: run.generation.clone(),
                agent: managed_agent_vm(&candidate.id, &config, diagnostic.as_ref(), *_commit)
                    .into(),
            },
        );
    }
    drop(_commit);
    emit_agent_registry_updated(handle, &candidate.id);
    Ok(())
}

pub(crate) fn setup_diagnostic(
    fingerprint: String,
    capabilities: serde_json::Value,
) -> ProviderDiagnosticSnapshot {
    ProviderDiagnosticSnapshot {
        config_fingerprint: Some(fingerprint),
        available: true,
        error: None,
        checked_at: gold_band::acp::events::current_timestamp(),
        capabilities: Some(capabilities),
    }
}

fn publish_candidate_unavailable(
    run: &SetupRun,
    candidate: &SetupCandidate,
    channel: &Channel<SetupEvent>,
    reason: SetupUnavailableReason,
) {
    if !run.allows(&candidate.id) {
        return;
    }
    publish(
        run,
        channel,
        SetupEvent::Unavailable {
            generation: run.generation.clone(),
            agent_id: candidate.id.as_str().into(),
            label: candidate.config.adapter.display_name.clone(),
            icon_key: candidate.config.icon.clone(),
            reason,
        },
    );
}

fn doctor_failed(
    candidate: &SetupCandidate,
    error: Option<gold_band::config::DiagnosticError>,
) -> SetupUnavailableReason {
    SetupUnavailableReason::DoctorFailed {
        launch: launch_kind(candidate).unwrap_or(SetupLaunchKind::Local),
        error,
    }
}

fn publish_candidate_withdrawn(
    run: &SetupRun,
    candidate: &SetupCandidate,
    channel: &Channel<SetupEvent>,
) {
    if run.allows(&candidate.id) {
        publish(
            run,
            channel,
            SetupEvent::Withdrawn {
                generation: run.generation.clone(),
                agent_id: candidate.id.as_str().into(),
            },
        );
    }
}

// Setup owns startup reconciliation until it releases the desktop. Activate
// a verified, stored launch before projecting its modes and model choices.
fn reuse_setup_agent(
    candidate: &SetupCandidate,
    (use_local_claude, require_local_claude_executable): (bool, bool),
    launch: &ResolvedAgentLaunch,
    diagnostic: &ProviderDiagnosticSnapshot,
) -> anyhow::Result<SetupAgentVm> {
    if !launch.is_current_request(
        &candidate.config,
        use_local_claude,
        require_local_claude_executable,
    ) || !launch.owns_diagnostic(diagnostic)
        || !diagnostic.available
        || activate_agent_launch(&candidate.id, Some(&launch.fingerprint)) == 0
    {
        return Err(SetupError::new("setup.configuration-conflict").into());
    }
    // An uncommitted setup preview is never emitted to the Agent registry.
    Ok(managed_agent_vm(&candidate.id, &candidate.config, Some(diagnostic), 0).into())
}

fn detect_candidate(
    handle: &AppHandle,
    run: &Arc<SetupRun>,
    candidate: &SetupCandidate,
    channel: &Channel<SetupEvent>,
    current_request: &(dyn Fn() -> bool + Sync),
) -> anyhow::Result<bool> {
    let state = handle.state::<DesktopState>();
    let ((use_local_claude, require_local_claude_executable), probe_version) = {
        let _commit = state.agent_config_diagnostic_commit_guard()?;
        if !current_request() || !run.allows(&candidate.id) {
            return Ok(true);
        }
        (
            state.agent_launch_options()?,
            AgentLaunchProbe::begin(&candidate.id)
                .ok_or_else(|| SetupError::new("setup.configuration-conflict"))?,
        )
    };
    // Relative backends must resolve inside this same isolated probe. A
    // cache hit for a workspace-independent candidate needs no directory.
    let isolated = candidate
        .config
        .launch_depends_on_cwd(&candidate.id)
        .then(IsolatedProbeDirectory::new)
        .transpose()?;
    let launch = candidate.config.resolve_launch_in(
        &candidate.id,
        use_local_claude,
        require_local_claude_executable,
        isolated
            .as_ref()
            .map_or(std::path::Path::new("."), |dir| dir.0.as_std_path()),
    );
    if candidate.expected_fingerprint.is_some() {
        let _commit = state.agent_config_diagnostic_commit_guard()?;
        if !current_request() || !run.allows(&candidate.id) {
            return Ok(true);
        }
        let Some((config, diagnostic)) = state.agent_observation_locked(&candidate.id)? else {
            publish_candidate_withdrawn(run, candidate, channel);
            return Ok(true);
        };
        let current = state.agent_launch_options()?;
        let resolved = launch.as_ref().ok();
        let matches = match resolved {
            Some(launch) => launch.is_current_request(&config, current.0, current.1),
            None => Some(fingerprint(&config)?) == candidate.expected_fingerprint,
        };
        if !matches || !probe_version.is_current(resolved.map(|l| l.fingerprint.as_str())) {
            publish_candidate_withdrawn(run, candidate, channel);
            return Ok(true);
        }
        match candidate_detection(candidate, resolved, diagnostic.as_ref()) {
            CandidateDetection::Reuse(diagnostic) => {
                let live = SetupCandidate {
                    config,
                    ..candidate.clone()
                };
                let agent = reuse_setup_agent(&live, current, &launch?, diagnostic)?;
                publish(
                    run,
                    channel,
                    SetupEvent::Ready {
                        generation: run.generation.clone(),
                        agent,
                    },
                );
                return Ok(true);
            }
            CandidateDetection::Probe => {}
            CandidateDetection::Unavailable(diagnostic) => {
                publish_candidate_unavailable(
                    run,
                    candidate,
                    channel,
                    doctor_failed(candidate, diagnostic.and_then(|d| d.error.clone())),
                );
                return Ok(true);
            }
        }
    }
    probe_candidate(
        handle,
        run,
        candidate,
        isolated,
        channel,
        launch,
        probe_version,
        current_request,
    )?;
    Ok(false)
}

async fn wait_for_setup_candidate(
    handle: &AppHandle,
    run: &Arc<SetupRun>,
    candidate: &SetupCandidate,
) -> Outcome {
    let aborted = run.aborted.notified();
    if !run.allows(&candidate.id) {
        return Outcome::Cancelled;
    }
    let worker = handle.clone();
    let active = run.clone();
    let candidate = candidate.clone();
    let generation = gold_band::config::agent_launch_projection(&candidate.id, None).0;
    let state = handle.state::<DesktopState>();
    let request = state.request_setup_candidate(
        candidate.id.clone(),
        generation,
        &run.generation,
        move |current| match detect_candidate(
            &worker,
            &active,
            &candidate,
            &active.channel,
            current,
        ) {
            Ok(true) => Outcome::Skipped,
            Ok(false) => Outcome::Updated,
            Err(error) => Outcome::Failed {
                error: gold_band::acp::client::doctor_diagnostic_error(&error),
            },
        },
    );
    tokio::select! {
        biased;
        _ = aborted => Outcome::Cancelled,
        result = request => result,
    }
}

#[tauri::command]
pub fn start_setup_agent_detection(
    handle: AppHandle,
    controller: State<'_, SetupController>,
    after: Option<String>,
    on_event: Channel<SetupEvent>,
) -> CommandResult<String> {
    let run = {
        let state = handle.state::<DesktopState>();
        let _guard = state
            .agent_config_diagnostic_commit_guard()
            .map_err(command_error)?;
        let environment = controller.checked_environment().map_err(command_error)?;
        let run = Arc::new(SetupRun {
            generation: uuid::Uuid::new_v4().to_string(),
            cancelled: Arc::new(AtomicBool::new(false)),
            aborted: tokio::sync::Notify::new(),
            npx_launchable: environment.npx_launchable,
            suppressed: Mutex::new(BTreeSet::new()),
            channel: on_event.clone(),
        });
        let mut active = controller
            .active
            .lock()
            .map_err(|_| command_error(SetupError::new("setup.probe-failed").into()))?;
        state.ensure_diagnostic_admission().map_err(command_error)?;
        if let Some(previous) = active.replace(run.clone()) {
            previous.cancel();
        }
        state.setup_active.store(true, Ordering::Release);
        run
    };
    let generation = run.generation.clone();
    let rollback_handle = handle.clone();
    let worker = std::thread::Builder::new()
        .name("onboarding-detection".into())
        .spawn(move || {
            let work = || -> anyhow::Result<()> {
                let state = handle.state::<DesktopState>();
                if run.cancelled.load(Ordering::Acquire) {
                    return Ok(());
                }
                let app = state.app()?;
                let (batch, next_cursor) = candidates(&app.load_settings()?, after.as_deref())?;
                let batch: BTreeMap<_, _> = batch
                    .into_iter()
                    .map(|candidate| (candidate.id.clone(), candidate))
                    .collect();
                let ids: Vec<_> = batch.keys().cloned().collect();
                for_each_diagnostic_agent(&ids, |id| {
                    let candidate = &batch[id];
                    let started = std::time::Instant::now();
                    let result = tauri::async_runtime::block_on(wait_for_setup_candidate(
                        &handle, &run, candidate,
                    ));
                    tracing::debug!(
                        agent_type = id.as_str(),
                        reason = "Setup",
                        elapsed_ms = started.elapsed().as_millis(),
                        failed = matches!(result, Outcome::Failed { .. }),
                        skipped = matches!(result, Outcome::Skipped),
                        cancelled = matches!(result, Outcome::Cancelled | Outcome::Superseded),
                        "agent probe request completed"
                    );
                    if let Outcome::Failed { error } = result {
                        publish_candidate_unavailable(
                            &run,
                            candidate,
                            &on_event,
                            doctor_failed(candidate, Some(error)),
                        );
                    }
                });
                publish(
                    &run,
                    &on_event,
                    SetupEvent::Finished {
                        generation: run.generation.clone(),
                        next_cursor,
                    },
                );
                Ok(())
            };
            if let Err(error) = work() {
                let error = command_error(error);
                publish(
                    &run,
                    &on_event,
                    SetupEvent::Failed {
                        generation: run.generation.clone(),
                        code: error.code,
                        params: error.params,
                    },
                );
                run.cancel();
            }
            if run.cancelled.load(Ordering::Acquire) {
                let controller = handle.state::<SetupController>();
                let _ = cancel_setup_detection(handle.clone(), controller, run.generation.clone());
            }
        });
    if let Err(error) = worker {
        cancel_setup_detection(rollback_handle, controller, generation.clone())?;
        return Err(command_error(error.into()));
    }
    Ok(generation)
}

#[tauri::command]
pub fn cancel_setup_detection(
    handle: AppHandle,
    controller: State<'_, SetupController>,
    generation: String,
) -> CommandResult<()> {
    let state = handle.state::<DesktopState>();
    let _guard = state
        .agent_config_diagnostic_commit_guard()
        .map_err(command_error)?;
    let mut active = controller
        .active
        .lock()
        .map_err(|_| command_error(SetupError::new("setup.probe-failed").into()))?;
    if active
        .as_ref()
        .is_some_and(|run| run.generation == generation)
    {
        if let Some(run) = active.take() {
            run.cancel();
        }
        state.setup_active.store(false, Ordering::Release);
    }
    Ok(())
}

#[tauri::command]
pub async fn probe_setup_model(
    handle: AppHandle,
    generation: String,
    agent_id: String,
    model_id: String,
) -> CommandResult<SetupAgentVm> {
    let started = std::time::Instant::now();
    let id: ManagedAgentId = agent_id.parse().map_err(command_error)?;
    let agent = id.clone();
    let result = wait_for_setup_model(handle, generation, id, model_id).await;
    tracing::debug!(
        agent_type = agent.as_str(),
        reason = "SetupModel",
        elapsed_ms = started.elapsed().as_millis(),
        failed = result.is_err(),
        "agent probe request completed"
    );
    result
}

async fn wait_for_setup_model(
    handle: AppHandle,
    generation: String,
    id: ManagedAgentId,
    model: String,
) -> CommandResult<SetupAgentVm> {
    let run = handle
        .state::<SetupController>()
        .current(&generation)
        .map_err(command_error)?;
    let cancelled = || command_error(SetupError::new("setup.probe-cancelled").into());
    let aborted = run.aborted.notified();
    if !run.allows(&id) {
        return Err(cancelled());
    }
    let version = gold_band::config::agent_launch_projection(&id, None).0;
    let state = handle.state::<DesktopState>();
    let worker = handle.clone();
    let selected = id.clone();
    let target = model.clone();
    let active = run.clone();
    let request =
        state.request_setup_model(id.clone(), version, &generation, &model, move |current| {
            let state = worker.state::<DesktopState>();
            match execute_setup_model(&state, &active, selected, version, target, current) {
                Ok(()) => Outcome::Updated,
                Err(error) => Outcome::error_with(&error.code, error.params),
            }
        });
    let outcome = tokio::select! {
        biased;
        _ = aborted => return Err(cancelled()),
        outcome = request => outcome,
    };
    match outcome {
        Outcome::Updated | Outcome::Unchanged => {}
        Outcome::Failed { error } => {
            return Err(crate::commands::CommandErrorVm {
                code: error.code,
                params: error.params,
            });
        }
        Outcome::Superseded => {
            return Err(command_error(
                SetupError::new("setup.configuration-conflict").into(),
            ));
        }
        _ => return Err(cancelled()),
    }
    // Project the committed observation, never the candidate supplied by an
    // earlier setup generation. No launch resolution or disk reads per waiter.
    let view_handle = handle.clone();
    let view_run = run.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = view_handle.state::<DesktopState>();
        let (config, diagnostic) = state
            .agent_observation(&id)
            .map_err(command_error)?
            .ok_or_else(|| command_error(SetupError::new("setup.agent-unavailable").into()))?;
        let latest = diagnostic
            .as_ref()
            .filter(|d| d.available)
            .and_then(|d| d.config_fingerprint.as_deref())
            .and_then(|f| current_agent_launch_generation(&id, f));
        if !view_run.allows(&id) || latest != Some(version) {
            return Err(command_error(
                SetupError::new("setup.configuration-conflict").into(),
            ));
        }
        Ok(managed_agent_vm(&id, &config, diagnostic.as_ref(), 0).into())
    })
    .await
    .map_err(|error| command_error(error.into()))?
}

fn execute_setup_model(
    state: &DesktopState,
    run: &SetupRun,
    id: ManagedAgentId,
    expected_generation: u64,
    model_id: String,
    current: &(dyn Fn() -> bool + Sync),
) -> CommandResult<()> {
    if !current() || !run.allows(&id) {
        return Err(command_error(
            SetupError::new("setup.probe-cancelled").into(),
        ));
    }
    let app = state.app().map_err(command_error)?;
    let settings = app.load_settings().map_err(command_error)?;
    let config = settings
        .agents
        .as_ref()
        .and_then(|agents| agents.get(&id))
        .cloned()
        .ok_or_else(|| command_error(SetupError::new("setup.agent-unavailable").into()))?;
    let isolated = config
        .launch_depends_on_cwd(&id)
        .then(IsolatedProbeDirectory::new)
        .transpose()
        .map_err(command_error)?;
    let launch = config
        .resolve_launch_in(
            &id,
            app.config.use_local_claude,
            app.config.require_local_claude_executable,
            isolated
                .as_ref()
                .map_or(std::path::Path::new("."), |dir| dir.0.as_std_path()),
        )
        .map_err(command_error)?;
    let launch_generation = current_agent_launch_generation(&id, &launch.fingerprint);
    let diagnostic = state
        .agent_observation(&id)
        .map_err(command_error)?
        .and_then(|(_, d)| d);
    if launch_generation != Some(expected_generation)
        || !diagnostic.is_some_and(|d| d.available && launch.owns_diagnostic(&d))
        || !launch.is_current_request(
            &config,
            app.config.use_local_claude,
            app.config.require_local_claude_executable,
        )
    {
        return Err(command_error(
            SetupError::new("setup.agent-unavailable").into(),
        ));
    }
    let candidate = SetupCandidate {
        id: id.clone(),
        config,
        expected_fingerprint: None,
    };
    let cwd = match isolated {
        Some(directory) => directory,
        None => IsolatedProbeDirectory::new().map_err(command_error)?,
    };
    let PreparedAdapter::Ready(adapter) = gold_band::onboarding::discovery::prepare_adapter(
        &candidate,
        launch.adapter.clone(),
        cwd.0.as_std_path(),
        run.npx_launchable,
    )
    .map_err(command_error)?
    else {
        return Err(command_error(
            SetupError::new("setup.agent-preparation-required").into(),
        ));
    };
    if !current() || !run.allows(&id) {
        return Err(command_error(
            SetupError::new("setup.probe-cancelled").into(),
        ));
    }
    tracing::debug!(
        agent_type = id.as_str(),
        reason = "SetupModel",
        "agent probe started"
    );
    let options = gold_band::acp::client::probe_prepared_model_with_control(
        &id,
        &adapter,
        cwd.0.clone(),
        app.paths.doctor_acp_dir(&id),
        &model_id,
        Some(&|| !current() || !run.allows(&id)),
    )
    .map_err(command_error)?;
    let _commit = state
        .agent_config_diagnostic_commit_guard()
        .map_err(command_error)?;
    if !current() || !run.allows(&id) {
        return Err(command_error(
            SetupError::new("setup.probe-cancelled").into(),
        ));
    }
    let app = state.app().map_err(command_error)?;
    let config = app
        .managed_agents()
        .get(&id)
        .ok_or_else(|| command_error(SetupError::new("setup.agent-unavailable").into()))?;
    if !launch.is_current_request(
        config,
        app.config.use_local_claude,
        app.config.require_local_claude_executable,
    ) || current_agent_launch_generation(&id, &launch.fingerprint) != launch_generation
    {
        return Err(command_error(
            SetupError::new("setup.configuration-conflict").into(),
        ));
    }
    state
        .record_setup_model(&id, &options)
        .map_err(command_error)?;
    Ok(())
}

#[tauri::command]
pub async fn preview_default_setup(
    handle: AppHandle,
    selection: DefaultSetupSelection,
) -> CommandResult<DefaultSetupPreview> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle
            .state::<DesktopState>()
            .app()
            .map_err(command_error)?;
        gold_band::onboarding::defaults::preview(&app, &selection).map_err(command_error)
    })
    .await
    .map_err(|error| command_error(error.into()))?
}

#[tauri::command]
pub async fn apply_default_setup(
    handle: AppHandle,
    request: ApplyDefaultSetup,
) -> CommandResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<DesktopState>();
        let app = state.app().map_err(command_error)?;
        if let Some(settings) = gold_band::onboarding::defaults::applied_settings(&app, &request)
            .map_err(command_error)?
        {
            state
                .update_settings_config(&settings)
                .map_err(command_error)?;
            crate::start_business_runtime(handle);
            return Ok(());
        }
        let _commit = state
            .agent_config_diagnostic_commit_guard()
            .map_err(command_error)?;
        let environment = handle
            .state::<SetupController>()
            .checked_environment()
            .map_err(command_error)?;
        let app = state.app().map_err(command_error)?;
        let settings = gold_band::onboarding::defaults::apply(&app, &request, &environment)
            .map_err(command_error)?;
        state
            .update_settings_config(&settings)
            .map_err(command_error)?;
        drop(_commit);
        crate::start_business_runtime(handle);
        Ok(())
    })
    .await
    .map_err(|error| command_error(error.into()))?
}

#[tauri::command]
pub fn save_setup_preferences(
    state: State<'_, DesktopState>,
    language: gold_band::config::DesktopLanguage,
    appearance: gold_band::config::AppearancePreference,
) -> CommandResult<()> {
    let app = state.app().map_err(command_error)?;
    let settings = gold_band::storage::configuration::with_configuration(
        &app.paths.user_gold_band_dir(),
        || {
            let mut settings = app.load_settings()?;
            settings.desktop_language = Some(language);
            settings.appearance = Some(appearance);
            gold_band::storage::save_settings_file(&app.paths.user_settings_file(), &settings)?;
            app.load_settings()
        },
    )
    .map_err(command_error)?;
    state
        .update_settings_config(&settings)
        .map_err(command_error)
}
