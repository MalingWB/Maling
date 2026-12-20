//! multica 远程任务命令（开发设计 2.4 / 第 6 章表）。
//!
//! - Workspace issue discovery and runtime execution summaries have independent failure boundaries.
//! - [`get_remote_task_requirement`]：claim-at-send 只读取——拉任务详情 + 需求正文预填 composer、绑定 chip，
//!   不改 server 状态（任务仍 queued）。删除 chip 即解绑回普通会话。
//! - [`start_remote_conversation_run`]：发送预填好的远程任务——发送即事务边界：先 claim（pending→dispatched）
//!   再**复用**本地会话创建链路（`create_conversation_run_vm`：建工作流 + 建任务 + 写 conversation.json + 启动 run）
//!   + start_task（dispatched→running）；claim 后、running 前任意失败由 release 回滚（dispatched→queued）。

pub(crate) mod resume;

use std::collections::{BTreeMap, HashSet};

use camino::Utf8PathBuf;
use gold_band::app::observability::TranscriptDelivery;
use gold_band::app::{App, is_run_continuable};
use gold_band::config::{RemoteRetryOwner, RemoteTaskConversation};
use gold_band::domain::{PauseReason, RunStatus};
use gold_band::frontmatter::parse_optional_frontmatter_document;
use tauri::{AppHandle, Manager, State};
use tracing::{info, warn};

use crate::commands::{
    CommandErrorVm, CommandResult, acp_live_update_emitter_for_app, acp_session_update_emitter,
    command_error, schedule_agent_command_catalog_refresh,
};
use crate::conversation_workspace::workspace_entry_for_project;
use crate::multica::board::build_issue_board;
use crate::multica::client::{MulticaClient, RemoteTask};
use crate::multica::config::{MulticaSettingsVm, get_pat, multica_base_url, multica_settings};
use crate::multica::error::MulticaError;
use crate::multica::local_skills::{assemble_pulled_skill_md, multica_skill_dir_name};
use crate::multica::skill_pull::{
    MulticaPullItemResultVm, MulticaPullReportVm, MulticaSkillPullCancel, SkillPullBusy,
    SkillPullEvent,
};
use crate::multica::state::{ActiveRemoteRun, SharedMulticaState, UpstreamPullDecision};
use crate::multica::vm::{
    AttachmentFailure, MulticaSkillDetailVm, MulticaSkillListItemVm, MulticaUpstreamPullPendingVm,
    RemoteExecutionSummaryVm, RemoteIssueBoardVm, RemoteTaskVm, normalized_issue_ref,
    remote_task_hidden_section,
};
use crate::remote::remote_task_source;
use crate::state::DesktopState;
use crate::view_models_conversation::{
    ConversationCreateInputVm, ConversationRunLocatorVm, RemoteConversationStartVm,
    launch_conversation_run, validate_conversation_create_vm,
};

/// multica resume 判定前等待启动恢复管线的超时（P2）：正常管线为秒级；超时按 best-effort 继续
/// 判定（不永久阻塞用户发送，不劣于无等待语义），下一轮重试自愈。
const MULTICA_RESUME_STARTUP_GATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn selected_workspace(config: &gold_band::config::RuntimeConfig) -> Option<&str> {
    let rows = &config.desktop_multica_workspaces;
    rows.iter()
        .find(|w| Some(&w.id) == config.desktop_multica_active_workspace_id.as_ref())
        .or_else(|| rows.first())
        .map(|w| w.id.as_str())
}
fn reader(config: &gold_band::config::RuntimeConfig) -> Result<MulticaClient, MulticaError> {
    MulticaClient::new(
        multica_base_url(config).ok_or(MulticaError::InvalidAddress)?,
        Some(get_pat(config).ok_or(MulticaError::NotConfigured)?),
    )
}
fn lock_error() -> CommandErrorVm {
    command_error(MulticaError::RuntimeOffline.into())
}

struct BoardRead;
impl tauri::Resource for BoardRead {}

/// One IPC invocation owns the lease. Navigation without JS teardown cannot leak it.
struct BoardReadLease<'a, R: tauri::Runtime> {
    view: &'a tauri::Webview<R>,
    rid: tauri::ResourceId,
    token: std::sync::Arc<BoardRead>,
}
impl<R: tauri::Runtime> BoardReadLease<'_, R> {
    fn current(&self) -> bool {
        self.view
            .resources_table()
            .get::<BoardRead>(self.rid)
            .is_ok_and(|entry| std::sync::Arc::ptr_eq(&entry, &self.token))
    }

    // The winner of this take vs. the caller's close owns the publish decision.
    // No resource-table lock spans a state update or destruction of a full board.
    fn take(&self) -> bool {
        let mut table = self.view.resources_table();
        if table
            .get::<BoardRead>(self.rid)
            .is_ok_and(|entry| std::sync::Arc::ptr_eq(&entry, &self.token))
        {
            return table.take::<BoardRead>(self.rid).is_ok();
        }
        false
    }
}
impl<R: tauri::Runtime> Drop for BoardReadLease<'_, R> {
    fn drop(&mut self) {
        self.take();
    }
}

/// Only a complete workspace response can publish issue membership. No local runtime,
/// task history, or pending endpoint participates in issue discovery.
#[tauri::command]
pub async fn get_remote_issue_board<R: tauri::Runtime>(
    view: tauri::Webview<R>,
    state: State<'_, DesktopState>,
    shared: State<'_, SharedMulticaState>,
    workspace_id: Option<String>,
    on_read: Option<tauri::ipc::JavaScriptChannelId>,
) -> CommandResult<RemoteIssueBoardVm> {
    let app_handle = view.app_handle();
    let lease = if let Some(channel) = on_read {
        let token = std::sync::Arc::new(BoardRead);
        let rid = view.resources_table().add_arc(token.clone());
        let lease = BoardReadLease {
            view: &view,
            rid,
            token,
        };
        channel
            .channel_on(view.clone())
            .send(rid)
            .map_err(|_| command_error(MulticaError::ConnectCancelled.into()))?;
        Some(lease)
    } else {
        None
    };
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let (mut result, client, id, read) = {
        let binding = sync.binding().map_err(|e| command_error(e.into()))?;
        let config = state.context().map_err(command_error)?.config;
        let mut guard = shared.lock().map_err(|_| lock_error())?;
        let result = RemoteIssueBoardVm {
            binding_generation: *binding,
            source: remote_task_source(&config),
            workspaces: config.desktop_multica_workspaces.clone(),
            boards_by_workspace: BTreeMap::new(),
            last_active_workspace_id: config.desktop_multica_active_workspace_id.clone(),
            connected: get_pat(&config).is_some(),
            auth_invalidated: guard.auth_invalidated,
            inaccessible_workspace_id: None,
        };
        let Some(id) = workspace_id
            .as_deref()
            .or_else(|| selected_workspace(&config))
        else {
            return Ok(result);
        };
        if !result.connected
            || result.auth_invalidated
            || !result.workspaces.iter().any(|w| w.id == id)
        {
            return Ok(result);
        }
        let read = guard.board_access.begin(*binding, id, true);
        (
            result,
            reader(&config).map_err(|e| command_error(e.into()))?,
            id.to_owned(),
            read,
        )
    };
    let response = client
        .issue_board(&id, || {
            let _binding = sync.current_binding(result.binding_generation)?;
            let guard = shared.lock().map_err(|_| MulticaError::RuntimeOffline)?;
            if guard.auth_invalidated || !guard.board_access.board_read_current(&id, read) {
                return Err(MulticaError::ConnectCancelled);
            }
            if lease.as_ref().is_some_and(|lease| !lease.current()) {
                return Err(MulticaError::ConnectCancelled);
            }
            Ok(())
        })
        .await;
    let cancelled = matches!(response, Err(MulticaError::ConnectCancelled))
        || (response.is_ok() && lease.as_ref().is_some_and(|lease| !lease.current()));
    let denied = matches!(
        response,
        Err(MulticaError::TaskNotFound | MulticaError::AuthFailed(_))
    );
    if matches!(response, Err(MulticaError::TokenInvalid(_))) {
        crate::multica::loop_::observe_token_invalid(app_handle, result.binding_generation);
    }
    let board = match response {
        Ok(_) if cancelled => None,
        Ok(rows) => Some(build_issue_board(rows)),
        Err(error) => {
            warn!(workspace=%id,%error,"workspace issue board unavailable");
            None
        }
    };
    let eligible = board.as_ref().map(crate::multica::board::rerun_limits);
    let _binding = sync
        .current_binding(result.binding_generation)
        .map_err(|e| command_error(e.into()))?;
    let config = state.context().map_err(command_error)?.config;
    result.workspaces = config.desktop_multica_workspaces;
    result.last_active_workspace_id = config.desktop_multica_active_workspace_id;
    let mut guard = shared.lock().map_err(|_| lock_error())?;
    result.auth_invalidated = guard.auth_invalidated;
    if cancelled || (board.is_some() && lease.as_ref().is_some_and(|lease| !lease.take())) {
        guard.board_access.observe_board(&id, read, false, None);
        // Return authoritative permission loss, never a partial board or a transient
        // error that would keep already-revoked titles in the last-good view.
        if result.auth_invalidated {
            return Ok(result);
        }
        if guard
            .board_access
            .is_inaccessible(result.binding_generation, &id)
        {
            result.inaccessible_workspace_id = Some(id);
            return Ok(result);
        }
        return Err(command_error(MulticaError::ConnectCancelled.into()));
    }
    if !result.auth_invalidated && result.workspaces.iter().any(|w| w.id == id) {
        let current = guard
            .board_access
            .observe_board(&id, read, denied, eligible);
        if guard
            .board_access
            .is_inaccessible(result.binding_generation, &id)
        {
            result.inaccessible_workspace_id = Some(id);
        } else if current && let Some(board) = board {
            result.boards_by_workspace.insert(id, board);
        }
    }
    Ok(result)
}

#[tauri::command]
pub async fn get_remote_execution_summary<R: tauri::Runtime>(
    app_handle: AppHandle<R>,
    state: State<'_, DesktopState>,
    shared: State<'_, SharedMulticaState>,
    workspace_id: String,
) -> CommandResult<RemoteExecutionSummaryVm> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let (mut result, client, runtime, read) = {
        let binding = sync.binding().map_err(|e| command_error(e.into()))?;
        let context = state.context().map_err(command_error)?;
        let mut guard = shared.lock().map_err(|_| lock_error())?;
        let result = RemoteExecutionSummaryVm {
            runtime_id: None,
            binding_generation: *binding,
            workspace_id: workspace_id.clone(),
            tasks: vec![],
            sync_complete: false,
        };
        if guard.auth_invalidated
            || guard.board_access.is_inaccessible(*binding, &workspace_id)
            || get_pat(&context.config).is_none()
            || !context
                .config
                .desktop_multica_workspaces
                .iter()
                .any(|w| w.id == workspace_id)
        {
            return Ok(result);
        }
        let read = guard.board_access.begin(*binding, &workspace_id, false);
        let Some(runtime) = guard.runtime_id(&workspace_id).map(str::to_owned) else {
            guard
                .board_access
                .observe_execution(&workspace_id, read, None);
            return Ok(result);
        };
        let client = reader(&context.config).map_err(|e| command_error(e.into()))?;
        (result, client, runtime, read)
    };
    let pending = client.list_pending_tasks(&runtime).await;
    if matches!(pending, Err(MulticaError::TokenInvalid(_))) {
        crate::multica::loop_::observe_token_invalid(&app_handle, result.binding_generation);
    }
    // Authorize reruns from wire evidence independently of the display projection.
    let occupied = pending
        .as_deref()
        .ok()
        .map(crate::multica::board::pending_occupancy);
    let complete = pending.is_ok();
    let pending: Vec<_> = pending
        .unwrap_or_default()
        .iter()
        .map(|t| RemoteTaskVm::from_pending(t, &workspace_id))
        .collect();
    let active = {
        let _binding = sync
            .current_binding(result.binding_generation)
            .map_err(|e| command_error(e.into()))?;
        let config = state.context().map_err(command_error)?.config;
        let mut guard = shared.lock().map_err(|_| lock_error())?;
        if guard.auth_invalidated
            || guard.runtime_id(&workspace_id) != Some(runtime.as_str())
            || !config
                .desktop_multica_workspaces
                .iter()
                .any(|w| w.id == workspace_id)
            || !guard
                .board_access
                .observe_execution(&workspace_id, read, occupied)
        {
            return Ok(result);
        }
        guard
            .active_runs
            .iter()
            .filter(|(_, r)| r.workspace_id == workspace_id)
            .map(|(id, r)| RemoteTaskVm::from_active_run(id, r, &r.local_project_id))
            .collect()
    };
    result.runtime_id = Some(runtime);
    result.tasks = merge_live_tasks(active, pending);
    result.sync_complete = complete;
    Ok(result)
}

/// Terminal history is local, bounded to 50 records, and not evidence for remote actions.
#[tauri::command]
pub async fn get_remote_execution_history<R: tauri::Runtime>(
    app_handle: AppHandle<R>,
    state: State<'_, DesktopState>,
    shared: State<'_, SharedMulticaState>,
    workspace_id: String,
) -> CommandResult<RemoteExecutionSummaryVm> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let authorized =
        |generation, config: &gold_band::config::RuntimeConfig| -> CommandResult<bool> {
            let guard = shared.lock().map_err(|_| lock_error())?;
            Ok(!guard.auth_invalidated
                && !guard
                    .board_access
                    .is_inaccessible(generation, &workspace_id)
                && get_pat(config).is_some()
                && config
                    .desktop_multica_workspaces
                    .iter()
                    .any(|w| w.id == workspace_id))
        };
    let (mut result, context) = {
        let binding = sync.binding().map_err(|e| command_error(e.into()))?;
        let context = state.context().map_err(command_error)?;
        let result = RemoteExecutionSummaryVm {
            runtime_id: None,
            binding_generation: *binding,
            workspace_id: workspace_id.clone(),
            tasks: vec![],
            sync_complete: false,
        };
        if !authorized(*binding, &context.config)? {
            return Ok(result);
        }
        (result, context)
    };
    let id = workspace_id.clone();
    let tasks = tauri::async_runtime::spawn_blocking(move || {
        context.app().load_state().map(|s| {
            s.remote_completed_tasks
                .iter()
                .filter(|r| r.workspace_id == id)
                .map(|r| RemoteTaskVm::from_completed(r, &r.local_project_id))
                .collect()
        })
    })
    .await
    .map_err(|e| command_error(e.into()))?
    .map_err(command_error)?;
    let _binding = sync
        .current_binding(result.binding_generation)
        .map_err(|e| command_error(e.into()))?;
    if authorized(
        result.binding_generation,
        &state.context().map_err(command_error)?.config,
    )? {
        result.tasks = tasks;
        result.sync_complete = true;
    }
    Ok(result)
}

/// Running observations beat pending rows for the same remote task.
fn merge_live_tasks(
    mut running: Vec<RemoteTaskVm>,
    pending: Vec<RemoteTaskVm>,
) -> Vec<RemoteTaskVm> {
    let mut seen: HashSet<String> = running.iter().map(|t| t.id.clone()).collect();
    running.extend(pending.into_iter().filter(|t| seen.insert(t.id.clone())));
    running
}

/// 断点续跑判定结果（开发设计 改动三）。
#[derive(Debug)]
enum ResumeDecision {
    /// 续既有本地 run：冷重连 ACP session，接着被中断的编排往下跑（不新建 run、不新增一轮）。
    ///
    /// 只携带本地 task/run id——ACP session 由 run 自身状态恢复（`run_continue_background` →
    /// `session/load`），不经此字段。命中此分支的前提（checkpoint 解析出本地 ids、run 可续）
    /// 已在 [`classify_resume_from`] 内校验。
    Resume {
        local_task_id: String,
        local_run_id: String,
    },
    /// 新建本地 run（与本地工作空间「+」一致）。
    Fresh,
}

/// 纯判定（无 I/O，可单测）：给定断点 checkpoint 与本地 run 状态，决定续跑 vs 新建。
///
/// 判定规则（与 `is_run_continuable` 对齐）：
/// - 无 checkpoint / 本地 run 不存在 → [`ResumeDecision::Fresh`]。
/// - 本地 run 处于可续态（Paused + outcome None + pause_reason ∈ {ProcessInterrupted,
///   RuntimeAbnormal, WaitingForUserInput} + round/node/attempt 齐）→ [`ResumeDecision::Resume`]。
///   其中 ProcessInterrupted 是崩溃重启后启动自愈（`pause_all_running_sessions`）写入的态。
/// - 其余（Running / 已终态 / 缺 locator）→ [`ResumeDecision::Fresh`]。
///
/// **不以 checkpoint 的 `session_id` 作为续跑门**：ACP session 由 run 自身恢复——
/// [`App::run_continue_background`] 直接读 `worker-ref.json` 的 `continue_ref.acpSessionId`，
/// 不经 checkpoint 的 `session_id` 字段。checkpoint 的 `session_id` 由 bridge 在 `NodeCompleted`
/// 回填（仅供 server `pin_task_session`），但崩溃常发生在首个节点完成前、该字段尚未回填——若以其为
/// 续跑门，会把一个实际可续（locator 齐 → attempt 已起 → worker-ref 已写 session）的 run 误判新建。
/// 可续性以 run 的真实状态（`is_run_continuable`）为准；真无可续 session 时续跑执行会失败并落 Fresh 兜底。
fn classify_resume_from(
    conv: Option<&RemoteTaskConversation>,
    run: Option<&gold_band::runtime::RunState>,
) -> ResumeDecision {
    let Some(conv) = conv else {
        return ResumeDecision::Fresh;
    };
    let Some(run) = run else {
        return ResumeDecision::Fresh;
    };
    if is_run_continuable(run) {
        ResumeDecision::Resume {
            local_task_id: conv.local_task_id.clone(),
            local_run_id: conv.local_run_id.clone(),
        }
    } else {
        ResumeDecision::Fresh
    }
}

/// 纯逻辑（可单测）：从续跑索引按「字面 id → 父任务 id」两级解析出 checkpoint。
///
/// 镜像 [`classify_resume`] 的索引解析顺序：
/// 1. 先查 `remote_task_id`（同 id 场景：dispatched lease 过期后同 row 重派回本机）；
/// 2. miss 且有 `parent_task_id` → 查父任务（auto-retry 子任务场景：server 克隆新 id 子任务 T'，
///    父任务 T 的本地索引才是续跑指针——「崩溃/关闭重启后领取重试子任务」续跑的关键）。
fn resolve_resume_checkpoint(
    map: &std::collections::HashMap<String, RemoteTaskConversation>,
    remote_task_id: &str,
    parent_task_id: Option<&str>,
) -> Option<RemoteTaskConversation> {
    map.get(remote_task_id)
        .cloned()
        .or_else(|| parent_task_id.and_then(|pid| map.get(pid).cloned()))
}

fn checkpoint_matches_project(
    checkpoint: &RemoteTaskConversation,
    selected_work_dir: &str,
) -> bool {
    use gold_band::storage::normalize_workspace_path;
    !selected_work_dir.is_empty()
        && checkpoint.work_dir.as_deref().is_some_and(|dir| {
            !dir.is_empty()
                && (dir == selected_work_dir
                    || normalize_workspace_path(camino::Utf8Path::new(dir))
                        == normalize_workspace_path(camino::Utf8Path::new(selected_work_dir)))
        })
}

/// Bind the captured remote claim to the concrete local instances returned by launch.
/// Missing identity is never inferred from the selected workspace, labels or session pin.
pub(crate) fn retry_owner(
    config: &gold_band::config::RuntimeConfig,
    workspace: &str,
    runtime: &str,
    task: &RemoteTask,
    project: &str,
    task_uuid: Option<&str>,
    run_uuid: Option<&str>,
) -> Option<RemoteRetryOwner> {
    let agent = task.agent_id.as_deref()?;
    let (task_uuid, run_uuid) = (task_uuid?, run_uuid?);
    if [workspace, runtime, agent, project, task_uuid, run_uuid]
        .iter()
        .any(|id| id.trim().is_empty())
    {
        return None;
    }
    Some(RemoteRetryOwner {
        origin: crate::multica::transcript::origin(config)?,
        workspace_id: workspace.into(),
        runtime_id: runtime.into(),
        agent_id: agent.into(),
        issue_id: task.issue_id.clone(),
        project_id: project.into(),
        task_uuid: task_uuid.into(),
        run_uuid: run_uuid.into(),
    })
}

/// 断点续跑判定（start 续跑分支用，决定续既有 run vs 新建）。
///
/// 读 home-repo `remote_task_conversations` → [`resolve_resume_checkpoint`] 两级解析出 checkpoint →
/// 由 `work_dir` 构造 workspace-bound App 查本地 run 状态 → 委托 [`classify_resume_from`]
/// （`is_run_continuable` 校验）。仅判定，不改状态：start 命中 Resume 才真正续跑。
fn classify_resume(
    home_app: &App,
    workspace_app: &App,
    selected_work_dir: &str,
    task: &RemoteTask,
    workspace: &str,
    runtime: &str,
) -> (ResumeDecision, bool, Option<String>) {
    if task.requires_fresh_session() {
        return (ResumeDecision::Fresh, false, None);
    }
    let remote_task_id = task.id.as_str();
    let parent_task_id = task.parent_task_id.as_deref();
    let map = home_app
        .load_state()
        .ok()
        .and_then(|state_cfg| state_cfg.remote_task_conversations);
    // checkpoint 解析路径（诊断用）：literal = 子 task id 直接命中；parent = 经 parent_task_id 反查命中。
    let (conv, resolved_via) = match map.as_ref() {
        Some(m) => {
            if m.get(remote_task_id).is_some() {
                (
                    resolve_resume_checkpoint(m, remote_task_id, parent_task_id),
                    "literal",
                )
            } else if parent_task_id.is_some_and(|pid| m.get(pid).is_some()) {
                (
                    resolve_resume_checkpoint(m, remote_task_id, parent_task_id),
                    "parent",
                )
            } else {
                (None, "none")
            }
        }
        None => (None, "no-map"),
    };
    let session_present = conv
        .as_ref()
        .and_then(|c| c.session_id.as_deref())
        .is_some_and(|s| !s.trim().is_empty());
    let conv = conv.filter(|c| checkpoint_matches_project(c, selected_work_dir));
    let run = conv.as_ref().and_then(|conv| {
        let run = workspace_app
            .run_status(&conv.local_task_id, &conv.local_run_id)
            .ok()?;
        if run.execution.remote_managed == Some(false) {
            return None;
        }
        // Old unscoped direct tasks have no issue or Agent. Never lend an unproven
        // checkpoint to an issue task, even when the parent id is an exact match.
        let matches = match &conv.owner {
            Some(owner) => {
                retry_owner(
                    &home_app.config,
                    workspace,
                    runtime,
                    task,
                    &workspace_app.paths.project_id,
                    run.task_uuid.as_deref(),
                    run.uuid.as_deref(),
                )
                .as_ref()
                    == Some(owner)
            }
            None => task.issue_id.is_none() && task.agent_id.is_none(),
        };
        (matches && run.task_id == conv.local_task_id && run.id == conv.local_run_id).then_some(run)
    });
    let continuable = run.as_ref().is_some_and(is_run_continuable);
    let decision = classify_resume_from(conv.as_ref(), run.as_ref());
    info!(
        task = remote_task_id,
        parent = parent_task_id,
        resolved_via,
        session_present,
        run_status = ?run.as_ref().map(|r| r.status),
        continuable,
        decision = ?decision,
        "multica classify_resume decision"
    );
    (
        decision,
        resolved_via == "parent",
        run.map(|_| workspace_app.paths.project_id.clone()),
    )
}

