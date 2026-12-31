//! multica 运行期内存状态（开发设计 2.2.6 / 2.5）。
//!
//! **不进 `DesktopState`**：由 loop_/bridge 共享 `Arc<Mutex<MulticaRuntimeState>>`
//! （作为独立 tauri managed state，非 DesktopState 的 Mutex 池字段）。
//! `runtime_ids` 为缓存（register 幂等取回，丢失下次启动重建），M2 仅内存持有；

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use tokio_util::sync::CancellationToken;

/// 每个 remote 最多一组并发中的节点 pin 和一个终态处理者，均随回调退出而失效。
#[derive(Default)]
struct RunHandlers {
    pins: Weak<NodePins>,
    terminal: Weak<ActiveRemoteRun>,
    delivery: Option<DeliveryJoin>,
}

// RunCompleted may precede the worker's final reports or follow submission.
// A managed terminal event must leave the binding live until both sides finish.
struct DeliveryJoin {
    binding: Arc<super::task::Binding>,
    waiting: Waiting,
}

#[derive(PartialEq)]
enum Waiting {
    Both,
    Worker,
    Bridge,
}

impl RunHandlers {
    fn terminal_started(&self, run: &ActiveRemoteRun) -> bool {
        self.terminal
            .upgrade()
            .is_some_and(|owner| owner.same_generation(run))
            || self.delivery.as_ref().is_some_and(|join| {
                join.waiting == Waiting::Worker
                    && join
                        .binding
                        .run
                        .get()
                        .is_some_and(|owner| owner.same_generation(run))
            })
    }

    fn pending_pins(&self, run: &ActiveRemoteRun) -> Option<Arc<NodePins>> {
        self.pins
            .upgrade()
            .filter(|pins| pins.run.same_generation(run))
    }
}

/// 同代并发节点共享完成信号。最后一个持有者退出（包括取消）时唤醒终态处理者。
pub(super) struct NodePins {
    pub(super) run: ActiveRemoteRun,
    finished: CancellationToken,
}

impl Drop for NodePins {
    fn drop(&mut self) {
        self.finished.cancel();
    }
}

/// One local registration, even when the server reuses its runtime ID. The
/// opaque ID is a stale-read guard for IPC, not a credential or permission.
pub(super) struct RuntimeRegistration {
    pub runtime_id: String,
    pub registration_id: String,
    /// A1 能力协商结果：注册响应 `enabled_capabilities`（服务端已知键 ∩ 本机声明键）；
    /// 字段缺失/为空表示服务端未启用对应能力。
    pub(crate) enabled_capabilities: Vec<String>,
}

impl RuntimeRegistration {
    /// 本 runtime 是否已被服务端启用指定能力（如
    /// [`crate::multica::client::RUNTIME_TASK_DELIVERY_V1`]）。
    pub(crate) fn has_capability(&self, capability: &str) -> bool {
        self.enabled_capabilities
            .iter()
            .any(|enabled| enabled == capability)
    }
}

/// 运行期内存状态容器。
#[derive(Default)]
pub struct MulticaRuntimeState {
    pub(crate) board_access: super::board::BoardAccess,
    pub(super) auto: super::task::auto::Schedule,
    /// A fresh allocation per successful registration, even for the same server ID.
    pub(super) runtime_ids: HashMap<String, Arc<RuntimeRegistration>>,
    /// remote_task_id → 本地 task/run 映射（claim/start 后填充；bridge 归属用）。
    pub active_runs: HashMap<String, ActiveRemoteRun>,
    handlers: HashMap<String, RunHandlers>,
    /// PAT 已失效（401 过期/吊销，M5-dg）：任一 server 路径观察到 [`crate::multica::error::MulticaError::TokenInvalid`]
    /// 即置位。置位后心跳循环跳过全部 server 调用（只会刷 401），看板命令早退重登录态；
    /// `connect_multica`（新 PAT 落盘）/ `disconnect_multica` 清除。**瞬态内存**：重启后由
    /// 启动 verify_pat / 首轮 renew 重新观察（server 事实不变，观察可重放）。
    pub auth_invalidated: bool,
    /// PAT 续期调度（M5-dg）：下次允许发起 renew 的时刻；None = 立即（进程启动首 tick 探测
    /// 一次，兼作启动期 401 检测）。成功（含 no-op）+3d；非 401 失败短周期重试。
    pub pat_renew_not_before: Option<std::time::Instant>,
    /// Runtimes this process has already asked the server to recover orphan tasks for. The
    /// first registration of a runtime in this process makes that call (2026-12-26 reference).
    pub(super) recovered_runtimes: std::collections::HashSet<String>,
}

