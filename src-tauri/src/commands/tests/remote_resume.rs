use super::*;
use crate::multica::{self, loop_::WorkspaceSync, transcript};
use gold_band::acp::events::{normalize_session_update, write_timeline_items};
use gold_band::config::{RemoteTranscriptOrigin, RemoteWorkspaceRef};
use gold_band::provider::{self, ProviderRunResult, SessionRef, WorkerInvocation};
use serde_json::{Value, json};
use tauri::test::MockRuntime;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);
const INPUT: &str = "Continue with the review";
const SESSION: &str = "remote-session";
const OUTPUT: &str = "new resumed output";
const PIN: &str = "POST /api/daemon/tasks/T-child/session";
const FAIL: &str = "POST /api/daemon/tasks/T-child/fail";

fn mock_desktop(app: &App, locator: &InterventionLocator, url: String) -> tauri::App<MockRuntime> {
    let origin = RemoteTranscriptOrigin {
        server: url,
        account: "test@example.invalid".into(),
    };
    let config = RuntimeConfig {
        desktop_multica_enabled: true,
        desktop_multica_base_url: Some(origin.server.clone()),
        desktop_multica_pat: Some("mock-credential".into()),
        desktop_multica_account: Some(MulticaAccountRef {
            name: None,
            email: Some(origin.account.clone()),
        }),
        desktop_multica_daemon_id: Some("daemon".into()),
        desktop_multica_workspaces: vec![RemoteWorkspaceRef {
            id: "ws".into(),
            name: "ws".into(),
            slug: "ws".into(),
            provider: "provider".into(),
        }],
        ..Default::default()
    };
    write_json(
        &app.paths.user_state_file(),
        &json!({"remoteTaskConversations": {"T": {
            "localTaskId": locator.task_id, "localRunId": locator.run_id,
            "sessionId": SESSION, "workDir": app.paths.repo_root,
            "owner": {
                "origin": origin, "workspaceId": "ws", "runtimeId": "runtime",
                "agentId": "agent", "issueId": "issue", "projectId": locator.project_id,
                "taskUuid": "task-instance-a", "runUuid": "run-instance-a"
            }
        }}}),
    )
    .unwrap();
    let desktop = tauri::test::mock_app();
    let shared = multica::shared_state();
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    assert!(shared.lock().unwrap().active_runs.is_empty());
    desktop.manage(DesktopState::new(crate::state::DesktopContext {
        repo_root: app.paths.repo_root.clone(),
        config,
        recent_workspaces: vec![],
        needs_workspace: false,
        connection_mcp_endpoint: None,
    }));
    desktop.manage(WorkspaceSync::default());
    desktop.manage(shared);
    desktop.manage(transcript::TranscriptRegistry::default());
    desktop
}

// Unlike a fixed-count response script this server can stop after zero requests.
// Only record routes and JSON, never the Authorization header.
async fn serve_daemon(listener: TcpListener, requests: &mut Vec<(String, Value)>) {
    serve_daemon_with_status(listener, requests, |_| "200 OK").await;
}

async fn serve_daemon_with_status(
    listener: TcpListener,
    requests: &mut Vec<(String, Value)>,
    mut status: impl FnMut(&str) -> &'static str,
) {
    loop {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let route = line.rsplit_once(' ').unwrap().0.to_owned();
        let mut length = 0;
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, size)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = size.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        let code = status(&route);
        requests.push((route, body));
        let response = format!(
            "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    }
}

fn agent_text(seq: u64, text: &str) -> AcpUiEvent {
    normalize_session_update(
        seq,
        Some(SESSION.into()),
        &json!({
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}
        }),
    )
}

struct ResumedWorker(tokio::sync::mpsc::Sender<WorkerInvocation>);

impl provider::ProviderAdapter for ResumedWorker {
    fn describe_provider(&self) -> provider::ProviderInfo {
        provider::ProviderInfo {
            provider_id: "claude-acp".into(),
            display_name: "Resume test".into(),
            capabilities: provider::ProviderCapabilities {
                supports_open_session: false,
                supports_continue_session: true,
                supports_system_prompt: true,
                supports_raw_stream: false,
            },
            is_default: true,
        }
    }

