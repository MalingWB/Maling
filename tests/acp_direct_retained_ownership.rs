//! Exercise real Direct consumers and exclusive probes against the same
//! synthetic transport, including stalled writes and foreign maintenance.
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::{
    acp::{
        branches::initialize_standalone_agent_timeline_storage,
        client::{self, AcpRuntimePolicy, DirectBackgroundControl},
        connection::{AdapterConnectionManager, AdapterConnectionOutcome},
        events::{self, AcpLatestTurnStatus, AcpPromptSubmission, AcpTurnExecutionClaim},
        evidence,
        ownership::{self, AttemptLease},
        permission,
        retention::DirectSessionRegistration,
        timeline::maintenance::{self, LogKind, LogTarget},
    },
    config::{AcpAdapterConfig, DesktopLanguage},
    domain::{SessionMode, TurnControlMode},
    process::background_command,
    provider::{ConversationPromptInput, PromptBundle, PromptVisibility, RuntimeControlIntent},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const FIXTURE: &str = "GOLD_BAND_DIRECT_LEASE_FIXTURE";
const PROVIDER: &str = "direct-lease-fixture";
const SESSION: &str = "retained";
const TURN: &str = "foreground";
const WATCHDOG: Duration = Duration::from_secs(10);
const PRESSURE: &str = "GOLD_BAND_ACP_PRESSURE";
// Larger than the OS pipe buffer, yet cheap to serialize in debug builds.
const LARGE_ID: usize = 256 * 1024;

fn until(ready: impl Fn() -> bool) {
    let deadline = Instant::now() + WATCHDOG;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "Direct fixture barrier timed out"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "synthetic ACP adapter started by the owner"]
fn retained_adapter() {
    if std::env::var(FIXTURE).as_deref() != Ok("adapter") {
        return;
    }
    let pressure = std::env::var(PRESSURE).unwrap_or_default();
    let ownership = fs::File::create_new("adapter.lock").unwrap();
    ownership.lock().unwrap();
    let mut stdin = std::io::stdin().lock();
    println!();
    loop {
        let mut line = String::new();
        if stdin.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let frame: Value = serde_json::from_str(&line).unwrap();
        let send_background = |message: &str, text: &str| {
            println!(
                "{}",
                json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId": result_session_id(&pressure), "update":{"sessionUpdate":"agent_message_chunk",
                        "messageId":message,"content":{"type":"text","text":text}}
                }})
            );
            std::io::stdout().flush().unwrap();
        };
        if frame.get("method").is_none() {
            if frame["id"] == "permission" {
                assert_eq!(
                    frame["result"]["outcome"]["optionId"]
                        .as_str()
                        .unwrap()
                        .len(),
                    LARGE_ID
                );
                if std::path::Path::new("check-listener").exists() {
                    send_background("background", "late output");
                }
            } else {
                assert_eq!(pressure, "writer");
                assert_eq!(frame["id"].as_str().unwrap().len(), LARGE_ID);
            }
            continue;
        }
        let method = frame["method"].as_str().unwrap();
        if method == "session/cancel" {
            fs::write("stopped", []).unwrap();
            continue;
        }
        let Some(id) = frame.get("id") else { continue };
        let result = match method {
            "initialize" if pressure == "reader-no-close" => {
                json!({"protocolVersion":1,"agentCapabilities":{}})
            }
            "initialize" => {
                json!({"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"close":{}}}})
            }
            "session/new" => json!({"sessionId":result_session_id(&pressure)}),
            "session/prompt" => json!({"stopReason":"end_turn"}),
            "session/close" if frame["params"]["sessionId"] == "second" => {
                fs::write("second-closed", []).unwrap();
                json!({})
            }
            "session/close" if frame["params"]["sessionId"] == SESSION => {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open("closes")
                    .unwrap()
                    .write_all(b"+")
                    .unwrap();
                if pressure == "reader-sweep" {
                    until(|| std::path::Path::new("release").exists());
                }
                if pressure == "close-drain" {
                    send_background("background", "late output");
                    send_background("tail", "last frame");
                }
                json!({})
            }
            "session/delete" | "session/close"
                if matches!(pressure.as_str(), "close" | "healthy" | "doctor") =>
            {
                assert_eq!(
                    frame["params"]["sessionId"].as_str().unwrap().len(),
                    LARGE_ID
                );
                fs::write("received", method).unwrap();
                json!({})
            }
            _ => json!({}),
        };
        println!("{}", json!({"jsonrpc":"2.0","id":id,"result":result}));
        std::io::stdout().flush().unwrap();
        if method == "session/close" && std::path::Path::new("simulate-eof").exists() {
            until(|| std::path::Path::new("exit-now").exists());
            return;
        }
        if method == "session/prompt"
            && pressure == "permission"
            && std::path::Path::new("backpressure").exists()
        {
            fs::write("follow-up", []).unwrap();
            continue;
        }
        if method == "session/prompt"
            && (pressure.is_empty() || pressure == "stop" || pressure.starts_with("reader"))
        {
            until(|| std::path::Path::new("continue").exists());
            send_background("background", "late output");
        }
        if method == "session/prompt" && pressure == "permission" {
            until(|| std::path::Path::new("continue").exists());
            println!(
                "{}",
                json!({
                    "jsonrpc":"2.0","method":"session/request_permission","id":"permission",
                    "params":{"sessionId":SESSION,"toolCall":{"toolCallId":"background","title":"test"},
                        "options":[{"kind":"allow_once","name":"allow","optionId":"x".repeat(LARGE_ID)}]}
                })
            );
            std::io::stdout().flush().unwrap();
        }
        if method == "session/new" && pressure == "writer" {
            // The stdout reader must send this reply while Doctor is still
            // discovering commands, taking the only writer before cleanup.
            println!(
                "{}",
                json!({"jsonrpc":"2.0","method":"fixture/unsupported","id":"x".repeat(LARGE_ID)})
            );
            std::io::stdout().flush().unwrap();
        }
        if (method == "session/new" && matches!(pressure.as_str(), "writer" | "doctor"))
            || (method == "session/prompt"
                && matches!(pressure.as_str(), "close" | "permission" | "stop"))
        {
            // The first chunk proves a real write has begun. Leave the rest in the pipe
            // until the parent has observed the result (or rescued a stuck test).
            let first = stdin.fill_buf().unwrap();
            assert_eq!(first.first(), Some(&b'{'));
            if pressure == "writer" {
                assert!(
                    first.windows(24).any(|w| w == b"xxxxxxxxxxxxxxxxxxxxxxxx"),
                    "reader reply did not acquire stdin"
                );
            }
            fs::write("backpressure", []).unwrap();
            let rescue = Instant::now() + WATCHDOG * 2;
            while !std::path::Path::new("release").exists() {
                assert!(Instant::now() < rescue);
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn result_session_id(pressure: &str) -> String {
    if matches!(pressure, "doctor" | "close" | "healthy" | "stop") {
        "s".repeat(LARGE_ID)
    } else {
        SESSION.to_owned()
    }
}

fn observe(dir: &Utf8Path, phase: &str) {
    let mut child = background_command(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "retained_observer", "--nocapture"])
        .env(FIXTURE, phase)
        .env("GOLD_BAND_HOME", dir)
        .current_dir(dir)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + WATCHDOG;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                status.success() && dir.join(phase).exists(),
                "observer failed during {phase}"
            );
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("observer stalled during {phase}");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "foreign writer and maintenance observer"]
fn retained_observer() {
    let Ok(phase) = std::env::var(FIXTURE) else {
        return;
    };
    let root = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    let dir = root.join("attempt");
    let snapshot = dir.join("acp.snapshot.json");
    let header = events::read_lifecycle_header_snapshot(&snapshot)
        .unwrap()
        .unwrap();
    assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Completed);
    assert_eq!(header.turn_id.as_deref(), Some(TURN));
    assert!(
        events::reconcile_orphaned_session_turn(&snapshot)
            .unwrap()
            .is_none()
    );
    let unrelated = root.join("other");
    drop(AttemptLease::try_write(&unrelated).unwrap());
    drop(AttemptLease::try_maintenance(&unrelated).unwrap());
    match phase.as_str() {
        "retained" => {
            assert!(AttemptLease::try_maintenance(&dir).is_err_and(|e| ownership::is_busy(&e)));
            assert!(AttemptLease::try_write(&dir).is_err_and(|e| ownership::is_busy(&e)));
            let control: DirectBackgroundControl =
                serde_json::from_slice(&fs::read(root.join("control.json")).unwrap()).unwrap();
            let start = Instant::now();
            let result = client::cancel_retained_direct_session(&dir, &control, Some(TURN));
            assert!(start.elapsed() < Duration::from_secs(1));
            assert!(result.is_err_and(|e| ownership::is_busy(&e)));
            assert!(!root.join("stopped").exists());
        }
        "released" => {
            let lease = AttemptLease::try_maintenance(&dir).unwrap();
            let scope = ownership::scope_digest("project", None, &dir, "root").unwrap();
            let target = LogTarget {
                lease: &lease,
                scope_digest: &scope,
                branch_id: "root",
                kind: LogKind::Timeline,
            };
            let view = maintenance::inspect(
                &target,
                |cancel| evidence::collect(&lease, LogKind::Timeline, cancel),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(view.retained_records > 0);
            assert_eq!(view.damage_bytes, 0);
            assert!(!view.can_repair);
        }
        _ => panic!("unknown phase"),
    }
    assert_eq!(
        events::read_lifecycle_header_snapshot(&snapshot).unwrap(),
        Some(header)
    );
    fs::File::create_new(root.join(phase)).unwrap();
}

fn adapter_config(pressure: &str) -> AcpAdapterConfig {
    AcpAdapterConfig {
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: ["--ignored", "--exact", "retained_adapter", "--nocapture"]
            .map(str::to_owned)
            .into(),
        display_name: "Fixture".into(),
        env: [
            (FIXTURE.into(), "adapter".into()),
            (PRESSURE.into(), pressure.into()),
        ]
        .into(),
    }
}

fn retain_direct(cwd: &Utf8Path, provider: &str, pressure: &str) -> Utf8PathBuf {
    retain_with_policy(cwd, provider, pressure, AcpRuntimePolicy::default())
}

fn retain_with_policy(
    cwd: &Utf8Path,
    provider: &str,
    pressure: &str,
    policy: AcpRuntimePolicy,
) -> Utf8PathBuf {
    let dir = cwd.join("attempt");
    initialize_standalone_agent_timeline_storage(&dir).unwrap();
    run_direct_turn(cwd, provider, pressure, policy, TURN).unwrap();
    assert!(client::prompt_activity(&dir).is_none());
    dir
}

fn run_direct_turn(
    cwd: &Utf8Path,
    provider: &str,
    pressure: &str,
    policy: AcpRuntimePolicy,
    turn: &str,
) -> anyhow::Result<()> {
    let dir = cwd.join("attempt");
    let submission = AcpPromptSubmission {
        turn_id: turn.into(),
        operation_id: format!("operation-{turn}"),
        adapter_id: provider.into(),
        adapter_display_name: "Fixture".into(),
        cwd: cwd.to_string(),
        input: ConversationPromptInput {
            context_connections: vec![],
            display_text: "test".into(),
            quotes: vec![],
            role: None,
            workspace_files: vec![],
        },
        attachment_paths: vec![],
        admitted_at: events::current_timestamp(),
    };
    let AcpTurnExecutionClaim::Claimed(owner) =
        events::admit_session_turn_for_execution(&dir.join("acp.snapshot.json"), &submission)
            .unwrap()
    else {
        panic!("missing owner")
    };
    client::register_direct_session(
        &dir,
        DirectSessionRegistration {
            project_id: "project".into(),
            task_id: provider.into(),
            resident: true,
            background_stop_grace: WATCHDOG,
            live_update: match pressure {
                "close-drain" => {
                    let root = cwd.to_owned();
                    Some(Arc::new(move |event, _| {
                        if event.content.as_deref() == Some("late output") {
                            fs::write(root.join("draining"), [])?;
                            until(|| root.join("release").exists());
                        }
                        Ok(())
                    }))
                }
                #[cfg(not(windows))]
                mode if mode.starts_with("reader") => {
                    Some(Arc::new(|_, _| anyhow::bail!("fixture consumer failed")))
                }
                _ => None,
            },
        },
    );
    let config = adapter_config(pressure);
    let prompt = PromptBundle {
        delivery: None,
        commit_origin_prompt: None,
        system_prompt: String::new(),
        user_prompt: submission.input.display_text,
        display_text: None,
        display_audit: String::new(),
        quotes: vec![],
        role: None,
        prompt_id: Some(turn.into()),
        visibility: PromptVisibility::Visible,
        hidden_reason: None,
        turn_control_mode: TurnControlMode::NonRuntimeControlled,
        runtime_control_intent: RuntimeControlIntent::Unchanged,
        runtime_control_transition_id: None,
        runtime_control_source_transition_id: None,
        runtime_control_transition_cause: None,
        attachment_metas: vec![],
        content_blocks: vec![],
        scheduled_trigger: None,
        workspace_files: vec![],
        language: DesktopLanguage::En,
    };
    client::run_prompt(
        provider,
        &config,
        cwd.to_owned(),
        cwd.to_owned(),
        dir.clone(),
        &prompt,
        if turn == TURN {
            SessionMode::New
        } else {
            SessionMode::Continue
        },
        None,
        false,
        None,
        Default::default(),
        (turn != TURN).then(|| json!({"acpSessionId": SESSION})),
        false,
        false,
        false,
        1_000_000,
        500_000,
        policy,
        owner,
        None,
        &[],
        None,
        None,
        None,
    )?;
    Ok(())
}

#[test]
fn retained_direct_route_excludes_foreign_maintenance_until_close() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let dir = retain_direct(cwd, PROVIDER, "");
    fs::write(cwd.join("continue"), []).unwrap();
    // The reader restores its runtime between end_turn and the first late
    // update. It may never advertise a new foreground prompt during hand-off.
    let deadline = Instant::now() + WATCHDOG;
    let mut foreground = None;
    while client::direct_background_control(&dir).is_none() {
        foreground = foreground.or_else(|| client::prompt_activity(&dir));
        assert!(Instant::now() < deadline, "missing background frame");
        thread::yield_now();
    }
    let control = client::direct_background_control(&dir).unwrap();
    fs::write(
        cwd.join("control.json"),
        serde_json::to_vec(&control).unwrap(),
    )
    .unwrap();
    observe(cwd, "retained");
    assert!(client::cancel_retained_direct_session(&dir, &control, Some(TURN)).unwrap());
    until(|| cwd.join("stopped").exists());
    client::close_direct_conversation("project", PROVIDER).unwrap();
    client::close_provider_connections_bounded(PROVIDER).unwrap();
    observe(cwd, "released");
    assert_eq!(foreground, None, "retained reader published a fresh prompt");
}

fn adapter_exited(cwd: &Utf8Path) -> bool {
    fs::File::options()
        .read(true)
        .write(true)
        .open(cwd.join("adapter.lock"))
        .unwrap()
        .try_lock()
        .is_ok()
}

#[test]
fn doctor_cleanup_deadline_covers_pipe_write() {
    run_isolated("isolated_doctor", "doctor");
}

#[test]
fn doctor_cleanup_deadline_covers_waiting_for_an_existing_writer() {
    run_isolated("isolated_doctor", "writer");
}

fn run_isolated(entry: &str, pressure: &str) {
    // Isolate user storage and the process-wide sweep policy.
    let temp = tempfile::tempdir().unwrap();
    let status = background_command(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", entry, "--nocapture"])
        .env(FIXTURE, entry)
        .env(PRESSURE, pressure)
        .env("GOLD_BAND_HOME", temp.path())
        .current_dir(temp.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(temp.path().join("passed").exists());
}

#[test]
fn stalled_retained_close_does_not_starve_other_sweep_candidates() {
    run_isolated("isolated_sweep", "close");
}

#[test]
#[ignore = "runs with a private retention sweep"]
fn isolated_sweep() {
    if std::env::var(FIXTURE).as_deref() != Ok("isolated_sweep") {
        return;
    }
    let root = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    let policy = AcpRuntimePolicy {
        session_sweep_interval: Duration::from_millis(50),
        foreground_lease_ttl: Duration::ZERO,
        session_idle_ttl: Duration::ZERO,
        ..AcpRuntimePolicy::default()
    };
    let slow = root.join("slow");
    let fast = root.join("fast");
    fs::create_dir(&slow).unwrap();
    fs::create_dir(&fast).unwrap();
    let slow_dir = retain_with_policy(&slow, "slow", "close", policy);
    let fast_dir = retain_with_policy(&fast, "fast", "healthy", policy);
    client::set_direct_session_resident("project", "slow", false);
    until(|| slow.join("backpressure").exists());
    client::set_direct_session_resident("project", "fast", false);
    let deadline = Instant::now() + WATCHDOG;
    while !fast.join("received").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let advanced = fast.join("received").exists() && !slow.join("received").exists();
    client::set_direct_session_resident("project", "slow", true);
    fs::write(slow.join("release"), []).unwrap();
    until(|| slow.join("received").exists());
    client::close_provider_connections_bounded("slow").unwrap();
    client::close_provider_connections_bounded("fast").unwrap();
    assert!(advanced, "a single blocked writer stopped the entire sweep");
    assert!(adapter_exited(&slow) && adapter_exited(&fast));
    drop(AttemptLease::try_maintenance(&slow_dir).unwrap());
    drop(AttemptLease::try_maintenance(&fast_dir).unwrap());
    fs::write("passed", []).unwrap();
}

#[test]
#[ignore = "runs only with an isolated Doctor home"]
fn isolated_doctor() {
    if std::env::var(FIXTURE).as_deref() != Ok("isolated_doctor") {
        return;
    }
    let cwd = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    let agent = "doctor-pressure".parse().unwrap();
    let paths = gold_band::storage::GoldBandPaths::new(cwd.clone());
    assert!(paths.doctor_acp_dir(&agent).starts_with(&cwd));
    let budget = Duration::from_secs(3);
    let (tx, rx) = mpsc::channel();
    let root = cwd.clone();
    let worker = thread::spawn(move || {
        let pressure = std::env::var(PRESSURE).unwrap();
        let result = client::doctor_with_deadline(
            &agent,
            &adapter_config(&pressure),
            root,
            false,
            false,
            client::DoctorDeadline::new(budget),
        );
        tx.send(result).unwrap();
    });
    let result = rx.recv_timeout(budget + Duration::from_secs(1));
    let on_time = result.is_ok();
    let released = on_time && adapter_exited(&cwd);
    fs::write("release", []).unwrap();
    worker.join().unwrap();
    let error = result
        .unwrap_or_else(|_| rx.recv_timeout(WATCHDOG).unwrap())
        .unwrap_err();
    assert!(
        cwd.join("backpressure").exists(),
        "Doctor did not reach cleanup: {error:#}"
    );
    assert!(
        on_time,
        "Doctor required the peer to resume reading the cleanup frame: {error:#}"
    );
    assert!(released, "Doctor returned before its adapter exited");
    let diagnostic = client::doctor_diagnostic_error(&error);
    assert_eq!(diagnostic.code, "acp.doctor-timeout");
    assert_eq!(diagnostic.params["method"], "session/delete");
    fs::write("passed", []).unwrap();
}

#[test]
fn doctor_cancellation_reclaims_adapter_during_cleanup_write() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let root = cwd.to_owned();
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    let attempt = cwd.join("doctor");
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = client::doctor_prepared_with_control(
            &"cancel-pressure".parse().unwrap(),
            &adapter_config("doctor"),
            root,
            attempt,
            Some(&|| signal.load(Ordering::Acquire)),
        );
        tx.send(result).unwrap();
    });
    until(|| cwd.join("backpressure").exists());
    cancelled.store(true, Ordering::Release);
    let result = rx.recv_timeout(Duration::from_secs(3));
    let on_time = result.is_ok();
    let released = on_time && adapter_exited(cwd);
    fs::write(cwd.join("release"), []).unwrap();
    worker.join().unwrap();
    let outcome = result.unwrap_or_else(|_| rx.recv_timeout(WATCHDOG).unwrap());
    assert!(on_time, "cancellation required the peer to resume reading");
    assert!(released);
    assert_eq!(
        client::doctor_diagnostic_error(&outcome.unwrap_err()).code,
        "setup.probe-cancelled"
    );
}

