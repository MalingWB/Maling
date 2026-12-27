#[cfg(test)]
use gold_band::acp::commands::merge_command_sources;
#[cfg(test)]
use std::str::FromStr;
mod diagnostics;
mod observations;
mod probes;
pub(crate) use diagnostics::launch_inputs_equal;
use gold_band::acp::{commands::AcpCommandCatalogVm, session_config::AgentModelCatalogs};
use gold_band::config::{
    ResolvedAgentLaunch, activate_agent_launch, current_agent_launch_generation,
};
pub(crate) use observations::AgentCommandUpdate;
use observations::{CommandCatalogs, LiveQueue};
pub(crate) use probes::{Outcome, Reason, Scope, Target};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::acp::client::DoctorDeadline;
use gold_band::acp::commands::{
    AcpCommandCatalog, AcpCommandItem, catalog_key, project_id, scan_native_skill_commands,
};
use gold_band::acp::events::current_timestamp;
use gold_band::acp::session_config::{
    ModelBoundCatalogs, merge_doctor_model_bound_catalogs, project_authoring_capabilities,
    retarget_authoring_config_options, upsert_session_model_bound_catalog,
};
use gold_band::app::ActiveMetricTurn;
use gold_band::app::observability::{ExecutionObservabilityState, RuntimeLifecycleBus};
use gold_band::app::{
    App, ConnectionMcpEndpoint, NotificationDedup, ProviderDoctorProbe, RuntimeLifecycleEvent,
    RuntimeRecoveryCoordinator, TerminalSessionManager,
};
use gold_band::config::{
    ManagedAgentConfig, ManagedAgentId, ProviderDiagnosticSnapshot, RuntimeConfig, SettingsConfig,
    StateConfig,
};
use gold_band::provider::DoctorResult;
use gold_band::storage::{GoldBandPaths, active_storage_path_config, read_json, write_json};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::avatar::{complete_legacy_avatar_personalization, legacy_avatar_personalization};
use crate::conversation_workspace::WorkspaceIdentityMigrator;
use crate::updater::{
    PendingUpdate, PendingUpdateSource, UpdateCheckStatus, UpdateInfoVm, UpdateStatusVm,
    initial_update_status,
};
use crate::wallpaper::reconcile_wallpaper_personalization;
use crate::window_chrome::MainWindowPresence;

#[derive(Debug, Clone)]
pub struct DesktopContext {
    pub repo_root: Utf8PathBuf,
    pub config: RuntimeConfig,
    pub recent_workspaces: Vec<String>,
    pub needs_workspace: bool,
    /// The running listener and all request-scoped Apps share its authority.
    pub connection_mcp_endpoint: Option<ConnectionMcpEndpoint>,
}

static PROJECT_MANIFEST_IO_FAILURES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn provision_project_manifest_for_desktop(paths: &GoldBandPaths) -> Result<()> {
    let result = paths.provision_project_manifest().map(|_| ());
    if let Err(error) = &result
        && let Some(io_error) = project_manifest_io_error(error)
    {
        let failure_count = PROJECT_MANIFEST_IO_FAILURES.fetch_add(1, Ordering::Relaxed) + 1;
        if failure_count.is_power_of_two() {
            warn!(
                project_id = %paths.project_id,
                manifest_path = %paths.project_manifest_file(),
                failure_count,
                os_error_kind = ?io_error.kind(),
                raw_os_error = ?io_error.raw_os_error(),
                error = %error,
                "project manifest write or commit failed"
            );
        }
    }
    result
}

fn project_manifest_io_error(error: &anyhow::Error) -> Option<&std::io::Error> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
}

impl DesktopContext {
    pub fn from_current_dir() -> Result<(Self, StateConfig)> {
        let cwd = std::env::current_dir().context("failed to read current directory")?;
        let cwd = Utf8PathBuf::from_path_buf(cwd)
            .map_err(|_| anyhow::anyhow!("working directory is not valid UTF-8"))?;
        Self::from_workspace(resolve_initial_workspace(&cwd))
    }

    fn from_workspace(repo_root: Utf8PathBuf) -> Result<(Self, StateConfig)> {
        let resolved_repo_root = find_workspace_root(&repo_root);
        let needs_workspace = resolved_repo_root.is_none();
        let repo_root = resolved_repo_root.unwrap_or(repo_root);
        let paths = GoldBandPaths::new(repo_root.clone());
        gold_band::onboarding::initialization::initialize(&paths)?;
        let settings = load_desktop_settings(&paths)?;
        let state = WorkspaceIdentityMigrator::new(&paths)
            .load_state((!needs_workspace).then_some(repo_root.as_path()))
            .map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
        if !needs_workspace {
            provision_project_manifest_for_desktop(&paths)?;
        }
        let config = RuntimeConfig::default()
            .apply_settings(&settings)
            .apply_state(&state);
        let mut recent_workspaces = recent_workspaces(&state, &repo_root);
        if needs_workspace {
            recent_workspaces.retain(|w| w != repo_root.as_str());
        }
        Ok((
            Self {
                repo_root,
                config,
                recent_workspaces,
                needs_workspace,
                connection_mcp_endpoint: None,
            },
            state,
        ))
    }

    pub fn app(&self) -> App {
        App::for_desktop(self.repo_root.clone(), self.config.clone())
            .with_connection_mcp_endpoint(self.connection_mcp_endpoint.clone())
    }
}

pub type AgentDiagnosticState = ProviderDiagnosticSnapshot;

#[derive(Debug, Default)]
pub struct ConversationWorkspaceRecoveryReport {
    pub workspace_count: usize,
    pub candidate_count: usize,
    pub recovered_run_count: usize,
    pub consumed_candidate_count: usize,
    pub recovered_runs: Vec<RecoveredConversationRun>,
    pub blocked_project_ids: BTreeSet<String>,
    pub failures: Vec<ConversationWorkspaceRecoveryFailure>,
}

#[derive(Debug, Clone)]
pub struct RecoveredConversationRun {
    pub project_id: String,
    pub task_id: String,
    pub task_uuid: Option<String>,
    pub run_id: String,
    pub round_id: String,
    pub node_id: String,
    pub attempt_id: String,
    pub status: gold_band::domain::RunStatus,
    pub outcome: Option<gold_band::domain::RunOutcome>,
}

#[derive(Debug)]
pub struct ConversationWorkspaceRecoveryFailure {
    pub workspace_path: String,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy)]
pub enum UpdateBadgeSeenTarget {
    SettingsEntry,
    SettingsAdvanced,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationAttentionInput {
    pub background_message_title: Option<String>,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub round_id: Option<String>,
    pub node_id: Option<String>,
    pub attempt_id: Option<String>,
    pub outer_node_id: Option<String>,
    pub outer_attempt_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NotificationAttentionTarget<'a> {
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub run_id: &'a str,
    pub round_id: &'a str,
    pub node_id: &'a str,
    pub attempt_id: &'a str,
}

/// 前端当前展示的会话；窗口前台状态由后端在发送时向系统读取。
#[derive(Debug, Clone, Default)]
pub struct NotificationAttentionState {
    background_message_title: Option<String>,
    project_id: Option<String>,
    task_id: Option<String>,
    run_id: Option<String>,
    round_id: Option<String>,
    node_id: Option<String>,
    attempt_id: Option<String>,
    outer_node_id: Option<String>,
    outer_attempt_id: Option<String>,
}

impl NotificationAttentionState {
    fn update(&mut self, input: NotificationAttentionInput) {
        if input.background_message_title.is_some() {
            self.background_message_title = input.background_message_title;
        }
        self.project_id = input.project_id;
        self.task_id = input.task_id;
        self.run_id = input.run_id;
        self.round_id = input.round_id;
        self.node_id = input.node_id;
        self.attempt_id = input.attempt_id;
        self.outer_node_id = input.outer_node_id;
        self.outer_attempt_id = input.outer_attempt_id;
    }

    pub fn should_notify(
        &self,
        target: &NotificationAttentionTarget<'_>,
        require_session_match: bool,
        presence: MainWindowPresence,
    ) -> bool {
        if presence == MainWindowPresence::Background {
            return true;
        }
        if self.project_id.as_deref() != Some(target.project_id)
            || self.task_id.as_deref() != Some(target.task_id)
            || self.run_id.as_deref() != Some(target.run_id)
        {
            return true;
        }
        if !require_session_match {
            return false;
        }
        self.round_id.as_deref() != Some(target.round_id)
            || self.node_id.as_deref() != Some(target.node_id)
            || self.attempt_id.as_deref() != Some(target.attempt_id)
    }
}

const MAX_CONCURRENT_AGENT_DIAGNOSTICS: usize = 4;

#[derive(Default)]
struct AgentDiagnosticRuns {
    book: Mutex<probes::Book>,
    available: Condvar,
}

pub(crate) struct AgentDiagnosticGuard<'a> {
    runs: &'a Arc<AgentDiagnosticRuns>,
    agent_id: ManagedAgentId,
}

impl AgentDiagnosticRuns {
    fn acquire(self: &Arc<Self>, agent_id: &ManagedAgentId) -> Result<AgentDiagnosticGuard<'_>> {
        self.acquire_cancellable(agent_id, &AtomicBool::new(false))
    }

    fn acquire_cancellable(
        self: &Arc<Self>,
        agent_id: &ManagedAgentId,
        cancelled: &AtomicBool,
    ) -> Result<AgentDiagnosticGuard<'_>> {
        let mut book = self
            .book
            .lock()
            .map_err(|_| anyhow::anyhow!("agent diagnostic lock poisoned"))?;
        while book.active.contains(agent_id)
            || book.active.len() >= MAX_CONCURRENT_AGENT_DIAGNOSTICS
        {
            if book.closed || cancelled.load(Ordering::Acquire) {
                anyhow::bail!(gold_band::onboarding::model::SetupError::new(
                    "setup.probe-cancelled"
                ));
            }
            book = self
                .available
                .wait_timeout(book, std::time::Duration::from_millis(100))
                .map_err(|_| anyhow::anyhow!("agent diagnostic lock poisoned"))?
                .0;
        }
        if book.closed || cancelled.load(Ordering::Acquire) {
            anyhow::bail!(gold_band::onboarding::model::SetupError::new(
                "setup.probe-cancelled"
            ));
        }
        book.active.insert(agent_id.clone());
        Ok(AgentDiagnosticGuard {
            runs: self,
            agent_id: agent_id.clone(),
        })
    }
}

impl Drop for AgentDiagnosticGuard<'_> {
    fn drop(&mut self) {
        let mut book = self
            .runs
            .book
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        book.active.remove(&self.agent_id);
        drop(book);
        self.runs.available.notify_all();
        self.runs.dispatch();
    }
}

pub(crate) fn for_each_diagnostic_agent(
    agent_ids: &[ManagedAgentId],
    probe: impl Fn(&ManagedAgentId) + Sync,
) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..agent_ids.len().min(MAX_CONCURRENT_AGENT_DIAGNOSTICS) {
            scope.spawn(|| {
                while let Some(agent_id) = agent_ids.get(next.fetch_add(1, Ordering::Relaxed)) {
                    probe(agent_id);
                }
            });
        }
    });
}

/// Tauri-managed holder for the in-memory terminal session manager.
///
/// The manager is transient (no persistence) and must outlive individual Tauri
/// command calls, so it lives here rather than on the ephemeral `App`. The
/// event sink is wired to `app.emit` at setup time, when the `AppHandle` is
/// available.
///
/// R3-1 (review round 3): this is a bare `Arc` — the manager's whole state is
/// interior-mutable (`local: Arc<Mutex<..>>`, `session_count: Arc<AtomicUsize>`,
/// `remote: Arc<SshSessionManager>`) and every public method takes `&self`, so
/// an outer `Mutex` added nothing but serialization. Worse, `close` runs the
/// slow ConPTY teardown (seconds-long freeze on Windows) while the caller still
/// holds the outer guard, stalling every other terminal command for the whole
/// teardown. An earlier "drop the guard before `close` runs" comment relied on
/// a wrong reading of Rust block evaluation order (the guard drops at the END
/// of the block, so `close` ran under the lock) — removing the outer lock is
/// the actual fix, not a lock-scope dance.
pub struct TerminalSessionState(pub Arc<TerminalSessionManager>);

/// Bounded per-session output buffer accumulated by the terminal event sink.
///
/// `TerminalHistory` is a JS module in each webview, so it is NOT shared across
/// the main window and a detached pop-out window: the detached webview's copy is
/// destroyed when that window closes, losing anything produced while detached.
/// This backend store is the single source of truth. Every output chunk the sink
/// sees is appended here (decoded), and any window replays it on `TerminalView`
/// mount — so a session's history survives window detach/reattach.
pub struct TerminalHistoryStore(
    pub Arc<Mutex<std::collections::HashMap<String, gold_band::app::BoundedTerminalHistory>>>,
);

