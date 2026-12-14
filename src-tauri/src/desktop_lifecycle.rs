use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, Runtime, Webview, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tokio::{sync::oneshot, time::Instant};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::commands::{CommandErrorVm, CommandResult, prepare_app_exit_inner};
use crate::detached_window::{WorkspaceWindows, resume_workspace_input};
use crate::state::DesktopState;

pub const APP_EXIT_REQUESTED_EVENT: &str = "gold-band://app-exit-requested";
const APP_EXIT_CANCELLED_EVENT: &str = "gold-band://app-exit-cancelled";
pub const APP_EXIT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(15);
const APP_EXIT_SAVE_TIMEOUT: Duration = Duration::from_secs(15);
const MAIN_WINDOW_LABEL: &str = "main";
const WINDOW_FOCUS_TIMEOUT: Duration = Duration::from_secs(15);
const WINDOW_FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DesktopLifecycleState {
    Running,
    #[allow(dead_code)]
    ClosingMainWindow,
    AwaitingFrontend,
    AwaitingDecision,
    Cleaning,
    ReadyToExit,
}

#[derive(Debug)]
struct LifecycleInner {
    state: DesktopLifecycleState,
    pending_exit: Option<PendingExit>,
    completion_action: ExitCompletionAction,
}

#[derive(Debug)]
struct PendingExit {
    request_id: String,
    close_id: Option<String>,
    save_deadline: Option<SaveDeadline>,
}

#[derive(Debug)]
struct SaveDeadline {
    at: Instant,
    _cancel_on_drop: oneshot::Sender<()>,
}

struct SaveTimeout {
    at: Instant,
    cancelled: oneshot::Receiver<()>,
}

impl PendingExit {
    fn start_save_timeout(&mut self) -> SaveTimeout {
        let (cancel_on_drop, cancelled) = oneshot::channel();
        let at = Instant::now() + APP_EXIT_SAVE_TIMEOUT;
        self.save_deadline = Some(SaveDeadline {
            at,
            _cancel_on_drop: cancel_on_drop,
        });
        SaveTimeout { at, cancelled }
    }

    fn may_advance(&self) -> bool {
        self.save_deadline
            .as_ref()
            .is_none_or(|deadline| Instant::now() < deadline.at)
    }
}

impl Default for LifecycleInner {
    fn default() -> Self {
        Self {
            state: DesktopLifecycleState::Running,
            pending_exit: None,
            completion_action: ExitCompletionAction::Exit,
        }
    }
}

