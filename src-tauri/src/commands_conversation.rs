use base64::Engine;
use camino::Utf8PathBuf;
use gold_band::app::App;
use gold_band::config::{
    ConversationAllowedWorkflowRef, ConversationAutoConfig, ConversationDirectConfig,
    ConversationDynamicAgentRef, ConversationDynamicControl, ConversationPin, ConversationRunMode,
    ConversationRunModeEntry, ConversationWorkspaceEntry, DesktopUiMode,
};
use gold_band::provider::ConversationPromptInput;
use gold_band::storage::GoldBandPaths;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::time::Instant;
use tauri::{AppHandle, State};
use tracing::{info, warn};
use uuid::Uuid;

use crate::commands::{
    CommandErrorVm, CommandResult, command_error, configure_conversation_runtime_callbacks,
    resolve_command_app, spawn_blocking_command, validate_prompt_workspace_files,
    validate_runtime_workspace_for_command,
};
use crate::conversation_attention::{
    ConversationTerminalResultAcknowledgementVm, ConversationTerminalResultVm,
    acknowledge_terminal_result, mark_terminal_result_unread, remove_task_attention,
};
use crate::conversation_workspace::{
    app_for_workspace, project_id_for_workspace, project_ids_match, remove_workspace_from_state,
    workspace_entry_for_project,
};
use crate::state::{DesktopContext, DesktopState, provision_project_manifest_for_desktop};
use crate::view_models::ContentVm;
use crate::workspace_files::WorkspaceFileRuntime;

fn scheduled_service_error(
    error: crate::scheduled_service::ScheduledServiceError,
) -> CommandErrorVm {
    let mut params = error.params;
    if let Some(trace_id) = error.trace_id {
        if let Some(object) = params.as_object_mut() {
            object.insert("traceId".to_string(), serde_json::json!(trace_id));
        }
    }
    CommandErrorVm::new(error.code.to_string(), params)
}
async fn runtime_workspace_entry_for_project(
    state: &gold_band::config::StateConfig,
    project_id: &str,
) -> CommandResult<(String, String)> {
    let (workspace_path, resolved_project_id) = workspace_entry_for_project(state, project_id)
        .ok_or_else(|| {
            CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({ "projectId": project_id }),
            )
        })?;
    validate_runtime_workspace_for_command(&resolved_project_id, &workspace_path).await?;
    Ok((workspace_path, resolved_project_id))
}
fn validate_scheduled_runtime_settings_input(
    input: &crate::view_models_conversation::ScheduledRuntimeSettingsInputVm,
) -> crate::scheduled_service::ScheduledServiceResult<()> {
    use gold_band::scheduler::queue::{
        MAX_OCCURRENCE_RETENTION_DAYS, MIN_OCCURRENCE_RETENTION_DAYS,
    };

    if !(MIN_OCCURRENCE_RETENTION_DAYS..=MAX_OCCURRENCE_RETENTION_DAYS)
        .contains(&input.occurrence_retention_days)
    {
        return Err(crate::scheduled_service::ScheduledServiceError::new(
            gold_band::scheduler::occurrence::ScheduledErrorCode::ValidationFailed,
            serde_json::json!({
                "field": "occurrenceRetentionDays",
                "minimum": MIN_OCCURRENCE_RETENTION_DAYS,
                "maximum": MAX_OCCURRENCE_RETENTION_DAYS,
                "actual": input.occurrence_retention_days,
            }),
        ));
    }
    Ok(())
}

fn scheduled_runtime_settings_vm(
    config: &gold_band::config::RuntimeConfig,
    power: crate::scheduled_runtime::power::ScheduledPowerStatus,
) -> crate::view_models_conversation::ScheduledRuntimeSettingsVm {
    crate::view_models_conversation::ScheduledRuntimeSettingsVm {
        keep_awake_enabled: config.scheduled_keep_awake_enabled,
        keep_awake_effective: power.effective,
        completion_notifications_enabled: config.scheduled_completion_notifications_enabled,
        enabled_job_count: power.enabled_job_count,
        occurrence_retention_days: config.scheduled_occurrence_retention_days,
        power_error_code: power.error.map(|error| error.code.to_string()),
    }
}

#[tauri::command]
pub fn get_scheduled_runtime_settings(
    state: State<'_, DesktopState>,
) -> CommandResult<crate::view_models_conversation::ScheduledRuntimeSettingsVm> {
    let context = state.context().map_err(command_error)?;
    let power = state.scheduled_power_status().map_err(command_error)?;
    Ok(scheduled_runtime_settings_vm(&context.config, power))
}

#[tauri::command]
pub fn save_scheduled_runtime_settings(
    state: State<'_, DesktopState>,
    input: crate::view_models_conversation::ScheduledRuntimeSettingsInputVm,
) -> CommandResult<crate::view_models_conversation::ScheduledRuntimeSettingsVm> {
    validate_scheduled_runtime_settings_input(&input).map_err(scheduled_service_error)?;

    let app = state.app().map_err(command_error)?;
    let mut settings = app.load_settings().map_err(command_error)?;
    settings.scheduled_keep_awake_enabled = Some(input.keep_awake_enabled);
    settings.scheduled_completion_notifications_enabled =
        Some(input.completion_notifications_enabled);
    settings.scheduled_occurrence_retention_days = Some(input.occurrence_retention_days);
    app.save_settings(&settings).map_err(command_error)?;
    state
        .update_settings_config(&settings)
        .map_err(command_error)?;
    let power = state
        .reconcile_scheduled_power_setting()
        .map_err(command_error)?;
    let context = state.context().map_err(command_error)?;
    Ok(scheduled_runtime_settings_vm(&context.config, power))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptQueueSettingsVm {
    pub confirm_interrupt: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptQueueSettingsInputVm {
    pub confirm_interrupt: bool,
}

#[tauri::command]
pub fn get_prompt_queue_settings(
    state: State<'_, DesktopState>,
) -> CommandResult<PromptQueueSettingsVm> {
    let context = state.context().map_err(command_error)?;
    Ok(PromptQueueSettingsVm {
        confirm_interrupt: context.config.confirm_queued_prompt_interrupt,
    })
}

#[tauri::command]
pub async fn save_prompt_queue_settings(
    state: State<'_, DesktopState>,
    input: PromptQueueSettingsInputVm,
) -> CommandResult<PromptQueueSettingsVm> {
    let app = state.app().map_err(command_error)?;
    let settings = spawn_blocking_command(move || {
        let mut settings = app.load_settings().map_err(command_error)?;
        settings.confirm_queued_prompt_interrupt = Some(input.confirm_interrupt);
        app.save_settings(&settings).map_err(command_error)?;
        Ok(settings)
    })
    .await?;
    state
        .update_settings_config(&settings)
        .map_err(command_error)?;
    let context = state.context().map_err(command_error)?;
    Ok(PromptQueueSettingsVm {
        confirm_interrupt: context.config.confirm_queued_prompt_interrupt,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRunModeSettingsVm {
    pub mode: ConversationRunMode,
    pub workflow_template_id: Option<String>,
    #[serde(default)]
    pub optional_entry_preferences: std::collections::HashMap<String, bool>,
    pub direct_config: Option<crate::view_models_conversation::ConversationDirectConfigVm>,
    #[serde(default)]
    pub direct_preferences: std::collections::HashMap<
        String,
        crate::view_models_conversation::ConversationDirectConfigVm,
    >,
    pub auto_config: Option<crate::view_models_conversation::ConversationAutoConfigVm>,
}

fn validate_direct_capabilities(
    state: &DesktopState,
    input: &crate::view_models_conversation::ConversationCreateInputVm,
    result: &mut crate::view_models_conversation::ConversationValidationResultVm,
) -> CommandResult<()> {
    if input.run_mode != ConversationRunMode::Direct.as_str() {
        return Ok(());
    }
    let Some(config) = input.direct_config.as_ref() else {
        return Ok(());
    };
    let Ok(agent_id) = gold_band::config::ManagedAgentId::from_str(&config.agent_type) else {
        return Ok(());
    };
    let Some((_, Some(diagnostic))) = state.agent_observation(&agent_id).map_err(command_error)?
    else {
        return Ok(());
    };
    validate_direct_observation(&agent_id, config, &diagnostic, result);
    Ok(())
}

fn validate_direct_observation(
    agent_id: &gold_band::config::ManagedAgentId,
    config: &ConversationDirectConfig,
    diagnostic: &gold_band::config::ProviderDiagnosticSnapshot,
    result: &mut crate::view_models_conversation::ConversationValidationResultVm,
) {
    // This is the same advisory projection as the Agent picker. Executable
    // bindings still require current launch validation at plan admission.
    let (_, current) = gold_band::config::agent_launch_projection(
        agent_id,
        diagnostic.config_fingerprint.as_deref(),
    );
    if !current {
        return;
    }
    if !diagnostic.available {
        result
            .missing_items
            .push(crate::view_models_conversation::ConversationMissingItemVm {
                code: "direct.agent.unavailable".to_string(),
                label: "Selected Direct Agent is unavailable".to_string(),
                recovery_path: "/chat/agents".to_string(),
                params: serde_json::json!({}),
            });
    }
    let models =
        gold_band::provider::supported_models_from_capabilities(diagnostic.capabilities.as_ref());
    if let Some(model_id) = config
        .model_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        && !models.is_empty()
        && !models.iter().any(|model| model.id == model_id)
    {
        result
            .missing_items
            .push(crate::view_models_conversation::ConversationMissingItemVm {
                code: "direct.model.not-found".to_string(),
                label: "Selected model is not supported by this Agent".to_string(),
                recovery_path: "/chat".to_string(),
                params: serde_json::json!({}),
            });
    }
    let modes =
        gold_band::provider::supported_modes_from_capabilities(diagnostic.capabilities.as_ref());
    if let Some(permission_mode) = config
        .permission_mode
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        && !modes.is_empty()
        && !modes.iter().any(|mode| mode.id == permission_mode)
    {
        result
            .missing_items
            .push(crate::view_models_conversation::ConversationMissingItemVm {
                code: "direct.permission.not-found".to_string(),
                label: "Selected permission mode is not supported by this Agent".to_string(),
                recovery_path: "/chat".to_string(),
                params: serde_json::json!({}),
            });
    }
    result.valid = result.missing_items.is_empty();
}

#[tauri::command]
pub fn save_desktop_ui_mode(state: State<'_, DesktopState>, mode: String) -> CommandResult<()> {
    let app = state.app().map_err(command_error)?;
    app.with_state(|state| {
        state.desktop_ui_mode = Some(match mode.as_str() {
            "workbench" => DesktopUiMode::Workbench,
            _ => DesktopUiMode::Conversation,
        });
        (true, ())
    })
    .map_err(command_error)?;
    Ok(())
}

#[tauri::command]
pub async fn get_conversation_sidebar_bootstrap(
    state: State<'_, DesktopState>,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let result = spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        Ok(crate::view_models_conversation::conversation_sidebar_bootstrap_vm(&state))
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_sidebar_bootstrap",
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation sidebar identity loaded"
    );
    result
}

#[tauri::command]
pub async fn get_conversation_task_page(
    state: State<'_, DesktopState>,
    project_id: String,
    cursor: Option<String>,
    limit: Option<usize>,
) -> CommandResult<crate::view_models_conversation::ConversationTaskPageVm> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let log_project_id = project_id.clone();
    let result = spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        let (workspace_path, resolved_project_id) =
            workspace_entry_for_project(&state, &project_id).ok_or_else(|| {
                CommandErrorVm::new(
                    "workspace.not-found",
                    serde_json::json!({ "projectId": project_id }),
                )
            })?;
        let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        crate::view_models_conversation::conversation_task_page_vm(
            &workspace_app,
            &state,
            &resolved_project_id,
            cursor.as_deref(),
            limit.unwrap_or(crate::view_models_conversation::CONVERSATION_TASK_PAGE_DEFAULT_LIMIT),
        )
        .map_err(command_error)
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_task_page",
        project_id = %log_project_id,
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation task page loaded"
    );
    result
}

const GENERATION_HISTORY_DEFAULT_LIMIT: usize = 30;
const GENERATION_HISTORY_MAX_QUERY_CHARS: usize = 256;

#[derive(Serialize, Deserialize)]
struct GenerationHistoryContinuation {
    key: gold_band::storage::sqlite::GenerationHistoryCursor,
    project_id: Option<String>,
    origin: Option<gold_band::runtime::TaskOrigin>,
    query: String,
}

#[tauri::command]
pub async fn get_generation_history_page(
    state: State<'_, DesktopState>,
    project_id: Option<String>,
    origin: Option<gold_band::runtime::TaskOrigin>,
    query: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> CommandResult<crate::view_models_conversation::ConversationRecentTaskPageVm> {
    use crate::view_models_conversation::{
        ConversationListItemErrorVm, ConversationRecentTaskPageVm, ConversationRecentTaskRowVm,
        conversation_task_summary_vm_from_task,
    };
    use gold_band::runtime::{TaskState, validate_task_state};
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        let index = gold_band::storage::sqlite::search_index().ok_or_else(|| {
            CommandErrorVm::new("search.index-unavailable", serde_json::json!({}))
        })?;
        let query = query.as_deref().unwrap_or_default().trim();
        if query.chars().count() > GENERATION_HISTORY_MAX_QUERY_CHARS {
            return Err(CommandErrorVm::new(
                "search.query-invalid",
                serde_json::json!({"maxLength":GENERATION_HISTORY_MAX_QUERY_CHARS}),
            ));
        }
        let invalid_cursor =
            || CommandErrorVm::new("conversation.invalid-cursor", serde_json::json!({}));
        let before: Option<GenerationHistoryContinuation> = cursor
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| invalid_cursor())?;
        if before
            .as_ref()
            .is_some_and(|c| c.project_id != project_id || c.origin != origin || c.query != query)
        {
            return Err(invalid_cursor());
        }

        let mut roots = std::collections::BTreeMap::new();
        let mut owners = std::collections::HashMap::new();
        let mut errors = Vec::new();
        for workspace in &state.conversation_workspaces {
            if project_id
                .as_ref()
                .is_some_and(|id| id != &workspace.project_id)
            {
                continue;
            }
            let paths = GoldBandPaths::new_with_path_config(
                Utf8PathBuf::from(&workspace.workspace_path),
                app.paths.storage_path_config(),
            );
            if paths.project_id != workspace.project_id {
                errors.push(ConversationListItemErrorVm {
                    code: "workspace.identity-mismatch".into(),
                    params: serde_json::json!({"projectId":workspace.project_id}),
                });
                continue;
            }
            roots.insert(workspace.project_id.clone(), paths.tasks_dir().to_string());
            owners.insert(workspace.project_id.as_str(), (workspace, paths));
        }
        if project_id.is_some() && roots.is_empty() && errors.is_empty() {
            return Err(CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({"projectId":project_id}),
            ));
        }
        let (rows, next) = index
            .registered_generation_page(
                &roots,
                origin,
                query,
                before.as_ref().map(|c| &c.key),
                limit.unwrap_or(GENERATION_HISTORY_DEFAULT_LIMIT),
            )
            .map_err(|_| CommandErrorVm::new("search.query-failed", serde_json::json!({})))?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            let (workspace, paths) = &owners[row.key.project_id.as_str()];
            let id = &row.key.task_id;
            // SQLite supplies candidates only. Never give a stale match the locator of
            // its replacement, or read details through an unverified task.json id.
            let task = gold_band::storage::read_json::<TaskState>(&paths.task_file(id))
                .ok()
                .filter(|task| {
                    validate_task_state(task).is_ok()
                        && task.id == *id
                        && task.uuid.as_deref().is_some_and(|uuid| !uuid.is_empty())
                        && match row.task_uuid.as_deref().filter(|uuid| !uuid.is_empty()) {
                            Some(indexed) => task.uuid.as_deref() == Some(indexed),
                            None => query.is_empty(),
                        }
                        && task.origin.map(|o| o.as_str()) == Some(row.origin.as_str())
                        && task.title.as_deref().unwrap_or_default() == row.title
                        && task.description.as_deref().unwrap_or_default() == row.description
                });
            let Some(task) = task else {
                errors.push(ConversationListItemErrorVm {
                    code: "conversation.task-summary-unavailable".into(),
                    params: serde_json::json!({"projectId":workspace.project_id,"taskId":id}),
                });
                continue;
            };
            let pin = state
                .conversation_pins
                .iter()
                .find(|pin| pin.project_id == workspace.project_id && pin.task_id == *id);
            tasks.push(ConversationRecentTaskRowVm {
                workspace_name: workspace.name.clone(),
                task: conversation_task_summary_vm_from_task(
                    paths,
                    &workspace.project_id,
                    &task,
                    pin.is_some(),
                    pin.map(|p| p.order),
                    None,
                ),
            });
        }
        let next_cursor = next
            .map(|key| {
                serde_json::to_string(&GenerationHistoryContinuation {
                    key,
                    project_id,
                    origin,
                    query: query.to_string(),
                })
            })
            .transpose()
            .map_err(|e| command_error(e.into()))?;
        Ok(ConversationRecentTaskPageVm {
            tasks,
            next_cursor,
            errors,
        })
    })
    .await
}