/// 单个在飞 remote task 的本地映射。
///
/// `local_task_id`/`local_run_id` 为 display id（与 `RuntimeLifecycleEvent` 发出的 task_id/run_id
/// 同形，bridge 据此反向归属：本地 lifecycle 事件 → remote task）。
#[derive(Debug, Clone)]
pub struct ActiveRemoteRun {
    /// Launch admission for out-of-band cancellation/settlement, never persisted.
    pub transcript_delivery: gold_band::app::observability::TranscriptDelivery,
    /// 该任务所属 multica workspace。
    pub workspace_id: String,
    /// 该任务执行时选定的本地工作区 project_id（绑定模型下沉到任务级：工作区不再绑本地
    /// 目录，每次执行由 composer 下拉选定，start 时随 input.project_id 写入）。
    /// running 行本地深链 + cancel 解析 workspace path 用。
    pub local_project_id: String,
    /// 本地 task display id（事件归属键 = `RunCompleted.task_id`）。
    pub local_task_id: String,
    /// 本地 run display id（事件归属键 = `RunCompleted.run_id`，配 task_id 唯一定位）。
    pub local_run_id: String,
    pub issue_id: Option<String>,
    /// 行标签（claim 时的 thread_name，Issue 3C「最近完成」快照用，避免终态读盘）。
    pub title: Option<String>,
    pub started_at: String,
    /// issue 类型快照（claim 响应的 `issue_kind`，story dev/test 拆分）。终态历史
    /// `RemoteCompletedTask.issue_kind` 的写入源——running 行与终态行的类型徽标都由它供给。
    /// `is_ready` 不快照：领取后无「就绪」语义。
    pub issue_kind: Option<String>,
}

impl ActiveRemoteRun {
    fn same_generation(&self, snapshot: &Self) -> bool {
        self.started_at == snapshot.started_at && self.same_execution(snapshot)
    }

    pub(super) fn same_execution(&self, snapshot: &Self) -> bool {
        !self.workspace_id.trim().is_empty()
            && self.workspace_id == snapshot.workspace_id
            && self.matches_local_locator(
                &snapshot.local_project_id,
                &snapshot.local_task_id,
                &snapshot.local_run_id,
            )
            && crate::multica::vm::normalized_issue_ref(self.issue_id.as_deref())
                == crate::multica::vm::normalized_issue_ref(snapshot.issue_id.as_deref())
    }

    pub(super) fn matches_local_locator(&self, project: &str, task: &str, run: &str) -> bool {
        !project.trim().is_empty()
            && !task.trim().is_empty()
            && !run.trim().is_empty()
            && self.local_project_id == project
            && self.local_task_id == task
            && self.local_run_id == run
    }
}

/// 共享句柄：loop 创建（managed），bridge（M4）取同一份。
pub type SharedMulticaState = Arc<Mutex<MulticaRuntimeState>>;

/// 构造共享运行期状态（main.rs setup 经 `.manage()` 注入）。
pub fn shared_state() -> SharedMulticaState {
    Arc::new(Mutex::new(MulticaRuntimeState::default()))
}

impl MulticaRuntimeState {
    pub(crate) fn is_automatic(&self, remote: &str) -> bool {
        self.auto.contains(remote)
    }

    /// 共享态锁的统一获取策略（#9）：中毒 = 某临界区内 panic 过——不二次 panic
    /// （订阅器回调在 runtime 热路径，`expect` 会把整个应用炸掉），不折叠
    /// `NetworkFailed`（非网络域，前端文案误导），也不静默 `.ok()`（无观测）。
    /// 统一降级为「状态不可用」：读路径跳过（warn 在此记录），命令路径由调用方映射
    /// `multica.runtime-offline`（既有可重试码）。热路径周期调用（心跳/读命令）保持
    /// 既有 `if let Ok` 静默跳过即可，不经本函数（避免逐 tick 刷 warn）。
    pub fn lock_degraded(shared: &SharedMulticaState) -> Option<std::sync::MutexGuard<'_, Self>> {
        match shared.lock() {
            Ok(guard) => Some(guard),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "multica runtime state lock poisoned (state unavailable, degrading)"
                );
                None
            }
        }
    }
}