#[derive(Debug, Default)]
pub struct DesktopLifecycleCoordinator {
    inner: Mutex<LifecycleInner>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppExitRequestPayload {
    pub request_id: String,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AppExitDecision {
    Proceed,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MainWindowCloseOutcome {
    #[cfg(target_os = "macos")]
    WindowClosed,
    #[cfg(not(target_os = "macos"))]
    AppExiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitCompletionAction {
    Exit,
    Restart,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveAppExitInput {
    pub request_id: String,
    pub decision: AppExitDecision,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum AppExitPreparationPhase {
    Saving,
    AwaitingDecision,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAppExitPreparationInput {
    request_id: String,
    close_id: String,
    phase: AppExitPreparationPhase,
}

enum ExitPreparationAction {
    Saving(Option<SaveTimeout>),
    RevealDecision,
}

#[derive(Debug)]
struct CancelledExit {
    request_id: String,
    close_id: Option<String>,
}

#[derive(Debug)]
enum ResolvedAppExit {
    Proceed,
    Cancel(CancelledExit),
}

enum ExitRequestedAction {
    Prevent,
    RequestFrontend(AppExitRequestPayload, SaveTimeout),
    Cleanup,
    Allow,
}

impl DesktopLifecycleCoordinator {
    #[cfg(test)]
    fn state(&self) -> DesktopLifecycleState {
        self.inner
            .lock()
            .map(|inner| inner.state)
            .unwrap_or(DesktopLifecycleState::Cleaning)
    }

    #[cfg(any(target_os = "macos", test))]
    fn begin_main_window_close(&self) -> CommandResult<()> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lifecycle_error("state-poisoned"))?;
        if inner.state != DesktopLifecycleState::Running {
            return Err(lifecycle_error("close-not-allowed"));
        }
        inner.state = DesktopLifecycleState::ClosingMainWindow;
        Ok(())
    }

    #[cfg(any(target_os = "macos", test))]
    fn cancel_main_window_close(&self) {
        if let Ok(mut inner) = self.inner.lock()
            && inner.state == DesktopLifecycleState::ClosingMainWindow
        {
            inner.state = DesktopLifecycleState::Running;
        }
    }

    #[cfg(any(not(target_os = "macos"), test))]
    fn begin_cleanup(&self, completion_action: ExitCompletionAction) -> CommandResult<bool> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lifecycle_error("state-poisoned"))?;
        match inner.state {
            DesktopLifecycleState::Running => {}
            DesktopLifecycleState::Cleaning | DesktopLifecycleState::ReadyToExit => {
                return Ok(false);
            }
            DesktopLifecycleState::ClosingMainWindow
            | DesktopLifecycleState::AwaitingFrontend
            | DesktopLifecycleState::AwaitingDecision => {
                return Err(lifecycle_error("close-not-allowed"));
            }
        }
        inner.state = DesktopLifecycleState::Cleaning;
        inner.completion_action = completion_action;
        Ok(true)
    }

    fn on_exit_requested(
        &self,
        has_window: bool,
        completion_action: ExitCompletionAction,
    ) -> ExitRequestedAction {
        let Ok(mut inner) = self.inner.lock() else {
            return ExitRequestedAction::Prevent;
        };
        match inner.state {
            DesktopLifecycleState::ReadyToExit => ExitRequestedAction::Allow,
            DesktopLifecycleState::ClosingMainWindow => {
                inner.state = DesktopLifecycleState::Running;
                ExitRequestedAction::Prevent
            }
            DesktopLifecycleState::AwaitingFrontend
            | DesktopLifecycleState::AwaitingDecision
            | DesktopLifecycleState::Cleaning => ExitRequestedAction::Prevent,
            DesktopLifecycleState::Running if has_window => {
                let request_id = Uuid::new_v4().to_string();
                let mut pending = PendingExit {
                    request_id: request_id.clone(),
                    close_id: None,
                    save_deadline: None,
                };
                let timeout = pending.start_save_timeout();
                inner.state = DesktopLifecycleState::AwaitingFrontend;
                inner.pending_exit = Some(pending);
                inner.completion_action = completion_action;
                ExitRequestedAction::RequestFrontend(AppExitRequestPayload { request_id }, timeout)
            }
            DesktopLifecycleState::Running => {
                inner.state = DesktopLifecycleState::Cleaning;
                inner.completion_action = completion_action;
                ExitRequestedAction::Cleanup
            }
        }
    }

    fn update_exit_preparation(
        &self,
        input: &UpdateAppExitPreparationInput,
    ) -> CommandResult<ExitPreparationAction> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lifecycle_error("state-poisoned"))?;
        let request = inner
            .pending_exit
            .as_mut()
            .filter(|request| request.request_id == input.request_id && request.may_advance())
            .ok_or_else(|| lifecycle_error("exit-request-stale"))?;
        if request
            .close_id
            .as_ref()
            .is_some_and(|id| id != &input.close_id)
        {
            return Err(lifecycle_error("exit-request-stale"));
        }
        request
            .close_id
            .get_or_insert_with(|| input.close_id.clone());
        match input.phase {
            AppExitPreparationPhase::Saving => {
                let timeout = request
                    .save_deadline
                    .is_none()
                    .then(|| request.start_save_timeout());
                inner.state = DesktopLifecycleState::AwaitingFrontend;
                Ok(ExitPreparationAction::Saving(timeout))
            }
            AppExitPreparationPhase::AwaitingDecision => {
                request.save_deadline = None;
                inner.state = DesktopLifecycleState::AwaitingDecision;
                Ok(ExitPreparationAction::RevealDecision)
            }
        }
    }

    pub(crate) fn with_exit_save<T>(
        &self,
        request_id: &str,
        close_id: &str,
        acquire: impl FnOnce() -> CommandResult<T>,
    ) -> CommandResult<T> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| lifecycle_error("state-poisoned"))?;
        if !inner.pending_exit.as_ref().is_some_and(|request| {
            request.request_id == request_id
                && request.close_id.as_deref() == Some(close_id)
                && request.save_deadline.is_some()
                && request.may_advance()
        }) {
            return Err(lifecycle_error("exit-request-stale"));
        }
        // Acquire the workspace barrier before allowing this exit request to be cancelled.
        acquire()
    }

    fn resolve_exit(&self, input: &ResolveAppExitInput) -> CommandResult<ResolvedAppExit> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lifecycle_error("state-poisoned"))?;
        let request = inner
            .pending_exit
            .as_ref()
            .filter(|request| request.request_id == input.request_id)
            .ok_or_else(|| lifecycle_error("exit-request-stale"))?;
        if input.decision == AppExitDecision::Proceed
            && (request.close_id.is_none() || !request.may_advance())
        {
            return Err(lifecycle_error("exit-request-stale"));
        }
        let request = inner
            .pending_exit
            .take()
            .expect("matched current exit request");
        match input.decision {
            AppExitDecision::Proceed => {
                inner.state = DesktopLifecycleState::Cleaning;
                Ok(ResolvedAppExit::Proceed)
            }
            AppExitDecision::Cancel => Ok(ResolvedAppExit::Cancel(inner.cancel_exit(request))),
        }
    }

    fn cancel_exit_if(
        &self,
        predicate: impl FnOnce(&PendingExit) -> bool,
    ) -> Option<CancelledExit> {
        let mut inner = self.inner.lock().ok()?;
        if !predicate(inner.pending_exit.as_ref()?) {
            return None;
        }
        let request = inner.pending_exit.take()?;
        Some(inner.cancel_exit(request))
    }

    fn expire_save(&self, request_id: &str, deadline: Instant) -> Option<CancelledExit> {
        self.cancel_exit_if(|request| {
            request.request_id == request_id
                && request
                    .save_deadline
                    .as_ref()
                    .is_some_and(|active| active.at == deadline)
                && Instant::now() >= deadline
        })
    }

    fn mark_ready_to_exit(&self) -> ExitCompletionAction {
        if let Ok(mut inner) = self.inner.lock() {
            inner.state = DesktopLifecycleState::ReadyToExit;
            return inner.completion_action;
        }
        ExitCompletionAction::Exit
    }

    #[cfg(target_os = "macos")]
    fn reset_after_reopen(&self) {
        if let Ok(mut inner) = self.inner.lock()
            && inner.state == DesktopLifecycleState::ClosingMainWindow
        {
            inner.state = DesktopLifecycleState::Running;
        }
    }
}