#[test]
fn batch5_direct_acknowledged_close_cannot_be_reused_or_reissued_after_drain_timeout() {
    check_acknowledged_close("direct-close-drain");
}

#[test]
fn frozen_direct_acknowledged_close_drains_after_eof() {
    check_acknowledged_close("direct-close-eof");
}

#[test]
fn frozen_direct_acknowledged_close_drains_once_during_provider_shutdown() {
    check_acknowledged_close("direct-close-batch");
}

#[test]
fn frozen_direct_acknowledged_close_drains_once_during_workspace_shutdown() {
    check_acknowledged_close("direct-close-workspace");
}

fn check_acknowledged_close(provider: &'static str) {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    if provider == "direct-close-eof" {
        fs::write(cwd.join("simulate-eof"), []).unwrap();
    }
    let dir = retain_direct(cwd, provider, "close-drain");
    let shared = AdapterConnectionManager::shared()
        .get_or_spawn_with_outcome(
            provider,
            &adapter_config("close-drain"),
            cwd.to_owned(),
            false,
            false,
        )
        .unwrap();
    assert_eq!(shared.outcome, AdapterConnectionOutcome::Reused);
    let connection = shared.connection.clone();
    drop(shared);
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        tx.send(client::close_direct_conversation("project", provider))
            .unwrap();
    });
    until(|| cwd.join("draining").exists());
    let first = rx.recv_timeout(Duration::from_secs(3));
    let reusable = client::renew_session_foreground_lease(&dir, Duration::ZERO);
    let busy = AttemptLease::try_maintenance(&dir).is_err_and(|err| ownership::is_busy(&err));
    let batch = match provider {
        "direct-close-batch" => Some(thread::spawn(move || {
            client::close_provider_connections_bounded(provider)
        })),
        "direct-close-workspace" => {
            let workspace = cwd.to_owned();
            Some(thread::spawn(move || {
                client::close_workspace_connections_bounded(&workspace)
            }))
        }
        _ => None,
    };
    if provider == "direct-close-eof" {
        fs::write(cwd.join("exit-now"), []).unwrap();
    }
    if batch.is_some() || provider == "direct-close-eof" {
        until(|| connection.is_transport_closed());
    }
    fs::write(cwd.join("release"), []).unwrap();
    if let Some(batch) = batch {
        batch.join().unwrap().unwrap();
    }
    worker.join().unwrap();
    let mut second = client::close_direct_conversation("project", provider);
    if second.as_ref().is_err_and(ownership::is_busy) {
        until(|| AttemptLease::try_maintenance(&dir).is_ok());
        second = client::close_direct_conversation("project", provider);
    }
    let closes = fs::read(cwd.join("closes")).unwrap();
    let items = events::load_timeline_items(&dir.join("acp.timeline.jsonl")).unwrap();
    client::close_provider_connections_bounded(provider).unwrap();
    assert!(matches!(first, Ok(Err(_))), "{first:?}");
    assert!(busy, "the last two frames still belonged to the reader");
    second.unwrap();
    assert_eq!(
        (reusable, closes.len()),
        (false, 1),
        "acknowledged sessions cannot be leased or closed twice"
    );
    assert!(
        items
            .iter()
            .any(|event| event.content.as_deref() == Some("last frame"))
    );
    drop(AttemptLease::try_maintenance(&dir).unwrap());
}

