//! Multica 看板、执行链接、本地历史和 Skill 同步。issue 镜像不授予执行权限。

pub(crate) mod resume;

use std::collections::{BTreeMap, HashSet};

use camino::Utf8PathBuf;
use gold_band::app::App;
use gold_band::domain::{PauseReason, RunStatus};
use gold_band::frontmatter::parse_optional_frontmatter_document;
use tauri::{AppHandle, Manager, State};
use tracing::{info, warn};

use crate::commands::{
    CommandErrorVm, CommandResult, command_error, schedule_agent_command_catalog_refresh,
};
use crate::multica::board::build_issue_board;
use crate::multica::client::MulticaClient;
use crate::multica::config::{MulticaSettingsVm, get_pat, multica_base_url, multica_settings};
use crate::multica::error::MulticaError;
use crate::multica::local_skills::{assemble_pulled_skill_md, multica_skill_dir_name};
use crate::multica::skill_pull::{
    MulticaPullItemResultVm, MulticaPullReportVm, MulticaSkillPullCancel, SkillPullBusy,
    SkillPullEvent,
};
use crate::multica::state::{MulticaRuntimeState, SharedMulticaState};
use crate::multica::vm::{
    MulticaSkillDetailVm, MulticaSkillListItemVm, RemoteExecutionSummaryVm, RemoteIssueBoardVm,
    RemoteTaskVm,
};
use crate::remote::remote_task_source;
use crate::state::DesktopState;
use crate::view_models_conversation::ConversationRunLocatorVm;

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
/// execution summary or task history participates in issue discovery.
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
        let read = guard.board_access.begin(*binding, id);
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
    let _binding = sync
        .current_binding(result.binding_generation)
        .map_err(|e| command_error(e.into()))?;
    let config = state.context().map_err(command_error)?.config;
    result.workspaces = config.desktop_multica_workspaces;
    result.last_active_workspace_id = config.desktop_multica_active_workspace_id;
    let mut guard = shared.lock().map_err(|_| lock_error())?;
    result.auth_invalidated = guard.auth_invalidated;
    if cancelled || (board.is_some() && lease.as_ref().is_some_and(|lease| !lease.take())) {
        guard.board_access.observe_board(&id, read, false, false);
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
            .observe_board(&id, read, denied, board.is_some());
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

fn can_read_execution(
    runtime: &MulticaRuntimeState,
    generation: u64,
    config: &gold_band::config::RuntimeConfig,
    workspace: &str,
) -> bool {
    !runtime.auth_invalidated
        && !runtime.board_access.is_inaccessible(generation, workspace)
        && get_pat(config).is_some()
        && config
            .desktop_multica_workspaces
            .iter()
            .any(|w| w.id == workspace)
}

/// 只投影本机在飞会话。无需注册 runtime，也不查询远程任务或读取历史。
#[tauri::command]
pub async fn get_remote_execution_summary<R: tauri::Runtime>(
    app_handle: AppHandle<R>,
    state: State<'_, DesktopState>,
    shared: State<'_, SharedMulticaState>,
    workspace_id: String,
) -> CommandResult<RemoteExecutionSummaryVm> {
    let sync = app_handle.state::<crate::multica::loop_::WorkspaceSync>();
    let binding = sync.binding().map_err(|e| command_error(e.into()))?;
    let context = state.context().map_err(command_error)?;
    let guard = shared.lock().map_err(|_| lock_error())?;
    let sync_complete = can_read_execution(&guard, *binding, &context.config, &workspace_id);
    let tasks = if sync_complete {
        guard
            .active_runs
            .iter()
            .filter(|(_, run)| run.workspace_id == workspace_id)
            .map(|(id, run)| RemoteTaskVm::from_active_run(id, run))
            .collect()
    } else {
        Vec::new()
    };
    Ok(RemoteExecutionSummaryVm {
        binding_generation: *binding,
        workspace_id,
        tasks,
        sync_complete,
    })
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
            Ok(can_read_execution(
                &guard,
                generation,
                config,
                &workspace_id,
            ))
        };
    let (mut result, context) = {
        let binding = sync.binding().map_err(|e| command_error(e.into()))?;
        let context = state.context().map_err(command_error)?;
        let result = RemoteExecutionSummaryVm {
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
                .map(RemoteTaskVm::from_completed)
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

/// 启动阶段仅收敛 checkpoint 指向的本机孤儿 run。工作目录可能不在会话索引内，
/// 因此在后台按 locator 定点暂停，不扫描完整历史，不向远端发起恢复或状态查询。
pub fn recover_remote_work_dir_sessions(home_app: &App) {
    let conversations = home_app
        .load_state()
        .ok()
        .and_then(|state_cfg| state_cfg.remote_task_conversations)
        .unwrap_or_default();
    let conv_count = conversations.len();
    if conversations.is_empty() {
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

fn history_lock_error<T>(err: std::sync::TryLockError<T>) -> CommandErrorVm {
    match err {
        std::sync::TryLockError::WouldBlock => command_error(MulticaError::HistoryBusy.into()),
        std::sync::TryLockError::Poisoned(_) => lock_error(),
    }
}

/// 移出终态行的「最近完成」历史条目（`remote_completed_tasks`，真删除）。
/// 仅影响本地历史；删除后广播任务列表刷新，不触发远端操作。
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

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::config::{RemoteTaskConversation, RuntimeConfig};
    use gold_band::domain::{NodeOutcome, NodeType, RoundTrigger, VERSION};
    use gold_band::runtime::{NodeState, RoundState, RunState, TaskState};
    use gold_band::storage::{StoragePathConfig, write_json};
    use tempfile::tempdir;

    fn board_app(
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

    #[tokio::test]
    async fn execution_summary_only_links_local_runs_without_legacy_requests() {
        use crate::multica::state::ActiveRemoteRun;
        let root = tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = board_app(&root, &listener);
        let shared = app.state::<SharedMulticaState>();
        for workspace in ["ws", "other"] {
            shared.lock().unwrap().register_active_run(
                workspace,
                ActiveRemoteRun {
                    transcript_delivery: Default::default(),
                    workspace_id: workspace.into(),
                    local_project_id: "project".into(),
                    local_task_id: "task".into(),
                    local_run_id: "run".into(),
                    issue_id: Some("i".into()),
                    title: None,
                    started_at: "now".into(),
                    issue_kind: None,
                },
            );
        }
        let summary = || {
            get_remote_execution_summary(
                app.handle().clone(),
                app.state(),
                app.state(),
                "ws".into(),
            )
        };
        let result = tokio::select! {
            result = summary() => result.unwrap(),
            _ = listener.accept() => panic!("execution summary must not fetch legacy tasks"),
        };
        assert!(result.sync_complete);
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].id, "ws");
        assert_eq!(result.tasks[0].status, "running");
        assert_eq!(result.tasks[0].run_id.as_deref(), Some("run"));
        shared
            .lock()
            .unwrap()
            .board_access
            .revoke_workspace(0, "ws");
        let denied = summary().await.unwrap();
        assert!(!denied.sync_complete);
        assert!(denied.tasks.is_empty());
    }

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
}
