//! Multica 生命周期桥只负责会话 pin、执行记录收尾和技术失败上报。
//! 受管 Run 的 bridge 与 worker 都收尾后才释放映射。本地成功不等于远端接受交付，不写成功历史或删除会话。
//! 暂停、干预和单个 ACP 回合结束都不是 Run 终态。

use std::sync::Arc;

use gold_band::app::RuntimeLifecycleEvent;
use gold_band::app::observability::TranscriptDelivery;
use gold_band::config::{RemoteCompletedTask, RemoteTranscriptOrigin, StateConfig};
use gold_band::domain::RunOutcome;
use gold_band::runtime::WorkerRefState;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tracing::warn;

use crate::multica::client::MulticaClient;
use crate::multica::config::{get_pat, multica_base_url, multica_settings};
use crate::multica::state::{ActiveRemoteRun, MulticaRuntimeState, SharedMulticaState};
use crate::multica::transcript;
use crate::remote::{REMOTE_SOURCE_SETTINGS_UPDATED_EVENT, REMOTE_TASKS_UPDATED_EVENT};
use crate::state::{DesktopContext, DesktopState};

/// 通知前端远程任务状态已变更（事件常量定义在通用层 `remote` 模块，前端 sidebar 监听 →
/// 触发当前 workspace 的看板与执行摘要独立刷新）。
///
/// 语义 = **任务生命周期**（任务启动、结束、取消、取消检测作废）。由 bridge 终态上报与
/// loop 取消检测 emit。连接态/工作空间绑定变更走 [`emit_remote_source_settings_updated`]。
///
/// 载荷为空——前端按「全量 re-fetch sidebar」处理（照搬 `emit_agent_registry_updated` 的 unit 载荷模式，
/// 避免在事件里组装部分 VM）。
pub(crate) fn emit_remote_tasks_updated<R: Runtime>(app_handle: &AppHandle<R>) {
    let _ = app_handle.emit(REMOTE_TASKS_UPDATED_EVENT, ());
}

/// 通知前端远程来源设置/连接态已变更（任务列表 + 设置页 re-fetch；连接/断开/保存配置/工作空间绑定 CRUD）。
///
/// 语义 = **配置层变更**（非任务生命周期）。connect/disconnect/save/workspace CRUD 统一 emit；
/// 任务列表（`connected` 与已绑定工作空间均受影响）与设置页都订阅 → 任一处改动两端同步 re-fetch，
/// 杜绝「绑定发生在任务列表弹窗、设置页显示旧数据」之类的跨视图不一致。
pub(crate) fn emit_remote_source_settings_updated<R: Runtime>(app_handle: &AppHandle<R>) {
    let _ = app_handle.emit(REMOTE_SOURCE_SETTINGS_UPDATED_EVENT, ());
}

/// 从 `WorkerRefState` 提取 ACP session_id + work_dir（断点续跑依据）。
///
/// `continue_ref.acpSessionId` 为 session_id，`continue_ref.cwd` 为 work_dir；缺失/空 → None。
fn extract_session(state: &WorkerRefState) -> Option<(String, String)> {
    let cont = state.continue_ref.as_ref()?;
    let session_id = cont.get("acpSessionId")?.as_str()?.to_string();
    if session_id.is_empty() {
        return None;
    }
    let work_dir = cont
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Some((session_id, work_dir))
}

/// 从 `attempt_dir/worker-ref.json` 读 session_id + work_dir（磁盘薄封装）。
fn read_worker_ref_session(attempt_dir: &str) -> Option<(String, String)> {
    let path = std::path::Path::new(attempt_dir).join("worker-ref.json");
    let data = std::fs::read(&path).ok()?;
    let state: WorkerRefState = serde_json::from_slice(&data).ok()?;
    extract_session(&state)
}

// ── 订阅器 ────────────────────────────────────────────────────────────────────

/// 构造 multica lifecycle 订阅器（注册于 `register_lifecycle_subscribers`）。
/// 订阅器回调只按 project/task/run 捕获唯一来源；磁盘和网络操作在回调之外执行。
pub fn create_multica_subscriber(
    app_handle: AppHandle,
) -> Arc<dyn Fn(TranscriptDelivery, RuntimeLifecycleEvent) + Send + Sync> {
    Arc::new(move |delivery, event| {
        if let Some(work) = dispatch_lifecycle(&app_handle, delivery, event) {
            tauri::async_runtime::spawn(work);
        }
    })
}

