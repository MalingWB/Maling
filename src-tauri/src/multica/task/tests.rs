use super::{DesktopGateway, run};
use crate::multica::{
    bridge::deliver_test_event,
    loop_::WorkspaceSync,
    shared_state,
    state::{ActiveRemoteRun, SharedMulticaState},
    transcript,
};
use crate::state::{DesktopContext, DesktopState};
use camino::Utf8PathBuf;
use gold_band::app::{
    CONVERSATION_SOURCE_DESKTOP, CreateConversationTaskCommand, RuntimeLifecycleEvent,
    multica_task::{Claim, Gateway, Target},
};
use gold_band::config::{
    AcpAdapterConfig, ConversationRunMode, ConversationWorkspaceEntry, ManagedAgentConfig,
    MulticaAccountRef, ProviderDiagnosticSnapshot, RemoteWorkspaceRef, RuntimeConfig,
};
use gold_band::domain::RunOutcome;
use gold_band::multica_delivery::local::{
    DeliveryTask, PendingScope, SubmissionReply, SubmissionRequest,
};
use gold_band::runtime::RunState;
use gold_band::storage::write_json;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::Duration;
use tauri::{Manager, test::MockRuntime};

mod board;
mod delivery_actions;
mod execute;
mod gateway;
mod gateway_http;
mod pending;
mod source;
mod success;

const WAIT: Duration = Duration::from_secs(15);
const AGENT: &str = "desktop-delivery-fixture";
const REMOTE: &str = "remote-task";
const INPUT: &str = "check the delivery";