impl LifecycleInner {
    fn cancel_exit(&mut self, request: PendingExit) -> CancelledExit {
        self.state = DesktopLifecycleState::Running;
        self.completion_action = ExitCompletionAction::Exit;
        CancelledExit {
            request_id: request.request_id,
            close_id: request.close_id,
        }
    }
}

fn lifecycle_error(suffix: &str) -> CommandErrorVm {
    CommandErrorVm::new(format!("desktop-lifecycle.{suffix}"), serde_json::json!({}))
}

#[tauri::command]
pub fn complete_main_window_close(
    app_handle: AppHandle,
    lifecycle: tauri::State<'_, DesktopLifecycleCoordinator>,
) -> CommandResult<MainWindowCloseOutcome> {
    #[cfg(target_os = "macos")]
    {
        lifecycle.begin_main_window_close()?;
        let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) else {
            lifecycle.cancel_main_window_close();
            return Err(lifecycle_error("main-window-missing"));
        };
        // A detached panel still needs the main host for return and application quit.
        if crate::detached_window::has_workspace_windows(&app_handle) {
            lifecycle.cancel_main_window_close();
            window
                .hide()
                .map_err(|_| lifecycle_error("main-window-close-failed"))?;
            return Ok(MainWindowCloseOutcome::WindowClosed);
        }
        if let Err(error) = window.destroy() {
            lifecycle.cancel_main_window_close();
            return Err(CommandErrorVm::new(
                "desktop-lifecycle.main-window-close-failed",
                serde_json::json!({ "reason": error.to_string() }),
            ));
        }
        // The destroyed WebView can no longer end its close transaction.
        crate::detached_window::resume_after_window_only_close(&app_handle);
        Ok(MainWindowCloseOutcome::WindowClosed)
    }
    #[cfg(not(target_os = "macos"))]
    {
        if lifecycle.begin_cleanup(ExitCompletionAction::Exit)? {
            spawn_cleanup(app_handle);
        }
        Ok(MainWindowCloseOutcome::AppExiting)
    }
}

