//! multica 运行期循环（开发设计 2.6 / 4.4 / 接入方案 3.2.4 / 4.1 / 4.2 / C5）。
//!
//! 职责：
//! - **启动全量 register**：`verify_pat` 有效后，遍历 `desktop_multica_workspaces` 逐个 register，
//!   取回 runtime_id 缓存到 `MulticaRuntimeState`。
//! - **recover-orphans**：启动 register 后，对每个 runtime_id 清残留的在飞任务。
//! - **启动 reconcile**：recover-orphans 后，崩溃残留的 task_conversations 条目 remote cancelled/404
//!   -> 作废本地 Paused run（不在 failed 上作废，保断点续跑，开发设计 4.4）。
//! - **成员资格自动镜像**（强镜像）：diff server 成员列表与本地绑定列表，自动补齐新加入 +
//!   清理已退出；connect 后即时执行，常驻心跳每 30 分钟周期执行（失败 5 分钟退避重试）。
//!   绑定列表 ≡ multica 成员资格列表，本地无手动添加/移除入口。
//! - **常驻 3s 心跳 + 自愈注册 + 取消检测**：与 multica 建立连接后始终保持心跳（不再仅在任务执行时）；
//!   成员 diff 和已绑定 workspace 的缺失 runtime 补注册共用后台单飞，不阻塞每 tick 对
//!   已有 `(workspace_id, runtime_id)` 发心跳（runtime 行失效 404 ->
//!   清缓存触发下 tick 自愈重注册），再对在飞 active_run 做取消检测--remote failed/cancelled/404
//!   -> 作废本地 run（接入方案 C5）。
//!
//! 复用 `metrics::start_heartbeat_polling` 骨架：`tauri::async_runtime::spawn` + 三层 guard
//! （try_state -> context -> multica_settings）+ 每 tick 重读配置（用户改配置即时生效）。

use std::time::{Duration, Instant};

use camino::Utf8PathBuf;
use gold_band::config::{DEFAULT_MULTICA_PROVIDER, RemoteWorkspaceRef};
use tauri::{AppHandle, Manager, Runtime};

use crate::channel::current_channel_config;
use crate::conversation_workspace::workspace_entry_for_project;
use crate::metrics::get_system_username;
use crate::multica::bridge::{emit_remote_tasks_updated, teardown_active_run};
use crate::multica::client::{
    HeartbeatAck, MulticaClient, PendingRuntimeAssetsRef, RegisterRequest, RuntimeSpec,
};
use crate::multica::config::{get_daemon_id, get_pat, multica_base_url, multica_settings};
use crate::multica::error::MulticaError;
use crate::multica::local_skills;
use crate::multica::runtime_assets;
use crate::multica::state::SharedMulticaState;
use crate::state::DesktopState;

/// 常驻心跳间隔（秒）。≠ metrics 的 15min；两套并存，互不干扰（开发设计 2.6 / 第 6 章表3）。
///
/// M5-cx 改动 1：15s → 3s（multica 侧心跳优化对齐）。拉取式通道下码灵无 WS/企微中继，
/// 网页端操作的感知等待从 avg ~7.5s / max 15s 降到 avg ~1.5s / max 3s；每 daemon 每 3s
/// 一次心跳的负载 multica 侧已评估可忽略。tick 内其余维护（自愈注册/rerun 排空/取消检测）
/// 随同一节奏加速：正常态零 server 调用，有任务在飞时为每 run 一次轻量 GET（可接受）。
pub const MULTICA_HEARTBEAT_INTERVAL_SECS: u64 = 3;

/// PAT 续期轮询周期（M5-dg）。**必须 < server 续期阈值 7d**（剩余 ≤7d 才实际顺延，server
/// 契约 2026-11-30 确认）——3d 保证任一 90d 生命周期内至少两次落入阈值窗口（首查后即使
/// 一次失败/休眠错峰，仍有余量）。每周期一次 no-op HTTP（renewed=false），负载可忽略。
pub const PAT_RENEW_INTERVAL_SECS: u64 = 3 * 24 * 3600;

/// 续期失败（非 401）后的重试间隔：网络抖动/暂态 5xx 不该等满 3d 周期才再试。
const PAT_RENEW_RETRY_SECS: u64 = 3600;

/// 成员资格自动镜像周期（秒）：对齐 native multica daemon 的 `workspaceSyncLoop`（30 分钟基准 +
/// 抖动；码灵侧不做抖动——单机桌面客户端无协调需求）。加入/退出工作区最迟 30 分钟自动可见，
/// 重启或重连立即对齐。
pub const WORKSPACE_SYNC_INTERVAL_SECS: u64 = 30 * 60;

/// 镜像失败退避（秒）：`list_workspaces` 网络/暂态失败后 5 分钟重试，不等满 30 分钟周期，
/// 也不退化为每 3s tick 连打（打点风暴防护）。
const WORKSPACE_SYNC_RETRY_SECS: u64 = 300;

/// Focus and IPC only set one bit. The heartbeat and the awaited connect bootstrap
/// share the same single-flight permit; neither holds the binding write lock over HTTP.
#[derive(Default)]
pub struct WorkspaceSync {
    demand: std::sync::atomic::AtomicBool,
    pub(crate) flight: tokio::sync::Mutex<WorkspaceSyncSchedule>,
    binding: std::sync::Mutex<u64>,
}

impl WorkspaceSync {
    pub fn request(&self) {
        self.demand
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn binding(&self) -> Result<std::sync::MutexGuard<'_, u64>, MulticaError> {
        self.binding
            .lock()
            .map_err(|_| MulticaError::RuntimeOffline)
    }

    /// Deadline-bound filesystem workers may not block the reporting budget on a binding writer.
    pub(crate) fn try_binding(&self) -> std::sync::TryLockResult<std::sync::MutexGuard<'_, u64>> {
        self.binding.try_lock()
    }

    pub(crate) fn current_binding(
        &self,
        session: u64,
    ) -> Result<std::sync::MutexGuard<'_, u64>, MulticaError> {
        let binding = self.binding()?;
        if *binding != session {
            return Err(MulticaError::ConnectCancelled);
        }
        Ok(binding)
    }
}

#[derive(Default)]
pub(crate) struct WorkspaceSyncSchedule {
    next_periodic: Option<Instant>,
    demand_not_before: Option<Instant>,
    // A successful server snapshot superseded local bindings, but projecting it failed.
    // Keep ready runtimes alive; do not authorize registration from that stale projection.
    projection_pending: bool,
}

impl WorkspaceSyncSchedule {
    fn begin_if_due(&self, sync: &WorkspaceSync, now: Instant) -> bool {
        let periodic = self.next_periodic.is_none_or(|t| t <= now);
        let eligible = self.demand_not_before.is_none_or(|t| t <= now);
        // Clear only when starting, never on completion: demand arriving during HTTP survives.
        if eligible
            && sync
                .demand
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return true;
        }
        periodic
    }

    fn finished(&mut self, now: Instant, ok: bool) {
        const DEMAND_SPACING_SECS: u64 = 60;
        let retry = Duration::from_secs(WORKSPACE_SYNC_RETRY_SECS);
        self.next_periodic = Some(
            now + if ok {
                Duration::from_secs(WORKSPACE_SYNC_INTERVAL_SECS)
            } else {
                retry
            },
        );
        self.demand_not_before = Some(
            now + if ok {
                Duration::from_secs(DEMAND_SPACING_SECS)
            } else {
                retry
            },
        );
    }
}

/// 注册单个 workspace 并缓存 runtime_id（启动全量 / 自愈增量 / connect 触发 / 镜像新增 共用底层）。
///
/// 统一 register 逻辑，杜绝四处复制：构造 `RegisterRequest`（device_name/cli_version 内部推导）
/// -> `client.register` 或 `client.register_once`（由 `retried` 选）-> 取首个 runtime -> `set_runtime_id` 缓存。
/// 返回 runtime_id 供调用方日志；失败返回错误，调用方按场景定日志级别
/// （启动 warn / 自愈 warn-and-retry / 镜像 best-effort）。
///
/// runtime `type` = 绑定的 `provider`（服务端 runtime 行键 `(workspace_id, daemon_id, provider)`
/// 的一部分，**一经绑定不可变**——换值 = 服务端新建 runtime 行，旧行上的 queued 任务/agent
/// 绑定全部滞留旂数，M5-dk 教训）。执行 provider 与此解耦（发送时由 composer 选定）。
///
/// `retried` 区分一次性 vs 循环驱动：启动 / connect 传 `true`（无上层循环兜底，走 client 内
/// `with_network_retry` 3 次）；常驻心跳自愈传 `false`（循环即重试，走单次 `register_once` + liveness
/// 短超时——避免弱网下单 tick 嵌套 3×30s 退避阻塞后续取消检测）。
async fn register_workspace(
    client: &MulticaClient,
    workspace: &RemoteWorkspaceRef,
    daemon_id: &str,
    shared: &SharedMulticaState,
    retried: bool,
    sync: &WorkspaceSync,
    session: u64,
) -> Result<String, MulticaError> {
    drop(sync.current_binding(session)?);
    let device_name = get_system_username();
    let cli_version = env!("CARGO_PKG_VERSION").to_string();
    let request = RegisterRequest {
        workspace_id: workspace.id.clone(),
        daemon_id: daemon_id.to_string(),
        device_name,
        cli_version: cli_version.clone(),
        runtimes: vec![RuntimeSpec {
            // name = 客户端展示名（channel app_name，默认 "Gold Band"）；type = provider 路由键，二者分离。
            name: current_channel_config().app_name.to_string(),
            runtime_type: workspace.provider.clone(),
            version: cli_version,
            status: "ready".to_string(),
        }],
    };
    let response = if retried {
        client.register(&request).await?
    } else {
        client.register_once(&request).await?
    };
    let row = response
        .runtimes
        .first()
        .ok_or_else(|| MulticaError::RegisterFailed("register returned no runtime".into()))?;
    let runtime_id = row.id.clone();
    let _binding = sync.current_binding(session)?;
    if let Ok(mut guard) = shared.lock() {
        guard.set_runtime_id(&workspace.id, &runtime_id);
    }
    Ok(runtime_id)
}

/// 连接建立后即时镜像成员资格 + 注册所有已绑定 workspace（`connect_multica` 触发）。
///
/// 用户刚连上就想看到 runtime 在线、任务可领取--不等 3s 心跳 tick 自愈（根因修复 Bug 1：旧实现
/// `connect_multica` 不注册，首连后要等启动 loop 或重启才注册，期间心跳空转）。镜像先行：
/// 绑定列表先对齐 server 成员列表（新加入的 workspace 随即注册，断开期间在 multica 网页加入的
/// 工作区连上即用），再按对齐后的绑定全量 register。best-effort：逐条尝试，失败仅 warn
/// （自愈 tick 兜底重试）。
pub(crate) async fn register_all_bound_workspaces<R: Runtime>(
    app: &AppHandle<R>,
    session: u64,
    schedule: &mut WorkspaceSyncSchedule,
) {
    let sync = app.state::<WorkspaceSync>();
    if sync.current_binding(session).is_err() {
        return;
    }
    let Some(client) = build_client(app) else {
        return;
    };
    // 成员资格镜像先行：绑定列表 ≡ 成员资格列表，连上立即对齐（幂等，无差异零写入）。
    schedule.next_periodic = None;
    schedule.demand_not_before = None;
    schedule.begin_if_due(&sync, Instant::now());
    mirror_workspace_bindings(app, &client, &sync, session, schedule).await;
    if schedule.projection_pending
        || sync.current_binding(session).is_err()
        || is_auth_invalidated(app)
    {
        return;
    }
    let Some(shared) = app.try_state::<SharedMulticaState>() else {
        return;
    };
    // 镜像后重读绑定（新加入的已落 config，须一并注册）。
    let Some((_, workspaces, daemon_id)) = resolve_startup_params(app) else {
        return;
    };
    for workspace in &workspaces {
        match register_workspace(
            &client,
            workspace,
            &daemon_id,
            shared.inner(),
            true,
            &sync,
            session,
        )
        .await
        {
            Ok(runtime_id) => tracing::info!(
                workspace = %workspace.id,
                runtime_id = %runtime_id,
                "multica connect-triggered register ok"
            ),
            Err(error) => tracing::warn!(
                workspace = %workspace.id,
                %error,
                "multica connect-triggered register failed (self-heal will retry)"
            ),
        }
    }
}

/// 启动 multica 运行期循环（main.rs setup，`start_heartbeat_polling` 之后挂载）。
///
/// PAT 无效 / 未配置 / 无 workspace -> 静默跳过（首启绝不自动弹登录，等用户在远程任务列表
/// 点【连接 Multica】触发，开发设计 4.1）。
pub fn start_multica_loop<R: Runtime>(app: AppHandle<R>) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        run_startup_registration(&app).await;
        run_heartbeat_loop(app).await;
    })
}

