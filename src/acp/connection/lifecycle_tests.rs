//! Exercise process ownership independently of Doctor scheduling. Each adapter
//! is a copy of this test binary, confined to a fresh temporary working tree.
use super::*;
use crate::config::{ManagedAgentConfig, ResolvedAgentLaunch, activate_agent_launch};
use std::fs;
use std::sync::Weak;

const FIXTURE_MODE: &str = "GOLD_BAND_REAP_FIXTURE";
const WATCHDOG: Duration = Duration::from_secs(10);
const CLOSE_BUDGET: Duration = Duration::from_secs(2);
const FRAME_BYTES: usize = 1024 * 1024;
const ADAPTER_ARGS: [&str; 4] = [
    "--ignored",
    "--exact",
    "acp::connection::lifecycle_tests::adapter",
    "--nocapture",
];

const BLOCKED_SESSION: &str = "blocked-control-session";

// JSON permits whitespace before the line terminator. Presize the padding in setup so real
// pipe backpressure does not depend on hashing or encoding a 1 MiB session identifier.
pub(super) fn pad_next_control_frame(conn: &AdapterConnection, mut line: String) -> String {
    if let Some(padding) = conn.next_control_frame_padding.lock().unwrap().take() {
        line.push_str(&padding);
    }
    line
}

#[track_caller]
fn until(f: impl Fn() -> bool) {
    let deadline = Instant::now() + WATCHDOG;
    while !f() {
        assert!(Instant::now() < deadline, "fixture barrier not reached");
        thread::sleep(Duration::from_millis(2));
    }
}

fn config(mode: &str) -> AcpAdapterConfig {
    AcpAdapterConfig {
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: ADAPTER_ARGS.map(str::to_owned).into(),
        display_name: "Controlled ACP fixture".into(),
        env: [(FIXTURE_MODE.to_owned(), mode.to_owned())].into(),
    }
}

#[test]
#[ignore = "started only by lifecycle tests"]
fn adapter() {
    let Ok(mode) = std::env::var(FIXTURE_MODE) else {
        return;
    };
    thread::spawn(|| {
        thread::sleep(WATCHDOG * 2);
        std::process::exit(101);
    });
    #[cfg(windows)]
    if mode.starts_with("tree-") {
        return windows::run_tree(&mode);
    }
    #[cfg(target_os = "linux")]
    if mode == "orphan-with-pipes" {
        // Inherit both pipes and the leader's group. The child is bounded even
        // if the test fails before the group's forced shutdown.
        let _descendant = crate::process::background_command("/bin/sh")
            .args(["-c", "trap '' TERM; : > child-ready; exec sleep 20"])
            .spawn()
            .unwrap();
        until(|| std::path::Path::new("child-ready").exists());
        fs::write("ready", std::process::id().to_string()).unwrap();
        return;
    }
    fs::write("ready", std::process::id().to_string()).unwrap();
    println!();
    #[cfg(windows)]
    if mode == "stdout-closed" {
        windows::close_stdout();
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        return;
    }
    if mode == "reply" {
        println!(
            "{}",
            json!({"jsonrpc":"2.0", "method":"fixture/unsupported", "id":"x".repeat(FRAME_BYTES)})
        );
        std::io::stdout().flush().unwrap();
    }
    if matches!(mode.as_str(), "write" | "reply" | "resume-write") {
        let mut first = [0];
        std::io::stdin().read_exact(&mut first).unwrap();
        assert_eq!(first[0], b'{');
        fs::write("backpressure", b"").unwrap();
        until(|| std::path::Path::new("release").exists());
        if mode != "resume-write" {
            return;
        }
        let mut line = String::from("{");
        std::io::stdin().read_line(&mut line).unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        if frame["method"] == "session/close" {
            assert_eq!(frame["params"]["sessionId"], BLOCKED_SESSION);
            let wire_line = line.lines().next().unwrap();
            assert_eq!(wire_line.len() - wire_line.trim_end().len(), FRAME_BYTES);
            fs::write("complete", b"").unwrap();
            // The caller has already timed out and replaced its local route.
            println!("{}", json!({"jsonrpc":"2.0","id":frame["id"],"result":{}}));
            std::io::stdout().flush().unwrap();
        }
    }
    for line in std::io::stdin().lock().lines() {
        let frame: Value = serde_json::from_str(&line.unwrap()).unwrap();
        if mode == "resume-write"
            && frame["params"]["sessionId"] == "s"
            && !(std::path::Path::new("complete").exists() && frame["method"] == "session/close")
        {
            fs::write("late", b"").unwrap();
        }
        if frame["method"] == "session/cancel" {
            fs::write("cancel", b"").unwrap();
            continue;
        }
        if frame["method"] == "session/delete" && mode == "suspend-delete" {
            fs::write("delete", b"").unwrap();
            until(|| std::path::Path::new("resume").exists());
        }
        if frame["method"] == "session/close" {
            fs::write("close", b"").unwrap();
            if mode == "no-response" {
                let id = frame["params"]["sessionId"].as_str().unwrap();
                fs::write(format!("requested-{id}"), b"").unwrap();
                continue;
            }
            if mode == "suspend-close" {
                until(|| std::path::Path::new("resume").exists());
            }
            if mode == "reject-close" {
                println!(
                    "{}",
                    json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32000,"message":"fixture rejection"}})
                );
                std::io::stdout().flush().unwrap();
                continue;
            }
        }
        println!("{}", json!({"jsonrpc":"2.0","id":frame["id"],"result":{}}));
        std::io::stdout().flush().unwrap();
    }
}

fn root() -> (tempfile::TempDir, Utf8PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap();
    (dir, path)
}

fn spawn(manager: &AdapterConnectionManager, cwd: &Utf8Path, mode: &str) -> AdapterConnectionUse {
    let connection = manager
        .get_or_spawn(
            "test-lifecycle",
            &config(mode),
            cwd.to_owned(),
            false,
            false,
        )
        .unwrap();
    until(|| {
        fs::read_to_string(cwd.join("ready"))
            .ok()
            .is_some_and(|value| value == connection.pid().to_string())
    });
    connection
}

fn bind(
    manager: &AdapterConnectionManager,
    conn: &AdapterConnection,
    dir: &Utf8Path,
    generation: u64,
) {
    manager.register_attempt_session(
        dir,
        conn.key.clone().unwrap(),
        conn.generation(),
        "s".into(),
        generation,
    );
}

fn verify_released(connection: Weak<AdapterConnection>) {
    until(|| connection.strong_count() == 0);
}

fn resolved_pool_launch(provider: &str, config: &ManagedAgentConfig) -> ResolvedAgentLaunch {
    let id = provider.parse().unwrap();
    let mut launch = config.resolve_launch(&id, false, false).unwrap();
    launch.bind_active_generation(activate_agent_launch(&id, Some(&launch.fingerprint)));
    assert_ne!(launch.version().generation, 0);
    launch
}