struct DesktopUpdateState {
    status: Arc<UpdateStatusVm>,
    pending: Option<PendingUpdate>,
    // At most one background poll can join the current manual manifest check.
    poll: Option<tokio::sync::oneshot::Sender<crate::updater::UpdateCheckOutcome>>,
}

pub struct DesktopState {
    pub(crate) agent_selection: std::sync::OnceLock<Arc<gold_band::app::AgentSelection>>,
    pub(crate) setup_active: AtomicBool,
    pub(crate) business_runtime_started: AtomicBool,
    context: Mutex<DesktopContext>,
    scheduled_service: Mutex<Option<Arc<crate::scheduled_service::ScheduledTaskService>>>,
    /// 上游交付引用解析器（M5-cf，`$upstream.completion-output` 令牌消费端）。setup 后装入，
    /// `app()` 组装时挂载——引擎回调式介入的既有模式（同 lifecycle_bus 共享件）。
    upstream_output_resolver:
        Mutex<Option<Arc<dyn gold_band::app::upstream::UpstreamOutputResolver>>>,
    /// 完成输出协议区段解析器（M5-cg 产出侧门禁，按节点身份的协议变体渲染端）。同上游
    /// 解析器的装入 / 挂载模式。
    completion_protocol_section_resolver:
        Mutex<Option<Arc<dyn gold_band::app::upstream::CompletionProtocolSectionResolver>>>,
    scheduler_coordinator: Mutex<Option<crate::scheduled_runtime::SchedulerCoordinatorHandle>>,
    scheduled_power: Mutex<
        crate::scheduled_runtime::power::ScheduledPowerManager<
            crate::scheduled_runtime::power::PlatformSleepInhibitor,
        >,
    >,
    /// Doctor health snapshots; replaced by every probe.
    agent_diagnostics: Arc<Mutex<BTreeMap<ManagedAgentId, AgentDiagnosticState>>>,
    /// Observed model-bound catalogs; owned by the Agent config, not by Doctor health.
    agent_model_catalogs: Arc<Mutex<BTreeMap<ManagedAgentId, AgentModelCatalogs>>>,
    agent_diagnostic_runs: Arc<AgentDiagnosticRuns>,
    // One in-process order for commits and snapshots of settings, health and
    // model catalogs. A wall clock or the launch generation cannot order these.
    agent_config_diagnostic_commit_lock: Mutex<u64>,
    diagnostics_started: AtomicBool,
    live_observations: Mutex<LiveQueue>,
    agent_command_catalogs: CommandCatalogs,
    agent_command_update: Mutex<Option<Arc<dyn Fn(AgentCommandUpdate<'_>) + Send + Sync>>>,
    updater: Mutex<DesktopUpdateState>,
    notification_attention: Mutex<NotificationAttentionState>,
    conversation_attention_write_lock: Arc<Mutex<()>>,
    /// 干预通知去重表（弹窗层统一管理，路径 A/B 共享同一实例）。
    notification_dedup: Arc<NotificationDedup>,
    lifecycle_bus: RuntimeLifecycleBus,
    observability_states:
        Arc<Mutex<std::collections::HashMap<String, ExecutionObservabilityState>>>,
    active_metric_turns: Arc<Mutex<std::collections::HashMap<String, ActiveMetricTurn>>>,
    runtime_recovery: Arc<RuntimeRecoveryCoordinator>,
    /// MCP 最近一次显式配置诊断结果；不代表正式会话进程状态。
    mcp_health: Mutex<BTreeMap<String, gold_band::config::McpServerDiagnosticState>>,
    /// 进程级心跳上报器（由生命周期总线驱动六类 reason）。
    heartbeat_reporter: Arc<crate::metrics::heartbeat::HeartbeatReporter>,
    im_runtime_initialization: Mutex<()>,
    im_runtime: Mutex<Option<Arc<crate::im_runtime::DesktopImRuntime>>>,
}

impl DesktopState {
    pub fn new(context: DesktopContext) -> Self {
        let persisted_diagnostics = load_persisted_agent_diagnostics(&context);
        let persisted_model_catalogs = load_persisted_agent_model_catalogs(&context);
        let agent_command_catalogs = observations::command_catalogs(&context);
        let updater_last_checked_at = context.config.desktop_updater_last_checked_at.clone();
        let runtime_recovery = RuntimeRecoveryCoordinator::new(
            GoldBandPaths::new(context.repo_root.clone()).core_db_path(),
        );
        Self {
            setup_active: AtomicBool::new(false),
            business_runtime_started: AtomicBool::new(false),
            context: Mutex::new(context),
            scheduled_service: Mutex::new(None),
            upstream_output_resolver: Mutex::new(None),
            completion_protocol_section_resolver: Mutex::new(None),
            agent_selection: std::sync::OnceLock::new(),
            scheduler_coordinator: Mutex::new(None),
            scheduled_power: Mutex::new(
                crate::scheduled_runtime::power::ScheduledPowerManager::new(
                    crate::scheduled_runtime::power::PlatformSleepInhibitor::default(),
                ),
            ),
            agent_diagnostics: Arc::new(Mutex::new(persisted_diagnostics)),
            agent_model_catalogs: Arc::new(Mutex::new(persisted_model_catalogs)),
            agent_diagnostic_runs: Arc::default(),
            agent_config_diagnostic_commit_lock: Mutex::new(0),
            diagnostics_started: AtomicBool::new(false),
            live_observations: Mutex::default(),
            agent_command_catalogs,
            agent_command_update: Mutex::new(None),
            updater: Mutex::new(DesktopUpdateState {
                status: Arc::new(initial_update_status(updater_last_checked_at)),
                pending: None,
                poll: None,
            }),
            notification_attention: Mutex::new(NotificationAttentionState::default()),
            conversation_attention_write_lock: Arc::new(Mutex::new(())),
            notification_dedup: Arc::new(NotificationDedup::new()),
            lifecycle_bus: RuntimeLifecycleBus::new(),
            observability_states: Arc::new(Mutex::new(std::collections::HashMap::new())),
            active_metric_turns: Arc::new(Mutex::new(std::collections::HashMap::new())),
            runtime_recovery,
            mcp_health: Mutex::new(BTreeMap::new()),
            heartbeat_reporter: crate::metrics::heartbeat::HeartbeatReporter::new(
                env!("CARGO_PKG_VERSION").to_string(),
            ),
            im_runtime_initialization: Mutex::new(()),
            im_runtime: Mutex::new(None),
        }
    }