/// 启动一次性注册：verify_pat -> 全量 register -> recover-orphans（开发设计 4.1 / 4.2）。
///
/// 成员资格对齐不在此做：常驻心跳首 tick 的 workspace_sync 调度立即到期（初始无冷却），启动后 ~3s 内即镜像成员列表，新增绑定由同 tick 自愈注册兜底——单一镜像实现，
/// 不在启动路径重复一份。
async fn run_startup_registration<R: Runtime>(app: &AppHandle<R>) {
    let sync = app.state::<WorkspaceSync>();
    let Ok(session) = sync.binding().map(|g| *g) else {
        return;
    };
    let Some((client, workspaces, daemon_id)) = resolve_startup_params(app) else {
        return;
    };

    // 4.1: verify_pat -> 200 才全量 register；否则静默（首启不弹登录）。401（PAT 过期/
    // 吊销）是确定性失效（M5-dg）：置 auth_invalidated，看板走重登录态而非「同步暂不可用」
    // 重试死胡同；其余（网络不可达等）维持静默跳过。
    if let Err(error) = client.verify_pat().await {
        if matches!(error, MulticaError::TokenInvalid(_)) {
            observe_token_invalid(app, session);
        } else {
            tracing::info!(
                %error,
                "multica pat invalid or unreachable, skip startup register"
            );
        }
        return;
    }

    let Some(shared) = app.try_state::<SharedMulticaState>() else {
        return; // 无共享状态：无法缓存 runtime_id，启动注册无意义。
    };

    for workspace in &workspaces {
        match register_workspace(
            &client,
            workspace,
            &daemon_id,
            shared.inner(),
            true,
            &sync,
            session,
        )
        .await
        {
            Ok(runtime_id) => tracing::info!(
                workspace = %workspace.id,
                runtime_id = %runtime_id,
                "multica register ok"
            ),
            Err(error) => tracing::warn!(
                workspace = %workspace.id,
                %error,
                "multica register failed"
            ),
        }
    }

    // recover-orphans：对每个已注册 runtime 清残留任务（失败不阻断启动）。
    let runtime_ids = shared
        .lock()
        .map(|guard| guard.runtime_ids())
        .unwrap_or_default();
    for runtime_id in runtime_ids {
        if let Err(error) = client.recover_orphans(&runtime_id).await {
            tracing::warn!(
                runtime_id = %runtime_id,
                %error,
                "multica recover-orphans failed (non-fatal)"
            );
        }
    }

    // 启动 reconcile（开发设计 4.4）：崩溃残留的 task_conversations 条目，remote cancelled/404 ->
    // 作废本地 Paused run。**不在 failed 上作废**--retryable 失败会被 server 重派，由 re-claim 续跑
    // （断点续跑）；作废 failed 会丢失续跑索引。terminal-failed（agent_error）的本地 Paused run 由
    // strict_continue fallback 兜底（用户续跑死 session -> 自动降级 fresh）。
    reconcile_startup_orphans(app, &client, session).await;
}

/// 常驻心跳循环（3s）：PAT 续期 + 成员镜像 + 自愈注册 + 心跳 + 取消检测。
///
/// 与 multica 建立连接后即持续维持在线（不再仅任务执行期间）。每 tick 顺序：
/// 0. PAT 续期（M5-dg）：到点调 `POST /api/tokens/current/renew`；401 → 置 `auth_invalidated`
///    并**跳过本 tick 全部 server 调用**（失效态下心跳/自愈只会刷 401，等重连清除）；
/// 1. 后台维护：成员镜像（30 分钟周期 / 失败 5 分钟退避）后串行注册缺失的 workspace；
///    与 connect 共用单飞；即便整个批次跨越多个 tick，也不阻塞已注册 runtime。
/// 2. 心跳：遍历 `(workspace_id, runtime_id)`，runtime 行失效 404 -> 清缓存触发自愈重注册；
/// 3. 取消检测：在飞 active_run 的 remote 若已 terminal（failed/cancelled/404）-> 作废本地 run（C5）。
async fn run_heartbeat_loop<R: Runtime>(app: AppHandle<R>) {
    let sync = app.state::<WorkspaceSync>();
    // At most one owned task, no queued ticks. Dropping the parent aborts its child.
    let mut maintenance = tokio::task::JoinSet::new();
    let mut maintenance_session = None;
    loop {
        // tick 耗时埋点：量化退化网络下单 tick 耗时，观测是否威胁常驻心跳的 runtime 在线判定（S2 验证依据）。
        let tick_start = Instant::now();
        let connection = sync
            .binding()
            .ok()
            .and_then(|binding| build_client(&app).map(|client| (*binding, client)));
        if let Some(Err(error)) = maintenance.try_join_next() {
            if !error.is_cancelled() {
                tracing::warn!(%error, "multica workspace maintenance task failed");
            }
        }
        if !maintenance.is_empty()
            && (maintenance_session != connection.as_ref().map(|(session, _)| *session)
                || is_auth_invalidated(&app))
        {
            maintenance.abort_all(); // release the old flight without waiting out its HTTP deadline
        }
        if let Some((session, client)) = connection {
            // ⓪ PAT 续期 + 失效门控（M5-dg）：90d 滚动顺延；401 观察转重登录态并停摆 server 调用。
            let stage = Instant::now();
            run_pat_renewal(&app, &client, session).await;
            trace_stage("pat_renew", stage);

            if !is_auth_invalidated(&app) {
                if maintenance.is_empty() {
                    maintenance_session = Some(session);
                    maintenance.spawn(maintain_workspaces(app.clone(), client.clone(), session));
                }

                // ② 心跳：遍历 (workspace_id, runtime_id)。runtime 行失效 404 -> 清缓存，下 tick 自愈重注册。
                //    ack 携带 skill 待办时 spawn 独立任务处理（dispatch_pending_skill_work，不阻塞 tick）。
                let stage = Instant::now();
                let pairs = collect_runtime_id_pairs(&app);
                for (workspace_id, runtime_id) in &pairs {
                    heartbeat_once(&app, &client, workspace_id, runtime_id, session).await;
                }
                trace_stage("heartbeat", stage);

                // ③ 取消检测：active run 的 remote terminal -> 作废本地（接入方案 C5）。
                let stage = Instant::now();
                detect_cancelled_active_runs(&app, &client, session).await;
                trace_stage("cancel_detect", stage);
            }
        }
        // tick 总耗时：正常 <1s；超 30s 视为 overrun（warn），便于弱网回归观测 S2 改善（单 tick 不再阻塞数分钟）。
        let tick_elapsed = tick_start.elapsed();
        if tick_elapsed >= Duration::from_secs(30) {
            tracing::warn!(
                elapsed_ms = tick_elapsed.as_millis() as u64,
                "multica heartbeat tick overrun (degraded network? stages blocking)"
            );
        } else {
            tracing::debug!(
                elapsed_ms = tick_elapsed.as_millis() as u64,
                "multica heartbeat tick done"
            );
        }
        tokio::time::sleep(Duration::from_secs(MULTICA_HEARTBEAT_INTERVAL_SECS)).await;
    }
}

async fn maintain_workspaces<R: Runtime>(app: AppHandle<R>, client: MulticaClient, session: u64) {
    let sync = app.state::<WorkspaceSync>();
    // Connect reserves this permit before publishing credentials. Never enqueue a tick
    // behind its bootstrap; a focus hint stays pending in WorkspaceSync until consumed.
    let Ok(mut schedule) = sync.flight.try_lock() else {
        return;
    };
    let stage = Instant::now();
    let due = {
        let Ok(_binding) = sync.current_binding(session) else {
            return;
        };
        if is_auth_invalidated(&app) {
            return;
        }
        schedule.begin_if_due(&sync, stage)
    };
    if due {
        mirror_workspace_bindings(&app, &client, &sync, session, &mut schedule).await;
    }
    trace_stage("workspace_sync", stage);
    if schedule.projection_pending {
        return;
    }
    let stage = Instant::now();
    self_heal_registration(&app, &client, &sync, session).await;
    trace_stage("self_heal", stage);
}

/// 成员资格自动镜像（强镜像）：server 成员列表为权威事实源，diff 本地绑定列表自动增删。
///
/// - 已退出（本地有、server 无）→ 清绑定 + 清 runtime_id 缓存（防心跳对已退出 workspace 持续
///   404 自愈循环）；active 指针指向被清理项时回退首个保留项（无则清空）。
/// - 新加入（server 有、本地无）→ 补绑定（provider 固定 [`DEFAULT_MULTICA_PROVIDER`]——
///   provider 是服务端 runtime 行键的一部分，自动添加无从选择，固定默认值保证与手动添加
///   时代的存量行为一致；slug 用 id 兜底：`list_workspaces` 不含 slug，slug 不在关键路径）；
///   name 已变 → 就地刷新（web 改名后 UI 不滞后到下个周期之外）。
/// - 绑定列表 ≡ 成员资格列表：本地不提供手动添加/移除入口，退出工作区在 multica 网页操作
///   （对照 native daemon `syncWorkspacesFromAPI` 的全量镜像惯例）。
///
/// 触发：connect 后（[`register_all_bound_workspaces`] 镜像先行）+ 常驻心跳每
/// [`WORKSPACE_SYNC_INTERVAL_SECS`]（失败 [`WORKSPACE_SYNC_RETRY_SECS`] 退避重试）。
/// 有变更才落盘 + `update_settings_config` + `emit_remote_source_settings_updated`；
/// 无差异零写入零事件（幂等快速路径，覆盖周期内大多数调用）。新增 workspace 的 register
/// 不在此做——自愈 tick（3s）与 connect/startup 全量 register 已兜底，避免两条注册路径。
/// 返回 false = server 列表或落盘失败（调用方按退避间隔重试）。
async fn sync_workspace_memberships<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    sync: &WorkspaceSync,
    session: u64,
    apply: impl FnOnce(Vec<crate::multica::client::WorkspaceInfo>) -> bool,
) -> bool {
    // 先取 server 成员列表：失败即退避重试，不触碰本地状态（server 是权威，取不到就不动）。
    let server = match client.list_workspaces().await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            if matches!(error, MulticaError::TokenInvalid(_)) {
                observe_token_invalid(app, session);
            } else {
                tracing::warn!(%error, "multica workspace sync failed (will retry)");
            }
            return false;
        }
    };
    // Protect the account check AND the complete local RMW against disconnect/rebind.
    let Ok(_binding) = sync.current_binding(session) else {
        return false;
    };
    apply(server)
}

async fn mirror_workspace_bindings<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    sync: &WorkspaceSync,
    session: u64,
    schedule: &mut WorkspaceSyncSchedule,
) {
    let ok = sync_workspace_memberships(app, client, sync, session, |rows| {
        // Only a current, successful list can replace the projection status. A failed
        // fetch cannot undo a known revocation, including during reconnect/backoff.
        let applied = apply_workspace_memberships(app, rows, session, schedule.projection_pending);
        schedule.projection_pending = !applied;
        applied
    })
    .await;
    if let Ok(_binding) = sync.current_binding(session) {
        schedule.finished(Instant::now(), ok);
    }
}

fn apply_workspace_memberships<R: Runtime>(
    app: &AppHandle<R>,
    server: Vec<crate::multica::client::WorkspaceInfo>,
    generation: u64,
    projection_pending: bool,
) -> bool {
    // The caller holds the current binding. Revoke against the authoritative list,
    // not the (possibly unreadable or already updated) settings projection.
    let server_ids: std::collections::HashSet<&str> =
        server.iter().map(|w| w.id.as_str()).collect();
    let Some(shared) = app.try_state::<SharedMulticaState>() else {
        return false;
    };
    {
        let Ok(mut guard) = shared.lock() else {
            return false;
        };
        guard
            .runtime_ids
            .retain(|id, _| server_ids.contains(id.as_str()));
    }
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return false;
    };
    let Ok(context) = desktop.context() else {
        return false;
    };
    {
        let Ok(mut guard) = shared.lock() else {
            return false;
        };
        for workspace in &context.config.desktop_multica_workspaces {
            if !server_ids.contains(workspace.id.as_str()) {
                guard
                    .board_access
                    .revoke_workspace(generation, &workspace.id);
            }
        }
    }
    let Ok(mut settings) = context.app().load_settings() else {
        return false;
    };
    let current = settings
        .desktop_multica_workspaces
        .get_or_insert_with(Vec::new);

    let previous_count = current.len();
    current.retain(|w| server_ids.contains(w.id.as_str()));
    let removed = previous_count - current.len();

    // 新加入 / name 变更：upsert 对齐 server。
    let mut added = 0usize;
    let mut renamed = 0usize;
    for ws in &server {
        if let Some(existing) = current.iter_mut().find(|w| w.id == ws.id) {
            if existing.name != ws.name {
                existing.name = ws.name.clone();
                renamed += 1;
            }
        } else {
            current.push(RemoteWorkspaceRef {
                id: ws.id.clone(),
                name: ws.name.clone(),
                slug: ws.id.clone(),
                provider: DEFAULT_MULTICA_PROVIDER.to_string(),
            });
            added += 1;
        }
    }
    let changed = added > 0 || renamed > 0 || removed > 0;
    if !changed && !projection_pending {
        return true;
    }
    let total = current.len();
    // active 指针维护：指向被清理项 → 回退首个保留项；无指针且已有绑定 → 设首个（对齐旧 add 语义）。
    // 这是 `current`（settings 可变借用）的最后使用点——此后落盘/镜像 config 以整体借用访问 settings。
    let active_dangling = settings
        .desktop_multica_active_workspace_id
        .as_deref()
        .is_some_and(|active| !current.iter().any(|w| w.id == active));
    if changed && (active_dangling || settings.desktop_multica_active_workspace_id.is_none()) {
        settings.desktop_multica_active_workspace_id = current.first().map(|w| w.id.clone());
    }
    if changed && let Err(error) = context.app().save_settings(&settings) {
        tracing::warn!(%error, "multica workspace sync: save settings failed (will retry)");
        return false;
    }
    if let Err(error) = desktop.update_settings_config(&settings) {
        tracing::warn!(%error, "multica workspace sync: apply runtime config failed");
        return false;
    }

    tracing::info!(
        added,
        renamed,
        removed,
        total,
        "multica workspace sync mirrored membership changes"
    );
    // 绑定变更 → 通知任务列表 + 设置页 re-fetch（跨视图同步）。
    crate::multica::bridge::emit_remote_source_settings_updated(app);
    true
}