    fn doctor(&self) -> provider::DoctorResult {
        provider::DoctorResult::healthy()
    }

    fn run_worker_with_runtime_callbacks(
        &self,
        req: WorkerInvocation,
        live: Option<provider::AcpLiveUpdate<'_>>,
        _: Option<provider::AcpSessionUpdate<'_>>,
        accepted: Option<provider::AcpPromptAccepted<'_>>,
        _: Option<provider::ProviderRuntimePhaseUpdate<'_>>,
    ) -> anyhow::Result<ProviderRunResult> {
        accepted.unwrap()(req.resume_prompt_id.as_deref().unwrap(), None)?;
        live.unwrap()(
            &agent_text(2, OUTPUT),
            AcpLiveTimelinePosition::transient(0),
        )?;
        self.run_worker(req)
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        self.0.try_send(req)?;
        Ok(ProviderRunResult {
            status: provider::ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: None,
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _: &SessionRef) -> anyhow::Result<()> {
        unreachable!("resume must continue the existing session")
    }

    fn build_continue_command(&self, _: &SessionRef) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

fn bind_live(app: App, handle: &AppHandle<MockRuntime>) -> App {
    let observe = transcript_live_observer(handle, Some(&app), None, Some(&app.lifecycle_bus));
    app.with_acp_live_update(Arc::new(move |ctx, event, _| {
        observe(&ctx, &event);
        Ok(())
    }))
}

async fn resume(
    desktop: &tauri::App<MockRuntime>,
    app: &App,
    locator: &InterventionLocator,
) -> CommandResult<RunState> {
    let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
    let input = RuntimeResumeInput {
        prompt_id: Some("resume-review".into()),
        input: Some(ConversationPromptInput::from(INPUT.to_string())),
        ..Default::default()
    };
    execute_desktop_runtime_resume(
        desktop.handle(),
        bind_live(app.clone_for_background(), desktop.handle()),
        offer,
        input,
    )
    .await
}

fn prepare_worker(app: &App, locator: &InterventionLocator) -> WorkerRefState {
    let (task, run, round, node, attempt) = (
        &locator.task_id,
        &locator.run_id,
        &locator.round_id,
        &locator.node_id,
        &locator.attempt_id,
    );
    let node_path = app.paths.node_file(task, run, round, node, attempt);
    let mut state: NodeState = read_json(&node_path).unwrap();
    state
        .resolved_config
        .insert("provider".into(), json!("claude-acp"));
    gold_band::runtime::write_node_state(&node_path, &state).unwrap();
    let original = WorkerRefState {
        version: gold_band::domain::VERSION.into(),
        provider: "claude-acp".into(),
        mode: SessionMode::New,
        supports_open_session: false,
        supports_continue_session: true,
        continue_ref: Some(json!({"acpSessionId": SESSION})),
        open_command: None,
    };
    let worker_ref = app.paths.worker_ref_file(task, run, round, node, attempt);
    write_json(&worker_ref, &original).unwrap();
    write_timeline_items(
        &app.paths.acp_timeline_file(task, run, round, node, attempt),
        &[agent_text(1, "output before interruption")],
    )
    .unwrap();

    original
}

struct BridgeFixture {
    app: App,
    desktop: tauri::App<MockRuntime>,
    listener: TcpListener,
    active: multica::state::ActiveRemoteRun,
    node: RuntimeLifecycleEvent,
    success: RuntimeLifecycleEvent,
    failure: RuntimeLifecycleEvent,
    turn: RuntimeLifecycleEvent,
}

async fn bridge_fixture() -> Option<BridgeFixture> {
    let (app, l) = interrupted_desktop_resume_fixture()?;
    prepare_worker(&app, &l);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let desktop = mock_desktop(
        &app,
        &l,
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let dir = app.paths.attempt_dir(
        &l.task_id,
        &l.run_id,
        &l.round_id,
        &l.node_id,
        &l.attempt_id,
    );
    write_timeline_items(
        &dir.join("acp.timeline.jsonl"),
        &[agent_text(1, "```completion-output\nready\n```")],
    )
    .unwrap();
    app.with_state(|state| {
        let checkpoints = state.remote_task_conversations.as_mut().unwrap();
        let mut row = checkpoints.remove("T").unwrap();
        row.session_id = None;
        checkpoints.insert("T-child".into(), row);
        (true, ())
    })
    .unwrap();
    let active = multica::state::ActiveRemoteRun {
        transcript_delivery: gold_band::app::observability::TranscriptDelivery::LocalOnly,
        workspace_id: "ws".into(),
        local_project_id: l.project_id.clone(),
        local_task_id: l.task_id.clone(),
        local_run_id: l.run_id.clone(),
        issue_id: Some("issue".into()),
        title: None,
        started_at: "1Z".into(),
        issue_kind: None,
    };
    let node = RuntimeLifecycleEvent::NodeCompleted {
        project_id: l.project_id.clone(),
        task_id: l.task_id.clone(),
        run_id: l.run_id.clone(),
        round_id: l.round_id.clone(),
        node_id: l.node_id.clone(),
        attempt_id: l.attempt_id.clone(),
        task_uuid: None,
        run_uuid: None,
        round_uuid: None,
        round_index: None,
        node_uuid: None,
        repo_root: app.paths.repo_root.to_string(),
        seq: None,
        node_name: l.node_id.clone(),
        agent_type: None,
        resolved_model: None,
        started_at: "1Z".into(),
        finished_at: None,
        outcome: "SUCCESS".into(),
        attempt_dir: dir.to_string(),
        suppress_sentinel: false,
        metrics_unit_kind: None,
        child_run_id: None,
    };
    let mut success = direct_run_completed(RunOutcome::Success);
    let mut failure = direct_run_completed(RunOutcome::Failure);
    let mut turn = acp_turn_finished(AcpTurnOutcome::Completed, false);
    for event in [&mut success, &mut failure, &mut turn] {
        match event {
            RuntimeLifecycleEvent::RunCompleted {
                project_id,
                node_id,
                attempt_dir,
                ..
            }
            | RuntimeLifecycleEvent::AcpTurnFinished {
                project_id,
                node_id,
                attempt_dir,
                ..
            } => {
                *project_id = l.project_id.clone();
                *node_id = l.node_id.clone();
                *attempt_dir = Some(dir.to_string());
            }
            _ => unreachable!(),
        }
    }

    Some(BridgeFixture {
        app,
        desktop,
        listener,
        active,
        node,
        success,
        failure,
        turn,
    })
}

#[tokio::test]
async fn node_delivery_bridge_never_submits_legacy_output_on_local_success_or_late_events() {
    use gold_band::memory::{Entry, MemoryService, Scope, WriteCommand};
    use multica::bridge::deliver_test_event;
    use multica::state::SharedMulticaState;

    let Some(BridgeFixture {
        app,
        desktop,
        listener,
        mut active,
        node,
        success,
        failure,
        turn,
    }) = bridge_fixture().await
    else {
        return;
    };
    // The interrupted-run fixture created its files before registering this isolated workspace.
    app.paths.replace_project_manifest_for_migration().unwrap();
    // The old bridge could publish both the Markdown in this attempt and a story in task memory.
    app.with_state(|state| {
        state
            .conversation_workspaces
            .push(gold_band::config::ConversationWorkspaceEntry {
                project_id: active.local_project_id.clone(),
                workspace_path: app.paths.repo_root.to_string(),
                name: "repo".into(),
                added_at: "1Z".into(),
            });
        (true, ())
    })
    .unwrap();
    MemoryService::new(
        app.paths.clone(),
        &active.local_project_id,
        Some(active.local_task_id.clone()),
    )
    .unwrap()
    .write(WriteCommand {
        scope: Scope::Task,
        key: "storyId".into(),
        expected_revision: None,
        entry: Some(Entry {
            key: "storyId".into(),
            value: "42".into(),
            desc: "story".into(),
        }),
    })
    .unwrap();
    let handle = desktop.handle();
    let shared = desktop.state::<SharedMulticaState>();
    let execute = async {
        shared
            .lock()
            .unwrap()
            .register_active_run("T-child", active.clone());
        for event in [node, success.clone(), success, turn.clone()] {
            deliver_test_event(handle, event, || {}).await;
        }
        let after_success = app.load_state().unwrap();
        assert!(shared.lock().unwrap().active_runs.is_empty());
        active.started_at = "2Z".into();
        shared
            .lock()
            .unwrap()
            .register_active_run("T-child", active.clone());
        deliver_test_event(handle, turn, || {}).await;
        deliver_test_event(handle, failure, || {}).await;
        after_success
    };
    let mut requests = Vec::new();
    let after_success = tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon(listener, &mut requests) => unreachable!(),
    };
    assert_eq!(
        requests
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [PIN, FAIL]
    );
    assert_eq!(
        after_success.remote_task_conversations.unwrap()["T-child"]
            .session_id
            .as_deref(),
        Some(SESSION)
    );
    assert!(after_success.remote_completed_tasks.is_empty());
    assert_eq!(requests[1].1["failure_reason"], "agent_error");
    assert!(shared.lock().unwrap().active_runs.is_empty());
    assert_eq!(
        app.load_state().unwrap().remote_completed_tasks[0].status,
        "failed"
    );
}

#[tokio::test]
async fn node_delivery_bridge_success_pins_session_before_delayed_node() {
    use multica::bridge::deliver_test_event;
    use multica::state::SharedMulticaState;
    let Some(BridgeFixture {
        app,
        desktop,
        listener,
        active,
        node,
        success,
        ..
    }) = bridge_fixture().await
    else {
        return;
    };
    let shared = desktop.state::<SharedMulticaState>();
    shared
        .lock()
        .unwrap()
        .register_active_run("T-child", active);
    let execute = async {
        // The terminal handler may finish before the last node's worker is scheduled.
        deliver_test_event(desktop.handle(), success, || {}).await;
        assert!(shared.lock().unwrap().active_runs.is_empty());
        let after_success = app.load_state().unwrap();
        deliver_test_event(desktop.handle(), node, || {}).await;
        after_success
    };
    let mut requests = Vec::new();
    let after_success = tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon(listener, &mut requests) => unreachable!(),
    };
    assert_eq!(
        requests
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [PIN]
    );
    assert_eq!(
        after_success.remote_task_conversations.unwrap()["T-child"]
            .session_id
            .as_deref(),
        Some(SESSION)
    );
    assert!(after_success.remote_completed_tasks.is_empty());
}

#[tokio::test]
async fn node_delivery_bridge_success_waits_for_inflight_pin() {
    use multica::bridge::deliver_test_event;
    use multica::state::SharedMulticaState;
    let Some(BridgeFixture {
        app,
        desktop,
        listener,
        active,
        node,
        success,
        ..
    }) = bridge_fixture().await
    else {
        return;
    };
    let shared = desktop.state::<SharedMulticaState>();
    shared
        .lock()
        .unwrap()
        .register_active_run("T-child", active);
    let (seen, first_pin) = tokio::sync::oneshot::channel();
    let mut seen = Some(seen);
    let status = |route: &str| {
        assert_eq!(route, PIN);
        assert_eq!(
            shared.lock().unwrap().active_runs["T-child"].started_at,
            "1Z"
        );
        if let Some(seen) = seen.take() {
            // The node committed its checkpoint, but the server has not accepted the pin.
            seen.send(()).unwrap();
            "503 Service Unavailable"
        } else {
            "200 OK"
        }
    };
    let execute = async {
        tokio::join!(deliver_test_event(desktop.handle(), node, || {}), async {
            first_pin.await.unwrap();
            deliver_test_event(desktop.handle(), success, || {}).await;
        },);
    };
    let mut requests = Vec::new();
    tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon_with_status(listener, &mut requests, status) => unreachable!(),
    }
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0].1["session_id"], SESSION);
    assert_eq!(requests[0], requests[1]);
    assert!(shared.lock().unwrap().active_runs.is_empty());
    assert!(app.load_state().unwrap().remote_completed_tasks.is_empty());
}