fn fail_retained_reader(cwd: &Utf8Path, dir: &Utf8Path) {
    // Keep the transport alive while the consumer fails a timeline append.
    #[cfg(windows)]
    let _gate = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(dir.join("acp.timeline.jsonl"))
            .unwrap()
    };
    fs::write(cwd.join("continue"), []).unwrap();
    until(|| {
        fs::read_to_string(dir.join("acp.diagnostics.jsonl"))
            .is_ok_and(|s| s.contains("acp.direct-consumer.failed"))
    });
    assert!(!adapter_exited(cwd));
}

#[test]
fn batch5_direct_failed_reader_closes_once_on_shared_transport() {
    check_failed_reader_close("reader");
}

#[test]
fn batch5_direct_failed_reader_preserves_replacement_route() {
    check_failed_reader_close("reader-replaced");
}

#[test]
fn batch5_direct_failed_reader_without_close_capability_waits_for_exclusive_transport() {
    check_failed_reader_close("reader-no-close");
}

#[test]
fn frozen_direct_exclusive_release_rejects_replaced_route() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-replaced-exclusive";
    let mode = "reader-no-close";
    let dir = retain_direct(cwd, provider, mode);
    let manager = AdapterConnectionManager::shared();
    let shared = manager
        .get_or_spawn(
            provider,
            &adapter_config(mode),
            cwd.to_owned(),
            false,
            false,
        )
        .unwrap();
    fail_retained_reader(cwd, &dir);
    until(|| AttemptLease::try_maintenance(&dir).is_ok());
    let connection = shared.clone();
    let replacement = connection.register_session_event_pump(SESSION);
    drop(shared);
    // No active borrowers remain. Only the route generation distinguishes the
    // replacement from the failed reader on this same process and session ID.
    let first = client::close_direct_conversation("project", provider);
    let retained = !connection.is_transport_closed()
        && connection
            .unregister_session_route_if_generation(SESSION, replacement.route_generation());
    client::close_provider_connections_bounded(provider).unwrap();
    until(|| adapter_exited(cwd));
    assert!(first.is_err());
    assert!(
        retained,
        "stale exclusive release terminated the replacement"
    );
}

