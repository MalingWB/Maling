//! Pop-out "detached" windows for terminal sessions and the connections page.
//!
//! A detached window is a real OS window (Tauri v2 `WebviewWindow`) that loads the
//! same frontend entry with a query param telling `main.tsx` to render only that
//! resource (no full shell). Backend session state is a global singleton and
//! terminal events broadcast to all windows, so a detached window drives the SAME
//! session/manager as the main window for free — this module only creates and
//! tears down the window, and lets it route to the right isolated UI.
//!
//! Closing or docking a window releases only its view. Explicit session
//! termination is handled by the terminal command. Detached windows are
//! lifecycle children of the main window: they are enumerated + closed on app
//! exit, and they never participate in the main window exit/close handshake.

use std::collections::HashSet;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tracing::debug;

use crate::commands::{CommandErrorVm, CommandResult};

/// Prefix for every detached window label so we can enumerate them on exit and
/// distinguish them from the main window.
pub const DETACHED_LABEL_PREFIX: &str = "detached-";

/// Frontend event emitted when a detached window is closed by its OS chrome. The
/// main window listens so it can refresh its session list (tab reappears / is
/// removed consistently).
pub const DETACHED_WINDOW_CLOSED_EVENT: &str = "gold-band://detached-window-closed";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DetachedWindowKind {
    /// A single terminal session, keyed by `session_id`.
    Terminal,
    /// The connections management page (a whole page, not a session).
    Connections,
}

impl DetachedWindowKind {
    fn label(&self, session_id: Option<&str>) -> String {
        match self {
            Self::Connections => format!("{DETACHED_LABEL_PREFIX}connections"),
            Self::Terminal => format!(
                "{DETACHED_LABEL_PREFIX}terminal-{}",
                session_id.unwrap_or("unknown")
            ),
        }
    }
}