#[tokio::test]
async fn node_delivery_bridge_failure_does_not_retry_after_replacement() {
    use multica::bridge::deliver_test_event;
    use multica::state::SharedMulticaState;
    let Some(BridgeFixture {
        app,
        desktop,
        listener,
        mut active,
        failure,
        ..
    }) = bridge_fixture().await
    else {
        return;
    };
    let shared = desktop.state::<SharedMulticaState>();
    shared
        .lock()
        .unwrap()
        .register_active_run("T-child", active.clone());
    let before = app.load_state().unwrap().remote_task_conversations;
    active.started_at = "2Z".into();
    let mut replacement = Some(active);
    let status = |route: &str| {
        assert_eq!(route, FAIL);
        if let Some(run) = replacement.take() {
            // Replace while the first request is outstanding; acknowledge any stale retry
            // so an incorrect client fails on request count, not the timeout.
            shared.lock().unwrap().register_active_run("T-child", run);
            "503 Service Unavailable"
        } else {
            "200 OK"
        }
    };
    let mut requests = Vec::new();
    let execute = deliver_test_event(desktop.handle(), failure, || {});
    tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon_with_status(listener, &mut requests, status) => unreachable!(),
    }
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        shared.lock().unwrap().active_runs["T-child"].started_at,
        "2Z"
    );
    let after = app.load_state().unwrap();
    assert_eq!(after.remote_task_conversations, before);
    assert!(after.remote_completed_tasks.is_empty());
}