/// 进行中 connect 的取消槽（M5-ay：连接弹窗「取消连接」）。
///
/// [`connect_multica`](crate::commands::connect_multica) 注册当前浏览器登录的
/// `CancellationToken`，[`cancel_multica_connect`](crate::commands::cancel_multica_connect)
/// 触发之；命令结束（任意路径）凭 [`Self::register`] 返回的登记 id 经 [`Self::clear_if_same`]
/// 只清理自己的登记——迟到的清理不误删下一次连接（`CancellationToken` 无相等语义，以单调
/// 登记id 认领）。UI 上连接弹窗互斥（单飞行），注册时若仍有旧 token（异常残留）先取消之。
/// 独立于 [`MulticaRuntimeState`]：这是连接生命周期的一次性槽，不是任务运行态。
#[derive(Default)]
pub struct MulticaConnectCancel(Mutex<MulticaConnectCancelSlot>);

/// 槽内状态：单调递增登记 id + 当前 token（id 凭据 =「clear 时只清自己的」判据）。
#[derive(Default)]
struct MulticaConnectCancelSlot {
    next_id: u64,
    current: Option<(u64, tokio_util::sync::CancellationToken)>,
}

impl MulticaConnectCancel {
    /// 注册本次连接的取消 token，返回登记 id（结束时凭 id 清理）；槽内仍有旧 token
    /// （异常残留）时先取消再覆盖。
    pub fn register(&self, token: &tokio_util::sync::CancellationToken) -> u64 {
        let mut guard = self.0.lock().expect("multica connect cancel slot poisoned");
        guard.next_id += 1;
        let id = guard.next_id;
        if let Some((_, stale)) = guard.current.replace((id, token.clone())) {
            stale.cancel();
        }
        id
    }

    /// 取消当前进行中的连接（若有）；无进行中连接时为幂等 no-op。
    pub fn cancel_current(&self) {
        if let Some((_, token)) = self
            .0
            .lock()
            .expect("multica connect cancel slot poisoned")
            .current
            .as_ref()
        {
            token.cancel();
        }
    }

    /// 命令结束时清理：仅当槽内仍是自己的登记（防迟到清理误删下一次连接的注册）。
    pub fn clear_if_same(&self, id: u64) {
        let mut guard = self.0.lock().expect("multica connect cancel slot poisoned");
        if guard.current.as_ref().map(|(cur, _)| *cur) == Some(id) {
            guard.current = None;
        }
    }
}

/// Distinguish an unknown/ambiguous event source from a verified absence of active runs.
#[derive(Debug)]
pub(super) struct UnresolvedRunSource;

impl MulticaRuntimeState {
    /// 置 PAT 失效标志，返回是否**首次**置位（true = 本次观察才失效，调用方据此只记一次
    /// warn + 发一次前端刷新事件；重复观察静默幂等）。
    pub fn mark_auth_invalidated(&mut self) -> bool {
        let newly = !self.auth_invalidated;
        self.auth_invalidated = true;
        newly
    }

    /// 清除失效态并重置续期调度（connect 新 PAT 落盘 / disconnect / 服务器变更作废时调用）。
    ///
    /// 续期调度回 None：下个心跳 tick 立即 renew 一次（no-op 即 200，兼作新凭据的活性确认）。
    pub fn reset_auth_state(&mut self) {
        self.auth_invalidated = false;
        self.pat_renew_not_before = None;
    }

    /// 写入 workspace → runtime_id 映射（register 成功后调用）。未协商能力（空向量）。
    pub fn set_runtime_id(&mut self, workspace_id: &str, runtime_id: &str) {
        self.set_runtime_id_with_capabilities(workspace_id, runtime_id, Vec::new());
    }

    /// 写入 workspace → runtime_id 映射并保存服务端启用的能力集（A1 能力协商结果）。
    pub fn set_runtime_id_with_capabilities(
        &mut self,
        workspace_id: &str,
        runtime_id: &str,
        enabled_capabilities: Vec<String>,
    ) {
        self.runtime_ids.insert(
            workspace_id.to_string(),
            Arc::new(RuntimeRegistration {
                runtime_id: runtime_id.to_owned(),
                registration_id: uuid::Uuid::new_v4().to_string(),
                enabled_capabilities,
            }),
        );
    }