#[tauri::command]
pub async fn get_conversation_task_summary(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    task_uuid: Option<String>,
) -> CommandResult<crate::view_models_conversation::ConversationTaskRowVm> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let state = context.app().load_state().map_err(command_error)?;
        let (workspace_path, project_id) = workspace_entry_for_project(&state, &project_id)
            .ok_or_else(|| CommandErrorVm::new("workspace.not-found", serde_json::json!({})))?;
        let app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        let pin = state
            .conversation_pins
            .iter()
            .find(|pin| pin.project_id == project_id && pin.task_id == task_id);
        let row = crate::view_models_conversation::conversation_task_row_vm(
            &app,
            &project_id,
            &task_id,
            pin.is_some(),
            pin.map(|pin| pin.order),
        )
        .map_err(command_error)?;
        if task_uuid
            .as_ref()
            .is_some_and(|expected| row.task_uuid.as_ref() != Some(expected))
        {
            return Err(CommandErrorVm::new(
                "task.not-found",
                serde_json::json!({ "taskId": task_id }),
            ));
        }
        Ok(row)
    })
    .await
}

#[tauri::command]
pub async fn get_conversation_pinned_task_page(
    state: State<'_, DesktopState>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> CommandResult<crate::view_models_conversation::ConversationPinnedTaskPageVm> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let result = spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        let sources =
            conversation_sidebar_sources(&context, &app, &state).map_err(command_error)?;
        Ok(
            crate::view_models_conversation::conversation_pinned_task_page_vm(
                &state,
                &sources,
                cursor.as_deref(),
                limit.unwrap_or(
                    crate::view_models_conversation::CONVERSATION_PINNED_TASK_PAGE_DEFAULT_LIMIT,
                ),
            ),
        )
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_pinned_task_page",
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation pinned task page loaded"
    );
    result
}

#[tauri::command]
pub async fn get_conversation_recent_task_page(
    state: State<'_, DesktopState>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> CommandResult<crate::view_models_conversation::ConversationRecentTaskPageVm> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let result = spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        let sources =
            conversation_sidebar_sources(&context, &app, &state).map_err(command_error)?;
        Ok(
            crate::view_models_conversation::conversation_recent_task_page_vm(
                &sources,
                cursor.as_deref(),
                limit.unwrap_or(
                    crate::view_models_conversation::CONVERSATION_TASK_PAGE_DEFAULT_LIMIT,
                ),
            ),
        )
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_recent_task_page",
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation recent task page loaded"
    );
    result
}

#[tauri::command]
pub async fn get_conversation_run_summary_page(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    cursor: Option<String>,
    limit: Option<usize>,
) -> CommandResult<crate::view_models_conversation::ConversationRunSummaryPageVm> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let log_project_id = project_id.clone();
    let log_task_id = task_id.clone();
    let result = spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        let (workspace_path, resolved_project_id) =
            workspace_entry_for_project(&state, &project_id).ok_or_else(|| {
                CommandErrorVm::new(
                    "workspace.not-found",
                    serde_json::json!({ "projectId": project_id }),
                )
            })?;
        let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        crate::view_models_conversation::conversation_run_summary_page_vm(
            &workspace_app,
            &resolved_project_id,
            &task_id,
            cursor.as_deref(),
            limit.unwrap_or(crate::view_models_conversation::CONVERSATION_RUN_PAGE_DEFAULT_LIMIT),
        )
        .map_err(command_error)
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_run_summary_page",
        project_id = %log_project_id,
        task_id = %log_task_id,
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation run summary page loaded"
    );
    result
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcknowledgeConversationTerminalResultInput {
    project_id: String,
    task_id: String,
    event_id: String,
}

#[tauri::command]
pub fn acknowledge_conversation_terminal_result(
    state: State<'_, DesktopState>,
    input: AcknowledgeConversationTerminalResultInput,
) -> CommandResult<ConversationTerminalResultAcknowledgementVm> {
    let app = resolve_command_app(&state, Some(&input.project_id))?;
    app.task_show(&input.task_id).map_err(|_| {
        CommandErrorVm::new(
            "task.not-found",
            serde_json::json!({
                "projectId": input.project_id,
                "taskId": input.task_id,
            }),
        )
    })?;
    let _write_guard = state
        .conversation_attention_write_guard()
        .map_err(command_error)?;
    acknowledge_terminal_result(&app, &input.task_id, &input.event_id).map_err(command_error)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkConversationTaskUnreadInput {
    project_id: String,
    task_id: String,
    task_uuid: String,
}

/// Explicit "mark unread": clears the acknowledgement token of the latest
/// Direct terminal result so the existing unread projection (sidebar dot,
/// notifications) reports it again.
#[tauri::command]
pub async fn mark_conversation_task_unread<R: tauri::Runtime>(
    handle: AppHandle<R>,
    input: MarkConversationTaskUnreadInput,
) -> CommandResult<ConversationTerminalResultVm> {
    use tauri::Manager;
    spawn_blocking_command(move || {
        let MarkConversationTaskUnreadInput {
            project_id,
            task_id,
            task_uuid,
        } = input;
        let state = handle.state::<DesktopState>();
        let app = resolve_command_app(&state, Some(&project_id))?;
        if app.paths.project_id != project_id {
            return Err(CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({ "projectId": project_id }),
            ));
        }
        // Match deletion's lock order: task generation, then attention-file write.
        let (_instance, _) = app
            .lock_task_instance(&task_id, &task_uuid)
            .map_err(command_error)?
            .ok_or_else(|| {
                CommandErrorVm::new(
                    "task.not-found",
                    serde_json::json!({ "projectId": &project_id, "taskId": &task_id }),
                )
            })?;
        let _write_guard = state
            .conversation_attention_write_guard()
            .map_err(command_error)?;
        mark_terminal_result_unread(&app, &task_id)
            .map_err(command_error)?
            .ok_or_else(|| {
                CommandErrorVm::new(
                    "conversation.unread-unavailable",
                    serde_json::json!({ "projectId": &project_id, "taskId": &task_id }),
                )
            })
    })
    .await
}

#[tauri::command]
pub fn list_scheduled_tasks(
    state: State<'_, DesktopState>,
    project_id: Option<String>,
) -> CommandResult<Vec<crate::view_models_conversation::ScheduledTaskVm>> {
    let service = state.scheduled_service().map_err(command_error)?;
    service
        .list(project_id.as_deref())
        .map_err(scheduled_service_error)?
        .into_iter()
        .map(|record| {
            let workspace_name = service
                .workspace_name(&record.definition.project_id)
                .map_err(scheduled_service_error)?;
            Ok(
                crate::view_models_conversation::ScheduledTaskVm::from_definition_in_workspace(
                    &record.definition,
                    &workspace_name,
                    record.next_run_at,
                ),
            )
        })
        .collect()
}

fn encode_execution_history_cursor(
    cursor: &gold_band::scheduler::db::ScheduledExecutionHistoryCursor,
) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(cursor).expect("execution history cursor serialization is infallible"),
    )
}

fn decode_execution_history_cursor(
    cursor: &str,
) -> CommandResult<gold_band::scheduler::db::ScheduledExecutionHistoryCursor> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| invalid_occurrence_query("cursor", "invalid-cursor"))?;
    serde_json::from_slice(&bytes).map_err(|_| invalid_occurrence_query("cursor", "invalid-cursor"))
}

#[tauri::command]
pub fn list_scheduled_execution_history(
    state: State<'_, DesktopState>,
    project_id: String,
    scheduled_task_id: String,
    cursor: Option<String>,
    task_id: Option<String>,
    run_id: Option<String>,
) -> CommandResult<crate::view_models_conversation::ScheduledExecutionHistoryPageVm> {
    let cursor = cursor
        .as_deref()
        .map(decode_execution_history_cursor)
        .transpose()?;
    let anchor = match (task_id.as_deref(), run_id.as_deref()) {
        (Some(task_id), Some(run_id)) => Some((task_id, run_id)),
        (None, None) => None,
        _ => return Err(invalid_occurrence_query("anchor", "incomplete-anchor")),
    };
    let page = state
        .scheduled_service()
        .map_err(command_error)?
        .list_execution_history_page_anchored(
            &project_id,
            &scheduled_task_id,
            cursor.as_ref(),
            anchor,
        )
        .map_err(scheduled_service_error)?;
    let app = resolve_command_app(&state, Some(&project_id))?;
    let items = page
        .items
        .into_iter()
        .map(|record| execution_history_vm(&app, record))
        .collect();
    Ok(
        crate::view_models_conversation::ScheduledExecutionHistoryPageVm {
            items,
            next_cursor: page
                .next_cursor
                .as_ref()
                .map(encode_execution_history_cursor),
        },
    )
}

fn execution_history_vm(
    app: &App,
    record: gold_band::scheduler::db::ScheduledExecutionHistoryRecord,
) -> crate::view_models_conversation::ScheduledExecutionHistoryVm {
    use crate::view_models_conversation::{
        ScheduledExecutionHistoryAvailabilityVm as AvailabilityVm,
        ScheduledExecutionHistoryItemErrorVm,
    };

    let (availability, run, error) = match app.run_status(&record.task_id, &record.run_id) {
        Ok(run) => (
            AvailabilityVm::Available,
            Some(crate::view_models_conversation::conversation_run_summary_vm(&run)),
            None,
        ),
        Err(_) => (
            AvailabilityVm::Unavailable,
            None,
            Some(ScheduledExecutionHistoryItemErrorVm {
                code: gold_band::scheduler::occurrence::ScheduledErrorCode::StorageFailed
                    .to_string(),
                params: serde_json::json!({
                    "operation": "load-execution-history-run",
                    "projectId": &record.project_id,
                    "scheduledTaskId": &record.scheduled_task_id,
                    "taskId": &record.task_id,
                    "runId": &record.run_id,
                }),
            }),
        ),
    };
    crate::view_models_conversation::ScheduledExecutionHistoryVm {
        project_id: record.project_id,
        scheduled_task_id: record.scheduled_task_id,
        task_id: record.task_id,
        run_id: record.run_id,
        first_accepted_at: record.first_accepted_at.to_rfc3339(),
        last_accepted_at: record.last_accepted_at.to_rfc3339(),
        occurrence_count: record.occurrence_count,
        latest_occurrence_id: record.latest_occurrence_id,
        latest_summary: record.latest_summary,
        latest_content_fingerprint: record.latest_content_fingerprint,
        availability,
        run,
        error,
    }
}

fn delete_scheduled_execution_history_items<F>(
    items: Vec<crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm>,
    mut remove: F,
) -> Vec<crate::view_models_conversation::ScheduledExecutionHistoryDeleteResultVm>
where
    F: FnMut(
        &crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm,
    ) -> crate::scheduled_service::ScheduledServiceResult<
        gold_band::scheduler::db::RemoveExecutionHistoryResult,
    >,
{
    use crate::view_models_conversation::ScheduledExecutionHistoryDeleteStatusVm as StatusVm;

    items
        .into_iter()
        .map(|item| match remove(&item) {
            Ok(_) => crate::view_models_conversation::ScheduledExecutionHistoryDeleteResultVm {
                project_id: item.project_id,
                scheduled_task_id: item.scheduled_task_id,
                task_id: item.task_id,
                run_id: item.run_id,
                through_occurrence_id: item.through_occurrence_id,
                status: StatusVm::Completed,
                code: None,
                params: serde_json::json!({}),
            },
            Err(error) => {
                crate::view_models_conversation::ScheduledExecutionHistoryDeleteResultVm {
                    project_id: item.project_id,
                    scheduled_task_id: item.scheduled_task_id,
                    task_id: item.task_id,
                    run_id: item.run_id,
                    through_occurrence_id: item.through_occurrence_id,
                    status: StatusVm::Failed,
                    code: Some(error.code.to_string()),
                    params: error.params,
                }
            }
        })
        .collect()
}