#[tokio::test]
async fn node_delivery_bridge_concurrent_failure_is_sent_once() {
    use multica::bridge::deliver_test_event;
    use multica::state::SharedMulticaState;
    let Some(BridgeFixture {
        app,
        desktop,
        listener,
        active,
        failure,
        ..
    }) = bridge_fixture().await
    else {
        return;
    };
    let shared = desktop.state::<SharedMulticaState>();
    shared
        .lock()
        .unwrap()
        .register_active_run("T-child", active);
    let handle = desktop.handle();
    // Poll both deliveries before the mock daemon can acknowledge either request.
    let execute = async {
        tokio::join!(
            deliver_test_event(handle, failure.clone(), || {}),
            deliver_test_event(handle, failure, || {}),
        );
    };
    let mut requests = Vec::new();
    tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon(listener, &mut requests) => unreachable!(),
    }
    assert_eq!(
        requests
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [FAIL]
    );
    let history = app.load_state().unwrap().remote_completed_tasks;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].remote_task_id, "T-child");
    assert_eq!(history[0].status, "failed");
    assert!(shared.lock().unwrap().active_runs.is_empty());
}

#[tokio::test]
async fn node_delivery_bridge_does_not_pin_fail_or_remove_a_replacement_generation() {
    use multica::bridge::deliver_test_event;
    use multica::state::SharedMulticaState;
    let Some(BridgeFixture {
        app,
        desktop,
        listener,
        active,
        node,
        success,
        failure,
        ..
    }) = bridge_fixture().await
    else {
        return;
    };
    let shared = desktop.state::<SharedMulticaState>();
    let before = app.load_state().unwrap().remote_task_conversations;
    let execute = async {
        for event in [node, success, failure] {
            shared
                .lock()
                .unwrap()
                .register_active_run("T-child", active.clone());
            deliver_test_event(desktop.handle(), event, || {
                let mut replacement = active.clone();
                replacement.started_at = "2Z".into();
                shared
                    .lock()
                    .unwrap()
                    .register_active_run("T-child", replacement);
            })
            .await;
            assert_eq!(
                shared.lock().unwrap().active_runs["T-child"].started_at,
                "2Z"
            );
        }
    };
    let mut requests = Vec::new();
    tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon(listener, &mut requests) => unreachable!(),
    }
    assert!(requests.is_empty(), "{requests:?}");
    let after = app.load_state().unwrap();
    assert_eq!(after.remote_task_conversations, before);
    assert!(after.remote_completed_tasks.is_empty());
}