    /// 取某 workspace 的 runtime_id。
    pub fn runtime_id(&self, workspace_id: &str) -> Option<&str> {
        self.runtime_ids
            .get(workspace_id)
            .map(|r| r.runtime_id.as_str())
    }

    /// 清空 runtime_id 注册缓存（断开连接时调用）。
    ///
    /// 仅清 register 缓存——重连后 loop 全量/增量 register 会重建。**保留** `active_runs`
    /// （真实在飞本地 run 的 remote 映射；断开后 bridge 上报因无 PAT 失败但不影响本地 run，重连同账号仍有效）。
    pub fn clear_runtime_ids(&mut self) {
        self.runtime_ids.clear();
    }

    /// 清单个 workspace 的 runtime_id 缓存（心跳 404 runtime_not_found 时调用）。
    ///
    /// runtime 行已被服务端删除/失效时，旧 runtime_id 心跳永久 404；清掉后下个 tick
    /// `self_heal_registration` 会重注册取回新 runtime_id（自愈，开发设计 4.1）。
    pub fn clear_runtime_id(&mut self, workspace_id: &str) {
        self.runtime_ids.remove(workspace_id);
    }

    /// 所有已注册 `(workspace_id, runtime_id)` 对（常驻心跳遍历用--需 workspace_id 才能在
    /// 心跳 404 时按 workspace 清缓存触发自愈重注册）。
    pub fn runtime_id_pairs(&self) -> Vec<(String, String)> {
        self.runtime_ids
            .iter()
            .map(|(ws, registration)| (ws.clone(), registration.runtime_id.clone()))
            .collect()
    }

    pub(super) fn register_delivery(
        &mut self,
        remote: &str,
        run: ActiveRemoteRun,
        binding: &Arc<super::task::Binding>,
    ) -> bool {
        if self.active_runs.contains_key(remote)
            || !matches!(
                self.find_active_run_by_local(
                    &run.local_project_id,
                    &run.local_task_id,
                    &run.local_run_id
                ),
                Ok(None)
            )
            || binding.run.set(run.clone()).is_err()
        {
            return false;
        }
        self.active_runs.insert(remote.to_owned(), run);
        self.handlers.entry(remote.to_owned()).or_default().delivery = Some(DeliveryJoin {
            binding: Arc::clone(binding),
            waiting: Waiting::Both,
        });
        true
    }

    pub(super) fn delivery_binding(
        &self,
        remote: &str,
        run: &ActiveRemoteRun,
    ) -> Option<&Arc<super::task::Binding>> {
        let binding = &self.handlers.get(remote)?.delivery.as_ref()?.binding;
        binding.run.get()?.same_generation(run).then_some(binding)
    }

    pub(super) fn finish_worker(
        &mut self,
        remote: &str,
        binding: &Arc<super::task::Binding>,
        completed: bool,
    ) -> bool {
        let Some(run) = self.active_runs.get(remote) else {
            return false;
        };
        let Some(join) = self
            .handlers
            .get_mut(remote)
            .and_then(|h| h.delivery.as_mut())
        else {
            return false;
        };
        if !Arc::ptr_eq(binding, &join.binding)
            || !binding
                .run
                .get()
                .is_some_and(|owner| owner.same_generation(run))
        {
            return false;
        }
        if completed && join.waiting != Waiting::Worker {
            join.waiting = Waiting::Bridge;
            return false;
        }
        self.drop_active_run(remote).is_some()
    }

    pub(super) fn finish_bridge_without_history(
        &mut self,
        remote: &str,
        run: &ActiveRemoteRun,
    ) -> bool {
        self.finish_bridge(remote, run).is_some() && !self.active_runs.contains_key(remote)
    }