fn check_resolved_pool_inherited_path(provider: &str, active: bool) {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let config = ManagedAgentConfig::new(config("normal"), ".fixture", vec![]);
    let original = resolved_pool_launch(provider, &config);
    let mut refreshed = resolved_pool_launch(provider, &config);
    // Simulate an unrelated directory added by the OS to the merged child PATH.
    // Never edit the user's registry, the test runner's PATH or the agent config.
    let extra = cwd.join("unrelated");
    fs::create_dir(&extra).unwrap();
    let path = refreshed.adapter.env.entry("PATH".into()).or_default();
    *path = std::env::join_paths(std::env::split_paths(path).chain([extra.into_std_path_buf()]))
        .unwrap()
        .into_string()
        .unwrap();
    assert_eq!(original.version(), refreshed.version());
    assert!(original.adapter.env != refreshed.adapter.env);
    let borrow = |launch: &ResolvedAgentLaunch| {
        manager.get_or_spawn_for_launch(
            provider,
            &launch.adapter,
            cwd.clone(),
            false,
            false,
            Some(launch.version()),
        )
    };
    let first = borrow(&original).unwrap().connection;
    let generation = first.generation();
    let owner = active.then_some(first);
    let next = borrow(&refreshed);
    drop(owner);
    manager
        .close_all_connections_bounded(CLOSE_BUDGET)
        .unwrap()
        .require_confirmation()
        .unwrap();
    activate_agent_launch(&original.agent_id, None);
    let next = next.unwrap();
    assert_eq!(next.outcome, AdapterConnectionOutcome::Reused);
    assert_eq!(next.connection.generation(), generation);
}

#[test]
fn resolved_pool_reuses_active_connection_after_inherited_path_change() {
    check_resolved_pool_inherited_path("test-path-active", true);
}

#[test]
fn resolved_pool_reuses_idle_connection_after_inherited_path_change() {
    check_resolved_pool_inherited_path("test-path-idle", false);
}

#[test]
fn resolved_pool_explicit_path_change_and_aba_preserve_version_fences() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let provider = "test-path-aba";
    let mut config = ManagedAgentConfig::new(config("normal"), ".fixture", vec![]);
    let borrow = |launch: &ResolvedAgentLaunch| {
        manager.get_or_spawn_for_launch(
            provider,
            &launch.adapter,
            cwd.clone(),
            false,
            false,
            Some(launch.version()),
        )
    };
    let original = resolved_pool_launch(provider, &config);
    let first = borrow(&original).unwrap().connection;
    let generation = first.generation();
    config.adapter.env.insert("PATH".into(), cwd.to_string());
    let edited = resolved_pool_launch(provider, &config);
    let busy = borrow(&edited);
    config.adapter.env.remove("PATH");
    let restored = resolved_pool_launch(provider, &config);
    drop(first);
    let stale = borrow(&original);
    let replacement = borrow(&restored);
    manager
        .close_all_connections_bounded(CLOSE_BUDGET)
        .unwrap()
        .require_confirmation()
        .unwrap();
    activate_agent_launch(&original.agent_id, None);
    assert_ne!(edited.fingerprint, original.fingerprint);
    assert_eq!(restored.fingerprint, original.fingerprint);
    assert_ne!(restored.version(), original.version());
    assert_eq!(
        crate::runtime_error::normalize_runtime_error(&busy.err().unwrap()).code_str(),
        "acp.prompt-session-busy"
    );
    assert!(stale.is_err());
    let replacement = replacement.unwrap();
    assert_eq!(replacement.outcome, AdapterConnectionOutcome::ReplacedStale);
    assert_ne!(replacement.connection.generation(), generation);
}

#[test]
fn resolved_pool_unversioned_adapter_still_compares_configured_path() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let borrow = |config: &AcpAdapterConfig| {
        manager.get_or_spawn_with_outcome("test-path-raw", config, cwd.clone(), false, false)
    };
    let mut config = config("normal");
    let first = borrow(&config).unwrap().connection;
    let generation = first.generation();
    config.env.insert("PATH".into(), cwd.to_string());
    let busy = borrow(&config);
    drop(first);
    let replacement = borrow(&config);
    manager
        .close_all_connections_bounded(CLOSE_BUDGET)
        .unwrap()
        .require_confirmation()
        .unwrap();
    assert_eq!(
        crate::runtime_error::normalize_runtime_error(&busy.err().unwrap()).code_str(),
        "acp.prompt-session-busy"
    );
    let replacement = replacement.unwrap();
    assert_eq!(replacement.outcome, AdapterConnectionOutcome::ReplacedStale);
    assert_ne!(replacement.connection.generation(), generation);
}

#[test]
fn provider_change_covers_creation_and_releases_on_rollback() {
    let manager = AdapterConnectionManager::default();
    let key = AdapterConnectionKey::new("config-gate", Utf8PathBuf::from("first"));
    let other_workspace = AdapterConnectionKey::new("config-gate", Utf8PathBuf::from("second"));
    let other_provider = AdapterConnectionKey::new("unrelated", key.workspace_root.clone());
    let changing = || manager.try_begin_provider_change(&key.provider_id).unwrap();
    let creation = manager.creation_gate.enter(&key).unwrap();
    assert!(changing().is_none());
    drop(creation.permit().unwrap());
    drop(creation);
    let rollback = || -> Result<()> {
        let _change = changing().unwrap();
        assert!(changing().is_none());
        let denied = manager.creation_gate.enter(&other_workspace).err().unwrap();
        assert_eq!(
            denied.downcast_ref(),
            Some(&AcpConnectionUnavailable::Draining)
        );
        drop(manager.creation_gate.enter(&other_provider)?);
        bail!("synthetic precommit failure")
    };
    assert_eq!(
        rollback().unwrap_err().to_string(),
        "synthetic precommit failure"
    );
    drop(manager.creation_gate.enter(&other_workspace).unwrap());
    drop(changing().unwrap());
}

#[test]
fn provider_change_distinguishes_retained_reader_from_foreground_and_prompt() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let foreground = spawn(&manager, &cwd, "normal");
    let retained = AdapterConnectionUse::retained(Arc::clone(&foreground));
    let changing = || manager.try_begin_provider_change("test-lifecycle").unwrap();
    let busy_foreground = changing().is_none();
    let prompt = foreground.begin_prompt("active").unwrap();
    drop(foreground);
    let busy_prompt = changing().is_none();
    drop(prompt);
    manager.prune_idle_connections(Duration::ZERO, 0);
    let retained_alive = !retained.is_exited();
    let change = changing();
    manager
        .close_provider_connections_bounded("test-lifecycle", CLOSE_BUDGET)
        .unwrap()
        .require_confirmation()
        .unwrap();
    assert!(busy_foreground && busy_prompt);
    assert!(retained_alive && change.is_some());
    assert!(retained.is_transport_closed());
}

