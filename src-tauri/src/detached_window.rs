use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::utils::config::WindowConfig;
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, State, Webview, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};
use uuid::Uuid;

use crate::commands::{CommandErrorVm, CommandResult};
use crate::desktop_lifecycle::DesktopLifecycleCoordinator;

mod file_mutations;
pub(crate) mod terminal;

const MAIN: &str = "main";
const RETURN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub(crate) const WORKSPACE_WINDOW_PREFIX: &str = "workspace-panel-";

#[derive(Clone, Serialize)]
pub struct Owner {
    key: String,
    label: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Transfer {
    key: String,
    title: String,
    data: Value,
}

struct Entry {
    owner: Owner,
    transfer: Transfer,
    ready: Option<tokio::sync::oneshot::Sender<()>>,
    pending_return: Option<PendingReturn>,
}

struct PendingReturn {
    id: String,
    claimed: bool,
    completion: tokio::sync::oneshot::Sender<CommandResult<()>>,
}

#[derive(Default)]
struct Registry {
    revision: u64,
    entries: HashMap<String, Entry>,
    close_id: Option<String>,
    file_renames: Vec<std::path::PathBuf>,
}

impl Registry {
    fn ownership(&self) -> Ownership {
        Ownership {
            revision: self.revision,
            owners: self
                .entries
                .values()
                .map(|entry| entry.owner.clone())
                .collect(),
        }
    }

    fn begin_close(&mut self, close_id: String) -> CommandResult<Ownership> {
        if self
            .close_id
            .as_ref()
            .is_some_and(|active| active != &close_id)
        {
            return Err(error());
        }
        self.close_id = Some(close_id);
        Ok(self.ownership())
    }

    fn end_close(&mut self, close_id: &str) -> Vec<String> {
        if self.close_id.as_deref() != Some(close_id) {
            return Vec::new();
        }
        self.close_id = None;
        self.entries.keys().cloned().collect()
    }

    fn reserve(
        &mut self,
        transfer: Transfer,
    ) -> (Owner, Option<tokio::sync::oneshot::Receiver<()>>) {
        if let Some(entry) = self
            .entries
            .values()
            .find(|entry| entry.owner.key == transfer.key)
        {
            return (entry.owner.clone(), None);
        }
        let owner = Owner {
            key: transfer.key.clone(),
            label: format!("{WORKSPACE_WINDOW_PREFIX}{}", Uuid::new_v4()),
        };
        let (send, receive) = tokio::sync::oneshot::channel();
        self.entries.insert(
            owner.label.clone(),
            Entry {
                owner: owner.clone(),
                transfer,
                ready: Some(send),
                pending_return: None,
            },
        );
        self.revision += 1;
        (owner, Some(receive))
    }

    fn remove(&mut self, label: &str) -> bool {
        if self.entries.remove(label).is_some() {
            self.revision += 1;
            return true;
        }
        false
    }

    fn pending_return(&mut self, key: &ReturnKey) -> CommandResult<&mut PendingReturn> {
        self.entries
            .get_mut(&key.label)
            .and_then(|entry| entry.pending_return.as_mut())
            .filter(|pending| pending.id == key.request_id)
            .ok_or_else(error)
    }

    fn claim_return(&mut self, key: &ReturnKey) -> CommandResult<()> {
        let pending = self.pending_return(key)?;
        if pending.claimed {
            return Err(error());
        }
        pending.claimed = true;
        Ok(())
    }

    fn take_return(&mut self, key: &ReturnKey) -> Option<PendingReturn> {
        self.pending_return(key).ok()?;
        self.entries.get_mut(&key.label)?.pending_return.take()
    }
}

#[derive(Clone, Default)]
pub struct WorkspaceWindows(Arc<Mutex<Registry>>);

#[cfg(target_os = "macos")]
pub(crate) fn has_workspace_windows(app: &AppHandle) -> bool {
    app.state::<WorkspaceWindows>()
        .0
        .lock()
        .map_or(true, |registry| !registry.entries.is_empty())
}

impl WorkspaceWindows {
    pub(crate) fn begin_close(&self, close_id: &str) -> CommandResult<Ownership> {
        self.0
            .lock()
            .map_err(|_| error())?
            .begin_close(close_id.to_owned())
    }