/// 对单个 runtime 发一次心跳并消费 ack 全字段（M5-cx 改动 2 抽取：定时 tick 与工单后补发共用真源）。
///
/// ack 消费：就绪变化 diff → 发既有事件刷新 pending（R8 方案 1，只当刷新信号不本地 patch）；
/// runtime-assets 工单 / skill 待办各自 spawn 独立任务（不阻塞心跳节奏）。runtime-assets 工单
/// 处理完成上报后会再调本函数补发认领（排空链，见 `runtime_assets` 尾部），任何 ack 信号都不会
/// 因补发路径丢失。心跳失败（非 404）仅 warn，由 3s 定时 tick 兜底重试；404 清缓存触发自愈重注册。
pub(crate) async fn heartbeat_once<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    workspace_id: &str,
    runtime_id: &str,
    session: u64,
) {
    let sync = app.state::<WorkspaceSync>();
    if sync.current_binding(session).is_err() || is_auth_invalidated(app) {
        return;
    }
    let shared = app.try_state::<SharedMulticaState>();
    // The server may claim before we receive the ack. Anchor the lease conservatively
    // before sending, so a slow ack never extends the running window.
    let asset_lease = runtime_assets::RuntimeAssetLease::from_heartbeat();
    match client.heartbeat(runtime_id).await {
        Ok(ack) => {
            // story dev/test 拆分（R8 方案 1）：ack 回传就绪变化 diff，非空即表示某 test
            // 任务的可执行性已翻转——典型来自「父 dev 由**其它 agent** 完成」，本机没有任何
            // 信号源，必须靠此通道感知。
            //
            // 只当**刷新信号**：不本地增量 patch（pending 列表是唯一事实源，本地 map 会与之漂移
            // ——state 规约「投影不得反向成为事实源」）。发既有事件 → 页面经
            // useEventDrivenRefresh 重取 pending（自带最新 is_ready）。
            //
            // 与 skill 待办解耦：不并入 dispatch_pending_skill_work 的早返回（两件事各自独立）。
            if ack_signals_readiness_change(&ack) {
                emit_remote_tasks_updated(app);
            }
            // 角色共享工单（通道 B）与 skill 待办同模型派发；不需要 provider（上报 body
            // 不含 provider 字段），先于 ack 的 move 取引用分发。workspace_id 随工单透传，
            // 供处理完成后按 (workspace_id, runtime_id) 补发心跳（M5-cx 改动 2）。
            dispatch_pending_runtime_assets(
                app,
                client,
                workspace_id,
                runtime_id,
                ack.pending_runtime_assets.as_ref(),
                asset_lease,
                session,
            );
            dispatch_pending_skill_work(app, client, workspace_id, runtime_id, ack)
        }
        Err(error) => {
            if matches!(error, MulticaError::TokenInvalid(_)) {
                // PAT 失效（401 过期/吊销，M5-dg）：置标志停摆 server 调用，转重登录态；
                // 不清缓存（runtime 行本身没问题，重连后注册链路自会重建）。
                observe_token_invalid(app, session);
            } else if matches!(error, MulticaError::TaskNotFound) {
                // runtime 行已被 server 删除/失效：旧 runtime_id 永久 404，清缓存触发自愈重注册。
                tracing::warn!(
                    workspace_id = %workspace_id,
                    runtime_id = %runtime_id,
                    "multica runtime gone (404), clearing for re-register"
                );
                let Ok(_binding) = sync.current_binding(session) else {
                    return;
                };
                if let Some(shared) = shared.as_ref() {
                    if let Ok(mut guard) = shared.lock()
                        && guard.runtime_id(workspace_id) == Some(runtime_id)
                    {
                        guard.clear_runtime_id(workspace_id);
                    }
                }
            } else {
                tracing::warn!(
                    runtime_id = %runtime_id,
                    %error,
                    "multica heartbeat failed (will retry next tick)"
                );
            }
        }
    }
}

/// PAT 续期 tick（M5-dg）：到点调 `POST /api/tokens/current/renew`（幂等安全，盲调）。
///
/// - 成功（含 no-op）→ +3d 再查；`expires_at` 为权威到期时间，仅进日志（客户端不自行推算）。
/// - 401（[`MulticaError::TokenInvalid`]）→ 置 `auth_invalidated`（本 tick 起循环停摆 server
///   调用，看板早退重登录态，`connect_multica` 清除）。
/// - 其余失败（网络/暂态 5xx）→ 1h 后重试，不吃满 3d 周期。
/// 已失效时不再发起任何调用（等重连）；未到点零开销（锁内判断即返回）。
async fn run_pat_renewal<R: Runtime>(app: &AppHandle<R>, client: &MulticaClient, session: u64) {
    let Some(shared) = app.try_state::<SharedMulticaState>() else {
        return;
    };
    let due = shared
        .lock()
        .map(|g| {
            !g.auth_invalidated && g.pat_renew_not_before.map_or(true, |t| t <= Instant::now())
        })
        .unwrap_or(false);
    if !due {
        return;
    }
    let interval = match client.renew_pat().await {
        Ok(resp) => {
            tracing::debug!(renewed = resp.renewed, expires_at = ?resp.expires_at, "multica pat renew ok");
            PAT_RENEW_INTERVAL_SECS
        }
        Err(MulticaError::TokenInvalid(_)) => {
            observe_token_invalid(app, session);
            return;
        }
        Err(error) => {
            tracing::warn!(%error, "multica pat renew failed (will retry)");
            PAT_RENEW_RETRY_SECS
        }
    };
    let sync = app.state::<WorkspaceSync>();
    if let Ok(_binding) = sync.current_binding(session) {
        if let Ok(mut guard) = shared.lock() {
            guard.pat_renew_not_before = Some(Instant::now() + Duration::from_secs(interval));
        }
    }
}

/// 观察 PAT 失效（401）→ 置标志；**首次**置位记 warn + 发 `remote-tasks-updated`（页面立即
/// 重取看板，后端早退重登录态 VM，UI 转「登录已失效，请重新连接」）。多路径（续期/心跳/
/// 自愈注册/启动 verify）都会撞同一 401——幂等，只发一次事件。
pub(crate) fn observe_token_invalid<R: Runtime>(app: &AppHandle<R>, session: u64) {
    let sync = app.state::<WorkspaceSync>();
    let Ok(_binding) = sync.current_binding(session) else {
        return;
    };
    let Some(shared) = app.try_state::<SharedMulticaState>() else {
        return;
    };
    let newly = shared
        .lock()
        .map(|mut g| {
            let newly = g.mark_auth_invalidated();
            if newly {
                g.board_access.invalidate_runtime(None);
            }
            newly
        })
        .unwrap_or(false);
    if newly {
        tracing::warn!(
            "multica pat expired or revoked (401), server calls suspended until reconnect"
        );
        emit_remote_tasks_updated(app);
    }
}

/// PAT 失效门控读取（心跳 tick 用）。
fn is_auth_invalidated<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<SharedMulticaState>()
        .and_then(|shared| shared.lock().ok().map(|g| g.auth_invalidated))
        .unwrap_or(false)
}

/// 单阶段耗时埋点（trace 级，低噪声）：观测心跳 tick 内哪一阶段在退化网络下变慢。
fn trace_stage(stage: &'static str, start: Instant) {
    tracing::trace!(
        stage,
        elapsed_ms = start.elapsed().as_millis() as u64,
        "multica heartbeat tick stage"
    );
}

/// 三层 guard + 取启动注册参数（未启用 / 无 PAT / 无 workspace -> None，静默跳过）。
fn resolve_startup_params<R: Runtime>(
    app: &AppHandle<R>,
) -> Option<(MulticaClient, Vec<RemoteWorkspaceRef>, String)> {
    let state = app.try_state::<DesktopState>()?;
    let context = state.context().ok()?;
    if !multica_settings(&context.config).enabled {
        return None;
    }
    let base_url = multica_base_url(&context.config)?;
    let pat = get_pat(&context.config)?;
    let daemon_id = get_daemon_id(&context.config)?;
    if context.config.desktop_multica_workspaces.is_empty() {
        return None;
    }
    let client = MulticaClient::new(base_url, Some(pat)).ok()?;
    Some((
        client,
        context.config.desktop_multica_workspaces.clone(),
        daemon_id,
    ))
}

/// 三层 guard + 构造已认证 client（心跳 tick 用，每 tick 重读配置）。
fn build_client<R: Runtime>(app: &AppHandle<R>) -> Option<MulticaClient> {
    let state = app.try_state::<DesktopState>()?;
    let context = state.context().ok()?;
    if !multica_settings(&context.config).enabled {
        return None;
    }
    let base_url = multica_base_url(&context.config)?;
    let pat = get_pat(&context.config)?;
    MulticaClient::new(base_url, Some(pat)).ok()
}

/// 自愈注册（常驻心跳 tick 内）：已连接但 runtime_ids 缺失的已绑定 workspace -> 重注册。
///
/// 根因修复 Bug 1：旧实现注册是 one-shot（启动 + 绑定），`connect_multica` 不注册，心跳循环不重注册。
/// runtime_ids 缺失/失效的任意场景（启动时 server 不可达 / PAT 暂态校验失败 / runtime 行被 server
/// 清理后心跳 404 已清缓存）-> 心跳永久空转 -> runtime 离线 -> 任务被 server 回收回 pending。
/// 每 tick 对缺失 workspace 试注册一次，失败下 tick 重试（开发设计 4.1 自愈）。
async fn self_heal_registration<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    sync: &WorkspaceSync,
    session: u64,
) {
    let Some((workspaces, daemon_id, shared)) = resolve_self_heal_inputs(app) else {
        return;
    };
    for workspace in &workspaces {
        // 仅注册缺失 runtime_id 的 workspace（已注册的不重复 register，避免无谓 HTTP）。
        {
            let Ok(_binding) = sync.current_binding(session) else {
                return;
            };
            let Ok(guard) = shared.lock() else { return };
            if guard.auth_invalidated {
                return;
            }
            if guard.runtime_id(&workspace.id).is_some() {
                continue;
            }
        }
        match register_workspace(client, workspace, &daemon_id, &shared, false, sync, session).await
        {
            Ok(runtime_id) => tracing::info!(
                workspace = %workspace.id,
                runtime_id = %runtime_id,
                "multica self-heal register ok"
            ),
            Err(error) if matches!(error, MulticaError::TokenInvalid(_)) => {
                // PAT 失效（401，M5-dg）：置标志停摆，不再逐 workspace 重试（同因失败）。
                observe_token_invalid(app, session);
                break;
            }
            Err(error) => tracing::warn!(
                workspace = %workspace.id,
                %error,
                "multica self-heal register failed (will retry next tick)"
            ),
        }
    }
}

/// 自愈注册输入：已启用 + 有 PAT（`connected`）+ 有 daemon_id + 有绑定 workspace + SharedMulticaState。
///
/// 不复用 [`resolve_startup_params`]（其返回 client，自愈已有 client）。仅校验 connected：无 PAT 则
/// register 必失败，跳过避免无谓 HTTP（用户未连接时心跳 tick 整体由 `build_client` 返回 None 拦截）。
fn resolve_self_heal_inputs<R: Runtime>(
    app: &AppHandle<R>,
) -> Option<(Vec<RemoteWorkspaceRef>, String, SharedMulticaState)> {
    let desktop = app.try_state::<DesktopState>()?;
    let context = desktop.context().ok()?;
    let settings = multica_settings(&context.config);
    if !settings.enabled || !settings.connected {
        return None;
    }
    let daemon_id = get_daemon_id(&context.config)?;
    let shared = app.try_state::<SharedMulticaState>()?;
    if context.config.desktop_multica_workspaces.is_empty() {
        return None;
    }
    Some((
        context.config.desktop_multica_workspaces.clone(),
        daemon_id,
        shared.inner().clone(),
    ))
}

/// 已注册 `(workspace_id, runtime_id)` 对（常驻心跳遍历用）。
///
/// 由 `build_client` 已确认 enabled+PAT，这里仅读共享状态。返回 workspace_id 以便心跳 404 时按
/// workspace 清缓存触发自愈重注册（[`MulticaRuntimeState::clear_runtime_id`]）。
fn collect_runtime_id_pairs<R: Runtime>(app: &AppHandle<R>) -> Vec<(String, String)> {
    app.try_state::<SharedMulticaState>()
        .and_then(|shared| shared.lock().ok().map(|g| g.runtime_id_pairs()))
        .unwrap_or_default()
}

/// 心跳 ack 待办分发（skill 发现/导入）：无待办零开销返回，有待办 spawn 独立任务处理。
///
/// **绝不阻塞心跳 tick**——发现（扫描全局库）与导入（读目录打包 + 上报，client 内 3 次网络重试）
/// 的耗时与失败都不得影响 runtime 在线维持与取消检测；上报彻底失败由服务端 60s running 超时
/// 终态化兜底（multica 对迟到/重复上报幂等）。provider 从绑定配置取（发现/导入上报 body 需要，
/// 与 register 的 runtime `type` 同源），绑定被并发移除的竞态窗口下记日志跳过（下 tick 若
/// server 重发待办自然重试）。
fn dispatch_pending_skill_work<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    workspace_id: &str,
    runtime_id: &str,
    ack: HeartbeatAck,
) {
    let has_work = ack.pending_local_skills.is_some()
        || ack
            .pending_local_skill_imports
            .as_ref()
            .is_some_and(|imports| !imports.is_empty());
    if !has_work {
        return;
    }
    let Some(provider) = provider_for_workspace(app, workspace_id) else {
        tracing::warn!(
            workspace_id = %workspace_id,
            "multica skill pending work but workspace binding missing (skipped)"
        );
        return;
    };
    if let Some(pending) = ack.pending_local_skills {
        tauri::async_runtime::spawn(local_skills::handle_local_skill_discovery(
            app.clone(),
            client.clone(),
            runtime_id.to_string(),
            provider.clone(),
            pending.id,
        ));
    }
    if let Some(imports) = ack.pending_local_skill_imports {
        for import in imports {
            tauri::async_runtime::spawn(local_skills::handle_local_skill_import(
                client.clone(),
                runtime_id.to_string(),
                provider.clone(),
                import.id,
                import.skill_key,
            ));
        }
    }
}

/// 绑定配置中 workspace 的 provider（skill 发现/导入上报 body 字段；绑定已删则 None）。
fn provider_for_workspace<R: Runtime>(app: &AppHandle<R>, workspace_id: &str) -> Option<String> {
    let desktop = app.try_state::<DesktopState>()?;
    let context = desktop.context().ok()?;
    context
        .config
        .desktop_multica_workspaces
        .iter()
        .find(|ws| ws.id == workspace_id)
        .map(|ws| ws.provider.clone())
}