fn dispatch_lifecycle<R: Runtime>(
    app: &AppHandle<R>,
    delivery: TranscriptDelivery,
    event: RuntimeLifecycleEvent,
) -> Option<impl std::future::Future<Output = ()> + Send + 'static + use<R>> {
    use RuntimeLifecycleEvent::{NodeCompleted, RunCompleted};
    let (project, task, run_id) = match &event {
        NodeCompleted {
            project_id,
            task_id,
            run_id,
            ..
        }
        | RunCompleted {
            project_id,
            task_id,
            run_id,
            ..
        } => (project_id, task_id, run_id),
        _ => return None,
    };
    let shared = shared_multica_state(app)?;
    let (source, mut run) = {
        let guard = MulticaRuntimeState::lock_degraded(&shared)?;
        let (remote, run) = guard
            .find_active_run_by_local(project, task, run_id)
            .ok()??;
        let source = EventSource {
            remote: remote.clone(),
            binding: guard.delivery_binding(remote, run).cloned(),
        };
        (source, run.clone())
    };
    // Event admission may restrict, never expand, the launch's transcript scope.
    if delivery == TranscriptDelivery::LocalOnly {
        run.transcript_delivery = delivery;
    }
    let app = app.clone();
    Some(async move {
        match event {
            NodeCompleted { attempt_dir, .. } => {
                let Some(pins) = MulticaRuntimeState::lock_degraded(&shared)
                    .and_then(|mut state| state.begin_node_pin(&source.remote, run))
                else {
                    return;
                };
                let changed =
                    pin_attempt_session(&app, &shared, &source, &pins.run, &attempt_dir).await;
                drop(pins);
                if changed {
                    emit_remote_tasks_updated(&app);
                }
            }
            RunCompleted {
                node_label,
                outcome,
                attempt_dir,
                ..
            } => {
                let Some(run) = MulticaRuntimeState::lock_degraded(&shared)
                    .and_then(|mut state| state.begin_terminal(&source.remote, run))
                else {
                    return;
                };
                handle_run_completed(
                    &app,
                    &shared,
                    &source,
                    &run,
                    outcome,
                    &node_label,
                    attempt_dir.as_deref(),
                )
                .await;
            }
            _ => unreachable!(),
        }
    })
}

#[cfg(test)]
pub(crate) async fn deliver_test_event<R: Runtime>(
    app: &AppHandle<R>,
    event: RuntimeLifecycleEvent,
    before_execute: impl FnOnce(),
) {
    let work = dispatch_lifecycle(app, Default::default(), event);
    before_execute();
    if let Some(work) = work {
        work.await;
    }
}

/// Only claim writes the checkpoint. A worker may be in a worktree, and a late node
/// may refer to an already migrated parent; a pin can only update its session ID.
fn pin_checkpoint(
    state: &mut StateConfig,
    remote: &str,
    run: &ActiveRemoteRun,
    origin: Option<&RemoteTranscriptOrigin>,
    session_id: &str,
) -> bool {
    let Some(checkpoint) = state
        .remote_task_conversations
        .as_mut()
        .and_then(|m| m.get_mut(remote))
    else {
        return false;
    };
    if checkpoint.local_task_id != run.local_task_id
        || checkpoint.local_run_id != run.local_run_id
        || checkpoint.session_id.as_deref() == Some(session_id)
        || checkpoint.owner.as_ref().is_some_and(|owner| {
            Some(&owner.origin) != origin
                || owner.workspace_id != run.workspace_id
                || owner.project_id != run.local_project_id
                || run.issue_id != owner.issue_id
        })
    {
        return false;
    }
    checkpoint.session_id = Some(session_id.to_owned());
    true
}

// Capture transport ownership with the event. Losing a binding after dispatch
// must never turn a Gateway-owned task into a desktop HTTP request.
struct EventSource {
    remote: String,
    binding: Option<Arc<super::task::Binding>>,
}