pub(crate) fn claim_producer(app: &App, admitted: bool) -> App {
    let producer = app.clone_for_background();
    if admitted {
        producer
    } else {
        producer.with_lifecycle_bus(app.lifecycle_bus.local_only_producer())
    }
}

fn use_direct_turn_lifecycle(delivery: TranscriptDelivery, bound: bool) -> bool {
    delivery == TranscriptDelivery::Routed && bound
}

/// Bind callbacks after admission: their background clones must inherit the producer policy.
fn remote_producer_callbacks(app: App, handle: &AppHandle) -> App {
    let delivery = app.lifecycle_bus.transcript_delivery();
    let project = Some(app.paths.project_id.clone());
    // Only a bound, admitted producer may drive the desktop prompt queue.
    if use_direct_turn_lifecycle(delivery, app.has_direct_delivery()) {
        return crate::commands::configure_conversation_runtime_callbacks(
            app,
            handle.clone(),
            project,
        )
        .into_inner();
    }
    let live = acp_live_update_emitter_for_app(&app, handle.clone(), project.clone());
    let accepted = crate::commands::remote_usage_lifecycle_callback(
        handle.clone(),
        app.paths.clone(),
        delivery,
    );
    let session = acp_session_update_emitter(handle.clone(), app.clone_for_background(), project);
    app.with_acp_live_update(live)
        .with_prompt_turn_lifecycle(accepted)
        .with_acp_session_update(session)
}

/// The validation root, selected project and actual producer must all name one project.
/// Never read an initial requirement or journal solely because task/run labels match.
pub(crate) fn resume_transcript_source<'a>(
    checkpoint: Option<&str>,
    selected: &str,
    producer: &'a gold_band::storage::GoldBandPaths,
    task: &str,
    run: &str,
) -> Option<(&'a str, Option<String>)> {
    if checkpoint != Some(selected)
        || producer.project_id != selected
        || ![selected, task, run]
            .into_iter()
            .all(crate::multica::transcript::safe_component)
    {
        return None;
    }
    Some((
        &producer.project_id,
        std::fs::read_to_string(producer.requirement_file(task)).ok(),
    ))
}

/// A pin may change independently, but a relabelled local run must not inherit an old claim.
fn same_checkpoint(live: &RemoteTaskConversation, expected: &RemoteTaskConversation) -> bool {
    live.local_task_id == expected.local_task_id
        && live.local_run_id == expected.local_run_id
        && live.owner == expected.owner
        && checkpoint_matches_project(live, expected.work_dir.as_deref().unwrap_or_default())
}

/// Move the original checkpoint atomically, preserving its pin, root and owner. A missing
/// parent may already have moved to another child; never manufacture a second mapping.
fn migrate_resume_index_map(
    map: &mut std::collections::HashMap<String, RemoteTaskConversation>,
    from: &str,
    to: &str,
    expected: &RemoteTaskConversation,
) -> bool {
    if map.contains_key(to)
        || !map
            .get(from)
            .is_some_and(|live| same_checkpoint(live, expected))
    {
        return false;
    }
    let checkpoint = map.remove(from).expect("checked source");
    map.insert(to.into(), checkpoint);
    true
}

/// 纯逻辑（可单测）：从续跑索引汇总需要启动自愈的 work_dir 集合。
///
/// 启动自愈：把 multica 远程任务落在各 `work_dir` 的孤儿 Running run pause 成 ProcessInterrupted。
///
/// **根因修复**：`main.rs` 启动时的 `recover_interrupted_running_sessions()` 只跑在 home repo 上，其
/// `pause_all_running_sessions` 仅遍历单一 repo 的 `task_list`；而 multica 远程任务的 run 落在 task 自身
/// `work_dir`（独立 repo）→ 重启后残留 stale `Running` → `classify_resume` 读 `is_run_continuable` = false
/// → 误落 Fresh（断点续跑失效）。此函数按 `remote_task_conversations` 每个 checkpoint 的
/// `(work_dir, local_task_id, local_run_id)` **定点**收敛，与 `classify_resume` 读同一张权威表，
/// 保证被判定为可续的 run 在判定前已被 pause。
///
/// 定点收敛 = `run_pause(ProcessInterrupted)` + `cancel_active_acp_attempts_for_run_best_effort`，
/// 与 `teardown_active_run` 同款 run 级收尾；不扫工作区全量任务历史（旧实现按 work_dir 全量
/// `recover_interrupted_running_sessions()`，最坏「checkpoint 工作区数 × 各工作区历史规模」直接
/// 阻塞启动关键路径）。
///
/// 在启动 `spawn_blocking` 恢复管线内执行（不阻塞窗口启动）；仅 multica resume 经
/// `wait_for_startup_accepting` 等待其完成后才判定续跑（P2）。
///
/// 安全前提：启动瞬间磁盘上所有 `Running` 都是上一轮崩溃遗留的孤儿态（进程刚起，无在飞 run）。
/// 单条目收敛失败（盘 I/O）仅 `warn!` 不阻断其余。
pub fn recover_remote_work_dir_sessions(home_app: &App) {
    // 无条件打一条 beacon：存在即证明定点自愈代码已编进二进制（区分旧 binary 仍落 Fresh）。
    let conversations = home_app
        .load_state()
        .ok()
        .and_then(|state_cfg| state_cfg.remote_task_conversations)
        .unwrap_or_default();
    let conv_count = conversations.len();
    if conversations.is_empty() {
        info!(
            conv_count,
            "multica startup recovery: no multica checkpoint to recover (断点续跑根因修复代码已加载)"
        );
        return;
    }
    let mut recovered = 0usize;
    let mut skipped_missing = 0usize;
    // 同一 work_dir 复用一个 workspace App（App 构造含目录初始化，避免逐 checkpoint 重建）。
    let mut workspace_apps: std::collections::HashMap<String, App> =
        std::collections::HashMap::new();
    for conv in conversations.values() {
        let Some(work_dir) = conv
            .work_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let workspace_app = workspace_apps
            .entry(work_dir.to_string())
            .or_insert_with(|| {
                home_app.with_repo_root(Utf8PathBuf::from(work_dir), home_app.config.clone())
            });
        let status = match workspace_app.run_status(&conv.local_task_id, &conv.local_run_id) {
            Ok(status) => status,
            Err(_) => {
                // run.json 缺失（本地任务已删）或读失败：无孤儿可收敛，跳过该 checkpoint。
                skipped_missing += 1;
                continue;
            }
        };
        if status.status != RunStatus::Running {
            continue; // 非 Running：上一轮已收敛（Paused/terminal），无需处理。
        }
        if let Err(error) = workspace_app.run_pause(
            &conv.local_task_id,
            &conv.local_run_id,
            PauseReason::ProcessInterrupted,
        ) {
            warn!(
                work_dir,
                task = %conv.local_task_id,
                run = %conv.local_run_id,
                %error,
                "multica startup recovery: pause orphaned run failed (skipped)"
            );
            continue;
        }
        workspace_app.cancel_active_acp_attempts_for_run_best_effort(
            &conv.local_task_id,
            &conv.local_run_id,
        );
        recovered += 1;
        info!(
            work_dir,
            task = %conv.local_task_id,
            run = %conv.local_run_id,
            "multica startup recovery: paused orphaned multica run in work_dir"
        );
    }
    info!(
        checkpoint_count = conv_count,
        work_dir_count = workspace_apps.len(),
        recovered,
        skipped_missing,
        "multica startup recovery: targeted per-checkpoint recovery completed"
    );
}

/// Required IPC argument: a string is an issue locator, explicit null is a direct task.
/// The newtype (not a transparent Option) makes Tauri reject a missing argument.
#[derive(serde::Deserialize)]
pub struct ExpectedIssueId(Option<String>);

/// Original draft locator plus the runtime registered at command entry. No board snapshot or
/// readiness bit participates in execution; only an explicit access denial is authoritative.
struct TaskExecutionScope<'a> {
    sync: &'a crate::multica::loop_::WorkspaceSync,
    shared: &'a SharedMulticaState,
    generation: u64,
    workspace: &'a str,
    task: &'a str,
    runtime: String,
}

/// Squad siblings share a parent and issue; only a unique queued child for the original
/// Agent may resume. Never interpolate an untrusted path or query into the claim URL.
fn retry_child_id<'a>(
    rows: &'a [RemoteTask],
    parent: &str,
    owner: &RemoteRetryOwner,
) -> Result<&'a str, MulticaError> {
    let mut candidates = rows.iter().filter(|t| {
        t.status == "queued"
            && t.parent_task_id.as_deref() == Some(parent)
            && t.agent_id.as_deref() == Some(owner.agent_id.as_str())
            && !owner.agent_id.trim().is_empty()
    });
    let child = candidates.next().ok_or(MulticaError::TaskNotFound)?;
    if candidates.next().is_some()
        || child.id == parent
        || child.id.is_empty()
        || !child
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || child.requires_fresh_session()
    {
        return Err(MulticaError::ClaimConflict);
    }
    Ok(&child.id)
}

fn queued_issue<'a>(
    rows: &'a [RemoteTask],
    task_id: &str,
) -> Result<(usize, Option<&'a str>), MulticaError> {
    let mut matches = rows.iter().enumerate().filter(|(_, t)| t.id == task_id);
    let (index, row) = matches.next().ok_or(MulticaError::TaskNotFound)?;
    let issue = normalized_issue_ref(row.issue_id.as_deref());
    if matches.next().is_some()
        || row.status != "queued"
        || rows.iter().any(|t| {
            (t.id == task_id
                || (issue.is_some() && issue == normalized_issue_ref(t.issue_id.as_deref())))
                && matches!(t.status.as_str(), "dispatched" | "running")
        })
    {
        return Err(MulticaError::ClaimConflict);
    }
    Ok((index, issue))
}

#[derive(Clone, Copy)]
enum TaskRunCheck<'a> {
    Unoccupied(Option<&'a str>),
    Launching(Option<&'a str>),
    Registered {
        local_task: &'a str,
        local_run: &'a str,
    },
    Bound,
}

// The server reservation is keyed by binding/workspace/remote task or issue. Parent retries
// can have different remote keys but reuse one local worker. Only while a remote start is
// unsettled, exclude another remote start for that exact producer (also across rebinds).
// No lock spans launch, compensation, network or disk I/O; settled runs occupy no slot.
type LocalLaunchKey = (String, String, String);
static UNSETTLED_REMOTE_STARTS: std::sync::LazyLock<std::sync::Mutex<HashSet<LocalLaunchKey>>> =
    std::sync::LazyLock::new(Default::default);
pub(super) struct LocalStartReservation(LocalLaunchKey);
impl LocalStartReservation {
    pub(super) fn acquire(project: &str, task: &str, run: &str) -> Result<Self, MulticaError> {
        let key = (project.to_owned(), task.to_owned(), run.to_owned());
        let mut starts = UNSETTLED_REMOTE_STARTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !starts.insert(key.clone()) {
            return Err(MulticaError::ClaimConflict);
        }
        Ok(Self(key))
    }
}
impl Drop for LocalStartReservation {
    fn drop(&mut self) {
        UNSETTLED_REMOTE_STARTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

struct LaunchReservation {
    shared: SharedMulticaState,
    key: (u64, String, String),
}

impl Drop for LaunchReservation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.lock() {
            state.launching_tasks.remove(&self.key);
        }
    }
}

impl<'a> TaskExecutionScope<'a> {
    fn capture(
        sync: &'a crate::multica::loop_::WorkspaceSync,
        shared: &'a SharedMulticaState,
        state: &DesktopState,
        generation: u64,
        workspace: &'a str,
        task: &'a str,
        expected_runtime: Option<&str>,
    ) -> anyhow::Result<(Self, crate::state::DesktopContext, MulticaClient)> {
        let _binding = sync.current_binding(generation)?;
        let context = state.context()?;
        let pat = get_pat(&context.config).ok_or(MulticaError::NotConfigured)?;
        if !context
            .config
            .desktop_multica_workspaces
            .iter()
            .any(|w| w.id == workspace)
        {
            return Err(MulticaError::RuntimeOffline.into());
        }
        let base_url = multica_base_url(&context.config).ok_or(MulticaError::InvalidAddress)?;
        let runtime = shared
            .lock()
            .map_err(|_| MulticaError::RuntimeOffline)?
            .runtime_id(workspace)
            .filter(|id| expected_runtime.is_none_or(|expected| expected == *id))
            .ok_or(MulticaError::RuntimeOffline)?
            .to_owned();
        let scope = Self {
            sync,
            shared,
            generation,
            workspace,
            task,
            runtime,
        };
        drop(scope.checked_state(TaskRunCheck::Unoccupied(None))?);
        drop(_binding);
        Ok((scope, context, MulticaClient::new(base_url, Some(pat))?))
    }

    /// Caller holds the binding lock. Some(issue) additionally checks for local execution
    /// conflicts (including direct tasks with no issue); never match an empty issue ID.
    fn checked_state(
        &self,
        run: TaskRunCheck<'_>,
    ) -> Result<std::sync::MutexGuard<'_, crate::multica::state::MulticaRuntimeState>, MulticaError>
    {
        let state = self
            .shared
            .lock()
            .map_err(|_| MulticaError::RuntimeOffline)?;
        if state.auth_invalidated {
            return Err(MulticaError::TokenInvalid(String::new()));
        }
        if state
            .board_access
            .is_inaccessible(self.generation, self.workspace)
        {
            return Err(MulticaError::AuthFailed(String::new()));
        }
        if state.runtime_id(self.workspace) != Some(self.runtime.as_str()) {
            return Err(MulticaError::RuntimeOffline);
        }
        if let TaskRunCheck::Unoccupied(issue) | TaskRunCheck::Launching(issue) = run {
            let issue = normalized_issue_ref(issue);
            if issue.is_some_and(|id| {
                state
                    .board_access
                    .blocks_claim(self.generation, self.workspace, id, self.task)
            }) {
                return Err(MulticaError::ClaimConflict);
            }
            let owns = matches!(run, TaskRunCheck::Launching(_));
            if state
                .launching_tasks
                .iter()
                .any(|((generation, ws, task), reserved)| {
                    *generation == self.generation
                        && ws == self.workspace
                        && (if task == self.task {
                            !owns
                        } else {
                            issue.is_some() && reserved.as_deref() == issue
                        })
                })
            {
                return Err(MulticaError::ClaimConflict);
            }
            if state.active_runs.iter().any(|(id, run)| {
                run.workspace_id == self.workspace
                    && (id == self.task
                        || (issue.is_some()
                            && issue == normalized_issue_ref(run.issue_id.as_deref())))
            }) {
                return Err(MulticaError::ClaimConflict);
            }
        }
        if let TaskRunCheck::Registered {
            local_task,
            local_run,
        } = run
            && !state.active_runs.get(self.task).is_some_and(|r| {
                r.workspace_id == self.workspace
                    && r.local_task_id == local_task
                    && r.local_run_id == local_run
            })
        {
            return Err(MulticaError::ClaimConflict);
        }
        Ok(state)
    }

    fn check(&self, run: TaskRunCheck<'_>) -> Result<(), MulticaError> {
        let _binding = self.sync.current_binding(self.generation)?;
        self.checked_state(run).map(drop)
    }

    /// Authorize the actual launch after preparation/admission. Reporting availability is
    /// not claim authority. Never keep either global lock during local launch I/O.
    fn launch_reserved<T>(
        &self,
        issue: Option<&str>,
        launch: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        {
            let _binding = self.sync.current_binding(self.generation)?;
            let state = self.checked_state(TaskRunCheck::Launching(issue))?;
            let key = (
                self.generation,
                self.workspace.to_owned(),
                self.task.to_owned(),
            );
            if !state
                .launching_tasks
                .get(&key)
                .is_some_and(|reserved| reserved.as_deref() == normalized_issue_ref(issue))
            {
                return Err(MulticaError::ClaimConflict.into());
            }
        }
        launch()
    }

    fn reserve(&self, issue: Option<&str>) -> Result<LaunchReservation, MulticaError> {
        let _binding = self.sync.current_binding(self.generation)?;
        let mut state = self.checked_state(TaskRunCheck::Unoccupied(issue))?;
        let key = (
            self.generation,
            self.workspace.to_owned(),
            self.task.to_owned(),
        );
        state
            .launching_tasks
            .insert(key.clone(), normalized_issue_ref(issue).map(str::to_owned));
        Ok(LaunchReservation {
            shared: self.shared.clone(),
            key,
        })
    }

    async fn pending(&self, client: &MulticaClient) -> Result<Vec<RemoteTask>, MulticaError> {
        self.check(TaskRunCheck::Unoccupied(None))?;
        let rows = client.list_pending_tasks(&self.runtime).await;
        self.check(TaskRunCheck::Unoccupied(None))?;
        rows
    }

    fn queued(
        &self,
        mut rows: Vec<RemoteTask>,
        expected_issue: Option<&str>,
    ) -> Result<RemoteTask, MulticaError> {
        let (index, issue) = queued_issue(&rows, self.task)?;
        if issue != expected_issue {
            return Err(MulticaError::ClaimConflict);
        }
        self.check(TaskRunCheck::Unoccupied(issue))?;
        let mut pending = rows.swap_remove(index);
        if pending.has_node_evidence() {
            return Err(MulticaError::NodeDeliveryUnavailable);
        }
        pending.issue_id = expected_issue.map(str::to_owned);
        Ok(pending)
    }

    async fn claim_queued(
        &self,
        client: &MulticaClient,
        expected_issue: Option<&str>,
    ) -> Result<(RemoteTask, LaunchReservation), MulticaError> {
        let pending = self.queued(self.pending(client).await?, expected_issue)?;
        self.claim_pending(client, pending, None).await
    }

    async fn claim_retry(
        &self,
        client: &MulticaClient,
        owner: &RemoteRetryOwner,
    ) -> Result<(RemoteTask, LaunchReservation), MulticaError> {
        // Chat and quick-create have no unique retry guarantee. Never search for
        // such a child, even if there is only one pending row at the moment.
        let issue =
            normalized_issue_ref(owner.issue_id.as_deref()).ok_or(MulticaError::TaskNotFound)?;
        let rows = self.pending(client).await?;
        let id = retry_child_id(&rows, self.task, owner)?.to_owned();
        let child = TaskExecutionScope {
            task: &id,
            runtime: self.runtime.clone(),
            ..*self
        };
        let pending = child.queued(rows, Some(issue))?;
        child.claim_pending(client, pending, Some(self.task)).await
    }

    async fn claim_pending(
        &self,
        client: &MulticaClient,
        pending: RemoteTask,
        retry_parent: Option<&str>,
    ) -> Result<(RemoteTask, LaunchReservation), MulticaError> {
        let issue = pending.issue_id.as_deref();
        let reservation = self.reserve(issue)?;
        if let Some(id) = issue {
            // Hold the local launch reservation (not the state lock) across the final targeted
            // check and claim. Cross-client races still require a server-side atomic claim guard.
            let status = client.check_queued_issue_task(self.task, id).await;
            self.check(TaskRunCheck::Launching(Some(id)))?;
            status?;
        }
        let result = client.claim_specific_task(&self.runtime, self.task).await;
        // A successful late claim belongs to the original account only. Undo it with the
        // captured client; never register it under a replacement binding.
        let checked = self.check(TaskRunCheck::Launching(
            result.as_ref().ok().and_then(|t| t.issue_id.as_deref()),
        ));
        let mut task = match result {
            Ok(task) => task,
            Err(error) => return checked.and(Err(error)),
        };
        let same_target =
            task.id == self.task && normalized_issue_ref(task.issue_id.as_deref()) == issue;
        // Node claims never reach ordinary compensation, even on a late response. Require
        // explicit dispatch of this target before attempting one release on the original client.
        if task.has_node_evidence() {
            if same_target
                && task.status == "dispatched"
                && pending
                    .agent_id
                    .as_ref()
                    .is_none_or(|id| task.agent_id.as_ref() == Some(id))
                && pending
                    .parent_task_id
                    .as_ref()
                    .is_none_or(|id| task.parent_task_id.as_ref() == Some(id))
            {
                release_after_run_start_failure(client, &self.runtime, self.task).await;
            }
            return checked.and(Err(MulticaError::NodeDeliveryUnavailable));
        }
        if let Err(error) = checked {
            release_after_run_start_failure(client, &self.runtime, self.task).await;
            return Err(error);
        }
        if !same_target
            || matches!((&pending.agent_id, &task.agent_id), (Some(a), Some(b)) if a != b)
            || matches!((&pending.parent_task_id, &task.parent_task_id), (Some(a), Some(b)) if a != b)
            || retry_parent.is_some_and(|parent| {
                task.parent_task_id.as_deref() != Some(parent)
                    || !matches!(task.status.as_str(), "" | "dispatched")
                    || task.requires_fresh_session()
            })
        {
            release_after_run_start_failure(client, &self.runtime, self.task).await;
            return Err(MulticaError::ClaimConflict);
        }
        // The claim can omit the Agent or the fresh-session directive returned by pending.
        if pending.requires_fresh_session() {
            task.force_fresh_session = Some(true);
        }
        task.agent_id = task.agent_id.or(pending.agent_id);
        task.issue_id = pending.issue_id;
        Ok((task, reservation))
    }
}

/// 只读取远程任务需求（claim-at-send，接入方案 B3）。
///
/// 点击「认领执行」只读拉任务详情 + 需求正文，预填 composer、绑定 chip——**不**改 server 任务状态
/// （任务仍 queued、可被其它 runtime 领取；删除 chip 即解绑回普通会话，不涉 server）。真正 claim
/// （pending→dispatched）推迟到用户点「发送」时由 [`start_remote_conversation_run`] 执行——兑现
/// 「删除 chip 不影响任务待办态、点发送才开始」的契约。`auth_token` 不回显（执行凭证不进 VM）。
#[tauri::command]
pub async fn get_remote_task_requirement<R: tauri::Runtime>(
    app_handle: AppHandle<R>,
    state: State<'_, DesktopState>,
    shared: State<'_, SharedMulticaState>,
    task_id: String,
    workspace_id: String,
    binding_generation: u64,
    expected_issue_id: ExpectedIssueId,
    expected_runtime_id: Option<String>,
) -> CommandResult<RemoteTaskVm> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let (scope, context, client) = TaskExecutionScope::capture(
        &sync,
        &shared,
        &state,
        binding_generation,
        &workspace_id,
        &task_id,
        expected_runtime_id.as_deref(),
    )
    .map_err(command_error)?;
    let read = async {
        let issue = scope
            .queued(
                scope.pending(&client).await?,
                expected_issue_id.0.as_deref(),
            )?
            .issue_id;
        let result = client.get_task_requirement(&scope.runtime, &task_id).await;
        scope.check(TaskRunCheck::Unoccupied(issue.as_deref()))?;
        let task = result?;
        if task.has_node_evidence() {
            return Err(MulticaError::NodeDeliveryUnavailable);
        }
        if task.id != task_id
            || task.status != "queued"
            || normalized_issue_ref(task.issue_id.as_deref()) != issue.as_deref()
        {
            return Err(MulticaError::ClaimConflict);
        }
        if let Some(id) = issue.as_deref() {
            let status = client.check_queued_issue_task(&task_id, id).await;
            scope.check(TaskRunCheck::Unoccupied(Some(id)))?;
            status?;
        }
        Ok(task)
    }
    .await;
    let task = read.map_err(|e| {
        if matches!(e, MulticaError::TokenInvalid(_)) {
            crate::multica::loop_::observe_token_invalid(&app_handle, binding_generation);
        }
        command_error(e.into())
    })?;

    Ok(RemoteTaskVm::from_detail(
        &task,
        &workspace_id,
        context.config.desktop_language,
    ))
}

