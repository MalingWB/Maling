use crate::commands::{CommandErrorVm, CommandResult, spawn_blocking_command};
use crate::detached_window::{
    WorkspaceWindows, terminal::DetachedWindowRegistry, trusted_workspace_caller,
};
use tauri::{Manager, Webview};

fn unavailable() -> CommandErrorVm {
    CommandErrorVm {
        code: "terminal.clipboard-unavailable".into(),
        params: serde_json::json!({}),
    }
}

// Authorize the calling WebView, not its parent window (which can host remote pages).
fn authorize(webview: &Webview) -> CommandResult<()> {
    if trusted_workspace_caller(&webview.state::<WorkspaceWindows>(), webview)
        || webview
            .state::<DetachedWindowRegistry>()
            .contains(webview.label())
    {
        Ok(())
    } else {
        Err(unavailable())
    }
}

#[tauri::command]
pub async fn read_terminal_clipboard(webview: Webview) -> CommandResult<String> {
    authorize(&webview)?;
    spawn_blocking_command(|| {
        arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.get_text())
            .map_err(|_| unavailable())
    })
    .await
}

#[tauri::command]
pub async fn write_terminal_clipboard(webview: Webview, text: String) -> CommandResult<()> {
    authorize(&webview)?;
    spawn_blocking_command(move || {
        arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.set_text(text))
            .map_err(|_| unavailable())
    })
    .await
}