impl EventSource {
    fn current<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        shared: &SharedMulticaState,
        run: &ActiveRemoteRun,
    ) -> bool {
        let current = MulticaRuntimeState::lock_degraded(shared).is_some_and(|state| {
            state.current_run(&self.remote, run)
                && match (&self.binding, state.delivery_binding(&self.remote, run)) {
                    (None, None) => true,
                    (Some(expected), Some(actual)) => Arc::ptr_eq(expected, actual),
                    _ => false,
                }
        });
        current
            && self
                .binding
                .as_ref()
                .is_none_or(|binding| binding.active(app, shared))
    }

    fn desktop_client(&self, context: &DesktopContext) -> Option<MulticaClient> {
        if self.binding.is_some() {
            return None;
        }
        multica_client(context)
    }
}

/// Returns whether the current execution's checkpoint changed.
async fn pin_attempt_session<R: Runtime>(
    app: &AppHandle<R>,
    shared: &SharedMulticaState,
    source: &EventSource,
    run: &ActiveRemoteRun,
    attempt_dir: &str,
) -> bool {
    let remote = source.remote.as_str();
    let current = || source.current(app, shared, run);
    if !current() {
        return false;
    }
    let Some((session_id, work_dir)) = read_worker_ref_session(attempt_dir) else {
        return false;
    };
    let Some(context) = desktop_context(app) else {
        return false;
    };
    let origin = crate::multica::transcript::origin(&context.config);
    // Revalidate the captured generation inside the checkpoint transaction.
    match context.app().with_state(|state| {
        let changed = current() && pin_checkpoint(state, remote, run, origin.as_ref(), &session_id);
        (changed, changed)
    }) {
        Ok(false) => return false,
        Ok(true) => {}
        Err(e) => {
            warn!(%e, "multica pin: state rmw failed");
            return false;
        }
    }
    let work_dir = (!work_dir.is_empty()).then_some(work_dir.as_str());
    if let Some(client) = source.desktop_client(&context)
        && let Some(Err(e)) = client
            .pin_task_session(remote, &session_id, work_dir, current)
            .await
    {
        warn!(task = %remote, %e, "multica pin_task_session failed");
    }
    true
}

fn failure_reason(outcome: RunOutcome) -> Option<&'static str> {
    match outcome {
        RunOutcome::Success => None,
        RunOutcome::Failure => Some("agent_error"),
        // Cancellation pauses a run; Killed denotes an actual process timeout.
        RunOutcome::Killed => Some("timeout"),
    }
}

async fn handle_run_completed<R: Runtime>(
    app: &AppHandle<R>,
    shared: &SharedMulticaState,
    source: &EventSource,
    run: &ActiveRemoteRun,
    outcome: RunOutcome,
    node_label: &str,
    attempt_dir: Option<&str>,
) {
    let remote = source.remote.as_str();
    let reason = failure_reason(outcome);
    let (project, task, local_run) = (&run.local_project_id, &run.local_task_id, &run.local_run_id);
    // Preserve the final usage boundary even when a node event has not been processed.
    if let Some(dir) = attempt_dir {
        transcript::accumulate_usage(run.transcript_delivery, app, project, task, local_run, dir);
    }
    if reason.is_some() {
        transcript::report_error(
            run.transcript_delivery,
            app,
            project,
            task,
            local_run,
            node_label,
        );
    }
    transcript::finish_run(
        run.transcript_delivery,
        app,
        project,
        task,
        local_run,
        transcript::DRAIN_TIMEOUT,
    )
    .await;

    let Some(reason) = reason else {
        // A checkpoint can be committed before its HTTP retry completes. Terminal
        // admission blocks new nodes, so only already-running, bounded pins remain.
        let pending = MulticaRuntimeState::lock_degraded(shared)
            .and_then(|state| state.pending_pin_completion(remote, run));
        if let Some(finished) = pending {
            finished.cancelled().await;
        }
        // If the final node was not scheduled, pin it here. The checkpoint deduplicates
        // the successful node-first path without mistaking a write for an HTTP ack.
        if let Some(dir) = attempt_dir {
            pin_attempt_session(app, shared, source, run, dir).await;
        }
        // Local success only ends the live run. The server alone can accept a delivery.
        if MulticaRuntimeState::lock_degraded(shared)
            .is_some_and(|mut runtime| runtime.finish_bridge_without_history(remote, run))
        {
            emit_remote_tasks_updated(app);
        }
        return;
    };
    let current = || source.current(app, shared, run);
    if let Some(context) = desktop_context(app) {
        // Both transcript drain and HTTP backoff can outlive the captured claim.
        if let Some(client) = source.desktop_client(&context)
            && let Some(Err(e)) = client.fail_task(remote, node_label, reason, current).await
        {
            warn!(task = %remote, %e, "multica fail_task failed");
        }
        if current() {
            finalize_failure(app, &context, shared, remote, run);
            return;
        }
    }
    // The account may be busy or replaced. Skip history and finish only the
    // original bridge side; the worker still checks its own authority.
    if let Some(expected) = &source.binding
        && MulticaRuntimeState::lock_degraded(shared).is_some_and(|mut state| {
            state
                .delivery_binding(remote, run)
                .is_some_and(|binding| Arc::ptr_eq(expected, binding))
                && state.finish_bridge_without_history(remote, run)
        })
    {
        emit_remote_tasks_updated(app);
    }
}