/// claim-at-send 失败回滚（开发设计 2.5 / 接入方案 B4）。
///
/// claim 已把任务置 dispatched，但其后任意一步（workspace 解析 / 模型校验 / 本地建 run）失败、任务尚未真正
/// 进入 running → best-effort `release_task`（CAS dispatched→queued）把任务还回可领取态。失败仅 `warn!`：
/// server 侧 dispatched 任务有 `FailStaleTasks`（`dispatched_at + 300s`）+ `FailTasksForOfflineRuntimes`
/// （daemon 离线）兜底，且 release 对「已非 dispatched」幂等返回 200。
///
/// **仅适用于「任务确实还在 dispatched」的失败点**（claim 后、start 前）。`start_task` 之后的失败点不能调本函数
/// ——start 响应可能在传输层丢失而 server 已 running，此时 release 是 no-op、任务会永久卡 running（见
/// [`decide_start_failure_action`] / [`fail_after_run_start_failure`]）。
///
/// 注：server 在 claim 时仍写 `prepare_lease_expires_at = now()+45s`，码灵不续约该 lease（仅用一次性的
/// `dispatched_at + 300s` 硬超时兜底），故不存在「lease 自然过期」的旧回收路径。
async fn release_after_run_start_failure(client: &MulticaClient, runtime_id: &str, task_id: &str) {
    if let Err(e) = client.release_task(runtime_id, task_id).await {
        warn!(
            task = %task_id,
            %e,
            "multica release after run-start failure failed (server backstop will recover)"
        );
    }
}

/// `start_task` 失败后的处置决策（纯函数，可单测）。
///
/// `start_task` 的 HTTP 响应可能在传输层丢失：server 侧 `dispatched→running` 已落库，但码灵拿到网络错误
/// （`NetworkFailed`）。此时**不能**假定「start 未生效」直接 release+teardown——release 对 running 是 no-op，
/// 而 running 任务**无 per-task liveness**（webank `FailStaleTasks` 的 running 分支要求 daemon 非 online 才兜底），
/// 只要码灵存活并在心跳（哪怕为别的任务），该任务就永久卡 running。用 [`MulticaClient::get_task_status`] 消歧：
///
/// - 查询返回 `running` → start 实际成功（响应丢失）→ [`StartFailureAction::Continue`]：本地 run 正在执行、
///   server 也 running，两者一致，继续即可（尤其续跑分支已 `run_continue` 的进度不浪费）。
/// - `completed` 已证明任务启动并成功收尾；不再对成功终态执行补偿。
/// - 查询返回其他状态（dispatched/failed/cancelled/…）→ [`StartFailureAction::RollbackRelease`]：start 未生效
///   或任务已终态 → `release` 回滚（对 dispatched 正确；对终态幂等 no-op）+ 本地 teardown。
/// - 查询本身失败（`None`，无法确认）→ [`StartFailureAction::Terminate`]：不能 release（可能 running）→
///   `fail_task`（reason=`timeout`，resume-safe、可 auto-retry）保证 server 侧任务终结，杜绝任何卡 running。
#[derive(Debug, PartialEq, Eq)]
enum StartFailureAction {
    /// start 已生效（server running）→ 调用方继续执行已建好的 run。
    Continue,
    /// 成功终态已确认，不再 release 或 fail。
    Completed,
    /// start 未生效 / 已失败或取消 → `release` 回滚 + 本地 teardown。
    RollbackRelease,
    /// 无法确认（status 查询失败）→ `fail_task` 终结 + 本地 teardown，保证不卡 running。
    Terminate,
}

/// `status` = `get_task_status` 的结果：`Some(s)` 成功、`None` 查询失败。
fn decide_start_failure_action(status: Option<&str>) -> StartFailureAction {
    match status {
        Some("running") => StartFailureAction::Continue,
        Some("completed") => StartFailureAction::Completed,
        Some(_) => StartFailureAction::RollbackRelease,
        None => StartFailureAction::Terminate,
    }
}

/// 远端可能已 running、但本地无法接管时的最佳努力终结。既包括 start 结果未知，
/// 也包括已确认 start 后换绑或启动失败；不能把所有情况都诊断为 ACK 丢失。
/// 保持既有 timeout 补偿策略，由 Multica 决定是否仍可重试。
async fn fail_after_run_start_failure(client: &MulticaClient, task_id: &str) {
    if let Err(e) = client
        .fail_task(
            task_id,
            "execution handoff not confirmed; terminated to avoid orphan run",
            "timeout",
        )
        .await
    {
        warn!(
            task = %task_id,
            %e,
            "multica fail after run-start failure failed (server backstop will recover)"
        );
    }
}

/// 把关联 issue 流转到「进行中」（改动五，与完成时 `done` 流转对称）。
///
/// `start_task` 成功后调用——server 的 start 只把 **task** 推进到 running（看板「正在进行」badge 据此），
/// 但从不改 `issue.status`（设计上交给 agent 管）；而看板**列**由 `issue.status` 派生，故卡片停在「待办」列。
/// 码灵作为中介用自身 PAT 补这条流转，把卡片移到「进行中」列。最佳努力：失败仅 `warn!`，不让 run 失败
/// （start_task 已成功，issue 列推进是看板一致性，由 server 失败路径 in_progress→todo 兜底）。
/// issue 关联缺失（非 issue 来源任务）则跳过。与 `bridge.rs` done 路径同构。
/// M5-cl：DPMS story 记忆播种——claim 载荷 `system_story_id` 非空（issue 已链接 DPMS 需求，
/// rerun / 同步来源场景）时，把它种进新本地任务的记忆 [`DPMS_STORY_MEMORY_KEY`]，供角色核实
/// 复用（不重复创建）与 CICD 等后续节点直接读取。与 `dpms_required` 无关：回写成功后的 rerun
/// `dpms_required` 已是 false，播种仍要发生。
///
/// upsert 语义（读-改-写经 MemoryService 文件锁串行）：同值已存在 → no-op；异值/新建 → 带正确
/// revision 写入。任何失败仅记日志——播种缺失时角色按证据链回落询问用户，不阻断任务启动。
fn seed_dpms_story_memory(app: &App, project_id: &str, task_id: &str, story_id: i64) {
    use gold_band::memory::{Entry, MemoryService, Scope, WriteCommand};

    use crate::multica::state::DPMS_STORY_MEMORY_KEY;

    let service = match MemoryService::new(app.paths.clone(), project_id, Some(task_id.to_string()))
    {
        Ok(service) => service,
        Err(error) => {
            warn!(%error, task = %task_id, "multica dpms story memory seed: service init failed");
            return;
        }
    };
    let snapshot = match service.read() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            warn!(%error, task = %task_id, "multica dpms story memory seed: read failed");
            return;
        }
    };
    let value = story_id.to_string();
    let current = snapshot
        .task
        .iter()
        .find(|record| record.entry.key == DPMS_STORY_MEMORY_KEY);
    if current.is_some_and(|record| record.entry.value == value) {
        return; // 已是同值（本地任务重建的重复播种）：no-op，不动 revision。
    }
    let command = WriteCommand {
        scope: Scope::Task,
        key: DPMS_STORY_MEMORY_KEY.to_string(),
        expected_revision: current.map(|record| record.revision.clone()),
        entry: Some(Entry {
            key: DPMS_STORY_MEMORY_KEY.to_string(),
            value,
            desc: "已创建的 DPMS 系统需求（claim 载荷播种）".to_string(),
        }),
    };
    if let Err(error) = service.write(command) {
        warn!(%error, task = %task_id, "multica dpms story memory seed: write failed");
    }
}

/// 发送预填好的远程任务：claim-at-send（点发送才 claim+start）+ 复用本地会话创建链路 + multica 簿记
/// （开发设计 2.5 / 2.8 / 4.3，接入方案 B2/C2/B4）。
///
/// 与本地工作空间「+」号进入的是**同一创建链路**：解析 workspace 绑定目录 → 构造 workspace-bound App
/// （注入与 `create_conversation_run` 同款的 ACP emitter，NodeCompleted/RunCompleted 流向前端）→
/// `validate_conversation_create_vm` → **复用** `create_conversation_run_vm`（建工作流 + 建任务 +
/// 写 conversation.json + 拷附件 + 启动 run）。[`get_remote_task_requirement`] 将标题、DPMS 溯源、
/// 上游交付说明、指派说明和需求正文预填到 composer。发送时以用户编辑后的 `input.content`
/// 为准，不用 claim 响应重建预填。用户在 composer 已选好模型/模式（与本地完全一致）。完成输出协议**不进
/// composer**：claim 响应构建隐藏区段经 `input.first_prompt_hidden_sections` 随首条 prompt 隐式下发
/// （改动四十八 + 二次修正 + 三次调整）。
///
/// **claim-at-send**：发送即事务边界——先 `claim_specific_task`（pending→dispatched），再走本地创建链路 +
/// `start_task`（dispatched→running）。点击「认领执行」时不 claim（只 [`get_remote_task_requirement`]
/// 只读拉正文），故删除 chip 不影响任务待办态。
///
/// **失败回滚**：claim 成功后、任务尚未进入 running 前的任意失败（workspace 解析 / 模型校验 / 本地建 run /
/// start_task）→ [`release_after_run_start_failure`] 把任务 CAS 回 queued（替代旧 prepare-lease 的
/// 45s 自然过期兜底，lease 已移除）。claim 本身失败（404/409）则任务未被领取，直接报错、无须回滚。
///
/// multica 专属叠加（成功建 run 后）：① `register_active_run`（真实 run.id，先于事件归属反查）；
/// ② 持久化 `remote_task_conversations`（断点续跑索引，session_id 待 bridge 回填）；③ `start_task`
/// （dispatched→running）。
///
/// 库层 sync App 调用经 `spawn_blocking` 执行；HTTP（claim/start/release）留在 async 上下文。
#[tauri::command]
pub async fn start_remote_conversation_run(
    app_handle: AppHandle,
    state: State<'_, DesktopState>,
    shared: State<'_, SharedMulticaState>,
    input: ConversationCreateInputVm,
    remote_task_id: String,
    workspace_id: String,
    binding_generation: u64,
    expected_issue_id: ExpectedIssueId,
    expected_runtime_id: Option<String>,
    excluded_attachment_ids: Vec<String>,
) -> CommandResult<RemoteConversationStartVm> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let (scope, context, client) = TaskExecutionScope::capture(
        &sync,
        &shared,
        &state,
        binding_generation,
        &workspace_id,
        &remote_task_id,
        expected_runtime_id.as_deref(),
    )
    .map_err(command_error)?;
    let desktop_app = {
        let _binding = sync
            .current_binding(binding_generation)
            .map_err(|e| command_error(e.into()))?;
        state.app().map_err(command_error)?
    };
    // ② resolve workspace（input.project_id = composer 下拉选定的本地工作区，执行时由用户决定；
    //    绑定模型已下沉到任务级，工作区不再绑本地目录）。
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let Some((workspace_path, resolved_project_id)) =
        workspace_entry_for_project(&app_state, &input.project_id)
    else {
        return Err(CommandErrorVm::new(
            "workspace.not-found",
            serde_json::json!({ "projectId": input.project_id }),
        ));
    };

    // ③ workspace-bound App + 与 create_conversation_run 同款的 ACP emitter 注入（事件流向前端）。
    let workspace_app =
        desktop_app.with_repo_root(Utf8PathBuf::from(&workspace_path), context.config.clone());
    let mut input = input;
    input.project_id = resolved_project_id.clone();
    // 远程任务上下文隐式注入（改动四十八 + 二次修正 + 三次调整）在 Fresh 分支（⑥ 之后）执行：
    // 完成输出协议、DPMS 创建门和附件软失败清单依赖 claim 及附件中转结果；续跑不发首条
    // prompt、不消费该字段。DPMS 溯源、上游交付说明、指派说明与需求正文都在可见预填侧
    // （`get_remote_task_requirement` → `detail_prefill`），不重复进区段。
    // The producer callbacks inherit the policy selected at admission, before launch.
    let app = workspace_app;

    // ④ 复用本地链路校验（与本地「+」同一校验：模型/agent 可用性等）。
    let validation = validate_conversation_create_vm(&app, &input).map_err(command_error)?;
    if !validation.valid {
        return Err(CommandErrorVm::new(
            "conversation.validation-failed",
            serde_json::json!({
                "codes": validation
                    .missing_items
                    .iter()
                    .map(|item| item.code.clone())
                    .collect::<Vec<_>>()
            }),
        ));
    }

    // ⑤ 断点续跑判定（改动三）：命中可续跑 checkpoint → 续既有本地 run（冷重连 ACP session，
    //    prompt=None 纯续跑，沿用既有模型/模式）；续跑失败或无可续 checkpoint → 落下面的 Fresh 分支。
    //    决策依据：D1=纯续跑(prompt=None)、D2=仅 is_run_continuable 时续（不主动 pause-then-resume）。
    //
    //    判定前等待启动恢复管线完成（P2）：work_dir 定点自愈在 spawn_blocking 管线内异步执行，
    //    未完成时 checkpoint 指向的孤儿 run 仍是 stale Running（is_run_continuable=false）→ 误落 Fresh。
    //    仅 resume 判定等待；恢复失败/超时/关闭按 best-effort 继续（不劣于无等待的旧语义）。
    let recovery = state.runtime_recovery();
    let gate = tauri::async_runtime::spawn_blocking(move || {
        recovery.wait_for_startup_accepting(MULTICA_RESUME_STARTUP_GATE_TIMEOUT)
    })
    .await
    .map_err(|_| CommandErrorVm::new("app.task-join-failed", serde_json::json!({})))?;
    if let Err(error) = gate {
        warn!(
            task = %remote_task_id,
            code = error.code(),
            "multica resume: startup recovery gate not open (proceed best-effort)"
        );
    }
    let runtime_id = scope.runtime.clone();
    // The exact remote checkpoint proves redelivery even if this run must fall back to fresh.
    let prior_remote = app_state
        .remote_task_conversations
        .as_ref()
        .is_some_and(|m| m.contains_key(&remote_task_id));
    let (task, reservation) = scope
        .claim_queued(&client, expected_issue_id.0.as_deref())
        .await
        .map_err(|e| {
            if matches!(e, MulticaError::TokenInvalid(_)) {
                crate::multica::loop_::observe_token_invalid(&app_handle, binding_generation);
            }
            command_error(e.into())
        })?;
    let joined_error = |_| CommandErrorVm::new("app.task-join-failed", serde_json::json!({}));
    let err = |e: MulticaError| command_error(e.into());
    let free = TaskRunCheck::Launching(task.issue_id.as_deref());
    // Blocking workers need the captured claim, never a freshly discovered binding/runtime.
    let worker_authority = || {
        (
            workspace_id.clone(),
            remote_task_id.clone(),
            runtime_id.clone(),
            task.issue_id.clone(),
        )
    };
    let local_result: CommandResult<_> = async {
        if let (ResumeDecision::Resume { local_task_id, local_run_id }, from_parent, checkpoint_project) =
            classify_resume(&global_app, &app, &workspace_path, &task, &workspace_id, &runtime_id)
        {
            let run_mode = resumed_run_mode(&app.paths.task_dir(&local_task_id), &input.run_mode);
            let resume_app = app.clone_for_background();
            let project_id = resolved_project_id.clone();
            let transcript_app = app_handle.clone();
            let (workspace, remote, runtime, issue) = worker_authority();
            let retry_parent = task.parent_task_id.clone().filter(|p| p != &remote);
            scope.check(free).map_err(err)?;
            let resumed = tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<_> {
                let local_owner = LocalStartReservation::acquire(&project_id, &local_task_id, &local_run_id)?;
                let admission = resume_transcript_source(
                    checkpoint_project.as_deref(), &project_id, &resume_app.paths, &local_task_id, &local_run_id,
                ).map(|(project, initial)| {
                    use crate::multica::transcript::UsageClaim;
                    let usage = if from_parent {
                        UsageClaim::Reused(crate::multica::transcript::resume_usage_boundary(
                            &resume_app.paths.run_dir(&local_task_id, &local_run_id),
                            resume_app.resume_usage_attempt_dirs(&local_task_id, &local_run_id),
                        ))
                    } else if retry_parent.is_some() {
                        UsageClaim::Reused(None)
                    } else {
                        UsageClaim::Fresh
                    };
                    crate::multica::transcript::admit_run(
                        &transcript_app, binding_generation, project, &remote, &local_task_id,
                        &local_run_id, initial.as_deref(), usage, retry_parent.as_deref(), prior_remote || !from_parent,
                    )
                }).transpose()?.flatten();
                let producer = remote_producer_callbacks(claim_producer(&resume_app, admission.is_some()), &transcript_app);
                let sync = transcript_app.state::<crate::multica::loop_::WorkspaceSync>();
                let shared = transcript_app.state::<SharedMulticaState>();
                let claim = TaskExecutionScope { sync: &sync, shared: &shared, generation: binding_generation, workspace: &workspace, task: &remote, runtime };
                let delivery = producer.lifecycle_bus.transcript_delivery();
                let (run, reporter) = claim.launch_reserved(issue.as_deref(), || {
                    crate::multica::transcript::launch_pending_start(admission, || {
                        producer.with_remote_execution().run_continue_background(&local_task_id, &local_run_id, None, None)
                    })
                })?;
                Ok((ConversationRunLocatorVm {
                    project_id, task_id: local_task_id, task_uuid: run.task_uuid, run_id: local_run_id,
                }, run.uuid, delivery, reporter, local_owner))
            }).await.map_err(joined_error)?;
            match resumed {
                Ok((locator, run_uuid, delivery, reporter, local_owner)) => {
                    let source = if from_parent { task.parent_task_id.clone() } else { Some(task.id.clone()) };
                    return Ok((locator, run_uuid, run_mode, source, delivery, reporter, Some(local_owner)));
                }
                Err(error) if error.downcast_ref::<MulticaError>().is_some() => return Err(command_error(error)),
                Err(error) => warn!(task = %remote_task_id, %error, "multica resume failed; falling back to fresh"),
            }
        }
        scope.check(free).map_err(err)?;
        let mut used_attachment_names = input
            .attachment_paths
            .iter()
            .flatten()
            .filter_map(|path| {
                std::path::Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_string)
            })
            .collect::<HashSet<_>>();
        let staging = stage_issue_attachments(
            &client,
            &task,
            &excluded_attachment_ids,
            &mut used_attachment_names,
        ).await.map_err(err)?;
        let cleanup_staging = || {
            if let Some(dir) = &staging.dir && let Err(error) = std::fs::remove_dir_all(dir) {
                warn!(%error, dir = %dir.display(), "multica attachment staging cleanup failed");
            }
        };
        if let Err(error) = scope.check(free) {
            cleanup_staging();
            return Err(err(error));
        }
        if !staging.paths.is_empty() {
            input
                .attachment_paths
                .get_or_insert_with(Vec::new)
                .extend(staging.paths.iter().cloned());
        }
        // 远程任务上下文隐式注入（原 ③ 处移此）：完成输出协议块（**direct 模式** + issue 关联，
        // M5-cg 收敛——编排形态的协议按节点身份在装配时注入，任务级冻结段不再承载）+ 附件软失败
        // 清单块（有失败才渲染）。claim 时刻数据即执行依据（multica 设计：领取即定版），前端不
        // 感知该字段。run_mode 与 ActiveRemoteRun 快照同源（下方 register 同字段）。
        input.first_prompt_hidden_sections = remote_task_hidden_section(
            &task,
            context.config.desktop_language,
            &staging.failures,
            &input.run_mode,
        )
        .map(|section| vec![section]);


        let run_mode = input.run_mode.clone();
        let fresh_app = app.clone_for_background().with_remote_execution();
        let transcript_app = app_handle.clone();
        let (workspace, remote, runtime, issue) = worker_authority();
        let launch = tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<_> {
            let mut delivery = TranscriptDelivery::LocalOnly;
            let mut reporter = None;
            let mut local_owner = None;
            let created = launch_conversation_run(&fresh_app, &input, |task_id, prepared| {
                local_owner = Some(LocalStartReservation::acquire(&input.project_id, task_id, &prepared.run().id)?);
                let admission = crate::multica::transcript::admit_run(
                    &transcript_app, binding_generation, &input.project_id, &remote,
                    task_id, &prepared.run().id, Some(&input.content),
                    crate::multica::transcript::UsageClaim::Fresh, None, prior_remote,
                )?;
                let producer = remote_producer_callbacks(claim_producer(&fresh_app, admission.is_some()), &transcript_app);
                delivery = producer.lifecycle_bus.transcript_delivery();
                let sync = transcript_app.state::<crate::multica::loop_::WorkspaceSync>();
                let shared = transcript_app.state::<SharedMulticaState>();
                let claim = TaskExecutionScope { sync: &sync, shared: &shared, generation: binding_generation, workspace: &workspace, task: &remote, runtime };
                let (run, pending) = claim.launch_reserved(issue.as_deref(), || {
                    crate::multica::transcript::launch_pending_start(admission, || {
                        producer.launch_prepared_run_background(task_id, prepared.accept())
                    })
                })?;
                reporter = pending;
                Ok(run)
            })?;
            Ok((ConversationRunLocatorVm {
                project_id: input.project_id, task_id: created.task_id,
                task_uuid: created.task_uuid, run_id: created.run.id,
            }, created.run.uuid, delivery, reporter, local_owner))
        }).await;
        cleanup_staging();
        let (locator, run_uuid, delivery, reporter, local_owner) = launch.map_err(joined_error)?.map_err(command_error)?;
        Ok((locator, run_uuid, run_mode, None, delivery, reporter, local_owner))
    }.await;
    let (
        locator,
        run_uuid,
        run_mode,
        resume_source,
        transcript_delivery,
        mut reporter,
        _local_owner,
    ) = match local_result {
        Ok(value) => value,
        Err(error) => {
            release_after_run_start_failure(&client, &runtime_id, &remote_task_id).await;
            return Err(error);
        }
    };
    let (local_task, local_run) = (&locator.task_id, &locator.run_id);
    let resumed = resume_source.is_some();
    let expected = RemoteTaskConversation {
        local_task_id: local_task.clone(),
        local_run_id: local_run.clone(),
        session_id: None,
        work_dir: Some(workspace_path.clone()),
        owner: retry_owner(
            &context.config,
            &workspace_id,
            &runtime_id,
            &task,
            &locator.project_id,
            locator.task_uuid.as_deref(),
            run_uuid.as_deref(),
        ),
    };
    let register = || -> anyhow::Result<()> {
        let _binding = sync.current_binding(binding_generation)?;
        scope.checked_state(free)?.register_active_run(
            &remote_task_id,
            ActiveRemoteRun {
                transcript_delivery,
                workspace_id: workspace_id.clone(),
                local_project_id: resolved_project_id.clone(),
                local_task_id: local_task.clone(),
                local_run_id: local_run.clone(),
                issue_id: task.issue_id.clone(),
                title: task.title.clone(),
                started_at: chrono::Utc::now().to_rfc3339(),
                issue_kind: task.issue_kind.clone(),
                run_mode,
                dpms_required: task.dpms_required == Some(true),
                claim_system_story_id: task.system_story_id,
                confirmed_dpms_report: None,
                rejected_dpms_report: None,
            },
        );
        Ok(())
    };
    // A late cleanup may stop only its concrete local run, never a new binding's same-ID task.
    let stop_local = |reporter: Option<crate::multica::transcript::ClaimAdmission>| {
        if let Ok(mut guard) = shared.lock() {
            if guard.active_runs.get(&remote_task_id).is_some_and(|r| {
                r.workspace_id == workspace_id
                    && r.local_project_id == resolved_project_id
                    && &r.local_task_id == local_task
                    && &r.local_run_id == local_run
            }) {
                guard.drop_active_run(&remote_task_id);
            }
        }
        // Revoke producer admission before stopping locally: pause/cancel can emit late boundaries.
        if let Some(claim) = &reporter {
            claim.reject_start();
        }
        let _ = app.run_pause(local_task, local_run, PauseReason::ProcessInterrupted);
        app.cancel_active_acp_attempts_for_run_best_effort(local_task, local_run);
    };
    if let Err(error) = register() {
        stop_local(reporter);
        release_after_run_start_failure(&client, &runtime_id, &remote_task_id).await;
        return Err(command_error(error));
    }
    // Keep the original task/issue reservation through terminal acknowledgement or rollback.
    // In particular, dropping the active row during compensation must not reopen this slot.
    let checkpoint = {
        let app_handle = app_handle.clone();
        let global_app = global_app.clone_for_background();
        let workspace_app = app.clone_for_background();
        let project_id = resolved_project_id.clone();
        let source = resume_source.clone();
        let checkpoint = expected.clone();
        let story_id = task.system_story_id;
        let remote_task_id = remote_task_id.clone();
        let local_task = local_task.clone();
        tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<()> {
            let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
            let _binding = sync.current_binding(binding_generation)?;
            let saved = global_app.with_state(|state| {
                let map = state
                    .remote_task_conversations
                    .get_or_insert_with(Default::default);
                match source {
                    None => {
                        map.insert(remote_task_id, checkpoint);
                        (true, true)
                    }
                    Some(id) if id == remote_task_id => (
                        false,
                        map.get(&id)
                            .is_some_and(|live| same_checkpoint(live, &checkpoint)),
                    ),
                    Some(parent) => {
                        let moved =
                            migrate_resume_index_map(map, &parent, &remote_task_id, &checkpoint);
                        (moved, moved)
                    }
                }
            })?;
            if !saved {
                return Err(MulticaError::ClaimConflict.into());
            }
            drop(_binding);
            if !resumed && let Some(story_id) = story_id {
                seed_dpms_story_memory(&workspace_app, &project_id, &local_task, story_id);
            }
            Ok(())
        })
        .await
        .map_err(joined_error)
        .and_then(|result| result.map_err(command_error))
    };
    if let Err(error) = checkpoint {
        stop_local(reporter);
        release_after_run_start_failure(&client, &runtime_id, &remote_task_id).await;
        return Err(error);
    }
    // Undo only the checkpoint mutation committed by this launch. Literal resumes made none.
    let teardown = |reporter| {
        stop_local(reporter);
        if resume_source.as_deref() == Some(remote_task_id.as_str()) {
            return;
        }
        let _ = global_app.with_state(|state| {
            let changed = state.remote_task_conversations.as_mut().is_some_and(|map| {
                if let Some(source) = &resume_source {
                    return migrate_resume_index_map(map, &remote_task_id, source, &expected);
                }
                if map
                    .get(&remote_task_id)
                    .is_some_and(|c| same_checkpoint(c, &expected))
                {
                    map.remove(&remote_task_id);
                    return true;
                }
                false
            });
            (changed, ())
        });
    };
    info!(task = %remote_task_id, issue = task.issue_id.as_deref().unwrap_or(""), resumed, dpms_required = task.dpms_required == Some(true), system_story_id = ?task.system_story_id, "multica claim snapshot: DPMS write-back conditions fixed at claim");
    if let Err(error) = scope.check(TaskRunCheck::Registered {
        local_task,
        local_run,
    }) {
        teardown(reporter);
        release_after_run_start_failure(&client, &runtime_id, &remote_task_id).await;
        return Err(err(error));
    }
    let started = client.start_task(&remote_task_id, false).await;
    let action = if started.is_ok() {
        StartFailureAction::Continue
    } else {
        // The original ambiguous POST must be settled even if its binding was replaced.
        decide_start_failure_action(
            client
                .get_task_status(&remote_task_id)
                .await
                .ok()
                .as_deref(),
        )
    };
    let current = sync
        .current_binding(binding_generation)
        .and_then(|_binding| {
            let _state = scope.checked_state(TaskRunCheck::Bound)?;
            if matches!(
                action,
                StartFailureAction::Continue | StartFailureAction::Completed
            ) && let Some(claim) = reporter.take()
            {
                claim.commit();
            }
            Ok(())
        });
    let result = match action {
        StartFailureAction::Completed | StartFailureAction::Continue if current.is_ok() => {
            Ok(RemoteConversationStartVm::Confirmed(locator))
        }
        StartFailureAction::Completed => Err(err(current.unwrap_err())),
        StartFailureAction::Terminate => {
            teardown(reporter);
            fail_after_run_start_failure(&client, &remote_task_id).await;
            // Compensation is best effort, not evidence of either the POST or the final state.
            // Recheck the binding after the terminal retries before exposing the local record.
            let visible_locator = scope.check(TaskRunCheck::Bound).ok().map(|()| locator);
            Ok(RemoteConversationStartVm::Unknown(visible_locator))
        }
        other @ (StartFailureAction::RollbackRelease | StartFailureAction::Continue) => {
            teardown(reporter);
            if other == StartFailureAction::RollbackRelease {
                release_after_run_start_failure(&client, &runtime_id, &remote_task_id).await;
            } else {
                // Acknowledged start on a replaced binding: retire the original remote run.
                fail_after_run_start_failure(&client, &remote_task_id).await;
            }
            Err(err(current
                .err()
                .or_else(|| started.err())
                .expect("start or scope failed")))
        }
    };
    drop(reservation);
    crate::multica::bridge::emit_remote_tasks_updated(&app_handle);
    result
}