#[tauri::command]
pub async fn update_app_exit_preparation(
    app_handle: AppHandle,
    webview: Webview,
    input: UpdateAppExitPreparationInput,
) -> CommandResult<()> {
    if webview.label() != MAIN_WINDOW_LABEL {
        return Err(lifecycle_error("exit-request-stale"));
    }
    if input.phase == AppExitPreparationPhase::AwaitingDecision {
        let (complete, revealed) = oneshot::channel();
        let handle = app_handle.clone();
        app_handle
            .run_on_main_thread(move || {
                let _ = complete.send(apply_exit_preparation(&handle, input));
            })
            .map_err(|_| lifecycle_error("exit-decision-window-unavailable"))?;
        return revealed
            .await
            .map_err(|_| lifecycle_error("exit-decision-window-unavailable"))?;
    }
    apply_exit_preparation(&app_handle, input)
}

fn apply_exit_preparation(
    app_handle: &AppHandle,
    input: UpdateAppExitPreparationInput,
) -> CommandResult<()> {
    let lifecycle = app_handle.state::<DesktopLifecycleCoordinator>();
    match lifecycle.update_exit_preparation(&input)? {
        ExitPreparationAction::Saving(timeout) => {
            if let Some(timeout) = timeout {
                spawn_save_timeout(app_handle, input.request_id, timeout);
            }
        }
        ExitPreparationAction::RevealDecision => {
            let result = app_handle
                .get_webview_window(MAIN_WINDOW_LABEL)
                .ok_or_else(|| lifecycle_error("main-window-missing"))
                .and_then(|window| {
                    reveal_main_window(&window).map_err(|error| {
                        warn!(%error, "failed to reveal the exit decision window");
                        lifecycle_error("exit-decision-window-unavailable")
                    })
                });
            if result.is_err()
                && let Some(cancelled) = lifecycle.cancel_exit_if(|request| {
                    request.request_id == input.request_id && request.save_deadline.is_none()
                })
            {
                publish_cancelled_exit(app_handle, cancelled);
            }
            result?;
        }
    }
    Ok(())
}

#[tauri::command]
pub fn resolve_app_exit(
    app_handle: AppHandle,
    webview: Webview,
    lifecycle: tauri::State<'_, DesktopLifecycleCoordinator>,
    input: ResolveAppExitInput,
) -> CommandResult<()> {
    if webview.label() != MAIN_WINDOW_LABEL {
        return Err(lifecycle_error("exit-request-stale"));
    }
    match lifecycle.resolve_exit(&input)? {
        ResolvedAppExit::Proceed => spawn_cleanup(app_handle),
        ResolvedAppExit::Cancel(cancelled) => publish_cancelled_exit(&app_handle, cancelled),
    }
    Ok(())
}