/// 心跳 ack 是否携带就绪变化（story dev/test 拆分，R8 方案 1）。
///
/// 提取为纯谓词：空 diff / 缺失（旧 server）→ false，不发事件（避免无变化时的空刷新）。
fn ack_signals_readiness_change(ack: &HeartbeatAck) -> bool {
    ack.pending_readiness_changes
        .as_ref()
        .is_some_and(|changes| !changes.is_empty())
}

/// 心跳 ack 待办分发（runtime-assets 角色共享工单，通道 B）：无待办零开销，有待办 spawn 独立任务。
///
/// 与 skill 待办同模型：**绝不阻塞心跳 tick**——详情 GET（权威 action 判定）在 spawn 任务内
/// 完成，本地角色读写与上报的耗时/失败都不影响 runtime 在线维持；上报失败由服务端 60s running
/// 超时终态化兜底。ack 里的 `action` 只是建议，处理侧不依赖它（server 每次 beat 最多派一个）。
/// `workspace_id` 随工单透传：处理完成上报后按 (workspace_id, runtime_id) 补发心跳排空后续
/// 工单（M5-cx 改动 2，不等下一个 3s tick）。
fn dispatch_pending_runtime_assets<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    workspace_id: &str,
    runtime_id: &str,
    pending: Option<&PendingRuntimeAssetsRef>,
    lease: runtime_assets::RuntimeAssetLease,
    session: u64,
) {
    if let Some(pending) = pending {
        tauri::async_runtime::spawn(runtime_assets::handle_runtime_assets_request(
            app.clone(),
            client.clone(),
            workspace_id.to_string(),
            runtime_id.to_string(),
            pending.id.clone(),
            pending.action.clone(),
            lease,
            session,
        ));
    }
}

// ── 取消检测 / 启动 reconcile（开发设计 4.4 / 接入方案 C5）──────────────────────

/// 在飞 active_run 的 remote 是否为终态（作废本地）：failed/cancelled。
fn is_active_terminal(status: &str) -> bool {
    matches!(status, "failed" | "cancelled")
}

/// 崩溃残留 orphan 的 remote 是否为终态（作废本地）：仅 cancelled。
///
/// 不含 failed--retryable failed 会被 server 重派由 re-claim 续跑（断点续跑），作废会丢索引。
fn is_orphan_terminal(status: &str) -> bool {
    matches!(status, "cancelled")
}

/// 取消检测（接入方案 C5）：遍历在飞 active_run，remote failed/cancelled/404 -> 作废本地 run。
///
/// active run 场景：本地正在执行，remote 已 terminal -> 停本地（省算力、同步状态）。无 resume
/// 冲突--resume 是崩溃后 Paused run 的 re-claim 路径，与在飞 active run 互斥。
async fn detect_cancelled_active_runs<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    session: u64,
) {
    if is_auth_invalidated(app) {
        return;
    }
    for remote in active_run_remote_ids(app) {
        let Some(run) = active_run_for(app, &remote) else {
            continue;
        };
        let invalidate = match client.get_task_status(&remote).await {
            Ok(status) => is_active_terminal(&status),
            Err(MulticaError::TokenInvalid(_)) => {
                observe_token_invalid(app, session); // 401：PAT 失效，同因不再逐 run 重试
                return;
            }
            Err(MulticaError::TaskNotFound) => true, // 404：task 已删
            Err(_) => false,                         // 暂态网络/解码 -> 下 tick 重试
        };
        if invalidate {
            spawn_invalidate(app, &remote, session, InvalidationOwner::Active(run)).await;
            // 本地 run 已作废（remote terminal / 404）-> 通知前端刷新 sidebar。
            emit_remote_tasks_updated(app);
        }
    }
}

/// 启动 reconcile：崩溃残留的 task_conversations 条目，remote cancelled/404 -> 作废本地 Paused run。
async fn reconcile_startup_orphans<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    session: u64,
) {
    for (remote, checkpoint) in orphan_checkpoints(app) {
        let invalidate = match client.get_task_status(&remote).await {
            Ok(status) => is_orphan_terminal(&status),
            Err(MulticaError::TaskNotFound) => true,
            Err(_) => false,
        };
        if invalidate {
            spawn_invalidate(app, &remote, session, InvalidationOwner::Orphan(checkpoint)).await;
            // 本地 run 已作废（remote terminal / 404）-> 通知前端刷新 sidebar。
            emit_remote_tasks_updated(app);
        }
    }
}

/// 在飞 active_run 的 remote_task_id 集合（取消检测遍历用）。
pub(super) fn active_run_remote_ids<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    app.try_state::<SharedMulticaState>()
        .and_then(|shared| {
            shared
                .lock()
                .ok()
                .map(|g| g.active_runs.keys().cloned().collect())
        })
        .unwrap_or_default()
}

/// 崩溃残留 task_conversations 的 remote_task_id 集合（启动 reconcile 遍历用）。
fn orphan_checkpoints<R: Runtime>(
    app: &AppHandle<R>,
) -> std::collections::HashMap<String, gold_band::config::RemoteTaskConversation> {
    app.try_state::<DesktopState>()
        .and_then(|desktop| desktop.context().ok())
        .and_then(|context| context.app().load_state().ok())
        .and_then(|state| state.remote_task_conversations)
        .unwrap_or_default()
}

enum InvalidationOwner {
    Active(super::state::ActiveRemoteRun),
    Orphan(gold_band::config::RemoteTaskConversation),
}

// The GET owns only the captured transcript locator. No active row is needed after local finish;
// a newer execution at that very locator, however, cannot be distinguished by the registry.
fn polled_transcript_key<'a>(
    expected: &'a super::state::ActiveRemoteRun,
    live: Option<&super::state::ActiveRemoteRun>,
) -> Option<(&'a str, &'a str, &'a str)> {
    let key = (
        expected.local_project_id.as_str(),
        expected.local_task_id.as_str(),
        expected.local_run_id.as_str(),
    );
    if live.is_some_and(|r| {
        r.matches_local_locator(key.0, key.1, key.2)
            && !(r.same_execution(expected) && r.started_at == expected.started_at)
    }) {
        return None;
    }
    Some(key)
}

/// 异步包装：sync 作废本地 run 经 spawn_blocking 执行（不阻塞 async runtime）。
async fn spawn_invalidate<R: Runtime>(
    app: &AppHandle<R>,
    remote: &str,
    session: u64,
    owner: InvalidationOwner,
) {
    if let InvalidationOwner::Active(expected) = &owner {
        let Some(sync) = app.try_state::<WorkspaceSync>() else {
            return;
        };
        let Ok(_binding) = sync.current_binding(session) else {
            return;
        };
        let Some(shared) = app.try_state::<SharedMulticaState>() else {
            return;
        };
        let Ok(state) = shared.lock() else { return };
        let live = state.active_runs.get(remote);
        let Some(key) = polled_transcript_key(expected, live) else {
            return;
        };
        if let Some(registry) = app.try_state::<crate::multica::transcript::TranscriptRegistry>() {
            let error = (live.is_some_and(|r| r.same_execution(expected))
                && expected.transcript_delivery
                    == gold_band::app::observability::TranscriptDelivery::Routed)
                .then_some("remote task cancelled or not found; local run invalidated");
            registry.remote_invalidated(session, remote, key, error);
        }
    }
    let teardown = app.clone();
    let remote = remote.to_owned();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        invalidate_remote_task(&teardown, &remote, session, owner)
    })
    .await;
}

/// 取在飞 run 的本地映射（取消检测的终态上报用）。
fn active_run_for<R: Runtime>(
    app: &AppHandle<R>,
    remote: &str,
) -> Option<crate::multica::state::ActiveRemoteRun> {
    app.try_state::<SharedMulticaState>().and_then(|shared| {
        shared
            .lock()
            .ok()
            .and_then(|guard| guard.active_run(remote))
    })
}

/// 作废 remote task 对应本地 run（取消检测 / 启动 reconcile 共用）。
///
/// 解析 `(workspace_path, local_task_id, local_run_id)`：active_run 优先（在飞场景，按任务级
/// `local_project_id` 经 `workspace_entry_for_project` 解析路径——绑定模型已下沉到任务级）；
/// 回退 `task_conversations[remote]`（崩溃 orphan 场景，active_runs 已丢，用持久化 work_dir + local ids）。
/// 再交 `bridge::teardown_active_run` 收尾。
fn invalidate_remote_task<R: Runtime>(
    app: &AppHandle<R>,
    remote: &str,
    session: u64,
    owner: InvalidationOwner,
) {
    let Some(sync) = app.try_state::<WorkspaceSync>() else {
        return;
    };
    let Ok(binding) = sync.current_binding(session) else {
        return;
    };
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return;
    };
    let Ok(context) = desktop.context() else {
        return;
    };
    let Some(shared) = app.try_state::<SharedMulticaState>() else {
        return;
    };
    let home_app = context.app();

    // active_run 优先（在飞）-> 回退 task_conversations（崩溃 orphan）。
    let registry = app.try_state::<crate::multica::transcript::TranscriptRegistry>();
    let mut locator = None;
    if let Err(error) = home_app.with_state(|state| {
        let Ok(mut runtime) = shared.lock() else {
            return (false, ());
        };
        let live = runtime.active_runs.get(remote);
        // A completed row is not authority to stop anything locally. Its matching saved
        // transcript can still be retired, even if completion already consumed the live row.
        let mut saved = false;
        if let InvalidationOwner::Active(expected) = &owner {
            let Some(key) = polled_transcript_key(expected, live) else {
                return (false, ());
            };
            saved = registry.as_ref().is_some_and(|r| {
                r.discard_invalidated(state, &context.config, session, remote, key)
            });
            if !live
                .is_some_and(|r| r.same_execution(expected) && r.started_at == expected.started_at)
            {
                return (saved, ());
            }
        }
        let checkpoint = state
            .remote_task_conversations
            .as_ref()
            .and_then(|map| map.get(remote));
        let (wp, project, task, run) = match &owner {
            InvalidationOwner::Active(expected) => {
                let Some((wp, project)) =
                    workspace_entry_for_project(state, &expected.local_project_id)
                else {
                    return (saved, ());
                };
                (wp, project, &expected.local_task_id, &expected.local_run_id)
            }
            InvalidationOwner::Orphan(expected)
                if live.is_none()
                    && checkpoint.is_some_and(|c| {
                        c.work_dir == expected.work_dir
                            && c.local_task_id == expected.local_task_id
                            && c.local_run_id == expected.local_run_id
                    }) =>
            {
                let Some(wp) = expected.work_dir.as_ref().filter(|p| !p.is_empty()) else {
                    return (false, ());
                };
                (
                    wp.clone(),
                    gold_band::storage::project_id_for_workspace(camino::Utf8Path::new(wp)),
                    &expected.local_task_id,
                    &expected.local_run_id,
                )
            }
            _ => return (false, ()),
        };
        let Ok(local) = super::commands::LocalStartReservation::acquire(&project, task, run) else {
            return (saved, ());
        };
        if matches!(owner, InvalidationOwner::Orphan(_)) {
            let key = (project.as_str(), task.as_str(), run.as_str());
            saved = registry.as_ref().is_some_and(|r| {
                r.remote_invalidated(session, remote, key, None);
                r.discard_invalidated(state, &context.config, session, remote, key)
            });
        }
        let mut removed = false;
        if let Some(map) = state.remote_task_conversations.as_mut()
            && map.get(remote).is_some_and(|c| {
                c.work_dir.as_deref() == Some(&wp)
                    && &c.local_task_id == task
                    && &c.local_run_id == run
            })
        {
            map.remove(remote);
            removed = true;
        }
        runtime.drop_active_run(remote);
        locator = Some((wp, task.clone(), run.clone(), local));
        (saved || removed, ())
    }) {
        tracing::warn!(task = %remote, %error, "multica invalidation: transcript state cleanup failed");
    }
    drop(binding);
    let Some((workspace_path, local_task_id, local_run_id, _local_owner)) = locator else {
        return;
    };

    tracing::info!(task = %remote, "multica cancel-detection: invalidating local run");
    let workspace_app =
        home_app.with_repo_root(Utf8PathBuf::from(workspace_path), context.config.clone());
    teardown_active_run(&workspace_app, &local_task_id, &local_run_id);
}

#[cfg(test)]
mod tests {
    use super::{
        MULTICA_HEARTBEAT_INTERVAL_SECS, PAT_RENEW_INTERVAL_SECS, ack_signals_readiness_change,
        is_active_terminal, is_orphan_terminal,
    };
    use crate::multica::client::HeartbeatAck;

    #[test]
    fn multica_workspace_sync_coalesces_and_preserves_demand_during_flight() {
        use super::{WorkspaceSync, WorkspaceSyncSchedule};
        use std::time::{Duration, Instant};
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(WorkspaceSync::default());
        let sync = app.state::<WorkspaceSync>();
        let hint = || crate::commands::request_multica_workspace_sync(app.state());
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut flight = sync.flight.try_lock().unwrap();
        assert!(flight.begin_if_due(&sync, t)); // startup/connect
        for _ in 0..100 {
            hint(); // even while the connection owns the gate; requires no DesktopState or HTTP
        }
        assert!(sync.flight.try_lock().is_err());
        flight.finished(at(10), true);
        assert!(!flight.begin_if_due(&sync, at(69)));
        assert!(flight.begin_if_due(&sync, at(70)));
        flight.finished(at(71), true);
        assert!(!flight.begin_if_due(&sync, at(131))); // burst was consumed once
        assert!(!flight.begin_if_due(&sync, at(1870)));
        assert!(flight.begin_if_due(&sync, at(1871))); // 30 min fallback without any hint
        *flight = WorkspaceSyncSchedule::default();
        assert!(flight.begin_if_due(&sync, t)); // explicit new connection bypasses old cooldown
    }

    #[test]
    fn multica_workspace_sync_demand_cannot_bypass_failure_backoff() {
        use super::WorkspaceSync;
        use std::time::{Duration, Instant};
        let sync = WorkspaceSync::default();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut flight = sync.flight.try_lock().unwrap();
        assert!(flight.begin_if_due(&sync, t));
        flight.finished(t, false);
        for s in [1, 60, 299] {
            sync.request();
            assert!(!flight.begin_if_due(&sync, at(s)));
        }
        assert!(flight.begin_if_due(&sync, at(300)));
        flight.finished(at(300), false);
        assert!(flight.begin_if_due(&sync, at(600))); // even without a new hint
        flight.finished(at(600), true);
        assert!(!flight.begin_if_due(&sync, at(660)));
    }

