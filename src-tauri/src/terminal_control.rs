//! A PTY belongs to one mounted terminal, not to a conversation or a directory.
use crate::commands::{CommandResult, command_error};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tauri::{Emitter, Manager, State, Webview};

#[derive(Default, Clone)]
pub struct Controllers(Arc<Mutex<HashMap<String, (String, String)>>>);

impl Controllers {
    fn claim(&self, id: String, label: &str, token: String) -> bool {
        let mut entries = self.0.lock().unwrap();
        let owner = entries
            .entry(id)
            .or_insert_with(|| (label.to_owned(), token.clone()));
        owner.0 == label && owner.1 == token
    }
    fn release(&self, id: &str, label: &str, token: &str) -> bool {
        let mut entries = self.0.lock().unwrap();
        if !entries
            .get(id)
            .is_some_and(|owner| owner.0 == label && owner.1 == token)
        {
            return false;
        }
        entries.remove(id);
        true
    }
    pub fn check(&self, id: &str, label: &str) -> CommandResult<()> {
        if self
            .0
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|owner| owner.0 == label)
        {
            Ok(())
        } else {
            Err(command_error(anyhow::anyhow!(
                "terminal controller changed"
            )))
        }
    }
}

#[tauri::command]
pub fn claim_terminal_control(
    webview: Webview,
    state: State<'_, Controllers>,
    session_id: String,
    token: String,
) -> bool {
    state.claim(session_id, webview.label(), token)
}

#[tauri::command]
pub fn release_terminal_control(
    webview: Webview,
    state: State<'_, Controllers>,
    session_id: String,
    token: String,
) {
    if state.release(&session_id, webview.label(), &token) {
        let _ = webview
            .app_handle()
            .emit("terminal-control-released", session_id);
    }
}

#[tauri::command]
pub fn focus_terminal_control(webview: Webview, state: State<'_, Controllers>, session_id: String) {
    let label = state
        .0
        .lock()
        .unwrap()
        .get(&session_id)
        .map(|owner| owner.0.clone());
    if let Some(window) = label.and_then(|label| webview.app_handle().get_webview_window(&label)) {
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn release_window(window: &tauri::Window) {
    let state = window.state::<Controllers>();
    let mut released = Vec::new();
    state.0.lock().unwrap().retain(|id, owner| {
        if owner.0 != window.label() {
            return true;
        }
        released.push(id.clone());
        false
    });
    for id in released {
        let _ = window.app_handle().emit("terminal-control-released", id);
    }
}

#[test]
fn terminal_control_excludes_other_windows_and_stale_releases() {
    let state = Controllers::default();
    assert!(state.claim("ssh".into(), "a", "first".into()));
    assert!(!state.claim("ssh".into(), "b", "second".into()));
    assert!(state.check("ssh", "b").is_err());
    assert!(state.claim("local".into(), "b", "other".into()));
    assert!(state.release("ssh", "a", "first"));
    assert!(state.claim("ssh".into(), "b", "second".into()));
    assert!(!state.release("ssh", "a", "first"));
    assert!(!state.release("ssh", "b", "stale"));
    assert!(state.check("ssh", "b").is_ok());
}