fn check_failed_reader_close(mode: &str) {
    let provider = mode;
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let dir = retain_direct(cwd, provider, mode);
    let manager = AdapterConnectionManager::shared();
    let shared = manager
        .get_or_spawn_with_outcome(
            provider,
            &adapter_config(mode),
            cwd.to_owned(),
            false,
            false,
        )
        .unwrap();
    assert_eq!(shared.outcome, AdapterConnectionOutcome::Reused);
    let _peer = shared.connection.register_session_event_pump("second");
    fail_retained_reader(cwd, &dir);
    until(|| AttemptLease::try_maintenance(&dir).is_ok());
    let replacement =
        (mode == "reader-replaced").then(|| shared.connection.register_session_event_pump(SESSION));
    let first = client::close_direct_conversation("project", provider);
    assert!(!adapter_exited(cwd));
    shared
        .connection
        .close_session_bounded("second", WATCHDOG)
        .unwrap();
    assert!(cwd.join("second-closed").exists());
    if let Some(pump) = replacement {
        assert!(
            shared
                .connection
                .unregister_session_route_if_generation(SESSION, pump.route_generation())
        );
    }
    drop(shared);
    let second = client::close_direct_conversation("project", provider);
    let detached = manager.attempt_session(&dir).is_none();
    let closes = fs::read(cwd.join("closes")).unwrap_or_default();
    client::close_provider_connections_bounded(provider).unwrap();
    until(|| adapter_exited(cwd));
    match mode {
        "reader" => {
            first.unwrap();
            second.unwrap();
            assert!(detached);
            assert_eq!(closes, b"+");
        }
        "reader-no-close" => {
            assert!(first.is_err());
            second.unwrap();
            assert!(detached && closes.is_empty());
        }
        _ => assert!(closes.is_empty(), "stale recovery closed a new route"),
    }
}