#[tokio::test]
async fn node_delivery_remote_resume_refuses_without_claiming_or_consuming_the_offer() {
    let Some((app, locator)) = interrupted_desktop_resume_fixture() else {
        return;
    };
    prepare_worker(&app, &locator);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let desktop = mock_desktop(
        &app,
        &locator,
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let path = app.paths.run_file(&locator.task_id, &locator.run_id);
    let mut paused: RunState = read_json(&path).unwrap();
    let checkpoint = app.load_state().unwrap().remote_task_conversations;
    for marker in [None, Some(true)] {
        paused.execution.remote_managed = marker;
        write_json(&path, &paused).unwrap();
        let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
        let error = tokio::select! {
            result = timeout(WAIT, resume(&desktop, &app, &locator)) => result.unwrap().unwrap_err(),
            _ = listener.accept() => panic!("remote resume must fail before contacting the daemon"),
        };
        assert_eq!(error.code, "multica.node-delivery-unavailable");
        let manual = multica::commands::resume::with_live_execution(
            desktop.handle(),
            app.clone_for_background(),
            &locator.task_id,
            &locator.run_id,
        );
        assert_eq!(
            manual.err().unwrap().code,
            "multica.node-delivery-unavailable"
        );
        assert_eq!(
            app.inspect_runtime_resume(locator.clone()).unwrap().offer,
            offer
        );
        assert_eq!(
            app.load_state().unwrap().remote_task_conversations,
            checkpoint
        );
        assert!(
            desktop
                .state::<multica::state::SharedMulticaState>()
                .lock()
                .unwrap()
                .active_runs
                .is_empty()
        );
    }
}

#[tokio::test]
async fn node_delivery_local_resume_continues_the_original_worker_without_remote_calls() {
    let Some((app, locator)) = interrupted_desktop_resume_fixture() else {
        return;
    };
    let original = prepare_worker(&app, &locator);
    let (task, run, round, node, attempt) = (
        &locator.task_id,
        &locator.run_id,
        &locator.round_id,
        &locator.node_id,
        &locator.attempt_id,
    );
    let worker_ref = app.paths.worker_ref_file(task, run, round, node, attempt);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let desktop = mock_desktop(&app, &locator, url);
    let (calls, mut invocations) = tokio::sync::mpsc::channel(2);
    let (done, mut settled) = tokio::sync::mpsc::channel(1);
    let app = App::with_provider(app.paths.repo_root.clone(), Box::new(ResumedWorker(calls)))
        .with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(
                event,
                RuntimeLifecycleEvent::RunCompleted { .. }
                    | RuntimeLifecycleEvent::RunPaused { .. }
            ) {
                let _ = done.try_send(event);
            }
        }));
    app.with_state(|state| {
        state.remote_task_conversations = None;
        (true, ())
    })
    .unwrap();
    assert!(
        multica::commands::resume::with_live_execution(
            desktop.handle(),
            app.clone_for_background(),
            task,
            run,
        )
        .is_ok()
    );
    let execute = async {
        let started = resume(&desktop, &app, &locator).await.unwrap();
        (started, settled.recv().await.unwrap())
    };
    let (started, terminal) = tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        _ = listener.accept() => panic!("local resume must not contact the daemon"),
    };
    assert_eq!(started.id, *run);
    assert_eq!(started.task_uuid.as_deref(), Some("task-instance-a"));
    assert_eq!(started.uuid.as_deref(), Some("run-instance-a"));
    assert!(matches!(
        terminal,
        RuntimeLifecycleEvent::RunCompleted {
            outcome: RunOutcome::Success,
            ..
        }
    ));
    let call = invocations.try_recv().unwrap();
    assert!(invocations.try_recv().is_err(), "provider invoked twice");
    let ctx = &call.runtime_context;
    assert_eq!(ctx.project_id, locator.project_id);
    assert_eq!(
        (
            &ctx.task_id,
            &ctx.run_id,
            &ctx.round_id,
            &ctx.node_id,
            &ctx.attempt_id
        ),
        (task, run, round, node, attempt)
    );
    assert_eq!(call.session_mode, SessionMode::Continue);
    assert_eq!(call.continue_ref, original.continue_ref);
    assert_eq!(
        read_json::<WorkerRefState>(&worker_ref)
            .unwrap()
            .continue_ref,
        original.continue_ref
    );
    assert_eq!(
        call.runtime_control_intent,
        provider::RuntimeControlIntent::Resume
    );
    assert_eq!(call.resume_prompt_id.as_deref(), Some("resume-review"));
    assert_eq!(call.prompt_display.unwrap().display_text, INPUT);
}