fn history_lock_error<T>(err: std::sync::TryLockError<T>) -> CommandErrorVm {
    match err {
        std::sync::TryLockError::WouldBlock => command_error(MulticaError::HistoryBusy.into()),
        std::sync::TryLockError::Poisoned(_) => lock_error(),
    }
}

/// 移出终态行的「最近完成」历史条目（`remote_completed_tasks`，真删除）。
///
/// 终态行的唯一数据源是本地历史（服务端不回传终态），视图过滤无法阻止刷新「复活」；
/// pending/running 行不经此命令（pending 每次从服务端拉取，服务端删除自然消失）。
/// 不存在时幂等成功（用户意图「不在列表」已满足）；删除后广播任务列表刷新（同步侧栏等视图）。
#[tauri::command]
pub async fn remove_remote_completed_task<R: tauri::Runtime>(
    app_handle: AppHandle<R>,
    remote_task_id: String,
    workspace_id: String,
    binding_generation: u64,
    locator: ConversationRunLocatorVm,
    origin: String,
) -> CommandResult<bool> {
    let worker = app_handle.clone();
    let event = serde_json::json!({ "origin": origin, "historyWorkspaceId": workspace_id });
    let removed = tauri::async_runtime::spawn_blocking(move || -> CommandResult<bool> {
        let desktop = worker.state::<DesktopState>();
        let app = desktop.context().map_err(command_error)?.app();
        // Rebinding cleanup uses this same state.json transaction. Check the owner AFTER
        // loading the file; never wait for a binding writer while holding the file lock.
        app.with_state(|state_cfg| {
            let mut remove = || -> CommandResult<bool> {
                let sync = worker.state::<crate::multica::loop_::WorkspaceSync>();
                let binding = sync.try_binding().map_err(history_lock_error)?;
                if *binding != binding_generation {
                    return Err(command_error(MulticaError::ConnectCancelled.into()));
                }
                let permitted = desktop
                    .try_read_config(|config| {
                        config
                            .desktop_multica_pat
                            .as_deref()
                            .is_some_and(|pat| !pat.trim().is_empty())
                            && selected_workspace(config) == Some(&workspace_id)
                    })
                    .map_err(command_error)?
                    .ok_or_else(|| command_error(MulticaError::HistoryBusy.into()))?;
                let shared = worker.state::<SharedMulticaState>();
                let guard = shared.try_lock().map_err(history_lock_error)?;
                if !permitted
                    || guard.auth_invalidated
                    || guard
                        .board_access
                        .is_inaccessible(binding_generation, &workspace_id)
                {
                    return Err(command_error(MulticaError::NotConfigured.into()));
                }
                Ok(crate::multica::bridge::remove_completed_task_entry(
                    state_cfg,
                    &workspace_id,
                    &remote_task_id,
                    (&locator.project_id, &locator.task_id, &locator.run_id),
                    worker
                        .try_state::<crate::multica::transcript::TranscriptRegistry>()
                        .as_deref(),
                ))
            };
            let result = remove();
            (matches!(result, Ok(true)), result)
        })
        .map_err(command_error)?
    })
    .await
    .map_err(|e| command_error(e.into()))??;
    if removed {
        let _ = tauri::Emitter::emit(
            &app_handle,
            crate::remote::REMOTE_TASKS_UPDATED_EVENT,
            event,
        );
    }
    Ok(removed)
}

/// 决策字符串（前端 → 命令）与 [`UpstreamPullDecision`] 的字面量约定。
const UPSTREAM_DECISION_RETRY: &str = "retry";
const UPSTREAM_DECISION_MANUAL: &str = "manual";
const UPSTREAM_DECISION_SKIP: &str = "skip";

/// 上游拉取决策（M5-ch 决策点）：拉取解析器首拉空值发 pending 事件后，用户三选一的
/// 提交端——写入决策槽并唤醒等待中的 resolve（`retry` 恢复轮询 / `manual` 用用户提供文本
/// / `skip` 跳过拉取直接继续）。
///
/// `task_id`/`node_id` 与 pending 事件载荷一致（node_id 为引擎节点 display id）。决策迟到
/// （resolve 已收口或 run 已终态）→ 结构化错误 `multica.upstream-pull-not-pending`（前端
/// 通常已随 settled 事件关弹窗，此为竞态兜底）。载荷非法（manual 空文本 / 未知字面量）→
/// `multica.upstream-pull-invalid-decision`（槽未写入、等待方仍在，前端保留卡片重选）。
#[tauri::command]
pub async fn decide_upstream_pull(
    shared: State<'_, SharedMulticaState>,
    task_id: String,
    node_id: String,
    decision: String,
    manual_text: Option<String>,
) -> CommandResult<()> {
    let decision = match decision.as_str() {
        UPSTREAM_DECISION_RETRY => UpstreamPullDecision::Retry,
        UPSTREAM_DECISION_SKIP => UpstreamPullDecision::Skip,
        UPSTREAM_DECISION_MANUAL => {
            // manual 必须携带非空文本（trim 后）；空文本前端已禁提交，此处兜底拒绝。
            // 校验失败用 invalid-decision（≠ not-pending）：槽未写入、等待方仍在——前端
            // 按 not-pending 会幂等收卡，静默丢掉等待中的拉取决策。
            let text = manual_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(MulticaError::UpstreamPullInvalidDecision)
                .map_err(|e| command_error(e.into()))?;
            UpstreamPullDecision::Manual(text.to_string())
        }
        // 未知决策字面量：不改槽（防手滑毁掉等待中的拉取），直接报错（invalid-decision，
        // 前端保留卡片重选）。
        other => {
            warn!(task = %task_id, node = %node_id, decision = %other, "multica decide_upstream_pull: unknown decision literal");
            return Err(command_error(
                MulticaError::UpstreamPullInvalidDecision.into(),
            ));
        }
    };
    // 锁中毒 → runtime-offline（统一锁策略 #9：状态不可用、可重试；不折叠网络域错误）。
    let mut guard = crate::multica::state::MulticaRuntimeState::lock_degraded(&shared)
        .ok_or(MulticaError::RuntimeOffline)
        .map_err(|e| command_error(e.into()))?;
    // task_id → 在飞 run → run 级键（决策槽键含 local_run_id，不直接用 task_id）。
    let Some((_, run)) = guard.find_active_run_by_task(&task_id) else {
        return Err(command_error(MulticaError::UpstreamPullNotPending.into()));
    };
    // 锁内写决策取 notify，锁外 notify_one 唤醒 select 等待方（resolve 持锁仅短临界区）。
    let Some(notify) = guard.decide_upstream_pull(&run.local_run_id, &node_id, decision) else {
        return Err(command_error(MulticaError::UpstreamPullNotPending.into()));
    };
    drop(guard);
    notify.notify_one();
    info!(task = %task_id, node = %node_id, "multica upstream pull decision submitted");
    Ok(())
}

/// 待决上游拉取槽列表（M5-cj 卡片水合）：重进会话后恢复决策卡片/等待态的数据源。
///
/// 输入是本地任务 display id（前端对话归属键），run 内的槽按 `list_upstream_pull_pendings`
/// 枚举；无在飞 run（任务已终态 / 普通本地会话）→ 空列表（常态出口，不报错）——终态时
/// `drop_active_run` 已清全部槽，空列表与「无待决」一致。
#[tauri::command]
pub async fn list_upstream_pull_pendings(
    shared: State<'_, SharedMulticaState>,
    task_id: String,
) -> CommandResult<Vec<MulticaUpstreamPullPendingVm>> {
    // 锁中毒 → runtime-offline（统一锁策略 #9，同 decide_upstream_pull）。
    let guard = crate::multica::state::MulticaRuntimeState::lock_degraded(&shared)
        .ok_or(MulticaError::RuntimeOffline)
        .map_err(|e| command_error(e.into()))?;
    // task_id → 在飞 run → run 级槽枚举（与 decide_upstream_pull 同一归属口径）。
    let Some((_, run)) = guard.find_active_run_by_task(&task_id) else {
        return Ok(Vec::new());
    };
    let pendings = guard
        .list_upstream_pull_pendings(&run.local_run_id)
        .into_iter()
        .map(|row| MulticaUpstreamPullPendingVm {
            task_id: task_id.clone(),
            run_id: run.local_run_id.clone(),
            node_id: row.node_id,
            parent_issue_id: row.parent_issue_id,
            task_title: run.title.clone(),
            retried: row.retried,
        })
        .collect();
    Ok(pendings)
}

/// Non-idempotent issue enqueue: a POST never owns or starts a local task.
#[tauri::command]
pub async fn rerun_remote_issue<R: tauri::Runtime>(
    state: State<'_, DesktopState>,
    app_handle: AppHandle<R>,
    shared: State<'_, SharedMulticaState>,
    workspace_id: String,
    issue_id: String,
    binding_generation: u64,
    origin: Option<String>,
    expected_runtime_id: String,
) -> CommandResult<String> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let client = {
        let _binding = sync
            .current_binding(binding_generation)
            .map_err(|e| command_error(e.into()))?;
        let config = state.context().map_err(command_error)?.config;
        let client = reader(&config).map_err(|e| command_error(e.into()))?;
        let mut guard = shared.lock().map_err(|_| lock_error())?;
        if expected_runtime_id.is_empty()
            || guard.runtime_id(&workspace_id) != Some(expected_runtime_id.as_str())
        {
            return Err(command_error(MulticaError::RuntimeOffline.into()));
        }
        if guard.auth_invalidated
            || selected_workspace(&config) != Some(&workspace_id)
            || guard
                .launching_tasks
                .iter()
                .any(|((generation, workspace, _), issue)| {
                    *generation == binding_generation
                        && workspace == &workspace_id
                        && crate::multica::vm::normalized_issue_ref(issue.as_deref())
                            == Some(issue_id.as_str())
                })
            || guard.active_runs.values().any(|r| {
                r.workspace_id == workspace_id
                    && crate::multica::vm::normalized_issue_ref(r.issue_id.as_deref())
                        == Some(issue_id.as_str())
            })
        {
            return Err(command_error(MulticaError::ClaimConflict.into()));
        }
        guard
            .board_access
            .reserve(binding_generation, &workspace_id, &issue_id)
            .map_err(|e| command_error(e.into()))?;
        client
    };
    let response = client.rerun_issue(&issue_id).await;
    // Always settle the original reservation. Only a still-authorized original scope
    // may receive a task ID; a late 202 is not an unknown enqueue outcome.
    let response = {
        let binding = sync.current_binding(binding_generation);
        let selected = binding.is_ok()
            && state.context().is_ok_and(|ctx| {
                selected_workspace(&ctx.config) == Some(workspace_id.as_str())
                    && get_pat(&ctx.config).is_some()
            });
        if let Ok(mut guard) = shared.lock() {
            let deliver = selected
                && !guard.auth_invalidated
                && !guard
                    .board_access
                    .is_inaccessible(binding_generation, &workspace_id)
                && guard.runtime_id(&workspace_id) == Some(expected_runtime_id.as_str());
            let receipt = guard.board_access.finish_rerun(
                binding_generation,
                &workspace_id,
                &issue_id,
                response,
            );
            if deliver {
                receipt
            } else {
                receipt.and(Err(MulticaError::RerunAcceptedUnlinked))
            }
        } else {
            response.and(Err(MulticaError::RerunAcceptedUnlinked))
        }
    };
    if matches!(response, Err(MulticaError::TokenInvalid(_))) {
        crate::multica::loop_::observe_token_invalid(&app_handle, binding_generation);
    }
    let _ = tauri::Emitter::emit(
        &app_handle,
        crate::remote::REMOTE_TASKS_UPDATED_EVENT,
        origin,
    );
    response.map_err(|e| command_error(e.into()))
}

// ===== M3.5 / M5-c：multica workspace 绑定 CRUD（开发设计 2.2.1 / 2.5）=====
//
// 一个 multica workspace 只绑定一个执行 provider（绑定后不可变）；**本地工作目录不在工作区级
// 绑定**，推迟到每次任务执行时由用户在 composer 下拉选定，并随任务生命周期落到任务级结构体
// （`ActiveRemoteRun` / `RemoteCompletedTask`，见 Multica远程任务管理设计 §3）。故此处不再派生
// project_id、不再落 conversation_workspaces 条目。

/// 设当前活跃 multica workspace（纯视图切换，不触发 register--register 由 loop 全量/增量处理）。
#[tauri::command]
pub fn set_active_multica_workspace(
    state: State<'_, DesktopState>,
    app_handle: AppHandle,
    workspace_id: String,
) -> CommandResult<MulticaSettingsVm> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let _binding = sync.binding().map_err(|e| command_error(e.into()))?;
    let context = state.context().map_err(command_error)?;
    let app = context.app();
    let mut settings = app.load_settings().map_err(command_error)?;
    if !settings
        .desktop_multica_workspaces
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .any(|w| w.id == workspace_id)
    {
        return Err(CommandErrorVm::new(
            "multica.workspace-not-found",
            serde_json::json!({ "workspaceId": workspace_id }),
        ));
    }
    settings.desktop_multica_active_workspace_id = Some(workspace_id.clone());
    app.save_settings(&settings).map_err(command_error)?;
    state
        .update_settings_config(&settings)
        .map_err(command_error)?;
    app_handle
        .state::<SharedMulticaState>()
        .lock()
        .map_err(|_| lock_error())?
        .board_access
        .active_workspace_selected(
            *_binding,
            selected_workspace(&context.config),
            &workspace_id,
        );
    // 只保存当前选择，不改变成员资格或连接；调用方已按选定 ID 读取看板。
    let updated_context = state.context().map_err(command_error)?;
    Ok(multica_settings(&updated_context.config))
}

// ===== SKILL 同步：「从 Multica 同步」拉取落库（设计 §5-§6）=====