type Handoff = Box<dyn FnOnce(&Arc<AdapterConnection>)>;
thread_local! {
    static HANDOFF: std::cell::RefCell<Option<Handoff>> = const { std::cell::RefCell::new(None) };
    static FAIL_STDERR: std::cell::RefCell<Option<Handoff>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn before_stderr(conn: &Arc<AdapterConnection>) -> Result<()> {
    if let Some(callback) = FAIL_STDERR.take() {
        callback(conn);
        bail!("synthetic stderr thread creation failure");
    }
    Ok(())
}

#[test]
fn failed_second_reader_rolls_back_the_first_reader_and_process() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let ready = cwd.join("ready");
    let (tx, rx) = mpsc::channel();
    FAIL_STDERR.set(Some(Box::new(move |conn| {
        until(|| fs::read_to_string(&ready).is_ok_and(|pid| pid == conn.pid().to_string()));
        tx.send(Arc::downgrade(conn)).unwrap();
    })));
    let failed = manager.get_or_spawn("test-lifecycle", &config("normal"), cwd, false, false);
    assert!(
        failed
            .err()
            .unwrap()
            .to_string()
            .contains("synthetic stderr")
    );
    assert!(manager.connections.lock().unwrap().is_empty());
    let weak = rx.try_recv().unwrap();
    let mut alive = false;
    if let Some(conn) = weak.upgrade() {
        alive = !conn.is_transport_closed() && !conn.is_exited();
        if alive {
            conn.shutdown(AdapterShutdownReason::InitializationFailed);
        }
    }
    verify_released(weak);
    assert!(!alive, "first reader and child outlived failed creation");
}

pub(super) fn observe_handoff(conn: &Arc<AdapterConnection>) {
    if let Some(callback) = HANDOFF.take() {
        callback(conn);
    }
}

fn failed_handoff(file: &str, corrupt: bool) {
    let (_dir, cwd) = root();
    let attempt = cwd.join("probe");
    let obstacle = attempt.join(file);
    let ready = cwd.join("ready");
    let (tx, rx) = mpsc::channel();
    HANDOFF.set(Some(Box::new(move |conn| {
        until(|| {
            fs::read_to_string(&ready)
                .ok()
                .is_some_and(|s| s == conn.pid().to_string())
        });
        if corrupt {
            fs::write(obstacle, b"{invalid}\n").unwrap();
        } else {
            fs::create_dir(obstacle).unwrap();
        }
        tx.send(Arc::downgrade(conn)).unwrap();
    })));
    let error = crate::acp::client::doctor_prepared_with_control(
        &"test-lifecycle".parse().unwrap(),
        &config("normal"),
        cwd,
        attempt.clone(),
        None,
    )
    .unwrap_err();
    if corrupt {
        assert_eq!(fs::read(attempt.join(file)).unwrap(), b"{invalid}\n");
    } else {
        assert!(attempt.join(file).is_dir());
    }
    let weak = rx.try_recv().unwrap();
    let mut unowned = false;
    if let Some(conn) = weak.upgrade() {
        unowned = !conn.is_transport_closed()
            && !conn.is_exited()
            && conn.active_users.load(Ordering::Acquire) == 0;
        if unowned {
            conn.shutdown(AdapterShutdownReason::StandaloneRelease);
        }
    }
    verify_released(weak);
    assert!(
        !unowned,
        "{file}: Doctor returned {error:#}, adapter alive with no runtime owner"
    );
}

#[test]
fn doctor_reaps_on_pid_write_failure() {
    failed_handoff("provider.pid", false);
}

#[test]
fn doctor_reaps_on_timeline_open_failure() {
    failed_handoff("acp.timeline.jsonl", false);
}

#[test]
fn doctor_reaps_on_timeline_validation_failure() {
    failed_handoff("acp.timeline.jsonl", true);
}

#[test]
fn wait_then_drop_releases_readers_and_stdin() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "normal");
    let weak = Arc::downgrade(&conn);
    let start = Instant::now();
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(conn.try_wait().unwrap().is_some());
    let elapsed = start.elapsed();
    drop(conn);
    verify_released(weak);
    eprintln!(
        "G=1 S=0 close={elapsed:?} readers_released={:?}",
        start.elapsed()
    );
    assert!(start.elapsed() < CLOSE_BUDGET);
}

fn blocked_shutdown(mode: &str) {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, mode);
    let weak = Arc::downgrade(&conn);
    let writer = (mode == "write").then(|| {
        let c = Arc::clone(&conn);
        thread::spawn(move || {
            c.send_notification("fixture/write", json!({"payload": "x".repeat(FRAME_BYTES)}))
        })
    });
    // The peer read one byte of our frame, then stopped consuming input.
    until(|| cwd.join("backpressure").exists());
    assert!(conn.stdin.lock().is_none());
    let (tx, rx) = mpsc::channel();
    let close = thread::spawn(move || {
        tx.send(manager.close_provider_connections_bounded("test-lifecycle", CLOSE_BUDGET))
            .unwrap()
    });
    until(|| conn.is_transport_closed());
    let result = rx.recv_timeout(CLOSE_BUDGET);
    let blocked = result.is_err()
        && conn.stdin.lock().is_none()
        && conn
            .child
            .try_lock()
            .is_ok_and(|mut group| group.try_wait().unwrap().is_none());
    // Only the unfixed path needs rescue. Never signal a numeric PID.
    if result.is_err() {
        fs::write(cwd.join("release"), b"").unwrap();
        rx.recv_timeout(WATCHDOG).unwrap().unwrap();
    } else {
        result.unwrap().unwrap();
    }
    close.join().unwrap();
    if let Some(writer) = writer {
        assert!(writer.join().unwrap().is_err());
    }
    assert!(conn.try_wait().unwrap().is_some());
    drop(conn);
    verify_released(weak);
    assert!(
        !blocked,
        "{mode}: transport closed but stdin still locked and child alive until peer rescue"
    );
}

#[test]
fn explicit_close_reaches_child_during_blocked_write() {
    blocked_shutdown("write");
}

#[test]
fn explicit_close_reaches_child_during_blocked_reader_reply() {
    blocked_shutdown("reply");
}

#[test]
fn provider_drain_can_reach_shutdown_when_protocol_write_is_blocked() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "reply");
    bind(&manager, &conn, &cwd, 1);
    until(|| cwd.join("backpressure").exists());
    assert!(conn.stdin.lock().is_none());
    let (tx, rx) = mpsc::channel();
    let closing = thread::spawn(move || {
        tx.send(manager.close_provider_connections_bounded("test-lifecycle", CLOSE_BUDGET))
            .unwrap()
    });
    until(|| *conn.state.lock().unwrap() != AdapterConnectionState::Open);
    let result = rx.recv_timeout(CLOSE_BUDGET);
    let in_budget = result.is_ok();
    let blocked = !in_budget
        && *conn.state.lock().unwrap() == AdapterConnectionState::Draining
        && conn.stdin.lock().is_none()
        && conn
            .child
            .try_lock()
            .is_ok_and(|mut group| group.try_wait().unwrap().is_none());
    if result.is_err() {
        fs::write(cwd.join("release"), b"").unwrap();
        rx.recv_timeout(WATCHDOG).unwrap().unwrap_err();
    } else {
        result.unwrap().unwrap_err();
    }
    closing.join().unwrap();
    assert!(conn.is_exited());
    assert!(
        !blocked,
        "session/close waited on a full pipe before reaching shutdown"
    );
    assert!(in_budget, "exceeded provider close budget");
}

fn running_turn(attempt: &Utf8Path, revision: u64) -> Vec<u8> {
    let bytes = serde_json::to_vec(&json!({
        "sessionId": "s", "turnId": format!("turn-{revision}"),
        "lifecycleOperationId": format!("operation-{revision}"),
        "acpRevision": revision, "availability": "established",
        "liveTurnActivity": "running", "latestTurnStatus": "none",
        "createdAt": "1Z", "updatedAt": "2Z"
    }))
    .unwrap();
    fs::write(attempt.join("acp.snapshot.json"), &bytes).unwrap();
    bytes
}