fn validate_execution_history_delete_batch(
    items: &[crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm],
) -> CommandResult<()> {
    let max = gold_band::scheduler::db::EXECUTION_HISTORY_BATCH_MAX;
    if items.len() > max {
        return Err(CommandErrorVm::new(
            gold_band::scheduler::occurrence::ScheduledErrorCode::ValidationFailed.to_string(),
            serde_json::json!({
                "field": "items",
                "reason": "batch-too-large",
                "max": max,
                "actual": items.len(),
            }),
        ));
    }
    for (index, item) in items.iter().enumerate() {
        for (field, value) in [
            ("projectId", item.project_id.as_str()),
            ("scheduledTaskId", item.scheduled_task_id.as_str()),
            ("taskId", item.task_id.as_str()),
            ("runId", item.run_id.as_str()),
            ("throughOccurrenceId", item.through_occurrence_id.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(CommandErrorVm::new(
                    gold_band::scheduler::occurrence::ScheduledErrorCode::ValidationFailed
                        .to_string(),
                    serde_json::json!({
                        "field": format!("items[{index}].{field}"),
                        "reason": "required",
                    }),
                ));
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn delete_scheduled_execution_history(
    state: State<'_, DesktopState>,
    items: Vec<crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm>,
) -> CommandResult<Vec<crate::view_models_conversation::ScheduledExecutionHistoryDeleteResultVm>> {
    validate_execution_history_delete_batch(&items)?;
    let service = state.scheduled_service().map_err(command_error)?;
    spawn_blocking_command(move || {
        Ok(delete_scheduled_execution_history_items(items, |item| {
            service.remove_execution_history(
                &item.project_id,
                &item.scheduled_task_id,
                &item.task_id,
                &item.run_id,
                &item.through_occurrence_id,
            )
        }))
    })
    .await
}

fn invalid_occurrence_query(field: &str, reason: &str) -> CommandErrorVm {
    CommandErrorVm::new(
        gold_band::scheduler::occurrence::ScheduledErrorCode::ValidationFailed.to_string(),
        serde_json::json!({ "field": field, "reason": reason }),
    )
}

#[tauri::command]
pub fn get_scheduled_task_diagnostics(
    state: State<'_, DesktopState>,
    project_id: String,
    scheduled_task_id: String,
) -> CommandResult<crate::view_models_conversation::ScheduledTaskDiagnosticsVm> {
    let service = state.scheduled_service().map_err(command_error)?;
    let record = service
        .get(&project_id, &scheduled_task_id)
        .map_err(scheduled_service_error)?;
    let (run_count, occurrences) = service
        .occurrence_diagnostics(&project_id, &scheduled_task_id)
        .map_err(scheduled_service_error)?;
    Ok(scheduled_task_diagnostics_vm(
        project_id,
        scheduled_task_id,
        record,
        run_count,
        occurrences,
    ))
}

fn scheduled_task_diagnostics_vm(
    project_id: String,
    scheduled_task_id: String,
    record: gold_band::scheduler::db::ScheduledJobRecord,
    run_count: u64,
    occurrences: Vec<gold_band::scheduler::occurrence::ScheduledOccurrence>,
) -> crate::view_models_conversation::ScheduledTaskDiagnosticsVm {
    crate::view_models_conversation::ScheduledTaskDiagnosticsVm {
        scheduled_task_id,
        project_id,
        next_at: record.next_run_at.map(|value| value.to_rfc3339()),
        last_status: record.definition.last_trigger_status,
        last_error: record.definition.last_error,
        run_count,
        retry_count: record.definition.retry_count,
        occurrences: occurrences
            .iter()
            .map(crate::view_models_conversation::ScheduledOccurrenceVm::from_occurrence)
            .collect(),
    }
}

#[tauri::command]
pub async fn run_scheduled_task_now(
    state: State<'_, DesktopState>,
    project_id: String,
    scheduled_task_id: String,
) -> CommandResult<crate::view_models_conversation::RunScheduledTaskResultVm> {
    let service = state.scheduled_service().map_err(command_error)?;
    let result = service
        .run_now(&project_id, &scheduled_task_id)
        .await
        .map_err(scheduled_service_error)?;
    let links = result.immediate_links;
    Ok(crate::view_models_conversation::RunScheduledTaskResultVm {
        occurrence: crate::view_models_conversation::ScheduledOccurrenceVm::from_occurrence(
            &result.occurrence,
        ),
        task_id: links
            .as_ref()
            .and_then(|links| links.task_id.clone())
            .or(result.occurrence.task_id),
        run_id: links
            .as_ref()
            .and_then(|links| links.run_id.clone())
            .or(result.occurrence.run_id),
        round_id: links
            .as_ref()
            .and_then(|links| links.round_id.clone())
            .or(result.occurrence.round_id),
        attempt_id: links
            .as_ref()
            .and_then(|links| links.attempt_id.clone())
            .or(result.occurrence.attempt_id),
    })
}

#[tauri::command]
pub fn set_scheduled_task_enabled(
    state: State<'_, DesktopState>,
    project_id: Option<String>,
    scheduled_task_id: String,
    enabled: bool,
) -> CommandResult<crate::view_models_conversation::ScheduledTaskVm> {
    let service = state.scheduled_service().map_err(command_error)?;
    let project_id = match project_id {
        Some(project_id) => project_id,
        None => state.app().map_err(command_error)?.paths.project_id,
    };
    let record = service
        .set_enabled(&project_id, &scheduled_task_id, enabled)
        .map_err(scheduled_service_error)?;
    let workspace_name = service
        .workspace_name(&record.definition.project_id)
        .map_err(scheduled_service_error)?;
    Ok(
        crate::view_models_conversation::ScheduledTaskVm::from_definition_in_workspace(
            &record.definition,
            &workspace_name,
            record.next_run_at,
        ),
    )
}

#[tauri::command]
pub async fn create_scheduled_task(
    state: State<'_, DesktopState>,
    input: crate::view_models_conversation::CreateScheduledTaskInputVm,
) -> CommandResult<crate::view_models_conversation::ScheduledTaskVm> {
    let service = state.scheduled_service().map_err(command_error)?;
    spawn_blocking_command(move || {
        let record = service.create(input).map_err(scheduled_service_error)?;
        let workspace_name = service
            .workspace_name(&record.definition.project_id)
            .map_err(scheduled_service_error)?;
        Ok(
            crate::view_models_conversation::ScheduledTaskVm::from_definition_in_workspace(
                &record.definition,
                &workspace_name,
                record.next_run_at,
            ),
        )
    })
    .await
}

#[tauri::command]
pub fn get_scheduled_task(
    state: State<'_, DesktopState>,
    project_id: String,
    scheduled_task_id: String,
) -> CommandResult<crate::view_models_conversation::ScheduledTaskEditVm> {
    let record = state
        .scheduled_service()
        .map_err(command_error)?
        .get(&project_id, &scheduled_task_id)
        .map_err(scheduled_service_error)?;
    Ok(crate::view_models_conversation::ScheduledTaskEditVm::from_definition(&record.definition))
}

#[tauri::command]
pub async fn update_scheduled_task(
    state: State<'_, DesktopState>,
    input: crate::view_models_conversation::UpdateScheduledTaskInputVm,
) -> CommandResult<crate::view_models_conversation::ScheduledTaskEditVm> {
    let service = state.scheduled_service().map_err(command_error)?;
    spawn_blocking_command(move || {
        let record = service.update(input).map_err(scheduled_service_error)?;
        Ok(
            crate::view_models_conversation::ScheduledTaskEditVm::from_definition(
                &record.definition,
            ),
        )
    })
    .await
}

#[tauri::command]
pub fn delete_scheduled_task(
    state: State<'_, DesktopState>,
    project_id: String,
    scheduled_task_id: String,
) -> CommandResult<()> {
    state
        .scheduled_service()
        .map_err(command_error)?
        .delete(&project_id, &scheduled_task_id)
        .map_err(scheduled_service_error)
}

#[tauri::command]
pub async fn get_conversation_workspaces(
    state: State<'_, DesktopState>,
) -> CommandResult<Vec<crate::view_models_conversation::ConversationWorkspaceVm>> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let result = spawn_blocking_command(move || {
        let app = context.app();
        let state = app.load_state().map_err(command_error)?;
        Ok(crate::view_models_conversation::conversation_workspace_vms(
            &state,
        ))
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_workspaces",
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation workspaces loaded"
    );
    result
}

#[tauri::command]
pub async fn get_conversation_run(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    run_id: String,
    selected_session_key: Option<String>,
) -> CommandResult<crate::view_models_conversation::ConversationRunVm> {
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let log_project_id = project_id.clone();
    let log_task_id = task_id.clone();
    let log_run_id = run_id.clone();
    let log_selected_session_key = selected_session_key.clone();
    let result = spawn_blocking_command(move || {
        let global_app = context.app();
        let app_state = global_app.load_state().map_err(command_error)?;
        let Some((workspace_path, resolved_project_id)) =
            workspace_entry_for_project(&app_state, &project_id)
        else {
            return Err(CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({ "projectId": project_id }),
            ));
        };
        let workspace_app =
            global_app.with_repo_root(Utf8PathBuf::from(&workspace_path), context.config.clone());
        crate::view_models_conversation::conversation_run_vm(
            &workspace_app,
            &resolved_project_id,
            &task_id,
            &run_id,
            selected_session_key.as_deref(),
        )
        .map_err(command_error)
    })
    .await;
    info!(
        target: "gold_band::perf",
        command = "get_conversation_run",
        project_id = %log_project_id,
        task_id = %log_task_id,
        run_id = %log_run_id,
        selected_session_key = ?log_selected_session_key,
        elapsed_ms = started.elapsed().as_millis(),
        status = if result.is_ok() { "ok" } else { "error" },
        "conversation run view model loaded"
    );
    result
}

/// Binds a server connection to a conversation run. The run stores only the
/// non-secret spec; the agent's hidden context and connection MCP tool scope read
/// it on the next turn. Gated on `remoteConnectionsEnabled` (connections are an
/// intranet-only capability), matching the other remote commands.
#[tauri::command]
pub async fn bind_conversation_connection(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    run_id: String,
    connection_id: String,
) -> CommandResult<gold_band::app::ConnectionSpec> {
    crate::commands::ensure_remote_connections_enabled()?;
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let (workspace_path, _resolved_project_id) =
        runtime_workspace_entry_for_project(&app_state, &project_id).await?;
    spawn_blocking_command(move || {
        let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        workspace_app
            .bind_run_connection(&task_id, &run_id, &connection_id)
            .map_err(command_error)
    })
    .await
}

/// Removes a connection from a conversation run's bound set. Returns whether it
/// had been bound (idempotent from the UI's point of view).
#[tauri::command]
pub async fn unbind_conversation_connection(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    run_id: String,
    connection_id: String,
) -> CommandResult<bool> {
    crate::commands::ensure_remote_connections_enabled()?;
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let (workspace_path, _resolved_project_id) =
        runtime_workspace_entry_for_project(&app_state, &project_id).await?;
    spawn_blocking_command(move || {
        let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        workspace_app
            .unbind_run_connection(&task_id, &run_id, &connection_id)
            .map_err(command_error)
    })
    .await
}

#[tauri::command]
pub async fn validate_conversation_create(
    state: State<'_, DesktopState>,
    input: crate::view_models_conversation::ConversationCreateInputVm,
) -> CommandResult<crate::view_models_conversation::ConversationValidationResultVm> {
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let (workspace_path, resolved_project_id) =
        runtime_workspace_entry_for_project(&app_state, &input.project_id).await?;
    let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
    let mut input = input;
    input.project_id = resolved_project_id;
    let mut result =
        crate::view_models_conversation::validate_conversation_create_vm(&workspace_app, &input)
            .map_err(command_error)?;
    validate_direct_capabilities(state.inner(), &input, &mut result)?;
    Ok(result)
}

#[tauri::command]
pub async fn create_conversation_run(
    app_handle: AppHandle,
    state: State<'_, DesktopState>,
    input: crate::view_models_conversation::ConversationCreateInputVm,
) -> CommandResult<crate::view_models_conversation::ConversationCreateResultVm> {
    let log_project_id = input.project_id.clone();
    let log_run_mode = input.run_mode.clone();
    let result = create_conversation_run_inner(app_handle, state, input).await;
    match &result {
        Ok(value) => info!(
            project_id = %value.run.project_id,
            task_id = %value.run.task_id,
            run_id = %value.run.run_id,
            run_mode = %value.run.run_mode,
            "conversation run created"
        ),
        Err(error) => warn!(
            project_id = %log_project_id,
            run_mode = %log_run_mode,
            error_code = %error.code,
            "conversation run creation failed"
        ),
    }
    result
}

async fn create_conversation_run_inner(
    app_handle: AppHandle,
    state: State<'_, DesktopState>,
    input: crate::view_models_conversation::ConversationCreateInputVm,
) -> CommandResult<crate::view_models_conversation::ConversationCreateResultVm> {
    let _ = state.record_heartbeat_activity();
    let started = Instant::now();
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let (workspace_path, resolved_project_id) =
        runtime_workspace_entry_for_project(&app_state, &input.project_id).await?;
    let workspace_app = state
        .app()
        .map_err(command_error)?
        .with_repo_root(Utf8PathBuf::from(&workspace_path), context.config.clone());
    let mut input = input;
    input.project_id = resolved_project_id.clone();
    let project_id_for_current = resolved_project_id.clone();
    let project_id_for_emit = resolved_project_id;
    let app = workspace_app;
    let mut validation =
        crate::view_models_conversation::validate_conversation_create_vm(&app, &input)
            .map_err(command_error)?;
    let prompt_input = ConversationPromptInput {
        display_text: input.content.clone(),
        quotes: input.quotes.clone(),
        role: input.role.clone(),
        workspace_files: input.workspace_files.clone(),
        context_connections: Vec::new(),
    };
    validate_prompt_workspace_files(
        &app,
        crate::commands::PromptWorkspaceTarget::ProjectRoot,
        &prompt_input,
        input.attachment_paths.as_deref().map_or(0, <[_]>::len),
    )
    .await?;
    validate_direct_capabilities(state.inner(), &input, &mut validation)?;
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
    crate::commands::validate_conversation_prompt_input(
        &prompt_input,
        input.attachment_paths.as_deref(),
    )?;
    let app = configure_conversation_runtime_callbacks(
        app,
        app_handle.clone(),
        Some(project_id_for_emit),
    );
    let run = tauri::async_runtime::spawn_blocking(move || {
        crate::view_models_conversation::create_conversation_run_vm(&app, &input)
            .map_err(command_error)
    })
    .await
    .map_err(|_| CommandErrorVm::new("app.task-join-failed", serde_json::json!({})))??;
    persist_last_conversation_workspace(&global_app, &project_id_for_current)?;
    info!(
        target: "gold_band::perf",
        command = "create_conversation_run",
        project_id = %project_id_for_current,
        elapsed_ms = started.elapsed().as_millis(),
        "conversation run creation completed"
    );
    Ok(run)
}

#[tauri::command]
pub async fn rerun_conversation_task(
    app_handle: AppHandle,
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
) -> CommandResult<crate::view_models_conversation::ConversationRunVm> {
    let _ = state.record_heartbeat_activity();
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let (workspace_path, resolved_project_id) =
        runtime_workspace_entry_for_project(&app_state, &project_id).await?;
    let workspace_app = state
        .app()
        .map_err(command_error)?
        .with_repo_root(Utf8PathBuf::from(&workspace_path), context.config.clone());
    let app = configure_conversation_runtime_callbacks(
        workspace_app,
        app_handle.clone(),
        Some(resolved_project_id.clone()),
    );
    spawn_blocking_command(move || {
        let run = crate::view_models_conversation::rerun_conversation_task_vm(
            &app,
            &resolved_project_id,
            &task_id,
        )
        .map_err(command_error)?;
        persist_last_conversation_workspace(&global_app, &resolved_project_id)?;
        Ok(run)
    })
    .await
}

#[tauri::command]
pub async fn update_task_metadata(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    task_uuid: String,
    title: String,
    description: Option<String>,
) -> CommandResult<crate::view_models_conversation::ConversationTaskRowVm> {
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let Some((workspace_path, resolved_project_id)) =
        workspace_entry_for_project(&app_state, &project_id)
    else {
        return Err(CommandErrorVm::new(
            "workspace.not-found",
            serde_json::json!({ "projectId": project_id }),
        ));
    };
    let pin = app_state
        .conversation_pins
        .iter()
        .find(|pin| pin.project_id == resolved_project_id && pin.task_id == task_id);
    let pinned = pin.is_some();
    let pin_order = pin.map(|pin| pin.order);
    let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::view_models_conversation::update_task_metadata_vm(
            &workspace_app,
            &resolved_project_id,
            &task_id,
            &task_uuid,
            &title,
            description.as_deref(),
            pinned,
            pin_order,
        )
    })
    .await
    .map_err(|_| CommandErrorVm::new("app.task-join-failed", serde_json::json!({})))?
    .map_err(command_error)
}

#[tauri::command]
pub async fn pin_conversation(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
        app.with_state(|state| {
            let (_, resolved_project_id) = match workspace_entry_for_project(state, &project_id) {
                Some(entry) => entry,
                None => {
                    return (
                        false,
                        Err(CommandErrorVm::new(
                            "workspace.not-found",
                            serde_json::json!({ "projectId": project_id }),
                        )),
                    );
                }
            };
            if state.conversation_pins.iter().any(|pin| {
                project_ids_match(&pin.project_id, &resolved_project_id) && pin.task_id == task_id
            }) {
                return (false, conversation_sidebar_bootstrap_for_state(state));
            }
            let max_order = state
                .conversation_pins
                .iter()
                .map(|p| p.order)
                .max()
                .unwrap_or(0);
            state.conversation_pins.push(ConversationPin {
                project_id: resolved_project_id,
                task_id,
                order: max_order + 1,
            });
            (true, conversation_sidebar_bootstrap_for_state(state))
        })
        .map_err(command_error)?
    })
    .await
}

#[tauri::command]
pub async fn set_conversation_resident(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    resident: bool,
) -> CommandResult<crate::view_models_conversation::ConversationTaskRowVm> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app_state = context.app().load_state().map_err(command_error)?;
        let (workspace_path, project_id) = workspace_entry_for_project(&app_state, &project_id)
            .ok_or_else(|| CommandErrorVm::new("workspace.not-found", serde_json::json!({})))?;
        let app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        app.set_conversation_resident(&task_id, resident)
            .map_err(|error| {
                if let Some(error) =
                    error.downcast_ref::<gold_band::app::ConversationResidencyError>()
                {
                    CommandErrorVm::new(error.code, serde_json::json!({}))
                } else {
                    command_error(error)
                }
            })?;
        let pin = app_state
            .conversation_pins
            .iter()
            .find(|p| p.project_id == project_id && p.task_id == task_id);
        crate::view_models_conversation::conversation_task_row_vm(
            &app,
            &project_id,
            &task_id,
            pin.is_some(),
            pin.map(|p| p.order),
        )
        .map_err(command_error)
    })
    .await
}

#[tauri::command]
pub async fn unpin_conversation(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
        app.with_state(|state| {
            let (_, resolved_project_id) = match workspace_entry_for_project(state, &project_id) {
                Some(entry) => entry,
                None => {
                    return (
                        false,
                        Err(CommandErrorVm::new(
                            "workspace.not-found",
                            serde_json::json!({ "projectId": project_id }),
                        )),
                    );
                }
            };
            let before = state.conversation_pins.len();
            state.conversation_pins.retain(|p| {
                !project_ids_match(&p.project_id, &resolved_project_id) || p.task_id != task_id
            });
            let dirty = state.conversation_pins.len() != before;
            (dirty, conversation_sidebar_bootstrap_for_state(state))
        })
        .map_err(command_error)?
    })
    .await
}

#[tauri::command]
pub async fn reorder_pinned_conversations(
    state: State<'_, DesktopState>,
    ordered: Vec<gold_band::config::ConversationPin>,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
        app.with_state(|state| {
            let normalized_pins = ordered
                .into_iter()
                .enumerate()
                .map(|(i, mut pin)| {
                    let (_, resolved_project_id) =
                        match workspace_entry_for_project(state, &pin.project_id) {
                            Some(entry) => entry,
                            None => {
                                return Err(CommandErrorVm::new(
                                    "workspace.not-found",
                                    serde_json::json!({ "projectId": pin.project_id }),
                                ));
                            }
                        };
                    pin.project_id = resolved_project_id;
                    pin.order = i;
                    Ok(pin)
                })
                .collect::<CommandResult<Vec<_>>>();
            match normalized_pins {
                Ok(pins) => {
                    state.conversation_pins = pins;
                    (true, conversation_sidebar_bootstrap_for_state(state))
                }
                // 校验失败 → 不落盘，原样返回错误。
                Err(error) => (false, Err(error)),
            }
        })
        .map_err(command_error)?
    })
    .await
}

