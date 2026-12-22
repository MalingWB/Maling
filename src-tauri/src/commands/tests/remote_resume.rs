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
const PENDING: &str = "GET /api/daemon/runtimes/runtime/tasks/pending";
const STATUS: &str = "POST /api/daemon/tasks/batch-status";
const CLAIM: &str = "POST /api/daemon/runtimes/runtime/tasks/T-child/claim";
const START: &str = "POST /api/daemon/tasks/T-child/start";
const MESSAGES: &str = "POST /api/daemon/tasks/T-child/messages";
const USAGE: &str = "POST /api/daemon/tasks/T-child/usage";
const COMPLETE: &str = "POST /api/daemon/tasks/T-child/complete";
const FAIL: &str = "POST /api/daemon/tasks/T-child/fail";
const RELEASE: &str = "POST /api/daemon/runtimes/runtime/tasks/T-child/release";
const CHECK_START: &str = "GET /api/daemon/tasks/T-child/status";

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
    // Seed the on-disk checkpoint before startup, including fields an older reader ignores.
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
async fn serve_daemon(
    listener: TcpListener,
    requests: &mut Vec<(String, Value)>,
    mut reply_for: impl FnMut(&str, &mut Value) -> u16,
) {
    let child = json!({"id":"T-child", "parent_task_id":"T", "agent_id":"agent",
        "issue_id":"issue", "status":"queued"});
    let mut other = child.clone();
    other["id"] = json!("other-child");
    other["agent_id"] = json!("another-agent");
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
        let mut response = match route.as_str() {
            PENDING => json!([other, child]),
            STATUS => json!([{"task_id":"T-child", "task_status":"queued",
                "issue_id":"issue", "issue_status_category":"in_progress"}]),
            CLAIM => {
                let mut claimed = child.clone();
                claimed["status"] = json!("dispatched");
                claimed["prior_session_id"] = json!(SESSION);
                json!({"task":claimed})
            }
            START | MESSAGES | USAGE | COMPLETE | FAIL | RELEASE => json!({}),
            CHECK_START => json!({"status":"dispatched"}),
            _ => panic!("unexpected daemon request: {route}"),
        };
        let status = reply_for(&route, &mut response);
        let response = response.to_string();
        requests.push((route, body));
        let reply = format!(
            "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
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

fn record_usage(dir: &camino::Utf8Path, seq: u64, tokens: u64) {
    use gold_band::acp::usage::{AcpPromptTokenUsage, append_prompt_completed};
    let usage = AcpPromptTokenUsage {
        input_tokens: Some(tokens),
        output_tokens: Some(tokens * 2),
        ..Default::default()
    };
    append_prompt_completed(
        &dir.join("acp.prompt-usage.jsonl"),
        &format!("turn-{seq}"),
        seq,
        "1Z",
        None,
        &usage,
        Some("anthropic"),
        Some("test-model"),
    )
    .unwrap();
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
        record_usage(&req.attempt_dir, 2, 20);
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

#[tokio::test]
async fn ws78455_desktop_resume_does_not_query_pending_twice_on_double_click() {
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
    let first = resume(&desktop, &app, &locator);
    tokio::pin!(first);
    let competing_click = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with(PENDING));
        while line != "\r\n" {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        }
        // The first click still owns the local Run; the server has sent no reply.
        let second = tokio::select! {
            result = resume(&desktop, &app, &locator) => result.unwrap_err(),
            _ = listener.accept() => panic!("duplicate pending request"),
        };
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]")
            .await
            .unwrap();
        second
    };
    let (first, second) = timeout(WAIT, async { tokio::join!(first, competing_click) })
        .await
        .unwrap();
    assert_eq!(
        first.unwrap_err().params["reason"],
        "multica.task-not-found"
    );
    assert_eq!(second.code, "runtime.continue-already-active");
}