fn reveal_main_window<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<()> {
    let show = window.show();
    let restore = window.unminimize();
    let focus = window.set_focus();
    show.and(restore).and(focus)
}

pub fn ensure_main_window<R: Runtime>(
    app_handle: &AppHandle<R>,
) -> anyhow::Result<WebviewWindow<R>> {
    if let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
        crate::window_chrome::ensure_undecorated_edge_resize(&window);
        crate::window_chrome::sync_win10_compositor_shadow(&window);
        let _ = reveal_main_window(&window);
        return Ok(window);
    }

    let config = app_handle
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("main window config is missing"))?;
    let window = WebviewWindowBuilder::from_config(app_handle, &config)?.build()?;
    crate::window_chrome::ensure_undecorated_edge_resize(&window);
    crate::window_chrome::install_win10_compositor_shadow(&window);
    focus_window_after_bootstrap(app_handle.clone());
    Ok(window)
}

pub fn request_app_restart(app_handle: &AppHandle) -> CommandResult<()> {
    let lifecycle = app_handle.state::<DesktopLifecycleCoordinator>();
    match lifecycle.on_exit_requested(
        app_handle.get_webview_window(MAIN_WINDOW_LABEL).is_some(),
        ExitCompletionAction::Restart,
    ) {
        ExitRequestedAction::RequestFrontend(payload, timeout) => {
            emit_frontend_exit_request(app_handle, &lifecycle, payload, timeout)
        }
        ExitRequestedAction::Cleanup => {
            spawn_cleanup(app_handle.clone());
            Ok(())
        }
        ExitRequestedAction::Prevent => Err(lifecycle_error("exit-already-in-progress")),
        ExitRequestedAction::Allow => {
            app_handle.request_restart();
            Ok(())
        }
    }
}

fn focus_window_after_bootstrap<R: Runtime>(app_handle: AppHandle<R>) {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + WINDOW_FOCUS_TIMEOUT;
        while std::time::Instant::now() < deadline {
            let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) else {
                return;
            };
            if window.is_visible().unwrap_or(false) {
                let _ = window.unminimize();
                let _ = window.set_focus();
                return;
            }
            std::thread::sleep(WINDOW_FOCUS_POLL_INTERVAL);
        }
    });
}

pub fn handle_run_event(app_handle: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::Focused(true),
            ..
        } if label == "main" => {
            app_handle
                .state::<crate::multica::loop_::WorkspaceSync>()
                .request();
        }
        RunEvent::ExitRequested { api, .. } => {
            let lifecycle = app_handle.state::<DesktopLifecycleCoordinator>();
            let action = lifecycle.on_exit_requested(
                app_handle.get_webview_window(MAIN_WINDOW_LABEL).is_some(),
                ExitCompletionAction::Exit,
            );
            match action {
                ExitRequestedAction::Allow => {}
                ExitRequestedAction::Prevent => api.prevent_exit(),
                ExitRequestedAction::Cleanup => {
                    api.prevent_exit();
                    spawn_cleanup(app_handle.clone());
                }
                ExitRequestedAction::RequestFrontend(payload, timeout) => {
                    api.prevent_exit();
                    let _ = emit_frontend_exit_request(app_handle, &lifecycle, payload, timeout);
                }
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } if label == MAIN_WINDOW_LABEL => {
            let lifecycle = app_handle.state::<DesktopLifecycleCoordinator>();
            if let Some(cancelled) = lifecycle.cancel_exit_if(|_| true) {
                publish_cancelled_exit(app_handle, cancelled);
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => {
            app_handle
                .state::<DesktopLifecycleCoordinator>()
                .reset_after_reopen();
            if let Err(error) = ensure_main_window(app_handle) {
                warn!(?error, "failed to reopen main window from macOS Dock");
            }
        }
        RunEvent::Resumed => {
            if let Ok(coordinator) = app_handle.state::<DesktopState>().scheduler_coordinator() {
                let _ = coordinator.send(crate::scheduled_runtime::SchedulerCommand::Reconcile {
                    reason: gold_band::scheduler::coordinator::ReconcileReason::SystemResume,
                });
            }
        }
        _ => {}
    }
}

fn emit_frontend_exit_request(
    app_handle: &AppHandle,
    lifecycle: &DesktopLifecycleCoordinator,
    payload: AppExitRequestPayload,
    timeout: SaveTimeout,
) -> CommandResult<()> {
    if let Err(error) = app_handle.emit_to(MAIN_WINDOW_LABEL, APP_EXIT_REQUESTED_EVENT, &payload) {
        warn!(?error, "failed to request frontend application exit");
        if let Some(cancelled) =
            lifecycle.cancel_exit_if(|request| request.request_id == payload.request_id)
        {
            publish_cancelled_exit(app_handle, cancelled);
        }
        return Err(lifecycle_error("frontend-request-failed"));
    }
    spawn_save_timeout(app_handle, payload.request_id, timeout);
    Ok(())
}

fn spawn_save_timeout(app_handle: &AppHandle, request_id: String, timeout: SaveTimeout) {
    let handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            _ = timeout.cancelled => {}
            _ = tokio::time::sleep_until(timeout.at) => {
                let lifecycle = handle.state::<DesktopLifecycleCoordinator>();
                if let Some(cancelled) = lifecycle.expire_save(&request_id, timeout.at) {
                    warn!(request_id, "application exit cancelled after save preparation timeout");
                    publish_cancelled_exit(&handle, cancelled);
                }
            }
        }
    });
}