    async fn reply_after_request(
        listener: tokio::net::TcpListener,
        status: &str,
        body: &str,
        before_reply: impl FnOnce(),
    ) {
        capture_request(&listener, status, body, before_reply).await;
    }

    async fn capture_request(
        listener: &tokio::net::TcpListener,
        status: &str,
        body: &str,
        before_reply: impl FnOnce(),
    ) -> (String, Vec<u8>) {
        let (line, request_body, stream) =
            tokio::time::timeout(std::time::Duration::from_secs(8), read_request(listener))
                .await
                .expect("loopback server did not receive request");
        before_reply();
        send_response(stream, status, body).await;
        (line, request_body)
    }

    async fn read_request(
        listener: &tokio::net::TcpListener,
    ) -> (String, Vec<u8>, tokio::net::TcpStream) {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let mut length = 0;
        loop {
            let mut header = String::new();
            assert_ne!(stream.read_line(&mut header).await.unwrap(), 0);
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
        }
        let mut request_body = vec![0; length];
        stream.read_exact(&mut request_body).await.unwrap();
        (line, request_body, stream.into_inner())
    }

    async fn send_response(mut stream: tokio::net::TcpStream, status: &str, body: &str) {
        use tokio::io::AsyncWriteExt;
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    }

    #[derive(Clone, Copy)]
    enum TranscriptBoundary {
        Cancel,
        Replaced,
        Rollback,
        SettledRollback,
        Complete,
    }

    fn transcript_active_run() -> crate::multica::state::ActiveRemoteRun {
        crate::multica::state::ActiveRemoteRun {
            transcript_delivery: gold_band::app::observability::TranscriptDelivery::Routed,
            workspace_id: "ws".into(),
            issue_id: None,
            local_project_id: "p".into(),
            local_task_id: "t".into(),
            local_run_id: "r".into(),
            title: None,
            started_at: String::new(),
            issue_kind: None,
            run_mode: "direct".into(),
            dpms_required: false,
            claim_system_story_id: None,
            confirmed_dpms_report: None,
            rejected_dpms_report: None,
        }
    }