#[test]
fn shared_detach_cannot_settle_a_rebound_route_while_waiting_for_a_response_lock() {
    use crate::acp::elicitation::{
        elicitation_response_file, pending_elicitation_state, write_pending_elicitation,
    };
    use crate::acp::permission::{
        pending_permission_file, permission_response_file, write_pending_permission,
    };
    let (_dir, cwd) = root();
    crate::acp::branches::initialize_standalone_agent_timeline_storage(&cwd).unwrap();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "normal");
    let first = conn.register_session_event_pump("s");
    let shared = cwd.join("shared");
    bind(&manager, &conn, &cwd, first.route_generation());
    bind(&manager, &conn, &shared, first.route_generation());
    running_turn(&cwd, 1);
    let permission = |id: &str, turn: &str| {
        write_pending_permission(
            &cwd,
            id,
            turn,
            "prompt",
            json!({"sessionId":"s"}),
            "1Z".into(),
        )
        .unwrap();
    };
    permission("block", "turn-1");
    let block = permission_response_file(&cwd, "block");
    let (closing, replacement, expected) = crate::storage::with_file_lock(&block, || {
        let m = Arc::clone(&manager);
        let path = cwd.clone();
        let closing = thread::spawn(move || m.close_attempt_session_bounded(&path, CLOSE_BUDGET));
        until(|| manager.attempt_session(&cwd).is_none());
        assert!(!closing.is_finished());
        let replacement = conn.register_session_event_pump("s");
        bind(&manager, &conn, &cwd, replacement.route_generation());
        let expected = running_turn(&cwd, 2);
        permission("new", "turn-2");
        write_pending_elicitation(
            &cwd,
            &pending_elicitation_state(
                "new",
                "turn-2",
                "prompt",
                json!(1),
                serde_json::from_value(json!({
                    "mode":"form","sessionId":"s","message":"Test",
                    "requestedSchema":{"type":"object","properties":{}}
                }))?,
                "2Z".into(),
            ),
        )?;
        Ok((closing, replacement, expected))
    })
    .unwrap();
    assert!(closing.join().unwrap().unwrap());
    let binding = manager.attempt_session(&cwd).unwrap();
    manager.unregister_attempt_session(&cwd);
    manager.unregister_attempt_session(&shared);
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(conn.is_exited());
    assert_eq!(binding.route_generation, replacement.route_generation());
    assert_eq!(fs::read(cwd.join("acp.snapshot.json")).unwrap(), expected);
    assert!(!elicitation_response_file(&cwd, "new").exists());
    assert!(pending_permission_file(&cwd, "new").exists());
    assert!(!permission_response_file(&cwd, "new").exists());
    assert!(!block.exists(), "a superseded close reserved a response");
}

#[test]
fn old_close_does_not_cancel_a_new_turn_on_the_same_route() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "suspend-close");
    bind(&manager, &conn, &cwd, 1);
    running_turn(&cwd, 1);
    let m = Arc::clone(&manager);
    let closing = thread::spawn(move || m.close_all_connections_bounded(CLOSE_BUDGET));
    until(|| cwd.join("close").exists());
    let expected = running_turn(&cwd, 3);
    fs::write(cwd.join("resume"), b"").unwrap();
    closing.join().unwrap().unwrap();
    assert!(conn.is_exited());
    assert_eq!(
        fs::read_to_string(cwd.join("acp.snapshot.json")).unwrap(),
        String::from_utf8(expected).unwrap()
    );
}

#[test]
fn confirmed_close_settles_only_its_own_running_turn() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "normal");
    let first = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, first.route_generation());
    running_turn(&cwd, 1);
    assert!(
        manager
            .close_attempt_session_bounded(&cwd, CLOSE_BUDGET)
            .unwrap()
    );
    assert!(cwd.join("close").exists());
    assert!(manager.attempt_session(&cwd).is_none());
    assert!(!conn.is_exited());
    let actual: Value =
        serde_json::from_slice(&fs::read(cwd.join("acp.snapshot.json")).unwrap()).unwrap();
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert_eq!(actual["turnId"], "turn-1");
    assert_eq!(actual["lifecycleOperationId"], "operation-1");
    assert_eq!(actual["acpRevision"], 2);
    assert_eq!(actual["latestTurnStatus"], "cancelled");
}

#[test]
fn missing_close_response_does_not_fabricate_a_cancelled_turn() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "no-response");
    bind(&manager, &conn, &cwd, 1);
    let expected = running_turn(&cwd, 1);
    manager
        .close_all_connections_bounded(CLOSE_BUDGET)
        .unwrap_err();
    assert!(cwd.join("requested-s").exists());
    assert!(conn.is_exited());
    assert_eq!(
        fs::read_to_string(cwd.join("acp.snapshot.json")).unwrap(),
        String::from_utf8(expected).unwrap()
    );
}

#[test]
fn draining_provider_does_not_detach_new_connection() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let old = spawn(&manager, &cwd, "suspend-close");
    bind(&manager, &old, &cwd, 1);
    let m = Arc::clone(&manager);
    // The suspended response depends on spawning a replacement process.
    // Bound this interleaving by the fixture watchdog, not a short close SLA.
    let closing =
        thread::spawn(move || m.close_provider_connections_bounded("test-lifecycle", WATCHDOG));
    until(|| cwd.join("close").exists());
    // Publish the replacement before releasing the old response. The new
    // adapter's own startup handshake need not consume the old close budget.
    let new = manager
        .get_or_spawn(
            "test-lifecycle",
            &config("normal"),
            cwd.clone(),
            false,
            false,
        )
        .unwrap();
    assert_ne!(new.generation(), old.generation());
    bind(&manager, &new, &cwd, 2);
    let expected = manager.attempt_session(&cwd).unwrap();
    fs::write(cwd.join("resume"), b"").unwrap();
    until(|| {
        fs::read_to_string(cwd.join("ready"))
            .ok()
            .is_some_and(|value| value == new.pid().to_string())
    });
    closing.join().unwrap().unwrap();
    let actual = manager.attempt_session(&cwd);
    assert!(old.is_exited());
    assert!(!new.is_exited());
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert_eq!(actual, Some(expected), "old close detached replacement");
}

#[test]
fn closing_attempt_does_not_detach_new_route() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "suspend-close");
    let first = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, first.route_generation());
    let m = Arc::clone(&manager);
    let attempt = cwd.clone();
    let closing = thread::spawn(move || m.close_attempt_session_bounded(&attempt, CLOSE_BUDGET));
    until(|| cwd.join("close").exists());
    let replacement = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, replacement.route_generation());
    let expected = manager.attempt_session(&cwd).unwrap();
    fs::write(cwd.join("resume"), b"").unwrap();
    closing.join().unwrap().unwrap();
    let route = conn.session_route_watermark("s");
    let binding = manager.attempt_session(&cwd);
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert_eq!(binding, Some(expected));
    assert_eq!(
        route.map(SessionRouteWatermark::route_generation),
        Some(replacement.route_generation())
    );
    assert!(!route.unwrap().is_closed());
}