fn publish_cancelled_exit<R: Runtime>(app_handle: &AppHandle<R>, cancelled: CancelledExit) {
    if let Some(close_id) = cancelled.close_id {
        let windows = app_handle.state::<WorkspaceWindows>();
        if let Err(error) = resume_workspace_input(app_handle, &windows, &close_id) {
            warn!(code = %error.code, "failed to release workspace input after cancelling exit");
        }
    }
    let payload = AppExitRequestPayload {
        request_id: cancelled.request_id,
    };
    if let Err(error) = app_handle.emit_to(MAIN_WINDOW_LABEL, APP_EXIT_CANCELLED_EVENT, payload) {
        debug!(%error, "could not notify the main window of exit cancellation");
    }
}

fn spawn_cleanup(app_handle: AppHandle) {
    app_handle
        .state::<crate::onboarding::SetupController>()
        .cancel_all();
    tauri::async_runtime::spawn(async move {
        // Detached windows are lifecycle children; close them before the app's
        // own cleanup so no OS window outlives the main one.
        crate::detached_window::terminal::close_all_detached(&app_handle);
        let cleanup =
            prepare_app_exit_inner(&app_handle, app_handle.state::<DesktopState>().inner());
        match tokio::time::timeout(APP_EXIT_CLEANUP_TIMEOUT, cleanup).await {
            Ok(result) => {
                for warning in result.warnings {
                    warn!(warning_code = %warning.code, "application exit completed with warning");
                }
            }
            Err(_) => {
                warn!("application exit cleanup timed out; forcing managed process groups to stop");
                gold_band::process::force_terminate_all_managed_process_groups();
            }
        }
        let completion_action = app_handle
            .state::<DesktopLifecycleCoordinator>()
            .mark_ready_to_exit();
        debug!("application exit cleanup complete");
        match completion_action {
            ExitCompletionAction::Exit => app_handle.exit(0),
            ExitCompletionAction::Restart => app_handle.request_restart(),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::WebviewUrl;

    fn update_preparation(
        lifecycle: &DesktopLifecycleCoordinator,
        request_id: &str,
        close_id: &str,
        phase: AppExitPreparationPhase,
    ) -> CommandResult<ExitPreparationAction> {
        lifecycle.update_exit_preparation(&UpdateAppExitPreparationInput {
            request_id: request_id.into(),
            close_id: close_id.into(),
            phase,
        })
    }

    #[test]
    fn window_only_close_prevents_last_window_exit() {
        let lifecycle = DesktopLifecycleCoordinator::default();
        lifecycle.begin_main_window_close().unwrap();
        assert!(matches!(
            lifecycle.on_exit_requested(false, ExitCompletionAction::Exit),
            ExitRequestedAction::Prevent
        ));
        assert_eq!(lifecycle.state(), DesktopLifecycleState::Running);
    }

    #[test]
    fn native_quit_waits_for_frontend_and_cleans_once() {
        let lifecycle = DesktopLifecycleCoordinator::default();
        let ExitRequestedAction::RequestFrontend(request, _) =
            lifecycle.on_exit_requested(true, ExitCompletionAction::Exit)
        else {
            panic!("expected frontend request");
        };
        assert!(matches!(
            lifecycle.on_exit_requested(true, ExitCompletionAction::Exit),
            ExitRequestedAction::Prevent
        ));
        update_preparation(
            &lifecycle,
            &request.request_id,
            "close",
            AppExitPreparationPhase::Saving,
        )
        .unwrap();
        assert!(matches!(
            lifecycle
                .resolve_exit(&ResolveAppExitInput {
                    request_id: request.request_id,
                    decision: AppExitDecision::Proceed,
                })
                .unwrap(),
            ResolvedAppExit::Proceed
        ));
        assert!(!lifecycle.begin_cleanup(ExitCompletionAction::Exit).unwrap());
    }

    #[test]
    fn cancelling_native_quit_returns_to_running() {
        let lifecycle = DesktopLifecycleCoordinator::default();
        let ExitRequestedAction::RequestFrontend(request, _) =
            lifecycle.on_exit_requested(true, ExitCompletionAction::Exit)
        else {
            panic!("expected frontend request");
        };
        assert!(matches!(
            lifecycle
                .resolve_exit(&ResolveAppExitInput {
                    request_id: request.request_id,
                    decision: AppExitDecision::Cancel,
                })
                .unwrap(),
            ResolvedAppExit::Cancel(_)
        ));
        assert_eq!(lifecycle.state(), DesktopLifecycleState::Running);
    }

    #[test]
    fn updater_restart_is_preserved_until_cleanup_finishes() {
        let lifecycle = DesktopLifecycleCoordinator::default();
        let ExitRequestedAction::RequestFrontend(request, _) =
            lifecycle.on_exit_requested(true, ExitCompletionAction::Restart)
        else {
            panic!("expected frontend request");
        };
        assert_eq!(
            lifecycle
                .begin_cleanup(ExitCompletionAction::Exit)
                .unwrap_err()
                .code,
            "desktop-lifecycle.close-not-allowed"
        );
        update_preparation(
            &lifecycle,
            &request.request_id,
            "close",
            AppExitPreparationPhase::AwaitingDecision,
        )
        .unwrap();
        assert!(matches!(
            lifecycle
                .resolve_exit(&ResolveAppExitInput {
                    request_id: request.request_id.clone(),
                    decision: AppExitDecision::Proceed,
                })
                .unwrap(),
            ResolvedAppExit::Proceed
        ));
        assert!(
            lifecycle
                .resolve_exit(&ResolveAppExitInput {
                    request_id: request.request_id,
                    decision: AppExitDecision::Proceed,
                })
                .is_err()
        );
        assert_eq!(
            lifecycle.mark_ready_to_exit(),
            ExitCompletionAction::Restart
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_visible_exit_decision_remains_valid_past_the_save_deadline() {
        let lifecycle = DesktopLifecycleCoordinator::default();
        let ExitRequestedAction::RequestFrontend(request, timer) =
            lifecycle.on_exit_requested(true, ExitCompletionAction::Exit)
        else {
            panic!("expected frontend request");
        };
        let decision = update_preparation(
            &lifecycle,
            &request.request_id,
            "close",
            AppExitPreparationPhase::AwaitingDecision,
        )
        .unwrap();
        assert!(matches!(decision, ExitPreparationAction::RevealDecision));
        assert!(timer.cancelled.await.is_err());

        tokio::time::advance(APP_EXIT_SAVE_TIMEOUT * 2).await;
        assert!(
            lifecycle
                .expire_save(&request.request_id, timer.at)
                .is_none()
        );
        assert_eq!(lifecycle.state(), DesktopLifecycleState::AwaitingDecision);
        assert!(matches!(
            lifecycle
                .resolve_exit(&ResolveAppExitInput {
                    request_id: request.request_id,
                    decision: AppExitDecision::Proceed,
                })
                .unwrap(),
            ResolvedAppExit::Proceed
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn expired_retry_releases_its_workspace_scope_and_rejects_late_results() {
        let app = tauri::test::mock_app();
        app.manage(WorkspaceWindows::default());
        let windows = app.state::<WorkspaceWindows>();
        let lifecycle = DesktopLifecycleCoordinator::default();
        let ExitRequestedAction::RequestFrontend(request, first) =
            lifecycle.on_exit_requested(true, ExitCompletionAction::Exit)
        else {
            panic!("expected frontend request");
        };
        let close_id = "original-close";
        let prepare = |phase| update_preparation(&lifecycle, &request.request_id, close_id, phase);
        assert!(matches!(
            prepare(AppExitPreparationPhase::Saving).unwrap(),
            ExitPreparationAction::Saving(None)
        ));
        lifecycle
            .with_exit_save(&request.request_id, close_id, || {
                windows.begin_close(close_id)
            })
            .unwrap();
        assert!(windows.begin_close("next-close").is_err());
        prepare(AppExitPreparationPhase::AwaitingDecision).unwrap();
        tokio::time::advance(APP_EXIT_SAVE_TIMEOUT).await;
        let ExitPreparationAction::Saving(Some(retry)) =
            prepare(AppExitPreparationPhase::Saving).unwrap()
        else {
            panic!("expected new deadline for retry");
        };
        assert!(
            lifecycle
                .expire_save(&request.request_id, first.at)
                .is_none()
        );
        tokio::time::advance(APP_EXIT_SAVE_TIMEOUT).await;
        let cancelled = lifecycle
            .expire_save(&request.request_id, retry.at)
            .unwrap();
        assert_eq!(cancelled.close_id.as_deref(), Some(close_id));
        publish_cancelled_exit(app.handle(), cancelled);

        let ExitRequestedAction::RequestFrontend(next, _) =
            lifecycle.on_exit_requested(true, ExitCompletionAction::Exit)
        else {
            panic!("expected a new exit request");
        };
        assert!(
            lifecycle
                .with_exit_save(&request.request_id, close_id, || windows
                    .begin_close(close_id))
                .is_err()
        );
        update_preparation(
            &lifecycle,
            &next.request_id,
            "next-close",
            AppExitPreparationPhase::Saving,
        )
        .unwrap();
        lifecycle
            .with_exit_save(&next.request_id, "next-close", || {
                windows.begin_close("next-close")
            })
            .unwrap();
        assert!(
            lifecycle
                .resolve_exit(&ResolveAppExitInput {
                    request_id: request.request_id.clone(),
                    decision: AppExitDecision::Proceed,
                })
                .is_err()
        );
        assert!(
            lifecycle
                .expire_save(&request.request_id, retry.at)
                .is_none()
        );
        assert_eq!(lifecycle.state(), DesktopLifecycleState::AwaitingFrontend);
        assert!(windows.begin_close(close_id).is_err());
    }

    #[test]
    fn second_launch_reuses_the_existing_main_window() {
        let app = tauri::test::mock_app();
        WebviewWindowBuilder::new(app.handle(), "main", WebviewUrl::App("index.html".into()))
            .visible(false)
            .build()
            .unwrap();

        let restored = ensure_main_window(app.handle()).unwrap();

        assert_eq!(restored.label(), "main");
        assert_eq!(app.webview_windows().len(), 1);
    }
}