const FAILED: &str = "failed";

fn finalize_failure<R: Runtime>(
    app: &AppHandle<R>,
    context: &DesktopContext,
    shared: &SharedMulticaState,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
) {
    let mut consumed = None;
    if let Err(e) = context.app().with_state(|state| {
        let changed = finalize_terminal_state(
            state,
            shared,
            remote_task_id,
            run,
            FAILED,
            app.try_state::<crate::multica::transcript::TranscriptRegistry>()
                .as_deref(),
        );
        consumed = Some(changed);
        (changed, ())
    }) {
        // A broken history file must not leave a terminal run occupying the live slot.
        if consumed.is_none()
            && let Some(mut runtime) = MulticaRuntimeState::lock_degraded(shared)
        {
            consumed = Some(runtime.finish_bridge(remote_task_id, run).is_some());
        }
        warn!(%e, "multica finalize: state rmw failed");
    }
    if consumed == Some(true) {
        emit_remote_tasks_updated(app);
    }
}

pub(super) fn finalize_terminal_state(
    state: &mut StateConfig,
    shared: &SharedMulticaState,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    status: &str,
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) -> bool {
    // Stay inside the history transaction but release the runtime lock before registry cleanup.
    let Some(resolved_run) = MulticaRuntimeState::lock_degraded(shared).and_then(|mut runtime| {
        if status == FAILED {
            runtime.finish_bridge(remote_task_id, run)
        } else {
            take_terminal_run(&mut runtime, remote_task_id, run)
        }
    }) else {
        return false;
    };
    if let Some(convs) = state.remote_task_conversations.as_mut() {
        convs.remove(remote_task_id);
    }
    record_completed_task(
        state,
        completed_task_from_run(
            remote_task_id,
            &resolved_run,
            status,
            chrono::Utc::now().to_rfc3339(),
        ),
        registry,
    );
    true
}

/// A late event must not remove a replacement or consume its checkpoint/history.
fn take_terminal_run(
    runtime: &mut MulticaRuntimeState,
    remote: &str,
    run: &ActiveRemoteRun,
) -> Option<ActiveRemoteRun> {
    if !runtime.current_run(remote, run) {
        return None;
    }
    runtime.drop_active_run(remote)
}

/// 由在飞 run 快照构造终态历史条目（纯函数：不碰 AppHandle/StateConfig，便于单测固化字段来源）。
///
/// `kind`（中立词汇，翻译自 wire `issue_kind`）必须**取自 `run`**（claim 响应落盘的类型快照）——
/// multica C1 验收：终态行的类型徽标不丢。编译器只强制该字段被赋值、不强制取值来源，
/// 故用单测锁住「来源是 run 而非空值」。
/// `title` 为空/纯空白时回退为 remote_task_id（行标签缺失的兜底，与 claim 时的 thread_name 语义一致）。
fn completed_task_from_run(
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    status: &str,
    completed_at: String,
) -> RemoteCompletedTask {
    RemoteCompletedTask {
        remote_task_id: remote_task_id.to_string(),
        local_task_id: run.local_task_id.clone(),
        local_run_id: run.local_run_id.clone(),
        workspace_id: run.workspace_id.clone(),
        local_project_id: run.local_project_id.clone(),
        issue_ref: run.issue_id.clone(),
        // 类型快照自 ActiveRemoteRun（claim 响应落盘的值）→ 终态行类型徽标不丢（multica C1）。
        kind: run.issue_kind.clone(),
        status: status.to_string(),
        title: run
            .title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| remote_task_id.to_string()),
        completed_at,
    }
}