#[test]
fn restore_activity_outlives_frame_expiry_and_ends_with_its_owner() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "normal");
    let active = conn.begin_session_restore("s").unwrap();
    assert!(conn.begin_session_restore("s").is_err());
    let other = conn.begin_session_restore("other").unwrap();
    assert!(active.can_retry() && other.can_retry());
    let now = Instant::now();
    let frame = json!({"method":"session/update","params":{"sessionId":"s"}});
    route_inbound_frame(&conn, frame.clone(), 128, now);
    {
        let mut early = conn.early_session_frames.lock().unwrap();
        early.purge_expired(now + EARLY_SESSION_FRAME_TTL);
        assert!(early.by_session.is_empty());
    }
    assert!(!active.can_retry());
    assert!(other.can_retry());
    route_inbound_frame(&conn, frame, 128, Instant::now());
    drop(active);
    let fresh = conn.begin_session_restore("s").unwrap();
    assert!(fresh.can_retry());
    let route = conn.register_session_route("s");
    assert!(!fresh.can_retry());
    drop(fresh);
    let alias = conn.begin_session_restore("s").unwrap();
    assert!(!alias.can_retry());
    drop(alias);
    assert_eq!(route.try_recv(), Err(SessionRouteTryRecvError::Empty));
    assert!(other.can_retry());
    drop(other);
    assert!(
        conn.early_session_frames
            .lock()
            .unwrap()
            .restore_activity
            .is_empty()
    );
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
}

#[test]
fn deleting_provider_session_does_not_unregister_newer_route() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "suspend-delete");
    let first = conn.register_session_event_pump("s");
    let deleting = Arc::clone(&conn);
    let request = thread::spawn(move || deleting.delete_session_bounded("s", CLOSE_BUDGET));
    until(|| cwd.join("delete").exists());
    let next = conn.register_session_event_pump("s");
    assert_ne!(first.route_generation(), next.route_generation());
    fs::write(cwd.join("resume"), b"").unwrap();
    request.join().unwrap().unwrap();
    let route = conn.session_route_watermark("s");
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert_eq!(
        route.map(SessionRouteWatermark::route_generation),
        Some(next.route_generation())
    );
    assert!(!route.unwrap().is_closed());
}

#[test]
fn stale_binding_cannot_send_cancel_or_close_to_replacement_route() {
    let mut attempts = Vec::new();
    for cancel in [true, false] {
        let (_dir, cwd) = root();
        let manager = AdapterConnectionManager::default();
        let conn = spawn(&manager, &cwd, "normal");
        let first = conn.register_session_event_pump("s");
        bind(&manager, &conn, &cwd, first.route_generation());
        // Route registration precedes publishing the replacement attempt binding.
        let next = conn.register_session_event_pump("s");
        let dispatched = if cancel {
            manager.cancel_attempt_prompt(&cwd)
        } else {
            manager.close_attempt_session_bounded(&cwd, CLOSE_BUDGET)
        };
        let route = conn.session_route_watermark("s");
        manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
        attempts.push((
            dispatched.unwrap(),
            cwd.join("cancel").exists(),
            cwd.join("close").exists(),
            route.map(SessionRouteWatermark::route_generation),
            next.route_generation(),
        ));
    }
    eprintln!("stale attempt dispatch, cancel, close, actual route, replacement: {attempts:?}");
    for (dispatched, cancelled, closed, actual, expected) in attempts {
        assert!(!dispatched);
        assert!(!cancelled);
        assert!(!closed);
        assert_eq!(actual, Some(expected));
    }
}

#[test]
fn single_session_control_in_flight_has_one_writer_and_a_bounded_caller() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "resume-write");
    *conn.next_control_frame_padding.lock().unwrap() = Some(" ".repeat(FRAME_BYTES));
    let session_id = BLOCKED_SESSION.to_owned();
    let first = conn.register_session_event_pump(&session_id);
    let retained = session_id.clone();
    let second = conn.register_session_event_pump("s");
    let (tx, rx) = mpsc::channel();
    let c = Arc::clone(&conn);
    let budget = Duration::from_millis(200);
    let close = thread::spawn(move || {
        let start = Instant::now();
        let result = c.close_session_bounded(&session_id, budget);
        tx.send((result, start.elapsed())).unwrap();
    });
    let result = rx.recv_timeout(Duration::from_millis(850));
    if let Ok((outcome, _)) = &result {
        assert!(
            outcome
                .as_ref()
                .is_err_and(|e| e.to_string().contains("write unconfirmed")),
            "not an in-flight write: {outcome:?}"
        );
    }
    until(|| cwd.join("backpressure").exists());
    let on_time = result.is_ok();
    assert!(conn.stdin.lock().is_none());
    assert!(!conn.is_exited());
    assert!(
        conn.cancel_route(
            "s",
            Some(second.route_generation()),
            Instant::now() + budget
        )
        .is_err()
    );
    assert!(conn.stdin.lock().is_none());
    assert!(conn.pending.lock().unwrap().is_empty());
    assert_eq!(
        conn.session_route_watermark(&retained)
            .unwrap()
            .route_generation(),
        first.route_generation()
    );
    let replacement = conn.register_session_event_pump(&retained);
    assert_ne!(first.route_generation(), replacement.route_generation());
    fs::write(cwd.join("release"), b"").unwrap();
    close.join().unwrap();
    let (result, elapsed) = result.unwrap_or_else(|_| rx.recv_timeout(WATCHDOG).unwrap());
    eprintln!("in-progress control write elapsed={elapsed:?} before-rescue={on_time}");
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("write unconfirmed")
    );
    // Acknowledgement for the second request is ordered after the late reply.
    conn.close_session_bounded("s", CLOSE_BUDGET).unwrap();
    assert!(conn.pending.lock().unwrap().is_empty());
    assert_eq!(
        conn.session_route_watermark(&retained)
            .unwrap()
            .route_generation(),
        replacement.route_generation()
    );
    assert!(cwd.join("complete").exists());
    assert!(cwd.join("close").exists());
    assert!(!cwd.join("late").exists());
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(conn.is_exited());
    assert!(on_time, "caller depended on the shared peer resuming reads");
}

#[test]
fn single_session_controls_expire_behind_a_blocked_writer_without_late_frames() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "resume-write");
    let first = conn.register_session_event_pump("s");
    let second = conn.register_session_event_pump("other");
    bind(&manager, &conn, &cwd, first.route_generation());
    let writer = {
        let c = Arc::clone(&conn);
        thread::spawn(move || {
            c.send_notification("fixture/write", json!({"payload": "x".repeat(FRAME_BYTES)}))
        })
    };
    until(|| cwd.join("backpressure").exists());
    assert!(conn.stdin.lock().is_none());
    let (tx, rx) = mpsc::channel();
    let budget = Duration::from_millis(200);
    let (m, c, attempt) = (Arc::clone(&manager), Arc::clone(&conn), cwd.clone());
    let control = thread::spawn(move || {
        let close = m.close_attempt_session_bounded(&attempt, budget);
        let delete = c.delete_session_bounded("s", budget);
        let cancel = c.cancel_route("s", Some(first.route_generation()), Instant::now() + budget);
        tx.send((close, delete, cancel)).unwrap();
    });
    let result = rx.recv_timeout(Duration::from_millis(850));
    let on_time = result.is_ok();
    fs::write(cwd.join("release"), b"").unwrap();
    writer.join().unwrap().unwrap();
    control.join().unwrap();
    let (close, delete, cancel) = result.unwrap_or_else(|_| rx.recv_timeout(WATCHDOG).unwrap());
    assert!(close.is_err() && delete.is_err() && cancel.is_err());
    assert!(conn.pending.lock().unwrap().is_empty());
    conn.close_session_until(
        "other",
        Some(second.route_generation()),
        Instant::now() + CLOSE_BUDGET,
        None,
    )
    .unwrap();
    assert!(cwd.join("close").exists());
    assert!(!cwd.join("late").exists());
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(conn.is_exited());
    assert!(
        on_time,
        "session controls depended on the peer resuming reads"
    );
}