/// 「从 Multica 同步」列表（设计 §5.1）：远端 workspace skills + 本地全局自有库**一次性**扫描，
/// 逐项标记 `local_state`（"new" 默认勾选 / "exists" 同步将覆盖默认不勾选）。
///
/// 列表阶段不预取详情/文件（无 N+1）：文件数判空推迟到拉取落库时逐项做（设计 §5.3）。
/// 命令级失败（未连接 / 网络错误）走 `multica.*` 错误码，前端引导连接或提示重载。
#[tauri::command]
pub async fn list_remote_skills(
    state: State<'_, DesktopState>,
    workspace_id: String,
) -> CommandResult<Vec<MulticaSkillListItemVm>> {
    let context = state.context().map_err(command_error)?;
    if !multica_settings(&context.config).connected {
        return Err(command_error(MulticaError::NotConfigured.into()));
    }
    let base_url = multica_base_url(&context.config).unwrap_or_default();
    let pat = get_pat(&context.config).unwrap_or_default();
    let client = MulticaClient::new(base_url, Some(pat)).map_err(|e| command_error(e.into()))?;

    let remote = client
        .list_remote_skills(&workspace_id)
        .await
        .map_err(|e| command_error(e.into()))?;

    let local = tauri::async_runtime::spawn_blocking(|| {
        gold_band::skill::owned_global_skill_dirs(|| false)
    })
    .await
    .map_err(|_| CommandErrorVm::new("app.task-join-failed", serde_json::json!({})))?;

    Ok(remote
        .into_iter()
        .map(|s| {
            let dir_name = multica_skill_dir_name(&s.name, &s.id);
            let exists = local.contains_key(&dir_name);
            MulticaSkillListItemVm {
                id: s.id,
                name: s.name,
                description: s.description,
                local_state: if exists { "exists" } else { "new" },
                updated_at: s.updated_at,
            }
        })
        .collect())
}

/// 「从 Multica 同步」卡片预览详情：远端 skill 的名称/描述/正文（渐进加载——列表阶段
/// 不取详情，点开卡片才按 id 取一次，前端会话内按 id 缓存）。
///
/// `content` 返回**剥离 frontmatter 后的正文**：名称/描述已由元信息区承载，正文只给
/// 用户要读的内容。判别式与 [`assemble_pulled_skill_md`] 同源——`---` 开头且能解析出
/// 闭合 frontmatter 与至少一个有效字段才剥，防水平分割线误判。
#[tauri::command]
pub async fn get_remote_skill_detail(
    state: State<'_, DesktopState>,
    workspace_id: String,
    skill_id: String,
) -> CommandResult<MulticaSkillDetailVm> {
    let context = state.context().map_err(command_error)?;
    if !multica_settings(&context.config).connected {
        return Err(command_error(MulticaError::NotConfigured.into()));
    }
    let base_url = multica_base_url(&context.config).unwrap_or_default();
    let pat = get_pat(&context.config).unwrap_or_default();
    let client = MulticaClient::new(base_url, Some(pat)).map_err(|e| command_error(e.into()))?;
    let detail = client
        .get_remote_skill(&workspace_id, &skill_id)
        .await
        .map_err(|e| command_error(e.into()))?;
    Ok(MulticaSkillDetailVm {
        id: detail.id,
        name: detail.name,
        description: detail.description,
        content: remote_skill_preview_body(&detail.content),
    })
}

/// 预览正文剥离（纯函数）：`---` 开头且能解析出闭合 frontmatter 与至少一个有效字段 →
/// 返回 body；其余（含水平分割线开头、零字段 frontmatter、解析失败）原样返回。
fn remote_skill_preview_body(content: &str) -> String {
    match parse_optional_frontmatter_document(content).ok() {
        Some(doc) if !doc.fields.is_empty() => doc.body,
        _ => content.to_string(),
    }
}

/// 「从 Multica 同步」拉取落库（设计 §5.3-§5.4）：逐项 详情 → 支撑文件（含正文）→ 清洗目录名 →
/// 批内重名判定 → [`SkillManager::write_bundle_instance`] 落全局自有库（SKILL.md + 支撑文件
/// 整目录镜像写入，覆盖时远端为权威事实源）。
///
/// 逐项独立成败（per-item report，单项失败不阻断批次）：
/// - 404 → skipped `multica.skill.not-found`（远端已删）；
/// - 批内清洗后同名（含前项 created 造成的同名）→ skipped `multica.skill.name-collision`；
/// - 网络类失败 → failed `multica.remote-error`；
/// - 本地落库失败（含 bundle 尺寸/路径契约超限）→ failed 且 reason 透传原始错误文本（诊断用）。
///
/// exists 判定基于**批前**扫描 + `seen` 集合：同批先 created 的目录名会被 seen 捕获为
/// name-collision，不会误判 overwritten。落库后统一刷新 agent 命令目录（与 `write_skill` 同款）。
///
/// 登记后经本次 IPC 通道确认并报告逐项进度。扫描和网络准备可取消；已经开始的
/// bundle 写入等待真实结果，未安装项入报告为 skipped，已安装项不回滚。
#[tauri::command]
pub async fn pull_remote_skills(
    app_handle: AppHandle,
    state: State<'_, DesktopState>,
    pull_cancel: State<'_, MulticaSkillPullCancel>,
    workspace_id: String,
    skill_ids: Vec<String>,
    events: tauri::ipc::Channel<SkillPullEvent>,
) -> CommandResult<MulticaPullReportVm> {
    let context = state.context().map_err(command_error)?;
    if !multica_settings(&context.config).connected {
        return Err(command_error(MulticaError::NotConfigured.into()));
    }
    let base_url = multica_base_url(&context.config).unwrap_or_default();
    let pat = get_pat(&context.config).unwrap_or_default();
    let client = MulticaClient::new(base_url, Some(pat)).map_err(|e| command_error(e.into()))?;

    let scan = |token: tokio_util::sync::CancellationToken| async move {
        tauri::async_runtime::spawn_blocking(move || {
            gold_band::skill::owned_global_skill_dirs(|| token.is_cancelled())
        })
        .await
        .map_err(|_| CommandErrorVm::new("app.task-join-failed", serde_json::json!({})))
    };
    let mut seen = HashSet::new();
    let report = pull_cancel
        .run(
            skill_ids,
            scan,
            |skill_id| {
                let (client, workspace_id) = (&client, &workspace_id);
                async move {
                let remote_error = |name: &str, error: MulticaError| match error {
                    MulticaError::TaskNotFound => {
                        skipped_result(&skill_id, name, "multica.skill.not-found")
                    }
                    error => {
                        warn!(skill = %skill_id, %error, "multica pull: read remote bundle failed");
                        failed_result(&skill_id, name, "multica.remote-error")
                    }
                };
                let detail = client
                    .get_remote_skill(workspace_id, &skill_id)
                    .await
                    .map_err(|error| remote_error(&skill_id, error))?;
                let files = client
                    .get_remote_skill_files(workspace_id, &skill_id)
                    .await
                    .map_err(|error| remote_error(&detail.name, error))?;
                Ok((detail, files))
                }
            },
            |global, skill_id, (detail, files)| {
                let dir_name = multica_skill_dir_name(&detail.name, &skill_id);
                let duplicate = !seen.insert(dir_name.clone());
                let write_dir = global.get(&dir_name).cloned();
                let exists = write_dir.is_some();
                let write_app = context.app();
                async move {
                    if duplicate { return skipped_result(&skill_id, &detail.name, "multica.skill.name-collision"); }
                    let name = detail.name.clone();
                    let write = tauri::async_runtime::spawn_blocking(move || {
                        let content = assemble_pulled_skill_md(
                            &detail.name,
                            &detail.description,
                            &detail.content,
                        );
                        let support_files: Vec<_> =
                            files.into_iter().map(|f| (f.path, f.content)).collect();
                        write_app.skill_manager().write_bundle_instance(
                            if exists { &detail.name } else { &dir_name },
                            gold_band::config::SkillSource::Global,
                            &content,
                            &support_files,
                            None,
                            write_dir.as_deref(),
                            None,
                        )
                    })
                    .await;
                    match write {
                        Ok(Ok(_)) => MulticaPullItemResultVm {
                            id: skill_id,
                            name,
                            outcome: if exists { "overwritten" } else { "created" },
                            reason: None,
                        },
                        Ok(Err(error)) => {
                            warn!(skill = %skill_id, %error, "multica pull: write_instance failed");
                            failed_result(&skill_id, &name, &format!("{error:#}"))
                        }
                        Err(_) => failed_result(&skill_id, &name, "app.task-join-failed"),
                    }
                }
            },
            |event| {
                let _ = events.send(event);
            },
        )
        .await?;
    if report
        .results
        .iter()
        .any(|item| matches!(item.outcome, "created" | "overwritten"))
    {
        schedule_agent_command_catalog_refresh(app_handle, context.app().paths.repo_root.clone());
    }
    Ok(report)
}

impl From<SkillPullBusy> for CommandErrorVm {
    fn from(_: SkillPullBusy) -> Self {
        Self::new("multica.skill-pull-busy", serde_json::json!({}))
    }
}

/// 只取消对应登记；重复取消或上一批的迟到请求都是 no-op。
#[tauri::command]
pub fn cancel_remote_skill_pull(
    pull_cancel: State<'_, MulticaSkillPullCancel>,
    registration: u64,
) -> CommandResult<()> {
    pull_cancel.cancel(registration);
    Ok(())
}

/// 逐项报告构造助手：skipped + 结构化原因码（前端 i18n 映射）。
fn skipped_result(id: &str, name: &str, reason: &str) -> MulticaPullItemResultVm {
    MulticaPullItemResultVm {
        id: id.to_string(),
        name: name.to_string(),
        outcome: "skipped",
        reason: Some(reason.to_string()),
    }
}

/// 逐项报告构造助手：failed + 结构化原因码。
fn failed_result(id: &str, name: &str, reason: &str) -> MulticaPullItemResultVm {
    MulticaPullItemResultVm {
        id: id.to_string(),
        name: name.to_string(),
        outcome: "failed",
        reason: Some(reason.to_string()),
    }
}

/// 续跑登记的 `run_mode` 事实源：被续 run 持久化的 canonical `ConversationMetadata.run_mode`
/// （`task_dir/authoring/conversation.json`，与任务实际执行模式一致——`run_continue_background`
/// 不换模式）。读不到（极老任务/元数据损坏）时回退本次请求选定的模式并告警。词表同
/// [`crate::multica::state::REMOTE_RUN_MODE_DIRECT`]（`ConversationRunMode::as_str`）。
fn resumed_run_mode(task_dir: &camino::Utf8Path, fallback: &str) -> String {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RunMode {
        run_mode: String,
    }
    let path = task_dir.join("authoring/conversation.json");
    match gold_band::storage::read_json::<RunMode>(&path) {
        Ok(metadata) => metadata.run_mode,
        Err(error) => {
            warn!(
                task_dir = %task_dir,
                %error,
                "multica resume: persisted run_mode unreadable, falling back to request run_mode"
            );
            fallback.to_string()
        }
    }
}

/// issue 附件中转下载结果（M5-bu）。
#[derive(Debug, Default)]
struct IssueAttachmentStaging {
    /// 中转目录（实际建过才有值；run 创建后 best-effort 清理）。
    dir: Option<std::path::PathBuf>,
    /// 下载成功的文件绝对路径（已消歧文件名，待并入 `input.attachment_paths`）。
    paths: Vec<String>,
    /// 逐文件软失败清单（渲染进首条 prompt 隐式区段，告知 agent 缺失情况）。
    failures: Vec<AttachmentFailure>,
}

/// issue 需求附件中转下载（M5-bu）：claim 响应的 `issue_attachments` 经任务级 mat_ 令牌逐个下载
/// 到系统临时目录（`gold-band-multica-attachments-<task_id>`），供调用方并入原生 attachment 通道。
///
/// 逐文件下载失败为**软失败**（局部失败隔离，state-lifecycle §7：DPMS 同步附件用户不可控，硬失败
/// 会永久阻塞任务）——成功件照常附带、失败件记入清单告知 agent 与用户确认替代来源；仅中转目录
/// 创建失败为硬失败（`AttachmentStageFailed`：本地磁盘满/权限，附件既无法下载也无法交代）。
/// 令牌缺失（server 契约异常，新 server 不发附件或必发令牌）同样按逐件软失败处理，不硬失败。
///
/// 性能契约：空附件列表（绝大多数任务）直接返回，不建目录、不取令牌——零开销；有附件时串行
/// 下载、单次尝试、逐文件 120s 超时（client 常量），流式落盘不进内存。
async fn stage_issue_attachments(
    client: &MulticaClient,
    task: &RemoteTask,
    excluded_attachment_ids: &[String],
    used_names: &mut HashSet<String>,
) -> Result<IssueAttachmentStaging, MulticaError> {
    // claim 是执行清单的唯一来源；详情之后新增的附件不在排除集中，按原顺序保留。
    let excluded: HashSet<_> = excluded_attachment_ids.iter().collect();
    let attachments: Vec<_> = task
        .issue_attachments
        .iter()
        .filter(|a| !excluded.contains(&a.id))
        .collect();
    if attachments.is_empty() {
        info!(
            task_id = %task.id,
            claimed = task.issue_attachments.len(),
            "multica issue attachments: none selected for staging"
        );
        return Ok(IssueAttachmentStaging::default());
    }
    let Some(token) = task.auth_token.as_deref() else {
        warn!(
            task_id = %task.id,
            count = attachments.len(),
            "multica issue attachments skipped: claim response carried no task token"
        );
        return Ok(IssueAttachmentStaging {
            failures: attachments
                .into_iter()
                .map(|a| AttachmentFailure {
                    filename: a.display_name(),
                    reason: "task token missing".into(),
                })
                .collect(),
            ..IssueAttachmentStaging::default()
        });
    };
    // task id 同样来自 server，过一遍非法字符归一（纵深防御，正常为 uuid）。
    let dir = std::env::temp_dir().join(format!(
        "gold-band-multica-attachments-{}",
        sanitize_attachment_filename(&task.id, "task")
    ));
    std::fs::create_dir_all(&dir).map_err(|e| {
        MulticaError::AttachmentStageFailed(format!("create staging dir failed: {e}"))
    })?;
    let mut staging = IssueAttachmentStaging {
        dir: Some(dir.clone()),
        ..IssueAttachmentStaging::default()
    };
    for attachment in attachments {
        // 本地名：先归一（剥路径/非法字符/保留名/限长），再对既有占用名（composer 本地附件
        // basename + 已下载件）消歧——create 侧 fs::copy 按 basename 落 authoring/inputs，同名
        // 会互相覆盖。
        let local_name = disambiguate_attachment_filename(
            &sanitize_attachment_filename(&attachment.filename, &attachment.id),
            used_names,
        );
        let destination = dir.join(&local_name);
        match client
            .download_issue_attachment(&attachment.id, token, &destination)
            .await
        {
            Ok(()) => {
                // 零字节按软失败处理（服务器异常的常见形态；可疑空文件不交给 agent）。
                let len = std::fs::metadata(&destination)
                    .map(|m| m.len())
                    .unwrap_or(0);
                if len == 0 {
                    warn!(
                        task_id = %task.id,
                        attachment_id = %attachment.id,
                        "multica issue attachment download returned empty body"
                    );
                    let _ = std::fs::remove_file(&destination);
                    staging.failures.push(AttachmentFailure {
                        filename: attachment.display_name(),
                        reason: "empty response body".into(),
                    });
                } else {
                    info!(
                        task_id = %task.id,
                        attachment_id = %attachment.id,
                        local_name = %local_name,
                        bytes = len,
                        "multica issue attachment downloaded"
                    );
                    staging
                        .paths
                        .push(destination.to_string_lossy().into_owned());
                }
            }
            Err(error) => {
                warn!(
                    task_id = %task.id,
                    attachment_id = %attachment.id,
                    error = %error,
                    "multica issue attachment download failed"
                );
                staging.failures.push(AttachmentFailure {
                    filename: attachment.display_name(),
                    reason: error.to_string(),
                });
            }
        }
    }
    Ok(staging)
}

/// 附件本地文件名长度上限（按字符计，保扩展名截 stem；server 文件名可能极长）。
const ATTACHMENT_FILENAME_MAX_CHARS: usize = 180;

/// Windows 保留设备名（stem 命中即非法，大小写不敏感；COM1-9 / LPT1-9）。
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 归一 server 提供的附件文件名为安全本地文件名（M5-bu）：剥路径成分（防目录穿越——server 数据
/// 不受信）、替换 Windows 非法字符与控制字符、去尾部点/空格、规避保留设备名、限长保扩展名；
/// 全程清洗后为空回退 fallback（附件 id），仍为空用 "attachment"。唯一性由调用方消歧保证。
fn sanitize_attachment_filename(raw: &str, fallback: &str) -> String {
    // ① 只取最后一段非空路径成分（`..\evil\name.txt` → `name.txt`；`a//b` → `b`）。
    let last_segment = raw
        .rsplit(['/', '\\'])
        .map(str::trim)
        .find(|segment| !segment.is_empty())
        .unwrap_or("");
    let mut cleaned = replace_invalid_filename_chars(last_segment);
    // ② Windows 要求 basename 不以点/空格结尾。
    cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    // ③ 保留设备名规避（含带扩展名变体：`Com1.txt` 的 stem 命中即非法）→ 前置下划线。
    let stem = &cleaned[..cleaned.find('.').unwrap_or(cleaned.len())];
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
    {
        cleaned = format!("_{cleaned}");
    }
    // ④ 限长保扩展名（按字符截断，避开多字节边界；超长“扩展名”视为无扩展名乱串不保留）。
    if cleaned.chars().count() > ATTACHMENT_FILENAME_MAX_CHARS {
        let ext = cleaned
            .rfind('.')
            .map(|dot| &cleaned[dot..])
            .filter(|ext| ext.chars().count() <= 40)
            .map(str::to_string);
        let stem_budget =
            ATTACHMENT_FILENAME_MAX_CHARS - ext.as_ref().map_or(0, |e| e.chars().count());
        cleaned = format!(
            "{}{}",
            cleaned.chars().take(stem_budget).collect::<String>(),
            ext.unwrap_or_default()
        );
    }
    // ⑤ 清洗后为空（原名为纯路径分隔/纯非法字符）→ 回退 id；id 也空 → 兜底常量。
    if cleaned.is_empty() {
        cleaned = replace_invalid_filename_chars(fallback);
    }
    if cleaned.is_empty() {
        cleaned = "attachment".to_string();
    }
    cleaned
}