    pub fn initialize_im_runtime(
        &self,
        create: impl FnOnce() -> Result<Option<Arc<crate::im_runtime::DesktopImRuntime>>>,
    ) -> Result<(Option<Arc<crate::im_runtime::DesktopImRuntime>>, bool)> {
        let _initialization = self
            .im_runtime_initialization
            .lock()
            .map_err(|_| anyhow::anyhow!("IM runtime initialization lock poisoned"))?;
        let slot = self
            .im_runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("IM runtime lock poisoned"))?;
        if let Some(runtime) = slot.as_ref() {
            return Ok((Some(runtime.clone()), false));
        }
        drop(slot);
        let Some(runtime) = create()? else {
            return Ok((None, false));
        };
        let mut slot = self
            .im_runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("IM runtime lock poisoned"))?;
        *slot = Some(runtime.clone());
        Ok((Some(runtime), true))
    }

    pub fn im_runtime(&self) -> Option<Arc<crate::im_runtime::DesktopImRuntime>> {
        self.im_runtime
            .lock()
            .ok()
            .and_then(|runtime| runtime.clone())
    }

    /// 发布真实用户活动事实；heartbeat 由异步 metrics subscriber 投影。
    pub fn record_heartbeat_activity(&self) -> Result<()> {
        self.lifecycle_bus
            .emit(RuntimeLifecycleEvent::UserActivityObserved);
        Ok(())
    }

    /// 发布应用启动/配置重评估事实；reporter 保证每进程只交付一次 appStarted。
    pub fn reevaluate_heartbeat_config(&self) -> Result<()> {
        self.lifecycle_bus
            .emit(RuntimeLifecycleEvent::ApplicationStarted);
        Ok(())
    }

    pub(crate) fn record_heartbeat_reason(
        &self,
        reason: crate::metrics::heartbeat::HeartbeatReason,
    ) -> Result<()> {
        let config = self.context()?;
        let settings = crate::metrics::heartbeat_settings(&config.config);
        self.heartbeat_reporter.record(&settings, reason);
        Ok(())
    }

    pub(crate) fn lifecycle_bus(&self) -> RuntimeLifecycleBus {
        self.lifecycle_bus.clone()
    }

    pub(crate) fn runtime_recovery(&self) -> Arc<RuntimeRecoveryCoordinator> {
        self.runtime_recovery.clone()
    }

    /// 读取 MCP 最近一次显式配置诊断结果（供列表 VM 附加展示）。
    pub fn mcp_health_snapshot(
        &self,
    ) -> Result<BTreeMap<String, gold_band::config::McpServerDiagnosticState>> {
        Ok(self
            .mcp_health
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp health lock poisoned"))?
            .clone())
    }

    /// 写入/更新单个 MCP 服务器最近一次显式配置诊断结果。
    pub fn record_mcp_health(
        &self,
        id: String,
        state: gold_band::config::McpServerDiagnosticState,
    ) -> Result<()> {
        self.mcp_health
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp health lock poisoned"))?
            .insert(id, state);
        Ok(())
    }

    pub fn clear_mcp_health(&self, id: &str) -> Result<()> {
        self.mcp_health
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp health lock poisoned"))?
            .remove(id);
        Ok(())
    }

    /// 干预通知去重表（共享实例）。路径 A/B 与 dismiss 命令均经此访问。
    pub fn notification_dedup(&self) -> Arc<NotificationDedup> {
        self.notification_dedup.clone()
    }

    pub fn update_notification_attention(&self, input: NotificationAttentionInput) -> Result<()> {
        self.notification_attention
            .lock()
            .map_err(|_| anyhow::anyhow!("notification attention lock poisoned"))?
            .update(input);
        Ok(())
    }

    pub fn background_message_title(&self) -> Option<String> {
        self.notification_attention
            .lock()
            .ok()?
            .background_message_title
            .clone()
    }

    pub fn should_send_notification(
        &self,
        target: &NotificationAttentionTarget<'_>,
        require_session_match: bool,
        presence: MainWindowPresence,
    ) -> bool {
        self.notification_attention
            .lock()
            .map(|state| state.should_notify(target, require_session_match, presence))
            .unwrap_or(true)
    }

    pub fn conversation_attention_write_guard(&self) -> Result<MutexGuard<'_, ()>> {
        self.conversation_attention_write_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("conversation attention write lock poisoned"))
    }

    pub fn conversation_attention_write_lock(&self) -> Arc<Mutex<()>> {
        self.conversation_attention_write_lock.clone()
    }

    pub fn app(&self) -> Result<App> {
        let context = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .clone();
        let diagnostics = self.agent_diagnostics.clone();
        let model_catalogs = self.agent_model_catalogs.clone();
        let metrics_enabled = crate::metrics::core_metrics_collection_enabled(&context.config);
        let app = App::for_desktop(context.repo_root, context.config)
            .with_connection_mcp_endpoint(context.connection_mcp_endpoint)
            .with_lifecycle_bus(self.lifecycle_bus.clone())
            .with_observability_states(self.observability_states.clone())
            .with_active_metric_turns(self.active_metric_turns.clone())
            .with_runtime_recovery(self.runtime_recovery.clone())
            .with_metrics_collection_enabled(metrics_enabled);
        // M5-cf：上游交付解析器非必装（装入前/未装时组装 App 不应失败），装了才挂。
        let resolver = self
            .upstream_output_resolver
            .lock()
            .map_err(|_| anyhow::anyhow!("upstream resolver lock poisoned"))?
            .clone();
        let app = match resolver {
            Some(resolver) => app.with_upstream_output_resolver(resolver),
            None => app,
        };
        // M5-cg：完成输出协议区段解析器同模式挂载。
        let protocol_resolver = self
            .completion_protocol_section_resolver
            .lock()
            .map_err(|_| anyhow::anyhow!("completion protocol resolver lock poisoned"))?
            .clone();
        let app = match protocol_resolver {
            Some(resolver) => app.with_completion_protocol_section_resolver(resolver),
            None => app,
        };
        let app = match self.agent_selection.get() {
            Some(on_selected) => app.with_agent_selection(Arc::clone(on_selected)),
            None => app,
        };
        Ok(app.with_provider_diagnostics_source(Arc::new(move || {
            Ok(project_agent_diagnostics(&diagnostics, &model_catalogs)?
                .into_iter()
                .map(|(agent_type, diagnostic)| (agent_type.as_str().to_string(), diagnostic))
                .collect())
        })))
    }

    pub fn recover_interrupted_conversation_workspaces(
        &self,
    ) -> Result<ConversationWorkspaceRecoveryReport> {
        let base_app = self.app()?;
        self.recover_interrupted_conversation_workspaces_with_app(&base_app)
    }

    #[cfg(test)]
    fn recover_interrupted_conversation_workspaces_from_candidates(
        &self,
    ) -> Result<ConversationWorkspaceRecoveryReport> {
        let base_app = self.app()?;
        self.recover_interrupted_conversation_workspaces_with_app(&base_app)
    }

    fn recover_interrupted_conversation_workspaces_with_app(
        &self,
        base_app: &App,
    ) -> Result<ConversationWorkspaceRecoveryReport> {
        let mut seen_workspaces = BTreeSet::new();
        let mut report = ConversationWorkspaceRecoveryReport::default();
        let candidates = self.runtime_recovery.list_persisted_candidates()?;
        report.candidate_count = candidates.len();

        for candidate in candidates {
            let workspace_path = candidate.workspace_path.trim();
            let repo_root = Utf8PathBuf::from(workspace_path);
            let paths = GoldBandPaths::new(repo_root.clone());
            seen_workspaces.insert(candidate.project_id.clone());
            if workspace_path.is_empty()
                || paths.project_id != candidate.project_id
                || !repo_root.is_dir()
                || paths.validate_project_manifest().is_err()
            {
                report
                    .blocked_project_ids
                    .insert(candidate.project_id.clone());
                report.failures.push(ConversationWorkspaceRecoveryFailure {
                    workspace_path: candidate.workspace_path.clone(),
                    code: "runtime.recovery-candidate-workspace-invalid",
                    message: "runtime recovery candidate workspace identity is unavailable"
                        .to_string(),
                });
                continue;
            }

            let workspace_app = base_app.with_repo_root(repo_root, base_app.config.clone());
            let run_path = workspace_app
                .paths
                .run_file(&candidate.task_id, &candidate.run_id);
            if !run_path.is_file() {
                if let Err(error) =
                    workspace_app.recover_pending_node_rerun(&candidate.task_id, &candidate.run_id)
                {
                    report
                        .blocked_project_ids
                        .insert(candidate.project_id.clone());
                    report.failures.push(ConversationWorkspaceRecoveryFailure {
                        workspace_path: candidate.workspace_path.clone(),
                        code: "runtime.workspace-recovery-failed",
                        message: format!("{error:#}"),
                    });
                    continue;
                }
            }
            if !run_path.is_file() {
                self.consume_runtime_recovery_candidate(&candidate, &mut report);
                continue;
            }
            match workspace_app.read_run_status(&candidate.task_id, &candidate.run_id) {
                Ok(run) if run.status != gold_band::domain::RunStatus::Running => {
                    self.consume_runtime_recovery_candidate(&candidate, &mut report);
                }
                Ok(run)
                    if run.execution.recovery_candidate_token.as_deref()
                        != Some(candidate.candidate_token.as_str()) =>
                {
                    self.consume_runtime_recovery_candidate(&candidate, &mut report);
                }
                Ok(_) => match workspace_app.run_pause(
                    &candidate.task_id,
                    &candidate.run_id,
                    gold_band::domain::PauseReason::ProcessInterrupted,
                ) {
                    Ok(recovered) => {
                        report.recovered_run_count += 1;
                        report.recovered_runs.push(RecoveredConversationRun {
                            project_id: candidate.project_id.clone(),
                            task_id: candidate.task_id.clone(),
                            task_uuid: recovered.task_uuid.clone(),
                            run_id: candidate.run_id.clone(),
                            round_id: recovered.current_round.unwrap_or_default(),
                            node_id: recovered.current_node.unwrap_or_default(),
                            attempt_id: recovered.current_attempt.unwrap_or_default(),
                            status: recovered.status,
                            outcome: recovered.outcome,
                        });
                        self.consume_runtime_recovery_candidate(&candidate, &mut report);
                    }
                    Err(error) => {
                        report
                            .blocked_project_ids
                            .insert(candidate.project_id.clone());
                        report.failures.push(ConversationWorkspaceRecoveryFailure {
                            workspace_path: candidate.workspace_path.clone(),
                            code: "runtime.workspace-recovery-failed",
                            message: format!("{error:#}"),
                        });
                    }
                },
                Err(error) => {
                    report
                        .blocked_project_ids
                        .insert(candidate.project_id.clone());
                    report.failures.push(ConversationWorkspaceRecoveryFailure {
                        workspace_path: candidate.workspace_path.clone(),
                        code: "runtime.workspace-recovery-failed",
                        message: format!("{error:#}"),
                    });
                }
            }
        }

        report.workspace_count = seen_workspaces.len();

        Ok(report)
    }

    fn consume_runtime_recovery_candidate(
        &self,
        candidate: &gold_band::storage::core_state::RuntimeRecoveryCandidate,
        report: &mut ConversationWorkspaceRecoveryReport,
    ) {
        match self.runtime_recovery.consume_persisted_candidate(candidate) {
            Ok(true) => report.consumed_candidate_count += 1,
            Ok(false) => {}
            Err(error) => {
                report
                    .blocked_project_ids
                    .insert(candidate.project_id.clone());
                report.failures.push(ConversationWorkspaceRecoveryFailure {
                    workspace_path: candidate.workspace_path.clone(),
                    code: "runtime.recovery-candidate-consume-failed",
                    message: format!("{error:#}"),
                });
            }
        }
    }

    pub fn configured_agents(&self) -> Result<BTreeMap<ManagedAgentId, ManagedAgentConfig>> {
        Ok(self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .config
            .agents
            .clone())
    }

    /// A remote commit may already hold its binding/file transaction. Never wait for
    /// unrelated settings I/O or copy the entire desktop context just to check authority.
    pub(crate) fn try_read_config<T>(
        &self,
        read: impl FnOnce(&RuntimeConfig) -> T,
    ) -> Result<Option<T>> {
        match self.context.try_lock() {
            Ok(context) => Ok(Some(read(&context.config))),
            Err(std::sync::TryLockError::WouldBlock) => Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                Err(anyhow::anyhow!("desktop state lock poisoned"))
            }
        }
    }

    pub(crate) fn try_multica_workspace_member(&self, workspace_id: &str) -> Result<Option<bool>> {
        self.try_read_config(|config| {
            config
                .desktop_multica_pat
                .as_deref()
                .is_some_and(|pat| !pat.trim().is_empty())
                && config
                    .desktop_multica_workspaces
                    .iter()
                    .any(|ws| ws.id == workspace_id)
        })
    }

    pub fn context(&self) -> Result<DesktopContext> {
        Ok(self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .clone())
    }

    pub fn install_scheduled_service(
        &self,
        service: Arc<crate::scheduled_service::ScheduledTaskService>,
    ) -> Result<()> {
        *self
            .scheduled_service
            .lock()
            .map_err(|_| anyhow::anyhow!("scheduled service lock poisoned"))? = Some(service);
        Ok(())
    }

    /// 装入上游交付引用解析器（M5-cf）：main.rs setup 在 AppHandle 可用后调用一次，
    /// [`Self::app`] 组装引擎 App 时挂载。重复装入覆盖前值（幂等，实际只装一次）。
    pub fn install_upstream_output_resolver(
        &self,
        resolver: Arc<dyn gold_band::app::upstream::UpstreamOutputResolver>,
    ) -> Result<()> {
        *self
            .upstream_output_resolver
            .lock()
            .map_err(|_| anyhow::anyhow!("upstream resolver lock poisoned"))? = Some(resolver);
        Ok(())
    }

    /// 装入完成输出协议区段解析器（M5-cg 产出侧门禁）：同上游解析器的装入模式。
    pub fn install_completion_protocol_section_resolver(
        &self,
        resolver: Arc<dyn gold_band::app::upstream::CompletionProtocolSectionResolver>,
    ) -> Result<()> {
        *self
            .completion_protocol_section_resolver
            .lock()
            .map_err(|_| anyhow::anyhow!("completion protocol resolver lock poisoned"))? =
            Some(resolver);
        Ok(())
    }

    /// Publishes the listening endpoint for subsequent command and workspace Apps.
    pub fn install_connection_mcp_endpoint(&self, endpoint: ConnectionMcpEndpoint) -> Result<()> {
        if !crate::commands::connection_mcp_enabled_for_channel() {
            anyhow::bail!(
                "connection MCP endpoint unavailable: remote connections disabled for channel `{}`",
                crate::channel::current_channel_config().channel
            );
        }
        let mut context = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        context.connection_mcp_endpoint = Some(endpoint);
        Ok(())
    }

    pub fn scheduled_service(&self) -> Result<Arc<crate::scheduled_service::ScheduledTaskService>> {
        self.scheduled_service
            .lock()
            .map_err(|_| anyhow::anyhow!("scheduled service lock poisoned"))?
            .clone()
            .ok_or_else(|| anyhow::anyhow!("scheduled service is not initialized"))
    }

    pub fn install_scheduler_coordinator(
        &self,
        coordinator: crate::scheduled_runtime::SchedulerCoordinatorHandle,
    ) -> Result<()> {
        *self
            .scheduler_coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("scheduler coordinator lock poisoned"))? =
            Some(coordinator);
        Ok(())
    }

    pub fn scheduler_coordinator(
        &self,
    ) -> Result<crate::scheduled_runtime::SchedulerCoordinatorHandle> {
        self.scheduler_coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("scheduler coordinator lock poisoned"))?
            .clone()
            .ok_or_else(|| anyhow::anyhow!("scheduler coordinator is not initialized"))
    }

    pub fn reconcile_scheduled_power(
        &self,
        enabled_job_count: usize,
        app_is_running: bool,
    ) -> Result<crate::scheduled_runtime::power::ScheduledPowerStatus> {
        let keep_awake_enabled = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .config
            .scheduled_keep_awake_enabled;
        Ok(self
            .scheduled_power
            .lock()
            .map_err(|_| anyhow::anyhow!("scheduled power lock poisoned"))?
            .reconcile(keep_awake_enabled, enabled_job_count, app_is_running))
    }

    pub fn reconcile_scheduled_power_setting(
        &self,
    ) -> Result<crate::scheduled_runtime::power::ScheduledPowerStatus> {
        let enabled_job_count = self.scheduled_power_status()?.enabled_job_count;
        self.reconcile_scheduled_power(enabled_job_count, true)
    }

    pub fn scheduled_power_status(
        &self,
    ) -> Result<crate::scheduled_runtime::power::ScheduledPowerStatus> {
        Ok(self
            .scheduled_power
            .lock()
            .map_err(|_| anyhow::anyhow!("scheduled power lock poisoned"))?
            .status())
    }

    pub fn update_settings_config(&self, settings: &SettingsConfig) -> Result<()> {
        let mut guard = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        let state: StateConfig =
            read_json(&GoldBandPaths::new(guard.repo_root.clone()).user_state_file())
                .unwrap_or_default();
        guard.config = RuntimeConfig::default()
            .apply_settings(settings)
            .apply_state(&state);
        drop(guard);
        if let Ok(coordinator) = self.scheduler_coordinator() {
            let _ = coordinator.send(crate::scheduled_runtime::SchedulerCommand::SettingsChanged);
        }
        Ok(())
    }

    pub fn agent_diagnostics(&self) -> Result<BTreeMap<ManagedAgentId, AgentDiagnosticState>> {
        project_agent_diagnostics(&self.agent_diagnostics, &self.agent_model_catalogs)
    }

    /// Onboarding resolves each candidate outside the state lock. Snapshot
    /// only these two inputs, independent of the number of configured Agents.
    pub(crate) fn agent_launch_options(&self) -> Result<(bool, bool)> {
        let context = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        Ok((
            context.config.use_local_claude,
            context.config.require_local_claude_executable,
        ))
    }

    /// Collect one coherent registry event without cloning unrelated launch
    /// arguments, health snapshots or model catalogs for every startup probe.
    pub(crate) fn agent_observation(
        &self,
        id: &ManagedAgentId,
    ) -> Result<Option<(ManagedAgentConfig, Option<AgentDiagnosticState>)>> {
        let _guard = self.agent_config_diagnostic_commit_guard()?;
        self.agent_observation_locked(id)
    }

    pub(crate) fn agent_observation_locked(
        &self,
        id: &ManagedAgentId,
    ) -> Result<Option<(ManagedAgentConfig, Option<AgentDiagnosticState>)>> {
        let Some(config) = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .config
            .agents
            .get(id)
            .cloned()
        else {
            return Ok(None);
        };
        let mut diagnostic = self
            .agent_diagnostics
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .get(id)
            .cloned();
        if let Some(value) = &mut diagnostic {
            let models = self
                .agent_model_catalogs
                .lock()
                .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
            project_agent_capabilities(value, models.get(id));
        }
        Ok(Some((config, diagnostic)))
    }

    pub fn update_status(&self) -> Result<UpdateStatusVm> {
        Ok(self.update_snapshot()?.as_ref().clone())
    }

    pub(crate) fn update_snapshot(&self) -> Result<Arc<UpdateStatusVm>> {
        Ok(self
            .updater
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
            .status
            .clone())
    }

    /// Ready and the corresponding package can only be committed together.
    pub(crate) fn transition_update_status(
        &self,
        next: impl FnOnce(&Arc<UpdateStatusVm>) -> Option<UpdateStatusVm>,
    ) -> Option<Arc<UpdateStatusVm>> {
        self.transition_update_check(|status, _| next(status))
    }

    pub(crate) fn transition_update_check(
        &self,
        next: impl FnOnce(
            &Arc<UpdateStatusVm>,
            &mut Option<tokio::sync::oneshot::Sender<crate::updater::UpdateCheckOutcome>>,
        ) -> Option<UpdateStatusVm>,
    ) -> Option<Arc<UpdateStatusVm>> {
        let mut guard = self.updater.lock().ok()?;
        if guard.status.status == UpdateCheckStatus::Ready {
            return None;
        }
        let DesktopUpdateState {
            status: current,
            poll,
            ..
        } = &mut *guard;
        let mut status = next(current, poll)?;
        if status.status == UpdateCheckStatus::Ready {
            return None;
        }
        status.revision = current.revision + 1;
        // A download can supersede a check and release its waiting poll.
        *poll = None;
        guard.status = Arc::new(status);
        Some(guard.status.clone())
    }

    pub(crate) fn unpublish_startup_update(
        &self,
        revision: u64,
        unpublish: impl FnOnce() -> Result<(), crate::updater::UpdaterError>,
    ) -> Result<bool, crate::updater::UpdaterError> {
        let guard = self
            .updater
            .lock()
            .map_err(|_| crate::updater::UpdaterError::ContextUnavailable)?;
        if !PendingUpdateSource::Startup(revision).permits(&guard.status) {
            return Ok(false);
        }
        unpublish()?;
        Ok(true)
    }

    pub(crate) fn commit_pending_update(
        &self,
        pending: PendingUpdate,
        running_version: &str,
        source: PendingUpdateSource,
    ) -> Result<Option<Arc<UpdateStatusVm>>> {
        let mut guard = self
            .updater
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        let current = &guard.status;
        if !source.permits(current) {
            return Ok(None);
        }
        guard.status = Arc::new(UpdateStatusVm {
            revision: current.revision + 1,
            status: UpdateCheckStatus::Ready,
            checked_at: current.checked_at.clone(),
            update: Some(pending.info(running_version)),
            error: None,
            background: matches!(source, PendingUpdateSource::Startup(_)) || current.background,
        });
        guard.pending = Some(pending);
        guard.poll = None;
        Ok(Some(guard.status.clone()))
    }

    pub fn has_pending_update(&self) -> bool {
        self.updater
            .lock()
            .is_ok_and(|guard| guard.pending.is_some())
    }

    pub fn take_pending_update(&self) -> Option<PendingUpdate> {
        self.updater
            .lock()
            .ok()
            .and_then(|mut guard| guard.pending.take())
    }

    pub fn persist_updater_last_checked_at(&self, checked_at: Option<String>) -> Result<()> {
        let mut guard = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        let app = guard.app();
        let state = app.set_user_desktop_updater_last_checked_at(checked_at)?;
        guard.config = guard.config.clone().apply_state(&state);
        Ok(())
    }

    pub fn mark_update_badge_seen(
        &self,
        target: UpdateBadgeSeenTarget,
        version: String,
    ) -> Result<RuntimeConfig> {
        let mut guard = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        let app = guard.app();
        let mut next_badges = guard.config.desktop_update_badges.clone();
        match target {
            UpdateBadgeSeenTarget::SettingsEntry => {
                next_badges.settings_entry_seen_version = Some(version);
            }
            UpdateBadgeSeenTarget::SettingsAdvanced => {
                next_badges.settings_advanced_seen_version = Some(version);
            }
        }
        let state = app.set_user_desktop_update_badges(next_badges)?;
        guard.config = guard.config.clone().apply_state(&state);
        Ok(guard.config.clone())
    }

    pub fn persist_available_update(&self, update: Option<UpdateInfoVm>) -> Result<RuntimeConfig> {
        let mut guard = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        let app = guard.app();
        let available_update = update.map(|update| gold_band::config::DesktopAvailableUpdate {
            version: update.version,
            current_version: update.current_version,
            notes: update.notes,
            pub_date: update.pub_date,
        });
        let state = app.set_user_desktop_available_update(available_update)?;
        guard.config = guard.config.clone().apply_state(&state);
        Ok(guard.config.clone())
    }

    pub(crate) fn ensure_diagnostic_admission(&self) -> Result<()> {
        let book = self
            .agent_diagnostic_runs
            .book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if book.closed {
            anyhow::bail!(gold_band::onboarding::model::SetupError::new(
                "setup.probe-cancelled"
            ));
        }
        Ok(())
    }

    pub(crate) fn stop_diagnostics(&self) {
        self.agent_diagnostic_runs.begin_shutdown();
    }

    pub(crate) fn agent_diagnostic_guard(
        &self,
        agent_id: &ManagedAgentId,
    ) -> Result<AgentDiagnosticGuard<'_>> {
        self.agent_diagnostic_runs.acquire(agent_id)
    }

    pub(crate) fn persist_setup_success(
        &self,
        candidate: &gold_band::onboarding::discovery::SetupCandidate,
        launch: &ResolvedAgentLaunch,
        diagnostic: AgentDiagnosticState,
        cancelled: &AtomicBool,
    ) -> Result<()> {
        let app = self.app()?;
        let settings = gold_band::onboarding::discovery::register_success(
            &app,
            candidate,
            launch,
            &diagnostic,
            cancelled,
        )?;
        if activate_agent_launch(&candidate.id, Some(&launch.fingerprint)) == 0 {
            return Err(gold_band::onboarding::model::SetupError::new(
                "setup.configuration-conflict",
            )
            .into());
        }
        // The persisted snapshot already exists before any in-memory/UI publication.
        self.agent_diagnostics
            .lock()
            .map_err(|_| anyhow::anyhow!("diagnostic lock poisoned"))?
            .insert(candidate.id.clone(), diagnostic);
        self.update_settings_config(&settings)
    }

    pub(crate) fn record_setup_model(
        &self,
        agent_id: &ManagedAgentId,
        options: &serde_json::Value,
    ) -> Result<()> {
        let fingerprint = self
            .agent_diagnostics
            .lock()
            .unwrap()
            .get(agent_id)
            .and_then(|d| d.config_fingerprint.clone())
            .context("agent.not-configured")?;
        self.record_model_bound_observation(agent_id, &fingerprint, options)
            .map(|_| ())
    }

    pub fn agent_config_diagnostic_commit_guard(&self) -> Result<MutexGuard<'_, u64>> {
        let mut revision = self
            .agent_config_diagnostic_commit_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("agent config/diagnostic commit lock poisoned"))?;
        // Allocate before observing or mutating any field, while the same lock
        // excludes every publisher. Gaps do not imply a missed notification.
        *revision = revision
            .checked_add(1)
            .context("agent.observation-revision-exhausted")?;
        Ok(revision)
    }

    pub fn set_workspace(&self, repo_root: Utf8PathBuf) -> Result<DesktopContext> {
        let repo_root = find_workspace_root(&repo_root).unwrap_or(repo_root);
        provision_project_manifest_for_desktop(&GoldBandPaths::new(repo_root.clone()))?;
        let next_context = {
            let mut guard = self
                .context
                .lock()
                .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
            let app = App::with_config(repo_root.clone(), guard.config.clone());
            let workspace = repo_root.to_string();
            let state = app.record_user_recent_desktop_workspace(&workspace)?;
            let settings = app.load_settings()?;
            guard.repo_root = repo_root;
            guard.config = RuntimeConfig::default()
                .apply_settings(&settings)
                .apply_state(&state);
            guard.recent_workspaces = recent_workspaces(&state, &guard.repo_root);
            guard.needs_workspace = false;
            guard.clone()
        };
        Ok(next_context)
    }

    pub fn remove_recent_workspace(&self, workspace: &str) -> Result<DesktopContext> {
        let mut guard = self
            .context
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
        let app = guard.app();
        let state = app.remove_user_recent_desktop_workspace(workspace)?;
        guard.config = guard.config.clone().apply_state(&state);
        guard.recent_workspaces = recent_workspaces(&state, &guard.repo_root);
        if guard.needs_workspace {
            let current = guard.repo_root.to_string();
            guard.recent_workspaces.retain(|w| w != &current);
        }
        Ok(guard.clone())
    }

    fn persist_agent_diagnostics(
        &self,
        diagnostics: &BTreeMap<ManagedAgentId, AgentDiagnosticState>,
    ) -> Result<()> {
        let repo_root = self.context()?.repo_root;
        let path = GoldBandPaths::new(repo_root).agent_diagnostics_file();
        write_json(&path, diagnostics)
    }

    fn persist_agent_model_catalogs(
        &self,
        catalogs: &BTreeMap<ManagedAgentId, AgentModelCatalogs>,
    ) -> Result<()> {
        let repo_root = self.context()?.repo_root;
        let path = GoldBandPaths::new(repo_root).agent_model_catalogs_file();
        write_json(&path, catalogs)
    }
}