#[test]
fn close_waiting_for_stdin_rechecks_route_before_writing() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "normal");
    let first = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, first.route_generation());
    let m = Arc::clone(&manager);
    let attempt = cwd.clone();
    let lock = conn.stdin.lock();
    let closing = thread::spawn(move || m.close_attempt_session_bounded(&attempt, CLOSE_BUDGET));
    until(|| !conn.pending.lock().unwrap().is_empty());
    let replacement = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, replacement.route_generation());
    drop(lock);
    let outcome = closing.join().unwrap();
    let received = cwd.join("close").exists();
    let retained = conn.session_route_watermark("s");
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(!received, "stale request crossed a pending stdin write");
    assert!(!outcome.unwrap_or(false));
    assert_eq!(
        retained.unwrap().route_generation(),
        replacement.route_generation()
    );
}

#[test]
fn detached_route_never_accepts_an_interactive_stop() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "normal");
    let first = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, first.route_generation());
    assert!(conn.unregister_session_route_if_generation("s", first.route_generation()));
    let sent = manager.cancel_attempt_prompt(&cwd).unwrap();
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(!sent);
    assert!(!cwd.join("cancel").exists());
}

#[test]
fn close_all_cannot_miss_a_connection_waiting_to_publish() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let m = Arc::clone(&manager);
    let (tx, rx) = mpsc::channel();
    HANDOFF.set(Some(Box::new(move |conn| {
        tx.send(Arc::downgrade(conn)).unwrap();
        m.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    })));
    let acquired = manager.get_or_spawn("test-lifecycle", &config("normal"), cwd, false, false);
    let weak = rx.try_recv().unwrap();
    let published = !manager.connections.lock().unwrap().is_empty();
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    let accepted = acquired.is_ok();
    drop(acquired);
    verify_released(weak);
    assert!(
        !published && !accepted,
        "an in-flight spawn published after cleanup completed"
    );
}

#[test]
fn shutdown_seals_inflight_creation_and_all_later_acquisitions() {
    let (_dir, cwd) = root();
    let manager = Arc::new(AdapterConnectionManager::default());
    let conn = spawn(&manager, &cwd, "normal");
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    let next = spawn(&manager, &cwd, "normal");
    assert!(conn.is_exited());
    assert_ne!(conn.generation(), next.generation());
    let (_second, other) = root();
    let m = Arc::clone(&manager);
    let (tx, rx) = mpsc::channel();
    HANDOFF.set(Some(Box::new(move |conn| {
        tx.send(Arc::downgrade(conn)).unwrap();
        m.begin_shutdown();
    })));
    for root in [other.clone(), cwd.clone(), other] {
        let err = manager
            .get_or_spawn("test-lifecycle", &config("normal"), root, false, false)
            .err()
            .unwrap();
        assert!(matches!(
            err.downcast_ref::<AcpConnectionUnavailable>(),
            Some(AcpConnectionUnavailable::Draining)
        ));
    }
    verify_released(rx.try_recv().unwrap());
    assert!(manager.creation_gate.lock().unwrap().in_flight.is_empty());
    assert_eq!(manager.connections.lock().unwrap().len(), 1);
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(next.is_exited());
}

#[test]
fn single_attempt_stop_keeps_shared_transport_available() {
    let (_dir, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "normal");
    let primary = conn.register_session_event_pump("s");
    bind(&manager, &conn, &cwd, primary.route_generation());
    let other = cwd.join("other");
    fs::create_dir(&other).unwrap();
    let retained = conn.register_session_event_pump("retained");
    manager.register_attempt_session(
        &other,
        conn.key.clone().unwrap(),
        conn.generation(),
        "retained".into(),
        retained.route_generation(),
    );
    assert!(manager.cancel_attempt_prompt(&cwd).unwrap());
    until(|| cwd.join("cancel").exists());
    assert!(!cwd.join("close").exists());
    assert!(
        manager
            .close_attempt_session_bounded(&cwd, CLOSE_BUDGET)
            .unwrap()
    );
    assert!(!conn.is_exited());
    assert_eq!(
        manager.attempt_session(&other).unwrap().route_generation,
        retained.route_generation()
    );
    assert!(
        !conn
            .session_route_watermark("retained")
            .unwrap()
            .is_closed()
    );
    let ping = conn
        .begin_request("fixture/ping", json!({"sessionId":"retained"}))
        .unwrap();
    assert!(
        ping.recv_timeout(CLOSE_BUDGET)
            .unwrap()
            .get("result")
            .is_some()
    );
    manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
    assert!(conn.is_exited());
}

#[test]
fn close_all_isolates_protocol_failures() {
    let manager = AdapterConnectionManager::default();
    let roots = [root(), root(), root(), root()];
    let connections: Vec<_> = roots
        .iter()
        .map(|(_, cwd)| {
            let conn = spawn(&manager, cwd, "reject-close");
            bind(&manager, &conn, cwd, 1);
            conn
        })
        .collect();
    let started = Instant::now();
    let error = manager
        .close_all_connections_bounded(CLOSE_BUDGET)
        .unwrap_err();
    let closed = connections.iter().filter(|conn| conn.is_exited()).count();
    let contacted = roots
        .iter()
        .filter(|(_, cwd)| cwd.join("close").exists())
        .count();
    eprintln!(
        "G=4 S=4 closed={closed} contacted={contacted} elapsed={:?}",
        started.elapsed()
    );
    for conn in &connections {
        if !conn.is_exited() {
            conn.shutdown(AdapterShutdownReason::AllConnectionsClose);
        }
    }
    assert!(error.to_string().contains("fixture rejection"));
    assert_eq!((closed, contacted), (roots.len(), roots.len()));
}