fn detached_url(kind: DetachedWindowKind, session_id: Option<&str>) -> String {
    match kind {
        DetachedWindowKind::Terminal => format!(
            "index.html?window=terminal&session={}",
            session_id.unwrap_or("")
        ),
        DetachedWindowKind::Connections => "index.html?window=connections".to_string(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetachedWindowVm {
    pub label: String,
}

#[derive(Debug, Default, Clone)]
pub struct DetachedWindowRegistry {
    shared: std::sync::Arc<Mutex<HashSet<String>>>,
}

impl DetachedWindowRegistry {
    pub(crate) fn contains(&self, label: &str) -> bool {
        self.shared.lock().is_ok_and(|set| set.contains(label))
    }

    fn insert(&self, label: &str) {
        if let Ok(mut set) = self.shared.lock() {
            set.insert(label.to_string());
        }
    }

    /// Only the first removal publishes a window-closed notification.
    fn remove(&self, label: &str) -> bool {
        self.shared
            .lock()
            .map(|mut set| set.remove(label))
            .unwrap_or(false)
    }

    pub fn open_labels(&self) -> Vec<String> {
        self.shared
            .lock()
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }
}

fn command_error(code: &str, message: impl std::fmt::Display) -> CommandErrorVm {
    CommandErrorVm::new(code, serde_json::json!({ "message": message.to_string() }))
}

/// Opens a detached window for a terminal session or the connections page.
/// `session_id` is used by the terminal kind; ignored for connections.
///
/// T07: this must stay an `async` command. Tauri 2.x runs sync commands on the
/// main thread on Windows, and creating a `WebviewWindow` from a sync command
/// there deadlocks the main window (locked tauri 2.11.2 contract). The async
/// form runs on the async runtime instead, so the main window keeps
/// responding while the pop-out is built.
#[tauri::command]
pub async fn open_detached_window(
    app: AppHandle,
    registry: tauri::State<'_, DetachedWindowRegistry>,
    kind: DetachedWindowKind,
    session_id: Option<String>,
) -> CommandResult<DetachedWindowVm> {
    open_detached_window_inner(app, registry.inner(), kind, session_id)
}

fn open_detached_window_inner(
    app: AppHandle,
    registry: &DetachedWindowRegistry,
    kind: DetachedWindowKind,
    session_id: Option<String>,
) -> CommandResult<DetachedWindowVm> {
    let label = kind.label(session_id.as_deref());

    // Already open: bring it to front instead of stacking a duplicate.
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(DetachedWindowVm { label });
    }

    let url = detached_url(kind, session_id.as_deref());
    debug!(label = %label, %url, "opening detached window");

    let window = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(url.into()))
        .title("Gold Band")
        .inner_size(900.0, 640.0)
        .min_inner_size(480.0, 320.0)
        .build()
        .map_err(|error| command_error("window.create-failed", error))?;

    registry.insert(&label);

    let close_app = app.clone();
    let close_label = label.clone();
    let close_registry = registry.clone();
    window.on_window_event(move |event| {
        // CloseRequested can be cancelled. Publish only after removal so a
        // synchronous refresh cannot hide the returned session again.
        if matches!(event, tauri::WindowEvent::Destroyed) && close_registry.remove(&close_label) {
            let _ = close_app.emit_to(
                "main",
                DETACHED_WINDOW_CLOSED_EVENT,
                DetachedWindowVm {
                    label: close_label.clone(),
                },
            );
        }
    });

    Ok(DetachedWindowVm { label })
}

/// Native close and explicit return share the same destruction callback.
#[tauri::command]
pub fn close_detached_window(
    app: AppHandle,
    registry: tauri::State<'_, DetachedWindowRegistry>,
    label: String,
) -> CommandResult<()> {
    if registry.contains(&label)
        && let Some(window) = app.get_webview_window(&label)
    {
        window
            .close()
            .map_err(|error| command_error("window.close-failed", error))?;
    }
    Ok(())
}

/// Lists currently-open detached windows.
#[tauri::command]
pub fn list_detached_windows(
    registry: tauri::State<'_, DetachedWindowRegistry>,
) -> CommandResult<Vec<DetachedWindowVm>> {
    Ok(registry
        .open_labels()
        .into_iter()
        .map(|label| DetachedWindowVm { label })
        .collect())
}

/// Closes every detached window. Called during app cleanup so no detached OS
/// window outlives the main one. Enumerates by label prefix rather than trusting
/// the registry, so it is robust even if a registry entry was missed.
pub fn close_all_detached(app: &AppHandle) {
    for label in app
        .webview_windows()
        .keys()
        .filter(|label| label.starts_with(DETACHED_LABEL_PREFIX))
        .cloned()
        .collect::<Vec<_>>()
    {
        debug!(label = %label, "closing detached window on app cleanup");
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_label_embeds_session_id_and_prefix() {
        assert_eq!(
            DetachedWindowKind::Terminal.label(Some("sess-abc")),
            "detached-terminal-sess-abc"
        );
        assert_eq!(
            DetachedWindowKind::Connections.label(None),
            "detached-connections"
        );
    }

    #[test]
    fn detached_url_carries_query_for_window_routing() {
        assert_eq!(
            detached_url(DetachedWindowKind::Terminal, Some("sess-abc")),
            "index.html?window=terminal&session=sess-abc"
        );
        assert_eq!(
            detached_url(DetachedWindowKind::Connections, None),
            "index.html?window=connections"
        );
    }

    #[test]
    fn registry_tracks_and_removes_labels() {
        let registry = DetachedWindowRegistry::default();
        registry.insert("detached-terminal-a");
        registry.insert("detached-connections");
        assert_eq!(registry.open_labels().len(), 2);
        assert!(registry.contains("detached-terminal-a"));
        assert!(!registry.contains("detached-terminal-unregistered"));
        let window = registry.clone();
        assert!(window.remove("detached-terminal-a"));
        assert!(!window.remove("detached-terminal-a"));
        assert!(!registry.contains("detached-terminal-a"));
        assert_eq!(
            registry.open_labels(),
            vec!["detached-connections".to_string()]
        );
    }
}