// DesktopState resolves a process-wide user store. Run only this test in the
// child; never change the parallel runner's home or use an installed agent.
fn isolated_home() -> Option<Utf8PathBuf> {
    const CHILD: &str = "GB_TEST_MULTICA_TASK_HOME";
    if let Some(home) = std::env::var_os(CHILD) {
        return Some(Utf8PathBuf::from_path_buf(home.into()).unwrap());
    }
    let root = tempfile::tempdir().unwrap();
    let output = gold_band::process::background_command(std::env::current_exe().unwrap())
        .args([
            "--include-ignored",
            "--exact",
            std::thread::current().name().unwrap(),
        ])
        .env(CHILD, root.path())
        .env("GOLD_BAND_HOME", root.path())
        .env("MALING_HOME", root.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    None
}

fn offline_adapter(_home: &camino::Utf8Path) -> AcpAdapterConfig {
    // Binding needs a resolvable launch. If reached, libtest exits without running tests or ACP.
    AcpAdapterConfig {
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: vec!["--list".into(), "--exact".into(), AGENT.into()],
        display_name: AGENT.into(),
        env: Default::default(),
    }
}

fn desktop(home: Utf8PathBuf) -> (tauri::App<MockRuntime>, String, Target) {
    let adapter = offline_adapter(&home);
    desktop_with_adapter(home, adapter)
}

fn desktop_with_adapter(
    home: Utf8PathBuf,
    adapter: AcpAdapterConfig,
) -> (tauri::App<MockRuntime>, String, Target) {
    configured_desktop(home, adapter, "http://127.0.0.1:1".into())
}

fn configured_desktop(
    home: Utf8PathBuf,
    adapter: AcpAdapterConfig,
    server: String,
) -> (tauri::App<MockRuntime>, String, Target) {
    let repo_root = home.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();
    let agent_id = AGENT.parse().unwrap();
    let agent = ManagedAgentConfig::new(adapter, ".fixture", vec![]);
    let fingerprint = agent.diagnostic_fingerprint(&agent_id).unwrap();
    let mut config = RuntimeConfig {
        desktop_language: gold_band::config::DesktopLanguage::En,
        desktop_multica_enabled: true,
        desktop_multica_base_url: Some(server),
        desktop_multica_pat: Some("fixture-only".into()),
        desktop_multica_account: Some(MulticaAccountRef {
            name: None,
            email: Some("test@example.invalid".into()),
        }),
        desktop_multica_daemon_id: Some("daemon".into()),
        desktop_multica_workspaces: vec![RemoteWorkspaceRef {
            id: "ws".into(),
            name: "ws".into(),
            slug: "ws".into(),
            provider: "fixture".into(),
        }],
        use_local_claude: false,
        agents: [(agent_id, agent)].into(),
        ..Default::default()
    };
    config.provider_diagnostics.insert(
        AGENT.into(),
        ProviderDiagnosticSnapshot {
            config_fingerprint: Some(fingerprint),
            available: true,
            error: None,
            checked_at: "2026-12-22T00:00:00Z".into(),
            capabilities: Some(serde_json::json!({})),
        },
    );
    let origin = transcript::origin(&config).unwrap();
    let context = DesktopContext {
        repo_root,
        config,
        recent_workspaces: vec![],
        needs_workspace: false,
        connection_mcp_endpoint: None,
    };
    let local = context.app();
    assert!(local.paths.user_gold_band_root.starts_with(&home));
    local.paths.provision_project_manifest().unwrap();
    write_json(
        &local.paths.agent_diagnostics_file(),
        &context.config.provider_diagnostics,
    )
    .unwrap();
    let project = local.paths.project_id.clone();
    local
        .with_state(|state| {
            state
                .conversation_workspaces
                .push(ConversationWorkspaceEntry {
                    project_id: project.clone(),
                    workspace_path: local.paths.repo_root.to_string(),
                    name: "repo".into(),
                    added_at: "2026-12-22T00:00:00Z".into(),
                });
            (true, ())
        })
        .unwrap();
    let app = tauri::test::mock_app();
    let shared = shared_state();
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![crate::multica::client::RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    app.manage(shared);
    let desktop = DesktopState::new(context);
    let report = desktop
        .recover_interrupted_conversation_workspaces()
        .unwrap();
    assert!(report.failures.is_empty(), "{report:?}");
    desktop
        .runtime_recovery()
        .complete_startup_recovery(report.blocked_project_ids.into_iter().collect())
        .unwrap();
    app.manage(desktop);
    app.manage(WorkspaceSync::default());
    app.manage(transcript::TranscriptRegistry::default());
    let generation = *app.state::<WorkspaceSync>().binding().unwrap();
    let target = Target {
        scope: PendingScope {
            origin,
            workspace_id: "ws".into(),
            runtime_id: "runtime".into(),
        },
        generation,
        remote_task_id: REMOTE.into(),
    };
    (app, project, target)
}

fn command() -> CreateConversationTaskCommand {
    let mut command = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        INPUT.into(),
        ConversationRunMode::Direct,
    );
    command.direct_config =
        Some(serde_json::from_value(serde_json::json!({"agentType": AGENT})).unwrap());
    command
}

struct Remote {
    target: OnceLock<Target>,
    shared: SharedMulticaState,
    claims: AtomicUsize,
    live: std::sync::atomic::AtomicBool,
    sends: AtomicUsize,
    registration: OnceLock<(DeliveryTask, RuntimeLifecycleEvent)>,
    started: tokio::sync::mpsc::Sender<ActiveRemoteRun>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Gateway for Remote {
    fn started_claims(&self) -> Vec<Target> {
        self.target
            .get()
            .filter(|t| self.holds_claim(t))
            .cloned()
            .into_iter()
            .collect()
    }
    fn holds_claim(&self, t: &Target) -> bool {
        self.target.get() == Some(t) && self.live.load(Ordering::SeqCst)
    }
    fn forget_claim(&self, t: &Target) {
        assert!(self.target.get() == Some(t));
        self.live.store(false, Ordering::SeqCst);
    }

    fn ready(&self, _: &Target) -> anyhow::Result<()> {
        Ok(())
    }

    fn claim_queued(&self, target: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        self.claims.fetch_add(1, Ordering::SeqCst);
        Ok(Claim {
            target: target.clone(),
            agent_id: "agent".into(),
            issue_id: "issue".into(),
            flow_run_id: "flow".into(),
            flow_node_id: "dev".into(),
            flow_node_run_id: None,
            flow_round: 1,
            content: INPUT.into(),
            output_schema: None,
            node_rules: gold_band::multica_delivery::NodeRules::default(),
            inputs: Vec::new(),
            inputs_required: false,
            auto_execute: None,
            project_id: None,
        })
    }

    fn register(&self, _: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        assert_eq!(run.uuid.as_ref(), Some(&task.owner.run_uuid));
        assert_eq!(run.task_uuid.as_ref(), Some(&task.owner.task_uuid));
        let event = RuntimeLifecycleEvent::RunCompleted {
            event_id: "done".into(),
            occurred_at: run.started_at.clone(),
            scheduled_occurrence_id: None,
            project_id: task.owner.project_id.clone(),
            task_id: run.task_id.clone(),
            task_uuid: run.task_uuid.clone(),
            run_id: run.id.clone(),
            round_id: run.current_round.clone().unwrap(),
            node_id: run.current_node.clone().unwrap(),
            attempt_id: run.current_attempt.clone().unwrap(),
            node_label: AGENT.into(),
            outcome: RunOutcome::Success,
            task_title: None,
            completion_agent_label: None,
            attempt_dir: None,
        };
        assert!(self.registration.set((task.clone(), event)).is_ok());
        true
    }

    fn start(&self, _: &Target, task: &DeliveryTask) -> bool {
        let active = self.shared.lock().unwrap().active_runs[REMOTE].clone();
        assert_eq!(active.local_project_id, task.owner.project_id);
        assert_eq!(active.issue_id, task.owner.issue_id);
        self.started.try_send(active).unwrap();
        self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
        true
    }

    fn live(&self, _: &Target, _: &DeliveryTask, _: Option<&[u8]>) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    fn send(&self, _: &Target, _: SubmissionRequest<'_>) -> SubmissionReply {
        self.sends.fetch_add(1, Ordering::SeqCst);
        SubmissionReply::Unknown
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    EarlySuccess,
    EarlyFailure,
    BusyFailure,
    Reregister,
    Replacement,
}

fn gated_remote(
    shared: &SharedMulticaState,
) -> (
    Arc<Remote>,
    tokio::sync::mpsc::Receiver<ActiveRemoteRun>,
    mpsc::Sender<()>,
) {
    let (started, waiting) = tokio::sync::mpsc::channel(1);
    let (release, resume) = mpsc::channel();
    let remote = Arc::new(Remote {
        target: OnceLock::new(),
        shared: shared.clone(),
        claims: AtomicUsize::new(0),
        live: std::sync::atomic::AtomicBool::new(true),
        sends: AtomicUsize::new(0),
        registration: OnceLock::new(),
        started,
        release: Mutex::new(resume),
    });
    (remote, waiting, release)
}

async fn exercise(case: Case) {
    let Some(home) = isolated_home() else { return };
    let (app, project, target) = desktop(home);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let (remote, mut waiting, release) = gated_remote(&shared);
    if case == Case::EarlySuccess {
        let mut stale = target.clone();
        stale.generation += 1;
        assert!(
            run(
                app.handle(),
                &project,
                stale,
                command(),
                None,
                remote.clone()
            )
            .await
            .is_err()
        );
        assert_eq!(remote.claims.load(Ordering::SeqCst), 0);
    }
    let worker = run(
        app.handle(),
        &project,
        target.clone(),
        command(),
        None,
        remote.clone(),
    );
    tokio::pin!(worker);
    let active = tokio::select! {
        result = &mut worker => panic!("worker ended before start: {:?}", result.err()),
        observed = tokio::time::timeout(WAIT, waiting.recv()) => observed.unwrap().unwrap(),
    };
    let (task, event) = remote.registration.get().unwrap();
    let mut event = event.clone();
    if matches!(case, Case::EarlyFailure | Case::BusyFailure) {
        let RuntimeLifecycleEvent::RunCompleted { outcome, .. } = &mut event else {
            unreachable!()
        };
        *outcome = RunOutcome::Failure;
    }
    assert_eq!(remote.claims.load(Ordering::SeqCst), 1);
    // Probe the transport fence with the actual binding created by run(), not
    // another registration that happens to have matching string identifiers.
    let gateway = DesktopGateway {
        app: app.handle().clone(),
        shared: shared.clone(),
        gateway: remote.clone(),
        binding: shared
            .lock()
            .unwrap()
            .delivery_binding(REMOTE, &active)
            .unwrap()
            .clone(),
        delivery: active.transcript_delivery,
        claim_read: Default::default(),
    };
    assert!(gateway.live(&target, task, None));
    let delivery = deliver_test_event(app.handle(), event.clone(), || {});
    if case == Case::BusyFailure {
        // The local-only bridge does no HTTP or private drain. Contend its
        // nonblocking account probe for one poll, never across an await.
        let result = {
            let sync = app.state::<WorkspaceSync>();
            let _binding = sync.binding().unwrap();
            std::pin::pin!(delivery)
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        };
        assert!(result.is_ready());
    } else {
        delivery.await;
    }
    assert!(
        gateway.live(&target, task, None),
        "bridge consumed the worker's authorization"
    );
    match case {
        // Deliberately withdraw remote authorization before ACP execution.
        Case::EarlySuccess | Case::EarlyFailure | Case::BusyFailure => {
            remote.live.store(false, Ordering::SeqCst)
        }
        Case::Reregister => shared.lock().unwrap().set_runtime_id("ws", "runtime"),
        Case::Replacement => {
            let mut state = shared.lock().unwrap();
            state.drop_active_run(REMOTE).unwrap();
            let mut next = active.clone();
            next.local_run_id.push_str("-next");
            state.register_active_run(REMOTE, next);
        }
    }
    assert!(!gateway.live(&target, task, None));
    if matches!(case, Case::Reregister | Case::Replacement) {
        assert!(remote.live(&target, task, None));
        let reply = gateway.send(
            &target,
            SubmissionRequest {
                task,
                revision: 2,
                operation_id: uuid::Uuid::new_v4(),
                delivery: &gold_band::multica_delivery::Delivery::Pass {
                    fields: Default::default(),
                    note: None,
                },
                attachment_ids: Vec::new(),
            },
        );
        assert_eq!(reply, SubmissionReply::Unknown);
        assert_eq!(remote.sends.load(Ordering::SeqCst), 0);
    }
    release.send(()).unwrap();
    assert!(tokio::time::timeout(WAIT, worker).await.unwrap().is_err());
    assert_eq!(remote.sends.load(Ordering::SeqCst), 0);
    assert_eq!(
        shared.lock().unwrap().active_runs.contains_key(REMOTE),
        case == Case::Replacement
    );
    deliver_test_event(app.handle(), event, || {}).await;
    if matches!(case, Case::EarlyFailure | Case::BusyFailure) {
        let local = app.state::<DesktopState>().app().unwrap();
        local
            .with_state(|state| {
                if case == Case::BusyFailure {
                    assert!(
                        state.remote_completed_tasks.is_empty(),
                        "unverified account"
                    );
                    return (false, ());
                }
                let [failed] = state.remote_completed_tasks.as_slice() else {
                    panic!("the failed execution must leave exactly one history entry")
                };
                assert_eq!(failed.status, "failed");
                assert_eq!(failed.remote_task_id, REMOTE);
                assert_eq!(failed.local_project_id, active.local_project_id);
                assert_eq!(failed.local_task_id, active.local_task_id);
                assert_eq!(failed.local_run_id, active.local_run_id);
                (false, ())
            })
            .unwrap();
    }
    let state = shared.lock().unwrap();
    if case == Case::Replacement {
        assert_eq!(
            state.active_runs[REMOTE].local_run_id,
            format!("{}-next", active.local_run_id)
        );
    } else {
        assert!(!state.active_runs.contains_key(REMOTE));
    }
}

// Drive the real bridge and answer any bypass immediately. Completion of the
// awaited bridge work, not an idle timeout, is the end of the observation.
async fn bridge_posts(
    app: &tauri::App<MockRuntime>,
    listener: &tokio::net::TcpListener,
    event: RuntimeLifecycleEvent,
) -> Vec<String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let mut requests = Vec::new();
    let serve = async {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(socket);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            requests.push(line.split_whitespace().nth(1).unwrap().to_owned());
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            stream.read_exact(&mut vec![0; length]).await.unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
        }
    };
    tokio::select! {
        result = tokio::time::timeout(WAIT, deliver_test_event(app.handle(), event, || {})) => result.unwrap(),
        _ = serve => unreachable!(),
    }
    requests
}

#[derive(Clone, Copy, PartialEq)]
enum Transport {
    Failure,
    Pin,
    Transcript,
}

async fn check_transport(probe: Transport) {
    use gold_band::app::observability::TranscriptDelivery;
    let Some(home) = isolated_home() else { return };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let adapter = offline_adapter(&home);
    let (app, project, target) = configured_desktop(home, adapter, server.clone());
    assert_eq!(target.scope.origin.server, server);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let (remote, mut waiting, release) = gated_remote(&shared);
    let worker = run(
        app.handle(),
        &project,
        target.clone(),
        command(),
        None,
        remote.clone(),
    );
    tokio::pin!(worker);
    let mut active = tokio::select! {
        result = &mut worker => panic!("worker ended before start: {:?}", result.err()),
        observed = tokio::time::timeout(WAIT, waiting.recv()) => observed.unwrap().unwrap(),
    };
    let (task, original) = remote.registration.get().unwrap();
    let mut event = original.clone();
    let local = app.state::<DesktopState>().app().unwrap();
    let reset_pin = || {
        local
            .with_state(|state| {
                state
                    .remote_task_conversations
                    .get_or_insert_with(Default::default)
                    .insert(
                        REMOTE.into(),
                        gold_band::config::RemoteTaskConversation {
                            local_task_id: active.local_task_id.clone(),
                            local_run_id: active.local_run_id.clone(),
                            owner: Some(task.owner.clone()),
                            session_id: None,
                            work_dir: None,
                        },
                    );
                (true, ())
            })
            .unwrap();
    };
    let RuntimeLifecycleEvent::RunCompleted {
        outcome,
        attempt_dir,
        round_id,
        node_id,
        attempt_id,
        ..
    } = &mut event
    else {
        unreachable!()
    };
    if probe == Transport::Pin {
        reset_pin();
        let dir = local.paths.attempt_dir(
            &active.local_task_id,
            &active.local_run_id,
            round_id,
            node_id,
            attempt_id,
        );
        write_json(
            &dir.join("worker-ref.json"),
            &gold_band::runtime::WorkerRefState {
                version: "1".into(),
                provider: AGENT.into(),
                mode: gold_band::domain::SessionMode::Continue,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(serde_json::json!({"acpSessionId":"fixture-session"})),
                open_command: None,
            },
        )
        .unwrap();
        *attempt_dir = Some(dir.to_string());
    } else {
        *outcome = RunOutcome::Failure;
    }
    let binding = shared
        .lock()
        .unwrap()
        .delivery_binding(REMOTE, &active)
        .unwrap()
        .clone();
    assert!(binding.active(app.handle(), &shared));
    remote.live.store(false, Ordering::SeqCst);
    assert!(!remote.live(&target, task, None));
    let managed = if probe == Transport::Transcript {
        vec![]
    } else {
        bridge_posts(&app, &listener, event.clone()).await
    };
    release.send(()).unwrap();
    assert!(tokio::time::timeout(WAIT, worker).await.unwrap().is_err());
    assert_eq!(remote.sends.load(Ordering::SeqCst), 0);
    if probe == Transport::Transcript {
        assert_eq!(active.transcript_delivery, TranscriptDelivery::LocalOnly);
        // start returned only after the claim was revoked. Neither the first
        // message nor the error may leave the machine, even during teardown.
        assert_eq!(
            listener.into_std().unwrap().accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
        );
        return;
    }
    // Replay the exact same inputs without delivery ownership. This positive
    // control proves the checkpoint and loopback listener really exercise HTTP.
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
    if probe == Transport::Pin {
        reset_pin();
    }
    active.transcript_delivery = TranscriptDelivery::Routed;
    shared.lock().unwrap().register_active_run(REMOTE, active);
    let unmanaged = bridge_posts(&app, &listener, event).await;
    let route = if probe == Transport::Pin {
        "session"
    } else {
        "fail"
    };
    assert_eq!(unmanaged, [format!("/api/daemon/tasks/{REMOTE}/{route}")]);
    assert!(
        managed.is_empty(),
        "managed bridge bypassed the revoked gateway: {managed:?}"
    );
}

#[tokio::test]
async fn managed_transport_failure_never_bypasses_revoked_gateway() {
    check_transport(Transport::Failure).await;
}

#[tokio::test]
async fn managed_transport_session_pin_never_bypasses_revoked_gateway() {
    check_transport(Transport::Pin).await;
}

#[tokio::test]
async fn managed_transport_worker_registers_local_only_transcripts() {
    check_transport(Transport::Transcript).await;
}

#[test]
fn successful_delivery_releases_once_after_both_worker_and_bridge_in_either_order() {
    let mut state = crate::multica::state::MulticaRuntimeState::default();
    state.set_runtime_id("ws", "runtime");
    let active = ActiveRemoteRun {
        transcript_delivery: Default::default(),
        workspace_id: "ws".into(),
        local_project_id: "project".into(),
        local_task_id: "task".into(),
        local_run_id: "run".into(),
        issue_id: Some("issue".into()),
        title: None,
        started_at: "1Z".into(),
        issue_kind: None,
    };
    for worker_first in [true, false] {
        let binding = Arc::new(super::Binding {
            auto_target: None,
            control: Default::default(),
            target: Target {
                scope: PendingScope {
                    origin: gold_band::config::RemoteTranscriptOrigin {
                        server: "http://127.0.0.1:1".into(),
                        account: "test@example.invalid".into(),
                    },
                    workspace_id: active.workspace_id.clone(),
                    runtime_id: "runtime".into(),
                },
                generation: 0,
                remote_task_id: REMOTE.into(),
            },
            registration: state.runtime_ids["ws"].clone(),
            run: OnceLock::new(),
        });
        assert!(state.register_delivery(REMOTE, active.clone(), &binding));
        // Duplicate notifications from one side cannot stand in for the other.
        for (worker, released) in [
            (worker_first, false),
            (worker_first, false),
            (!worker_first, true),
            (!worker_first, false),
        ] {
            let removed = if worker {
                state.finish_worker(REMOTE, &binding, true)
            } else {
                state.finish_bridge_without_history(REMOTE, &active)
            };
            assert_eq!(removed, released);
            assert_eq!(state.current_run(REMOTE, &active), worker == worker_first);
        }
        assert!(state.delivery_binding(REMOTE, &active).is_none());
    }
}

#[tokio::test]
async fn early_run_completed_preserves_delivery_until_the_worker_finishes() {
    exercise(Case::EarlySuccess).await;
}

#[tokio::test]
async fn managed_failure_bridge_first_preserves_tail_report_and_worker_fail_authority() {
    exercise(Case::EarlyFailure).await;
}

#[tokio::test]
async fn managed_failure_busy_binding_preserves_worker_authority_without_history() {
    exercise(Case::BusyFailure).await;
}

#[tokio::test]
async fn same_runtime_id_registration_revokes_the_in_flight_worker() {
    exercise(Case::Reregister).await;
}

#[tokio::test]
async fn worker_exit_and_late_run_completed_preserve_the_replacement() {
    exercise(Case::Replacement).await;
}

#[tokio::test]
async fn retained_manual_claim_polls_after_worker_and_preserves_in_flight_submissions() {
    exercise_idle_cancellation(false).await;
}

#[tokio::test]
async fn cancelled_unpublished_result_loses_the_abandonment_authority() {
    exercise_idle_cancellation(true).await;
}

async fn exercise_idle_cancellation(unpublished: bool) {
    use crate::multica::{bridge, task::interventions};
    let Some(home) = isolated_home() else { return };
    let (base, server) = gateway_http::mock_http(vec![
        (503, "{}".into()),
        (200, r#"{"status":"completed"}"#.into()),
        (200, r#"{"status":"cancelled"}"#.into()),
        (200, "{}".into()),
    ]);
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    let (gateway, _, _) = gated_remote(&app.state::<SharedMulticaState>());
    assert!(gateway.target.set(target.clone()).is_ok());
    app.manage::<Arc<dyn Gateway>>(gateway.clone());
    let client = bridge::multica_client(&bridge::desktop_context(app.handle()).unwrap()).unwrap();
    let poll = || interventions::poll(app.handle().clone(), client.clone(), target.generation);
    pending::seed(
        &app,
        &target.scope.origin,
        &[pending::Seed::new(REMOTE, "none", None, 1)],
    );
    let db = pending::database(&app);
    poll().await;
    assert!(gateway.holds_claim(&target));
    db.execute(
        "UPDATE submissions SET state='sending',step='conclusion'",
        [],
    )
    .unwrap();
    poll().await;
    assert!(gateway.holds_claim(&target));
    db.execute("UPDATE submissions SET state='none',step=NULL", [])
        .unwrap();
    if unpublished {
        db.execute("UPDATE deliveries SET result=NULL,missing_result=0", [])
            .unwrap();
    }
    poll().await;
    assert!(!gateway.holds_claim(&target));
    let detail: Vec<u8> = db
        .query_row("SELECT detail FROM submissions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(detail, pending::REMOTE_ENDED);
    assert_eq!(server.join().unwrap().len(), 4);
}

#[test]
fn acp_attention_is_scoped_to_one_binding_and_preserved_on_answer_failure() {
    use super::{Binding, interventions};
    use gold_band::{
        acp::events::{elicitation_request_event, permission_request_event},
        app::{
            AcpLiveEventContext,
            intervention::{InterventionError, InterventionLocator, InterventionRequestIdentity},
        },
        multica_delivery::local::DeliveryStore,
    };
    let Some(home) = isolated_home() else { return };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let (gateway, _, _) = gated_remote(&shared);
    assert!(gateway.target.set(target.clone()).is_ok());
    app.manage::<Arc<dyn Gateway>>(gateway.clone());
    pending::seed(
        &app,
        &target.scope.origin,
        &[pending::Seed::new(REMOTE, "none", None, 1)],
    );
    let task = DeliveryStore::open(&app.state::<DesktopState>().app().unwrap().paths)
        .unwrap()
        .load_scoped(|| Some(target.scope.clone()), REMOTE)
        .unwrap()
        .unwrap()
        .task;
    let b = Arc::new(Binding {
        registration: shared.lock().unwrap().runtime_ids["ws"].clone(),
        target,
        auto_target: None,
        control: Default::default(),
        run: OnceLock::new(),
    });
    let ctx = AcpLiveEventContext {
        task_id: "task".into(),
        task_uuid: Some(task.owner.task_uuid.clone()),
        run_id: "run".into(),
        round_id: "round".into(),
        node_id: "dev".into(),
        attempt_id: "a".into(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let locator = InterventionLocator {
        project_id: task.owner.project_id.clone(),
        task_id: ctx.task_id.clone(),
        run_id: ctx.run_id.clone(),
        round_id: ctx.round_id.clone(),
        node_id: ctx.node_id.clone(),
        attempt_id: ctx.attempt_id.clone(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let active = ActiveRemoteRun {
        transcript_delivery: Default::default(),
        workspace_id: "ws".into(),
        local_project_id: task.owner.project_id.clone(),
        local_task_id: ctx.task_id.clone(),
        local_run_id: ctx.run_id.clone(),
        issue_id: None,
        title: None,
        started_at: "1Z".into(),
        issue_kind: None,
    };
    assert!(b.control.task.set(task).is_ok());
    assert!(shared.lock().unwrap().register_delivery(REMOTE, active, &b));
    let observe = interventions::observer(handle, &b, Default::default());
    let permission = permission_request_event(1, "permission-0".into(), serde_json::json!({}));
    let request = InterventionRequestIdentity::Permission {
        request_id: "permission-0".into(),
    };
    let prompt=serde_json::from_value(serde_json::json!({"mode":"form","sessionId":"s","message":"Choose","requestedSchema":{"type":"object","properties":{}}})).unwrap();
    let elicitation = elicitation_request_event(2, "q".into(), &prompt);
    let question = InterventionRequestIdentity::Elicitation {
        elicitation_id: "q".into(),
    };
    let mut other = ctx.clone();
    other.task_uuid = None;
    observe(&other, &permission);
    assert!(!interventions::needs_attention(handle, REMOTE));
    observe(&ctx, &permission);
    assert!(interventions::needs_attention(handle, REMOTE));
    assert!(interventions::with_answer(handle, &b, &locator, &question, || Ok(())).is_err());
    let failure = || {
        Err::<(), _>(InterventionError::from_command_error(
            "test",
            serde_json::json!({}),
        ))
    };
    assert!(interventions::with_answer(handle, &b, &locator, &request, failure).is_err());
    assert!(interventions::needs_attention(handle, REMOTE));
    interventions::with_answer(handle, &b, &locator, &request, || {
        observe(&ctx, &elicitation);
        Ok(())
    })
    .unwrap();
    assert!(interventions::needs_attention(handle, REMOTE));
    interventions::with_answer(handle, &b, &locator, &question, || Ok(())).unwrap();
    assert!(!interventions::needs_attention(handle, REMOTE));
}