#[test]
fn close_all_does_not_restart_timeout_for_each_session() {
    let manager = AdapterConnectionManager::default();
    let (_dir, cwd) = root();
    let conn = spawn(&manager, &cwd, "no-response");
    for id in ["one", "two", "three", "four"] {
        let attempt = cwd.join(id);
        fs::create_dir(&attempt).unwrap();
        manager.register_attempt_session(
            &attempt,
            conn.key.clone().unwrap(),
            conn.generation(),
            id.into(),
            1,
        );
    }
    let started = Instant::now();
    let result = manager.close_all_connections_bounded(CLOSE_BUDGET);
    let manager_elapsed = started.elapsed();
    let exited_on_return = conn.is_exited();
    let requests = fs::read_dir(&cwd)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("requested-")
        })
        .count();
    eprintln!(
        "G=1 S=4 unresponsive requests={requests} manager_elapsed={manager_elapsed:?} \
         exited_on_return={exited_on_return} result={result:?} elapsed={:?}",
        started.elapsed()
    );
    assert!(conn.is_exited());
    assert!(result.is_err());
    // The first request consumed the only deadline. Nothing else may start.
    assert_eq!(requests, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn batch5_unreadable_stat_does_not_leave_acp_readers_pinned() {
    let (_root, cwd) = root();
    let manager = AdapterConnectionManager::default();
    let conn = spawn(&manager, &cwd, "orphan-with-pipes");
    let weak = Arc::downgrade(&conn);
    let pid = conn.pid();
    until(|| conn.child.lock().unwrap().fixture_leader_exited());
    assert!(!conn.is_transport_closed());
    let fake = tempfile::tempdir().unwrap();
    let bad_stat = fake.path().join("1/stat");
    fs::create_dir_all(&bad_stat).unwrap();
    let expected = fs::read(bad_stat).unwrap_err().kind();
    crate::process::FIXTURE_PROC.set(Some(fake.path().to_owned()));
    let result = conn.child.lock().unwrap().terminate(CLOSE_BUDGET);
    crate::process::FIXTURE_PROC.set(None);
    let requests = crate::process::take_fixture_termination_requests();
    if requests.is_empty() {
        // Reclaim the fixture even if escalation regresses.
        conn.child.lock().unwrap().force_kill().unwrap();
    }
    until(|| conn.is_transport_closed());
    let status = conn
        .child
        .lock()
        .unwrap()
        .wait_timeout(CLOSE_BUDGET)
        .unwrap();
    drop(conn);
    drop(manager);
    verify_released(weak);
    // SAFETY: WNOHANG only queries the fixture's original child.
    let waited = unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) };
    let errno = std::io::Error::last_os_error().raw_os_error();
    assert_eq!(result.unwrap_err().kind(), expected);
    assert_eq!(requests, [pid]);
    assert!(status.is_some());
    assert_eq!((waited, errno), (-1, Some(libc::ECHILD)));
}

#[test]
fn batch5_provider_shutdown_submits_all_targets_before_first_poll() {
    // No protocol phase. Hold every target on stdin for the entire barrier,
    // independent of how long it takes the machine to spawn 32 processes.
    let command = crate::process::waiting_command();
    let adapter = AcpAdapterConfig {
        command: command.get_program().to_string_lossy().into_owned(),
        args: command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
        display_name: "Waiting fixture".into(),
        env: Default::default(),
    };
    let mut polls = Vec::new();
    for count in [1, 4, 32] {
        let manager = AdapterConnectionManager::default();
        let (_dir, other) = root();
        let outside = manager
            .get_or_spawn("outside", &adapter, other, false, false)
            .unwrap();
        let roots: Vec<_> = (0..count).map(|_| root()).collect();
        let targets: Vec<_> = roots
            .iter()
            .map(|(_, cwd)| {
                manager
                    .get_or_spawn("test-lifecycle", &adapter, cwd.clone(), false, false)
                    .unwrap()
            })
            .collect();
        assert!(
            targets
                .iter()
                .all(|conn| !conn.is_transport_closed() && !conn.is_exited())
        );
        assert!(!outside.is_transport_closed() && !outside.is_exited());
        let mut expected: Vec<_> = targets.iter().map(|conn| conn.pid()).collect();
        expected.sort_unstable();
        crate::process::take_fixture_termination_trace();
        let started = Instant::now();
        let result = manager.close_provider_connections_bounded("test-lifecycle", CLOSE_BUDGET);
        let elapsed = started.elapsed();
        let mut trace = crate::process::take_fixture_termination_trace();
        trace.requests.sort_unstable();
        let isolated = !outside.is_transport_closed() && !outside.is_exited();
        let closed = targets.iter().filter(|conn| conn.is_exited()).count();
        manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
        let last = trace.last_submission.unwrap().duration_since(started);
        eprintln!(
            "G={count} first_poll_after={:?} proc_scans={} last_submission={last:?} remaining={:?} elapsed={elapsed:?}",
            trace.first_poll_after,
            trace.proc_scans,
            CLOSE_BUDGET.saturating_sub(elapsed),
        );
        assert_eq!(result.unwrap(), ConnectionCloseOutcome::Confirmed);
        assert_eq!(trace.requests, expected);
        assert_eq!(closed, count);
        assert!(
            isolated,
            "provider-scoped close touched the bystander: transport_closed={} status={:?}",
            outside.is_transport_closed(),
            outside
                .child
                .lock()
                .ok()
                .and_then(|child| child.confirmed_status()),
        );
        assert!(last < CLOSE_BUDGET);
        polls.push(trace.first_poll_after);
    }
    assert_eq!(polls, [Some(1), Some(4), Some(32)]);
}

#[test]
fn batch5_zero_budget_submits_without_polling_targets() {
    let manager = AdapterConnectionManager::default();
    let (_dir, cwd) = root();
    let conn = spawn(&manager, &cwd, "normal");
    crate::process::take_fixture_termination_trace();
    let result = manager.close_all_connections_bounded(Duration::ZERO);
    let trace = crate::process::take_fixture_termination_trace();
    let status = conn
        .child
        .lock()
        .unwrap()
        .wait_timeout(CLOSE_BUDGET)
        .unwrap();
    assert!(status.is_some());
    assert_eq!(trace.requests, [conn.pid()]);
    assert_eq!(trace.first_poll_after, None);
    assert_eq!(trace.proc_scans, 0);
    assert_eq!(
        result.unwrap(),
        ConnectionCloseOutcome::Submitted { pending_groups: 1 }
    );
}