    async fn transcript_after_terminal(boundary: TranscriptBoundary) -> (bool, bool) {
        use crate::multica::transcript::{self, DRAIN_TIMEOUT, TranscriptRegistry};
        use gold_band::app::observability::TranscriptDelivery::Routed;
        use tauri::Manager;
        let app = tauri::test::mock_app();
        let handle = app.handle();
        app.manage(TranscriptRegistry::default());
        app.manage(super::WorkspaceSync::default());
        let shared = crate::multica::shared_state();
        shared
            .lock()
            .unwrap()
            .register_active_run("remote", transcript_active_run());
        let replacement = matches!(boundary, TranscriptBoundary::Replaced).then(|| shared.clone());
        if let Some(state) = &replacement {
            state
                .lock()
                .unwrap()
                .active_runs
                .get_mut("remote")
                .unwrap()
                .local_run_id = "before".into();
        }
        app.manage(shared);
        let root = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(root.path()).unwrap();
        let (listener, client) = loopback_client().await;
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (line, body, socket) = read_request(&listener).await;
                seen.lock()
                    .unwrap()
                    .push((line.clone(), String::from_utf8(body).unwrap()));
                let response = if line.starts_with("GET ") {
                    if let Some(state) = &replacement {
                        state
                            .lock()
                            .unwrap()
                            .active_runs
                            .get_mut("remote")
                            .unwrap()
                            .local_run_id = "r".into();
                    }
                    r#"{"status":"cancelled"}"#
                } else {
                    "{}"
                };
                send_response(socket, "200 OK", response).await;
            }
        });
        let admission = app
            .state::<TranscriptRegistry>()
            .admit_loopback_fixture(client.clone(), root.to_owned());
        let (_, pending) = transcript::launch_pending_start(Some(admission), || Ok(())).unwrap();
        let pending = pending.unwrap();
        let finish = || transcript::finish_run(Routed, handle, "p", "t", "r", DRAIN_TIMEOUT);
        match boundary {
            TranscriptBoundary::Cancel | TranscriptBoundary::Replaced => {
                pending.commit();
                super::detect_cancelled_active_runs(handle, &client, 0).await;
            }
            TranscriptBoundary::Rollback => pending.reject_start(),
            TranscriptBoundary::SettledRollback => {
                finish().await;
                pending.reject_start();
            }
            TranscriptBoundary::Complete => pending.commit(),
        }
        finish().await;
        let dir = root.join("attempt");
        std::fs::create_dir_all(&dir).unwrap();
        gold_band::acp::usage::append_prompt_completed(
            &dir.join("acp.prompt-usage.jsonl"),
            "late",
            1,
            "1Z",
            None,
            &gold_band::acp::usage::AcpPromptTokenUsage {
                input_tokens: Some(37),
                ..Default::default()
            },
            Some("provider"),
            Some("model"),
        )
        .unwrap();
        transcript::accumulate_usage(Routed, handle, "p", "t", "r", dir.as_str());
        finish().await;
        let mut event = gold_band::acp::events::normalize_session_update(
            1,
            None,
            &serde_json::json!({"sessionUpdate":"agent_message_chunk"}),
        );
        event.kind = "textDelta".into();
        event.content = Some("late-marker".into());
        transcript::observe(
            Routed,
            handle,
            "p",
            &gold_band::app::AcpLiveEventContext {
                task_id: "t".into(),
                task_uuid: None,
                run_id: "r".into(),
                round_id: "rd".into(),
                node_id: "n".into(),
                attempt_id: "a".into(),
                outer_node_id: None,
                outer_attempt_id: None,
            },
            &event,
        );
        finish().await;
        server.abort();
        let _ = server.await;
        let rows = requests.lock().unwrap();
        (
            rows.iter()
                .any(|(p, b)| p.contains("/remote/messages") && b.contains("late-marker")),
            rows.iter()
                .any(|(p, b)| p.contains("/remote/usage") && b.contains("37")),
        )
    }

    #[tokio::test]
    async fn start_authority_status_after_local_finish_controls_live_and_restart_followup() {
        use crate::multica::transcript::{
            self, DRAIN_TIMEOUT, StartupTranscripts, TranscriptRegistry,
        };
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        const CHILD: &str = "GB_TEST_STATUS_AFTER_FINISH_HOME";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = gold_band::process::background_command(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("GOLD_BAND_HOME", home.path().join("gold"))
                .env("MALING_HOME", home.path().join("maling"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        for (status, can_follow_up) in [("completed", true), ("cancelled", false)] {
            let root = tempfile::tempdir().unwrap();
            let (listener, client) = loopback_client().await;
            let app = tauri::test::mock_app();
            let handle = app.handle();
            let registry = TranscriptRegistry::default();
            let shared = crate::multica::shared_state();
            let run = transcript_active_run();
            app.manage(registry.clone());
            app.manage(super::WorkspaceSync::default());
            app.manage(shared.clone());
            let context = DesktopContext {
                repo_root: camino::Utf8Path::from_path(root.path()).unwrap().to_owned(),
                config: gold_band::config::RuntimeConfig {
                    desktop_multica_base_url: Some(format!(
                        "http://{}",
                        listener.local_addr().unwrap()
                    )),
                    desktop_multica_pat: Some("test".into()),
                    desktop_multica_account: Some(gold_band::config::MulticaAccountRef {
                        name: None,
                        email: Some("test@example.invalid".into()),
                    }),
                    ..Default::default()
                },
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            };
            let store = context.app();
            let config = context.config.clone();
            app.manage(DesktopState::new(context));
            shared
                .lock()
                .unwrap()
                .register_active_run(status, run.clone());
            transcript::admit_run(
                handle,
                0,
                "p",
                status,
                "t",
                "r",
                None,
                transcript::UsageClaim::Fresh,
                None,
                false,
            )
            .unwrap()
            .unwrap()
            .commit();
            let answer = async {
                let (line, _, socket) = read_request(&listener).await;
                assert!(line.starts_with("GET ") && line.contains(status));
                transcript::finish_run(
                    run.transcript_delivery,
                    handle,
                    "p",
                    "t",
                    "r",
                    DRAIN_TIMEOUT,
                )
                .await;
                store
                    .with_state(|s| {
                        assert!(crate::multica::bridge::finalize_terminal_state(
                            s,
                            &shared,
                            status,
                            &run,
                            "completed",
                            Some(&registry)
                        ));
                        assert!(
                            s.remote_transcript_continuity
                                .as_ref()
                                .unwrap()
                                .contains_key(status)
                        );
                        s.remote_task_conversations
                            .get_or_insert_with(Default::default)
                            .insert(
                                status.into(),
                                gold_band::config::RemoteTaskConversation {
                                    local_task_id: "next-task".into(),
                                    local_run_id: "next-run".into(),
                                    session_id: None,
                                    work_dir: None,
                                },
                            );
                        (true, ())
                    })
                    .unwrap();
                send_response(socket, "200 OK", &format!(r#"{{"status":"{status}"}}"#)).await;
            };
            tokio::join!(
                super::detect_cancelled_active_runs(handle, &client, 0),
                answer
            );
            let same_process = registry.begin_login(1).1.contains_key(status);
            registry.reset(2);
            let disk = store.load_state().unwrap();
            assert!(
                disk.remote_completed_tasks
                    .iter()
                    .any(|c| c.remote_task_id == status)
            );
            assert_eq!(
                disk.remote_task_conversations.as_ref().unwrap()[status].local_run_id,
                "next-run"
            );
            StartupTranscripts::new(&config, &disk).install(handle, 2);
            let restarted = registry.begin_login(3).1.contains_key(status);
            assert_eq!(
                (same_process, restarted),
                (can_follow_up, can_follow_up),
                "late {status}"
            );
        }
    }

    #[tokio::test]
    async fn start_authority_late_status_cannot_revoke_replacement_owner() {
        assert_eq!(
            transcript_after_terminal(TranscriptBoundary::Replaced).await,
            (true, true)
        );
    }

    #[tokio::test]
    async fn terminal_route_cancellation_excludes_late_messages_and_usage() {
        assert_eq!(
            transcript_after_terminal(TranscriptBoundary::Cancel).await,
            (false, false)
        );
    }
    #[tokio::test]
    async fn terminal_route_start_rollback_excludes_late_messages_and_usage() {
        assert_eq!(
            transcript_after_terminal(TranscriptBoundary::Rollback).await,
            (false, false)
        );
    }
    #[tokio::test]
    async fn terminal_route_start_rollback_after_finish_removes_ready_route() {
        assert_eq!(
            transcript_after_terminal(TranscriptBoundary::SettledRollback).await,
            (false, false)
        );
    }
    #[tokio::test]
    async fn terminal_route_normal_completion_allows_followup_messages_and_usage() {
        assert_eq!(
            transcript_after_terminal(TranscriptBoundary::Complete).await,
            (true, true)
        );
    }

    async fn loopback_client() -> (tokio::net::TcpListener, super::MulticaClient) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = super::MulticaClient::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Some("test".into()),
        )
        .unwrap();
        (listener, client)
    }

    // Exercise the public launcher, not a mock of the scheduler. Keep the actual HTTP
    // request open: a serialized loop will exhaust its client deadline and start the
    // next missing registration instead of keeping the existing runtime alive.
    async fn heartbeat_while_maintenance_is_held(held_path: &str) {
        use crate::state::{DesktopContext, DesktopState};
        use std::time::{Duration, Instant};
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(super::WorkspaceSync::default());
        let shared = crate::multica::shared_state();
        {
            let mut guard = shared.lock().unwrap();
            guard.set_runtime_id("ready", "runtime-ready");
            guard.pat_renew_not_before = Some(Instant::now() + Duration::from_secs(3600));
        }
        app.manage(shared);
        let (listener, _) = loopback_client().await;
        let root = tempfile::tempdir().unwrap();
        let mut config = gold_band::config::RuntimeConfig::default();
        config.desktop_multica_enabled = true;
        config.desktop_multica_base_url =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        config.desktop_multica_pat = Some("test".into());
        config.desktop_multica_daemon_id = Some("daemon".into());
        config.desktop_multica_workspaces = ["ready", "missing-1", "missing-2"]
            .map(|id| super::RemoteWorkspaceRef {
                id: id.into(),
                name: id.into(),
                slug: id.into(),
                provider: "provider".into(),
            })
            .into();
        app.manage(DesktopState::new(DesktopContext {
            repo_root: camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
            config,
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        let heartbeat = super::start_multica_loop(app.handle().clone());
        let observe = async {
            let mut held = None;
            let mut heartbeats = 0;
            let mut first_heartbeat = None;
            while heartbeats < 2 {
                let (line, body, stream) = read_request(&listener).await;
                let path = line.split_whitespace().nth(1).unwrap();
                if path == "/api/daemon/heartbeat" {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["runtime_id"],
                        "runtime-ready"
                    );
                    if held.is_some() {
                        heartbeats += 1;
                        let now = Instant::now();
                        if let Some(first) = first_heartbeat.replace(now) {
                            eprintln!(
                                "held {held_path}: heartbeat interval {:?}",
                                now.duration_since(first)
                            );
                        }
                    }
                    send_response(stream, "200 OK", r#"{"status":"ok"}"#).await;
                } else if held.is_some() {
                    panic!(
                        "while {held_path} was held only {heartbeats} heartbeats arrived before the next maintenance request: {line}"
                    );
                } else if path == held_path {
                    held = Some(stream); // no response until both subsequent heartbeat ticks
                    crate::commands::request_multica_workspace_sync(app.state());
                } else {
                    // Startup verify unavailable: enter the ordinary tick self-heal path.
                    assert!(matches!(path, "/api/me" | "/api/workspaces"));
                    send_response(stream, "503 Service Unavailable", "{}").await;
                }
            }
            held.unwrap()
        };
        let _held_socket = tokio::time::timeout(Duration::from_secs(50), observe)
            .await
            .expect("loopback fixture stalled");
        let sync = app.state::<super::WorkspaceSync>();
        assert!(
            sync.flight.try_lock().is_err(),
            "maintenance lost its permit"
        );
        if held_path == "/api/workspaces" {
            // Simulate disconnect while the HTTP request is still held. The old session
            // must release the connect permit on the next tick, not after the 30s timeout.
            *sync.binding().unwrap() += 1;
            drop(
                tokio::time::timeout(Duration::from_secs(7), sync.flight.lock())
                    .await
                    .expect("stale flight survived disconnect"),
            );
        }
        heartbeat.abort();
        let _ = heartbeat.await;
        drop(
            tokio::time::timeout(Duration::from_secs(1), sync.flight.lock())
                .await
                .expect("maintenance outlived its heartbeat loop"),
        );
    }

    #[tokio::test]
    async fn multica_tick_keeps_heartbeats_during_membership_sync() {
        heartbeat_while_maintenance_is_held("/api/workspaces").await;
    }

    #[tokio::test]
    async fn multica_tick_keeps_heartbeats_during_serial_registration() {
        heartbeat_while_maintenance_is_held("/api/daemon/register").await;
    }

    #[tokio::test]
    async fn multica_tick_late_heartbeat_404_preserves_replacement_registration() {
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(super::WorkspaceSync::default());
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "old");
        app.manage(shared.clone());
        let (listener, client) = loopback_client().await;
        let heartbeat = super::heartbeat_once(app.handle(), &client, "ws", "old", 0);
        let server = reply_after_request(listener, "404 Not Found", "{}", || {
            shared.lock().unwrap().set_runtime_id("ws", "new");
        });
        tokio::join!(heartbeat, server);
        assert_eq!(shared.lock().unwrap().runtime_id("ws"), Some("new"));
    }

    #[tokio::test]
    async fn multica_membership_revokes_before_failed_settings_io_and_recovers() {
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        // Desktop settings live at a process-wide path; never corrupt a real profile.
        const CHILD: &str = "GOLD_BAND_TEST_MEMBERSHIP_IO";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let result = gold_band::process::background_command(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("GOLD_BAND_HOME", home.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let home = camino::Utf8PathBuf::from(std::env::var("GOLD_BAND_HOME").unwrap());
        let (listener, client) = loopback_client().await;
        let ws = |id: &str| super::RemoteWorkspaceRef {
            id: id.into(),
            name: id.into(),
            slug: id.into(),
            provider: "provider".into(),
        };
        let mut settings = gold_band::config::SettingsConfig::default();
        settings.desktop_multica_enabled = Some(true);
        settings.desktop_multica_base_url =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        settings.desktop_multica_pat = Some("test".into());
        settings.desktop_multica_daemon_id = Some("daemon".into());
        settings.desktop_multica_workspaces = Some(vec![ws("keep"), ws("revoked")]);
        let context = DesktopContext {
            repo_root: home.clone(),
            config: gold_band::config::RuntimeConfig::default().apply_settings(&settings),
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        };
        let path = context.app().paths.user_settings_file();
        assert!(path.starts_with(&home));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "invalid json").unwrap();
        let app = tauri::test::mock_app();
        app.manage(DesktopState::new(context));
        app.manage(super::WorkspaceSync::default());
        let sync = app.state::<super::WorkspaceSync>();
        let shared = crate::multica::shared_state();
        shared
            .lock()
            .unwrap()
            .set_runtime_id("keep", "runtime-keep");
        shared
            .lock()
            .unwrap()
            .set_runtime_id("revoked", "runtime-revoked");
        app.manage(shared.clone());
        async fn serve(
            action: impl Future<Output = ()>,
            listener: &tokio::net::TcpListener,
            before_list: impl Fn(),
        ) -> Vec<String> {
            tokio::pin!(action);
            let mut registered = Vec::new();
            loop {
                tokio::select! {
                    () = &mut action => return registered,
                    (line, body, stream) = read_request(listener) => {
                        if line.starts_with("GET /api/workspaces ") {
                            before_list();
                            send_response(stream, "200 OK", r#"[{"id":"keep","name":"keep"},{"id":"new","name":"new"}]"#).await;
                        } else {
                            assert!(line.starts_with("POST /api/daemon/register "), "{line}");
                            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                            let id = body["workspace_id"].as_str().unwrap().to_owned();
                            send_response(stream, "200 OK", &format!(r#"{{"runtimes":[{{"id":"runtime-{id}"}}]}}"#)).await;
                            registered.push(id);
                        }
                    }
                }
            }
        }
        let connect = async |session| {
            let mut schedule = sync.flight.lock().await;
            super::register_all_bound_workspaces(app.handle(), session, &mut schedule).await;
        };
        // Old generation's successful list must not revoke replacement runtime IDs.
        assert!(
            serve(connect(0), &listener, || *sync.binding().unwrap() += 1)
                .await
                .is_empty()
        );
        assert_eq!(
            shared.lock().unwrap().runtime_id("revoked"),
            Some("runtime-revoked")
        );
        let registered = serve(connect(1), &listener, || {}).await;
        assert_eq!(
            shared.lock().unwrap().runtime_id("revoked"),
            None,
            "known revocation must survive failed settings I/O"
        );
        assert_eq!(
            shared.lock().unwrap().runtime_id("keep"),
            Some("runtime-keep")
        );
        assert!(
            registered.is_empty(),
            "connect used stale settings: {registered:?}"
        );
        let tick = || super::maintain_workspaces(app.handle().clone(), client.clone(), 1);
        assert!(
            serve(tick(), &listener, || panic!("backoff bypassed"))
                .await
                .is_empty()
        );
        // Disk already matches the server after repair; the stale in-memory projection
        // must still be refreshed before self-healing new registrations.
        settings.desktop_multica_workspaces = Some(vec![ws("keep"), ws("new")]);
        std::fs::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();
        sync.flight.lock().await.next_periodic = None;
        assert_eq!(serve(tick(), &listener, || {}).await, ["new"]);
        assert_eq!(shared.lock().unwrap().runtime_id("revoked"), None);
        assert_eq!(
            shared.lock().unwrap().runtime_id("new"),
            Some("runtime-new")
        );
    }

    #[tokio::test]
    async fn multica_auth_scope_membership_401_suspends_even_without_workspaces() {
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(super::WorkspaceSync::default());
        let shared = crate::multica::shared_state();
        app.manage(shared.clone());
        let sync = app.state::<super::WorkspaceSync>();
        let (listener, client) = loopback_client().await;
        let mirror = super::sync_workspace_memberships(app.handle(), &client, &sync, 0, |_| {
            panic!("401 cannot apply memberships")
        });
        let server = reply_after_request(listener, "401 Unauthorized", "{}", || {});
        let (ok, _) = tokio::join!(mirror, server);
        assert!(!ok);
        assert!(
            shared.lock().unwrap().auth_invalidated,
            "current membership 401 must request re-login"
        );
    }

    #[test]
    fn workspace_board_delete_does_not_wait_for_a_binding_writer() {
        const CHILD: &str = "GOLD_BAND_TEST_DELETE_LOCK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = gold_band::process::background_command(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("GOLD_BAND_HOME", home.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(std::env::var_os("GOLD_BAND_HOME").is_some());
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(super::WorkspaceSync::default());
        app.manage(crate::multica::shared_state());
        let root = tempfile::tempdir().unwrap();
        let mut config = gold_band::config::RuntimeConfig::default();
        config.desktop_multica_pat = Some("pat".into());
        config.desktop_multica_workspaces = vec![super::RemoteWorkspaceRef {
            id: "ws".into(),
            name: "ws".into(),
            slug: "ws".into(),
            provider: "provider".into(),
        }];
        let context = DesktopContext {
            repo_root: camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
            config,
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        };
        let store = context.app();
        store.with_state(|s| {
            s.remote_completed_tasks.push(serde_json::from_value(serde_json::json!({
                "remoteTaskId":"same", "workspaceId":"ws", "localProjectId":"p", "localTaskId":"t", "localRunId":"r", "status":"completed", "title":"new owner", "completedAt":"now"
            })).unwrap());
            (true, ())
        }).unwrap();
        app.manage(DesktopState::new(context));
        let sync = app.state::<super::WorkspaceSync>();
        let locator = || crate::view_models_conversation::ConversationRunLocatorVm {
            project_id: "p".into(),
            task_id: "t".into(),
            task_uuid: None,
            run_id: "r".into(),
        };
        let delete = |generation| {
            let handle = app.handle().clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let result = tauri::async_runtime::block_on(
                    crate::multica::commands::remove_remote_completed_task(
                        handle,
                        "same".into(),
                        "ws".into(),
                        generation,
                        locator(),
                        "test".into(),
                    ),
                );
                let _ = tx.send(result);
            });
            rx
        };
        // The user clicked run r; another transaction finishes run r2 under the same binding/key.
        let waiting = store
            .with_state(|s| {
                let waiting = delete(0);
                assert!(matches!(
                    waiting.recv_timeout(std::time::Duration::from_millis(70)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ));
                s.remote_completed_tasks[0].local_run_id = "r2".into();
                (true, waiting)
            })
            .unwrap();
        waiting
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .load_state()
                .unwrap()
                .remote_completed_tasks
                .first()
                .map(|r| r.local_run_id.as_str()),
            Some("r2"),
            "stale click cannot delete a replacement run"
        );
        store
            .with_state(|s| {
                s.remote_completed_tasks[0].local_run_id = "r".into();
                (true, ())
            })
            .unwrap();
        let mut binding_writer = sync.binding().unwrap();
        let completed = delete(0).recv_timeout(std::time::Duration::from_secs(2));
        *binding_writer += 1;
        drop(binding_writer);
        assert_eq!(
            completed
                .expect("delete must not wait for a binding writer")
                .unwrap_err()
                .code,
            "remote.history-busy"
        );
        assert!(
            delete(0)
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .is_err()
        );
        assert_eq!(
            store.load_state().unwrap().remote_completed_tasks[0].title,
            "new owner"
        );
        // Delete arrives while another state transaction owns the disk. A rebind
        // must still acquire the binding and its new same-ID row must survive.
        let waiting = store
            .with_state(|s| {
                let waiting = delete(1);
                assert!(matches!(
                    waiting.recv_timeout(std::time::Duration::from_millis(100)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ));
                *sync
                    .try_binding()
                    .expect("delete held binding while waiting for disk") += 1;
                s.remote_completed_tasks[0].title = "replacement".into();
                (true, waiting)
            })
            .unwrap();
        assert!(
            waiting
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .is_err()
        );
        assert_eq!(
            store.load_state().unwrap().remote_completed_tasks[0].title,
            "replacement"
        );
        for _ in 0..2 {
            tauri::async_runtime::block_on(crate::multica::commands::remove_remote_completed_task(
                app.handle().clone(),
                "same".into(),
                "ws".into(),
                2,
                locator(),
                "test".into(),
            ))
            .unwrap();
            assert!(
                store
                    .load_state()
                    .unwrap()
                    .remote_completed_tasks
                    .is_empty()
            );
        }
    }

    #[test]
    fn workspace_board_ipc_extracts_main_webview_with_native_child() {
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        let root = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_builder()
            .manage(super::WorkspaceSync::default())
            .manage(crate::multica::shared_state())
            .manage(DesktopState::new(DesktopContext {
                repo_root: camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
                config: Default::default(),
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            }))
            .invoke_handler(tauri::generate_handler![
                crate::multica::commands::get_remote_issue_board,
                crate::multica::commands::get_remote_task_requirement
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let main = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        app.get_window("main")
            .unwrap()
            .add_child(
                tauri::webview::WebviewBuilder::new("native-child", Default::default()),
                tauri::PhysicalPosition::new(0, 0),
                tauri::PhysicalSize::new(80, 60),
            )
            .unwrap();
        let invoke = |cmd: &str, body| {
            tauri::test::get_ipc_response(
                &main,
                tauri::webview::InvokeRequest {
                    cmd: cmd.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: if cfg!(any(windows, target_os = "android")) {
                        "http://tauri.localhost"
                    } else {
                        "tauri://localhost"
                    }
                    .parse()
                    .unwrap(),
                    body: tauri::ipc::InvokeBody::Json(body),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.into(),
                },
            )
        };
        let result = invoke(
            "get_remote_issue_board",
            serde_json::json!({ "workspaceId": null, "onRead": "__CHANNEL__:2" }),
        );
        assert_eq!(
            result.unwrap().deserialize::<serde_json::Value>().unwrap()["connected"],
            false
        );
        let mut args =
            serde_json::json!({"workspaceId":"ws", "taskId":"t", "bindingGeneration":99});
        let missing = invoke("get_remote_task_requirement", args.clone())
            .err()
            .unwrap();
        assert!(
            missing
                .as_str()
                .is_some_and(|s| s.contains("expectedIssueId")),
            "{missing}"
        );
        args["expectedIssueId"] = serde_json::Value::Null;
        let direct = invoke("get_remote_task_requirement", args).err().unwrap();
        assert_eq!(
            direct["code"],
            crate::multica::error::MulticaError::ConnectCancelled.code()
        );
    }

    #[tokio::test]
    async fn rerun_receipt_requires_its_original_scope_even_without_another_board_read() {
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        const BOARD: &str = r#"{"issues":[{"issue_id":"i","title":"done","assignee_type":"agent","status_category":"done","status":"done","position":1,"updated_at":"now"}],"total":1,"next_cursor":null}"#;
        for change in [
            "permission-restored",
            "runtime-restored",
            "workspace-restored",
            "auth-restored",
            "runtime",
            "revoke",
            "binding",
        ] {
            let app = tauri::test::mock_app();
            app.manage(super::WorkspaceSync::default());
            let shared = crate::multica::shared_state();
            app.manage(shared.clone());
            let root = tempfile::tempdir().unwrap();
            let (listener, _) = loopback_client().await;
            let mut config = gold_band::config::RuntimeConfig::default();
            config.desktop_multica_base_url =
                Some(format!("http://{}", listener.local_addr().unwrap()));
            config.desktop_multica_pat = Some("test".into());
            config.desktop_multica_workspaces = vec![super::RemoteWorkspaceRef {
                id: "ws".into(),
                name: "ws".into(),
                slug: "ws".into(),
                provider: "test".into(),
            }];
            app.manage(DesktopState::new(DesktopContext {
                repo_root: camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
                config,
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            }));
            shared.lock().unwrap().set_runtime_id("ws", "R1");
            let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
                .build()
                .unwrap();
            let read_board = || {
                crate::multica::commands::get_remote_issue_board(
                    view.as_ref().clone(),
                    app.state(),
                    app.state(),
                    None,
                    None,
                )
            };
            let (board, _) = tokio::join!(
                read_board(),
                capture_request(&listener, "200 OK", BOARD, || {})
            );
            let generation = board.unwrap().binding_generation;
            let (live, _) = tokio::join!(
                crate::multica::commands::get_remote_execution_summary(
                    app.handle().clone(),
                    app.state(),
                    app.state(),
                    "ws".into()
                ),
                capture_request(
                    &listener,
                    "200 OK",
                    r#"[{"id":"T1","issue_id":"i","status":"queued"}]"#,
                    || {}
                )
            );
            assert!(live.unwrap().sync_complete);
            let rerun = || {
                crate::multica::commands::rerun_remote_issue(
                    app.state(),
                    app.handle().clone(),
                    app.state(),
                    "ws".into(),
                    "i".into(),
                    generation,
                    None,
                    "R1".into(),
                )
            };
            let server = async {
                let (post, _, stream) = read_request(&listener).await;
                assert!(post.starts_with("POST /api/daemon/issues/i/rerun "));
                match change {
                    "permission-restored" => {
                        for (status, body, denied) in
                            [("403 Forbidden", "{}", true), ("200 OK", BOARD, false)]
                        {
                            let (snapshot, (request, _)) = tokio::join!(
                                read_board(),
                                capture_request(&listener, status, body, || {})
                            );
                            assert!(request.starts_with("GET /api/daemon/workspaces/ws/board?"));
                            let snapshot = snapshot.unwrap();
                            assert_eq!(snapshot.inaccessible_workspace_id.is_some(), denied);
                            assert_eq!(snapshot.boards_by_workspace.contains_key("ws"), !denied);
                        }
                    }
                    "workspace-restored" => {
                        let mut state = shared.lock().unwrap();
                        state.board_access.active_workspace_selected(
                            generation,
                            Some("ws"),
                            "other",
                        );
                        state.board_access.active_workspace_selected(
                            generation,
                            Some("other"),
                            "ws",
                        );
                    }
                    "auth-restored" => {
                        super::observe_token_invalid(app.handle(), generation);
                        shared.lock().unwrap().reset_auth_state();
                    }
                    "runtime-restored" => {
                        let mut state = shared.lock().unwrap();
                        state.set_runtime_id("ws", "R2");
                        state.set_runtime_id("ws", "R1");
                    }
                    "runtime" => shared.lock().unwrap().set_runtime_id("ws", "R2"),
                    "revoke" => shared
                        .lock()
                        .unwrap()
                        .board_access
                        .revoke_workspace(generation, "ws"),
                    _ => *app.state::<super::WorkspaceSync>().binding().unwrap() += 1,
                }
                tokio::select! {
                    duplicate = rerun() => assert!(duplicate.is_err()),
                    _ = listener.accept() => panic!("an in-flight rerun must not send another POST"),
                }
                send_response(stream, "202 Accepted", r#"{"id":"T2","issue_id":"i"}"#).await;
            };
            let (receipt, _) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(rerun(), server)
            })
            .await
            .expect("the admitted issue must send a single POST");
            assert_eq!(
                receipt.unwrap_err().code,
                "remote.rerun-accepted-unlinked",
                "{change}"
            );
            let state = shared.lock().unwrap();
            assert!(state.board_access.blocks_claim(generation, "ws", "i", "T1"));
            assert!(
                !state.board_access.blocks_claim(generation, "ws", "i", "T2"),
                "the original reservation must settle"
            );
        }
    }

    #[tokio::test]
    async fn workspace_board_without_runtime_publishes_only_complete_authorized_reads() {
        // This test damages its local history file. Isolate GOLD_BAND_HOME from the
        // developer's machine and from parallel tests, without mutating process env.
        const CHILD: &str = "GOLD_BAND_TEST_BOARD_HISTORY_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = gold_band::process::background_command(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("GOLD_BAND_HOME", home.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(super::WorkspaceSync::default());
        app.manage(crate::multica::shared_state());
        let root = tempfile::tempdir().unwrap();
        let mut config = gold_band::config::RuntimeConfig::default();
        let (listener, _) = loopback_client().await;
        config.desktop_multica_base_url =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        config.desktop_multica_pat = Some("test".into());
        config.desktop_multica_workspaces = ["ws-a", "ws-b"]
            .iter()
            .map(|id| super::RemoteWorkspaceRef {
                id: (*id).into(),
                name: (*id).into(),
                slug: (*id).into(),
                provider: "provider".into(),
            })
            .collect();
        app.manage(DesktopState::new(DesktopContext {
            repo_root: camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
            config,
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let read = |id: Option<&str>| {
            crate::multica::commands::get_remote_issue_board(
                view.as_ref().clone(),
                app.state(),
                app.state(),
                id.map(str::to_owned),
                None,
            )
        };
        // A directly assigned done issue may have an obsolete queued row, but no in-flight work.
        let remote_only = || async {
            let response = r#"{"issues":[{"issue_id":"i1","issue_key":"P-1","title":"Remote only","assignee_type":"agent","status_category":"done","status":"custom_done","position":1,"updated_at":"2026-12-08T00:00:00Z"}],"total":1,"next_cursor":null}"#;
            let (request, _) = capture_request(&listener, "200 OK", response, || {}).await;
            assert!(
                request
                    .starts_with("GET /api/daemon/workspaces/ws-a/board?scope=maling&limit=200 ")
            );
        };
        let (board, _) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(read(None), remote_only())
        })
        .await
        .expect("board must fetch workspace issues even without a registered runtime");
        let board = board.unwrap();
        assert_eq!(board.workspaces.len(), 2);
        assert_eq!(board.boards_by_workspace["ws-a"].issues[0].issue_id, "i1");
        let history = || {
            crate::multica::commands::get_remote_execution_history(
                app.handle().clone(),
                app.state(),
                app.state(),
                "ws-a".into(),
            )
        };
        assert!(
            history().await.unwrap().sync_complete,
            "history needs no runtime"
        );
        let state_file = app
            .state::<DesktopState>()
            .context()
            .unwrap()
            .app()
            .paths
            .user_state_file();
        std::fs::create_dir_all(state_file.parent().unwrap()).unwrap();
        std::fs::write(state_file, "{bad history").unwrap();
        assert!(history().await.is_err());
        // Broken history must not affect the live read or the rerun POST tested below.
        {
            let shared = app.state::<super::SharedMulticaState>();
            let mut guard = shared.lock().unwrap();
            guard.set_runtime_id("ws-a", "runtime-a");
            guard.set_runtime_id("ws-b", "runtime-b");
        }
        let rerun = || {
            crate::multica::commands::rerun_remote_issue(
                app.state(),
                app.handle().clone(),
                app.state(),
                "ws-a".into(),
                "i1".into(),
                board.binding_generation,
                None,
                "runtime-a2".into(),
            )
        };
        let summary = || {
            crate::multica::commands::get_remote_execution_summary(
                app.handle().clone(),
                app.state(),
                app.state(),
                "ws-a".into(),
            )
        };
        let (first, request) =
            tokio::join!(summary(), capture_request(&listener, "200 OK", "[]", || {}));
        assert!(
            request
                .0
                .starts_with("GET /api/daemon/runtimes/runtime-a/tasks/pending ")
        );
        let first = first.unwrap();
        assert!(first.sync_complete);
        assert_eq!(first.runtime_id.as_deref(), Some("runtime-a"));
        app.state::<super::SharedMulticaState>()
            .lock()
            .unwrap()
            .set_runtime_id("ws-a", "runtime-a2");
        let refused = tokio::time::timeout(std::time::Duration::from_secs(1), rerun())
            .await
            .expect("R1 evidence must not authorize a POST on R2");
        assert!(refused.is_err());
        let reject_rerun = || async {
            tokio::select! {
                result = rerun() => assert_eq!(result.unwrap_err().code, crate::multica::error::MulticaError::ClaimConflict.code()),
                _ = listener.accept() => panic!("an in-flight issue must not POST rerun"),
            }
        };
        for occupied in ["dispatched", "running", "unrecognized"] {
            let rows = serde_json::json!([
                {"id":"busy", "issue_id":"i1", "status":occupied},
                {"id":"queued", "issue_id":"i1", "status":"queued"}
            ])
            .to_string();
            let (result, _) = tokio::join!(
                summary(),
                capture_request(&listener, "200 OK", &rows, || {})
            );
            assert!(result.unwrap().sync_complete);
            reject_rerun().await;
        }
        let (second, request) = tokio::join!(
            summary(),
            capture_request(
                &listener,
                "200 OK",
                r#"[{"id":"T1","issue_id":"i1","status":"queued"}]"#,
                || {}
            )
        );
        assert!(
            request
                .0
                .starts_with("GET /api/daemon/runtimes/runtime-a2/tasks/pending ")
        );
        assert!(second.unwrap().sync_complete);
        let stale = tokio::select! {
            result = crate::multica::commands::rerun_remote_issue(app.state(), app.handle().clone(), app.state(), "ws-a".into(), "i1".into(), board.binding_generation, None, "runtime-a".into()) => result,
            _ = listener.accept() => panic!("fresh R2 evidence must not authorize an R1 click"),
        };
        assert_eq!(
            stale.unwrap_err().code,
            crate::multica::error::MulticaError::RuntimeOffline.code()
        );
        let shared = app.state::<super::SharedMulticaState>();
        let launch = (board.binding_generation, "ws-a".into(), "local".into());
        shared
            .lock()
            .unwrap()
            .launching_tasks
            .insert(launch.clone(), Some("i1".into()));
        reject_rerun().await;
        shared.lock().unwrap().launching_tasks.remove(&launch);
        shared.lock().unwrap().register_active_run(
            "local",
            crate::multica::state::ActiveRemoteRun {
                transcript_delivery: Default::default(),
                workspace_id: "ws-a".into(),
                issue_id: Some("i1".into()),
                local_project_id: "p".into(),
                local_task_id: "t".into(),
                local_run_id: "r".into(),
                title: None,
                started_at: String::new(),
                issue_kind: None,
                run_mode: "direct".into(),
                dpms_required: false,
                claim_system_story_id: None,
                confirmed_dpms_report: None,
                rejected_dpms_report: None,
            },
        );
        reject_rerun().await;
        shared.lock().unwrap().drop_active_run("local");
        // A 202 echoing the obsolete task (or lacking a receipt) may have enqueued a
        // replacement. Do not expose a task ID, reopen the draft, or replay the POST.
        for (obsolete, body) in [("T1", r#"{"id":"T1","issue_id":"i1"}"#), ("T3", "{}")] {
            let (result, request) = tokio::join!(
                rerun(),
                capture_request(&listener, "202 Accepted", body, || {})
            );
            assert_eq!(
                result.unwrap_err().code,
                crate::multica::error::MulticaError::RerunAcceptedUnlinked.code()
            );
            assert!(request.0.starts_with("POST /api/daemon/issues/i1/rerun "));
            assert!(shared.lock().unwrap().board_access.blocks_claim(
                board.binding_generation,
                "ws-a",
                "i1",
                obsolete
            ));
            reject_rerun().await;
            let (fresh_board, _) = tokio::join!(read(None), remote_only());
            assert!(fresh_board.unwrap().boards_by_workspace["ws-a"].sync_complete);
            let (fresh_execution, _) = tokio::join!(
                summary(),
                capture_request(
                    &listener,
                    "200 OK",
                    r#"[{"id":"T3","issue_id":"i1","status":"queued"}]"#,
                    || {}
                )
            );
            assert!(fresh_execution.unwrap().sync_complete);
        }
        // The issue has no local execution history. A repeat IPC without a fresh
        // post-send observation may not enqueue a second task, even after 202.
        let (accepted, request) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(
                rerun(),
                capture_request(
                    &listener,
                    "202 Accepted",
                    r#"{"id":"T2","issue_id":"i1","status":"queued"}"#,
                    || {}
                )
            )
        })
        .await
        .expect("queued-only rerun must send exactly one POST");
        assert_eq!(accepted.unwrap(), "T2");
        {
            let state = shared.lock().unwrap();
            assert!(
                state
                    .board_access
                    .blocks_claim(board.binding_generation, "ws-a", "i1", "T3")
            );
            assert!(
                !state
                    .board_access
                    .blocks_claim(board.binding_generation, "ws-a", "i1", "T2")
            );
        }
        assert!(request.0.starts_with("POST /api/daemon/issues/i1/rerun "));
        reject_rerun().await;
        let unknown =
            tokio::time::timeout(std::time::Duration::from_secs(1), read(Some("unbound")))
                .await
                .expect("explicit unbound ID must not wait for any runtime")
                .unwrap();
        assert_eq!(unknown.workspaces.len(), 2);
        assert!(unknown.boards_by_workspace.is_empty());

        let (failed, _) = tokio::join!(
            read(Some("ws-a")),
            capture_request(&listener, "404 Not Found", "{}", || {})
        );
        let failed = failed.unwrap();
        assert_eq!(failed.inaccessible_workspace_id.as_deref(), Some("ws-a"));
        assert!(!failed.auth_invalidated && failed.boards_by_workspace.is_empty());
        let (other, _) = tokio::join!(
            read(Some("ws-b")),
            capture_request(
                &listener,
                "200 OK",
                r#"{"issues":[],"total":0,"next_cursor":null}"#,
                || {}
            )
        );
        let other = other.unwrap();
        assert!(other.boards_by_workspace["ws-b"].sync_complete);
        assert!(other.inaccessible_workspace_id.is_none());
        let partial = async {
            capture_request(&listener,"200 OK",r#"{"issues":[{"issue_id":"i1","issue_key":"P-1","title":"Remote only","assignee_type":"agent","status_category":"blocked","status":"blocked","position":1,"updated_at":"2026-12-08T00:00:00Z"}],"total":2,"next_cursor":"i1"}"#,||{}).await;
            capture_request(&listener, "500 Internal Server Error", "{}", || {}).await;
        };
        let (snapshot, _) = tokio::join!(read(Some("ws-b")), partial);
        assert!(snapshot.unwrap().boards_by_workspace.is_empty());
        // A hidden/unmounted WebView consumer closes just its own lease during page one.
        let channel = || {
            Some(
                "__CHANNEL__:1"
                    .parse::<tauri::ipc::JavaScriptChannelId>()
                    .unwrap(),
            )
        };
        let scoped = || {
            crate::multica::commands::get_remote_issue_board(
                view.as_ref().clone(),
                app.state(),
                app.state(),
                Some("ws-b".into()),
                channel(),
            )
        };
        let lease_id = || {
            view.resources_table()
                .names()
                .find(|(_, name)| name.ends_with("::BoardRead"))
                .map(|(rid, _)| rid)
        };
        let (cancelled, _) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(scoped(), capture_request(&listener, "200 OK", r#"{"issues":[{"issue_id":"i1","title":"first","status_category":"done","status":"done","position":1,"updated_at":"now"}],"total":2,"next_cursor":"i1"}"#, || {
                let rid = lease_id().unwrap();
                view.resources_table().close(rid).unwrap();
            }))
        }).await.expect("closed lease must not request page two");
        assert!(cancelled.is_err());
        // One page hides with R1 on the wire and restores into R2. A pending or
        // failed R2 is not an authorization decision; a completed R2 is.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            for newer_grant_first in [false, true] {
                let r1 = scoped();
                tokio::pin!(r1);
                let (_, _, wire1) = tokio::select! {
                    req = read_request(&listener) => req,
                    _ = &mut r1 => panic!("R1 ended before its GET"),
                };
                let rid = lease_id().unwrap();
                view.resources_table().close(rid).unwrap();
                let r2 = scoped();
                tokio::pin!(r2);
                let (_, _, wire2) = tokio::select! {
                    req = read_request(&listener) => req,
                    _ = &mut r2 => panic!("R2 ended before its GET"),
                };
                let complete = r#"{"issues":[],"total":0,"next_cursor":null}"#;
                if newer_grant_first {
                    send_response(wire2, "200 OK", complete).await;
                    assert!(r2.await.unwrap().boards_by_workspace["ws-b"].sync_complete);
                    send_response(wire1, "404 Not Found", "{}").await;
                    assert!(r1.await.unwrap().inaccessible_workspace_id.is_none());
                } else {
                    send_response(wire1, "404 Not Found", "{}").await;
                    assert_eq!(
                        r1.await.unwrap().inaccessible_workspace_id.as_deref(),
                        Some("ws-b"),
                        "pending R2 masked the earlier explicit refusal"
                    );
                    send_response(wire2, "500 Internal Server Error", "{}").await;
                    let failed = r2.await.unwrap();
                    assert_eq!(failed.inaccessible_workspace_id.as_deref(), Some("ws-b"));
                    assert!(failed.boards_by_workspace.is_empty());
                    let (recovered, _) = tokio::join!(
                        scoped(),
                        capture_request(&listener, "200 OK", complete, || {})
                    );
                    let recovered = recovered.unwrap();
                    assert!(
                        recovered.inaccessible_workspace_id.is_none()
                            && recovered.boards_by_workspace["ws-b"].sync_complete
                    );
                }
            }
        })
        .await
        .unwrap();
        let interrupted = read(Some("ws-b"));
        tokio::pin!(interrupted);
        let mut membership_pages = 0;
        loop {
            tokio::select! {
                result = &mut interrupted => {
                    let denied = result.unwrap();
                    assert_eq!(denied.inaccessible_workspace_id.as_deref(), Some("ws-b"));
                    assert!(denied.boards_by_workspace.is_empty());
                    break;
                },
                (_, _, stream) = read_request(&listener) => {
                    membership_pages += 1;
                    let body = if membership_pages == 1 {
                        app.state::<super::SharedMulticaState>().lock().unwrap().board_access.revoke_workspace(0, "ws-b");
                        r#"{"issues":[{"issue_id":"i1","title":"first","status_category":"done","status":"done","position":1,"updated_at":"now"}],"total":2,"next_cursor":"i1"}"#
                    } else { r#"{"issues":[],"total":2,"next_cursor":null}"# };
                    send_response(stream, "200 OK", body).await;
                }
            }
        }
        assert_eq!(
            membership_pages, 1,
            "membership revocation must stop pagination"
        );
        // A newly started probe may recover this denied workspace.
        let (complete, _) = tokio::join!(
            scoped(),
            capture_request(
                &listener,
                "200 OK",
                r#"{"issues":[],"total":0,"next_cursor":null}"#,
                || {
                    assert!(lease_id().is_some());
                }
            )
        );
        assert!(complete.unwrap().boards_by_workspace["ws-b"].sync_complete);
        assert!(
            lease_id().is_none(),
            "command return reclaims the lease without a JS close"
        );
        // Binding replacement while page one is on the wire must stop the round before page two.
        let stale = read(Some("ws-b"));
        tokio::pin!(stale);
        let mut page_requests = 0;
        loop {
            tokio::select! {
                result = &mut stale => { assert!(result.is_err()); break; },
                (_, _, stream) = read_request(&listener) => {
                    page_requests += 1;
                    let body = if page_requests == 1 {
                        *app.state::<super::WorkspaceSync>().binding().unwrap() += 1;
                        r#"{"issues":[{"issue_id":"i1","title":"first","status_category":"done","status":"done","position":1,"updated_at":"now"}],"total":2,"next_cursor":"i1"}"#
                    } else { r#"{"issues":[],"total":2,"next_cursor":null}"# };
                    send_response(stream, "200 OK", body).await;
                }
            }
        }
        assert_eq!(page_requests, 1, "revoked round requested another page");
        let (failed, _) = tokio::join!(
            read(Some("ws-b")),
            capture_request(&listener, "401 Unauthorized", "{}", || {})
        );
        let failed = failed.unwrap();
        assert!(failed.boards_by_workspace.is_empty());
        assert!(failed.auth_invalidated);
    }

    #[tokio::test]
    async fn multica_auth_scope_late_board_401_ignores_replacement_connection() {
        use crate::state::{DesktopContext, DesktopState};
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(super::WorkspaceSync::default());
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "old-runtime");
        app.manage(shared.clone());
        let sync = app.state::<super::WorkspaceSync>();
        let (listener, _) = loopback_client().await;
        let root = tempfile::tempdir().unwrap();
        let mut config = gold_band::config::RuntimeConfig::default();
        config.desktop_multica_base_url =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        config.desktop_multica_pat = Some("test".into());
        config.desktop_multica_workspaces = vec![super::RemoteWorkspaceRef {
            id: "ws".into(),
            name: "Workspace".into(),
            slug: "ws".into(),
            provider: "provider".into(),
        }];
        app.manage(DesktopState::new(DesktopContext {
            repo_root: camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
            config,
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        let read = crate::multica::commands::get_remote_issue_board(
            tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
                .build()
                .unwrap()
                .as_ref()
                .clone(),
            app.state(),
            app.state(),
            None,
            None,
        );
        let server = reply_after_request(listener, "401 Unauthorized", "{}", || {
            *sync.binding().unwrap() += 1;
        });
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(read, server)
        })
        .await
        .unwrap();
        assert!(
            !shared.lock().unwrap().auth_invalidated,
            "old board must not invalidate replacement PAT"
        );
    }

    #[tokio::test]
    async fn multica_auth_scope_old_renewal_cannot_suspend_or_reschedule_new_login() {
        use tauri::Manager;
        for status in ["401 Unauthorized", "200 OK", "500 Server Error"] {
            let app = tauri::test::mock_app();
            app.manage(super::WorkspaceSync::default());
            let shared = crate::multica::shared_state();
            app.manage(shared.clone());
            let sync = app.state::<super::WorkspaceSync>();
            let (listener, client) = loopback_client().await;
            let renewal = super::run_pat_renewal(app.handle(), &client, 0);
            let server = reply_after_request(listener, status, r#"{"renewed":false}"#, || {
                *sync.binding().unwrap() += 1;
            });
            tokio::join!(renewal, server);
            let guard = shared.lock().unwrap();
            assert!(
                !guard.auth_invalidated,
                "stale renewal must not invalidate new login"
            );
            assert_eq!(
                guard.pat_renew_not_before, None,
                "stale renewal must not move new deadline"
            );
        }
    }

    #[tokio::test]
    async fn multica_membership_response_applies_only_to_its_own_connection() {
        use super::{WorkspaceSync, sync_workspace_memberships};
        let sync = WorkspaceSync::default();
        let app = tauri::test::mock_app();
        for disconnect in [false, true] {
            let (listener, client) = loopback_client().await;
            let session = *sync.binding().unwrap();
            let mut applied = Vec::new();
            let mirror =
                sync_workspace_memberships(app.handle(), &client, &sync, session, |rows| {
                    applied.extend(rows.into_iter().map(|row| row.id));
                    true
                });
            let server = reply_after_request(
                listener,
                "200 OK",
                r#"[{"id":"ws","name":"Workspace"}]"#,
                || {
                    if disconnect {
                        *sync.binding().unwrap() += 1;
                    }
                },
            );
            let (ok, _) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(mirror, server)
            })
            .await
            .unwrap();
            assert_eq!(ok, !disconnect);
            if disconnect {
                assert!(applied.is_empty());
            } else {
                assert_eq!(applied, ["ws"]);
            }
        }
    }

    #[tokio::test]
    async fn multica_late_register_cannot_restore_runtime_cache_after_disconnect() {
        use super::{MulticaError, WorkspaceSync, register_workspace};
        let (listener, client) = loopback_client().await;
        let sync = WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        let session = *sync.binding().unwrap();
        let ws = super::RemoteWorkspaceRef {
            id: "ws".into(),
            name: "Workspace".into(),
            slug: "ws".into(),
            provider: "provider".into(),
        };
        let register = register_workspace(&client, &ws, "daemon", &shared, false, &sync, session);
        let server = reply_after_request(
            listener,
            "200 OK",
            r#"{"runtimes":[{"id":"old-runtime"}]}"#,
            || {
                *sync.binding().unwrap() += 1; // disconnect while register is pending
            },
        );
        let (result, _) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(register, server)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(MulticaError::ConnectCancelled)));
        assert!(shared.lock().unwrap().runtime_id("ws").is_none());
    }

    /// M5-cx 契约：心跳间隔 3s 与 multica 侧心跳优化对齐（拉取式通道下操作等待 avg ~1.5s /
    /// max 3s 的前提）。漂移会直接改变网页端操作的感知延迟，先红。
    #[test]
    fn heartbeat_interval_is_multica_aligned_3s() {
        assert_eq!(MULTICA_HEARTBEAT_INTERVAL_SECS, 3);
    }

    /// M5-dg 契约：续期轮询周期必须严格小于 server 续期阈值 7d（剩余 ≤7d 才实际顺延）。
    /// ≥7d 时每次轮询都落在 no-op 窗口外，PAT 将在 90d 后自然过期（本次修复的根因）。
    #[test]
    fn pat_renew_interval_stays_under_server_threshold() {
        assert!(
            PAT_RENEW_INTERVAL_SECS < 7 * 24 * 3600,
            "renew poll must fire inside the server's 7-day renewal window"
        );
        // 同时不应过于激进：分钟级轮询纯属浪费（每周期一次 no-op HTTP 已是最小负载）。
        assert!(PAT_RENEW_INTERVAL_SECS >= 24 * 3600);
    }

    #[test]
    fn active_terminal_flags_failed_and_cancelled() {
        // 在飞 active run：remote failed/cancelled -> 作废本地（接入方案 C5）。
        assert!(is_active_terminal("failed"));
        assert!(is_active_terminal("cancelled"));
        // 非终态/已成功 -> 不作废。
        assert!(!is_active_terminal("running"));
        assert!(!is_active_terminal("queued"));
        assert!(!is_active_terminal("dispatched"));
        assert!(!is_active_terminal("completed"));
    }

    #[test]
    fn orphan_terminal_flags_only_cancelled_not_failed() {
        // 崩溃残留 orphan：仅 cancelled 作废。failed 不作废--retryable 由 re-claim 续跑（断点续跑）。
        assert!(is_orphan_terminal("cancelled"));
        assert!(!is_orphan_terminal("failed"));
        assert!(!is_orphan_terminal("running"));
        assert!(!is_orphan_terminal("queued"));
    }

    #[test]
    fn readiness_diff_signal_fires_only_on_non_empty_changes() {
        // 非空 diff → 发刷新信号（页面重取 pending，拿到最新 is_ready）。
        let fired: HeartbeatAck = serde_json::from_str(
            r#"{"status":"ok","pending_readiness_changes":[{"task_id":"t-1","is_ready":true}]}"#,
        )
        .unwrap();
        assert!(ack_signals_readiness_change(&fired));

        // 空 diff（显式 []）→ 不发事件（无变化时空刷新没有意义）。
        let empty: HeartbeatAck =
            serde_json::from_str(r#"{"status":"ok","pending_readiness_changes":[]}"#).unwrap();
        assert!(!ack_signals_readiness_change(&empty));

        // 字段缺失（旧 server / 无就绪字段的任务）→ 不发事件（版本解耦：行为与现状一致）。
        let legacy: HeartbeatAck = serde_json::from_str(r#"{"status":"ok"}"#).unwrap();
        assert!(!ack_signals_readiness_change(&legacy));
    }
}
