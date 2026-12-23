//! Native approval boundary for node capabilities. An IPC caller cannot choose an executable path
//! or supply the warning, and no prepared grant is handed to the WebView.
use crate::commands::{CommandResult, command_error, spawn_blocking_command};
use crate::commands_forge::project_scoped_app;
use crate::state::DesktopState;
use camino::Utf8PathBuf;
use gold_band::config::{DesktopLanguage, McpTransportConfig};
use gold_band::workflow_dependency::{
    DependencyError, DependencyKind, WorkflowDependency, resources,
    runner::{DependencyGrant, DependencyTarget},
};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

fn pick_file(window: &WebviewWindow) -> CommandResult<Option<Utf8PathBuf>> {
    window
        .dialog()
        .file()
        .set_parent(window)
        .blocking_pick_file()
        .map(|file| {
            let invalid = || command_error(DependencyError::Invalid.into());
            Utf8PathBuf::from_path_buf(file.into_path().map_err(|_| invalid())?)
                .map_err(|_| invalid())
        })
        .transpose()
}

#[tauri::command]
pub async fn pick_workflow_dependency(
    state: State<'_, DesktopState>,
    window: WebviewWindow,
    project_id: String,
    kind: DependencyKind,
) -> CommandResult<Option<WorkflowDependency>> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let (app, _) = project_scoped_app(&context, &project_id)?;
        let Some(path) = pick_file(&window)? else {
            return Ok(None);
        };
        resources::import_file(&app.paths, &path, kind)
            .map(Some)
            .map_err(command_error)
    })
    .await
}

#[derive(serde::Serialize)]
pub struct ServerSummary {
    id: String,
    name: String,
}

#[tauri::command]
pub async fn list_workflow_dependency_servers(
    state: State<'_, DesktopState>,
    project_id: String,
) -> CommandResult<Vec<ServerSummary>> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let (app, _) = project_scoped_app(&context, &project_id)?;
        let servers = app.enabled_mcp_servers().map_err(command_error)?;
        Ok(servers.into_iter().filter_map(|s| {
            if s.managed || !matches!(&s.transport, McpTransportConfig::Stdio { command, .. } if std::path::Path::new(command).is_absolute()) {
                return None;
            }
            Some(ServerSummary { id: s.id, name: s.name })
        }).collect())
    }).await
}

fn grant_labels(language: DesktopLanguage) -> CommandResult<(String, String)> {
    let catalog: std::collections::BTreeMap<String, (String, String)> = serde_json::from_str(
        include_str!(concat!(env!("OUT_DIR"), "/dependency-dialog.json")),
    )
    .map_err(|_| command_error(DependencyError::Unavailable.into()))?;
    let tag = serde_json::to_value(language)
        .map_err(|_| command_error(DependencyError::Unavailable.into()))?;
    catalog
        .get(tag.as_str().unwrap_or("en"))
        .or_else(|| catalog.get("en"))
        .cloned()
        .ok_or_else(|| command_error(DependencyError::Unavailable.into()))
}

#[tauri::command]
pub async fn grant_workflow_dependency(
    state: State<'_, DesktopState>,
    window: WebviewWindow,
    project_id: String,
    target: DependencyTarget,
    grant: DependencyGrant,
) -> CommandResult<bool> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let (app, _) = project_scoped_app(&context, &project_id)?;
        let picked = match &grant {
            DependencyGrant::Cli { .. } | DependencyGrant::Script { .. } => {
                let Some(path) = pick_file(&window)? else {
                    return Ok(false);
                };
                Some(path)
            }
            DependencyGrant::Mcp { .. } => None,
        };
        let prepared = app
            .prepare_dependency_grant(&target, grant, picked.as_deref())
            .map_err(command_error)?;
        let (title, warning) = grant_labels(app.config.desktop_language)?;
        let details = prepared.description();
        if details.chars().count() > 2048
            || details
                .chars()
                .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return Err(command_error(DependencyError::Limit.into()));
        }
        let approved = window
            .dialog()
            .message(format!("{warning}\n\n{details}"))
            .parent(&window)
            .title(title)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancel)
            .blocking_show();
        if !approved {
            return Ok(false);
        }
        // The workspace or executable may have changed while the native dialog was open.
        let (app, _) = project_scoped_app(&context, &project_id)?;
        app.confirm_dependency_grant(prepared)
            .map_err(command_error)?;
        Ok(true)
    })
    .await
}

#[tauri::command]
pub async fn check_workflow_dependency(
    state: State<'_, DesktopState>,
    project_id: String,
    target: DependencyTarget,
) -> CommandResult<()> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let (app, _) = project_scoped_app(&context, &project_id)?;
        app.check_dependency(&target).map_err(command_error)
    })
    .await
}

#[tauri::command]
pub async fn revoke_workflow_dependency(
    state: State<'_, DesktopState>,
    project_id: String,
    target: DependencyTarget,
) -> CommandResult<()> {
    let context = state.context().map_err(command_error)?;
    spawn_blocking_command(move || {
        let (app, _) = project_scoped_app(&context, &project_id)?;
        app.revoke_dependency(&target).map_err(command_error)
    })
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_approval_uses_the_installed_ui_catalog() {
        for language in super::DesktopLanguage::ALL {
            let (title, warning) = super::grant_labels(language).unwrap();
            assert!(!title.trim().is_empty());
            assert!(warning.contains("worktree"));
        }
    }
}