#[test]
fn batch5_direct_failed_reader_sweep_serializes_with_delete() {
    run_isolated("isolated_reader_sweep", "reader-sweep");
}

#[test]
#[ignore = "runs with a private retention sweep"]
fn isolated_reader_sweep() {
    if std::env::var(FIXTURE).as_deref() != Ok("isolated_reader_sweep") {
        return;
    }
    let root = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    let policy = AcpRuntimePolicy {
        session_sweep_interval: Duration::from_millis(50),
        ..AcpRuntimePolicy::default()
    };
    let provider = "direct-reader-sweep";
    let dir = retain_with_policy(&root, provider, "reader-sweep", policy);
    fail_retained_reader(&root, &dir);
    until(|| root.join("closes").exists());
    let conflict = client::close_direct_conversation("project", provider);
    fs::write("release", []).unwrap();
    until(|| {
        AdapterConnectionManager::shared()
            .attempt_session(&dir)
            .is_none()
    });
    client::close_direct_conversation("project", provider).unwrap();
    client::close_provider_connections_bounded(provider).unwrap();
    assert!(conflict.is_err_and(|err| ownership::is_busy(&err)));
    assert_eq!(fs::read("closes").unwrap(), b"+");
    fs::write("passed", []).unwrap();
}

#[test]
fn retained_close_large_frame_completes_with_a_reading_peer() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-control";
    let dir = retain_direct(cwd, provider, "healthy");
    client::close_direct_conversation("project", provider).unwrap();
    assert_eq!(
        fs::read_to_string(cwd.join("received")).unwrap(),
        "session/close"
    );
    client::close_provider_connections_bounded(provider).unwrap();
    assert!(adapter_exited(cwd));
    drop(AttemptLease::try_maintenance(&dir).unwrap());
}