    pub(crate) fn has_claimed_return(&self, key: &ReturnKey) -> bool {
        self.with_claimed_return(key, || ()).is_some()
    }

    pub(crate) fn with_claimed_return<T>(
        &self,
        key: &ReturnKey,
        commit: impl FnOnce() -> T,
    ) -> Option<T> {
        let mut registry = self.0.lock().ok()?;
        if !registry.pending_return(key).ok()?.claimed {
            return None;
        }
        Some(commit())
    }

    pub(crate) fn owns_browser_panel(&self, label: &str) -> bool {
        self.0.lock().is_ok_and(|registry| {
            registry
                .entries
                .get(label)
                .is_some_and(|entry| entry.owner.key == "browser")
        })
    }
}

#[derive(Serialize)]
pub struct Ownership {
    revision: u64,
    owners: Vec<Owner>,
}

fn error() -> CommandErrorVm {
    CommandErrorVm::new("workspace-window.unavailable", serde_json::json!({}))
}

fn changed(app: &AppHandle, removed_label: Option<&str>) {
    // The global invalidation carries no file paths or browser session data.
    let _ = app.emit("workspace-windows-changed", removed_label);
}

fn remove(app: &AppHandle, label: &str) {
    if app
        .state::<WorkspaceWindows>()
        .0
        .lock()
        .is_ok_and(|mut registry| registry.remove(label))
    {
        changed(app, Some(label));
    }
}

pub(crate) fn trusted_workspace_caller(windows: &WorkspaceWindows, webview: &Webview) -> bool {
    windows
        .0
        .lock()
        .is_ok_and(|registry| trusted(&registry, webview))
}

fn trusted(registry: &Registry, webview: &Webview) -> bool {
    webview.label() == MAIN || registry.entries.contains_key(webview.label())
}

#[tauri::command]
pub fn workspace_window_owners(
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
) -> CommandResult<Ownership> {
    let registry = windows.0.lock().map_err(|_| error())?;
    if !trusted(&registry, &webview) {
        return Err(error());
    }
    Ok(registry.ownership())
}

#[tauri::command]
pub fn workspace_window_begin_close(
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    lifecycle: State<'_, DesktopLifecycleCoordinator>,
    close_id: String,
    exit_request_id: Option<String>,
) -> CommandResult<Ownership> {
    if webview.label() != MAIN {
        return Err(error());
    }
    match exit_request_id {
        Some(request_id) => {
            lifecycle.with_exit_save(&request_id, &close_id, || windows.begin_close(&close_id))
        }
        None => windows.begin_close(&close_id),
    }
}

#[tauri::command]
pub fn workspace_window_end_close(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    close_id: String,
) -> CommandResult<()> {
    if webview.label() != MAIN {
        return Err(error());
    }
    resume_workspace_input(&app, &windows, &close_id)
}

pub(crate) fn resume_workspace_input<R: tauri::Runtime>(
    app: &AppHandle<R>,
    windows: &WorkspaceWindows,
    close_id: &str,
) -> CommandResult<()> {
    let labels = windows.0.lock().map_err(|_| error())?.end_close(close_id);
    for label in labels {
        let _ = app.emit_to(
            EventTarget::webview(label),
            "workspace-window-resume",
            close_id,
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn resume_after_window_only_close(app: &AppHandle) {
    let windows = app.state::<WorkspaceWindows>();
    let close_id = windows
        .0
        .lock()
        .ok()
        .and_then(|registry| registry.close_id.clone());
    if let Some(close_id) = close_id {
        let _ = resume_workspace_input(app, &windows, &close_id);
    }
}

// A WebView2 browser process can only share a profile between matching environment options.
#[cfg(any(windows, test))]
fn inherit_workspace_webview_profile(
    panel: &mut WindowConfig,
    main: &WindowConfig,
) -> Option<std::path::PathBuf> {
    panel.additional_browser_args = main.additional_browser_args.clone();
    panel.browser_extensions_enabled = main.browser_extensions_enabled;
    panel.scroll_bar_style = main.scroll_bar_style.clone();
    panel.proxy_url = main.proxy_url.clone();
    panel.use_https_scheme = main.use_https_scheme;
    // Tauri resolves configured data directories relative to the originating window label.
    main.data_directory
        .as_ref()
        .map(|path| std::path::Path::new(&main.label).join(path))
}

fn build_workspace_window(
    app: &AppHandle,
    label: &str,
    title: String,
) -> tauri::Result<tauri::WebviewWindow> {
    let config = WindowConfig {
        label: label.to_owned(),
        title,
        url: WebviewUrl::App("index.html".into()),
        width: 960.0,
        height: 720.0,
        min_width: Some(400.0),
        min_height: Some(320.0),
        visible: false,
        drag_drop_enabled: false,
        ..WindowConfig::default()
    };
    #[cfg(windows)]
    let (config, profile) = {
        let mut panel = config;
        let profile = app
            .config()
            .app
            .windows
            .iter()
            .find(|window| window.label == MAIN)
            .and_then(|main| inherit_workspace_webview_profile(&mut panel, main));
        (panel, profile)
    };
    let builder = WebviewWindowBuilder::from_config(app, &config)?;
    #[cfg(windows)]
    let builder = match profile {
        Some(directory) => builder.data_directory(app.path().local_data_dir()?.join(directory)),
        None => builder,
    };
    builder.build()
}

#[tauri::command]
pub async fn workspace_window_open(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    transfer: Transfer,
) -> CommandResult<Ownership> {
    let (owner, create) = {
        let mut registry = windows.0.lock().map_err(|_| error())?;
        if registry.close_id.is_some() || !trusted(&registry, &webview) || transfer.key.is_empty() {
            return Err(error());
        }
        registry.check_file_window_open(&transfer)?;
        registry.reserve(transfer.clone())
    };
    let Some(ready) = create else {
        if let Some(window) = app.get_window(&owner.label) {
            let _ = window.set_focus();
        }
        return workspace_window_owners(webview, windows);
    };
    changed(&app, None);
    let window = match build_workspace_window(&app, &owner.label, transfer.title) {
        Ok(window) => window,
        Err(reason) => {
            tracing::warn!(label = %owner.label, %reason, "workspace window creation failed");
            remove(&app, &owner.label);
            return Err(error());
        }
    };
    let zoom = crate::browser::persisted_interface_zoom_percent(&app);
    let _ = window.set_zoom(f64::from(zoom) / 100.0);
    let label = owner.label.clone();
    let handle = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            crate::browser::browser_window_destroyed(handle.clone(), label.clone());
            remove(&handle, &label);
        }
    });
    let readiness = tokio::time::timeout(std::time::Duration::from_secs(30), ready).await;
    if !matches!(readiness, Ok(Ok(()))) {
        tracing::warn!(label = %owner.label, timed_out = readiness.is_err(), "workspace window closed or failed to acknowledge startup");
        let _ = window.destroy();
        remove(&app, &owner.label);
        return Err(error());
    }
    workspace_window_owners(webview, windows)
}

#[tauri::command]
pub fn workspace_window_load(
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
) -> CommandResult<Transfer> {
    let registry = windows.0.lock().map_err(|_| error())?;
    registry
        .entries
        .get(webview.label())
        .map(|entry| entry.transfer.clone())
        .ok_or_else(error)
}

#[tauri::command]
pub async fn workspace_window_ready(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
) -> CommandResult<()> {
    {
        let registry = windows.0.lock().map_err(|_| error())?;
        if registry.close_id.is_some() || !registry.entries.contains_key(webview.label()) {
            return Err(error());
        }
    }
    let window = app.get_window(webview.label()).ok_or_else(error)?;
    window.show().map_err(|_| error())?;
    window.set_focus().map_err(|_| error())?;
    let mut registry = windows.0.lock().map_err(|_| error())?;
    if let Some(ready) = registry
        .entries
        .get_mut(webview.label())
        .ok_or_else(error)?
        .ready
        .take()
    {
        let _ = ready.send(());
    }
    Ok(())
}

#[tauri::command]
pub async fn workspace_window_focus(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    key: String,
) -> CommandResult<()> {
    let label = {
        let registry = windows.0.lock().map_err(|_| error())?;
        if !trusted(&registry, &webview) {
            return Err(error());
        }
        registry
            .entries
            .values()
            .find(|entry| entry.owner.key == key)
            .ok_or_else(error)?
            .owner
            .label
            .clone()
    };
    let window = app.get_window(&label).ok_or_else(error)?;
    let _ = window.unminimize();
    window.set_focus().map_err(|_| error())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnKey {
    pub(crate) label: String,
    request_id: String,
}

#[derive(Clone, Serialize)]
struct ReturnRequest {
    #[serde(flatten)]
    key: ReturnKey,
    reveal: bool,
    data: Value,
}

#[tauri::command]
pub async fn workspace_window_return(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    request_id: String,
    reveal: bool,
    data: Value,
) -> CommandResult<()> {
    let key = ReturnKey {
        label: webview.label().to_owned(),
        request_id,
    };
    let (completion, mut receipt) = tokio::sync::oneshot::channel();
    {
        let mut registry = windows.0.lock().map_err(|_| error())?;
        if registry.close_id.is_some() {
            return Err(error());
        }
        let entry = registry.entries.get_mut(&key.label).ok_or_else(error)?;
        if entry.pending_return.is_some() {
            return Err(error());
        }
        entry.pending_return = Some(PendingReturn {
            id: key.request_id.clone(),
            claimed: false,
            completion,
        });
    }
    let request = ReturnRequest {
        key: key.clone(),
        reveal,
        data,
    };
    if app
        .emit_to(
            EventTarget::webview(MAIN),
            "workspace-window-return",
            request,
        )
        .is_err()
    {
        windows.0.lock().map_err(|_| error())?.take_return(&key);
        return Err(error());
    }
    if let Ok(result) = tokio::time::timeout(RETURN_TIMEOUT, &mut receipt).await {
        return result.map_err(|_| error())?;
    }
    let expired = windows
        .0
        .lock()
        .map_err(|_| error())?
        .take_return(&key)
        .is_some();
    if !expired {
        // A terminal acknowledgment has already won the registry lock.
        return receipt.await.map_err(|_| error())?;
    }
    let _ = app.emit_to(
        EventTarget::webview(MAIN),
        "workspace-window-return-cancelled",
        &key,
    );
    Err(error())
}

#[tauri::command]
pub fn workspace_window_claim_return(
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    label: String,
    request_id: String,
) -> CommandResult<()> {
    if webview.label() != MAIN {
        return Err(error());
    }
    windows
        .0
        .lock()
        .map_err(|_| error())?
        .claim_return(&ReturnKey { label, request_id })
}

#[tauri::command]
pub async fn workspace_window_ack_return(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    label: String,
    request_id: String,
    accepted: bool,
    failure_code: Option<String>,
    reveal: bool,
) -> CommandResult<()> {
    if webview.label() != MAIN {
        return Err(error());
    }
    let key = ReturnKey { label, request_id };
    let pending = {
        let mut registry = windows.0.lock().map_err(|_| error())?;
        if !registry.pending_return(&key)?.claimed {
            return Err(error());
        }
        registry.take_return(&key).ok_or_else(error)?
    };
    if !accepted {
        let failure = failure_code
            .map(|code| CommandErrorVm::new(code, serde_json::json!({})))
            .unwrap_or_else(error);
        let _ = pending.completion.send(Err(failure));
        return Ok(());
    }
    if !app
        .get_window(&key.label)
        .is_some_and(|window| window.destroy().is_ok())
    {
        let _ = pending.completion.send(Err(error()));
        return Err(error());
    }
    remove(&app, &key.label);
    let _ = pending.completion.send(Ok(()));
    if reveal {
        if let Some(main) = app.get_window(MAIN) {
            let _ = main.show();
            let _ = main.unminimize();
            let _ = main.set_focus();
        }
    }
    Ok(())
}

#[tauri::command]
pub fn workspace_window_open_resource(
    app: AppHandle,
    webview: Webview,
    windows: State<'_, WorkspaceWindows>,
    data: Value,
) -> CommandResult<()> {
    if !windows
        .0
        .lock()
        .map_err(|_| error())?
        .entries
        .contains_key(webview.label())
    {
        return Err(error());
    }
    app.emit_to(
        EventTarget::webview(MAIN),
        "workspace-window-open-resource",
        data,
    )
    .map_err(|_| error())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer(key: &str) -> Transfer {
        Transfer {
            key: key.into(),
            title: "file".into(),
            data: Value::Null,
        }
    }

    #[test]
    fn trusted_panel_inherits_exact_webview2_options_and_main_profile_location() {
        use tauri::utils::config::ScrollBarStyle;
        let main = WindowConfig {
            label: MAIN.into(),
            additional_browser_args: Some(
                "--js-flags=--expose-gc --remote-debugging-port=54321".into(),
            ),
            browser_extensions_enabled: true,
            scroll_bar_style: ScrollBarStyle::FluentOverlay,
            proxy_url: Some("http://localhost:8080".parse().unwrap()),
            use_https_scheme: true,
            data_directory: Some("shared-profile".into()),
            ..WindowConfig::default()
        };
        let mut panel = WindowConfig {
            label: "workspace-panel-fresh".into(),
            ..WindowConfig::default()
        };
        let profile = inherit_workspace_webview_profile(&mut panel, &main);
        assert_eq!(
            profile,
            Some(std::path::Path::new(MAIN).join("shared-profile"))
        );
        assert_eq!(panel.additional_browser_args, main.additional_browser_args);
        assert!(panel.browser_extensions_enabled && panel.use_https_scheme);
        assert_eq!(panel.scroll_bar_style, main.scroll_bar_style);
        assert_eq!(panel.proxy_url, main.proxy_url);
        assert_eq!(panel.label, "workspace-panel-fresh");

        assert!(inherit_workspace_webview_profile(&mut panel, &WindowConfig::default()).is_none());
        assert!(panel.additional_browser_args.is_none());
    }

    #[test]
    fn reserves_once_and_rejects_stale_cleanup_after_reopening() {
        let mut registry = Registry::default();
        let (first, created) = registry.reserve(transfer("scope:a"));
        assert!(created.is_some());
        let (duplicate, created) = registry.reserve(transfer("scope:a"));
        assert!(created.is_none());
        assert_eq!(first.label, duplicate.label);
        assert!(registry.reserve(transfer("scope:b")).1.is_some());
        assert!(registry.remove(&first.label));
        let (new_owner, created) = registry.reserve(transfer("scope:a"));
        assert!(created.is_some());
        assert_ne!(first.label, new_owner.label);
        assert!(!registry.remove(&first.label));
        assert_eq!(registry.revision, 4);
    }

    #[test]
    fn claim_keeps_return_waiting_for_terminal_acknowledgment() {
        let mut registry = Registry::default();
        let (owner, _) = registry.reserve(transfer("browser"));
        let key = ReturnKey {
            label: owner.label,
            request_id: "first".into(),
        };
        let (completion, mut receipt) = tokio::sync::oneshot::channel();
        registry.entries.get_mut(&key.label).unwrap().pending_return = Some(PendingReturn {
            id: key.request_id.clone(),
            claimed: false,
            completion,
        });

        registry.claim_return(&key).unwrap();
        assert!(matches!(
            receipt.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(registry.claim_return(&key).is_err());
        // Deadline expiration removes only this request and makes a late acknowledgement stale.
        assert!(registry.take_return(&key).is_some());
        assert!(registry.pending_return(&key).is_err());
        assert!(registry.entries.contains_key(&key.label));
        assert!(matches!(
            receipt.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
    }

    #[test]
    fn close_retries_share_ownership_and_only_current_session_can_resume() {
        let mut registry = Registry::default();
        let (owner, _) = registry.reserve(transfer("file"));
        for _ in 0..2 {
            let owners = registry.begin_close("active".into()).unwrap();
            assert_eq!(owners.owners[0].label, owner.label);
        }
        assert!(registry.begin_close("another".into()).is_err());
        assert!(registry.end_close("another").is_empty());
        assert_eq!(registry.close_id.as_deref(), Some("active"));
        assert_eq!(registry.end_close("active"), [owner.label]);
        assert!(registry.close_id.is_none());
    }
}