fn diagnostic_state_from_result(result: DoctorResult) -> AgentDiagnosticState {
    ProviderDiagnosticSnapshot {
        config_fingerprint: None,
        available: result.available,
        error: result.error,
        checked_at: current_timestamp(),
        capabilities: result.capabilities,
    }
}

fn load_persisted_agent_diagnostics(
    context: &DesktopContext,
) -> BTreeMap<ManagedAgentId, AgentDiagnosticState> {
    read_json(&GoldBandPaths::new(context.repo_root.clone()).agent_diagnostics_file())
        .unwrap_or_default()
}

fn load_persisted_agent_model_catalogs(
    context: &DesktopContext,
) -> BTreeMap<ManagedAgentId, AgentModelCatalogs> {
    read_json(&GoldBandPaths::new(context.repo_root.clone()).agent_model_catalogs_file())
        .unwrap_or_default()
}

fn project_agent_diagnostics(
    diagnostics: &Mutex<BTreeMap<ManagedAgentId, AgentDiagnosticState>>,
    model_catalogs: &Mutex<BTreeMap<ManagedAgentId, AgentModelCatalogs>>,
) -> Result<BTreeMap<ManagedAgentId, AgentDiagnosticState>> {
    let mut diagnostics = diagnostics
        .lock()
        .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?
        .clone();
    let model_catalogs = model_catalogs
        .lock()
        .map_err(|_| anyhow::anyhow!("desktop state lock poisoned"))?;
    for (agent_id, diagnostic) in &mut diagnostics {
        project_agent_capabilities(diagnostic, model_catalogs.get(agent_id));
    }
    Ok(diagnostics)
}

fn project_agent_capabilities(
    diagnostic: &mut AgentDiagnosticState,
    models: Option<&AgentModelCatalogs>,
) {
    diagnostic.capabilities = project_authoring_capabilities(
        diagnostic.capabilities.take(),
        models
            .filter(|m| diagnostic.config_fingerprint.as_ref() == Some(&m.config_fingerprint))
            .map(|m| &m.catalogs),
    );
}

fn resolve_initial_workspace(cwd: &Utf8Path) -> Utf8PathBuf {
    find_workspace_root(cwd).unwrap_or_else(|| cwd.to_path_buf())
}

fn find_workspace_root(start: &Utf8Path) -> Option<Utf8PathBuf> {
    nearest_parent_containing(start, ".git")
        .or_else(|| nearest_parent_containing(start, active_storage_path_config().config_dir_name))
}