#[test]
fn retained_close_expires_while_writing_without_killing_shared_transport() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-close";
    let dir = retain_direct(cwd, provider, "close");
    let shared = AdapterConnectionManager::shared()
        .get_or_spawn_with_outcome(
            provider,
            &adapter_config("close"),
            cwd.to_owned(),
            false,
            false,
        )
        .unwrap();
    assert_eq!(shared.outcome, AdapterConnectionOutcome::Reused);
    let _other = shared.connection.register_session_event_pump("second");
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        tx.send(client::close_direct_conversation("project", provider))
            .unwrap();
    });
    until(|| cwd.join("backpressure").exists());
    let result = rx.recv_timeout(Duration::from_secs(3));
    let timed_out = matches!(result, Ok(Err(_)));
    let still_alive = !adapter_exited(cwd);
    let session = "s".repeat(LARGE_ID);
    let replacement = shared.connection.register_session_event_pump(&session);
    fs::write(cwd.join("release"), []).unwrap();
    worker.join().unwrap();
    until(|| cwd.join("received").exists());
    shared
        .connection
        .close_session_bounded("second", WATCHDOG)
        .unwrap();
    assert!(cwd.join("second-closed").exists());
    assert!(
        shared
            .connection
            .unregister_session_route_if_generation(&session, replacement.route_generation()),
        "late response removed the replacement route"
    );
    drop(shared);
    client::close_provider_connections_bounded(provider).unwrap();
    assert!(
        timed_out,
        "Direct session close required the peer to resume reading"
    );
    assert!(still_alive && adapter_exited(cwd));
    drop(AttemptLease::try_maintenance(&dir).unwrap());
}