#[tokio::test]
async fn ws78455_desktop_resume_refuses_unconfirmed_retry_without_consuming_the_offer() {
    let Some((app, locator)) = interrupted_desktop_resume_fixture() else {
        return;
    };
    prepare_worker(&app, &locator);
    let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
    for (case, expected) in [
        ("no-child", vec![PENDING]),
        ("unavailable", vec![PENDING]),
        ("taken", vec![PENDING, STATUS, CLAIM]),
        ("lost-claim", vec![PENDING, STATUS, CLAIM]),
        ("stale-binding", vec![PENDING, STATUS, CLAIM, RELEASE]),
        (
            "rebound-at-start",
            vec![PENDING, STATUS, CLAIM, START, FAIL],
        ),
        (
            "start-rejected",
            vec![PENDING, STATUS, CLAIM, START, CHECK_START, RELEASE],
        ),
        ("wrong-instance", vec![]),
        ("legacy-checkpoint", vec![]),
        ("non-issue-after-restart", vec![]),
        ("missing-workflow", vec![]),
        ("missing-worker", vec![]),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let desktop = mock_desktop(
            &app,
            &locator,
            format!("http://{}", listener.local_addr().unwrap()),
        );
        if matches!(
            case,
            "wrong-instance" | "legacy-checkpoint" | "non-issue-after-restart"
        ) {
            app.with_state(|state| {
                let row = state
                    .remote_task_conversations
                    .as_mut()
                    .unwrap()
                    .get_mut("T")
                    .unwrap();
                if case == "legacy-checkpoint" {
                    row.owner = None;
                } else if case == "non-issue-after-restart" {
                    row.owner.as_mut().unwrap().issue_id = None;
                } else {
                    row.owner.as_mut().unwrap().run_uuid.push_str("-other");
                }
                (true, ())
            })
            .unwrap();
        }
        let snapshot = app
            .paths
            .workflow_snapshot_file(&locator.task_id, &locator.run_id);
        let original = (case == "missing-workflow").then(|| std::fs::read(&snapshot).unwrap());
        if original.is_some() {
            std::fs::remove_file(&snapshot).unwrap();
        }
        if case == "missing-worker" {
            let path = app.paths.worker_ref_file(
                &locator.task_id,
                &locator.run_id,
                &locator.round_id,
                &locator.node_id,
                &locator.attempt_id,
            );
            std::fs::remove_file(path).unwrap();
        }
        let before = app.load_state().unwrap().remote_task_conversations;
        let mut requests = Vec::new();
        let reply = |route: &str, body: &mut Value| {
            match (case, route) {
                ("no-child", PENDING) => {
                    *body = json!([]);
                }
                ("unavailable", PENDING) => return 403,
                ("taken", CLAIM) => return 409,
                ("lost-claim", CLAIM) => {
                    *body = json!({});
                }
                ("stale-binding", CLAIM) | ("rebound-at-start", START) => {
                    *desktop.state::<WorkspaceSync>().binding().unwrap() += 1;
                }
                ("start-rejected", START) => return 409,
                _ => {}
            }
            200
        };
        let error = tokio::select! {
            result = timeout(WAIT, resume(&desktop, &app, &locator)) => result.unwrap().unwrap_err(),
            () = serve_daemon(listener, &mut requests, reply) => unreachable!(),
        };
        assert_eq!(
            requests.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>(),
            expected,
            "{case}: {error:?}"
        );
        if case == "lost-claim" {
            assert_eq!(error.code, "multica.network-failed");
        }
        if case == "rebound-at-start" {
            // This start was acknowledged. Do not misdiagnose a known local rejection as a lost ACK.
            assert_eq!(
                requests[4].1["error"],
                "execution handoff not confirmed; terminated to avoid orphan run"
            );
            assert_eq!(requests[4].1["failure_reason"], "timeout");
        }
        if case == "taken" {
            assert_eq!(error.code, "multica.claim-conflict");
        }
        assert_eq!(
            app.inspect_runtime_resume(locator.clone()).unwrap().offer,
            offer,
            "{case}"
        );
        assert_eq!(
            app.load_state().unwrap().remote_task_conversations,
            before,
            "{case}"
        );
        if let Some(data) = original {
            std::fs::write(snapshot, data).unwrap();
        }
        let shared = desktop.state::<multica::state::SharedMulticaState>();
        let state = shared.lock().unwrap();
        assert!(state.active_runs.is_empty(), "{case}");
    }
}