/// 「最近完成」历史容量上限（最新在前，超出截断）。
pub(super) const MAX_MULTICA_COMPLETED_HISTORY: usize = 50;

/// 把终态任务快照写入「最近完成」历史（去重 by remote_task_id，最新在前，截断至上限）。
///
/// 每次终态 finalize 调用一次；同 remote_task_id 重复终态（理论上不应发生）时覆盖为最新而非重复堆积。
pub(super) fn record_completed_task(
    state: &mut StateConfig,
    entry: RemoteCompletedTask,
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) {
    if let Some(index) = state
        .remote_completed_tasks
        .iter()
        .position(|row| row.remote_task_id == entry.remote_task_id)
    {
        let old = state.remote_completed_tasks.remove(index);
        if old.local_project_id != entry.local_project_id
            || old.local_task_id != entry.local_task_id
            || old.local_run_id != entry.local_run_id
        {
            forget_completed_watermark(state, &old, registry);
        }
    }
    let list = &mut state.remote_completed_tasks;
    list.insert(0, entry);
    if list.len() > MAX_MULTICA_COMPLETED_HISTORY {
        let removed = list.split_off(MAX_MULTICA_COMPLETED_HISTORY);
        for row in removed {
            forget_completed_watermark(state, &row, registry);
        }
    }
}

fn forget_completed_watermark(
    state: &mut StateConfig,
    row: &RemoteCompletedTask,
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) {
    if let Some(map) = state.remote_transcript_continuity.as_mut() {
        if map.get(&row.remote_task_id).is_some_and(|seed| {
            seed.owner.as_ref().is_none_or(|owner| {
                owner.project_id == row.local_project_id
                    && owner.task_id == row.local_task_id
                    && owner.run_id == row.local_run_id
            })
        }) {
            map.remove(&row.remote_task_id);
        }
    }
    if let Some(registry) = registry {
        registry.forget_completed(row);
    }
}

/// 仅移出当前 workspace 的直接任务历史，清理所删执行的追问水位，不影响续跑记录。
pub(crate) fn remove_completed_task_entry(
    state: &mut StateConfig,
    workspace_id: &str,
    remote_task_id: &str,
    (project, task, run): (&str, &str, &str),
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) -> bool {
    if [project, task, run].iter().any(|id| id.trim().is_empty()) {
        return false;
    }
    let removed: Vec<_> = state
        .remote_completed_tasks
        .extract_if(.., |row| {
            row.workspace_id == workspace_id
                && row.remote_task_id == remote_task_id
                && row.local_project_id == project
                && row.local_task_id == task
                && row.local_run_id == run
                && row
                    .issue_ref
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
        })
        .collect();
    let changed = !removed.is_empty();
    for row in removed {
        forget_completed_watermark(state, &row, registry);
    }
    changed
}

// ── 配置/状态访问 helper ────────────────────────────────────────────────────────

pub(crate) fn desktop_context<R: Runtime>(app: &AppHandle<R>) -> Option<DesktopContext> {
    Some(app.try_state::<DesktopState>()?.context().ok()?)
}

pub(crate) fn shared_multica_state<R: Runtime>(app: &AppHandle<R>) -> Option<SharedMulticaState> {
    Some(app.try_state::<SharedMulticaState>()?.inner().clone())
}