#[test]
fn direct_delete_respects_a_manual_stop_in_flight() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-stop-delete";
    let dir = retain_direct(cwd, provider, "stop");
    fs::write(cwd.join("continue"), []).unwrap();
    until(|| client::direct_background_control(&dir).is_some());
    let control = client::direct_background_control(&dir).unwrap();
    let stopping = dir.clone();
    let stop = thread::spawn(move || {
        client::cancel_retained_direct_session(&stopping, &control, Some(TURN))
    });
    until(|| cwd.join("backpressure").exists());
    let (tx, rx) = mpsc::channel();
    let delete = thread::spawn(move || {
        tx.send(client::close_direct_conversation("project", provider))
            .unwrap();
    });
    let busy = rx.recv_timeout(Duration::from_secs(3));
    fs::write(cwd.join("release"), []).unwrap();
    assert!(stop.join().unwrap().unwrap());
    until(|| cwd.join("stopped").exists());
    delete.join().unwrap();
    client::close_direct_conversation("project", provider).unwrap();
    client::close_provider_connections_bounded(provider).unwrap();
    assert!(adapter_exited(cwd));
    drop(AttemptLease::try_maintenance(&dir).unwrap());
    assert!(
        matches!(busy, Ok(Err(ref err)) if ownership::is_busy(err)),
        "delete waited behind session/cancel: {busy:?}"
    );
}

fn stall_permission(cwd: &Utf8Path, provider: &str) -> Utf8PathBuf {
    let dir = retain_direct(cwd, provider, "permission");
    fs::write(cwd.join("continue"), []).unwrap();
    until(|| permission::pending_permission_file(&dir, "permission").exists());
    assert!(
        permission::write_permission_response_if_pending(
            &dir,
            "permission",
            Some("x".repeat(LARGE_ID)),
            false,
            events::current_timestamp(),
        )
        .unwrap()
    );
    until(|| cwd.join("backpressure").exists());
    dir
}