#[tauri::command]
pub async fn search_conversation_tasks(
    state: State<'_, DesktopState>,
    query: String,
    limit: Option<usize>,
) -> CommandResult<Vec<crate::view_models_conversation::ConversationSearchResultVm>> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        let app_state = app.load_state().map_err(command_error)?;
        let index = gold_band::storage::sqlite::search_index().ok_or_else(|| {
            CommandErrorVm::new("search.index-unavailable", serde_json::json!({}))
        })?;
        search_registered_conversation_tasks(
            &app,
            &app_state,
            index,
            &query,
            limit.unwrap_or(50).min(200),
        )
    })
    .await
}

fn search_registered_conversation_tasks(
    app: &App,
    state: &gold_band::config::StateConfig,
    index: &gold_band::storage::sqlite::SearchIndex,
    query: &str,
    limit: usize,
) -> CommandResult<Vec<crate::view_models_conversation::ConversationSearchResultVm>> {
    let workspaces = &state.conversation_workspaces;
    let mut owners = std::collections::HashMap::new();
    let root_for = |workspace: &ConversationWorkspaceEntry| {
        GoldBandPaths::new_with_path_config(
            Utf8PathBuf::from(&workspace.workspace_path),
            app.paths.storage_path_config(),
        )
        .tasks_dir()
    };
    for workspace in workspaces {
        owners.insert(root_for(workspace), (workspace, None));
    }
    let roots = owners.keys().map(ToString::to_string).collect::<Vec<_>>();
    let results = index
        .search_conversation_task_instances(query, &roots, false, limit)
        .map_err(|error| {
            CommandErrorVm::new(
                "search.query-failed",
                serde_json::json!({ "message": error.to_string() }),
            )
        })?;

    Ok(results
        .into_iter()
        .filter_map(|result| {
            let path = camino::Utf8Path::new(&result.task_path);
            if path.file_name()? != result.task_id {
                return None;
            }
            let (workspace, workspace_app) = owners.get_mut(path.parent()?)?;
            let workspace_app = workspace_app.get_or_insert_with(|| {
                app.with_repo_root(
                    Utf8PathBuf::from(&workspace.workspace_path),
                    app.config.clone(),
                )
            });
            conversation_search_result_for_workspace(workspace_app, workspace, result)
        })
        .collect())
}

fn conversation_search_result_for_workspace(
    workspace_app: &App,
    workspace: &ConversationWorkspaceEntry,
    result: gold_band::storage::sqlite::TaskSearchResult,
) -> Option<crate::view_models_conversation::ConversationSearchResultVm> {
    let task = workspace_app.task_show(&result.task_id).ok()?;
    // A rename or replacement can commit after the index query. Never label a
    // fresh task instance with the matched projection of its predecessor.
    if result.task_uuid.as_deref().is_none_or(str::is_empty)
        || task.uuid != result.task_uuid
        || task.title.as_deref().unwrap_or_default() != result.title
        || task.origin.map(|o| o.as_str()).unwrap_or_default() != result.origin
    {
        return None;
    }
    let title = crate::view_models_conversation::conversation_task_title(&task);
    let latest_run = crate::view_models_conversation::latest_conversation_run_summary(
        &workspace_app.paths,
        &result.task_id,
    );
    let metadata =
        crate::view_models_conversation::conversation_metadata(workspace_app, &result.task_id);
    Some(
        crate::view_models_conversation::ConversationSearchResultVm {
            project_id: workspace.project_id.clone(),
            task_uuid: task.uuid,
            workspace_path: workspace.workspace_path.clone(),
            workspace_name: workspace.name.clone(),
            task_id: result.task_id,
            origin: task.origin.map(|origin| origin.as_str().to_owned()),
            title,
            description: Some(result.description),
            requirement_preview: result.requirement_preview,
            match_preview: result.match_preview,
            latest_run,
            run_mode: metadata
                .as_ref()
                .map(|metadata| metadata.run_mode.clone())
                .unwrap_or_else(|| "workflow".to_string()),
            agent_identity: metadata
                .as_ref()
                .and_then(|metadata| metadata.agent_identity.clone()),
            last_activity_at: metadata.as_ref().and_then(|metadata| {
                metadata
                    .last_activity_at
                    .clone()
                    .or_else(|| Some(metadata.created_at.clone()))
            }),
        },
    )
}

fn persist_last_conversation_workspace(app: &App, project_id: &str) -> CommandResult<()> {
    // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
    app.with_state(|state| {
        let Some((_, resolved_project_id)) = workspace_entry_for_project(state, project_id) else {
            return (
                false,
                Err(CommandErrorVm::new(
                    "workspace.not-found",
                    serde_json::json!({ "projectId": project_id }),
                )),
            );
        };
        state.last_conversation_workspace = Some(resolved_project_id);
        (true, Ok(()))
    })
    .map_err(command_error)?
}

fn conversation_sidebar_sources(
    context: &DesktopContext,
    _app: &App,
    state: &gold_band::config::StateConfig,
) -> anyhow::Result<Vec<crate::view_models_conversation::ConversationWorkspaceSource>> {
    state
        .conversation_workspaces
        .iter()
        .map(|workspace| {
            Ok(
                crate::view_models_conversation::ConversationWorkspaceSource {
                    workspace: crate::view_models_conversation::ConversationWorkspaceVm {
                        project_id: workspace.project_id.clone(),
                        workspace_path: workspace.workspace_path.clone(),
                        name: workspace.name.clone(),
                    },
                    app: app_for_workspace(context, &workspace.workspace_path)?,
                },
            )
        })
        .collect()
}

#[cfg(test)]
fn workspace_name_for_project(state: &gold_band::config::StateConfig, project_id: &str) -> String {
    state
        .conversation_workspaces
        .iter()
        .find(|workspace| project_ids_match(&workspace.project_id, project_id))
        .map(|workspace| workspace.name.clone())
        .unwrap_or_else(|| project_id.to_string())
}

fn conversation_sidebar_bootstrap_for_state(
    state: &gold_band::config::StateConfig,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    Ok(crate::view_models_conversation::conversation_sidebar_bootstrap_vm(state))
}

#[tauri::command]
pub fn get_conversation_run_mode(
    state: State<'_, DesktopState>,
    project_id: String,
) -> CommandResult<Option<crate::view_models_conversation::ConversationRunModeVm>> {
    let app = state.app().map_err(command_error)?;
    let state = app.load_state().map_err(command_error)?;
    let (_, resolved_project_id) =
        workspace_entry_for_project(&state, &project_id).ok_or_else(|| {
            CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({ "projectId": project_id }),
            )
        })?;
    Ok(conversation_run_mode_for_authoring(
        state.conversation_run_modes.get(&resolved_project_id),
        app.config.default_execution_profile.as_ref(),
    ))
}

fn conversation_run_mode_for_authoring(
    saved: Option<&ConversationRunModeEntry>,
    default_profile: Option<&gold_band::onboarding::model::DefaultExecutionProfile>,
) -> Option<crate::view_models_conversation::ConversationRunModeVm> {
    let initial = default_profile.map(|profile| profile.initial_run_mode());
    saved.or(initial.as_ref()).map(
        |entry| crate::view_models_conversation::ConversationRunModeVm {
            mode: entry.mode.as_str().to_string(),
            workflow_template_id: entry.workflow_template_id.clone(),
            optional_entry_preferences: entry.optional_entry_preferences.clone(),
            direct_config: saved.and_then(|entry| entry.direct_config.clone()),
            direct_preferences: entry.direct_preferences.clone(),
            direct_draft_default: initial
                .as_ref()
                .and_then(|entry| entry.direct_config.clone()),
            auto_config: entry.auto_config.as_ref().map(|cfg| {
                crate::view_models_conversation::ConversationAutoConfigVm {
                    agent_strategy: cfg.agent_strategy.clone(),
                    agent_type: cfg.agent_type.clone(),
                    bootstrap_agent_type: cfg.bootstrap_agent_type.clone(),
                    bootstrap_model_id: cfg.bootstrap_model_id.clone(),
                    bootstrap_config_options: cfg.bootstrap_config_options.clone(),
                    bootstrap_model_bound_overrides: cfg.bootstrap_model_bound_overrides.clone(),
                    acceptance_model_id: cfg.acceptance_model_id.clone(),
                    acceptance_config_options: cfg.acceptance_config_options.clone(),
                    acceptance_model_bound_overrides: cfg.acceptance_model_bound_overrides.clone(),
                    model_id: cfg.model_id.clone(),
                    permission_mode: cfg.permission_mode.clone(),
                    auto_accept: cfg.auto_accept,
                    config_options: cfg.config_options.clone(),
                    model_bound_overrides: cfg.model_bound_overrides.clone(),
                    available_agents: cfg.available_agents.as_ref().map(|agents| {
                        agents
                            .iter()
                            .map(|agent| {
                                crate::view_models_conversation::ConversationDynamicAgentRefVm {
                                    provider: agent.provider.clone(),
                                    model: agent.model.clone(),
                                    permission_mode: agent.permission_mode.clone(),
                                    auto_accept: agent.auto_accept,
                                    config_options: agent.config_options.clone(),
                                    model_bound_overrides: agent.model_bound_overrides.clone(),
                                }
                            })
                            .collect()
                    }),
                    routing_prompt: cfg.routing_prompt.clone(),
                    allowed_workflows: cfg.allowed_workflows.as_ref().map(|workflows| {
                        workflows
                            .iter()
                            .map(|workflow| {
                                crate::view_models_conversation::ConversationAllowedWorkflowRefVm {
                                    workflow_id: workflow.workflow_id.clone(),
                                }
                            })
                            .collect()
                    }),
                    allowed_profiles: cfg.allowed_profiles.clone(),
                    global_goal: cfg.global_goal.clone(),
                    control: cfg.control.as_ref().map(|control| {
                        crate::view_models_conversation::ConversationDynamicControlVm {
                            max_dynamic_nodes: control.max_dynamic_nodes,
                            max_fanout: control.max_fanout,
                            max_depth: control.max_depth,
                            max_parallel: control.max_parallel,
                            max_group_depth: control.max_group_depth,
                            max_workflow_invocations: control.max_workflow_invocations,
                            allow_nested_dynamic: control.allow_nested_dynamic,
                        }
                    }),
                    active_template_id: cfg.active_template_id.clone(),
                    active_template_name: cfg.active_template_name.clone(),
                }
            }),
        },
    )
}

#[tauri::command]
pub fn save_conversation_run_mode(
    state: State<'_, DesktopState>,
    project_id: String,
    settings: ConversationRunModeSettingsVm,
) -> CommandResult<()> {
    let app = state.app().map_err(command_error)?;
    // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
    app.with_state(|state| {
        let Some((_, resolved_project_id)) = workspace_entry_for_project(state, &project_id) else {
            return (
                false,
                Err(CommandErrorVm::new(
                    "workspace.not-found",
                    serde_json::json!({ "projectId": project_id }),
                )),
            );
        };
        let authoring_revision = state
            .conversation_run_modes
            .get(&resolved_project_id)
            .map(|entry| entry.authoring_revision.saturating_add(1))
            .unwrap_or(1);
        state.conversation_run_modes.insert(
            resolved_project_id,
            ConversationRunModeEntry {
                mode: settings.mode,
                workflow_template_id: settings.workflow_template_id,
                optional_entry_preferences: settings.optional_entry_preferences,
                direct_config: settings
                    .direct_config
                    .map(|config| ConversationDirectConfig {
                        agent_type: config.agent_type,
                        model_id: config.model_id,
                        permission_mode: config.permission_mode,
                        auto_accept: config.auto_accept,
                        config_options: config.config_options,
                        model_bound_overrides: config.model_bound_overrides,
                    }),
                direct_preferences: settings
                    .direct_preferences
                    .into_iter()
                    .map(|(agent_type, config)| {
                        (
                            agent_type,
                            ConversationDirectConfig {
                                agent_type: config.agent_type,
                                model_id: config.model_id,
                                permission_mode: config.permission_mode,
                                auto_accept: config.auto_accept,
                                config_options: config.config_options,
                                model_bound_overrides: config.model_bound_overrides,
                            },
                        )
                    })
                    .collect(),
                auto_config: settings.auto_config.map(|cfg| ConversationAutoConfig {
                    agent_strategy: cfg.agent_strategy,
                    agent_type: cfg.agent_type,
                    bootstrap_agent_type: cfg.bootstrap_agent_type,
                    bootstrap_model_id: cfg.bootstrap_model_id,
                    bootstrap_config_options: cfg.bootstrap_config_options,
                    bootstrap_model_bound_overrides: cfg.bootstrap_model_bound_overrides,
                    acceptance_model_id: cfg.acceptance_model_id,
                    acceptance_config_options: cfg.acceptance_config_options,
                    acceptance_model_bound_overrides: cfg.acceptance_model_bound_overrides,
                    model_id: cfg.model_id,
                    permission_mode: cfg.permission_mode,
                    auto_accept: cfg.auto_accept,
                    config_options: cfg.config_options,
                    model_bound_overrides: cfg.model_bound_overrides,
                    available_agents: cfg.available_agents.map(|agents| {
                        agents
                            .into_iter()
                            .map(|agent| ConversationDynamicAgentRef {
                                provider: agent.provider,
                                model: agent.model,
                                permission_mode: agent.permission_mode,
                                auto_accept: agent.auto_accept,
                                config_options: agent.config_options,
                                model_bound_overrides: agent.model_bound_overrides,
                            })
                            .collect()
                    }),
                    routing_prompt: cfg.routing_prompt,
                    allowed_workflows: cfg.allowed_workflows.map(|workflows| {
                        workflows
                            .into_iter()
                            .map(|workflow| ConversationAllowedWorkflowRef {
                                workflow_id: workflow.workflow_id,
                            })
                            .collect()
                    }),
                    allowed_profiles: cfg.allowed_profiles,
                    global_goal: cfg.global_goal,
                    control: cfg.control.map(|control| ConversationDynamicControl {
                        max_dynamic_nodes: control.max_dynamic_nodes,
                        max_fanout: control.max_fanout,
                        max_depth: control.max_depth,
                        max_parallel: control.max_parallel,
                        max_group_depth: control.max_group_depth,
                        max_workflow_invocations: control.max_workflow_invocations,
                        allow_nested_dynamic: control.allow_nested_dynamic,
                    }),
                    active_template_id: cfg.active_template_id,
                    active_template_name: cfg.active_template_name,
                }),
                authoring_revision,
            },
        );
        (true, Ok(()))
    })
    .map_err(command_error)?
}

fn conversation_project_app(
    global_app: &App,
    config: gold_band::config::RuntimeConfig,
    project_id: &str,
) -> CommandResult<(App, String)> {
    let app_state = global_app.load_state().map_err(command_error)?;
    let Some((workspace_path, _)) = workspace_entry_for_project(&app_state, project_id) else {
        return Err(CommandErrorVm::new(
            "workspace.not-found",
            serde_json::json!({ "projectId": project_id }),
        ));
    };
    let app = global_app.with_repo_root(Utf8PathBuf::from(workspace_path), config);
    let resolved_project_id = app.paths.project_id.clone();
    Ok((app, resolved_project_id))
}

fn execution_plan_app(state: &DesktopState, project_id: &str) -> CommandResult<(App, String)> {
    let app = state.app().map_err(command_error)?;
    conversation_project_app(&app, app.config.clone(), project_id)
}

#[tauri::command]
pub fn get_conversation_execution_plan(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    task_uuid: String,
    run_id: String,
) -> CommandResult<gold_band::execution_plan::ExecutionPlanView> {
    let (app, project_id) = execution_plan_app(&state, &project_id)?;
    app.get_conversation_execution_plan(&project_id, &task_id, &task_uuid, &run_id)
        .map_err(|error| command_error(anyhow::anyhow!(error)))
}

#[tauri::command]
pub fn preflight_conversation_execution_plan_save(
    state: State<'_, DesktopState>,
    mut command: gold_band::execution_plan::ExecutionPlanSaveCommand,
) -> CommandResult<gold_band::execution_plan::ExecutionPlanPreflight> {
    let (app, project_id) = execution_plan_app(&state, &command.project_id)?;
    command.project_id = project_id;
    app.preflight_conversation_execution_plan_save(&command)
        .map_err(|error| command_error(anyhow::anyhow!(error)))
}