pub(crate) fn multica_client(context: &DesktopContext) -> Option<MulticaClient> {
    if !multica_settings(&context.config).connected {
        return None;
    }
    let base_url = multica_base_url(&context.config).unwrap_or_default();
    let pat = get_pat(&context.config).unwrap_or_default();
    MulticaClient::new(base_url, Some(pat)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::domain::SessionMode;
    use serde_json::json;

    fn worker_ref(session_id: Option<&str>, cwd: Option<&str>) -> WorkerRefState {
        let continue_ref = match (session_id, cwd) {
            (Some(s), Some(w)) => Some(json!({ "acpSessionId": s, "cwd": w })),
            (Some(s), None) => Some(json!({ "acpSessionId": s })),
            _ => None,
        };
        WorkerRefState {
            version: "1".into(),
            provider: "claude-acp".into(),
            mode: SessionMode::Continue,
            supports_open_session: true,
            supports_continue_session: true,
            continue_ref,
            open_command: None,
        }
    }

    #[test]
    fn extract_session_reads_acp_session_and_cwd() {
        let (sid, wd) = extract_session(&worker_ref(Some("sess-9"), Some("/repo"))).unwrap();
        assert_eq!(sid, "sess-9");
        assert_eq!(wd, "/repo");
    }

    #[test]
    fn extract_session_missing_cwd_yields_empty_workdir() {
        // cwd 缺失 → session 仍取到，work_dir 空（pin 上报时 work_dir=None）。
        let (sid, wd) = extract_session(&worker_ref(Some("sess-9"), None)).unwrap();
        assert_eq!(sid, "sess-9");
        assert_eq!(wd, "");
    }

    #[test]
    fn extract_session_none_when_session_missing_or_empty() {
        assert!(extract_session(&worker_ref(None, None)).is_none());
        assert!(extract_session(&worker_ref(Some(""), Some("/repo"))).is_none());
    }

    #[test]
    fn only_technical_failures_have_a_remote_failure_reason() {
        assert_eq!(failure_reason(RunOutcome::Success), None);
        assert_eq!(failure_reason(RunOutcome::Failure), Some("agent_error"));
        assert_eq!(failure_reason(RunOutcome::Killed), Some("timeout"));
    }

    fn completed(remote: &str, completed_at: &str) -> RemoteCompletedTask {
        RemoteCompletedTask {
            remote_task_id: remote.into(),
            local_task_id: format!("task-{remote}"),
            local_run_id: format!("run-{remote}"),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            issue_ref: None,
            kind: Some("dev".into()),
            status: "completed".into(),
            title: format!("title-{remote}"),
            completed_at: completed_at.into(),
        }
    }

    #[test]
    fn record_completed_task_prepends_newest_and_dedups() {
        // 终态按发生顺序写入 → 最新在前（前端「最近完成」分区直接渲染顺序即时间倒序）。
        let mut state = StateConfig::default();
        record_completed_task(&mut state, completed("rt-1", "2026-08-06T01:00:00Z"), None);
        record_completed_task(&mut state, completed("rt-2", "2026-08-06T02:00:00Z"), None);
        let ids: Vec<&str> = state
            .remote_completed_tasks
            .iter()
            .map(|c| c.remote_task_id.as_str())
            .collect();
        assert_eq!(ids, vec!["rt-2", "rt-1"]);

        // 同 remote_task_id 重复终态 → 覆盖为最新（去重，不堆积）。
        record_completed_task(&mut state, completed("rt-1", "2026-08-06T03:00:00Z"), None);
        let ids: Vec<&str> = state
            .remote_completed_tasks
            .iter()
            .map(|c| c.remote_task_id.as_str())
            .collect();
        assert_eq!(ids, vec!["rt-1", "rt-2"], "rt-1 应前移并去重");
        assert_eq!(
            state.remote_completed_tasks[0].completed_at,
            "2026-08-06T03:00:00Z"
        );
    }

    fn active_run(title: Option<&str>, issue_kind: Option<&str>) -> ActiveRemoteRun {
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            local_task_id: "local-task-1".into(),
            local_run_id: "local-run-1".into(),
            issue_id: Some("issue-1".into()),
            title: title.map(str::to_string),
            started_at: "2026-09-10T00:00:00Z".into(),
            issue_kind: issue_kind.map(str::to_string),
        }
    }

    #[test]
    fn session_pin_preserves_retry_owner_and_root_without_recreating_parent() {
        let run = active_run(None, None);
        let mut state: StateConfig = serde_json::from_value(serde_json::json!({
            "remoteTaskConversations": {"parent": {
                "localTaskId": run.local_task_id, "localRunId": run.local_run_id, "workDir": "/repo",
                "owner": {"origin": {"server": "https://example.invalid", "account": "a"},
                    "workspaceId": run.workspace_id, "projectId": run.local_project_id, "issueId": run.issue_id,
                    "runtimeId": "rid", "agentId": "agent", "taskUuid": "task", "runUuid": "run"}
            }}
        })).unwrap();
        let mut expected = state.remote_task_conversations.as_ref().unwrap()["parent"].clone();
        let origin = &expected.owner.as_ref().unwrap().origin;
        assert!(pin_checkpoint(
            &mut state,
            "parent",
            &run,
            Some(origin),
            "session"
        ));
        expected.session_id = Some("session".into());
        let map = state.remote_task_conversations.as_mut().unwrap();
        assert_eq!(map.remove("parent").unwrap(), expected);
        assert!(!pin_checkpoint(
            &mut state,
            "parent",
            &run,
            Some(origin),
            "late"
        ));
        assert!(state.remote_task_conversations.unwrap().is_empty());
    }

    #[test]
    fn explicit_removal_only_affects_matching_direct_task_in_its_workspace() {
        let row = |ws: &str, issue: Option<&str>, task_id: &str| {
            let mut row = completed(task_id, "2026-09-20T01:00:00Z");
            row.workspace_id = ws.into();
            row.issue_ref = issue.map(str::to_owned);
            row
        };
        let keep = vec![
            row("ws-A", Some("issue-1"), "rt-1"),
            row("ws-B", None, "rt-1"),
            row("ws-A", None, "rt-other"),
        ];
        let mut state = StateConfig::default();
        state.remote_completed_tasks = keep.clone();
        state.remote_completed_tasks.push(row("ws-A", None, "rt-1"));

        let locator = ("proj-1", "task-rt-1", "run-rt-1");
        state.remote_transcript_continuity = Some(
            [(String::from("rt-1"), Default::default())]
                .into_iter()
                .collect(),
        );
        for stale in [
            ("other", locator.1, locator.2),
            (locator.0, "other", locator.2),
            (locator.0, locator.1, "other"),
            (" ", locator.1, locator.2),
        ] {
            assert!(!remove_completed_task_entry(
                &mut state, "ws-A", "rt-1", stale, None
            ));
            assert!(
                state
                    .remote_transcript_continuity
                    .as_ref()
                    .unwrap()
                    .contains_key("rt-1")
            );
        }
        assert!(remove_completed_task_entry(
            &mut state, "ws-A", "rt-1", locator, None
        ));
        assert_eq!(state.remote_completed_tasks, keep);
        assert!(
            !state
                .remote_transcript_continuity
                .as_ref()
                .unwrap()
                .contains_key("rt-1")
        );
        assert!(!remove_completed_task_entry(
            &mut state, "ws-A", "rt-1", locator, None
        ));
        assert_eq!(state.remote_completed_tasks, keep);
    }

    #[test]
    fn finishing_a_new_task_for_the_same_issue_preserves_both_run_links() {
        let run = active_run(None, None);
        let mut second_run = run.clone();
        second_run.local_run_id = "another-run".into();
        let mut state = StateConfig::default();
        let first = completed_task_from_run("old-task", &run, "failed", "2026-12-07".into());
        let second =
            completed_task_from_run("new-task", &second_run, "completed", "2026-12-08".into());
        record_completed_task(&mut state, first.clone(), None);
        record_completed_task(&mut state, second.clone(), None);
        assert!(!remove_completed_task_entry(
            &mut state,
            &run.workspace_id,
            "old-task",
            (&run.local_project_id, &run.local_task_id, &run.local_run_id),
            None
        ));
        assert_eq!(state.remote_completed_tasks, vec![second, first]);
    }

    // ===== story dev/test 拆分：C1「终态历史保留类型快照」的接口层固化 =====

    #[test]
    fn completed_task_from_run_keeps_claim_kind_snapshot() {
        // 终态行的类型徽标唯一来源是 claim 落盘的 run.issue_kind（multica C1）。
        // 该字段若被改成 None / 常量，看板终态行会静默失去类型徽标——此处锁住「来源 = run」。
        for kind in ["dev", "test", "bug", "general"] {
            let entry = completed_task_from_run(
                "rt-1",
                &active_run(Some("标题"), Some(kind)),
                "completed",
                "2026-09-10T01:00:00Z".into(),
            );
            assert_eq!(entry.kind.as_deref(), Some(kind), "类型快照必须透传");
            assert_eq!(entry.status, "completed");
            assert_eq!(entry.title, "标题");
        }

        // 旧历史 / 无 issue 任务（claim 响应无 issue_kind）→ None：徽标不渲染，不臆造类型。
        let legacy = completed_task_from_run(
            "rt-2",
            &active_run(Some("标题"), None),
            "failed",
            "2026-09-10T01:00:00Z".into(),
        );
        assert!(legacy.kind.is_none());
        assert_eq!(legacy.status, "failed");

        // 行标签缺失/纯空白 → 回退 remote_task_id（终态行仍有可读标签）。
        let untitled = completed_task_from_run(
            "rt-3",
            &active_run(Some("   "), Some("dev")),
            "completed",
            "2026-09-10T01:00:00Z".into(),
        );
        assert_eq!(untitled.title, "rt-3");
        let no_title = completed_task_from_run(
            "rt-4",
            &active_run(None, None),
            "completed",
            "2026-09-10T01:00:00Z".into(),
        );
        assert_eq!(no_title.title, "rt-4");
    }

    #[test]
    fn late_terminal_cannot_replace_history_or_drop_current_run() {
        let old = active_run(None, None);
        let mut current = old.clone();
        current.local_project_id.push('2');
        let runtime = crate::multica::state::shared_state();
        let mut state = StateConfig::default();
        let original = completed("remote", "2026-09-10T01:00:00Z");
        state.remote_completed_tasks.push(original.clone());
        {
            let mut live = runtime.lock().unwrap();
            live.register_active_run("remote", current.clone());
        }
        assert!(!finalize_terminal_state(
            &mut state, &runtime, "remote", &old, "failed", None
        ));
        assert_eq!(
            runtime.lock().unwrap().active_runs["remote"].local_project_id,
            current.local_project_id
        );
        // 同一 locator 被复用：即使发送前校验通过，消费终态时也必须区分代次。
        let mut previous = current.clone();
        previous.started_at = "2026-09-09T00:00:00Z".into();
        assert!(!finalize_terminal_state(
            &mut state,
            &runtime,
            "remote",
            &previous,
            "completed",
            None
        ));
        {
            let mut live = runtime.lock().unwrap();
            assert_eq!(live.active_runs["remote"].started_at, current.started_at);
            live.register_active_run("duplicate", current.clone());
        }
        assert!(!finalize_terminal_state(
            &mut state,
            &runtime,
            "remote",
            &current,
            "completed",
            None
        ));
        {
            let mut live = runtime.lock().unwrap();
            assert_eq!(live.active_runs.len(), 2);
            live.drop_active_run("duplicate");
        }
        assert_eq!(state.remote_completed_tasks, vec![original]);
        assert!(finalize_terminal_state(
            &mut state,
            &runtime,
            "remote",
            &current,
            "completed",
            None
        ));
        assert!(!runtime.lock().unwrap().active_runs.contains_key("remote"));
        assert_eq!(
            state.remote_completed_tasks[0].local_project_id,
            current.local_project_id
        );
        assert!(!finalize_terminal_state(
            &mut state, &runtime, "remote", &old, "failed", None
        ));
    }

    #[test]
    fn record_completed_task_caps_history_at_limit() {
        // 超 MAX 的旧条目被截断（最新 MAX 条保留，仍按时间倒序）。
        let mut state = StateConfig::default();
        state.remote_transcript_continuity = Some(
            (0..(MAX_MULTICA_COMPLETED_HISTORY + 5))
                .map(|i| (format!("rt-{i}"), Default::default()))
                .collect(),
        );
        for i in 0..(MAX_MULTICA_COMPLETED_HISTORY + 5) {
            record_completed_task(
                &mut state,
                completed(&format!("rt-{i}"), "2026-08-06T00:00:00Z"),
                None,
            );
        }
        assert_eq!(
            state.remote_completed_tasks.len(),
            MAX_MULTICA_COMPLETED_HISTORY
        );
        let watermarks = state.remote_transcript_continuity.as_ref().unwrap();
        assert_eq!(watermarks.len(), MAX_MULTICA_COMPLETED_HISTORY);
        assert!(!watermarks.contains_key("rt-0"));
        // 最新写入（rt-(MAX+4)）在最前，最老被截断。
        assert_eq!(
            state.remote_completed_tasks[0].remote_task_id,
            format!("rt-{}", MAX_MULTICA_COMPLETED_HISTORY + 4)
        );
    }
}