    /// Consume the bridge side once. Failure history needs the canonical run even
    /// when the worker still owns its final transcript drain and failure write.
    pub(super) fn finish_bridge(
        &mut self,
        remote: &str,
        run: &ActiveRemoteRun,
    ) -> Option<ActiveRemoteRun> {
        if !self.current_run(remote, run) {
            return None;
        }
        if let Some(join) = self
            .handlers
            .get_mut(remote)
            .and_then(|h| h.delivery.as_mut())
            && join
                .binding
                .run
                .get()
                .is_some_and(|owner| owner.same_generation(run))
        {
            match join.waiting {
                Waiting::Worker => return None,
                Waiting::Both => {
                    join.waiting = Waiting::Worker;
                    return self.active_runs.get(remote).cloned();
                }
                Waiting::Bridge => {}
            }
        }
        self.drop_active_run(remote)
    }

    #[cfg(test)]
    pub fn register_active_run(&mut self, remote_task_id: &str, run: ActiveRemoteRun) {
        self.active_runs.insert(remote_task_id.to_string(), run);
    }

    /// 移除 remote task 映射（终态/取消后调用），返回被移除项供副作用使用。
    pub fn drop_active_run(&mut self, remote_task_id: &str) -> Option<ActiveRemoteRun> {
        self.auto.finished(remote_task_id);
        self.handlers.remove(remote_task_id);
        self.active_runs.remove(remote_task_id)
    }

    fn open_handlers(&mut self, remote: &str, run: &ActiveRemoteRun) -> Option<&mut RunHandlers> {
        if !self.current_run(remote, run) {
            return None;
        }
        let handlers = self.handlers.entry(remote.to_owned()).or_default();
        (!handlers.terminal_started(run)).then_some(handlers)
    }

    /// 与终态准入互斥；终态开始后，迟到节点不能覆盖最终会话。
    pub(super) fn begin_node_pin(
        &mut self,
        remote: &str,
        run: ActiveRemoteRun,
    ) -> Option<Arc<NodePins>> {
        let handlers = self.open_handlers(remote, &run)?;
        if let Some(pins) = handlers.pending_pins(&run) {
            return Some(pins);
        }
        let pins = Arc::new(NodePins {
            run,
            finished: CancellationToken::new(),
        });
        handlers.pins = Arc::downgrade(&pins);
        Some(pins)
    }

    /// 验证和取得本代终态处理权在同一个临界区。旧处理者退出不影响继任者。
    pub(super) fn begin_terminal(
        &mut self,
        remote: &str,
        run: ActiveRemoteRun,
    ) -> Option<Arc<ActiveRemoteRun>> {
        let handlers = self.open_handlers(remote, &run)?;
        let handler = Arc::new(run);
        handlers.terminal = Arc::downgrade(&handler);
        Some(handler)
    }

    /// 只返回信号，不延长节点 pin 本身的生命周期。
    pub(super) fn pending_pin_completion(
        &self,
        remote: &str,
        run: &ActiveRemoteRun,
    ) -> Option<CancellationToken> {
        self.handlers
            .get(remote)?
            .pending_pins(run)
            .map(|pins| pins.finished.clone())
    }

    /// 事件的 project/task/run 须唯一对应一条在飞映射；display ID 可能在不同项目重用。
    pub(super) fn find_active_run_by_local(
        &self,
        local_project_id: &str,
        local_task_id: &str,
        local_run_id: &str,
    ) -> Result<Option<(&String, &ActiveRemoteRun)>, UnresolvedRunSource> {
        if [local_project_id, local_task_id, local_run_id]
            .iter()
            .any(|id| id.trim().is_empty())
        {
            return Err(UnresolvedRunSource);
        }
        let mut matches = self.active_runs.iter().filter(|(_, run)| {
            run.matches_local_locator(local_project_id, local_task_id, local_run_id)
        });
        let first = matches.next();
        if matches.next().is_some() {
            Err(UnresolvedRunSource)
        } else {
            Ok(first)
        }
    }

    /// 当前映射必须仍为唯一来源，且执行身份和代次均未改变。
    pub(super) fn current_run(&self, remote: &str, snapshot: &ActiveRemoteRun) -> bool {
        self.find_active_run_by_local(
            &snapshot.local_project_id,
            &snapshot.local_task_id,
            &snapshot.local_run_id,
        )
        .is_ok_and(|found| {
            found.is_some_and(|(id, live)| id == remote && live.same_generation(snapshot))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_degraded_returns_none_on_poison_instead_of_panicking() {
        // #9 统一锁策略的接口层固化：中毒锁不得二次 panic（订阅器回调在 runtime 热路径，
        // expect 会把整个应用炸掉），统一降级 None（调用方按「状态不可用」走读路径跳过 /
        // 命令路径 runtime-offline）。未中毒正常取锁。
        let shared = shared_state();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = shared.lock().unwrap();
            panic!("poison the multica runtime state lock");
        }));
        assert!(
            MulticaRuntimeState::lock_degraded(&shared).is_none(),
            "中毒 → 降级 None，不 panic"
        );

        let fresh = shared_state();
        assert!(MulticaRuntimeState::lock_degraded(&fresh).is_some());
    }