#[tokio::test]
async fn ws78455_desktop_resume_parallel_parent_does_not_need_an_acp_reference() {
    let Some((app, locator)) = interrupted_desktop_resume_fixture() else {
        return;
    };
    // Paused before the first branch starts. The group is a coordinator, not an ACP Worker.
    let node = app.paths.node_file(
        &locator.task_id,
        &locator.run_id,
        &locator.round_id,
        &locator.node_id,
        &locator.attempt_id,
    );
    let mut paused: NodeState = read_json(&node).unwrap();
    paused.node_type = gold_band::domain::NodeType::ParallelGroup;
    gold_band::runtime::write_node_state(&node, &paused).unwrap();
    write_json(&app.paths.workflow_snapshot_file(&locator.task_id, &locator.run_id), &json!({
        "version":gold_band::domain::VERSION, "id":"parallel", "entry":locator.node_id,
        "nodes":[
            {"id":locator.node_id,"type":"parallel-group","maxParallel":2,
             "branches":[{"id":"a","stages":["first"]},{"id":"b","stages":["second"]}]},
            {"id":"first","type":"worker","provider":"claude-acp","prompt_envelope":"raw-agent"},
            {"id":"second","type":"worker","provider":"claude-acp","prompt_envelope":"raw-agent"}
        ],
        "edges":[{"from":locator.node_id,"to":"$end","on":"success"},
                 {"from":locator.node_id,"to":"$end","on":"failure"}]
    })).unwrap();
    app.preflight_runtime_resume(&locator.task_id, &locator.run_id)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let desktop = mock_desktop(
        &app,
        &locator,
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let mut requests = Vec::new();
    // Stop at pending: only testing eligibility, not actually launching branches.
    let result = tokio::select! {
        result = timeout(WAIT, resume(&desktop, &app, &locator)) => result.unwrap(),
        () = serve_daemon(listener, &mut requests, |_, body| { *body = json!([]); 200 }) => unreachable!(),
    };
    assert_eq!(
        requests,
        vec![(PENDING.to_string(), Value::Null)],
        "{result:?}"
    );
}

#[tokio::test]
async fn ws78455_desktop_resume_cannot_succeed_after_reporter_is_revoked_during_launch() {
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
    let registry = desktop
        .state::<transcript::TranscriptRegistry>()
        .inner()
        .clone();
    desktop.manage(multica::commands::resume::BeforeReporterCommit(Box::new(
        move || registry.reset(1),
    )));
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let app = App::with_provider(app.paths.repo_root.clone(), Box::new(ResumedWorker(tx)));
    let mut requests = Vec::new();
    let result = tokio::select! {
        result = timeout(WAIT, resume(&desktop, &app, &locator)) => result.unwrap(),
        () = serve_daemon(listener, &mut requests, |_, _| 200) => unreachable!(),
    };
    assert!(
        result.is_err(),
        "revoked handoff must not acknowledge local-only execution"
    );
    assert_eq!(
        requests.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>(),
        [PENDING, STATUS, CLAIM, START, FAIL]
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

#[tokio::test]
async fn ws78455_desktop_resume_claims_retry_child_and_reports_only_new_output() {
    continue_workflow(Execution::Restart).await;
}

#[tokio::test]
async fn ws78455_desktop_resume_reuses_current_claim_only_with_its_live_reporter() {
    continue_workflow(Execution::Live).await;
}

#[tokio::test]
async fn ws78455_desktop_resume_does_not_require_issue_retry_for_live_non_issue_workflow() {
    continue_workflow(Execution::LiveNonIssue).await;
}

#[tokio::test]
async fn ws78455_manual_submission_rechecks_the_claim_after_preparation() {
    continue_workflow(Execution::RevokedBeforeCommit).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Execution {
    Restart,
    Live,
    LiveNonIssue,
    RevokedBeforeCommit,
}

async fn continue_workflow(case: Execution) {
    let already_claimed = case != Execution::Restart;
    let issue = (case != Execution::LiveNonIssue).then_some("issue");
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
    // The original task already owns this turn. Only the worker's next turn belongs to T′.
    record_usage(
        &app.paths.attempt_dir(task, run, round, node, attempt),
        1,
        100,
    );
    desktop
        .state::<transcript::TranscriptRegistry>()
        .subscribe_boundaries(&app.lifecycle_bus);
    if already_claimed {
        let path = app.paths.run_file(task, run);
        let mut paused: RunState = read_json(&path).unwrap();
        paused.execution.remote_managed = Some(true);
        paused.pause_reason = Some(PauseReason::RuntimeAbnormal);
        write_json(&path, &paused).unwrap();
        let config = desktop.state::<DesktopState>().context().unwrap().config;
        let claimed = multica::client::RemoteTask {
            id: "T-child".into(),
            agent_id: Some("agent".into()),
            issue_id: issue.map(str::to_owned),
            ..Default::default()
        };
        app.with_state(|state| {
            let map = state.remote_task_conversations.as_mut().unwrap();
            let mut row = map.remove("T").unwrap();
            row.owner = multica::commands::retry_owner(
                &config,
                "ws",
                "runtime",
                &claimed,
                &locator.project_id,
                paused.task_uuid.as_deref(),
                paused.uuid.as_deref(),
            );
            map.insert("T-child".into(), row);
            (true, ())
        })
        .unwrap();
        let shared = desktop.state::<multica::state::SharedMulticaState>();
        shared.lock().unwrap().register_active_run(
            "T-child",
            multica::state::ActiveRemoteRun {
                transcript_delivery: Default::default(),
                workspace_id: "ws".into(),
                local_project_id: locator.project_id.clone(),
                local_task_id: task.clone(),
                local_run_id: run.clone(),
                issue_id: issue.map(str::to_owned),
                title: None,
                started_at: paused.started_at,
                issue_kind: None,
                run_mode: "workflow".into(),
                dpms_required: false,
                claim_system_story_id: None,
                confirmed_dpms_report: None,
                rejected_dpms_report: None,
            },
        );
        let current_action = || {
            multica::commands::resume::with_live_execution(
                desktop.handle(),
                app.clone_for_background(),
                task,
                run,
            )
        };
        // Manual-check / retry and original-session continue require the same live reporter.
        assert!(current_action().is_err());
        assert_eq!(
            resume(&desktop, &app, &locator).await.unwrap_err().code,
            "runtime.continue-not-available"
        );
        let usage = transcript::resume_usage_boundary(
            &app.paths.run_dir(task, run),
            app.resume_usage_attempt_dirs(task, run),
        );
        transcript::admit_run(
            desktop.handle(),
            0,
            &locator.project_id,
            "T-child",
            task,
            run,
            None,
            transcript::UsageClaim::Reused(usage),
            None,
            false,
        )
        .unwrap()
        .unwrap()
        .commit();
        if case == Execution::RevokedBeforeCommit {
            let node_path = app.paths.node_file(task, run, round, node, attempt);
            let mut manual: NodeState = read_json(&node_path).unwrap();
            manual.manual_check_pending = true;
            gold_band::runtime::write_node_state(&node_path, &manual).unwrap();
            let mut pending: RunState = read_json(&path).unwrap();
            pending.pause_reason = Some(PauseReason::WaitingForUserInput);
            write_json(&path, &pending).unwrap();
            let prepared = current_action().unwrap();
            prepared
                .validate_manual_check_submission(task, run, round, node, attempt)
                .unwrap();
            let before = std::fs::read(&path).unwrap();
            *desktop.state::<WorkspaceSync>().binding().unwrap() += 1;
            desktop.state::<transcript::TranscriptRegistry>().reset(1);
            let result =
                prepared.submit_manual_check(task, run, round, node, attempt, NodeOutcome::Success);
            assert!(
                result.is_err(),
                "a revoked execution advanced the manual check"
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
            return;
        }
        assert!(current_action().is_ok());
    }
    let mut requests = Vec::new();
    let execute = async {
        let started = resume(&desktop, &app, &locator).await.unwrap();
        let terminal = settled.recv().await.unwrap();
        let checkpoints = app.load_state().unwrap().remote_task_conversations.unwrap();
        assert!(!checkpoints.contains_key("T"));
        let current = &checkpoints["T-child"];
        assert_eq!(current.session_id.as_deref(), Some(SESSION));
        assert_eq!(current.owner.as_ref().unwrap().agent_id, "agent");
        multica::bridge::deliver_test_terminal(desktop.handle(), terminal.clone()).await;
        (started, terminal)
    };
    let (started, terminal) = tokio::select! {
        result = timeout(WAIT, execute) => result.unwrap(),
        () = serve_daemon(listener, &mut requests, |_, _| 200) => unreachable!(),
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

    let routes: Vec<_> = requests.iter().map(|(route, _)| route.as_str()).collect();
    let reported = if already_claimed {
        assert_eq!(routes, [MESSAGES, USAGE, USAGE, COMPLETE]);
        &requests[..]
    } else {
        assert_eq!(
            routes,
            [
                PENDING, STATUS, CLAIM, START, MESSAGES, USAGE, USAGE, COMPLETE
            ],
            "original ACP session resumed with user input and completed; expected one T-child claim and report"
        );
        assert_eq!(requests[1].1["task_ids"], json!(["T-child"]));
        assert_eq!(requests[3].1["force_fresh_session"], false);
        &requests[4..]
    };
    let state = app.load_state().unwrap();
    assert_eq!(state.remote_completed_tasks.len(), 1);
    assert_eq!(state.remote_completed_tasks[0].remote_task_id, "T-child");
    assert_eq!(state.remote_completed_tasks[0].status, "completed");
    // Node boundary and final drain both replace the same cumulative total.
    // Neither may rebill the 100/200 tokens already owned by the parent.
    assert_eq!(reported[1], reported[2]);
    let usage = reported[1].1["usage"].as_array().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["input_tokens"], 20);
    assert_eq!(usage[0]["output_tokens"], 40);
    assert_eq!(reported[3].1["session_id"], SESSION);
    assert_eq!(
        reported[0].1["messages"],
        json!([{"seq":1, "type":"text", "content":OUTPUT}])
    );
}
