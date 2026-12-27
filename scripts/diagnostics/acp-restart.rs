//! Manual Windows integration target for verify-acp-restart.ps1.
//! Real Wry event loop, production exit coordinator and process groups. No
//! windows, editor, account, scheduler, provider, update plugin or real data.
#![windows_subsystem = "windows"]
#![allow(dead_code)]
mod desktop_lifecycle {
    include!("../../src-tauri/src/desktop_lifecycle.rs");

    // Stop at the transition boundary, before the asynchronous cleanup can
    // start. The production coordinator must already reject new groups.
    pub(super) fn check_admission(handle: &AppHandle) {
        let lifecycle = handle.state::<DesktopLifecycleCoordinator>();
        assert!(matches!(
            lifecycle.on_exit_requested(false, ExitCompletionAction::Restart),
            ExitRequestedAction::Cleanup
        ));
        assert_eq!(
            lifecycle.inner.lock().unwrap().state,
            DesktopLifecycleState::Cleaning
        );
        let deadline = lifecycle.cleanup_deadline().unwrap();
        let mut command = crate::background_command(std::env::current_exe().unwrap());
        let result = crate::ManagedProcessGroup::spawn(command.arg("late-probe"));
        let observed = match result {
            Ok(mut child) => {
                assert!(
                    child
                        .wait_timeout(Duration::from_secs(4))
                        .unwrap()
                        .unwrap()
                        .success()
                );
                assert!(crate::fixture_root().join("late-signal").is_file());
                "allowed"
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => "denied",
            Err(other) => panic!("unexpected rejection: {other}"),
        };
        let root = crate::fixture_root();
        let identity = gold_band::git::GitSourceControlService::default()
            .repository_identity(root.to_str().unwrap().into());
        let git_denied = identity.is_err_and(|err| {
            err.downcast_ref::<std::io::Error>()
                .is_some_and(|err| err.kind() == std::io::ErrorKind::Interrupted)
        });
        std::fs::write(root.join("late-result"), observed).unwrap();
        std::fs::write(root.join("git-denied"), git_denied.to_string()).unwrap();
        assert!(deadline > Instant::now());
        // Finish cleanup even on a regression. The caller checks late-result
        // after observing the two hosts and all descendants exit.
        spawn_cleanup(handle.clone());
    }
}

use gold_band::process::{ManagedProcessGroup, background_command};
use std::{
    env, fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tauri::RunEvent;

fn fixture_root() -> PathBuf {
    let root = PathBuf::from(env!("ACP_RESTART_FIXTURE"));
    assert_eq!(
        env::current_exe().unwrap(),
        root.join("fixture-desktop.exe")
    );
    for name in [
        "HOME",
        "USERPROFILE",
        "GOLD_BAND_HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
    ] {
        assert_eq!(env::var_os(name).unwrap(), root.as_os_str());
    }
    root
}

fn lease_held(root: &Path, role: &str) -> bool {
    match fs::File::open(root.join(role)) {
        Ok(_) => false,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) if e.raw_os_error() == Some(32) => true,
        Err(e) => panic!("{role} lease failed: {e}"),
    }
}

fn main() {
    let root = fixture_root();
    // No console exists for the GUI host. Keep test assertions observable
    // until the harness has reported any failure and removed its directory.
    std::panic::set_hook(Box::new(|error| {
        let _ = fs::write(
            Path::new(env!("ACP_RESTART_FIXTURE"))
                .join(format!("panic-{}.log", std::process::id())),
            error.to_string(),
        );
    }));
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(35));
        fs::write(fixture_root().join("expired"), b"fixture timeout").unwrap();
        std::process::exit(91);
    });
    if let Some(role) = env::args().nth(1) {
        if role == "late-probe" {
            fs::write(root.join("late-signal"), b"started").unwrap();
            return;
        }
        assert!(role == "adapter" || role == "leaf");
        let _lease = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(root.join(&role))
            .unwrap();
        if role == "adapter" {
            let mut leaf = background_command(env::current_exe().unwrap())
                .arg("leaf")
                .spawn()
                .unwrap();
            panic!("leaf exited unexpectedly: {:?}", leaf.wait());
        }
        loop {
            thread::park()
        }
    }

    // A restart can claim the second launch exactly once. A repeated launch
    // always fails closed without starting another worker or requesting restart.
    let first = match fs::File::create_new(root.join("first")) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if let Err(error) = fs::File::create_new(root.join("second")) {
                fs::write(root.join("duplicate"), error.to_string()).unwrap();
                panic!("duplicate restart: {error}");
            }
            assert!(root.join("restart.complete").is_file());
            false
        }
        Err(e) => panic!("cannot claim launch: {e}"),
    };
    let action = if first { "restart" } else { "exit" };
    let output = fs::File::create_new(root.join(format!("{action}.log"))).unwrap();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(output))
        .init();

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().identifier = "dev.maling.acp-isolated-restart".into();
    assert!(context.config().app.windows.is_empty());
    let app = tauri::Builder::<tauri::Wry>::default()
        .manage(desktop_lifecycle::DesktopLifecycleCoordinator::default())
        .manage(onboarding::SetupController)
        .manage(state::DesktopState)
        .build(context)
        .unwrap();
    let mut tree = None::<ManagedProcessGroup>;
    app.run(move |handle, event| {
        if matches!(event, RunEvent::Ready) {
            if first {
                let mut worker = background_command(env::current_exe().unwrap());
                tree = Some(ManagedProcessGroup::spawn(worker.arg("adapter")).unwrap());
                let until = Instant::now() + Duration::from_secs(5);
                while !lease_held(&root, "adapter") || !lease_held(&root, "leaf") {
                    assert!(Instant::now() < until, "fixture tree did not start");
                    thread::sleep(Duration::from_millis(10));
                }
                if root.join("check-admission").exists() {
                    desktop_lifecycle::check_admission(handle);
                } else {
                    desktop_lifecycle::request_app_restart(handle).unwrap();
                }
                assert!(desktop_lifecycle::request_app_restart(handle).is_err());
                let mut probe = background_command(env::current_exe().unwrap());
                let refused = ManagedProcessGroup::spawn(probe.arg("late-probe")).unwrap_err();
                assert_eq!(refused.kind(), std::io::ErrorKind::Interrupted);
            } else {
                handle.exit(0);
            }
        }
        if matches!(event, RunEvent::Exit) {
            if let Some(tree) = &mut tree {
                assert!(tree.try_wait().unwrap().is_some());
                assert!(!lease_held(&root, "adapter") && !lease_held(&root, "leaf"));
            }
            fs::write(
                root.join(format!("{action}.complete")),
                std::process::id().to_string(),
            )
            .unwrap();
        }
        desktop_lifecycle::handle_run_event(handle, event);
    });
}