    fn sample_run(local: &str) -> ActiveRemoteRun {
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: "ws-1".into(),
            local_project_id: format!("proj-{local}"),
            local_task_id: format!("task-{local}"),
            local_run_id: format!("run-{local}"),
            issue_id: Some(format!("issue-{local}")),
            title: Some(format!("title-{local}")),
            started_at: "2026-08-05T00:00:00".into(),
            issue_kind: Some("dev".into()),
        }
    }

    #[test]
    fn set_runtime_id_is_overwritable_and_queryable() {
        let mut state = MulticaRuntimeState::default();
        assert!(state.runtime_id("ws-1").is_none());
        state.set_runtime_id("ws-1", "rt-a");
        assert_eq!(state.runtime_id("ws-1"), Some("rt-a"));
        // 幂等重注册覆盖为同值（server 稳定分配）。
        state.set_runtime_id("ws-1", "rt-a");
        assert_eq!(state.runtime_id_pairs(), [("ws-1".into(), "rt-a".into())]);
    }

    #[test]
    fn set_runtime_id_with_capabilities_saves_enabled_capabilities() {
        use crate::multica::client::RUNTIME_TASK_DELIVERY_V1;

        let mut state = MulticaRuntimeState::default();
        state.set_runtime_id_with_capabilities(
            "ws-1",
            "rt-a",
            vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
        );
        let registration = state.runtime_ids.get("ws-1").expect("registration saved");
        assert_eq!(
            registration.enabled_capabilities,
            vec![RUNTIME_TASK_DELIVERY_V1.to_string()]
        );
        assert!(registration.has_capability(RUNTIME_TASK_DELIVERY_V1));
        assert!(!registration.has_capability("unknown-capability"));

        // 旧入口保持签名不变：未协商能力（空向量，能力不生效）。
        state.set_runtime_id("ws-2", "rt-b");
        let legacy = state
            .runtime_ids
            .get("ws-2")
            .expect("legacy registration saved");
        assert!(legacy.enabled_capabilities.is_empty());
        assert!(!legacy.has_capability(RUNTIME_TASK_DELIVERY_V1));
    }

    #[test]
    fn clear_runtime_ids_empties_cache_but_keeps_active_runs() {
        // 断开连接：清 register 缓存，但保留在飞本地 run 的 remote 映射。
        let mut state = MulticaRuntimeState::default();
        state.set_runtime_id("ws-1", "rt-a");
        state.set_runtime_id("ws-2", "rt-b");
        state.register_active_run("remote-1", sample_run("1"));

        state.clear_runtime_ids();

        assert!(state.runtime_id_pairs().is_empty());
        assert!(state.runtime_id("ws-1").is_none());
        // active_runs 保留（断开不改在飞本地 run 的归属映射）。
        assert!(state.active_runs.get("remote-1").is_some());
    }

    #[test]
    fn runtime_id_pairs_carries_workspace_for_self_heal() {
        // 心跳遍历需 workspace_id：runtime 行失效 404 时才能按 workspace 清缓存，下 tick 自愈重注册。
        let mut state = MulticaRuntimeState::default();
        state.set_runtime_id("ws-1", "rt-a");
        state.set_runtime_id("ws-2", "rt-b");
        let mut pairs = state.runtime_id_pairs();
        pairs.sort();
        assert_eq!(
            pairs,
            vec![
                ("ws-1".into(), "rt-a".into()),
                ("ws-2".into(), "rt-b".into()),
            ]
        );
    }

    #[test]
    fn clear_runtime_id_singular_drops_one_keeps_rest() {
        // 心跳 404 runtime_not_found：仅清失效那个 workspace 的缓存，其余保留。
        let mut state = MulticaRuntimeState::default();
        state.set_runtime_id("ws-1", "rt-a");
        state.set_runtime_id("ws-2", "rt-b");

        state.clear_runtime_id("ws-1");

        assert!(state.runtime_id("ws-1").is_none(), "失效 workspace 应清掉");
        assert_eq!(
            state.runtime_id("ws-2"),
            Some("rt-b"),
            "其余 workspace 不受影响"
        );
        // 再清不存在的 -> 无副作用。
        state.clear_runtime_id("ws-x");
        assert_eq!(state.runtime_id("ws-2"), Some("rt-b"));
    }

    #[test]
    fn find_active_run_by_local_matches_and_misses() {
        let mut state = MulticaRuntimeState::default();
        state.register_active_run("remote-9", sample_run("9"));
        let found = state
            .find_active_run_by_local("proj-9", "task-9", "run-9")
            .unwrap();
        assert_eq!(found.map(|(id, _)| id.as_str()), Some("remote-9"));
        for (task, run) in [("task-9", "run-other"), ("task-x", "run-x")] {
            assert!(matches!(
                state.find_active_run_by_local("proj-9", task, run),
                Ok(None)
            ));
        }
    }

    #[test]
    fn another_project_event_with_same_task_and_run_does_not_target_active_remote() {
        let mut state = MulticaRuntimeState::default();
        state.register_active_run("remote-A", sample_run("A"));
        // A regular event in project B reuses the display IDs of A's in-flight task.
        assert!(matches!(
            state.find_active_run_by_local("proj-B", "task-A", "run-A"),
            Ok(None)
        ));
        assert!(!state.current_run(
            "remote-A",
            &ActiveRemoteRun {
                local_project_id: "proj-B".into(),
                local_run_id: "run-A".into(),
                ..sample_run("A")
            }
        ));
        assert!(state.current_run("remote-A", &sample_run("A")));
        let mut second = sample_run("A");
        second.local_project_id = "proj-B".into();
        state.register_active_run("remote-B", second);
        assert_eq!(
            state
                .find_active_run_by_local("proj-B", "task-A", "run-A")
                .unwrap()
                .map(|(id, _)| id.as_str()),
            Some("remote-B")
        );
    }

    #[test]
    fn active_run_with_missing_or_ambiguous_project_locator_is_not_an_event_target() {
        let mut state = MulticaRuntimeState::default();
        let mut run = sample_run("A");
        run.local_project_id.clear();
        state.register_active_run("missing-project", run);
        assert!(
            state
                .find_active_run_by_local("", "task-A", "run-A")
                .is_err()
        );
        for remote in ["remote-A", "remote-duplicate"] {
            state.register_active_run(remote, sample_run("A"));
        }
        assert!(
            state
                .find_active_run_by_local("proj-A", "task-A", "run-A")
                .is_err()
        );
        assert!(!state.current_run("remote-A", &sample_run("A")));
    }

    #[test]
    fn terminal_handler_is_scoped_to_the_live_generation_and_released_on_cancellation() {
        let mut state = MulticaRuntimeState::default();
        let first = sample_run("1");
        state.register_active_run("remote", first.clone());
        let old = state.begin_terminal("remote", first.clone()).unwrap();
        let mut next = first.clone();
        next.started_at.push('Z');
        state.register_active_run("remote", next.clone());
        let current = state.begin_terminal("remote", next.clone()).unwrap();
        drop(old);
        assert!(state.begin_terminal("remote", first).is_none());
        assert!(state.begin_terminal("remote", next.clone()).is_none());
        drop(current);
        assert!(state.begin_terminal("remote", next).is_some());
        state.drop_active_run("remote");
        assert!(state.handlers.is_empty());
    }

    #[test]
    fn terminal_closes_node_admission_and_waits_only_for_its_own_generation() {
        let mut state = MulticaRuntimeState::default();
        let first = sample_run("1");
        state.register_active_run("remote", first.clone());
        let a = state.begin_node_pin("remote", first.clone()).unwrap();
        let b = state.begin_node_pin("remote", first.clone()).unwrap();
        let terminal = state.begin_terminal("remote", first.clone()).unwrap();
        let finished = state.pending_pin_completion("remote", &terminal).unwrap();
        assert!(state.begin_node_pin("remote", first.clone()).is_none());
        drop(a);
        assert!(!finished.is_cancelled());

        let mut next = first.clone();
        next.started_at.push('Z');
        state.register_active_run("remote", next.clone());
        assert!(state.pending_pin_completion("remote", &next).is_none());
        let current = state.begin_node_pin("remote", next.clone()).unwrap();
        let current_finished = state.pending_pin_completion("remote", &next).unwrap();
        drop(b);
        drop(terminal);
        assert!(finished.is_cancelled());
        assert!(!current_finished.is_cancelled());
        assert!(state.begin_node_pin("remote", first).is_none());
        drop(current);
        assert!(current_finished.is_cancelled());
        assert!(state.pending_pin_completion("remote", &next).is_none());
    }

    #[test]
    fn drop_active_run_returns_and_removes() {
        let mut state = MulticaRuntimeState::default();
        state.register_active_run("remote-9", sample_run("9"));
        let dropped = state.drop_active_run("remote-9");
        assert!(dropped.is_some());
        assert_eq!(dropped.unwrap().local_task_id, "task-9");
        // 已移除 → 再 drop 返回 None。
        assert!(state.drop_active_run("remote-9").is_none());
        assert!(state.active_runs.is_empty());
    }

    #[test]
    fn mark_auth_invalidated_fires_only_on_first_observation() {
        // 首次观察 → true（调用方记 warn + 发刷新事件）；后续重复观察（心跳/看板/续期多路径
        // 都会撞同一 401）→ false，静默幂等，不刷屏。
        let mut state = MulticaRuntimeState::default();
        assert!(!state.auth_invalidated, "默认未失效");
        assert!(state.mark_auth_invalidated(), "首次置位返回 true");
        assert!(state.auth_invalidated);
        assert!(!state.mark_auth_invalidated(), "重复置位返回 false");
        assert!(state.auth_invalidated);
    }

    #[test]
    fn reset_auth_state_clears_flag_and_renews_immediately() {
        // connect/disconnect 清除失效态：标志复位 + 续期调度回 None（下 tick 立即探测，
        // 兼作新凭据活性确认）。
        let mut state = MulticaRuntimeState::default();
        state.mark_auth_invalidated();
        state.pat_renew_not_before =
            Some(std::time::Instant::now() + std::time::Duration::from_secs(3600));

        state.reset_auth_state();

        assert!(!state.auth_invalidated);
        assert!(state.pat_renew_not_before.is_none());
    }

    // ---- M5-ay：connect 取消槽（连接弹窗「取消连接」）----

    #[test]
    fn connect_cancel_cancel_current_cancels_registered_token_idempotently() {
        let slot = MulticaConnectCancel::default();
        let token = tokio_util::sync::CancellationToken::new();
        slot.register(&token);

        // 无 token 时 no-op；注册后 cancel_current 触发之（幂等：重复取消无副作用）。
        MulticaConnectCancel::default().cancel_current();
        assert!(!token.is_cancelled());
        slot.cancel_current();
        slot.cancel_current();
        assert!(token.is_cancelled());
    }

    #[test]
    fn connect_cancel_clear_if_same_does_not_remove_next_registration() {
        let slot = MulticaConnectCancel::default();
        let first = tokio_util::sync::CancellationToken::new();
        let first_id = slot.register(&first);

        // 第一连接结束：清掉自己的登记 → 后续 cancel 不影响任何人。
        slot.clear_if_same(first_id);
        slot.cancel_current();
        assert!(!first.is_cancelled());

        // 第二连接注册后，第一连接凭旧 id 的迟到清理已是 no-op，不误删第二连接的登记。
        let second = tokio_util::sync::CancellationToken::new();
        slot.register(&second);
        slot.clear_if_same(first_id);
        slot.cancel_current();
        assert!(second.is_cancelled());
    }

    #[test]
    fn connect_cancel_register_replaces_and_cancels_stale_token() {
        // 异常残留（前次连接未正常收尾）：新注册先取消旧 token，杜绝孤儿登录等待。
        let slot = MulticaConnectCancel::default();
        let stale = tokio_util::sync::CancellationToken::new();
        let fresh = tokio_util::sync::CancellationToken::new();
        slot.register(&stale);
        slot.register(&fresh);

        assert!(stale.is_cancelled(), "被顶替的旧 token 应立即取消");
        assert!(!fresh.is_cancelled(), "新 token 不受影响");
        slot.cancel_current();
        assert!(fresh.is_cancelled());
    }
}