#[cfg(windows)]
mod windows {
    use super::*;
    use fs2::FileExt;
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessHandleCount(process: *mut c_void, count: *mut u32) -> i32;
        fn GetStdHandle(kind: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub(super) fn close_stdout() {
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        // SAFETY: only the disposable child process closes its own stdout.
        assert_ne!(unsafe { CloseHandle(GetStdHandle(STD_OUTPUT_HANDLE)) }, 0);
    }

    #[test]
    fn stdout_eof_is_not_a_process_exit() {
        let (_dir, cwd) = root();
        let manager = AdapterConnectionManager::default();
        let conn = spawn(&manager, &cwd, "stdout-closed");
        let weak = Arc::downgrade(&conn);
        until(|| conn.is_transport_closed());
        manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
        assert!(conn.is_exited());
        drop(conn);
        verify_released(weak);
    }

    fn handles() -> u32 {
        let mut count = 0;
        // SAFETY: pseudo-handle for the running process; count points to writable storage.
        assert_ne!(
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
            0
        );
        count
    }

    #[test]
    #[ignore = "isolated peak resource measurement, run serially"]
    fn mixed_shutdown_benchmark() {
        let mut samples = Vec::new();
        for groups in [1, 4, 32] {
            let baseline = handles();
            let manager = AdapterConnectionManager::default();
            let roots: Vec<_> = (0..groups).map(|_| root()).collect();
            let connections: Vec<_> = roots
                .iter()
                .enumerate()
                .map(|(i, (_, cwd))| {
                    let mode = match i {
                        0 => "reject-close",
                        1 => "no-response",
                        _ => "normal",
                    };
                    let conn = spawn(&manager, cwd, mode);
                    bind(&manager, &conn, cwd, 1);
                    conn
                })
                .collect();
            let live_before_close = connections
                .iter()
                .filter(|conn| !conn.is_transport_closed() && !conn.is_exited())
                .count();
            let peak = handles();
            let started = Instant::now();
            let result = manager.close_all_connections_bounded(CLOSE_BUDGET);
            let elapsed = started.elapsed();
            let closed = connections.iter().filter(|conn| conn.is_exited()).count();
            let contacted = roots
                .iter()
                .filter(|(_, cwd)| cwd.join("close").exists())
                .count();
            let retained = manager.connections.lock().unwrap().len();
            // Capture failures before dropping pool references. Even when old
            // code short-circuits, reclaim every fixture with its original handle.
            drop(manager);
            for conn in connections {
                let weak = Arc::downgrade(&conn);
                if !conn.is_exited() {
                    conn.shutdown(AdapterShutdownReason::AllConnectionsClose);
                }
                drop(conn);
                verify_released(weak);
            }
            let after = handles();
            eprintln!(
                "G={groups} S={groups} live={live_before_close} handles={baseline}/{peak}/{after} closed={closed} contacted={contacted} retained={retained} elapsed={elapsed:?}"
            );
            assert_eq!(
                groups, live_before_close,
                "all adapters must be active at barrier"
            );
            samples.push((
                groups, result, closed, contacted, retained, elapsed, baseline, after,
            ));
        }
        for (groups, result, closed, contacted, retained, elapsed, baseline, after) in samples {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("fixture rejection")
            );
            assert_eq!(retained, 0);
            assert_eq!((closed, contacted), (groups, groups));
            assert!(elapsed <= CLOSE_BUDGET);
            assert!(after <= baseline + 4);
        }
    }

    pub(super) fn run_tree(mode: &str) {
        let lease = fs::File::create(format!("{mode}.lock")).unwrap();
        FileExt::lock_exclusive(&lease).unwrap();
        let child = match mode {
            "tree-parent" | "tree-orphan" => Some("tree-child"),
            "tree-child" => Some("tree-grandchild"),
            _ => None,
        };
        let _descendant = child.map(|mode| {
            crate::process::background_command(std::env::current_exe().unwrap())
                .args(ADAPTER_ARGS)
                .env(FIXTURE_MODE, mode)
                .spawn()
                .unwrap()
        });
        if let Some(child) = child {
            until(|| std::path::Path::new(&format!("{child}.ready")).exists());
        }
        fs::write(format!("{mode}.ready"), b"").unwrap();
        if matches!(mode, "tree-parent" | "tree-orphan") {
            fs::write("ready", std::process::id().to_string()).unwrap();
        }
        if mode != "tree-orphan" {
            // Child and grandchild keep the inherited stdout/stderr pipes open.
            std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        }
    }

    fn holds_lease(cwd: &Utf8Path, mode: &str) -> bool {
        let file = fs::File::open(cwd.join(format!("{mode}.lock"))).unwrap();
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => false,
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => true,
            Err(e) => panic!("cannot verify fixture lease: {e}"),
        }
    }

    fn close_tree(mode: &str) -> Duration {
        let (_dir, cwd) = root();
        let manager = AdapterConnectionManager::default();
        let conn = spawn(&manager, &cwd, mode);
        let weak = Arc::downgrade(&conn);
        if mode == "tree-orphan" {
            // Dropping the temporary lock precedes actual OS process exit.
            until(|| conn.child.lock().unwrap().fixture_leader_exited());
            assert!(!holds_lease(&cwd, mode));
        } else {
            assert!(holds_lease(&cwd, mode));
        }
        assert!(holds_lease(&cwd, "tree-child"));
        assert!(holds_lease(&cwd, "tree-grandchild"));
        assert!(
            !conn.is_transport_closed(),
            "descendants still own the pipe"
        );
        let start = Instant::now();
        manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
        let kill_time = start.elapsed();
        drop(conn);
        verify_released(weak);
        until(|| {
            [mode, "tree-child", "tree-grandchild"]
                .iter()
                .all(|name| !holds_lease(&cwd, name))
        });
        eprintln!(
            "{mode} termination={kill_time:?} known_tree_and_pipes_released={:?}",
            start.elapsed()
        );
        start.elapsed()
    }

    #[test]
    fn owned_job_closes_descendants_even_after_parent_exit() {
        for mode in ["tree-parent", "tree-orphan"] {
            assert!(close_tree(mode) < CLOSE_BUDGET);
        }
    }

    #[test]
    fn parent_exit_alone_does_not_confirm_job_exit() {
        let (_dir, cwd) = root();
        let manager = AdapterConnectionManager::default();
        let conn = spawn(&manager, &cwd, "tree-orphan");
        until(|| conn.child.lock().unwrap().fixture_leader_exited());
        let status = conn.child.lock().unwrap().try_wait().unwrap();
        assert!(holds_lease(&cwd, "tree-child"));
        assert!(holds_lease(&cwd, "tree-grandchild"));
        assert!(!conn.is_transport_closed());
        manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
        until(|| !holds_lease(&cwd, "tree-child") && !holds_lease(&cwd, "tree-grandchild"));
        assert!(
            status.is_none(),
            "managed group reported exit while both descendants still held their leases"
        );
    }

    #[test]
    fn original_job_is_reachable_while_reply_is_blocked() {
        let (_dir, cwd) = root();
        let manager = AdapterConnectionManager::default();
        let conn = spawn(&manager, &cwd, "reply");
        until(|| cwd.join("backpressure").exists());
        assert!(conn.stdin.lock().is_none());
        let start = Instant::now();
        conn.child.try_lock().unwrap().force_kill().unwrap();
        let elapsed = start.elapsed();
        eprintln!("blocked reply original Job termination={elapsed:?}");
        manager.close_all_connections_bounded(CLOSE_BUDGET).unwrap();
        assert!(conn.is_exited());
        assert!(elapsed < CLOSE_BUDGET);
    }

    #[test]
    #[ignore = "isolated resource benchmark, run serially"]
    fn reclamation_stress() {
        const ROUNDS: usize = 100;
        wait_then_drop_releases_readers_and_stdin();
        let baseline = handles();
        let mut peak = baseline;
        for _ in 0..ROUNDS {
            wait_then_drop_releases_readers_and_stdin();
            failed_second_reader_rolls_back_the_first_reader_and_process();
            doctor_reaps_on_pid_write_failure();
            doctor_reaps_on_timeline_open_failure();
            doctor_reaps_on_timeline_validation_failure();
            stdout_eof_is_not_a_process_exit();
            close_all_isolates_protocol_failures();
            owned_job_closes_descendants_even_after_parent_exit();
            peak = peak.max(handles());
        }
        let final_count = handles();
        eprintln!(
            "rounds={ROUNDS} handles_base={baseline} post_round_peak={peak} final={final_count}"
        );
        assert!(final_count <= baseline + 4, "persistent handle growth");
    }
}