// Only services unrelated to the windowless restart are replaced. Cleanup
// exercises the real ACP pool, with an optional indefinitely stalled caller.
mod commands {
    use super::*;
    #[derive(Debug, serde::Serialize)]
    pub struct CommandErrorVm {
        pub code: String,
    }
    impl CommandErrorVm {
        pub fn new(code: impl Into<String>, _: serde_json::Value) -> Self {
            Self { code: code.into() }
        }
    }
    pub type CommandResult<T> = Result<T, CommandErrorVm>;
    pub struct Report {
        pub warnings: Vec<CommandErrorVm>,
    }
    pub async fn prepare_app_exit_inner(
        _: &tauri::AppHandle,
        _: &state::DesktopState,
        _: (),
        deadline: tokio::time::Instant,
    ) -> (Report, Option<updater::PreparedUpdate>) {
        if fixture_root().join("stall").exists() && !fixture_root().join("second").exists() {
            std::future::pending::<()>().await;
        }
        gold_band::acp::client::close_all_connections_until(deadline.into_std()).unwrap();
        (Report { warnings: vec![] }, None)
    }
}
mod updater {
    pub enum PreparedUpdate {}
    pub struct Error;
    impl Error {
        pub fn code(&self) -> &str {
            unreachable!()
        }
    }
    pub fn install_prepared_update(update: PreparedUpdate) -> Result<(), Error> {
        match update {}
    }
}
mod detached_window {
    pub struct WorkspaceWindows;
    pub fn resume_workspace_input<R: tauri::Runtime>(
        _: &tauri::AppHandle<R>,
        _: &WorkspaceWindows,
        _: &str,
    ) -> super::commands::CommandResult<()> {
        unreachable!()
    }
    pub mod terminal {
        pub fn close_all_detached(_: &tauri::AppHandle) {}
    }
}
mod window_chrome {
    use tauri::{Runtime, WebviewWindow};
    pub fn ensure_undecorated_edge_resize<R: Runtime>(_: &WebviewWindow<R>) {
        unreachable!()
    }
    pub fn sync_win10_compositor_shadow<R: Runtime>(_: &WebviewWindow<R>) {
        unreachable!()
    }
    pub fn install_win10_compositor_shadow<R: Runtime>(_: &WebviewWindow<R>) {
        unreachable!()
    }
}
mod state {
    pub struct DesktopState;
    impl DesktopState {
        pub fn scheduler_coordinator(
            &self,
        ) -> Result<std::sync::mpsc::Sender<super::scheduled_runtime::SchedulerCommand>, ()>
        {
            Err(())
        }
        pub fn stop_diagnostics(&self) {}
        pub fn runtime_recovery(&self) -> &Self {
            self
        }
        pub fn begin_shutdown(&self) {}
    }
}
mod scheduled_runtime {
    pub enum SchedulerCommand {
        Reconcile {
            reason: gold_band::scheduler::coordinator::ReconcileReason,
        },
    }
}
mod onboarding {
    pub struct SetupController;
    impl SetupController {
        pub fn cancel_all(&self) {}
    }
}
mod multica {
    pub mod loop_ {
        pub struct WorkspaceSync;
        impl WorkspaceSync {
            pub fn request(&self) {
                unreachable!()
            }
        }
    }
}