#[test]
fn direct_handoff_rejects_a_blocked_consumer_without_replaying_the_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-handoff";
    let dir = stall_permission(cwd, provider);
    fs::write(cwd.join("check-listener"), []).unwrap();
    assert!(client::direct_background_control(&dir).is_none());
    let (tx, rx) = mpsc::channel();
    let root = cwd.to_owned();
    let worker = thread::spawn(move || {
        tx.send(run_direct_turn(
            &root,
            provider,
            "permission",
            AcpRuntimePolicy::default(),
            "blocked",
        ))
        .unwrap();
    });
    let result = rx.recv_timeout(Duration::from_secs(3));
    let busy = matches!(result, Ok(Err(ref err)) if ownership::is_busy(err));
    let alive = !adapter_exited(cwd);
    let leased = AttemptLease::try_maintenance(&dir).is_err_and(|e| ownership::is_busy(&e));
    fs::write(cwd.join("release"), []).unwrap();
    worker.join().unwrap();
    until(|| !permission::pending_permission_file(&dir, "permission").exists());
    let replayed = cwd.join("follow-up").exists();
    if busy {
        until(|| client::direct_background_control(&dir).is_some());
        let terminal = events::read_lifecycle_header_snapshot(&dir.join("acp.snapshot.json"))
            .unwrap()
            .unwrap();
        assert_eq!(terminal.turn_id.as_deref(), Some("blocked"));
        assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Failed);
        run_direct_turn(
            cwd,
            provider,
            "permission",
            AcpRuntimePolicy::default(),
            "explicit-retry",
        )
        .unwrap();
        until(|| cwd.join("follow-up").exists());
    }
    client::close_direct_conversation("project", provider).unwrap();
    client::close_provider_connections_bounded(provider).unwrap();
    assert!(adapter_exited(cwd));
    drop(AttemptLease::try_maintenance(&dir).unwrap());
    assert!(
        busy && alive && leased && !replayed,
        "handoff={result:?}, alive={alive}, leased={leased}, replayed={replayed}"
    );
}

#[test]
fn provider_close_reaches_process_while_retained_permission_reply_is_blocked() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-permission";
    let dir = stall_permission(cwd, provider);
    close_stalled_provider(cwd, provider);
    drop(AttemptLease::try_maintenance(&dir).unwrap());
}

#[test]
fn direct_delete_waits_for_consumer_after_provider_detach() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-detach-delete";
    let dir = stall_permission(cwd, provider);
    let manager = AdapterConnectionManager::shared();
    assert!(client::renew_session_foreground_lease(&dir, Duration::ZERO));
    let gate = manager
        .try_begin_provider_change(provider)
        .unwrap()
        .unwrap();
    let (busy, leased) = thread::scope(|scope| {
        let draining = scope.spawn(|| close_stalled_provider(cwd, provider));
        until(|| !client::renew_session_foreground_lease(&dir, Duration::ZERO));
        let (tx, rx) = mpsc::channel();
        let delete = scope.spawn(move || {
            tx.send(client::close_direct_conversation("project", provider))
                .unwrap();
        });
        let busy = rx.recv_timeout(Duration::from_secs(3));
        let leased = AttemptLease::try_maintenance(&dir).is_err_and(|e| ownership::is_busy(&e));
        draining.join().unwrap();
        delete.join().unwrap();
        (busy, leased)
    });
    drop(gate);
    assert!(
        leased,
        "the old consumer had already relinquished its lease"
    );
    assert!(
        matches!(busy, Ok(Err(ref err)) if ownership::is_busy(err)),
        "delete during provider drain: {busy:?}"
    );
    client::close_direct_conversation("project", provider).unwrap();
    drop(AttemptLease::try_maintenance(&dir).unwrap());
}

#[test]
fn provider_close_can_interrupt_concurrent_direct_deletion() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Utf8Path::from_path(temp.path()).unwrap();
    let provider = "direct-concurrent";
    let dir = retain_direct(cwd, provider, "close");
    let (tx, rx) = mpsc::channel();
    let deleting = thread::spawn(move || {
        tx.send(client::close_direct_conversation("project", provider))
            .unwrap();
    });
    until(|| cwd.join("backpressure").exists());
    let closing = thread::scope(|scope| {
        let closing = scope.spawn(|| close_stalled_provider(cwd, provider));
        let deleted = rx.recv_timeout(Duration::from_secs(3));
        closing.join().unwrap();
        deleted
    });
    deleting.join().unwrap();
    assert!(
        matches!(closing, Ok(Err(_))),
        "session deletion exceeded its own budget"
    );
    drop(AttemptLease::try_maintenance(&dir).unwrap());
}

fn close_stalled_provider(cwd: &Utf8Path, provider: &'static str) {
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        tx.send(client::close_provider_connections_bounded(provider))
            .unwrap();
    });
    let result = rx.recv_timeout(Duration::from_secs(11));
    let on_time = result.is_ok();
    let released = on_time && adapter_exited(cwd);
    fs::write(cwd.join("release"), []).unwrap();
    worker.join().unwrap();
    assert!(
        on_time,
        "provider close joined the blocked Direct consumer before terminating its adapter"
    );
    assert!(released);
    let error = result
        .unwrap()
        .expect_err("the adapter never acknowledged session/close");
    assert!(
        error.to_string().contains("failed to close ACP sessions"),
        "{error:#}"
    );
}