/// 替换 Windows 非法字符（`< > : " / \ | ? *`）与控制字符为下划线。
fn replace_invalid_filename_chars(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (c as u32) < 0x20
                || c as u32 == 0x7f
            {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// 已占用名集合内消歧：重名在扩展名前加 `-2`/`-3`… 序号重试直到唯一（首个空闲序号）。
fn disambiguate_attachment_filename(name: &str, used: &mut HashSet<String>) -> String {
    if used.insert(name.to_string()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        // dotfile（`.gitignore`）整体视为 stem，不带扩展名拆分。
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| format!("{stem}-{n}{ext}"))
        .find(|candidate| used.insert(candidate.clone()))
        .expect("filename disambiguation cannot exhaust u64 sequence")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multica::client::IssueAttachment;

    #[test]
    fn remote_direct_turn_lifecycle_requires_both_transcript_admission_and_binding() {
        use TranscriptDelivery::{LocalOnly, Routed};

        assert!(use_direct_turn_lifecycle(Routed, true));
        assert!(!use_direct_turn_lifecycle(Routed, false));
        assert!(!use_direct_turn_lifecycle(LocalOnly, true));
        assert!(!use_direct_turn_lifecycle(LocalOnly, false));
    }

    #[test]
    fn remote_draft_raw_queued_ignores_readiness_but_not_conflicting_execution() {
        let row = |id: &str, status: &str, issue: Option<&str>| RemoteTask {
            id: id.into(),
            status: status.into(),
            issue_id: issue.map(str::to_owned),
            issue_kind: Some("test".into()),
            is_ready: Some(false),
            ..Default::default()
        };
        let queued = row("t", "queued", Some(" issue "));
        assert_eq!(
            queued_issue(std::slice::from_ref(&queued), "t").unwrap().1,
            Some("issue")
        );
        for status in ["dispatched", "running", "done", "", "pending"] {
            assert!(matches!(
                queued_issue(&[row("t", status, None)], "t"),
                Err(MulticaError::ClaimConflict)
            ));
        }
        assert!(matches!(
            queued_issue(&[queued.clone()], "other"),
            Err(MulticaError::TaskNotFound)
        ));
        assert!(matches!(
            queued_issue(
                &[queued.clone(), row("other", "dispatched", Some("issue"))],
                "t"
            ),
            Err(MulticaError::ClaimConflict)
        ));
        assert_eq!(
            queued_issue(&[queued, row("other", "running", Some("other-issue"))], "t")
                .unwrap()
                .1,
            Some("issue")
        );
        assert_eq!(
            queued_issue(
                &[row("t", "queued", None), row("other", "dispatched", None)],
                "t"
            )
            .unwrap()
            .1,
            None
        );
    }

    async fn draft_fixture_reply(
        listener: &tokio::net::TcpListener,
        method: &str,
        path: &str,
        body: &str,
        before_reply: impl FnOnce(),
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            request.push_str(&line);
        }
        let route = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/api/daemon/runtimes/rid/tasks/{path}")
        };
        assert!(
            request.starts_with(&format!("{method} {route} ")),
            "unexpected request: {request}"
        );
        if path == "/api/daemon/tasks/batch-status" {
            use tokio::io::AsyncReadExt;
            let size = request
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let mut bytes = vec![0; size];
            stream.read_exact(&mut bytes).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                serde_json::json!({"task_ids":["t"]})
            );
        }
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer a\r\n")
        );
        before_reply();
        stream
            .get_mut()
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    }

    fn draft_identity_mismatches() -> [(Option<&'static str>, &'static str); 3] {
        [
            (Some("i"), r#"[{"id":"t","status":"queued"}]"#),
            (
                Some("i"),
                r#"[{"id":"t","status":"queued","issue_id":"other"}]"#,
            ),
            (None, r#"[{"id":"t","status":"queued","issue_id":"i"}]"#),
        ]
    }

    fn draft_app(
        root: &tempfile::TempDir,
        listener: &tokio::net::TcpListener,
    ) -> tauri::App<tauri::test::MockRuntime> {
        use crate::multica::loop_::WorkspaceSync;
        use crate::state::DesktopContext;
        let app = tauri::test::mock_app();
        let mut config = gold_band::config::RuntimeConfig::default();
        config.desktop_language = gold_band::config::DesktopLanguage::ZhCn;
        config.desktop_multica_pat = Some("A".into());
        config.desktop_multica_base_url =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        config.desktop_multica_workspaces = vec![gold_band::config::RemoteWorkspaceRef {
            id: "ws".into(),
            name: "ws".into(),
            slug: "ws".into(),
            provider: "test".into(),
        }];
        app.manage(DesktopState::new(DesktopContext {
            repo_root: Utf8PathBuf::from_path_buf(root.path().into()).unwrap(),
            config,
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        app.manage(WorkspaceSync::default());
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        app.manage(shared);
        app
    }

    const NODE_UNAVAILABLE: &str = "multica.node-delivery-unavailable";

    #[tokio::test]
    async fn node_delivery_summary_keeps_rows_and_blocks_issue_replacement() {
        use crate::multica::board::Occupancy;
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        let rows = r#"{"tasks":[{"id":"node","status":"queued","issue_id":"i","flow":null},{"id":"t","status":"queued","issue_id":"j","flow_node_run_id":null}]}"#;
        let (result, _) = tokio::join!(
            get_remote_execution_summary(
                app.handle().clone(),
                app.state(),
                app.state(),
                "ws".into()
            ),
            draft_fixture_reply(&listener, "GET", "pending", rows, || {})
        );
        let summary = result.unwrap();
        assert!(summary.sync_complete);
        assert_eq!(summary.tasks.len(), 2);
        let access = &mut shared.lock().unwrap().board_access;
        let read = access.begin(0, "ws", true);
        access.observe_board(
            "ws",
            read,
            false,
            Some(
                [
                    ("i".into(), Occupancy::QueuedOnly),
                    ("j".into(), Occupancy::QueuedOnly),
                ]
                .into(),
            ),
        );
        access.reserve(0, "ws", "j").unwrap();
        assert!(matches!(
            access.reserve(0, "ws", "i"),
            Err(MulticaError::NodeDeliveryUnavailable)
        ));
    }

    #[tokio::test]
    async fn node_delivery_summary_projects_only_the_exact_node() {
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let rows = r#"[{"id":"n","status":"queued","issue_id":"i","flow":{"run":{}}},{"id":"t","status":"queued","issue_id":"i","flow_node_run_id":null}]"#;
        let (result, _) = tokio::join!(
            get_remote_execution_summary(
                app.handle().clone(),
                app.state(),
                app.state(),
                "ws".into()
            ),
            draft_fixture_reply(&listener, "GET", "pending", rows, || {})
        );
        let tasks = serde_json::to_value(result.unwrap().tasks).unwrap();
        assert_eq!(tasks[0]["id"], "n");
        assert_eq!(tasks[0]["nodeDeliveryUnavailable"], true);
        assert!(tasks[0].get("flow").is_none());
        assert_eq!(tasks[1]["id"], "t");
        assert!(tasks[1].get("nodeDeliveryUnavailable").is_none());
    }

    #[tokio::test]
    async fn node_delivery_rerun_distinguishes_real_conflicts() {
        use crate::multica::board::Occupancy;
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        for (limit, status, expected) in [
            (
                Occupancy::Vacant,
                "queued",
                MulticaError::ClaimConflict.code(),
            ),
            (
                Occupancy::QueuedOnly,
                "running",
                MulticaError::ClaimConflict.code(),
            ),
            (Occupancy::QueuedOnly, "queued", NODE_UNAVAILABLE),
        ] {
            let rows = serde_json::json!([{"id":"n","status":"queued","issue_id":"i","flow":null},{"id":"t","status":status,"issue_id":"i"}]).to_string();
            let (result, _) = tokio::join!(
                get_remote_execution_summary(
                    app.handle().clone(),
                    app.state(),
                    app.state(),
                    "ws".into()
                ),
                draft_fixture_reply(&listener, "GET", "pending", &rows, || {})
            );
            assert!(result.unwrap().sync_complete);
            {
                let access = &mut shared.lock().unwrap().board_access;
                let read = access.begin(0, "ws", true);
                access.observe_board("ws", read, false, Some([("i".into(), limit)].into()));
            }
            let result = tokio::select! {
                r = rerun_remote_issue(app.state(), app.handle().clone(), app.state(), "ws".into(), "i".into(), 0, None, "rid".into()) => r,
                _ = listener.accept() => panic!("blocked rerun sent a POST"),
            };
            assert_eq!(result.unwrap_err().code, expected);
        }
    }

    #[tokio::test]
    async fn node_delivery_detail_never_prefills_or_claims() {
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        for (rows, detail) in [
            (
                r#"[{"id":"t","status":"queued"}]"#,
                Some(
                    r#"{"id":"t","status":"queued","kind":"direct","flow":null,"chat_message":"legacy"}"#,
                ),
            ),
            (
                r#"[{"id":"t","status":"queued","flow_node_key":"dev"}]"#,
                None,
            ),
        ] {
            let result = tokio::select! {
                r = get_remote_task_requirement(app.handle().clone(), app.state(), app.state(), "t".into(), "ws".into(), 0, ExpectedIssueId(None), None) => r,
                _ = async {
                    draft_fixture_reply(&listener, "GET", "pending", rows, || {}).await;
                    if let Some(body) = detail {
                        draft_fixture_reply(&listener, "GET", "t", body, || {}).await;
                    }
                    listener.accept().await.unwrap()
                } => panic!("unexpected request after node evidence"),
            };
            assert_eq!(result.unwrap_err().code, NODE_UNAVAILABLE);
        }
    }

    #[tokio::test]
    async fn node_delivery_pending_blocks_send_and_retry_before_claim() {
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        let sync = app.state::<crate::multica::loop_::WorkspaceSync>();
        let (scope, _, client) =
            TaskExecutionScope::capture(&sync, &shared, &app.state(), 0, "ws", "t", None).unwrap();
        let parent = TaskExecutionScope {
            task: "parent",
            runtime: scope.runtime.clone(),
            ..scope
        };
        let child = json!({"id":"t","status":"queued","agent_id":"a","issue_id":"i","kind":"direct","parent_task_id":"parent"});
        let owner = claimed_owner(&serde_json::from_value(child.clone()).unwrap());
        for marker in [
            json!({"flow":{"run":{"id":"r"},"node":{"id":"n"},"round":1}}),
            json!({"flow":null}),
            json!({"flow":false}),
            json!({"flow":{}}),
            json!({"flow_node_key":null}),
            json!({"flow_node_name":""}),
            json!({"flow_round":0}),
            json!({"flow_node_run_id":""}),
            json!({"flow_node_run_id":{}}),
        ] {
            let mut row = child.clone();
            row.as_object_mut()
                .unwrap()
                .extend(marker.as_object().unwrap().clone());
            let rows = json!([row]).to_string();
            for retry in [false, true] {
                let result = tokio::select! {
                    r = async {
                        if retry { parent.claim_retry(&client, &owner).await }
                        else { scope.claim_queued(&client, Some("i")).await }
                    } => r,
                    _ = async {
                        draft_fixture_reply(&listener, "GET", "pending", &rows, || {}).await;
                        listener.accept().await.unwrap()
                    } => panic!("node {marker} reached batch status or claim (retry={retry})"),
                };
                assert_eq!(result.err().unwrap().code(), NODE_UNAVAILABLE);
                assert!(shared.lock().unwrap().launching_tasks.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn node_delivery_retry_rejects_late_evidence_before_reusing_parent() {
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        let sync = app.state::<crate::multica::loop_::WorkspaceSync>();
        let (scope, _, client) =
            TaskExecutionScope::capture(&sync, &shared, &app.state(), 0, "ws", "parent", None)
                .unwrap();
        let pending = r#"[{"id":"t","issue_id":"i","agent_id":"a","parent_task_id":"parent","status":"queued","parent_output":"flow","flow_node_run_id":null}]"#;
        let owner = claimed_owner(&serde_json::from_str::<Vec<RemoteTask>>(pending).unwrap()[0]);
        for (parent, release) in [("parent", true), ("different", false)] {
            let claim = serde_json::json!({"task":{"id":"t","agent_id":"a","issue_id":"i","parent_task_id":parent,"status":"dispatched","flow_node_run_id":"nr"}}).to_string();
            let mut released = false;
            let serve = async {
                draft_fixture_reply(&listener, "GET", "pending", pending, || {}).await;
                draft_fixture_reply(
                    &listener, "POST", "/api/daemon/tasks/batch-status",
                    r#"[{"task_id":"t","task_status":"queued","issue_id":"i","issue_status_category":"todo"}]"#,
                    || {},
                ).await;
                draft_fixture_reply(&listener, "POST", "t/claim", &claim, || {}).await;
                if release {
                    draft_fixture_reply(&listener, "POST", "t/release", "{}", || released = true)
                        .await;
                }
                listener.accept().await.unwrap()
            };
            let result = tokio::select! {
                r = scope.claim_retry(&client, &owner) => r,
                _ = serve => panic!("unexpected request after retry claim"),
            };
            assert_eq!(result.err().unwrap().code(), NODE_UNAVAILABLE);
            assert_eq!(released, release);
            assert!(shared.lock().unwrap().launching_tasks.is_empty());
        }
    }

    #[tokio::test]
    async fn node_delivery_claim_only_compensates_confirmed_target_once() {
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        let sync = app.state::<crate::multica::loop_::WorkspaceSync>();
        let (scope, _, client) =
            TaskExecutionScope::capture(&sync, &shared, &app.state(), 0, "ws", "t", None).unwrap();
        let pending = r#"[{"id":"other","status":"queued","flow":false},{"id":"t","agent_id":"a","status":"queued","kind":"direct","flow_node_run_id":null,"parent_output":"flow"}]"#;
        for (change, release, rebind) in [
            (json!({}), true, false),
            (json!({"status":"running"}), false, false),
            (json!({"status":""}), false, false),
            (json!({"id":"other"}), false, false),
            (json!({"issue_id":"other"}), false, false),
            (json!({"agent_id":"other"}), false, false),
            (json!({"status":"queued"}), false, true),
        ] {
            let mut task = json!({"id":"t","status":"dispatched","agent_id":"a","flow":[]});
            task.as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            let mut released = false;
            let serve = async {
                draft_fixture_reply(&listener, "GET", "pending", pending, || {}).await;
                draft_fixture_reply(
                    &listener,
                    "POST",
                    "t/claim",
                    &json!({"task":task}).to_string(),
                    || {
                        if rebind {
                            *sync.try_binding().unwrap() += 1;
                        }
                    },
                )
                .await;
                if release {
                    draft_fixture_reply(&listener, "POST", "t/release", "{}", || released = true)
                        .await;
                }
                listener.accept().await.unwrap()
            };
            let result = tokio::select! {
                r = scope.claim_queued(&client, None) => r,
                _ = serve => panic!("unconfirmed claim released or replayed: {change}"),
            };
            assert!(result.is_err(), "node claim admitted to legacy startup");
            assert_eq!(released, release, "{change}");
            assert_eq!(
                result.err().unwrap().code(),
                if rebind {
                    MulticaError::ConnectCancelled.code()
                } else {
                    NODE_UNAVAILABLE
                }
            );
            let state = shared.lock().unwrap();
            assert!(state.launching_tasks.is_empty() && state.active_runs.is_empty());
        }
    }

    #[tokio::test]
    async fn remote_draft_prefill_checks_binding_after_detail_without_claiming() {
        use crate::multica::loop_::WorkspaceSync;
        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = draft_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        // R2 can advertise the exact same queued T2/issue. That does not transfer an R1 draft.
        let sync = app.state::<WorkspaceSync>();
        let (send_scope, _, send_client) =
            TaskExecutionScope::capture(&sync, &shared, &app.state(), 0, "ws", "T2", Some("rid"))
                .unwrap();
        shared.lock().unwrap().set_runtime_id("ws", "replacement");
        let (replacement, _) = tokio::join!(
            get_remote_execution_summary(
                app.handle().clone(),
                app.state(),
                app.state(),
                "ws".into()
            ),
            draft_fixture_reply(
                &listener,
                "GET",
                "/api/daemon/runtimes/replacement/tasks/pending",
                r#"[{"id":"T2","status":"queued","issue_id":"i"}]"#,
                || {}
            )
        );
        let live = replacement.unwrap();
        assert_eq!(live.runtime_id.as_deref(), Some("replacement"));
        assert_eq!(live.tasks[0].id, "T2");
        let send = tokio::select! {
            r = send_scope.claim_queued(&send_client, Some("i")) => r,
            _ = listener.accept() => panic!("a captured R1 send must not issue a request to R2"),
        };
        assert!(matches!(send, Err(MulticaError::RuntimeOffline)));
        let stale = tokio::select! {
            r = get_remote_task_requirement(app.handle().clone(), app.state(), app.state(), "T2".into(), "ws".into(), 0, ExpectedIssueId(Some("i".into())), Some("rid".into())) => r,
            _ = listener.accept() => panic!("the original draft must not read R2 pending"),
        };
        assert_eq!(stale.unwrap_err().code, MulticaError::RuntimeOffline.code());
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        for (expected, row) in draft_identity_mismatches() {
            let mismatch = tokio::select! {
                r = get_remote_task_requirement(app.handle().clone(), app.state(), app.state(), "t".into(), "ws".into(), 0, ExpectedIssueId(expected.map(str::to_owned)), None) => r,
                _ = async {
                    draft_fixture_reply(&listener, "GET", "pending", row, || {}).await;
                    listener.accept().await.unwrap()
                } => panic!("changed issue identity must stop before detail or status lookup"),
            };
            assert_eq!(
                mismatch.unwrap_err().code,
                MulticaError::ClaimConflict.code()
            );
        }
        // A queued row and its requirement are not proof that its issue may still start.
        for (category, allowed) in [
            ("done", false),
            ("backlog", true),
            ("in_review", true),
            ("unknown", false),
        ] {
            let facts = serde_json::json!([{"task_id":"t", "task_status":"queued", "issue_id":"i", "issue_status_category":category}]).to_string();
            let serve = async {
                draft_fixture_reply(
                    &listener,
                    "GET",
                    "pending",
                    r#"[{"id":"t","status":"queued","issue_id":"i","handoff_note":"旧说明"}]"#,
                    || {},
                )
                .await;
                draft_fixture_reply(
                    &listener,
                    "GET",
                    "t",
                    r#"{"id":"t","status":"queued","issue_id":"i","thread_name":"测试指派","issue_description":"测试","handoff_note":"111"}"#,
                    || {},
                )
                .await;
                draft_fixture_reply(
                    &listener,
                    "POST",
                    "/api/daemon/tasks/batch-status",
                    &facts,
                    || {},
                )
                .await;
                listener.accept().await.unwrap()
            };
            let result = tokio::select! {
                r = get_remote_task_requirement(app.handle().clone(), app.state(), app.state(), "t".into(), "ws".into(), 0, ExpectedIssueId(Some("i".into())), Some("rid".into())) => r,
                _ = serve => panic!("prefill must not claim"),
            };
            if allowed {
                let draft = result.unwrap();
                assert_eq!(draft.id, "t");
                assert_eq!(
                    draft.requirement.as_deref(),
                    Some(
                        "测试指派\n\n【指派说明】\n请优先按以下范围执行：\n111\n\n【任务内容】\n测试"
                    )
                );
            } else {
                assert_eq!(result.unwrap_err().code, MulticaError::ClaimConflict.code());
            }
        }
        for rebind in [false, true] {
            let serve = async {
                draft_fixture_reply(
                    &listener,
                    "GET",
                    "pending",
                    r#"[{"id":"t","status":"queued","is_ready":false}]"#,
                    || {},
                )
                .await;
                draft_fixture_reply(
                    &listener,
                    "GET",
                    "t",
                    r#"{"id":"t","status":"queued","is_ready":false}"#,
                    || {
                        if rebind {
                            *app.state::<WorkspaceSync>().try_binding().unwrap() += 1;
                        }
                    },
                )
                .await;
                listener.accept().await.unwrap()
            };
            let result = tokio::select! {
                r = get_remote_task_requirement(app.handle().clone(), app.state(), app.state(), "t".into(), "ws".into(), 0, ExpectedIssueId(None), None) => r,
                _ = serve => panic!("prefill attempted a third request"),
            };
            if rebind {
                assert_eq!(
                    result.unwrap_err().code,
                    MulticaError::ConnectCancelled.code()
                );
            } else {
                assert_eq!(result.unwrap().id, "t");
            }
        }
    }

    #[tokio::test]
    async fn remote_draft_issue_claim_rejects_done_and_replaced_exact_task() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = MulticaClient::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Some("A".into()),
        )
        .unwrap();
        let sync = crate::multica::loop_::WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        let scope = TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation: 0,
            workspace: "ws",
            task: "t",
            runtime: "rid".into(),
        };
        for (expected, row) in draft_identity_mismatches() {
            let result = tokio::select! {
                r = scope.claim_queued(&client, expected) => r,
                _ = async {
                    draft_fixture_reply(&listener, "GET", "pending", row, || {}).await;
                    listener.accept().await.unwrap()
                } => panic!("draft for issue i must reject missing or replaced issue before any other request"),
            };
            assert!(matches!(result, Err(MulticaError::ClaimConflict)));
        }
        const CONTRADICTORY: &str = r#"[{"task_id":"t","task_status":"queued","issue_id":"i","issue_status_category":"done","issue_status_category":"todo"}]"#;
        for facts in [
            CONTRADICTORY,
            r#"[["t","queued","i","todo"]]"#,
            r#"[{"task_id":"t","task_status":"queued","issue_id":"i","issue_status_category":"done"}]"#,
            r#"[{"task_id":"t","task_status":"cancelled","issue_id":"i","issue_status_category":"todo"}]"#,
            r#"[{"task_id":"T2","task_status":"queued","issue_id":"i","issue_status_category":"todo"}]"#,
            r#"[{"task_id":"t","task_status":"queued","issue_id":"other","issue_status_category":"todo"}]"#,
            "[]",
        ] {
            let serve = async {
                draft_fixture_reply(
                    &listener,
                    "GET",
                    "pending",
                    r#"[{"id":"t","status":"queued","issue_id":"i"}]"#,
                    || {},
                )
                .await;
                draft_fixture_reply(
                    &listener,
                    "POST",
                    "/api/daemon/tasks/batch-status",
                    facts,
                    || {},
                )
                .await;
                listener.accept().await.unwrap()
            };
            let result = tokio::select! {
                r = scope.claim_queued(&client, Some("i")) => r,
                _ = serve => panic!("stale draft attempted claim"),
            };
            if facts == CONTRADICTORY || facts.starts_with("[[") {
                assert!(matches!(result, Err(MulticaError::NetworkFailed(_))));
            } else {
                assert!(matches!(result, Err(MulticaError::ClaimConflict)));
            }
            assert!(shared.lock().unwrap().launching_tasks.is_empty());
        }
        let stale = tokio::select! {
            r = scope.claim_queued(&client, Some("i")) => r,
            _ = async {
                draft_fixture_reply(&listener, "GET", "pending", r#"[{"id":"T2","status":"queued","issue_id":"i"}]"#, || {}).await;
                listener.accept().await.unwrap()
            } => panic!("a stale T1 draft must not follow the issue to T2"),
        };
        assert!(matches!(stale, Err(MulticaError::TaskNotFound)));
        for category in ["backlog", "in_review", "todo"] {
            let facts = serde_json::json!([{"task_id":"t", "task_status":"queued", "issue_id":"i", "issue_status_category":category}]).to_string();
            let serve = async {
                draft_fixture_reply(
                    &listener,
                    "GET",
                    "pending",
                    r#"[{"id":"t","status":"queued","issue_id":"i","agent_id":"a"}]"#,
                    || {},
                )
                .await;
                draft_fixture_reply(
                    &listener,
                    "POST",
                    "/api/daemon/tasks/batch-status",
                    &facts,
                    || {},
                )
                .await;
                draft_fixture_reply(
                    &listener,
                    "POST",
                    "t/claim",
                    r#"{"task":{"id":"t","status":"dispatched","issue_id":"i","auth_token":"mat_test"}}"#,
                    || {},
                )
                .await;
                listener.accept().await.unwrap()
            };
            let claimed = tokio::select! {
                r = scope.claim_queued(&client, Some("i")) => r,
                _ = serve => panic!("claiming the exact task needs no other request"),
            };
            let (task, _reservation) = claimed.unwrap();
            assert_eq!(task.id, "t");
            assert_eq!(task.agent_id.as_deref(), Some("a"));
            let mut saved = checkpoint(None, Some("/workspace"));
            saved.owner = Some(claimed_owner(&task));
            let json = serde_json::to_value(&saved).unwrap();
            assert_eq!(
                json["owner"],
                serde_json::json!({
                    "origin": {"server":"https://example.invalid", "account":"a@example.invalid"},
                    "workspaceId":"ws", "runtimeId":"rid", "agentId":"a", "issueId":"i",
                    "projectId":"project", "taskUuid":"task-uuid", "runUuid":"run-uuid"
                })
            );
            assert_eq!(
                serde_json::from_value::<RemoteTaskConversation>(json).unwrap(),
                saved
            );
        }
    }

    #[tokio::test]
    async fn remote_retry_claim_checks_agent_and_lineage_before_reusing_session() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = MulticaClient::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Some("A".into()),
        )
        .unwrap();
        let sync = crate::multica::loop_::WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        let scope = TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation: 0,
            workspace: "ws",
            task: "parent",
            runtime: "rid".into(),
        };
        let owner = claimed_owner(&RemoteTask {
            agent_id: Some("a".into()),
            issue_id: Some("i".into()),
            ..Default::default()
        });
        use serde_json::json;
        let child = json!({"id":"t","parent_task_id":"parent","agent_id":"a","issue_id":"i","status":"queued"});
        let sibling = json!({"id":"sibling","parent_task_id":"parent","agent_id":"b","issue_id":"i","status":"queued"});
        let modified = |key: &str, value: serde_json::Value| {
            let mut row = child.clone();
            row[key] = value;
            row
        };
        for (rows, not_found) in [
            (json!([]), true),
            (json!([sibling]), true),
            (json!([modified("agent_id", json!(null))]), true),
            (
                json!([modified("parent_task_id", json!("different"))]),
                true,
            ),
            (json!([modified("id", json!(""))]), false),
            (json!([modified("id", json!("parent"))]), false),
            (json!([modified("id", json!("../other"))]), false),
            (json!([modified("issue_id", json!("other"))]), false),
            (json!([modified("force_fresh_session", json!(true))]), false),
            (json!([child, modified("id", json!("second"))]), false),
            (
                json!([child, {"id":"other","status":"running","issue_id":"i"}]),
                false,
            ),
        ] {
            let result = tokio::select! {
                r = scope.claim_retry(&client, &owner) => r,
                _ = async {
                    draft_fixture_reply(&listener, "GET", "pending", &rows.to_string(), || {}).await;
                    listener.accept().await.unwrap()
                } => panic!("no unique available retry; must not batch or claim"),
            };
            if not_found {
                assert!(matches!(result, Err(MulticaError::TaskNotFound)));
            } else {
                assert!(matches!(result, Err(MulticaError::ClaimConflict)));
            }
        }
        let pending = json!([sibling, child]).to_string();
        let facts = r#"[{"task_id":"t","task_status":"queued","issue_id":"i","issue_status_category":"todo"}]"#;
        for mismatch in [
            None,
            Some(("agent_id", json!("b"))),
            Some(("id", json!("sibling"))),
            Some(("parent_task_id", json!("different"))),
            Some(("parent_task_id", json!(null))),
            Some(("status", json!("failed"))),
            Some(("status", json!("cancelled"))),
            Some(("status", json!("completed"))),
            Some(("issue_id", json!("different"))),
            Some(("force_fresh_session", json!(true))),
        ] {
            let mut claim = json!({"task":{"id":"t", "status":"dispatched", "parent_task_id":"parent", "issue_id":"i"}});
            let conflict = mismatch.is_some();
            if let Some((key, value)) = mismatch {
                claim["task"][key] = value;
            }
            let mut released = false;
            let serve = async {
                draft_fixture_reply(&listener, "GET", "pending", &pending, || {}).await;
                draft_fixture_reply(
                    &listener,
                    "POST",
                    "/api/daemon/tasks/batch-status",
                    facts,
                    || {},
                )
                .await;
                draft_fixture_reply(&listener, "POST", "t/claim", &claim.to_string(), || {}).await;
                if conflict {
                    draft_fixture_reply(&listener, "POST", "t/release", "{}", || released = true)
                        .await;
                }
                listener.accept().await.unwrap()
            };
            let result = tokio::select! {
                r = scope.claim_retry(&client, &owner) => r,
                _ = serve => panic!("unexpected extra request"),
            };
            assert_eq!(released, conflict);
            if conflict {
                assert!(matches!(result, Err(MulticaError::ClaimConflict)));
            } else {
                let (task, reservation) = result.unwrap();
                assert_eq!(claimed_owner(&task), owner);
                assert_eq!(reservation.key.2, "t");
            }
            assert!(shared.lock().unwrap().launching_tasks.is_empty());
        }
    }

    #[tokio::test]
    async fn remote_draft_rebind_during_pending_sends_zero_claims() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = MulticaClient::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Some("A".into()),
        )
        .unwrap();
        let sync = crate::multica::loop_::WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        let scope = TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation: 0,
            workspace: "ws",
            task: "t",
            runtime: "rid".into(),
        };
        let serve = draft_fixture_reply(
            &listener,
            "GET",
            "pending",
            r#"[{"id":"t","status":"queued","is_ready":false}]"#,
            || {
                // Same workspace, runtime and task IDs in B; only the binding changes.
                *sync
                    .try_binding()
                    .expect("network must not hold binding lock") += 1;
            },
        );
        let result = tokio::select! {
            result = scope.claim_queued(&client, None) => result,
            _ = async { serve.await; listener.accept().await.unwrap() } => panic!("unexpected second HTTP request (claim) after rebinding"),
        };
        assert!(matches!(result, Err(MulticaError::ConnectCancelled)));
    }

    #[test]
    fn remote_draft_reservations_serialize_same_issue_and_same_direct_task() {
        let sync = crate::multica::loop_::WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        let scope = |task: &'static str| TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation: 0,
            workspace: "ws",
            task,
            runtime: "rid".into(),
        };
        let first = scope("first");
        let second = scope("second");
        let lease = first.reserve(Some(" issue ")).unwrap();
        assert!(matches!(
            second.reserve(Some("issue")),
            Err(MulticaError::ClaimConflict)
        ));
        assert!(matches!(
            first.reserve(None),
            Err(MulticaError::ClaimConflict)
        ));
        assert!(second.reserve(None).is_ok()); // a different direct task is independent
        drop(lease);
        let direct = second.reserve(None).unwrap();
        assert!(matches!(
            second.reserve(None),
            Err(MulticaError::ClaimConflict)
        ));
        assert!(first.reserve(None).is_ok());
        drop(direct);
        assert!(second.reserve(Some("issue")).is_ok());
    }

    #[test]
    fn same_local_run_cannot_be_taken_by_a_retry_until_remote_start_settles() {
        // Different remote task IDs or binding generations do not change this local key.
        let first = LocalStartReservation::acquire("claim-project", "task", "run").unwrap();
        assert!(matches!(
            LocalStartReservation::acquire("claim-project", "task", "run"),
            Err(MulticaError::ClaimConflict)
        ));
        let other = LocalStartReservation::acquire("other-claim-project", "task", "run").unwrap();
        drop(first);
        assert!(LocalStartReservation::acquire("claim-project", "task", "run").is_ok());
        drop(other);
    }

    #[test]
    fn remote_worker_launch_requires_the_reserved_claim_even_without_reporting() {
        let sync = crate::multica::loop_::WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        let claim = TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation: 0,
            workspace: "ws",
            task: "remote",
            runtime: "rid".into(),
        };
        let launches = std::cell::Cell::new(0);
        let start = || {
            // The synchronous launch may perform disk I/O; no global lock may span it.
            assert!(sync.try_binding().is_ok());
            assert!(shared.try_lock().is_ok());
            launches.set(launches.get() + 1);
            Ok(())
        };
        assert!(claim.launch_reserved(None, start).is_err());
        let _reservation = claim.reserve(Some("issue")).unwrap();
        assert!(claim.launch_reserved(None, start).is_err());
        claim.launch_reserved(Some("issue"), start).unwrap();
        shared.lock().unwrap().auth_invalidated = true;
        assert!(claim.launch_reserved(Some("issue"), start).is_err());
        shared.lock().unwrap().auth_invalidated = false;
        *sync.try_binding().unwrap() += 1;
        assert!(claim.launch_reserved(Some("issue"), start).is_err());
        assert_eq!(launches.get(), 1);
    }

    #[tokio::test]
    async fn remote_draft_ambiguous_claim_response_after_rebind_is_not_replayed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = MulticaClient::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Some("A".into()),
        )
        .unwrap();
        let sync = crate::multica::loop_::WorkspaceSync::default();
        let shared = crate::multica::shared_state();
        shared.lock().unwrap().set_runtime_id("ws", "rid");
        let scope = TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation: 0,
            workspace: "ws",
            task: "t",
            runtime: "rid".into(),
        };
        let serve = async {
            draft_fixture_reply(
                &listener,
                "GET",
                "pending",
                r#"[{"id":"t","status":"queued"}]"#,
                || {},
            )
            .await;
            draft_fixture_reply(&listener, "POST", "t/claim", "invalid-json", || {
                *sync.try_binding().unwrap() += 1
            })
            .await;
            listener.accept().await.unwrap()
        };
        let result = tokio::select! {
            result = scope.claim_queued(&client, None) => result,
            _ = serve => panic!("ambiguous claim replayed after binding changed"),
        };
        assert!(matches!(result, Err(MulticaError::ConnectCancelled)));
        assert!(shared.lock().unwrap().launching_tasks.is_empty());
    }

    #[test]
    fn resume_initial_text_requires_the_producing_checkpoint_project() {
        let temp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(temp.path()).unwrap();
        let paths = |name: &str| {
            let mut paths = gold_band::storage::GoldBandPaths::new(root.join(name));
            paths.runtime_root = root.join(name).join("runtime");
            let file = paths.requirement_file("same-task");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, name).unwrap();
            paths
        };
        let home = paths("home");
        let checkpoint = paths("checkpoint");
        let selected = paths("selected");
        for producer in [&home, &selected] {
            assert!(
                resume_transcript_source(
                    Some(&checkpoint.project_id),
                    &producer.project_id,
                    producer,
                    "same-task",
                    "run"
                )
                .is_none()
            );
        }
        assert_eq!(
            resume_transcript_source(
                Some(&checkpoint.project_id),
                &checkpoint.project_id,
                &checkpoint,
                "same-task",
                "run"
            )
            .unwrap()
            .1
            .as_deref(),
            Some("checkpoint")
        );
        assert!(
            resume_transcript_source(
                Some(&checkpoint.project_id),
                &checkpoint.project_id,
                &checkpoint,
                "../same-task",
                "run"
            )
            .is_none()
        );
    }

    // ---- 改动三：断点续跑判定（classify_resume_from 纯逻辑固化）----
    use gold_band::domain::{PauseReason, RunStatus};
    use gold_band::runtime::RunState;

    fn checkpoint(session_id: Option<&str>, work_dir: Option<&str>) -> RemoteTaskConversation {
        RemoteTaskConversation {
            local_task_id: "local-task".into(),
            local_run_id: "local-run".into(),
            session_id: session_id.map(String::from),
            work_dir: work_dir.map(String::from),
            owner: None,
        }
    }

    /// 构造 RunState：仅 status / pause_reason / locator 影响判定，其余填占位（outcome 恒 None）。
    fn run_state(
        status: RunStatus,
        pause_reason: Option<PauseReason>,
        with_locator: bool,
    ) -> RunState {
        RunState {
            connection_specs: Vec::new(),
            version: "1".into(),
            id: "run-1".into(),
            task_id: "local-task".into(),
            task_uuid: None,
            status,
            outcome: None,
            started_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            workflow_snapshot: "{}".into(),
            current_round: with_locator.then(|| "round-1".into()),
            current_node: with_locator.then(|| "node-1".into()),
            current_attempt: with_locator.then(|| "attempt-1".into()),
            new_rounds_opened: 0,
            pause_reason,
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
        }
    }

    #[test]
    fn resume_fresh_when_no_checkpoint() {
        // 无断点索引 → 新建。
        assert!(matches!(
            classify_resume_from(None, None),
            ResumeDecision::Fresh
        ));
    }

    #[test]
    fn resume_when_session_id_missing_or_blank() {
        // session_id None / 纯空白 **不再阻断续跑**：ACP session 由 run 自身状态恢复
        // （`run_continue_background` 读 `worker-ref.json` 的 `continue_ref.acpSessionId`），
        // 不经 checkpoint 的 session_id 字段。崩溃常发生在首个 NodeCompleted 前（bridge 未回填
        // session_id），若以其为门会把可续 run 误判新建。这里 run 可续（Paused + ProcessInterrupted
        // + locator 齐）→ Resume，无视 checkpoint 的 session_id 缺失/空白。
        let conv = checkpoint(None, Some("/ws"));
        let run = run_state(
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            true,
        );
        assert!(matches!(
            classify_resume_from(Some(&conv), Some(&run)),
            ResumeDecision::Resume { .. }
        ));
        let conv_blank = checkpoint(Some("   "), Some("/ws"));
        assert!(matches!(
            classify_resume_from(Some(&conv_blank), Some(&run)),
            ResumeDecision::Resume { .. }
        ));
    }

    #[test]
    fn resume_fresh_when_run_unreachable() {
        // 有 session_id 但本地 run 读不到（work_dir 缺/不存在）→ 新建。
        let conv = checkpoint(Some("acp-session-1"), None);
        assert!(matches!(
            classify_resume_from(Some(&conv), None),
            ResumeDecision::Fresh
        ));
    }

    #[test]
    fn resume_when_run_paused_process_interrupted() {
        // 崩溃重启后启动自愈写入的态：Paused + ProcessInterrupted + locator 齐 + outcome None → 续跑。
        let conv = checkpoint(Some("acp-session-1"), Some("/ws"));
        let run = run_state(
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            true,
        );
        match classify_resume_from(Some(&conv), Some(&run)) {
            ResumeDecision::Resume {
                local_task_id,
                local_run_id,
            } => {
                assert_eq!(local_task_id, "local-task");
                assert_eq!(local_run_id, "local-run");
            }
            other => panic!("期望 Resume，实际 {other:?}"),
        }
    }

    #[test]
    fn resume_fresh_when_run_running() {
        // run 还卡 Running（未重启自愈 / 未 Paused）→ is_run_continuable 不满足 → 新建。
        // 对应 D2：不主动 pause-then-resume，仅 is_run_continuable 命中才续。
        let conv = checkpoint(Some("acp-session-1"), Some("/ws"));
        let run = run_state(RunStatus::Running, None, true);
        assert!(matches!(
            classify_resume_from(Some(&conv), Some(&run)),
            ResumeDecision::Fresh
        ));
    }

    #[test]
    fn resume_fresh_when_paused_but_non_continuable_reason() {
        // Paused 但 pause_reason 不在可续集合（ErrorBlocked）→ 新建。
        let conv = checkpoint(Some("acp-session-1"), Some("/ws"));
        let run = run_state(RunStatus::Paused, Some(PauseReason::ErrorBlocked), true);
        assert!(matches!(
            classify_resume_from(Some(&conv), Some(&run)),
            ResumeDecision::Fresh
        ));
    }

    #[test]
    fn resume_fresh_when_paused_but_missing_locator() {
        // Paused + ProcessInterrupted 但缺 round/node/attempt locator → is_run_continuable 不满足 → 新建。
        let conv = checkpoint(Some("acp-session-1"), Some("/ws"));
        let run = run_state(
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            false,
        );
        assert!(matches!(
            classify_resume_from(Some(&conv), Some(&run)),
            ResumeDecision::Fresh
        ));
    }

    // ---- M5-bt：续跑登记 run_mode 事实源（被续 run 的持久化元数据，非本次 UI 选定）----
    #[test]
    fn resumed_run_mode_prefers_persisted_metadata_over_request_fallback() {
        // 崩溃点在「target→backup 之后」式的不一致修复：任务实际以 workflow 模式创建并在跑，
        // 本次重试时 UI 选了 direct——登记必须用任务实际模式（完成门控只认 direct，按 UI
        // 选定快照会「未交付即完成」或「已交付仍运行中」）。
        let tmp = tempfile::tempdir().unwrap();
        let task_dir = Utf8PathBuf::from_path_buf(tmp.path().join("task-1").to_path_buf()).unwrap();
        std::fs::create_dir_all(task_dir.join("authoring").as_std_path()).unwrap();
        std::fs::write(
            task_dir.join("authoring/conversation.json").as_std_path(),
            r#"{"runMode":"workflow"}"#,
        )
        .unwrap();

        assert_eq!(resumed_run_mode(&task_dir, "direct"), "workflow");
    }

    #[test]
    fn resumed_run_mode_falls_back_to_request_mode_when_metadata_unreadable() {
        // 极老任务/元数据损坏：读不到持久化模式时回退本次请求选定并告警（保持修复前
        // 行为可观察，不静默放大）。
        let tmp = tempfile::tempdir().unwrap();
        let task_dir = Utf8PathBuf::from_path_buf(tmp.path().join("task-2").to_path_buf()).unwrap();

        assert_eq!(resumed_run_mode(&task_dir, "direct"), "direct");
    }

    // ---- 断点续跑方案 §3.3：父系反查 + 索引迁移（纯逻辑固化）----
    #[test]
    fn resolve_resume_checkpoint_prefers_literal_id_then_parent() {
        let mut map = std::collections::HashMap::new();
        map.insert(
            "t-parent".into(),
            checkpoint(Some("sess-parent"), Some("/ws-parent")),
        );
        map.insert(
            "t-child".into(),
            checkpoint(Some("sess-child"), Some("/ws-child")),
        );

        // 1. 字面 id 命中（同 id 场景）→ 用 child 自己的 entry，不看 parent。
        let hit = resolve_resume_checkpoint(&map, "t-child", Some("t-parent"));
        assert_eq!(
            hit.as_ref().and_then(|c| c.session_id.as_deref()),
            Some("sess-child")
        );

        // 2. 字面 id miss、parent 命中（auto-retry 子任务场景）→ 用父 entry（父的 run/session 才是要续的）。
        let via_parent = resolve_resume_checkpoint(&map, "t-child-new", Some("t-parent"));
        assert_eq!(
            via_parent.as_ref().and_then(|c| c.session_id.as_deref()),
            Some("sess-parent")
        );

        // 3. 字面 miss 且 parent 也 miss / parent 为 None → None（落 Fresh）。
        assert!(resolve_resume_checkpoint(&map, "t-unknown", Some("t-missing")).is_none());
        assert!(resolve_resume_checkpoint(&map, "t-unknown", None).is_none());
    }

    fn claim_config() -> RuntimeConfig {
        RuntimeConfig {
            desktop_multica_base_url: Some("https://example.invalid".into()),
            desktop_multica_account: Some(gold_band::config::MulticaAccountRef {
                name: None,
                email: Some("A@example.invalid".into()),
            }),
            desktop_multica_pat: Some("not-persisted".into()),
            ..Default::default()
        }
    }

    fn claimed_owner(task: &RemoteTask) -> RemoteRetryOwner {
        retry_owner(
            &claim_config(),
            "ws",
            "rid",
            task,
            "project",
            Some("task-uuid"),
            Some("run-uuid"),
        )
        .unwrap()
    }

    #[test]
    fn migrate_resume_index_map_moves_only_the_original_owner_once() {
        let mut original = checkpoint(Some("acp-sess"), Some("/ws"));
        original.owner = Some(claimed_owner(&RemoteTask {
            agent_id: Some("agent".into()),
            issue_id: Some("i".into()),
            ..Default::default()
        }));
        let mut map = std::collections::HashMap::from([("parent".into(), original.clone())]);
        let mut other = original.clone();
        other.owner.as_mut().unwrap().agent_id = "sibling".into();
        assert!(!migrate_resume_index_map(
            &mut map, "parent", "child", &other
        ));
        assert!(migrate_resume_index_map(
            &mut map, "parent", "child", &original
        ));
        assert_eq!(map["child"], original);
        assert!(!migrate_resume_index_map(
            &mut map, "parent", "late", &original
        ));
        assert_eq!(map.len(), 1);
    }

    // ---- 启动定点自愈（P2：按 checkpoint 的 (work_dir, task, run) 收敛，不扫全量历史）----
    use gold_band::config::RuntimeConfig;
    use gold_band::domain::{NodeOutcome, NodeType, RoundTrigger, VERSION};
    use gold_band::runtime::{NodeState, RoundState, TaskState};
    use gold_band::storage::{StoragePathConfig, write_json};
    use tempfile::tempdir;

    /// 在 work_dir 下落一套最小 task/run/round/node 存储（run 处于给定状态、locator 齐）。
    fn seed_workspace_run(
        home_app: &App,
        work_dir: &str,
        task_id: &str,
        run_id: &str,
        status: RunStatus,
    ) {
        let workspace_app =
            home_app.with_repo_root(Utf8PathBuf::from(work_dir), home_app.config.clone());
        let (round_id, node_id, attempt_id) = ("round-001", "node-001", "attempt-001");
        write_json(
            &workspace_app.paths.task_file(task_id),
            &TaskState::new(task_id),
        )
        .unwrap();
        write_json(
            &workspace_app.paths.run_file(task_id, run_id),
            &RunState {
                connection_specs: Vec::new(),
                version: VERSION.to_string(),
                id: run_id.to_string(),
                task_id: task_id.to_string(),
                task_uuid: None,
                status,
                outcome: None,
                started_at: "2026-09-03T00:00:00Z".into(),
                updated_at: "2026-09-03T00:00:01Z".into(),
                workflow_snapshot: "workflow.snapshot.json".into(),
                current_round: Some(round_id.into()),
                current_node: Some(node_id.into()),
                current_attempt: Some(attempt_id.into()),
                new_rounds_opened: 0,
                pause_reason: None,
                uuid: None,
                rerun: None,
                last_executed_node: None,
                worktree: None,
                execution: Default::default(),
            },
        )
        .unwrap();
        write_json(
            &workspace_app.paths.round_file(task_id, run_id, round_id),
            &RoundState {
                version: VERSION.to_string(),
                id: round_id.to_string(),
                run_id: run_id.to_string(),
                index: 1,
                status,
                outcome: None,
                trigger: RoundTrigger::Initial,
                started_at: "2026-09-03T00:00:00Z".into(),
                trace: Vec::new(),
                uuid: None,
            },
        )
        .unwrap();
        write_json(
            &workspace_app
                .paths
                .node_file(task_id, run_id, round_id, node_id, attempt_id),
            &NodeState {
                version: VERSION.to_string(),
                acp_storage_schema_version: gold_band::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
                node_id: node_id.to_string(),
                node_type: NodeType::Worker,
                run_id: run_id.to_string(),
                round_id: round_id.to_string(),
                attempt_id: attempt_id.to_string(),
                status,
                outcome: Some(NodeOutcome::Success),
                started_at: "2026-09-03T00:00:00Z".into(),
                finished_at: None,
                manual_check_pending: false,
                runtime_execution_id: None,
                resolved_config: Default::default(),
                uuid: None,
            },
        )
        .unwrap();
    }

    fn recovery_test_home_app(directory: &tempfile::TempDir) -> App {
        let path_config = StoragePathConfig {
            app_key: "gold-band-multica-recovery-test",
            config_dir_name: ".gold-band-multica-recovery-test",
            home_env_var: "GOLD_BAND_MULTICA_RECOVERY_TEST_HOME",
        };
        App::with_config_and_path_config(
            Utf8PathBuf::from_path_buf(directory.path().join("home-repo")).unwrap(),
            RuntimeConfig::default(),
            path_config,
        )
    }

    #[test]
    fn remote_draft_checkpoint_only_resumes_its_selected_local_project() {
        let directory = tempdir().unwrap();
        let mut home = recovery_test_home_app(&directory);
        home.config = claim_config();
        let dir = |name: &str| Utf8PathBuf::from_path_buf(directory.path().join(name)).unwrap();
        let (a, b) = (dir("A"), dir("B"));
        for root in [&a, &b] {
            std::fs::create_dir_all(root.as_std_path()).unwrap();
            seed_workspace_run(
                &home,
                root.as_str(),
                "local-task",
                "local-run",
                RunStatus::Running,
            );
        }
        home.with_state(|s| {
            s.remote_task_conversations = Some(std::collections::HashMap::from([(
                "remote".into(),
                checkpoint(None, Some(a.as_str())),
            )]));
            (true, ())
        })
        .unwrap();
        recover_remote_work_dir_sessions(&home);
        let app_a = home.with_repo_root(a.clone(), home.config.clone());
        let app_b = home.with_repo_root(b.clone(), home.config.clone());
        let remote = RemoteTask {
            id: "remote".into(),
            ..Default::default()
        };
        let child = RemoteTask {
            id: "child".into(),
            parent_task_id: Some(remote.id.clone()),
            ..Default::default()
        };
        assert!(matches!(
            classify_resume(&home, &app_a, a.as_str(), &remote, "ws", "rid"),
            (ResumeDecision::Resume { .. }, false, Some(id)) if id == app_a.paths.project_id
        ));
        // The picker and the saved checkpoint can spell the same existing directory differently.
        let alias = a.join("..").join(if cfg!(windows) { "a" } else { "A" });
        let alias = alias.as_str().replace('\\', "/");
        assert!(
            matches!(
                classify_resume(&home, &app_a, &alias, &child, "ws", "rid"),
                (ResumeDecision::Resume { .. }, true, Some(id)) if id == app_a.paths.project_id
            ),
            "the selected directory is the checkpoint's directory"
        );
        assert!(matches!(
            classify_resume(&home, &app_b, b.as_str(), &remote, "ws", "rid"),
            (ResumeDecision::Fresh, false, None)
        ));
        assert!(matches!(
            classify_resume(&home, &app_b, b.as_str(), &child, "ws", "rid"),
            (ResumeDecision::Fresh, true, None)
        ));
        let mut retry = RemoteTask {
            issue_id: Some("i".into()),
            agent_id: Some("agent".into()),
            ..child
        };
        let classify =
            |task: &RemoteTask| classify_resume(&home, &app_a, &alias, task, "ws", "rid").0;
        assert!(matches!(classify(&retry), ResumeDecision::Fresh));
        let mut run = app_a.run_status("local-task", "local-run").unwrap();
        run.task_uuid = Some("task-uuid".into());
        run.uuid = Some("run-uuid".into());
        run.execution.remote_managed = Some(true);
        let path = app_a.paths.run_file(&run.task_id, &run.id);
        write_json(&path, &run).unwrap();
        let mut owner = claimed_owner(&retry);
        owner.project_id = app_a.paths.project_id.clone();
        home.with_state(|s| {
            s.remote_task_conversations
                .as_mut()
                .unwrap()
                .get_mut("remote")
                .unwrap()
                .owner = Some(owner);
            (true, ())
        })
        .unwrap();
        assert!(matches!(classify(&retry), ResumeDecision::Resume { .. }));
        retry.force_fresh_session = Some(true);
        assert!(matches!(classify(&retry), ResumeDecision::Fresh));
        retry.force_fresh_session = None;
        retry.agent_id = Some("sibling".into());
        assert!(matches!(classify(&retry), ResumeDecision::Fresh));
        retry.agent_id = Some("agent".into());
        run.uuid = Some("replacement".into());
        write_json(&path, &run).unwrap();
        assert!(matches!(classify(&retry), ResumeDecision::Fresh));
    }

    #[test]
    fn recover_remote_work_dir_sessions_pauses_only_checkpointed_orphan_runs() {
        let directory = tempdir().unwrap();
        let work_dir = Utf8PathBuf::from_path_buf(directory.path().join("ws")).unwrap();
        std::fs::create_dir_all(work_dir.as_std_path()).unwrap();
        let home_app = recovery_test_home_app(&directory);
        let work_dir_str = work_dir.as_str().to_string();

        // checkpoint 指向的孤儿 run（崩溃遗留 Running）。
        seed_workspace_run(
            &home_app,
            &work_dir_str,
            "task-ckpt",
            "run-ckpt",
            RunStatus::Running,
        );
        // 同 work_dir 未登记 checkpoint 的 Running run：定点自愈不触碰（不扫全量历史）。
        seed_workspace_run(
            &home_app,
            &work_dir_str,
            "task-other",
            "run-other",
            RunStatus::Running,
        );

        home_app
            .with_state(|state| {
                state.remote_task_conversations = Some(std::collections::HashMap::from([(
                    "t-remote".to_string(),
                    RemoteTaskConversation {
                        local_task_id: "task-ckpt".to_string(),
                        local_run_id: "run-ckpt".to_string(),
                        session_id: Some("acp-sess".to_string()),
                        work_dir: Some(work_dir_str.clone()),
                        owner: None,
                    },
                )]));
                (true, ())
            })
            .unwrap();

        recover_remote_work_dir_sessions(&home_app);

        let workspace_app = home_app.with_repo_root(work_dir, home_app.config.clone());
        let checkpointed = workspace_app.run_status("task-ckpt", "run-ckpt").unwrap();
        assert_eq!(checkpointed.status, RunStatus::Paused);
        assert_eq!(
            checkpointed.pause_reason,
            Some(PauseReason::ProcessInterrupted)
        );
        let untouched = workspace_app.run_status("task-other", "run-other").unwrap();
        assert_eq!(
            untouched.status,
            RunStatus::Running,
            "未登记 checkpoint 的 run 不应被定点自愈触碰"
        );
    }

    #[test]
    fn recover_remote_work_dir_sessions_skips_missing_and_non_running_checkpoints() {
        let directory = tempdir().unwrap();
        let work_dir = Utf8PathBuf::from_path_buf(directory.path().join("ws")).unwrap();
        std::fs::create_dir_all(work_dir.as_std_path()).unwrap();
        let home_app = recovery_test_home_app(&directory);
        let work_dir_str = work_dir.as_str().to_string();

        // 已收敛（Paused）的 checkpoint run + 本地已删除（无 run.json）的 checkpoint。
        seed_workspace_run(
            &home_app,
            &work_dir_str,
            "task-paused",
            "run-paused",
            RunStatus::Paused,
        );

        home_app
            .with_state(|state| {
                state.remote_task_conversations = Some(std::collections::HashMap::from([
                    (
                        "t-paused".to_string(),
                        RemoteTaskConversation {
                            local_task_id: "task-paused".to_string(),
                            local_run_id: "run-paused".to_string(),
                            session_id: None,
                            work_dir: Some(work_dir_str.clone()),
                            owner: None,
                        },
                    ),
                    (
                        "t-deleted".to_string(),
                        RemoteTaskConversation {
                            local_task_id: "task-deleted".to_string(),
                            local_run_id: "run-deleted".to_string(),
                            session_id: None,
                            work_dir: Some(work_dir_str.clone()),
                            owner: None,
                        },
                    ),
                ]));
                (true, ())
            })
            .unwrap();

        // 两者皆跳过：Paused 保持原状态（pause_reason 不被改写），缺失 run 不报错。
        recover_remote_work_dir_sessions(&home_app);

        let workspace_app = home_app.with_repo_root(work_dir, home_app.config.clone());
        let paused = workspace_app
            .run_status("task-paused", "run-paused")
            .unwrap();
        assert_eq!(paused.status, RunStatus::Paused);
        assert_eq!(paused.pause_reason, None, "已收敛的 run 不应被重复处理");
    }

    #[test]
    fn live_tasks_keep_running_before_pending_and_deduplicate_remote_identity() {
        let rows = merge_live_tasks(
            vec![task_vm("r", "running")],
            vec![task_vm("r", "queued"), task_vm("p", "queued")],
        );
        assert_eq!(
            rows.iter()
                .map(|t| (t.id.as_str(), t.status.as_str()))
                .collect::<Vec<_>>(),
            [("r", "running"), ("p", "queued")]
        );
    }

    fn task_vm(id: &str, status: &str) -> RemoteTaskVm {
        RemoteTaskVm {
            id: id.into(),
            issue_ref: None,
            status: status.into(),
            workspace_id: String::new(),
            title: id.into(),
            last_activity_at: None,
            requirement: None,
            local_task_id: None,
            run_id: None,
            project_id: None,
            kind: None,
            readiness: None,
            attachments: Vec::new(),
            dpms_link_pending: false,
            node_delivery_unavailable: false,
        }
    }

    // ---- 改动十八（🔴）：start 响应丢失消歧决策（decide_start_failure_action 纯逻辑固化）----
    // 决策表：get_task_status 返回值 → 如何收尾，避免盲目 release 致 running 永久卡死。
    #[test]
    fn start_failure_action_continue_when_running() {
        // start 实际成功（响应丢失）→ server 已 running，与本地 run 一致 → 继续，不收尾。
        assert_eq!(
            decide_start_failure_action(Some("running")),
            StartFailureAction::Continue
        );
    }

    #[test]
    fn start_failure_action_recognizes_completed_as_already_started() {
        assert_eq!(
            decide_start_failure_action(Some("completed")),
            StartFailureAction::Completed,
            "a successful terminal task must not be released as an unstarted send"
        );
    }

    #[test]
    fn start_failure_action_rollback_when_other_non_running_status() {
        // 仍 dispatched（start 未生效）/ queued（已被 requeue）/ 终态化（failed/cancelled）→
        // release 回滚（dispatched→queued CAS；对非 dispatched 幂等 no-op）。
        for status in ["dispatched", "queued", "failed", "cancelled"] {
            assert_eq!(
                decide_start_failure_action(Some(status)),
                StartFailureAction::RollbackRelease,
                "status={status} 应回滚 release"
            );
        }
    }

    #[test]
    fn start_failure_action_terminate_when_status_unknown() {
        // 查询本身失败（None）→ 无法确认是否已 running → 终态化（fail_task），不能 release
        // （release 对 running 是 no-op 会致孤儿）。fail 是唯一能终结 running 的确定动作。
        assert_eq!(
            decide_start_failure_action(None),
            StartFailureAction::Terminate
        );
    }

    #[test]
    fn start_failure_action_is_status_sensitive_not_truthy() {
        // 守恒：仅精确 "running" 继续；任意非 running 字符串（含含 running 子串的怪值）一律回滚。
        assert_eq!(
            decide_start_failure_action(Some("Running")),
            StartFailureAction::RollbackRelease
        );
        assert_eq!(
            decide_start_failure_action(Some("running ")),
            StartFailureAction::RollbackRelease
        );
        assert_eq!(
            decide_start_failure_action(Some("not-running")),
            StartFailureAction::RollbackRelease
        );
    }

    // ---- M5-bu：issue 附件文件名归一 / 消歧 / 中转 staging（纯逻辑固化）----

    #[test]
    fn sanitize_attachment_filename_strips_path_and_invalid_chars() {
        // server 文件名是不可信输入：路径成分剥离（防穿越）+ Windows 非法字符/控制字符替换。
        assert_eq!(
            sanitize_attachment_filename("..\\evil\\多值测试样本.zip", "id-1"),
            "多值测试样本.zip"
        );
        assert_eq!(
            sanitize_attachment_filename("../../etc/passwd", "id-1"),
            "passwd"
        );
        assert_eq!(
            sanitize_attachment_filename("a<b>c:d\"e|f?g*h.png", "id-1"),
            "a_b_c_d_e_f_g_h.png"
        );
        assert_eq!(
            sanitize_attachment_filename("bad\u{0007}name.txt", "id-1"),
            "bad_name.txt"
        );
        // 尾部点/空格（Windows 要求 basename 不以此结尾）。
        assert_eq!(sanitize_attachment_filename("report..  ", "id-1"), "report");
    }

    #[test]
    fn sanitize_attachment_filename_avoids_windows_reserved_names() {
        // 保留设备名（含带扩展名变体，stem 命中即非法）→ 前置下划线；大小写不敏感。
        assert_eq!(sanitize_attachment_filename("CON", "id-1"), "_CON");
        assert_eq!(
            sanitize_attachment_filename("Com1.txt", "id-1"),
            "_Com1.txt"
        );
        assert_eq!(
            sanitize_attachment_filename("lpt9.log", "id-1"),
            "_lpt9.log"
        );
        // 近似名不受影响（stem 未精确命中保留表）。
        assert_eq!(
            sanitize_attachment_filename("console.txt", "id-1"),
            "console.txt"
        );
        assert_eq!(
            sanitize_attachment_filename("config.json", "id-1"),
            "config.json"
        );
    }

    #[test]
    fn sanitize_attachment_filename_falls_back_and_caps_length() {
        // 空 / 纯路径分隔 / 纯非法字符 → 回退附件 id；id 也空 → 兜底常量。
        assert_eq!(sanitize_attachment_filename("", "att-id-1"), "att-id-1");
        assert_eq!(
            sanitize_attachment_filename("///\\\\", "att-id-1"),
            "att-id-1"
        );
        assert_eq!(sanitize_attachment_filename("...", ""), "attachment");
        assert_eq!(sanitize_attachment_filename("", ""), "attachment");
        // 超长限截保扩展名（180 字符上限；stem 截断、.zip 保留）。
        let long = format!("{}.zip", "很".repeat(200));
        let capped = sanitize_attachment_filename(&long, "id-1");
        assert_eq!(capped.chars().count(), ATTACHMENT_FILENAME_MAX_CHARS);
        assert!(capped.ends_with(".zip"));
        // 超长“扩展名”（>40 字符的 dot 后缀）视为乱串不保留，直接截断。
        let no_ext = sanitize_attachment_filename(&"a".repeat(300), "id-1");
        assert_eq!(no_ext.chars().count(), ATTACHMENT_FILENAME_MAX_CHARS);
        assert!(!no_ext.contains('.'));
    }

    #[test]
    fn disambiguate_attachment_filename_dedupes_with_sequence() {
        // create 侧 fs::copy 按 basename 落 authoring/inputs，同名互相覆盖 → 并入前必须唯一：
        // 首个直接占用；重名在扩展名前加 -2/-3；与既有占用名（composer 本地附件）同样消歧。
        let mut used = HashSet::new();
        assert_eq!(
            disambiguate_attachment_filename("样本.zip", &mut used),
            "样本.zip"
        );
        assert_eq!(
            disambiguate_attachment_filename("样本.zip", &mut used),
            "样本-2.zip"
        );
        assert_eq!(
            disambiguate_attachment_filename("样本.zip", &mut used),
            "样本-3.zip"
        );
        // 序号插在扩展名前；无扩展名整体为 stem。
        let mut used2 = HashSet::from(["本地已有.txt".to_string()]);
        assert_eq!(
            disambiguate_attachment_filename("本地已有.txt", &mut used2),
            "本地已有-2.txt"
        );
        let mut used3 = HashSet::new();
        assert_eq!(
            disambiguate_attachment_filename("README", &mut used3),
            "README"
        );
        assert_eq!(
            disambiguate_attachment_filename("README", &mut used3),
            "README-2"
        );
    }

    #[test]
    fn remote_skill_preview_body_strips_frontmatter_only() {
        // 有效 frontmatter（含至少一个字段）→ 剥离后返回正文（仅吃掉闭合围栏后的首个换行，
        // 作者写的空行保留；Markdown 渲染会忽略前导空白，无需二次规整）。
        let with_fm = "---\nname: demo\n---\n\n# 正文标题\n\n正文段落。";
        assert_eq!(
            remote_skill_preview_body(with_fm),
            "\n# 正文标题\n\n正文段落。"
        );
        // 开头的水平分割线（`---` 后直接空行/正文，零字段）不是 frontmatter → 原样返回。
        let hr = "---\n\n这是一段以水平分割线开头的正文。";
        assert_eq!(remote_skill_preview_body(hr), hr);
        // 无 frontmatter 的普通正文 → 原样返回。
        let plain = "# 直接正文\n\n没有 frontmatter。";
        assert_eq!(remote_skill_preview_body(plain), plain);
    }

    /// 用实际 GET 计数；staging 返回即停止接收，无预设请求数或 sleep。
    async fn stage_with_request_log(
        token: Option<&str>,
        excluded: &[&str],
    ) -> (IssueAttachmentStaging, Vec<String>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = crate::multica::client::test_client(format!(
            "http://{}",
            listener.local_addr().unwrap()
        ));
        let task: RemoteTask = serde_json::from_value(serde_json::json!({
            "id": uuid::Uuid::new_v4().to_string(), "status": "dispatched", "auth_token": token,
            "issue_attachments": [
                {"id":"removed", "filename":"same.pdf"},
                {"id":"kept", "filename":"same.pdf"},
                {"id":"new-at-claim", "filename":"new.txt"}
            ]
        }))
        .unwrap();
        let excluded: Vec<String> = excluded.iter().map(|id| id.to_string()).collect();
        let mut names = HashSet::new();
        let stage = stage_issue_attachments(&client, &task, &excluded, &mut names);
        tokio::pin!(stage);
        let mut requests = Vec::new();
        let server = async {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                requests.push(lines.next_line().await.unwrap().unwrap());
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() {
                        break;
                    }
                }
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await
                    .unwrap();
            }
        };
        let staging = tokio::select! {
            result = &mut stage => result.unwrap(),
            () = server => unreachable!(),
        };
        (staging, requests)
    }

    #[tokio::test]
    async fn stage_issue_attachments_excludes_only_selected_ids_from_claim() {
        let (staging, requests) =
            stage_with_request_log(Some("mat_x"), &["removed", "removed", "no-longer-present"])
                .await;
        let dir = staging.dir.unwrap();
        for path in &staging.paths {
            assert_eq!(std::fs::read(path).unwrap(), b"ok");
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            requests,
            [
                "GET /api/attachments/kept/download HTTP/1.1",
                "GET /api/attachments/new-at-claim/download HTTP/1.1"
            ]
        );
        assert_eq!(
            staging.paths,
            [
                dir.join("same.pdf").to_string_lossy(),
                dir.join("new.txt").to_string_lossy()
            ]
        );
        assert!(staging.failures.is_empty());
    }

    #[tokio::test]
    async fn stage_issue_attachments_all_excluded_skips_io_with_or_without_token() {
        for token in [Some("mat_x"), None] {
            let (staging, requests) =
                stage_with_request_log(token, &["new-at-claim", "removed", "kept"]).await;
            if let Some(dir) = &staging.dir {
                std::fs::remove_dir_all(dir).unwrap();
            }
            assert!(requests.is_empty());
            assert!(staging.dir.is_none());
            assert!(staging.paths.is_empty());
            assert!(staging.failures.is_empty());
        }
    }

    #[tokio::test]
    async fn stage_issue_attachments_excluded_ids_do_not_become_token_failures() {
        let (staging, requests) = stage_with_request_log(None, &["removed", "new-at-claim"]).await;
        assert!(requests.is_empty());
        assert!(staging.dir.is_none());
        assert_eq!(staging.failures.len(), 1);
        assert_eq!(staging.failures[0].filename, "same.pdf");
    }

    #[tokio::test]
    async fn stage_issue_attachments_empty_list_is_zero_cost_noop() {
        // 兼容性契约：无附件（绝大多数任务：issue 无附件 / 非 issue 任务 / 旧 server 缺键）→
        // 不建目录、不取令牌、无失败——发送路径零行为变化。
        let client = MulticaClient::new("http://127.0.0.1:9", Some("pat".to_string())).unwrap();
        let task = RemoteTask {
            id: "t-no-att".into(),
            status: "queued".into(),
            auth_token: None,
            issue_attachments: Vec::new(),
            ..minimal_remote_task()
        };
        let staging = stage_issue_attachments(&client, &task, &[], &mut HashSet::new())
            .await
            .unwrap();
        assert!(staging.dir.is_none());
        assert!(staging.paths.is_empty());
        assert!(staging.failures.is_empty());
    }

    #[tokio::test]
    async fn stage_issue_attachments_missing_token_records_soft_failures() {
        // 令牌缺失（server 契约异常：新 server 发附件必发令牌）→ 全部附件软失败、不建目录、
        // 不硬失败（任务仍可启动，agent 据清单与用户确认替代来源）。
        let client = MulticaClient::new("http://127.0.0.1:9", Some("pat".to_string())).unwrap();
        let task = RemoteTask {
            id: "t-no-token".into(),
            status: "queued".into(),
            auth_token: None,
            issue_attachments: vec![
                IssueAttachment {
                    id: "a1".into(),
                    filename: "多值测试样本.zip".into(),
                    content_type: None,
                },
                IssueAttachment {
                    id: "a2".into(),
                    filename: "  ".into(),
                    content_type: None,
                },
            ],
            ..minimal_remote_task()
        };
        let staging = stage_issue_attachments(&client, &task, &[], &mut HashSet::new())
            .await
            .unwrap();
        assert!(staging.dir.is_none());
        assert!(staging.paths.is_empty());
        assert_eq!(staging.failures.len(), 2);
        assert_eq!(staging.failures[0].filename, "多值测试样本.zip");
        assert_eq!(staging.failures[0].reason, "task token missing");
        // 空白文件名回退附件 id（清单可辨识）。
        assert_eq!(staging.failures[1].filename, "a2");
    }

    #[tokio::test]
    async fn stage_issue_attachments_download_failure_is_soft() {
        // 逐文件下载失败（连接拒绝模拟网络失败）→ 软失败记录原因、不阻断其余附件、不报错：
        // 局部失败隔离（state-lifecycle §7）。
        let client = MulticaClient::new("http://127.0.0.1:9", Some("pat".to_string())).unwrap();
        let task = RemoteTask {
            id: "t-dl-fail".into(),
            status: "queued".into(),
            auth_token: Some("mat_x".into()),
            issue_attachments: vec![IssueAttachment {
                id: "a1".into(),
                filename: "需求说明.pdf".into(),
                content_type: None,
            }],
            ..minimal_remote_task()
        };
        let staging = stage_issue_attachments(&client, &task, &[], &mut HashSet::new())
            .await
            .unwrap();
        assert!(staging.paths.is_empty());
        assert_eq!(staging.failures.len(), 1);
        assert_eq!(staging.failures[0].filename, "需求说明.pdf");
        // 路由契约（webank file.go：/api/attachments/{id} 是元数据 JSON，文件本体在
        // /download 子路径）——错误串与真实请求共用同一 path 变量，此处即钉住请求路由。
        assert!(
            staging.failures[0]
                .reason
                .contains("GET /api/attachments/a1/download")
        );
        // 中转目录已建（硬失败边界之外）→ 清理交调用方，stage 自身不删。
        let dir = staging.dir.expect("staging dir created for downloads");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stage_issue_attachments_dir_creation_failure_is_hard() {
        // 硬失败边界：中转目录路径被同名文件占用（磁盘/权限异常的确定性模拟）→
        // AttachmentStageFailed（调用方 release 回滚），不吞错。
        let client = MulticaClient::new("http://127.0.0.1:9", Some("pat".to_string())).unwrap();
        let task = RemoteTask {
            id: "t-dir-clash".into(),
            status: "queued".into(),
            auth_token: Some("mat_x".into()),
            issue_attachments: vec![IssueAttachment {
                id: "a1".into(),
                filename: "spec.pdf".into(),
                content_type: None,
            }],
            ..minimal_remote_task()
        };
        let blocked = std::env::temp_dir().join("gold-band-multica-attachments-t-dir-clash");
        std::fs::write(&blocked, b"not a dir").unwrap();
        let error = stage_issue_attachments(&client, &task, &[], &mut HashSet::new())
            .await
            .unwrap_err();
        assert!(matches!(error, MulticaError::AttachmentStageFailed(_)));
        assert_eq!(error.code(), "multica.attachment-stage-failed");
        std::fs::remove_file(&blocked).unwrap();
    }

    /// 构造最小 RemoteTask（staging 只消费 id / status? / auth_token / issue_attachments，
    /// 其余字段不参与；用 JSON 反序列化免去逐字段字面量，也顺带锁 wire 兼容）。
    fn minimal_remote_task() -> RemoteTask {
        serde_json::from_str(
            r#"{"id":"t-min","status":"queued","auth_token":null,"issue_attachments":[]}"#,
        )
        .unwrap()
    }
}