#[tauri::command]
pub fn save_conversation_execution_plan(
    state: State<'_, DesktopState>,
    mut command: gold_band::execution_plan::ExecutionPlanSaveCommand,
) -> CommandResult<gold_band::execution_plan::ExecutionPlanSaveResult> {
    let (app, project_id) = execution_plan_app(&state, &command.project_id)?;
    command.project_id = project_id;
    app.save_conversation_execution_plan(&command)
        .map_err(|error| command_error(anyhow::anyhow!(error)))
}

#[tauri::command]
pub fn recover_conversation_execution_plan_operation(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    task_uuid: String,
    run_id: String,
    operation_id: String,
) -> CommandResult<gold_band::execution_plan::ExecutionPlanSaveResult> {
    let (app, project_id) = execution_plan_app(&state, &project_id)?;
    app.recover_conversation_execution_plan_operation(
        &project_id,
        &task_id,
        &task_uuid,
        &run_id,
        &operation_id,
    )
    .map_err(|error| command_error(anyhow::anyhow!(error)))
}

#[tauri::command]
pub fn choose_conversation_workspace(
    state: State<'_, DesktopState>,
) -> CommandResult<crate::view_models_conversation::ConversationWorkspaceVm> {
    let context = state.context().map_err(command_error)?;
    let workspace_path = context.repo_root.to_string();
    let name = std::path::Path::new(&workspace_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| workspace_path.clone());
    let project_id = project_id_for_workspace(&workspace_path);
    Ok(crate::view_models_conversation::ConversationWorkspaceVm {
        project_id,
        workspace_path,
        name,
    })
}

/// add_conversation_workspace 的重复/冲突守卫（path 归一化比对 + project_id 比对）。
/// 入库事务内、外各校验一次：事务外 fail-fast，事务内权威判定（防并发添加竞态入库）。
fn conversation_workspace_add_error(
    state: &gold_band::config::StateConfig,
    selected: &GoldBandPaths,
    name: &str,
    project_id: &str,
) -> Option<CommandErrorVm> {
    if state.conversation_workspaces.iter().any(|workspace| {
        GoldBandPaths::new(Utf8PathBuf::from(&workspace.workspace_path)).normalized_repo_root
            == selected.normalized_repo_root
    }) {
        return Some(CommandErrorVm::new(
            "workspace.already-exists",
            serde_json::json!({ "name": name }),
        ));
    }
    if state
        .conversation_workspaces
        .iter()
        .any(|workspace| workspace.project_id == project_id)
    {
        return Some(CommandErrorVm::new(
            "workspace.project-id-collision",
            serde_json::json!({ "projectId": project_id }),
        ));
    }
    None
}

fn start_feedback_index_repair(paths: &GoldBandPaths) {
    let Some(index) = gold_band::storage::sqlite::search_index().cloned() else {
        return;
    };
    let project_id = paths.project_id.clone();
    let projects = paths.projects_dir();
    if let Err(error) = index.mark_feedback_project_pending(&project_id) {
        tracing::warn!(%error, %project_id, "sqlite feedback project repair could not be recorded");
    }
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = index.repair_feedback_project(&projects, &project_id) {
            tracing::warn!(%error, %project_id, "sqlite feedback project repair did not complete");
        }
    });
}

#[tauri::command]
pub async fn add_conversation_workspace(
    state: State<'_, DesktopState>,
    path: String,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    let coordinator = state.scheduler_coordinator().map_err(command_error)?;
    spawn_blocking_command(move || {
        let gold_band_app = context.app();
        let workspace_path = Utf8PathBuf::from(path);
        let workspace_path_str = workspace_path.as_str().to_string();
        info!(workspace_path = %workspace_path_str, "conversation workspace picker returned selection");

        let name = std::path::Path::new(&workspace_path_str)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| workspace_path_str.clone());
        let selected_paths = GoldBandPaths::new(workspace_path.clone());
        let project_id = selected_paths.project_id.clone();

        // 预检（只读 load）：fail-fast，重复/冲突时不做 manifest 预置。
        let pre_state = gold_band_app.load_state().map_err(command_error)?;
        if let Some(error) =
            conversation_workspace_add_error(&pre_state, &selected_paths, &name, &project_id)
        {
            return Err(error);
        }

        provision_project_manifest_for_desktop(&selected_paths).map_err(command_error)?;
        start_feedback_index_repair(&selected_paths);

        // 入库经 with_state 原子 RMW（StateConfig 唯一读改写入口）：事务内权威重校验，
        // 防并发添加竞态产生重复条目；与远程来源后台写入并发互不覆盖。
        let bootstrap = gold_band_app
            .with_state(|state| {
                if let Some(error) =
                    conversation_workspace_add_error(state, &selected_paths, &name, &project_id)
                {
                    return (false, Err(error));
                }
                state
                    .conversation_workspaces
                    .push(ConversationWorkspaceEntry {
                        project_id: project_id.clone(),
                        workspace_path: workspace_path_str,
                        name: name.clone(),
                        added_at: chrono::Utc::now().to_rfc3339(),
                    });
                state.last_conversation_workspace = Some(project_id.clone());
                (true, conversation_sidebar_bootstrap_for_state(state))
            })
            .map_err(command_error)??;
        coordinator
            .send(crate::scheduled_runtime::SchedulerCommand::RegisterWorkspace {
                workspace_path: workspace_path.clone(),
            })
            .map_err(scheduled_service_error)?;
        info!(project_id = %project_id, "conversation workspace added");

        Ok(bootstrap)
    })
    .await
}

#[tauri::command]
pub fn save_conversation_preference(
    state: State<'_, DesktopState>,
    key: String,
    value: serde_json::Value,
) -> CommandResult<()> {
    let app = state.app().map_err(command_error)?;
    // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
    app.with_state(|app_state| {
        app_state.preferences.insert(key, value);
        (true, ())
    })
    .map_err(command_error)?;
    Ok(())
}

#[tauri::command]
pub fn save_last_conversation_workspace(
    state: State<'_, DesktopState>,
    project_id: String,
) -> CommandResult<()> {
    let app = state.app().map_err(command_error)?;
    // RMW 经 with_state 原子化（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
    app.with_state(|app_state| {
        let Some((_, resolved_project_id)) = workspace_entry_for_project(app_state, &project_id)
        else {
            return (
                false,
                Err(CommandErrorVm::new(
                    "workspace.not-found",
                    serde_json::json!({ "projectId": project_id }),
                )),
            );
        };
        app_state.last_conversation_workspace = Some(resolved_project_id);
        (true, Ok(()))
    })
    .map_err(command_error)?
}

#[tauri::command]
pub async fn sync_conversation_workspace(
    state: State<'_, DesktopState>,
    workspace_path: String,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    let coordinator = state.scheduler_coordinator().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        let name = std::path::Path::new(&workspace_path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| workspace_path.clone());
        let selected_paths = GoldBandPaths::new(Utf8PathBuf::from(&workspace_path));
        let project_id = selected_paths.project_id.clone();

        // 预读（只读）：仅新增工作区需要预置 manifest；既有条目同步不触碰目标目录。
        let needs_provision = {
            let pre_state = app.load_state().map_err(command_error)?;
            pre_state.conversation_workspaces.iter().all(|workspace| {
                GoldBandPaths::new(Utf8PathBuf::from(&workspace.workspace_path))
                    .normalized_repo_root
                    != selected_paths.normalized_repo_root
            }) && pre_state
                .conversation_workspaces
                .iter()
                .all(|workspace| workspace.project_id != project_id)
        };
        if needs_provision {
            provision_project_manifest_for_desktop(&selected_paths).map_err(command_error)?;
            start_feedback_index_repair(&selected_paths);
        }

        // 入库经 with_state 原子 RMW（StateConfig 唯一读改写入口）：事务内权威重判定，
        // 并发添加已存在时幂等采用既有条目；与远程来源后台写入并发互不覆盖。
        let bootstrap = app
            .with_state(|state| {
                let resolved_project_id = if let Some(workspace) =
                    state.conversation_workspaces.iter().find(|workspace| {
                        GoldBandPaths::new(Utf8PathBuf::from(&workspace.workspace_path))
                            .normalized_repo_root
                            == selected_paths.normalized_repo_root
                    }) {
                    workspace.project_id.clone()
                } else if state
                    .conversation_workspaces
                    .iter()
                    .any(|workspace| workspace.project_id == project_id)
                {
                    return (
                        false,
                        Err(CommandErrorVm::new(
                            "workspace.project-id-collision",
                            serde_json::json!({ "projectId": project_id }),
                        )),
                    );
                } else {
                    state
                        .conversation_workspaces
                        .push(ConversationWorkspaceEntry {
                            project_id: project_id.clone(),
                            workspace_path: workspace_path.clone(),
                            name: name.clone(),
                            added_at: chrono::Utc::now().to_rfc3339(),
                        });
                    project_id.clone()
                };
                state.last_conversation_workspace = Some(resolved_project_id);
                (true, conversation_sidebar_bootstrap_for_state(state))
            })
            .map_err(command_error)??;
        coordinator
            .send(
                crate::scheduled_runtime::SchedulerCommand::RegisterWorkspace {
                    workspace_path: Utf8PathBuf::from(workspace_path.clone()),
                },
            )
            .map_err(scheduled_service_error)?;

        Ok(bootstrap)
    })
    .await
}

/// Trusted process-side destination, never supplied by the webview.
#[derive(Clone)]
pub struct ConversationTaskTrash(pub fn(&std::path::Path) -> anyhow::Result<()>);

impl Default for ConversationTaskTrash {
    fn default() -> Self {
        Self(|path| Ok(trash::delete(path)?))
    }
}

#[tauri::command]
pub async fn delete_conversation_task(
    state: State<'_, DesktopState>,
    trash: State<'_, ConversationTaskTrash>,
    project_id: String,
    task_id: String,
    task_uuid: String,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    let trash = trash.inner().0;
    let conversation_attention_write_lock = state.conversation_attention_write_lock();
    spawn_blocking_command(move || {
        let app = context.app();
        // 只读 load 解析工作区归属；重操作（trash/sqlite/attention）不持 state 锁。
        let app_state = app.load_state().map_err(command_error)?;
        let Some((workspace_path, normalized_project_id)) =
            workspace_entry_for_project(&app_state, &project_id)
        else {
            return Err(CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({ "projectId": project_id }),
            ));
        };
        let workspace_app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
        if workspace_app.paths.project_id != normalized_project_id {
            return Err(CommandErrorVm::new(
                "workspace.not-found",
                serde_json::json!({ "projectId": project_id }),
            ));
        }
        workspace_app
            .with_task_deletion_guard(&task_id, &task_uuid, |task_dir| {
                gold_band::acp::client::close_direct_conversation(&normalized_project_id, &task_id)
                    .map_err(command_error)?;
                // Memory writers share this cross-process lock. Do not hold it while
                // closing an ACP reader, checking all runs or updating projections.
                {
                    let _memory = gold_band::memory::lock_project(
                        &workspace_app.paths,
                        &normalized_project_id,
                    )
                    .map_err(|error| CommandErrorVm {
                        code: error.code.into(),
                        params: error.params,
                    })?;
                    let missing = || {
                        CommandErrorVm::new(
                            "conversation.task-not-found",
                            serde_json::json!({"taskId":task_id}),
                        )
                    };
                    let (_, current) = workspace_app
                        .checked_task_locator(&task_id)
                        .map_err(|_| missing())?;
                    if current.uuid.as_deref() != Some(task_uuid.as_str()) {
                        return Err(missing());
                    }
                    let revoke_connection_mcp =
                        workspace_app.connection_mcp_task_revocation(&task_id);
                    trash(task_dir.as_std_path()).map_err(|error| {
                        CommandErrorVm::new(
                            "conversation.task-delete-failed",
                            serde_json::json!({ "taskId": task_id, "message": error.to_string() }),
                        )
                    })?;
                    if let Some(revoke) = revoke_connection_mcp {
                        revoke();
                    }
                }
                gold_band::storage::sqlite::delete_task(task_dir);
                crate::metrics::mark_task_metrics_deleted_best_effort(
                    normalized_project_id.clone(),
                    task_uuid.clone(),
                );
                {
                    let _attention_guard =
                        conversation_attention_write_lock.lock().map_err(|_| {
                            CommandErrorVm::new(
                                "conversation.attention-write-lock-failed",
                                serde_json::json!({ "taskId": task_id }),
                            )
                        })?;
                    remove_task_attention(&workspace_app, &task_id).map_err(command_error)?;
                }
                // 清 pin 经 with_state 原子 RMW（StateConfig 唯一读改写入口）：与远程来源后台写入并发互不覆盖。
                app.with_state(|state| {
                    let before = state.conversation_pins.len();
                    state
                        .conversation_pins
                        .retain(|p| p.project_id != normalized_project_id || p.task_id != task_id);
                    (
                        state.conversation_pins.len() != before,
                        conversation_sidebar_bootstrap_for_state(state),
                    )
                })
                .map_err(command_error)?
            })
            .map_err(|error| {
                let code = match error.downcast_ref::<gold_band::app::TaskDeletionError>() {
                    Some(gold_band::app::TaskDeletionError::NotFound) => {
                        "conversation.task-not-found"
                    }
                    Some(gold_band::app::TaskDeletionError::Running) => "conversation.task-running",
                    None => "conversation.task-delete-failed",
                };
                CommandErrorVm::new(
                    code,
                    serde_json::json!({ "taskId": task_id, "message": error.to_string() }),
                )
            })?
    })
    .await
}