fn nearest_parent_containing(start: &Utf8Path, marker: &str) -> Option<Utf8PathBuf> {
    let mut current = start;
    loop {
        if current.join(marker).is_dir() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

fn load_desktop_settings(paths: &GoldBandPaths) -> Result<SettingsConfig> {
    let mut settings = crate::multica::config::load_startup_settings(paths)?;
    let mut settings_changed = false;
    if settings.desktop_language.is_none() {
        settings.desktop_language = Some(gold_band::config::DesktopLanguage::from_system());
        settings_changed = true;
    }
    let mut avatar_migrated = false;
    if let Some(personalization) = settings.personalization.as_mut() {
        avatar_migrated =
            legacy_avatar_personalization(&paths.user_gold_band_dir(), personalization)
                .map_err(|error| anyhow::anyhow!(error.code))?;
        settings_changed |= avatar_migrated;
        match reconcile_wallpaper_personalization(&paths.user_gold_band_dir(), personalization) {
            Ok(changed) => settings_changed |= changed,
            Err(error) => warn!(
                error_code = error.code,
                "wallpaper personalization reconciliation skipped"
            ),
        }
    }
    if settings_changed {
        gold_band::storage::save_settings_file(&paths.user_settings_file(), &settings)?;
    }
    if avatar_migrated {
        complete_legacy_avatar_personalization(&paths.user_gold_band_dir())
            .map_err(|error| anyhow::anyhow!(error.code))?;
    }
    Ok(settings)
}

fn recent_workspaces(state: &StateConfig, repo_root: &Utf8Path) -> Vec<String> {
    let current = repo_root.to_string();
    let mut workspaces = vec![current.clone()];
    for workspace in &state.recent_desktop_workspaces {
        let workspace = workspace.trim();
        if !workspace.is_empty() && workspace != current && Utf8Path::new(workspace).is_dir() {
            workspaces.push(workspace.to_string());
        }
    }
    workspaces
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gold_band::config::DiagnosticError;
    use gold_band::domain::{NodeOutcome, NodeType, PauseReason, RoundTrigger, RunStatus, VERSION};
    use gold_band::runtime::{
        NodeState, RoundState, RunState, RuntimeAttemptLocator, RuntimeExecutionPhase,
        RuntimeExecutionState, TaskState,
    };
    use gold_band::storage::load_settings_file;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    // Use a child process so neither channel's home override leaks to parallel tests.
    pub(crate) fn with_isolated_home(test: impl FnOnce(&GoldBandPaths)) {
        const CHILD: &str = "GB_TEST_DAEMON_STARTUP_HOME";
        if std::env::var_os(CHILD).is_none() {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().join("home");
            let output = gold_band::process::background_command(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "--include-ignored",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .current_dir(root.path())
                .env(CHILD, &home)
                .env("GOLD_BAND_HOME", &home)
                .env("MALING_HOME", &home)
                .output()
                .unwrap();
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        gold_band::storage::configure_storage_paths(crate::channel::storage_path_config());
        let repo = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
        let paths = GoldBandPaths::new(repo);
        assert_eq!(
            paths.user_gold_band_dir(),
            Utf8PathBuf::from(std::env::var(CHILD).unwrap())
                .join(crate::channel::storage_path_config().config_dir_name)
        );
        test(&paths);
    }

    #[test]
    fn delayed_unrelated_settings_publication_cannot_change_new_task_marker() {
        with_isolated_home(|paths| {
            let state = DesktopState::new(DesktopContext {
                repo_root: paths.repo_root.clone(),
                config: RuntimeConfig::default(),
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            });
            let app = state.app().unwrap();
            app.set_commit_source_marker_enabled(true).unwrap();
            // Another preference was successfully written while ON. Pause before publication.
            let mut other = app.load_settings().unwrap();
            other.desktop_language = Some(gold_band::config::DesktopLanguage::En);
            app.save_settings(&other).unwrap();
            state.update_settings_config(&other).unwrap();
            let registered = state.app().unwrap(); // long-lived scheduler workspace
            app.set_commit_source_marker_enabled(false).unwrap();
            state
                .update_settings_config(&app.load_settings().unwrap())
                .unwrap();
            state.update_settings_config(&other).unwrap(); // late old publisher

            let disk = app.load_settings().unwrap();
            assert!(!disk.commit_source_marker_enabled);
            assert_eq!(disk.desktop_language, other.desktop_language);
            let mut create = gold_band::app::CreateConversationTaskCommand::new(
                gold_band::app::CONVERSATION_SOURCE_DESKTOP,
                "test source policy".into(),
                gold_band::config::ConversationRunMode::Direct,
            );
            create.direct_config = Some(
                serde_json::from_value(serde_json::json!({"agentType":"claude-acp"})).unwrap(),
            );
            for host in [state.app().unwrap(), registered] {
                assert!(!host.commit_source_marker_enabled().unwrap());
                let task = host.prepare_conversation_task(&create).unwrap();
                assert!(
                    !host
                        .task_show(task.task_id())
                        .unwrap()
                        .commit_source_marker_enabled
                );
            }
        });
    }

    fn seed_daemon_settings(paths: &GoldBandPaths, id: Option<&str>, pat: Option<&str>) {
        let mut settings = load_settings_file(&paths.user_settings_file()).unwrap();
        settings.desktop_multica_enabled = Some(true);
        settings.desktop_multica_base_url = Some("https://unused.invalid".into());
        settings.desktop_multica_daemon_id = id.map(String::from);
        settings.desktop_multica_pat = pat.map(String::from);
        settings.desktop_language = Some(gold_band::config::DesktopLanguage::from_system());
        settings.onboarding = Some(gold_band::onboarding::model::OnboardingState::ExistingInstall);
        gold_band::storage::save_settings_file(&paths.user_settings_file(), &settings).unwrap();
    }

    #[test]
    fn daemon_startup_fresh_and_logged_in_legacy_ids_survive_restart() {
        with_isolated_home(|paths| {
            let mut ids = BTreeSet::new();
            for (id, pat) in [
                (None, None),
                (None, Some("fixture")),
                (Some(""), Some("fixture")),
                (Some(" \t"), Some("fixture")),
            ] {
                if pat.is_some() {
                    seed_daemon_settings(paths, id, pat);
                } else {
                    assert!(!paths.user_settings_file().exists(), "clean channel home");
                }
                let load = || {
                    let (context, _) =
                        DesktopContext::from_workspace(paths.repo_root.clone()).unwrap();
                    context.config
                };
                let first = load();
                let id = crate::multica::config::get_daemon_id(&first)
                    .expect("enabled startup needs a durable ID before login/registration");
                assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
                assert!(ids.insert(id.clone()));
                let disk = load_settings_file(&paths.user_settings_file()).unwrap();
                assert_eq!(disk.desktop_multica_daemon_id.as_ref(), Some(&id));
                assert_eq!(disk.desktop_multica_pat.as_deref(), pat);
                assert_eq!(load().desktop_multica_daemon_id.as_ref(), Some(&id));
            }
        });
    }

    #[test]
    fn daemon_startup_keeps_existing_id_verbatim_without_rewriting_settings() {
        with_isolated_home(|paths| {
            let id = "  legacy-id  ";
            seed_daemon_settings(paths, Some(id), Some("fixture"));
            let before = std::fs::read(paths.user_settings_file()).unwrap();
            let (context, _) = DesktopContext::from_workspace(paths.repo_root.clone()).unwrap();
            assert_eq!(
                crate::multica::config::get_daemon_id(&context.config).as_deref(),
                Some(id)
            );
            assert_eq!(std::fs::read(paths.user_settings_file()).unwrap(), before);
        });
    }

    #[test]
    fn daemon_startup_changes_only_identity_in_persisted_document() {
        with_isolated_home(|paths| {
            seed_daemon_settings(paths, None, Some("fixture"));
            let file = paths.user_settings_file();
            let mut expected: serde_json::Value = read_json(&file).unwrap();
            expected["otherBuildSetting"] = serde_json::json!({"mode": 2});
            write_json(&file, &expected).unwrap();
            let (context, _) = DesktopContext::from_workspace(paths.repo_root.clone()).unwrap();
            let config = context.config;
            let mut actual: serde_json::Value = read_json(&file).unwrap();
            let key = "desktopMulticaDaemonId";
            assert_eq!(
                actual[key].as_str(),
                Some(config.desktop_multica_daemon_id.as_deref().unwrap())
            );
            actual[key] = expected[key].clone();
            assert_eq!(
                actual, expected,
                "identity initialization must preserve unrelated settings"
            );
        });
    }

    #[cfg(windows)]
    #[test]
    fn daemon_startup_write_failure_leaves_no_registerable_id() {
        use std::os::windows::fs::OpenOptionsExt;
        with_isolated_home(|paths| {
            seed_daemon_settings(paths, Some(" \t"), Some("fixture"));
            // Allow reads but not atomic replacement of settings.json.
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(paths.user_settings_file())
                .unwrap();
            let (context, _) = DesktopContext::from_workspace(paths.repo_root.clone())
                .expect("identity failure must not block desktop startup");
            assert_eq!(crate::multica::config::get_daemon_id(&context.config), None);
            assert_eq!(
                context.config.desktop_multica_pat.as_deref(),
                Some("fixture")
            );
            assert_eq!(
                load_settings_file(&paths.user_settings_file())
                    .unwrap()
                    .desktop_multica_daemon_id
                    .as_deref(),
                Some(" \t")
            );
            drop(held);
            let (recovered, _) = DesktopContext::from_workspace(paths.repo_root.clone()).unwrap();
            assert!(
                uuid::Uuid::parse_str(&recovered.config.desktop_multica_daemon_id.unwrap()).is_ok()
            );
        });
    }

    #[test]
    fn concurrent_first_starts_observe_one_committed_workspace_identity() {
        with_isolated_home(|paths| {
            let first = paths.repo_root.join("first");
            let second = paths.repo_root.join("second");
            for workspace in [&first, &second] {
                std::fs::create_dir_all(workspace).unwrap();
            }
            let barrier = std::sync::Barrier::new(2);
            let start = |workspace: &Utf8Path| {
                let migrator = WorkspaceIdentityMigrator::new(paths);
                barrier.wait();
                migrator.load_state(Some(workspace)).unwrap()
            };
            let (left, right) = std::thread::scope(|scope| {
                let other = scope.spawn(|| start(&second));
                (start(&first), other.join().unwrap())
            });
            let persisted: StateConfig = read_json(&paths.user_state_file()).unwrap();
            assert_eq!(persisted.conversation_workspaces.len(), 1);
            for state in [left, right] {
                assert_eq!(state.conversation_workspaces.len(), 1);
                assert_eq!(
                    state.conversation_workspaces[0].project_id,
                    persisted.conversation_workspaces[0].project_id
                );
            }
        });
    }

    #[test]
    fn daemon_startup_concurrent_initializers_agree_and_stale_config_edit_conflicts() {
        with_isolated_home(|paths| {
            seed_daemon_settings(paths, None, Some("fixture"));
            let mut stale = load_settings_file(&paths.user_settings_file()).unwrap();
            let barrier = std::sync::Barrier::new(2);
            let start = || {
                barrier.wait();
                let (context, _) = DesktopContext::from_workspace(paths.repo_root.clone()).unwrap();
                context.config.desktop_multica_daemon_id.unwrap()
            };
            let id = std::thread::scope(|s| {
                let other = s.spawn(start);
                let first = start();
                assert_eq!(other.join().unwrap(), first);
                first
            });
            stale.desktop_metrics_enabled = Some(true);
            assert!(
                gold_band::storage::save_settings_file(&paths.user_settings_file(), &stale)
                    .unwrap_err()
                    .is::<gold_band::storage::configuration::ConfigurationError>()
            );
            let current = load_settings_file(&paths.user_settings_file()).unwrap();
            assert_eq!(current.desktop_multica_daemon_id, Some(id));
            assert_eq!(current.desktop_multica_pat.as_deref(), Some("fixture"));
        });
    }

    fn doctor_probe(available: bool, code: Option<&str>) -> ProviderDoctorProbe {
        ProviderDoctorProbe {
            doctor: DoctorResult {
                available,
                error: code.map(|code| DiagnosticError {
                    code: code.to_string(),
                    params: serde_json::json!({}),
                    raw: None,
                }),
                capabilities: None,
            },
            commands: Ok(None),
            config_fingerprint: None,
        }
    }

    #[test]
    fn installed_connection_mcp_endpoint_is_shared_by_new_apps() {
        let (_root, state) = desktop_state();
        let endpoint = ConnectionMcpEndpoint::new(9123);
        let expected = endpoint.server_config(&gold_band::app::ConnectionRunLocator {
            project_id: state.app().unwrap().paths.project_id,
            task_id: "task-001".into(),
            run_id: "run-001".into(),
        });
        state.install_connection_mcp_endpoint(endpoint).unwrap();
        assert_eq!(
            state
                .app()
                .unwrap()
                .connection_mcp_server_for_run("task-001", "run-001"),
            Some(expected)
        );
    }

    fn desktop_state() -> (tempfile::TempDir, DesktopState) {
        let root = tempfile::tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(root.path().to_path_buf()).unwrap();
        (root, desktop_state_at(repo_root))
    }

    fn desktop_state_at(repo_root: Utf8PathBuf) -> DesktopState {
        DesktopState::new(DesktopContext {
            repo_root,
            config: RuntimeConfig::default(),
            recent_workspaces: Vec::new(),
            needs_workspace: false,
            connection_mcp_endpoint: None,
        })
    }

    #[test]
    fn desktop_manifest_io_failure_blocks_workspace_provision() {
        let root = tempfile::tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(root.path().join("workspace")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let paths = GoldBandPaths::new(repo_root.clone());
        let projects_dir = paths.runtime_root.parent().unwrap();
        std::fs::create_dir_all(projects_dir.parent().unwrap().as_std_path()).unwrap();
        std::fs::write(projects_dir.as_std_path(), "blocking file").unwrap();

        let result = provision_project_manifest_for_desktop(&paths);

        assert!(result.is_err());
        assert!(projects_dir.is_file());
        assert!(!paths.project_manifest_file().exists());
    }

    #[test]
    fn desktop_manifest_integrity_failure_blocks_workspace_boundary() {
        let root = tempfile::tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(root.path().join("workspace")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let paths = GoldBandPaths::new(repo_root);
        paths.provision_project_manifest().unwrap();
        std::fs::write(paths.project_manifest_file().as_std_path(), "not json").unwrap();

        let result = provision_project_manifest_for_desktop(&paths);

        assert!(result.is_err());
    }

    #[test]
    fn pending_update_is_installed_at_most_once() {
        let (_root, state) = desktop_state();
        state
            .commit_pending_update(
                crate::updater::PendingUpdate {
                    version: "0.13.2".to_string(),
                    package: Utf8PathBuf::from("D:/Temp/gold-band-update/update-0.13.2.pkg"),
                    signature: "signature".to_string(),
                    update: None,
                },
                "0.13.1",
                PendingUpdateSource::Startup(state.update_status().unwrap().revision),
            )
            .unwrap()
            .unwrap();

        assert!(state.has_pending_update());
        assert_eq!(state.take_pending_update().unwrap().version, "0.13.2");
        assert!(state.take_pending_update().is_none());
        assert!(!state.has_pending_update());
    }

    #[test]
    fn update_status_transitions_are_single_flight() {
        use crate::updater::UpdateCheckStatus;
        let (_root, state) = desktop_state();
        let downloading = |current: &Arc<UpdateStatusVm>| {
            (current.status != UpdateCheckStatus::Downloading).then(|| UpdateStatusVm {
                status: UpdateCheckStatus::Downloading,
                ..current.as_ref().clone()
            })
        };

        assert!(state.transition_update_status(downloading).is_some());
        assert!(state.transition_update_status(downloading).is_none());
        assert_eq!(
            state.update_status().unwrap().status,
            UpdateCheckStatus::Downloading
        );
    }

    #[test]
    fn command_catalog_cache_miss_scans_skills_visible_in_a_worktree() {
        let (root, state) = desktop_state();
        let workspace = Utf8PathBuf::from_path_buf(root.path().join("fresh-worktree")).unwrap();
        let skill_dir = workspace.join(".claude/skills/worktree-skill");
        std::fs::create_dir_all(skill_dir.as_std_path()).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md").as_std_path(),
            "---\nname: worktree-skill\ndescription: Visible from the worktree\n---\n",
        )
        .unwrap();
        let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
        let key = Scope::new(&project_id(&workspace), &workspace).catalog_key(&agent_id);
        assert!(
            !state
                .agent_command_catalogs
                .lock()
                .unwrap()
                .contains_key(&key)
        );

        let catalog = state
            .agent_command_catalog(&agent_id, &workspace)
            .unwrap()
            .unwrap();

        assert!(catalog.skill_commands.iter().any(|command| {
            command.name == "worktree-skill" && command.description == "Visible from the worktree"
        }));
        assert!(catalog.acp_commands.is_none());
        assert!(catalog.updated_at.is_none());
        assert!(
            !state
                .agent_command_catalogs
                .lock()
                .unwrap()
                .contains_key(&key)
        );
    }

    #[test]
    fn command_catalog_keeps_acp_commands_ahead_of_same_named_worktree_skills() {
        with_isolated_home(|paths| {
            let root = paths.repo_root.clone();
            let state = desktop_state_at(root.clone());
            let workspace =
                Utf8PathBuf::from_path_buf(root.as_std_path().join("active-worktree")).unwrap();
            let skill_dir = workspace.join(".claude/skills/review");
            std::fs::create_dir_all(skill_dir.as_std_path()).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md").as_std_path(),
                "---\nname: review\ndescription: Skill metadata\n---\n",
            )
            .unwrap();
            let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
            state
                .record_agent_commands(
                    &agent_id,
                    &workspace,
                    vec![AcpCommandItem {
                        name: "review".to_string(),
                        description: "ACP metadata".to_string(),
                        input_hint: Some("target".to_string()),
                        skill_source: None,
                    }],
                )
                .unwrap();

            let catalog = state
                .agent_command_catalog(&agent_id, &workspace)
                .unwrap()
                .unwrap();

            let merged = merge_command_sources(
                catalog.acp_commands.clone().unwrap(),
                catalog.skill_commands.clone(),
            );
            let review_commands = merged
                .iter()
                .filter(|command| command.name == "review")
                .collect::<Vec<_>>();
            assert_eq!(review_commands.len(), 1);
            assert_eq!(review_commands[0].description, "ACP metadata");
            assert_eq!(review_commands[0].input_hint.as_deref(), Some("target"));
            let skill_review = catalog
                .skill_commands
                .iter()
                .find(|command| command.name == "review")
                .unwrap();
            assert_eq!(skill_review.description, "Skill metadata");
            assert_eq!(
                skill_review.skill_source.as_deref(),
                Some("./.claude/skills/review")
            );
        });
    }

    #[test]
    fn command_catalog_emits_only_for_changed_content_in_its_project() {
        with_isolated_home(|paths| {
            let root = paths.repo_root.clone();
            let state = desktop_state_at(root.clone());
            let workspace =
                Utf8PathBuf::from_path_buf(root.as_std_path().join("command-events")).unwrap();
            std::fs::create_dir_all(&workspace).unwrap();
            let notifications = Arc::new(Mutex::new(Vec::new()));
            let received = notifications.clone();
            state.set_agent_command_update(move |catalog| {
                received
                    .lock()
                    .unwrap()
                    .push((catalog.agent_type.to_owned(), catalog.project_id.to_owned()));
            });
            let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
            let first = state
                .record_agent_commands(&agent_id, &workspace, vec![])
                .unwrap();
            let second = state
                .record_agent_commands(&agent_id, &workspace, vec![])
                .unwrap();
            assert_eq!(first.updated_at, second.updated_at);
            assert_eq!(
                *notifications.lock().unwrap(),
                vec![(agent_id.as_str().to_string(), project_id(&workspace))]
            );
            state
                .record_agent_commands(
                    &agent_id,
                    &workspace,
                    vec![AcpCommandItem {
                        name: "changed".into(),
                        description: "changed".into(),
                        input_hint: None,
                        skill_source: None,
                    }],
                )
                .unwrap();
            assert_eq!(notifications.lock().unwrap().len(), 2);
        });
    }

    #[test]
    fn command_catalog_failed_persist_remains_retryable() {
        let (_root, state) = desktop_state();
        let workspace = state.context().unwrap().repo_root;
        let path = GoldBandPaths::new(workspace.clone()).agent_command_catalogs_file();
        std::fs::create_dir_all(&path).unwrap();
        let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
        assert!(
            state
                .record_agent_commands(&agent_id, &workspace, vec![])
                .is_err()
        );
        assert!(
            !state.agent_command_catalogs.lock().unwrap().contains_key(
                &Scope::new(&project_id(&workspace), &workspace).catalog_key(&agent_id)
            )
        );
        std::fs::remove_dir(&path).unwrap();
        state
            .record_agent_commands(&agent_id, &workspace, vec![])
            .unwrap();
        assert!(path.is_file());
    }

    #[test]
    fn command_catalog_only_projects_shadowed_skill_metadata_changes() {
        with_isolated_home(|paths| {
            let root = paths.repo_root.clone();
            let state = desktop_state_at(root.clone());
            let workspace =
                Utf8PathBuf::from_path_buf(root.as_std_path().join("skill-change")).unwrap();
            let skill = workspace.join(".claude/skills/review/SKILL.md");
            std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
            std::fs::write(&skill, "---\nname: review\ndescription: first\n---\n").unwrap();
            let notifications = Arc::new(AtomicUsize::new(0));
            let received = notifications.clone();
            state.set_agent_command_update(move |_| {
                received.fetch_add(1, Ordering::SeqCst);
            });
            let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
            let commands = vec![AcpCommandItem {
                name: "review".into(),
                description: "ACP wins".into(),
                input_hint: None,
                skill_source: None,
            }];
            let first = state
                .record_agent_commands(&agent_id, &workspace, commands.clone())
                .unwrap();
            std::fs::write(&skill, "---\nname: review\ndescription: updated\n---\n").unwrap();
            let second = state
                .record_agent_commands(&agent_id, &workspace, commands)
                .unwrap();
            assert_eq!(first, second);
            assert_eq!(notifications.load(Ordering::SeqCst), 1);
            let vm = state
                .agent_command_catalog(&agent_id, &workspace)
                .unwrap()
                .unwrap();
            assert!(
                vm.skill_commands
                    .iter()
                    .any(|s| s.name == "review" && s.description == "updated")
            );
        });
    }

    fn write_completed_attempt_with_running_run(app: &App, candidate_token: Option<String>) {
        app.paths.provision_project_manifest().unwrap();
        let mut execution = RuntimeExecutionState::new(
            RuntimeExecutionPhase::StartingNode,
            Some(RuntimeAttemptLocator {
                round_id: "round-001".to_string(),
                node_id: "worker".to_string(),
                attempt_id: "attempt-001".to_string(),
                outer_node_id: None,
                outer_attempt_id: None,
            }),
            "2026-08-14T00:00:01Z",
        );
        execution.recovery_candidate_token = candidate_token;
        let run = RunState {
            connection_specs: Vec::new(),
            version: VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            status: RunStatus::Running,
            outcome: None,
            started_at: "2026-08-14T00:00:00Z".to_string(),
            updated_at: "2026-08-14T00:00:01Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("worker".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution,
        };
        let round = RoundState {
            version: VERSION.to_string(),
            id: "round-001".to_string(),
            run_id: "run-001".to_string(),
            index: 1,
            status: RunStatus::Running,
            outcome: None,
            trigger: RoundTrigger::Initial,
            started_at: "2026-08-14T00:00:00Z".to_string(),
            trace: Vec::new(),
            uuid: None,
        };
        let node = NodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: gold_band::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            node_id: "worker".to_string(),
            node_type: NodeType::Worker,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            status: RunStatus::Completed,
            outcome: Some(NodeOutcome::Success),
            started_at: "2026-08-14T00:00:00Z".to_string(),
            finished_at: Some("2026-08-14T00:00:01Z".to_string()),
            manual_check_pending: false,
            runtime_execution_id: None,
            resolved_config: Default::default(),
            uuid: None,
        };
        write_json(
            &app.paths.task_file("task-001"),
            &TaskState::new("task-001"),
        )
        .unwrap();
        write_json(&app.paths.run_file("task-001", "run-001"), &run).unwrap();
        write_json(
            &app.paths.round_file("task-001", "run-001", "round-001"),
            &round,
        )
        .unwrap();
        write_json(
            &app.paths
                .node_file("task-001", "run-001", "round-001", "worker", "attempt-001"),
            &node,
        )
        .unwrap();
    }

    #[test]
    fn startup_recovery_reads_only_cross_workspace_candidates() {
        let (root, state) = desktop_state();
        let workspace_a = Utf8PathBuf::from_path_buf(root.path().join("workspace-a")).unwrap();
        let workspace_b = Utf8PathBuf::from_path_buf(root.path().join("workspace-b")).unwrap();
        std::fs::create_dir_all(workspace_a.as_std_path()).unwrap();
        std::fs::create_dir_all(workspace_b.as_std_path()).unwrap();
        let base_app = state.app().unwrap();
        let workspace_b_app =
            base_app.with_repo_root(workspace_b.clone(), RuntimeConfig::default());
        state
            .runtime_recovery()
            .complete_startup_recovery(std::collections::HashSet::new())
            .unwrap();
        let registration = state
            .runtime_recovery()
            .begin(&workspace_b_app.paths, "task-001", "run-001")
            .unwrap();
        let candidate_token = registration.token().to_string();
        registration.commit();
        write_completed_attempt_with_running_run(&workspace_b_app, Some(candidate_token.clone()));
        let before = workspace_b_app.run_status("task-001", "run-001").unwrap();
        assert_eq!(before.status, RunStatus::Running);
        assert_eq!(
            before.execution.recovery_candidate_token.as_deref(),
            Some(candidate_token.as_str())
        );
        assert_eq!(
            state
                .runtime_recovery()
                .list_persisted_candidates()
                .unwrap()[0]
                .candidate_token,
            candidate_token
        );

        let report = state
            .recover_interrupted_conversation_workspaces_from_candidates()
            .unwrap();

        assert_eq!(report.workspace_count, 1);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.recovered_run_count, 1, "{report:?}");
        assert!(report.failures.is_empty());
        let run = workspace_b_app.run_status("task-001", "run-001").unwrap();
        let node: NodeState = read_json(&workspace_b_app.paths.node_file(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
        ))
        .unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
        assert_eq!(run.execution.phase, RuntimeExecutionPhase::Paused);
        assert_eq!(node.status, RunStatus::Completed);
        assert_eq!(node.outcome, Some(NodeOutcome::Success));
        assert!(
            state
                .runtime_recovery()
                .list_persisted_candidates()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn startup_recovery_consumes_core_db_candidate_once_across_desktop_state_instances() {
        let root = tempfile::tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(root.path().to_path_buf()).unwrap();
        let context = DesktopContext {
            repo_root,
            config: RuntimeConfig::default(),
            recent_workspaces: Vec::new(),
            needs_workspace: false,
            connection_mcp_endpoint: None,
        };

        let persisted_candidate = {
            let first_state = DesktopState::new(context.clone());
            let first_app = first_state.app().unwrap();
            first_state
                .runtime_recovery()
                .complete_startup_recovery(std::collections::HashSet::new())
                .unwrap();
            let registration = first_state
                .runtime_recovery()
                .begin(&first_app.paths, "task-001", "run-001")
                .unwrap();
            let candidate_token = registration.token().to_string();
            registration.commit();
            write_completed_attempt_with_running_run(&first_app, Some(candidate_token));

            assert!(first_app.paths.core_db_path().is_file());
            let candidates = first_state
                .runtime_recovery()
                .list_persisted_candidates()
                .unwrap();
            assert_eq!(candidates.len(), 1);
            candidates[0].clone()
        };

        let recovered_run = {
            let second_state = DesktopState::new(context.clone());
            assert_eq!(
                second_state
                    .runtime_recovery()
                    .list_persisted_candidates()
                    .unwrap(),
                vec![persisted_candidate]
            );

            let report = second_state
                .recover_interrupted_conversation_workspaces()
                .unwrap();
            assert_eq!(report.candidate_count, 1);
            assert_eq!(report.recovered_run_count, 1, "{report:?}");
            assert!(report.failures.is_empty());
            second_state
                .runtime_recovery()
                .complete_startup_recovery(report.blocked_project_ids.iter().cloned().collect())
                .unwrap();
            assert!(
                second_state
                    .runtime_recovery()
                    .list_persisted_candidates()
                    .unwrap()
                    .is_empty()
            );

            let run = second_state
                .app()
                .unwrap()
                .run_status("task-001", "run-001")
                .unwrap();
            assert_eq!(run.status, RunStatus::Paused);
            assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
            assert_eq!(run.execution.phase, RuntimeExecutionPhase::Paused);
            run
        };

        let third_state = DesktopState::new(context);
        let report = third_state
            .recover_interrupted_conversation_workspaces()
            .unwrap();
        assert_eq!(report.candidate_count, 0);
        assert_eq!(report.recovered_run_count, 0);
        assert_eq!(report.consumed_candidate_count, 0);
        let unchanged = third_state
            .app()
            .unwrap()
            .run_status("task-001", "run-001")
            .unwrap();
        assert_eq!(unchanged.status, recovered_run.status);
        assert_eq!(unchanged.pause_reason, recovered_run.pause_reason);
        assert_eq!(unchanged.execution.phase, recovered_run.execution.phase);
        assert_eq!(unchanged.updated_at, recovered_run.updated_at);
    }

    #[test]
    fn startup_recovery_isolates_a_broken_candidate_workspace() {
        let (root, state) = desktop_state();
        let broken = Utf8PathBuf::from_path_buf(root.path().join("broken-workspace")).unwrap();
        let healthy = Utf8PathBuf::from_path_buf(root.path().join("healthy-workspace")).unwrap();
        std::fs::create_dir_all(broken.as_std_path()).unwrap();
        std::fs::create_dir_all(healthy.as_std_path()).unwrap();
        let base_app = state.app().unwrap();
        let broken_app = base_app.with_repo_root(broken, RuntimeConfig::default());
        let healthy_app = base_app.with_repo_root(healthy, RuntimeConfig::default());
        broken_app.paths.provision_project_manifest().unwrap();
        state
            .runtime_recovery()
            .complete_startup_recovery(std::collections::HashSet::new())
            .unwrap();
        let broken_registration = state
            .runtime_recovery()
            .begin(&broken_app.paths, "task-broken", "run-broken")
            .unwrap();
        broken_registration.commit();
        let broken_run = broken_app.paths.run_file("task-broken", "run-broken");
        std::fs::create_dir_all(broken_run.parent().unwrap().as_std_path()).unwrap();
        std::fs::write(broken_run.as_std_path(), "not json").unwrap();
        let healthy_registration = state
            .runtime_recovery()
            .begin(&healthy_app.paths, "task-001", "run-001")
            .unwrap();
        let healthy_candidate_token = healthy_registration.token().to_string();
        healthy_registration.commit();
        write_completed_attempt_with_running_run(&healthy_app, Some(healthy_candidate_token));

        let report = state
            .recover_interrupted_conversation_workspaces_from_candidates()
            .unwrap();

        assert_eq!(report.workspace_count, 2);
        assert_eq!(report.candidate_count, 2);
        assert_eq!(report.recovered_run_count, 1, "{report:?}");
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.blocked_project_ids.len(), 1);
        assert_eq!(report.failures[0].code, "runtime.workspace-recovery-failed");
        assert_eq!(
            healthy_app
                .run_status("task-001", "run-001")
                .unwrap()
                .status,
            RunStatus::Paused
        );
        let remaining = state
            .runtime_recovery()
            .list_persisted_candidates()
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].task_id, "task-broken");
    }

    #[test]
    fn consumed_paused_candidate_does_not_affect_the_next_startup() {
        let (_root, state) = desktop_state();
        let app = state.app().unwrap();
        state
            .runtime_recovery()
            .complete_startup_recovery(std::collections::HashSet::new())
            .unwrap();
        let registration = state
            .runtime_recovery()
            .begin(&app.paths, "task-001", "run-001")
            .unwrap();
        let candidate_token = registration.token().to_string();
        registration.commit();
        write_completed_attempt_with_running_run(&app, Some(candidate_token));
        let mut paused = app.run_status("task-001", "run-001").unwrap();
        paused.status = RunStatus::Paused;
        paused.pause_reason = Some(PauseReason::WaitingForUserInput);
        paused.updated_at = "2026-08-14T00:00:02Z".to_string();
        paused
            .transition_current_execution(RuntimeExecutionPhase::Paused, paused.updated_at.clone())
            .unwrap();
        write_json(&app.paths.run_file("task-001", "run-001"), &paused).unwrap();

        let first = state
            .recover_interrupted_conversation_workspaces_from_candidates()
            .unwrap();
        let second = state
            .recover_interrupted_conversation_workspaces_from_candidates()
            .unwrap();

        assert_eq!(first.candidate_count, 1);
        assert_eq!(first.consumed_candidate_count, 1);
        assert_eq!(first.recovered_run_count, 0);
        assert_eq!(second.candidate_count, 0);
        let unchanged = app.run_status("task-001", "run-001").unwrap();
        assert_eq!(unchanged.status, RunStatus::Paused);
        assert_eq!(
            unchanged.pause_reason,
            Some(PauseReason::WaitingForUserInput)
        );
        assert_eq!(unchanged.execution.phase, RuntimeExecutionPhase::Paused);
    }

    #[test]
    fn stale_candidate_token_does_not_pause_a_newer_running_execution() {
        let (_root, state) = desktop_state();
        let app = state.app().unwrap();
        state
            .runtime_recovery()
            .complete_startup_recovery(std::collections::HashSet::new())
            .unwrap();
        let registration = state
            .runtime_recovery()
            .begin(&app.paths, "task-001", "run-001")
            .unwrap();
        registration.commit();
        write_completed_attempt_with_running_run(&app, Some("newer-candidate".to_string()));

        let report = state
            .recover_interrupted_conversation_workspaces_from_candidates()
            .unwrap();

        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.recovered_run_count, 0);
        assert_eq!(report.consumed_candidate_count, 1);
        assert!(report.blocked_project_ids.is_empty());
        let run = app.run_status("task-001", "run-001").unwrap();
        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(
            run.execution.recovery_candidate_token.as_deref(),
            Some("newer-candidate")
        );
        assert!(
            state
                .runtime_recovery()
                .list_persisted_candidates()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn startup_recovery_does_not_fallback_to_desktop_context_workspace() {
        let (_root, state) = desktop_state();
        let base_app = state.app().unwrap();
        write_completed_attempt_with_running_run(&base_app, None);

        let report = state
            .recover_interrupted_conversation_workspaces_from_candidates()
            .unwrap();

        assert_eq!(report.workspace_count, 0);
        assert_eq!(report.recovered_run_count, 0);
        assert_eq!(
            base_app.run_status("task-001", "run-001").unwrap().status,
            RunStatus::Running
        );
    }

    fn target() -> NotificationAttentionTarget<'static> {
        NotificationAttentionTarget {
            project_id: "project-1",
            task_id: "task-1",
            run_id: "run-1",
            round_id: "round-1",
            node_id: "node-1",
            attempt_id: "attempt-1",
        }
    }

    fn input() -> NotificationAttentionInput {
        NotificationAttentionInput {
            background_message_title: None,
            project_id: Some("project-1".to_string()),
            task_id: Some("task-1".to_string()),
            run_id: Some("run-1".to_string()),
            round_id: Some("round-1".to_string()),
            node_id: Some("node-1".to_string()),
            attempt_id: Some("attempt-1".to_string()),
            outer_node_id: None,
            outer_attempt_id: None,
        }
    }

    #[test]
    fn notification_attention_suppresses_foreground_selected_session() {
        let mut state = NotificationAttentionState::default();
        state.update(input());
        assert!(!state.should_notify(&target(), true, MainWindowPresence::Foreground));
    }

    #[test]
    fn notification_attention_notifies_when_window_in_background() {
        let mut state = NotificationAttentionState::default();
        state.update(input());
        assert!(state.should_notify(&target(), true, MainWindowPresence::Background));
    }

    #[test]
    fn notification_attention_notifies_different_or_unpresented_session() {
        let mut state = NotificationAttentionState::default();
        assert!(state.should_notify(&target(), true, MainWindowPresence::Foreground));

        let mut other_project = target();
        other_project.project_id = "project-2";
        state.update(input());
        assert!(state.should_notify(&other_project, true, MainWindowPresence::Foreground));

        let mut other = input();
        other.attempt_id = Some("attempt-2".to_string());
        state.update(other);
        assert!(state.should_notify(&target(), true, MainWindowPresence::Foreground));
        assert!(!state.should_notify(&target(), false, MainWindowPresence::Foreground));
    }

    #[test]
    fn session_live_catalog_upserts_authoring_cache_and_skips_unchanged() {
        let (_root, state) = desktop_state();
        let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
        {
            let mut diagnostics = state.agent_diagnostics.lock().unwrap();
            diagnostics.insert(
                agent_id.clone(),
                ProviderDiagnosticSnapshot {
                    config_fingerprint: Some("live-fixture".into()),
                    available: true,
                    error: None,
                    checked_at: "100Z".into(),
                    capabilities: Some(serde_json::json!({
                        "configOptions": [{
                            "id": "model",
                            "category": "model",
                            "currentValue": "grok-4.6",
                            "options": [
                                { "value": "grok-4.6" },
                                { "value": "gpt-5.6-luna" }
                            ]
                        }, {
                            "id": "fast",
                            "category": "model_config",
                            "options": [{ "value": "false" }, { "value": "true" }]
                        }]
                    })),
                },
            );
            state.agent_model_catalogs.lock().unwrap().insert(
                agent_id.clone(),
                AgentModelCatalogs {
                    config_fingerprint: "live-fixture".into(),
                    catalogs: ModelBoundCatalogs::from([(
                        "grok-4.6".to_string(),
                        serde_json::json!([{
                            "id": "fast",
                            "category": "model_config",
                            "options": [{ "value": "false" }, { "value": "true" }]
                        }]),
                    )]),
                },
            );
        }

        let luna = serde_json::json!([{
            "id": "model",
            "category": "model",
            "currentValue": "gpt-5.6-luna",
            "options": [{ "value": "gpt-5.6-luna" }]
        }, {
            "id": "context",
            "category": "model_config",
            "name": "Context",
            "options": [{ "value": "1m" }]
        }]);
        assert!(
            state
                .record_model_bound_observation(&agent_id, "live-fixture", &luna)
                .unwrap()
        );
        assert!(
            !state
                .record_model_bound_observation(&agent_id, "live-fixture", &luna)
                .unwrap()
        );

        let diagnostic = state
            .agent_diagnostics()
            .unwrap()
            .get(&agent_id)
            .cloned()
            .unwrap();
        let catalogs = diagnostic.capabilities.as_ref().unwrap()["modelBoundCatalogs"].clone();
        assert!(catalogs.get("grok-4.6").is_some());
        assert_eq!(
            catalogs["gpt-5.6-luna"][0]["id"],
            serde_json::json!("context")
        );
        let options = diagnostic.capabilities.as_ref().unwrap()["configOptions"]
            .as_array()
            .unwrap();
        assert_eq!(
            options[0]["currentValue"],
            serde_json::json!("gpt-5.6-luna")
        );
        assert_eq!(
            options[0]["options"],
            serde_json::json!([
                { "value": "grok-4.6" },
                { "value": "gpt-5.6-luna" }
            ])
        );
        assert_eq!(options[1]["id"], serde_json::json!("context"));
        assert!(options.iter().all(|option| option["id"] != "fast"));
        assert_eq!(diagnostic.checked_at, "100Z");
        let codex = ManagedAgentId::from_str("codex-acp").unwrap();
        assert!(
            state
                .record_model_bound_observation(&codex, "live-fixture", &luna)
                .unwrap()
        );
        assert!(
            state.agent_model_catalogs.lock().unwrap()[&codex]
                .catalogs
                .contains_key("gpt-5.6-luna")
        );
        assert!(!state.agent_diagnostics().unwrap().contains_key(&codex));
    }

    #[test]
    fn failed_doctor_keeps_observed_model_catalogs() {
        let (_root, state) = desktop_state();
        let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
        let doctor_caps = serde_json::json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "currentValue": "grok-4.6",
                "options": [{ "value": "grok-4.6" }, { "value": "gpt-5.6-luna" }]
            }, {
                "id": "fast",
                "category": "model_config",
                "options": [{ "value": "false" }, { "value": "true" }]
            }]
        });
        let healthy = || {
            let mut probe = doctor_probe(true, None);
            probe.doctor.capabilities = Some(doctor_caps.clone());
            Ok(probe)
        };
        state
            .refresh_agent_diagnostic_with_probe(&agent_id, |_, _| healthy())
            .unwrap();
        let luna = serde_json::json!([{
            "id": "model",
            "category": "model",
            "currentValue": "gpt-5.6-luna",
            "options": [{ "value": "gpt-5.6-luna" }]
        }, {
            "id": "context",
            "category": "model_config",
            "options": [{ "value": "1m" }]
        }]);
        assert!(
            state
                .record_model_bound_observation(
                    &agent_id,
                    &state
                        .app()
                        .unwrap()
                        .resolve_agent_launch(agent_id.as_str())
                        .unwrap()
                        .fingerprint,
                    &luna
                )
                .unwrap()
        );

        let failed = state
            .refresh_agent_diagnostic_with_probe(&agent_id, |_, _| {
                Ok(doctor_probe(false, Some("acp.doctor-timeout")))
            })
            .unwrap();
        assert!(!failed.available);
        state
            .refresh_agent_diagnostic_with_probe(&agent_id, |_, _| healthy())
            .unwrap();

        let diagnostic = state.agent_diagnostics().unwrap()[&agent_id].clone();
        let catalogs = &diagnostic.capabilities.as_ref().unwrap()["modelBoundCatalogs"];
        assert_eq!(
            catalogs["gpt-5.6-luna"][0]["id"],
            serde_json::json!("context")
        );
        assert_eq!(catalogs["grok-4.6"][0]["id"], serde_json::json!("fast"));
    }

    #[test]
    fn model_catalogs_persist_apart_from_health_and_reset_with_agent_config() {
        with_isolated_home(|paths| {
            let root = paths.repo_root.clone();
            let state = desktop_state_at(root.clone());
            let agent_id = ManagedAgentId::from_str("claude-acp").unwrap();
            let luna = serde_json::json!([{
                "id": "model",
                "category": "model",
                "currentValue": "gpt-5.6-luna",
                "options": [{ "value": "gpt-5.6-luna" }]
            }, {
                "id": "context",
                "category": "model_config",
                "options": [{ "value": "1m" }]
            }]);
            state
                .refresh_agent_diagnostic_with_probe(&agent_id, |_, _| {
                    let mut probe = doctor_probe(true, None);
                    probe.doctor.capabilities = Some(serde_json::json!({ "configOptions": luna }));
                    Ok(probe)
                })
                .unwrap();

            let paths = state.app().unwrap().paths;
            let health: serde_json::Value = read_json(&paths.agent_diagnostics_file()).unwrap();
            assert!(
                health["claude-acp"]["capabilities"]
                    .get("modelBoundCatalogs")
                    .is_none()
            );
            let reloaded = DesktopState::new(DesktopContext {
                connection_mcp_endpoint: None,
                repo_root: Utf8PathBuf::from_path_buf(root.as_std_path().to_path_buf()).unwrap(),
                config: RuntimeConfig::default(),
                recent_workspaces: Vec::new(),
                needs_workspace: false,
            });
            assert!(
                reloaded.model_known(
                    &agent_id,
                    &state
                        .app()
                        .unwrap()
                        .resolve_agent_launch(agent_id.as_str())
                        .unwrap()
                        .fingerprint,
                    "gpt-5.6-luna"
                )
            );
            let projected = reloaded.app().unwrap().provider_diagnostics();
            assert_eq!(
                projected["claude-acp"].capabilities.as_ref().unwrap()["modelBoundCatalogs"]["gpt-5.6-luna"]
                    [0]["id"],
                serde_json::json!("context")
            );

            reloaded.reset_agent_observations(&agent_id).unwrap();
            assert!(
                !reloaded.model_known(
                    &agent_id,
                    &state
                        .app()
                        .unwrap()
                        .resolve_agent_launch(agent_id.as_str())
                        .unwrap()
                        .fingerprint,
                    "gpt-5.6-luna"
                )
            );
            let persisted: BTreeMap<ManagedAgentId, AgentModelCatalogs> =
                read_json(&paths.agent_model_catalogs_file()).unwrap();
            assert!(!persisted.contains_key(&agent_id));
        });
    }

    #[test]
    fn lifecycle_tests_doctor_cleanup_does_not_trust_a_stale_pid() {
        let (_root, state) = desktop_state();
        let paths = GoldBandPaths::new(state.context().unwrap().repo_root);
        let dir = paths.doctor_acp_root_dir().join("synthetic");
        std::fs::create_dir_all(&dir).unwrap();
        let hint = dir.join("provider.pid");
        std::fs::write(&hint, u32::MAX.to_string()).unwrap();
        // Startup and shutdown must leave the unowned hint untouched. The
        // production API for signalling a raw PID no longer exists.
        let restarted = DesktopState::new(state.context().unwrap());
        restarted.ensure_diagnostic_admission().unwrap();
        restarted.stop_diagnostics();
        assert!(restarted.ensure_diagnostic_admission().is_err());
        assert_eq!(
            std::fs::read_to_string(&hint).unwrap(),
            u32::MAX.to_string()
        );
    }

    #[test]
    fn agent_diagnostic_other_agent_does_not_wait_for_running_doctor() {
        let (_root, state) = desktop_state();
        let state = Arc::new(state);
        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first = state.clone();
        let first_thread = std::thread::spawn(move || {
            let _guard = first
                .agent_diagnostic_guard(&"codex-acp".parse().unwrap())
                .unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();
        let (finished_tx, finished_rx) = mpsc::channel();
        let second = state.clone();
        let second_thread = std::thread::spawn(move || {
            let _guard = second
                .agent_diagnostic_guard(&"codebuddy-code".parse().unwrap())
                .unwrap();
            finished_tx.send(()).unwrap();
        });
        let independent = finished_rx.recv_timeout(Duration::from_secs(1)).is_ok();
        release_tx.send(()).unwrap();
        first_thread.join().unwrap();
        second_thread.join().unwrap();
        assert!(
            independent,
            "another Agent must start while the first probe is held open"
        );
    }

    #[test]
    fn agent_config_commit_does_not_wait_for_running_doctor() {
        let (_root, state) = desktop_state();
        let state = Arc::new(state);
        let (doctor_locked_tx, doctor_locked_rx) = mpsc::channel();
        let (release_doctor_tx, release_doctor_rx) = mpsc::channel();
        let doctor_state = state.clone();
        let doctor_thread = std::thread::spawn(move || {
            let _guard = doctor_state
                .agent_diagnostic_guard(&"codex-acp".parse().unwrap())
                .unwrap();
            doctor_locked_tx.send(()).unwrap();
            release_doctor_rx.recv().unwrap();
        });
        doctor_locked_rx.recv().unwrap();

        let (commit_acquired_tx, commit_acquired_rx) = mpsc::channel();
        let commit_state = state.clone();
        let commit_thread = std::thread::spawn(move || {
            let _guard = commit_state.agent_config_diagnostic_commit_guard().unwrap();
            commit_acquired_tx.send(()).unwrap();
        });

        let acquired_without_waiting = commit_acquired_rx
            .recv_timeout(Duration::from_secs(1))
            .is_ok();
        release_doctor_tx.send(()).unwrap();
        doctor_thread.join().unwrap();
        commit_thread.join().unwrap();
        assert!(acquired_without_waiting);
    }

    #[test]
    fn agent_diagnostic_same_agent_waits_without_consuming_another_slot() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent_id: ManagedAgentId = "codex-acp".parse().unwrap();
        let first = runs.acquire(&agent_id).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let other = runs.clone();
        let second = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let _guard = other.acquire(&agent_id).unwrap();
            acquired_tx.send(()).unwrap();
        });
        started_rx.recv().unwrap();
        let duplicate_started = acquired_rx.recv_timeout(Duration::from_millis(100)).is_ok();
        let independent = runs.acquire(&"codebuddy-code".parse().unwrap()).unwrap();
        assert_eq!(runs.book.lock().unwrap().active.len(), 2);
        drop(first);
        second.join().unwrap();
        drop(independent);
        assert!(!duplicate_started);
        assert!(runs.book.lock().unwrap().active.is_empty());
    }

    #[test]
    fn agent_diagnostic_admission_caps_adapters_and_releases_slots() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let mut guards = (0..MAX_CONCURRENT_AGENT_DIAGNOSTICS)
            .map(|index| {
                runs.acquire(&format!("agent-{index}").parse().unwrap())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let other = runs.clone();
        let waiting = std::thread::spawn(move || {
            let _guard = other.acquire(&"waiting-agent".parse().unwrap()).unwrap();
            acquired_tx.send(()).unwrap();
        });
        let exceeded_limit = acquired_rx.recv_timeout(Duration::from_millis(100)).is_ok();
        guards.pop();
        waiting.join().unwrap();
        drop(guards);
        assert!(!exceeded_limit);
        assert!(runs.book.lock().unwrap().active.is_empty());
    }

    #[test]
    fn agent_diagnostic_batch_finishes_other_agent_before_stalled_probe() {
        let agent_ids = [
            "codex-acp".parse().unwrap(),
            "codebuddy-code".parse().unwrap(),
        ];
        let (started_tx, started_rx) = mpsc::channel();
        let (completed_tx, completed_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let batch = std::thread::spawn(move || {
            for_each_diagnostic_agent(&agent_ids, |agent_id| {
                if agent_id.as_str() == "codex-acp" {
                    started_tx.send(()).unwrap();
                    release_rx.lock().unwrap().recv().unwrap();
                } else {
                    completed_tx.send(agent_id.clone()).unwrap();
                }
            });
        });
        started_rx.recv().unwrap();
        let completed = completed_rx.recv_timeout(Duration::from_secs(1));
        release_tx.send(()).unwrap();
        batch.join().unwrap();
        assert_eq!(completed.unwrap().as_str(), "codebuddy-code");
    }

    #[test]
    fn agent_diagnostic_probe_commits_other_agent_while_first_is_stalled() {
        let (_root, state) = desktop_state();
        for name in ["codex-acp", "codebuddy-code"] {
            let mut config = state.context.lock().unwrap();
            let mut agent = config.config.agents.values().next().unwrap().clone();
            agent.adapter.command = "node".into();
            config.config.agents.insert(name.parse().unwrap(), agent);
        }
        let state = Arc::new(state);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first = state.clone();
        let stalled = std::thread::spawn(move || {
            first
                .refresh_agent_diagnostic_with_probe(&"codex-acp".parse().unwrap(), |_, _| {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(doctor_probe(false, Some("acp.doctor-timeout")))
                })
                .unwrap()
        });
        started_rx.recv().unwrap();
        let (completed_tx, completed_rx) = mpsc::channel();
        let second = state.clone();
        let healthy = std::thread::spawn(move || {
            let diagnostic = second
                .refresh_agent_diagnostic_with_probe(&"codebuddy-code".parse().unwrap(), |_, _| {
                    Ok(doctor_probe(true, None))
                })
                .unwrap();
            completed_tx.send(diagnostic).unwrap();
        });
        let completed = completed_rx.recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        stalled.join().unwrap();
        healthy.join().unwrap();
        assert!(completed.unwrap().available);
        let diagnostics: BTreeMap<ManagedAgentId, AgentDiagnosticState> =
            read_json(&state.app().unwrap().paths.agent_diagnostics_file()).unwrap();
        assert!(diagnostics[&"codebuddy-code".parse().unwrap()].available);
        assert_eq!(
            diagnostics[&"codex-acp".parse().unwrap()]
                .error
                .as_ref()
                .map(|error| error.code.as_str()),
            Some("acp.doctor-timeout")
        );
    }

    #[test]
    fn agent_diagnostic_large_batch_uses_bounded_workers() {
        let ids = (0..1000)
            .map(|index| format!("agent-{index}").parse().unwrap())
            .collect::<Vec<_>>();
        let observed = Mutex::new((BTreeSet::new(), std::collections::HashSet::new()));
        for_each_diagnostic_agent(&ids, |agent_id| {
            let mut observed = observed.lock().unwrap();
            assert!(observed.0.insert(agent_id.clone()));
            observed.1.insert(std::thread::current().id());
        });
        let observed = observed.into_inner().unwrap();
        assert_eq!(observed.0.len(), ids.len());
        assert!(observed.1.len() <= MAX_CONCURRENT_AGENT_DIAGNOSTICS);
    }
}

#[cfg(test)]
mod demand_tests;
