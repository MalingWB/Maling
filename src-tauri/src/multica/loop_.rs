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
//!   每 tick 先镜像调度到期则成员 diff，再自愈注册（已连接但 runtime_ids 缺失的已绑定 workspace ->
//!   重注册，根因修复 Bug 1），再对 `(workspace_id, runtime_id)` 发心跳（runtime 行失效 404 ->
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
    *schedule = WorkspaceSyncSchedule::default();
    schedule.begin_if_due(&sync, Instant::now());
    let ok = sync_workspace_memberships(app, &client, &sync, session, |rows| {
        apply_workspace_memberships(app, rows)
    })
    .await;
    schedule.finished(Instant::now(), ok);
    if sync.current_binding(session).is_err() || is_auth_invalidated(app) {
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
pub fn start_multica_loop<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        run_startup_registration(&app).await;
        run_heartbeat_loop(app).await;
    });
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
    reconcile_startup_orphans(app, &client).await;
}

/// 常驻心跳循环（3s）：PAT 续期 + 成员镜像 + 自愈注册 + 心跳 + 取消检测。
///
/// 与 multica 建立连接后即持续维持在线（不再仅任务执行期间）。每 tick 顺序：
/// 0. PAT 续期（M5-dg）：到点调 `POST /api/tokens/current/renew`；401 → 置 `auth_invalidated`
///    并**跳过本 tick 全部 server 调用**（失效态下心跳/自愈只会刷 401，等重连清除）；
/// 0.5 成员资格镜像：到点 diff server 成员列表与本地绑定（30 分钟周期 / 失败 5 分钟退避；
///    首 tick 立即执行一次，覆盖「停机期间在 multica 网页加入/退出」的启动对齐）；
/// 1. 自愈注册：已连接但 runtime_ids 缺失的已绑定 workspace -> 重注册（根因修复 Bug 1）；
/// 2. 心跳：遍历 `(workspace_id, runtime_id)`，runtime 行失效 404 -> 清缓存触发自愈重注册；
/// 3. 取消检测：在飞 active_run 的 remote 若已 terminal（failed/cancelled/404）-> 作废本地 run（C5）。
async fn run_heartbeat_loop<R: Runtime>(app: AppHandle<R>) {
    let sync = app.state::<WorkspaceSync>();
    loop {
        // tick 耗时埋点：量化退化网络下单 tick 耗时，观测是否威胁常驻心跳的 runtime 在线判定（S2 验证依据）。
        let tick_start = Instant::now();
        let session = sync.binding().ok().map(|g| *g);
        if let (Some(session), Some(client)) = (session, build_client(&app)) {
            // ⓪ PAT 续期 + 失效门控（M5-dg）：90d 滚动顺延；401 观察转重登录态并停摆 server 调用。
            let stage = Instant::now();
            run_pat_renewal(&app, &client, session).await;
            trace_stage("pat_renew", stage);

            if !is_auth_invalidated(&app) {
                // ⓪.5 成员资格镜像：到期则 diff server 成员列表与本地绑定（强镜像，自动增删）。
                //     失效门控内执行——PAT 失效时 list_workspaces 只会刷 401。
                let stage = Instant::now();
                // Connect reserves this permit *before* publishing its PAT. A half-open
                // bootstrap owns both mirroring and registration; the tick never queues behind it.
                if let Ok(mut schedule) = sync.flight.try_lock() {
                    if sync.current_binding(session).is_ok() && schedule.begin_if_due(&sync, stage)
                    {
                        let ok =
                            sync_workspace_memberships(&app, &client, &sync, session, |rows| {
                                apply_workspace_memberships(&app, rows)
                            })
                            .await;
                        schedule.finished(Instant::now(), ok);
                    }
                    trace_stage("workspace_sync", stage);
                    let stage = Instant::now();
                    self_heal_registration(&app, &client, &sync, session).await;
                    trace_stage("self_heal", stage);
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

            // ②.5 rerun 血缘退场排空（#4）：读路径（get_remote_issue_board）观察到的血缘在此持久化
            //     （读命令不写回，data-loading §5——维护写归心跳生命周期）。空集零开销（锁内
            //     判空即返回）；命中本地终态历史即真删除并广播，源行不再随后继离场回现。
            //     纯本地维护，不受失效门控影响。
            let stage = Instant::now();
            crate::multica::bridge::drain_observed_rerun_retirements(&app);
            trace_stage("rerun_retire", stage);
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

fn apply_workspace_memberships<R: Runtime>(
    app: &AppHandle<R>,
    server: Vec<crate::multica::client::WorkspaceInfo>,
) -> bool {
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return false;
    };
    let Ok(context) = desktop.context() else {
        return false;
    };
    let Ok(mut settings) = context.app().load_settings() else {
        return false;
    };
    let current = settings
        .desktop_multica_workspaces
        .get_or_insert_with(Vec::new);

    // 已退出：先收集 id 再清理（retain 后无法回溯）。
    let server_ids: std::collections::HashSet<&str> =
        server.iter().map(|w| w.id.as_str()).collect();
    let removed: Vec<String> = current
        .iter()
        .filter(|w| !server_ids.contains(w.id.as_str()))
        .map(|w| w.id.clone())
        .collect();
    current.retain(|w| server_ids.contains(w.id.as_str()));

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
    let changed = added > 0 || renamed > 0 || !removed.is_empty();
    if !changed {
        return true;
    }

    let total = current.len();
    // active 指针维护：指向被清理项 → 回退首个保留项；无指针且已有绑定 → 设首个（对齐旧 add 语义）。
    // 这是 `current`（settings 可变借用）的最后使用点——此后落盘/镜像 config 以整体借用访问 settings。
    let active_dangling = settings
        .desktop_multica_active_workspace_id
        .as_deref()
        .is_some_and(|active| !current.iter().any(|w| w.id == active));
    if active_dangling || settings.desktop_multica_active_workspace_id.is_none() {
        settings.desktop_multica_active_workspace_id = current.first().map(|w| w.id.clone());
    }

    if let Err(error) = context.app().save_settings(&settings) {
        tracing::warn!(%error, "multica workspace sync: save settings failed (will retry)");
        return false;
    }
    if let Err(error) = desktop.update_settings_config(&settings) {
        tracing::warn!(%error, "multica workspace sync: apply runtime config failed");
        return false;
    }
    // 清理项 runtime_id 缓存：防心跳对已退出 workspace 持续 404 自愈循环（误删自愈）。
    if let Some(shared) = app.try_state::<SharedMulticaState>() {
        if let Ok(mut guard) = shared.lock() {
            for id in &removed {
                guard.clear_runtime_id(id);
            }
        }
    }

    tracing::info!(
        added,
        renamed,
        removed = removed.len(),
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
                    if let Ok(mut guard) = shared.lock() {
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
        .map(|mut g| g.mark_auth_invalidated())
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
    if is_auth_invalidated(app) {
        return;
    }
    let Some((workspaces, daemon_id, shared)) = resolve_self_heal_inputs(app) else {
        return;
    };
    for workspace in &workspaces {
        // 仅注册缺失 runtime_id 的 workspace（已注册的不重复 register，避免无谓 HTTP）。
        let already = shared
            .lock()
            .map(|g| g.runtime_id(&workspace.id).is_some())
            .unwrap_or(false);
        if already {
            continue;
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
            spawn_invalidate(app, &remote).await;
            // 本地 run 已作废（remote terminal / 404）-> 通知前端刷新 sidebar。
            emit_remote_tasks_updated(app);
        }
    }
}

/// 启动 reconcile：崩溃残留的 task_conversations 条目，remote cancelled/404 -> 作废本地 Paused run。
async fn reconcile_startup_orphans<R: Runtime>(app: &AppHandle<R>, client: &MulticaClient) {
    for remote in orphan_remote_ids(app) {
        let invalidate = match client.get_task_status(&remote).await {
            Ok(status) => is_orphan_terminal(&status),
            Err(MulticaError::TaskNotFound) => true,
            Err(_) => false,
        };
        if invalidate {
            spawn_invalidate(app, &remote).await;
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
fn orphan_remote_ids<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    app.try_state::<DesktopState>()
        .and_then(|desktop| desktop.context().ok())
        .and_then(|context| context.app().load_state().ok())
        .and_then(|state| state.remote_task_conversations)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}

/// 异步包装：sync 作废本地 run 经 spawn_blocking 执行（不阻塞 async runtime）。
async fn spawn_invalidate<R: Runtime>(app: &AppHandle<R>, remote: &str) {
    // 执行记录终态：remote 已被取消/删除 → 先落 error 行（立即入缓冲），排空放后台。
    // 本函数在 3s 心跳 tick 上被 await，不能为了最多 5s 的排空阻塞取消检测循环。
    let owned = active_run_for(app, remote);
    if let Some(run) = &owned {
        crate::multica::transcript::report_error(
            run.transcript_delivery,
            app,
            &run.local_project_id,
            &run.local_task_id,
            &run.local_run_id,
            "remote task cancelled or not found; local run invalidated",
        );
    }
    let teardown = app.clone();
    let remote = remote.to_owned();
    let _ =
        tauri::async_runtime::spawn_blocking(move || invalidate_remote_task(&teardown, &remote))
            .await;
    if let Some(run) = owned {
        // Stop the local attempt before closing transcript admission; an asynchronous journal
        // boundary arriving later is reconciled on the same owning reporter/baseline.
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::multica::transcript::finish_run(
                run.transcript_delivery,
                &handle,
                &run.local_project_id,
                &run.local_task_id,
                &run.local_run_id,
                crate::multica::transcript::DRAIN_TIMEOUT,
            )
            .await;
        });
    }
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
fn invalidate_remote_task<R: Runtime>(app: &AppHandle<R>, remote: &str) {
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
    let active = shared.lock().ok().and_then(|g| g.active_run(remote));
    let Some((workspace_path, local_task_id, local_run_id)) = active
        .and_then(|run| {
            let home_state = home_app.load_state().ok()?;
            let (wp, _) = workspace_entry_for_project(&home_state, &run.local_project_id)?;
            Some((wp, run.local_task_id, run.local_run_id))
        })
        .or_else(|| {
            let state = home_app.load_state().ok()?;
            let conv = state.remote_task_conversations.as_ref()?.get(remote)?;
            let wp = conv.work_dir.clone()?;
            Some((wp, conv.local_task_id.clone(), conv.local_run_id.clone()))
        })
    else {
        return;
    };

    tracing::info!(task = %remote, "multica cancel-detection: invalidating local run");
    let workspace_app =
        home_app.with_repo_root(Utf8PathBuf::from(workspace_path), context.config.clone());
    teardown_active_run(
        &workspace_app,
        &shared,
        &home_app,
        remote,
        &local_task_id,
        &local_run_id,
    );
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
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let (stream, _) =
            tokio::time::timeout(std::time::Duration::from_secs(8), listener.accept())
                .await
                .expect("loopback server did not receive request")
                .unwrap();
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
        before_reply();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
        (line, request_body)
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

    #[tokio::test]
    async fn selected_board_scopes_pending_and_batch_and_only_publishes_complete_reads() {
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
        }));
        let read = |id: Option<&str>| {
            crate::multica::commands::get_remote_issue_board(
                app.handle().clone(),
                app.state(),
                app.state(),
                id.map(str::to_owned),
            )
        };
        let board = read(None).await.unwrap();
        assert_eq!(board.workspaces.len(), 2);
        assert!(
            board.boards_by_workspace.is_empty(),
            "missing runtime cannot establish an empty pending queue"
        );
        {
            let shared = app.state::<super::SharedMulticaState>();
            let mut guard = shared.lock().unwrap();
            guard.set_runtime_id("ws-a", "runtime-a");
            guard.set_runtime_id("ws-b", "runtime-b");
        }
        let unknown =
            tokio::time::timeout(std::time::Duration::from_secs(1), read(Some("unbound")))
                .await
                .expect("explicit unbound ID must not wait for any runtime")
                .unwrap();
        assert_eq!(unknown.workspaces.len(), 2);
        assert!(unknown.boards_by_workspace.is_empty());

        let server = async {
            let (pending, _) = capture_request(
                &listener,
                "200 OK",
                r#"[{"id":"b-issue-task","issue_id":"b-issue"},{"id":"b-direct"}]"#,
                || {},
            )
            .await;
            assert!(pending.starts_with("GET /api/daemon/runtimes/runtime-b/tasks/pending "));
            let (batch, body) = capture_request(&listener, "200 OK", "[]", || {}).await;
            assert!(batch.starts_with("POST /api/daemon/tasks/batch-status "));
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({"task_ids": ["b-issue-task"]})
            );
        };
        let (board, _) = tokio::join!(read(Some("ws-b")), server);
        let boards = board.unwrap().boards_by_workspace;
        assert_eq!(boards.len(), 1);
        assert_eq!(boards["ws-b"].direct_tasks[0].id, "b-direct");
        assert!(
            boards["ws-b"].issues.is_empty(),
            "valid batch omission is authoritative"
        );

        let (empty, request) = tokio::join!(
            read(None),
            capture_request(&listener, "200 OK", "[]", || {})
        );
        assert!(
            request
                .0
                .starts_with("GET /api/daemon/runtimes/runtime-a/tasks/pending ")
        );
        let boards = empty.unwrap().boards_by_workspace;
        assert!(
            boards["ws-a"].sync_complete
                && boards["ws-a"].issues.is_empty()
                && boards["ws-a"].direct_tasks.is_empty()
        );
        let partial_batch = async {
            capture_request(
                &listener,
                "200 OK",
                r#"[{"id":"b-issue-task","issue_id":"b-issue"}]"#,
                || {},
            )
            .await;
            capture_request(&listener, "206 Partial Content", "[]", || {}).await;
        };
        let (partial, _) = tokio::join!(read(Some("ws-b")), partial_batch);
        assert!(
            partial.unwrap().boards_by_workspace.is_empty(),
            "partial batch cannot publish a board"
        );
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
        }));
        let read = crate::multica::commands::get_remote_issue_board(
            app.handle().clone(),
            app.state(),
            app.state(),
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