#[tauri::command]
pub async fn remove_conversation_workspace(
    state: State<'_, DesktopState>,
    project_id: String,
) -> CommandResult<crate::view_models_conversation::ConversationSidebarBootstrapVm> {
    let context = state.context().map_err(command_error)?;
    let coordinator = state.scheduler_coordinator().map_err(command_error)?;
    spawn_blocking_command(move || {
        let app = context.app();
        // 只读 load 解析工作区路径；关闭 ACP 连接等重操作不持 state 锁。
        let state = app.load_state().map_err(command_error)?;
        let workspace_path = workspace_entry_for_project(&state, &project_id)
            .map(|(workspace_path, _)| workspace_path)
            .ok_or_else(|| {
                CommandErrorVm::new(
                    "conversation.workspace-not-found",
                    serde_json::json!({ "projectId": project_id }),
                )
            })?;
        gold_band::acp::client::close_workspace_connections_bounded(&Utf8PathBuf::from(
            workspace_path.clone(),
        ))
        .map_err(command_error)?;

        // 移除工作区状态经 with_state 原子 RMW（StateConfig 唯一读改写入口）：
        // 事务内重新解析（并发下已移除则报 not-found），与远程来源后台写入并发互不覆盖。
        let bootstrap = app
            .with_state(
                |state| match remove_workspace_from_state(state, &project_id) {
                    Some(_) => (true, conversation_sidebar_bootstrap_for_state(state)),
                    None => (
                        false,
                        Err(CommandErrorVm::new(
                            "conversation.workspace-not-found",
                            serde_json::json!({ "projectId": project_id }),
                        )),
                    ),
                },
            )
            .map_err(command_error)??;
        coordinator
            .send(
                crate::scheduled_runtime::SchedulerCommand::UnregisterWorkspace {
                    workspace_path: Utf8PathBuf::from(workspace_path),
                },
            )
            .map_err(scheduled_service_error)?;

        Ok(bootstrap)
    })
    .await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentFileVm {
    pub path: String,
    pub name: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializeAttachmentFileInput {
    pub name: String,
    #[serde(default)]
    pub mime: Option<String>,
    pub data_base64: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializeConversationAttachmentsInput {
    pub files: Vec<MaterializeAttachmentFileInput>,
}

#[tauri::command]
pub async fn stat_attachment_files(
    runtime: State<'_, WorkspaceFileRuntime>,
    paths: Vec<String>,
) -> CommandResult<Vec<AttachmentFileVm>> {
    let runtime = runtime.inner().clone();
    spawn_blocking_command(move || {
        Ok(paths
            .into_iter()
            .filter_map(|p| {
                let path = Path::new(&p);
                let name = path.file_name()?.to_str()?.to_string();
                let size = path.metadata().ok()?.len();
                let mime = gold_band::provider::file_mime_type(path);
                let preview_url = mime
                    .starts_with("image/")
                    .then(|| {
                        let revision = crate::workspace_files::revision_for_preview(path).ok()?;
                        runtime
                            .issue_attachment_preview(
                                "attachment-picker".to_string(),
                                path.to_path_buf(),
                                revision,
                                mime.to_string(),
                                60 * 60,
                            )
                            .ok()
                            .map(|grant| grant.token)
                    })
                    .flatten();
                let content_url = (gold_band::provider::is_text_mime_type(&mime)
                    && size <= crate::view_models_conversation::MAX_ATTACHMENT_PER_FILE)
                    .then(|| {
                        let revision = crate::workspace_files::revision_for_preview(path).ok()?;
                        runtime
                            .issue_attachment_preview(
                                "attachment-picker".to_string(),
                                path.to_path_buf(),
                                revision,
                                mime.to_string(),
                                60 * 60,
                            )
                            .ok()
                            .map(|grant| grant.token)
                    })
                    .flatten();
                Some(AttachmentFileVm {
                    path: p,
                    name,
                    size,
                    preview_url,
                    content_url,
                })
            })
            .collect())
    })
    .await
}

#[tauri::command]
pub fn materialize_conversation_attachments(
    _state: State<'_, DesktopState>,
    input: MaterializeConversationAttachmentsInput,
) -> CommandResult<Vec<AttachmentFileVm>> {
    let root = Utf8PathBuf::from_path_buf(
        std::env::temp_dir()
            .join("gold-band")
            .join("conversation-attachments")
            .join(Uuid::new_v4().to_string()),
    )
    .map_err(|path| {
        CommandErrorVm::new(
            "conversation.attachment-materialize-failed",
            serde_json::json!({ "path": path.display().to_string() }),
        )
    })?;
    materialize_attachment_files_to_dir(&root, &input.files)
}

#[tauri::command]
pub fn show_conversation_attachment(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    name: String,
) -> CommandResult<ContentVm> {
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let Some((workspace_path, _)) = workspace_entry_for_project(&app_state, &project_id) else {
        return Err(CommandErrorVm::new(
            "workspace.not-found",
            serde_json::json!({ "projectId": project_id }),
        ));
    };
    let app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
    let path = app
        .paths
        .task_dir(&task_id)
        .join("authoring")
        .join("inputs")
        .join(&name);
    if !path.exists() {
        return Err(CommandErrorVm::new(
            "attachment.not-found",
            serde_json::json!({ "name": name }),
        ));
    }
    let preview = read_attachment_preview(path.as_std_path(), Path::new(&name))?;
    Ok(ContentVm {
        title: name.clone(),
        kind: "input-attachment".to_string(),
        content: preview.content,
        metadata: serde_json::json!({
            "name": name,
            "mimeType": preview.mime_type,
            "isImage": preview.encoding == AttachmentPreviewEncoding::DataUrl,
            "encoding": preview.encoding,
        }),
    })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn show_conversation_message_attachment(
    state: State<'_, DesktopState>,
    project_id: String,
    task_id: String,
    run_id: String,
    round_id: String,
    node_id: String,
    attempt_id: String,
    name: String,
    path: String,
    outer_node_id: Option<String>,
    outer_attempt_id: Option<String>,
) -> CommandResult<ContentVm> {
    let context = state.context().map_err(command_error)?;
    let global_app = context.app();
    let app_state = global_app.load_state().map_err(command_error)?;
    let Some((workspace_path, _)) = workspace_entry_for_project(&app_state, &project_id) else {
        return Err(CommandErrorVm::new(
            "workspace.not-found",
            serde_json::json!({ "projectId": project_id }),
        ));
    };
    let app = app_for_workspace(&context, &workspace_path).map_err(command_error)?;
    let attempt_dir = if let (Some(outer_node_id), Some(outer_attempt_id)) =
        (outer_node_id.as_deref(), outer_attempt_id.as_deref())
    {
        app.paths.dynamic_node_attempt_dir(
            &task_id,
            &run_id,
            &round_id,
            outer_node_id,
            outer_attempt_id,
            &node_id,
            &attempt_id,
        )
    } else {
        app.paths
            .attempt_dir(&task_id, &run_id, &round_id, &node_id, &attempt_id)
    };
    message_attachment_content_from_attempt_dir(&attempt_dir, &name, &path)
}

fn message_attachment_content_from_attempt_dir(
    attempt_dir: &camino::Utf8Path,
    name: &str,
    attachment_path: &str,
) -> CommandResult<ContentVm> {
    let relative_path = sanitize_message_attachment_relative_path(attachment_path)?;
    let path = attempt_dir.join(&relative_path);
    if !path.exists() {
        return Err(CommandErrorVm::new(
            "attachment.not-found",
            serde_json::json!({ "name": name, "path": attachment_path }),
        ));
    }
    let named_by = if Path::new(&relative_path).extension().is_some() {
        Path::new(&relative_path)
    } else {
        Path::new(name)
    };
    let preview = read_attachment_preview(path.as_std_path(), named_by)?;
    Ok(ContentVm {
        title: name.to_string(),
        kind: "message-attachment".to_string(),
        content: preview.content,
        metadata: serde_json::json!({
            "name": name,
            "path": relative_path,
            "mimeType": preview.mime_type,
            "isImage": preview.encoding == AttachmentPreviewEncoding::DataUrl,
            "encoding": preview.encoding,
        }),
    })
}

fn sanitize_message_attachment_relative_path(path: &str) -> CommandResult<String> {
    let normalized = path.trim().replace('\\', "/");
    let components: Vec<&str> = normalized.split('/').collect();
    if components.is_empty()
        || normalized.starts_with('/')
        || normalized.starts_with('~')
        || components.iter().any(|part| {
            part.is_empty()
                || *part == "."
                || *part == ".."
                || part.contains(':')
                || part.chars().any(char::is_control)
        })
    {
        return Err(CommandErrorVm::new(
            "attachment.invalid-path",
            serde_json::json!({ "path": path }),
        ));
    }
    Ok(components.join("/"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum AttachmentPreviewEncoding {
    DataUrl,
    Text,
    /// Not previewable; any file type can be attached.
    Binary,
}

struct AttachmentPreview {
    mime_type: String,
    content: String,
    encoding: AttachmentPreviewEncoding,
}

/// Reads an attachment for the workspace preview; `named_by` supplies its MIME type.
fn read_attachment_preview(path: &Path, named_by: &Path) -> CommandResult<AttachmentPreview> {
    let mime_type = gold_band::provider::file_mime_type(named_by);
    let bytes = fs::read(path).map_err(|e| {
        CommandErrorVm::new(
            "attachment.unreadable",
            serde_json::json!({ "message": e.to_string() }),
        )
    })?;
    if gold_band::provider::is_inline_image_mime_type(&mime_type) {
        let content = format!("data:{};base64,{}", mime_type, base64_encode(&bytes));
        return Ok(AttachmentPreview {
            mime_type,
            content,
            encoding: AttachmentPreviewEncoding::DataUrl,
        });
    }
    Ok(match String::from_utf8(bytes) {
        Ok(content) if !content.contains('\0') => AttachmentPreview {
            mime_type,
            content,
            encoding: AttachmentPreviewEncoding::Text,
        },
        _ => AttachmentPreview {
            mime_type,
            content: String::new(),
            encoding: AttachmentPreviewEncoding::Binary,
        },
    })
}

fn materialize_attachment_files_to_dir(
    dir: &camino::Utf8Path,
    files: &[MaterializeAttachmentFileInput],
) -> CommandResult<Vec<AttachmentFileVm>> {
    if files.len() > crate::view_models_conversation::MAX_ATTACHMENT_COUNT {
        return Err(CommandErrorVm::new(
            "conversation.attachment-count-exceeded",
            serde_json::json!({}),
        ));
    }

    fs::create_dir_all(dir.as_std_path()).map_err(|error| {
        CommandErrorVm::new(
            "conversation.attachment-materialize-failed",
            serde_json::json!({ "message": error.to_string() }),
        )
    })?;

    let mut total_size = 0_u64;
    let mut used_names = HashSet::new();
    let mut materialized = Vec::with_capacity(files.len());

    for file in files {
        let _declared_mime = file.mime.as_deref().unwrap_or_default();
        let name = sanitize_attachment_file_name(&file.name)?;
        let bytes = base64_decode(&file.data_base64).map_err(|message| {
            CommandErrorVm::new(
                "conversation.attachment-unreadable",
                serde_json::json!({ "name": file.name, "message": message }),
            )
        })?;
        let size = bytes.len() as u64;
        if size == 0 {
            return Err(CommandErrorVm::new(
                "conversation.attachment-unreadable",
                serde_json::json!({ "name": file.name }),
            ));
        }
        if size > crate::view_models_conversation::MAX_ATTACHMENT_PER_FILE {
            return Err(CommandErrorVm::new(
                "conversation.attachment-too-large",
                serde_json::json!({ "name": file.name }),
            ));
        }
        total_size += size;
        if total_size > crate::view_models_conversation::MAX_ATTACHMENT_TOTAL {
            return Err(CommandErrorVm::new(
                "conversation.attachment-total-too-large",
                serde_json::json!({}),
            ));
        }

        let name = unique_attachment_file_name(&name, &mut used_names);
        let path = dir.join(&name);
        fs::write(path.as_std_path(), bytes).map_err(|error| {
            CommandErrorVm::new(
                "conversation.attachment-materialize-failed",
                serde_json::json!({ "name": name, "message": error.to_string() }),
            )
        })?;
        materialized.push(AttachmentFileVm {
            path: path.to_string(),
            name,
            size,
            preview_url: None,
            content_url: None,
        });
    }

    Ok(materialized)
}

fn sanitize_attachment_file_name(name: &str) -> CommandResult<String> {
    let normalized = name.trim().replace('\\', "/");
    let file_name = normalized
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CommandErrorVm::new(
                "conversation.attachment-unreadable",
                serde_json::json!({ "name": name }),
            )
        })?;
    if file_name == "." || file_name == ".." || file_name.chars().any(char::is_control) {
        return Err(CommandErrorVm::new(
            "conversation.attachment-unreadable",
            serde_json::json!({ "name": name }),
        ));
    }
    Ok(file_name.to_string())
}

fn unique_attachment_file_name(base_name: &str, used_names: &mut HashSet<String>) -> String {
    let path = Path::new(base_name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(base_name);
    let ext = path.extension().and_then(|value| value.to_str());
    let mut index = 1_u32;
    loop {
        let candidate = if index == 1 {
            base_name.to_string()
        } else if let Some(ext) = ext {
            format!("{stem}-{index}.{ext}")
        } else {
            format!("{stem}-{index}")
        };
        if used_names.insert(candidate.to_lowercase()) {
            return candidate;
        }
        index += 1;
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            b'=' as char
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            b'=' as char
        });
    }
    out
}

fn base64_decode(value: &str) -> Result<Vec<u8>, String> {
    let normalized = value
        .split_once(',')
        .map(|(_, payload)| payload)
        .unwrap_or(value)
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    if normalized.is_empty() || normalized.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }

    let mut out = Vec::with_capacity((normalized.len() / 4) * 3);
    let bytes = normalized.as_bytes();
    for chunk in bytes.chunks(4) {
        let mut values = [0_u8; 4];
        let mut padding = 0;
        for (index, byte) in chunk.iter().enumerate() {
            if *byte == b'=' {
                padding += 1;
                values[index] = 0;
            } else if padding > 0 {
                return Err("invalid base64 padding".to_string());
            } else {
                values[index] =
                    base64_value(*byte).ok_or_else(|| "invalid base64 character".to_string())?;
            }
        }
        if padding > 2 {
            return Err("invalid base64 padding".to_string());
        }
        let n = ((values[0] as u32) << 18)
            | ((values[1] as u32) << 12)
            | ((values[2] as u32) << 6)
            | values[3] as u32;
        out.push(((n >> 16) & 0xFF) as u8);
        if padding < 2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if padding < 1 {
            out.push((n & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MaterializeAttachmentFileInput, base64_encode, conversation_project_app,
        decode_execution_history_cursor, delete_scheduled_execution_history_items,
        encode_execution_history_cursor, execution_history_vm, materialize_attachment_files_to_dir,
        message_attachment_content_from_attempt_dir, runtime_workspace_entry_for_project,
        scheduled_runtime_settings_vm, scheduled_service_error,
        search_registered_conversation_tasks, validate_execution_history_delete_batch,
        validate_scheduled_runtime_settings_input,
    };
    use camino::Utf8PathBuf;
    use gold_band::app::App;
    use gold_band::config::{ConversationWorkspaceEntry, StateConfig};
    use gold_band::domain::{RunOutcome, RunStatus, VERSION};
    use gold_band::runtime::{RunState, RuntimeExecutionPhase, RuntimeExecutionState, TaskState};
    use gold_band::scheduler::occurrence::ScheduledErrorCode;
    use gold_band::storage::{GoldBandPaths, sqlite::SearchIndex, write_json};
    use uuid::Uuid;

    #[test]
    fn demand_direct_ignores_a_failed_observation_for_a_replaced_launch() {
        use crate::view_models_conversation::ConversationValidationResultVm;
        use gold_band::config::{
            ConversationDirectConfig, ProviderDiagnosticSnapshot, activate_agent_launch,
        };
        let id = "fixture-direct-observation".parse().unwrap();
        let config: ConversationDirectConfig = serde_json::from_value(serde_json::json!({
            "agentType": "fixture-direct-observation"
        }))
        .unwrap();
        activate_agent_launch(&id, Some("current"));
        for fingerprint in [Some("previous"), None, Some("current")] {
            let diagnostic = ProviderDiagnosticSnapshot {
                checked_at: "100Z".into(),
                available: false,
                config_fingerprint: fingerprint.map(str::to_owned),
                capabilities: None,
                error: None,
            };
            let mut result = ConversationValidationResultVm {
                valid: true,
                missing_items: vec![],
            };
            super::validate_direct_observation(&id, &config, &diagnostic, &mut result);
            assert_eq!(result.valid, fingerprint != Some("current"));
            assert_eq!(result.missing_items.len(), usize::from(!result.valid));
        }
        activate_agent_launch(&id, None);
    }

    #[test]
    fn onboarding_profile_projects_alongside_a_saved_workspace_mode() {
        use gold_band::config::{
            ConversationDirectConfig, ConversationRunMode, ConversationRunModeEntry,
        };
        use gold_band::onboarding::model::{DefaultExecutionProfile, ModelSelection};
        let profile = DefaultExecutionProfile {
            agent_id: "codex-acp".parse().unwrap(),
            model_selection: ModelSelection::Explicit {
                model_id: "onboarding-model".into(),
            },
            config_options: [("effort".into(), "high".into())].into(),
            model_bound_overrides: Default::default(),
        };
        let mut saved = profile.initial_run_mode();
        saved.mode = ConversationRunMode::Workflow;
        saved.workflow_template_id = Some("my-template".into());
        saved.direct_config = Some(ConversationDirectConfig {
            agent_type: "codex-acp".into(),
            model_id: Some("former-choice".into()),
            ..saved.direct_config.unwrap()
        });
        let read =
            super::conversation_run_mode_for_authoring(Some(&saved), Some(&profile)).unwrap();
        assert_eq!(read.mode, "workflow");
        assert_eq!(read.workflow_template_id.as_deref(), Some("my-template"));
        assert_eq!(
            read.direct_config.unwrap().model_id.as_deref(),
            Some("former-choice")
        );
        let default = read.direct_draft_default.unwrap();
        assert_eq!(default.model_id.as_deref(), Some("onboarding-model"));
        assert_eq!(default.config_options["effort"], "high");
        assert!(default.permission_mode.is_none());
        assert!(!default.auto_accept);

        let provider_default = DefaultExecutionProfile {
            model_selection: ModelSelection::ProviderDefault,
            ..profile
        };
        let fresh =
            super::conversation_run_mode_for_authoring(None, Some(&provider_default)).unwrap();
        assert!(fresh.direct_config.is_none());
        assert!(fresh.direct_draft_default.unwrap().model_id.is_none());
        let empty = ConversationRunModeEntry {
            direct_config: None,
            ..saved
        };
        assert!(
            super::conversation_run_mode_for_authoring(Some(&empty), None)
                .unwrap()
                .direct_draft_default
                .is_none()
        );
    }

    #[test]
    fn runtime_workspace_entry_rejects_an_unavailable_workspace_before_admission() {
        let directory = tempfile::tempdir().unwrap();
        let workspace_path = directory
            .path()
            .join("removed-workspace")
            .to_string_lossy()
            .into_owned();
        let mut state = StateConfig::default();
        state
            .conversation_workspaces
            .push(ConversationWorkspaceEntry {
                project_id: "project-1".to_string(),
                workspace_path: workspace_path.clone(),
                name: "Removed workspace".to_string(),
                added_at: "2026-08-27T00:00:00Z".to_string(),
            });

        let error = tauri::async_runtime::block_on(runtime_workspace_entry_for_project(
            &state,
            "project-1",
        ))
        .unwrap_err();

        assert_eq!(error.code, "workspace.path-not-found");
        assert_eq!(error.params["projectId"], "project-1");
        assert_eq!(error.params["workspacePath"], workspace_path);
    }

    #[test]
    fn execution_history_cursor_round_trips_and_rejects_invalid_input() {
        use chrono::{TimeZone, Utc};

        let cursor = gold_band::scheduler::db::ScheduledExecutionHistoryCursor {
            last_accepted_at: Utc.with_ymd_and_hms(2026, 8, 25, 9, 30, 0).unwrap(),
            latest_occurrence_id: "occurrence-20".to_string(),
        };

        assert_eq!(
            decode_execution_history_cursor(&encode_execution_history_cursor(&cursor)).unwrap(),
            cursor
        );
        let error = decode_execution_history_cursor("not-a-cursor").unwrap_err();
        assert_eq!(error.code, ScheduledErrorCode::ValidationFailed.to_string());
        assert_eq!(error.params["field"], "cursor");
    }

    #[test]
    fn execution_history_projects_one_missing_run_as_unavailable() {
        use chrono::{TimeZone, Utc};
        use gold_band::scheduler::db::ScheduledExecutionHistoryRecord;

        let temp = tempfile::tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = App::new(repo_root);
        let at = Utc.with_ymd_and_hms(2026, 8, 25, 9, 30, 0).unwrap();
        let item = execution_history_vm(
            &app,
            ScheduledExecutionHistoryRecord {
                project_id: app.paths.project_id.clone(),
                scheduled_task_id: "scheduled-1".to_string(),
                task_id: "missing-task".to_string(),
                run_id: "missing-run".to_string(),
                first_accepted_at: at,
                last_accepted_at: at,
                occurrence_count: 1,
                latest_occurrence_id: "occurrence-1".to_string(),
                latest_summary: "summary".to_string(),
                latest_content_fingerprint: "fingerprint".to_string(),
            },
        );

        assert_eq!(
            item.availability,
            crate::view_models_conversation::ScheduledExecutionHistoryAvailabilityVm::Unavailable
        );
        assert!(item.run.is_none());
        let error = item
            .error
            .expect("unavailable item keeps a structured error");
        assert_eq!(error.code, ScheduledErrorCode::StorageFailed.to_string());
        assert_eq!(error.params["runId"], "missing-run");
    }

    #[test]
    fn batch_history_removal_isolates_failures_and_returns_terminal_results() {
        let input = |run_id: &str| {
            crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm {
                project_id: "project-1".to_string(),
                scheduled_task_id: "scheduled-1".to_string(),
                task_id: "task-1".to_string(),
                run_id: run_id.to_string(),
                through_occurrence_id: format!("occurrence-{run_id}"),
            }
        };
        let results = delete_scheduled_execution_history_items(
            vec![input("run-not-found"), input("run-completed")],
            |item| {
                if item.run_id == "run-not-found" {
                    return Err(crate::scheduled_service::ScheduledServiceError::new(
                        ScheduledErrorCode::NotFound,
                        serde_json::json!({
                            "operation": "remove-execution-history",
                            "runId": item.run_id,
                        }),
                    ));
                }
                Ok(gold_band::scheduler::db::RemoveExecutionHistoryResult::Removed(1))
            },
        );

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].run_id, "run-not-found");
        assert_eq!(
            results[0].status,
            crate::view_models_conversation::ScheduledExecutionHistoryDeleteStatusVm::Failed
        );
        assert_eq!(
            results[0].code.as_deref(),
            Some(ScheduledErrorCode::NotFound.to_string().as_str())
        );
        assert_eq!(results[1].run_id, "run-completed");
        assert_eq!(results[1].through_occurrence_id, "occurrence-run-completed");
        assert_eq!(
            results[1].status,
            crate::view_models_conversation::ScheduledExecutionHistoryDeleteStatusVm::Completed
        );
        assert!(results[1].code.is_none());
    }

    #[test]
    fn batch_history_delete_rejects_more_than_the_typed_batch_max() {
        let items = (0..=gold_band::scheduler::db::EXECUTION_HISTORY_BATCH_MAX)
            .map(
                |index| crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm {
                    project_id: "project-1".to_string(),
                    scheduled_task_id: "scheduled-1".to_string(),
                    task_id: "task-1".to_string(),
                    run_id: format!("run-{index}"),
                    through_occurrence_id: format!("occurrence-{index}"),
                },
            )
            .collect::<Vec<_>>();

        let error = validate_execution_history_delete_batch(&items).unwrap_err();

        assert_eq!(error.code, ScheduledErrorCode::ValidationFailed.to_string());
        assert_eq!(error.params["field"], "items");
        assert_eq!(error.params["reason"], "batch-too-large");
        assert_eq!(
            error.params["max"],
            gold_band::scheduler::db::EXECUTION_HISTORY_BATCH_MAX
        );
    }

    #[test]
    fn batch_history_delete_accepts_the_typed_batch_max_before_creating_operations() {
        let items = (0..gold_band::scheduler::db::EXECUTION_HISTORY_BATCH_MAX)
            .map(
                |index| crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm {
                    project_id: "project-1".to_string(),
                    scheduled_task_id: "scheduled-1".to_string(),
                    task_id: "task-1".to_string(),
                    run_id: format!("run-{index}"),
                    through_occurrence_id: format!("occurrence-{index}"),
                },
            )
            .collect::<Vec<_>>();

        assert!(validate_execution_history_delete_batch(&items).is_ok());
    }

    #[test]
    fn batch_history_delete_rejects_an_empty_watermark() {
        let items = vec![
            crate::view_models_conversation::ScheduledExecutionHistoryDeleteInputVm {
                project_id: "project-1".to_string(),
                scheduled_task_id: "scheduled-1".to_string(),
                task_id: "task-1".to_string(),
                run_id: "run-1".to_string(),
                through_occurrence_id: "  ".to_string(),
            },
        ];

        let error = validate_execution_history_delete_batch(&items).unwrap_err();

        assert_eq!(error.code, ScheduledErrorCode::ValidationFailed.to_string());
        assert_eq!(error.params["field"], "items[0].throughOccurrenceId");
        assert_eq!(error.params["reason"], "required");
    }

    #[test]
    fn scheduled_runtime_settings_reject_retention_below_minimum() {
        let error = validate_scheduled_runtime_settings_input(
            &crate::view_models_conversation::ScheduledRuntimeSettingsInputVm {
                keep_awake_enabled: true,
                completion_notifications_enabled: true,
                occurrence_retention_days: 0,
            },
        )
        .unwrap_err();

        assert_eq!(error.code, ScheduledErrorCode::ValidationFailed);
        assert_eq!(error.params["actual"], 0);
    }

    #[test]
    fn scheduled_runtime_settings_reject_retention_above_maximum() {
        let error = validate_scheduled_runtime_settings_input(
            &crate::view_models_conversation::ScheduledRuntimeSettingsInputVm {
                keep_awake_enabled: false,
                completion_notifications_enabled: false,
                occurrence_retention_days: 3651,
            },
        )
        .unwrap_err();

        assert_eq!(error.code, ScheduledErrorCode::ValidationFailed);
        assert_eq!(error.params["actual"], 3651);
    }

    #[test]
    fn scheduled_runtime_settings_report_config_and_effective_power_separately() {
        let config = gold_band::config::RuntimeConfig {
            scheduled_keep_awake_enabled: true,
            scheduled_completion_notifications_enabled: false,
            scheduled_occurrence_retention_days: 90,
            ..gold_band::config::RuntimeConfig::default()
        };
        let vm = scheduled_runtime_settings_vm(
            &config,
            crate::scheduled_runtime::power::ScheduledPowerStatus {
                effective: false,
                enabled_job_count: 4,
                error: Some(gold_band::scheduler::occurrence::ScheduledError::new(
                    ScheduledErrorCode::PowerInhibitorFailed,
                )),
            },
        );

        assert!(vm.keep_awake_enabled);
        assert!(!vm.keep_awake_effective);
        assert!(!vm.completion_notifications_enabled);
        assert_eq!(vm.enabled_job_count, 4);
        assert_eq!(vm.occurrence_retention_days, 90);
        assert_eq!(
            vm.power_error_code.as_deref(),
            Some("SCHEDULED_POWER_INHIBITOR_FAILED")
        );
    }

    #[test]
    fn workspace_name_for_project_uses_registered_workspace_name() {
        let mut state = StateConfig::default();
        state
            .conversation_workspaces
            .push(ConversationWorkspaceEntry {
                project_id: "project-a".to_string(),
                workspace_path: "D:/workspace-a".to_string(),
                name: "Workspace A".to_string(),
                added_at: "2026-07-30T00:00:00Z".to_string(),
            });

        assert_eq!(
            super::workspace_name_for_project(&state, "project-a"),
            "Workspace A"
        );
        assert_eq!(
            super::workspace_name_for_project(&state, "project-b"),
            "project-b"
        );
    }

    #[test]
    fn scheduled_service_errors_keep_structured_command_contract() {
        let error = crate::scheduled_service::ScheduledServiceError {
            code: ScheduledErrorCode::Conflict,
            params: serde_json::json!({
                "scheduledTaskId": "scheduled-a",
                "revision": 3,
            }),
            trace_id: Some("trace-a".to_string()),
        };

        let mapped = scheduled_service_error(error);

        assert_eq!(mapped.code, "SCHEDULED_CONFLICT");
        assert_eq!(
            mapped.params,
            serde_json::json!({
                "scheduledTaskId": "scheduled-a",
                "revision": 3,
                "traceId": "trace-a",
            })
        );
    }

    #[test]
    fn scheduled_diagnostics_uses_the_persisted_deadline() {
        let definition = gold_band::scheduler::ScheduledTaskDefinition::new(
            "project-a",
            "scheduled-a",
            "direct",
            gold_band::scheduler::ScheduleSpec::at(chrono::Utc::now() + chrono::Duration::hours(1)),
            gold_band::scheduler::OverlapPolicy::SkipWhenRunning,
        )
        .unwrap();
        let record = gold_band::scheduler::db::ScheduledJobRecord {
            definition,
            revision: 3,
            next_run_at: None,
        };

        let diagnostics = super::scheduled_task_diagnostics_vm(
            "project-a".to_string(),
            "scheduled-a".to_string(),
            record,
            0,
            Vec::new(),
        );

        assert_eq!(diagnostics.next_at, None);
    }

    #[test]
    fn conversation_search_scopes_registered_roots_and_navigates_to_root_or_no_run() {
        use crate::view_models_conversation::{
            ConversationWorkspaceSource, ConversationWorkspaceVm,
            conversation_sidebar_vm_from_sources,
        };
        use gold_band::runtime::{BranchWorkspaceOwner, RunWorktreeState, TaskOrigin};

        let temp = tempfile::tempdir().unwrap();
        let dir = camino::Utf8Path::from_path(temp.path()).unwrap();
        let paths = gold_band::storage::StoragePathConfig {
            app_key: "search-test",
            config_dir_name: ".search-test",
            home_env_var: "GOLD_BAND_CONVERSATION_SEARCH_FIXTURE_HOME",
        };
        assert!(std::env::var_os(paths.home_env_var).is_none());
        let make_app = |name: &str| {
            // A workspace/home may itself contain a directory called `projects`.
            let repo = dir.join("projects").join(name);
            std::fs::create_dir_all(&repo).unwrap();
            assert!(
                GoldBandPaths::new_with_path_config(&repo, paths)
                    .user_gold_band_root
                    .starts_with(dir)
            );
            App::with_config_and_path_config(repo, Default::default(), paths)
        };
        let app = make_app("first");
        let other = make_app("second");
        let hidden = make_app("unregistered");
        let index = SearchIndex::open(&dir.join("search.db")).unwrap();
        let add = |app: &App, id: &str, origin| {
            write_json(
                &app.paths.task_file(id),
                &TaskState {
                    commit_source_marker_enabled: false,

                    forge_naming: None,
                    version: VERSION.to_string(),
                    id: id.to_owned(),
                    title: Some("Searchable".to_owned()),
                    description: None,
                    uuid: Some(format!("{}-{id}", app.paths.project_id)),
                    origin,
                },
            )
            .unwrap();
            index.index_task_with_retry(&app.paths.task_dir(id), id);
        };
        let task_id = "task-001";
        let run_id = "run-001";
        add(&app, "task-003", None);
        add(&other, task_id, Some(TaskOrigin::Forge));
        add(&hidden, task_id, Some(TaskOrigin::Forge));
        add(&app, task_id, Some(TaskOrigin::ForgeTrial));
        add(&app, "task-002", Some(TaskOrigin::Forge));
        write_json(
            &app.paths.run_file(task_id, run_id),
            &RunState {
                connection_specs: Vec::new(),
                version: VERSION.to_string(),
                id: run_id.to_string(),
                task_id: task_id.to_string(),
                task_uuid: None,
                status: RunStatus::Completed,
                outcome: Some(RunOutcome::Success),
                started_at: "2026-07-24T00:00:00Z".to_string(),
                updated_at: "2026-07-24T00:01:00Z".to_string(),
                workflow_snapshot: "workflow.snapshot.json".to_string(),
                current_round: Some("round-001".to_string()),
                current_node: Some("direct-agent".to_string()),
                current_attempt: Some("attempt-001".to_string()),
                new_rounds_opened: 0,
                pause_reason: None,
                uuid: None,
                rerun: None,
                last_executed_node: None,
                worktree: None,
                execution: RuntimeExecutionState::new(
                    RuntimeExecutionPhase::Terminal,
                    None,
                    "2026-07-24T00:01:00Z",
                ),
            },
        )
        .unwrap();

        let mut child: RunState =
            gold_band::storage::read_json(&app.paths.run_file(task_id, run_id)).unwrap();
        child.id = "run-002".to_owned();
        child.updated_at = "2026-07-25T00:01:00Z".to_owned();
        child.worktree = Some(RunWorktreeState {
            path: dir.join("child"),
            branch: "branch".to_owned(),
            fork_commit: "abc".to_owned(),
            graph_owner: Some(BranchWorkspaceOwner {
                run_id: run_id.to_owned(),
                round_id: "round-001".to_owned(),
                group_id: "parallel".to_owned(),
                group_attempt_id: "attempt-001".to_owned(),
                branch_node_id: "branch".to_owned(),
            }),
        });
        write_json(&app.paths.run_file(task_id, &child.id), &child).unwrap();

        let mut state = StateConfig::default();
        for workspace in [&app, &other] {
            state
                .conversation_workspaces
                .push(ConversationWorkspaceEntry {
                    project_id: workspace.paths.project_id.clone(),
                    workspace_path: workspace.paths.repo_root.to_string(),
                    name: "Same name".to_owned(),
                    added_at: "2026-07-24T00:00:00Z".to_owned(),
                });
        }
        let project_id = app.paths.project_id.clone();
        let global =
            search_registered_conversation_tasks(&app, &state, &index, "Searchable", 10).unwrap();
        assert_eq!(global.len(), 4);
        assert!(
            global
                .iter()
                .any(|hit| hit.project_id == other.paths.project_id && hit.task_id == task_id)
        );
        assert!(
            global
                .iter()
                .any(|hit| hit.task_id == "task-003" && hit.origin.is_none())
        );
        let results: Vec<_> = global
            .iter()
            .filter(|hit| hit.project_id == project_id && hit.origin.is_some())
            .collect();
        assert_eq!(results.len(), 2);
        let trial = results.iter().find(|hit| hit.task_id == task_id).unwrap();
        assert_eq!(trial.task_uuid, Some(format!("{project_id}-{task_id}")));
        assert_eq!(trial.origin.as_deref(), Some("forge-trial"));
        assert_eq!(trial.latest_run.as_ref().unwrap().run_id, run_id);
        let draft = results
            .iter()
            .find(|hit| hit.task_id == "task-002")
            .unwrap();
        assert_eq!(draft.origin.as_deref(), Some("forge"));
        assert!(draft.latest_run.is_none());

        // Reuse the same registered path, numeric ID, title, and origin before reindexing.
        let draft_id = &draft.task_id;
        let mut instance = app.task_show(draft_id).unwrap();
        instance.description = Some("supersededcontent".to_owned());
        write_json(&app.paths.task_file(draft_id), &instance).unwrap();
        index.index_task_with_retry(&app.paths.task_dir(draft_id), draft_id);
        let search_body = |query: &str| {
            search_registered_conversation_tasks(&app, &state, &index, query, 10).unwrap()
        };
        assert_eq!(search_body("supersededcontent").len(), 1);
        instance.uuid = Some("replacement-uuid".to_owned());
        instance.description = Some("replacementcontent".to_owned());
        write_json(&app.paths.task_file(draft_id), &instance).unwrap();
        assert!(search_body("supersededcontent").is_empty());
        index.index_task_with_retry(&app.paths.task_dir(draft_id), draft_id);
        let replacement = search_body("replacementcontent");
        assert_eq!(replacement.len(), 1);
        assert_eq!(replacement[0].task_uuid, instance.uuid);

        let sidebar = conversation_sidebar_vm_from_sources(
            &state,
            &[ConversationWorkspaceSource {
                workspace: ConversationWorkspaceVm {
                    project_id: project_id.clone(),
                    workspace_path: app.paths.repo_root.to_string(),
                    name: "Same name".to_owned(),
                },
                app,
            }],
        );
        let row = sidebar.tasks_by_workspace[&project_id]
            .iter()
            .find(|row| row.task_id == task_id)
            .unwrap();
        assert_eq!(row.latest_run.as_ref().unwrap().run_id, run_id);
        assert_eq!(row.runs.len(), 2);
    }

    #[test]
    fn materializes_memory_attachments_from_canonical_decoded_bytes() {
        let root = Utf8PathBuf::from_path_buf(
            std::env::temp_dir()
                .join("gold-band-materialize-test")
                .join(Uuid::new_v4().to_string()),
        )
        .unwrap();
        let files = vec![
            MaterializeAttachmentFileInput {
                name: "shot.png".to_string(),
                mime: Some("image/png".to_string()),
                data_base64: base64_encode(&[1, 2, 3, 4]),
            },
            MaterializeAttachmentFileInput {
                name: "nested\\shot.png".to_string(),
                mime: Some("image/png".to_string()),
                data_base64: base64_encode(&[5, 6, 7]),
            },
        ];

        let result = materialize_attachment_files_to_dir(&root, &files).unwrap();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name, "shot.png");
        assert_eq!(result[1].name, "shot-2.png");
        assert_eq!(result[0].size, 4);
        assert_eq!(result[1].size, 3);
        assert_eq!(std::fs::read(&result[0].path).unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(std::fs::read(&result[1].path).unwrap(), vec![5, 6, 7]);

        let _ = std::fs::remove_dir_all(root.as_std_path());
    }

    #[test]
    fn materializes_any_attachment_type() {
        let root = Utf8PathBuf::from_path_buf(
            std::env::temp_dir()
                .join("gold-band-materialize-test")
                .join(Uuid::new_v4().to_string()),
        )
        .unwrap();
        let files = vec![MaterializeAttachmentFileInput {
            name: "archive.exe".to_string(),
            mime: None,
            data_base64: base64_encode(&[1, 2]),
        }];

        let result = materialize_attachment_files_to_dir(&root, &files).unwrap();

        assert_eq!(result[0].name, "archive.exe");
        assert_eq!(std::fs::read(&result[0].path).unwrap(), vec![1, 2]);
        let _ = std::fs::remove_dir_all(root.as_std_path());
    }

    #[test]
    fn shows_message_attachment_from_attempt_user_inputs() {
        let root = Utf8PathBuf::from_path_buf(
            std::env::temp_dir()
                .join("gold-band-message-attachment-test")
                .join(Uuid::new_v4().to_string()),
        )
        .unwrap();
        let user_inputs = root.join("user-inputs");
        std::fs::create_dir_all(user_inputs.as_std_path()).unwrap();
        std::fs::write(user_inputs.join("image.png").as_std_path(), [1_u8, 2, 3]).unwrap();
        std::fs::write(user_inputs.join("notes.txt").as_std_path(), "runtime notes").unwrap();

        let content = message_attachment_content_from_attempt_dir(
            &root,
            "image.png",
            "user-inputs/image.png",
        )
        .unwrap();

        assert_eq!(content.kind, "message-attachment");
        assert_eq!(content.title, "image.png");
        assert!(content.content.starts_with("data:image/png;base64,"));
        assert_eq!(content.content, "data:image/png;base64,AQID");

        let text_content = message_attachment_content_from_attempt_dir(
            &root,
            "notes.txt",
            "user-inputs/notes.txt",
        )
        .unwrap();
        assert_eq!(text_content.kind, "message-attachment");
        assert_eq!(text_content.title, "notes.txt");
        assert_eq!(text_content.content, "runtime notes");
        assert_eq!(text_content.metadata["encoding"], "text");

        std::fs::write(
            user_inputs.join("tool.exe").as_std_path(),
            [0x4d_u8, 0x5a, 0, 0xff],
        )
        .unwrap();
        let binary_content =
            message_attachment_content_from_attempt_dir(&root, "tool.exe", "user-inputs/tool.exe")
                .unwrap();
        assert_eq!(binary_content.content, "");
        assert_eq!(binary_content.metadata["encoding"], "binary");
        assert_eq!(binary_content.metadata["isImage"], false);
        let _ = std::fs::remove_dir_all(root.as_std_path());
    }

    #[test]
    fn shows_same_named_message_images_from_distinct_content_addressed_paths() {
        use gold_band::provider::{AttachmentProjectionPolicy, resolve_user_input_attachments};

        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let attempt_dir = root.join("attempt-001");
        let mut attachments = Vec::new();
        for (index, color) in [[255, 0, 0], [0, 0, 255]].into_iter().enumerate() {
            let source = root.join(index.to_string()).join("image.png");
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            image::RgbImage::from_pixel(2, 2, image::Rgb(color))
                .save(&source)
                .unwrap();
            let bytes = std::fs::read(&source).unwrap();
            let resolved = resolve_user_input_attachments(
                &[source.to_string()],
                &attempt_dir,
                AttachmentProjectionPolicy::from(&gold_band::config::RuntimeConfig::default()),
            )
            .unwrap();
            attachments.push((resolved[0].meta.clone(), bytes));
        }
        assert_ne!(attachments[0].0.path, attachments[1].0.path);
        // Read both after publication, then reopen the first: each locator must keep its bytes.
        for index in [0, 1, 0] {
            let (meta, bytes) = &attachments[index];
            let content =
                message_attachment_content_from_attempt_dir(&attempt_dir, &meta.name, &meta.path)
                    .unwrap();
            assert_eq!(content.title, "image.png");
            assert_eq!(content.kind, "message-attachment");
            assert_eq!(content.metadata["path"], meta.path);
            assert_eq!(content.metadata["mimeType"], "image/png");
            assert_eq!(content.metadata["encoding"], "data-url");
            assert_eq!(
                content.content,
                format!("data:image/png;base64,{}", base64_encode(bytes))
            );
        }
    }

    #[test]
    fn rejects_message_attachment_path_traversal() {
        let root = Utf8PathBuf::from_path_buf(
            std::env::temp_dir()
                .join("gold-band-message-attachment-test")
                .join(Uuid::new_v4().to_string()),
        )
        .unwrap();

        let error = message_attachment_content_from_attempt_dir(&root, "image.png", "../image.png")
            .unwrap_err();

        assert_eq!(error.code, "attachment.invalid-path");
        let _ = std::fs::remove_dir_all(root.as_std_path());
    }

    // ── Workspace resolution tests ──

    #[test]
    fn workspace_entry_does_not_implicitly_resolve_desktop_context() {
        let state = gold_band::config::StateConfig::default();

        let result = super::workspace_entry_for_project(&state, "desktop-workspace");

        assert!(result.is_none());
    }

    #[test]
    fn workspace_entry_resolves_non_default_from_state() {
        let mut state = gold_band::config::StateConfig::default();
        state
            .conversation_workspaces
            .push(gold_band::config::ConversationWorkspaceEntry {
                project_id: "claude-code".to_string(),
                workspace_path: "/path/to/claude-code".to_string(),
                name: "claude-code".to_string(),
                added_at: "2025-01-01T00:00:00Z".to_string(),
            });

        let result = super::workspace_entry_for_project(&state, "claude-code");
        assert!(result.is_some());
        let (path, id) = result.unwrap();
        assert_eq!(path, "/path/to/claude-code");
        assert_eq!(id, "claude-code");
    }

    #[cfg(windows)]
    #[test]
    fn workspace_entry_rejects_noncanonical_project_id_case() {
        let mut state = gold_band::config::StateConfig::default();
        state
            .conversation_workspaces
            .push(gold_band::config::ConversationWorkspaceEntry {
                project_id: "d--projects-code-ai-claude-code".to_string(),
                workspace_path: "D:\\Projects\\code\\ai\\claude code".to_string(),
                name: "claude code".to_string(),
                added_at: "2025-01-01T00:00:00Z".to_string(),
            });

        let result = super::workspace_entry_for_project(&state, "D--Projects-code-ai-claude-code");

        assert!(result.is_none());
    }

    #[test]
    fn workspace_entry_returns_none_for_unknown_project() {
        let state = gold_band::config::StateConfig::default();

        let result = super::workspace_entry_for_project(&state, "no-such-workspace");
        assert!(result.is_none());
    }

    #[test]
    fn remove_conversation_workspace_cleans_up_pins_and_run_modes() {
        let mut state = gold_band::config::StateConfig::default();
        state
            .conversation_workspaces
            .push(gold_band::config::ConversationWorkspaceEntry {
                project_id: "ws-a".to_string(),
                workspace_path: "/ws-a".to_string(),
                name: "Workspace A".to_string(),
                added_at: "2025-01-01T00:00:00Z".to_string(),
            });
        state
            .conversation_workspaces
            .push(gold_band::config::ConversationWorkspaceEntry {
                project_id: "ws-b".to_string(),
                workspace_path: "/ws-b".to_string(),
                name: "Workspace B".to_string(),
                added_at: "2025-01-01T00:00:00Z".to_string(),
            });
        state.last_conversation_workspace = Some("ws-a".to_string());
        state
            .conversation_pins
            .push(gold_band::config::ConversationPin {
                project_id: "ws-a".to_string(),
                task_id: "task-1".to_string(),
                order: 0,
            });
        state
            .conversation_pins
            .push(gold_band::config::ConversationPin {
                project_id: "ws-b".to_string(),
                task_id: "task-2".to_string(),
                order: 1,
            });
        state.conversation_run_modes.insert(
            "ws-a".to_string(),
            gold_band::config::ConversationRunModeEntry {
                mode: gold_band::config::ConversationRunMode::Auto,
                workflow_template_id: None,
                optional_entry_preferences: Default::default(),
                direct_config: None,
                direct_preferences: Default::default(),
                auto_config: None,
                authoring_revision: 0,
            },
        );

        let removed = super::remove_workspace_from_state(&mut state, "ws-a").unwrap();

        assert_eq!(removed.name, "Workspace A");
        assert_eq!(state.conversation_workspaces.len(), 1);
        assert_eq!(state.conversation_workspaces[0].project_id, "ws-b");
        assert_eq!(state.conversation_pins.len(), 1);
        assert_eq!(state.conversation_pins[0].project_id, "ws-b");
        assert!(state.conversation_run_modes.get("ws-a").is_none());
        assert_eq!(state.last_conversation_workspace.as_deref(), Some("ws-b"));
    }

    #[test]
    fn selection_execution_plan_uses_desktop_diagnostics_and_selection() {
        use crate::state::{DesktopContext, DesktopState};
        use gold_band::config::{ManagedAgentId, RuntimeConfig, activate_agent_launch};

        crate::state::tests::with_isolated_home(|paths| {
            let id: ManagedAgentId = "fixture-plan-selection".parse().unwrap();
            let root = paths.repo_root.join("selected-workspace");
            std::fs::create_dir_all(&root).unwrap();
            let selected = GoldBandPaths::new(root);
            assert_ne!(paths.project_id, selected.project_id);
            let mut agent =
                gold_band::config::catalog_agent_default_config("codebuddy-code").unwrap();
            agent.adapter.command = std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut config = RuntimeConfig::default();
            config.agents.insert(id.clone(), agent);
            let context = DesktopContext {
                repo_root: paths.repo_root.clone(),
                config,
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            };
            let app = context.app();
            let fingerprint = app.resolve_agent_launch(id.as_str()).unwrap().fingerprint;
            activate_agent_launch(&id, Some(&fingerprint));
            let health = crate::onboarding::setup_diagnostic(fingerprint, serde_json::json!({}));
            write_json(
                &paths.agent_diagnostics_file(),
                &std::collections::BTreeMap::from([(id.clone(), health)]),
            )
            .unwrap();
            app.with_state(|settings| {
                settings
                    .conversation_workspaces
                    .push(ConversationWorkspaceEntry {
                        project_id: selected.project_id.clone(),
                        workspace_path: selected.repo_root.to_string(),
                        name: "Fixture".into(),
                        added_at: "1Z".into(),
                    });
                (true, ())
            })
            .unwrap();
            let state = DesktopState::new(context);
            let (tx, rx) = std::sync::mpsc::channel();
            state.agent_selection.get_or_init(|| {
                std::sync::Arc::new(move |id, result, scope| {
                    tx.send((
                        id,
                        result.is_ok(),
                        scope.project_id.clone(),
                        scope.repo_root.clone(),
                    ))
                    .unwrap();
                })
            });
            // Keep a live snapshot while the disk projection is unavailable.
            std::fs::remove_file(paths.agent_diagnostics_file()).unwrap();
            let (workspace, _) = super::execution_plan_app(&state, &selected.project_id).unwrap();
            assert!(
                workspace
                    .provider_diagnostics()
                    .get(id.as_str())
                    .is_some_and(|d| d.available)
            );
            assert!(rx.try_recv().is_err());
            let task = "task-007";
            write_json(
                &workspace.paths.workflow_file(task),
                &serde_json::json!({
                    "workflow": {
                        "version": VERSION, "id": "test", "entry": "dev",
                        "nodes": [{"type": "worker", "id": "dev", "executionSlotId": "slot"}],
                        "edges": []
                    },
                    "modelBindings": {"bindings": [{"executionSlotId": "slot", "agentId": id.as_str()}]}
                }),
            ).unwrap();
            workspace.executable_task_workflow(task).unwrap();
            assert_eq!(
                rx.try_recv().unwrap(),
                (id, true, selected.project_id, selected.repo_root)
            );
            assert!(rx.try_recv().is_err());
        });
    }

    #[test]
    fn execution_plan_reads_the_registered_conversation_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let path_config = gold_band::storage::StoragePathConfig {
            app_key: "gold-band-execution-plan-workspace-test",
            config_dir_name: ".gold-band-execution-plan-workspace-test",
            home_env_var: "GOLD_BAND_EXECUTION_PLAN_WORKSPACE_TEST_HOME",
        };
        let desktop_root = Utf8PathBuf::from_path_buf(directory.path().join("desktop")).unwrap();
        let foreign_root = Utf8PathBuf::from_path_buf(directory.path().join("foreign")).unwrap();
        std::fs::create_dir_all(desktop_root.as_std_path()).unwrap();
        std::fs::create_dir_all(foreign_root.as_std_path()).unwrap();
        let config = gold_band::config::RuntimeConfig::default();
        let desktop = App::with_config_and_path_config(desktop_root, config.clone(), path_config);
        let foreign =
            App::with_config_and_path_config(foreign_root.clone(), config.clone(), path_config);
        desktop
            .with_state(|state| {
                state
                    .conversation_workspaces
                    .push(ConversationWorkspaceEntry {
                        project_id: foreign.paths.project_id.clone(),
                        workspace_path: foreign_root.to_string(),
                        name: "Foreign".to_string(),
                        added_at: "2026-09-23T00:00:00Z".to_string(),
                    });
                (true, ())
            })
            .unwrap();

        let direct = desktop.get_conversation_execution_plan(
            &foreign.paths.project_id,
            "task-missing",
            "task-uuid",
            "run-missing",
        );
        assert_eq!(
            direct.unwrap_err().code(),
            gold_band::execution_plan::error::CURRENT_LOCATOR_CONFLICT
        );

        let (workspace_app, resolved_project_id) =
            conversation_project_app(&desktop, config, &foreign.paths.project_id).unwrap();
        assert_eq!(resolved_project_id, foreign.paths.project_id);
        assert_eq!(workspace_app.paths.repo_root, foreign.paths.repo_root);
        let missing = workspace_app.get_conversation_execution_plan(
            &resolved_project_id,
            "task-missing",
            "task-uuid",
            "run-missing",
        );
        assert_eq!(
            missing.unwrap_err().code(),
            gold_band::execution_plan::error::NOT_FOUND
        );
    }
}

#[cfg(test)]
#[path = "conversation_management_tests.rs"]
mod management_tests;
