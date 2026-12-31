//! Contract-level HTTP integration for the real gateway: claim -> start ->
//! real ACP direct execution -> review in the original run -> explicit submission.

use super::*;
use crate::multica::client::RUNTIME_TASK_DELIVERY_V1;
use crate::multica::task::{
    delivery_actions::{LocalDeliveryRequest, get_local_delivery_state, submit_local_delivery},
    execute::start_remote_queued_task,
    gateway::{HttpGateway, TokenKey, apply_registration},
    pending::{LocalPendingQuery, list_local_pending_submissions},
    tests::execute::{completion, direct_request as start_request},
};
use gold_band::{
    acp::client,
    app::multica_task::InputFile,
    config::RemoteRetryOwner,
    multica_delivery::{
        BlockCategory, DefectSeverity, Delivery, FoundStage, NewDefect,
        local::{
            CreateDefectReply, CreateDefectRequest, DeliveryStore, EvidenceRef, InputsError,
            NodeState, ResourceRef, SubmissionReply, SubmissionRequest, UploadReply, UploadRequest,
            VerificationRequest,
        },
    },
    storage::{StoragePathConfig, active_storage_path_config, configure_storage_paths},
};
use serde_json::json;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use tauri::test::MockRuntime;
use uuid::Uuid;

fn core_exe() -> String {
    std::env::var("GB_TEST_CORE_ACP_EXE")
        .expect("set GB_TEST_CORE_ACP_EXE to the core libtest executable")
}

fn fixture_adapter(exe: String, fixture: &str) -> AcpAdapterConfig {
    let path = std::path::Path::new(&exe);
    assert!(
        path.is_absolute() && path.is_file(),
        "GB_TEST_CORE_ACP_EXE must be an absolute file path"
    );
    AcpAdapterConfig {
        command: exe,
        args: [
            "--ignored",
            "--exact",
            "acp::client::tests::doctor_adapter_fixture",
            "--nocapture",
        ]
        .map(str::to_owned)
        .to_vec(),
        display_name: AGENT.into(),
        env: [("GOLD_BAND_DOCTOR_FIXTURE".into(), fixture.into())].into(),
    }
}

/// Minimal sequential HTTP/1.1 mock: one request per connection, replies in
/// order, captures raw request text for assertions.
pub(super) fn mock_http(
    responses: Vec<(u16, String)>,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    mock_with_reporting(responses, None)
}

// A reporting batch never consumes a scripted business response. Stop exactly
// at the last business request, not after a fixed delay or number of batches.
fn mock_with_reporting(
    responses: Vec<(u16, String)>,
    reporting_status: Option<u16>,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut requests = Vec::new();
        let mut responses = responses.into_iter();
        while responses.len() > 0 {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            panic!("mock server did not receive all requests: {requests:?}");
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("mock server accept failed: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut buffer = [0_u8; 8192];
            loop {
                if let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&raw[..pos]).to_string();
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if raw.len() >= pos + 4 + content_length {
                        break;
                    }
                }
                match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&buffer[..n]),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&raw).to_string();
            let (status, body) = match reporting_status {
                Some(200) if is_transcript(&request) => (200, transcript::REPORT_OK.to_owned()),
                Some(status) if is_transcript(&request) => (status, "{}".to_owned()),
                _ => responses.next().unwrap(),
            };
            requests.push(request);
            let redirect = if (300..400).contains(&status) {
                let location = if body.is_empty() {
                    "/attachment-body"
                } else {
                    &body
                };
                format!("Location: {location}\r\n")
            } else {
                String::new()
            };
            let response = format!(
                "HTTP/1.1 {status} OK\r\n{redirect}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (format!("http://{address}"), handle)
}

fn is_transcript(request: &str) -> bool {
    request.starts_with("POST /api/daemon/tasks/remote-task/report ")
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn request_body(request: &str) -> &str {
    request
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

/// `tracing` events of the calling thread while a gateway call runs, as their field
/// maps. The gateway sends and logs on its caller's thread.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<serde_json::Value>>>);

struct Fields<'a>(&'a mut serde_json::Map<String, serde_json::Value>);

impl tracing::field::Visit for Fields<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), json!(value));
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.0.insert(field.name().to_owned(), json!(value));
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().to_owned(), json!(value));
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.insert(field.name().to_owned(), json!(value));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), json!(format!("{value:?}")));
    }
}

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = serde_json::Map::new();
        event.record(&mut Fields(&mut fields));
        self.0
            .lock()
            .unwrap()
            .push(serde_json::Value::Object(fields));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Send a conclusion while recording what the gateway logs about its acceptance.
fn send_recorded(
    gateway: &HttpGateway<MockRuntime>,
    target: &Target,
    task: &DeliveryTask,
    delivery: &Delivery,
) -> (SubmissionReply, Vec<serde_json::Value>) {
    let events = Events::default();
    let reply = tracing::subscriber::with_default(events.clone(), || {
        gateway.send(
            target,
            SubmissionRequest {
                task,
                revision: 2,
                operation_id: Uuid::new_v4(),
                delivery,
                attachment_ids: Vec::new(),
            },
        )
    });
    let recorded = events.0.lock().unwrap().clone();
    let checks: Vec<serde_json::Value> = recorded
        .into_iter()
        .filter(|fields| fields["code"] == "multica.conclusion_accepted")
        .collect();
    (reply, checks)
}

#[test]
fn managed_transcript_reports_tool_data_and_closes_a_paused_run() {
    use gold_band::app::AcpLiveEventContext;
    use gold_band::provider::AcpLiveTimelinePosition;
    let Some(home) = isolated_home() else { return };
    let (base, server) = mock_with_reporting(vec![(200, "{}".into())], Some(200));
    let adapter = offline_adapter(&home);
    let (app, project, target) = configured_desktop(home, adapter, base);
    let desktop = app.state::<DesktopState>();
    let worker = desktop.app().unwrap();
    let client = crate::multica::bridge::multica_client(&desktop.context().unwrap()).unwrap();
    let sender = client.clone();
    let registry = app.state::<transcript::TranscriptRegistry>();
    let (_local, prepared) = worker.prepare_conversation_run(&command()).unwrap();
    let run = prepared.run();
    let report = registry
        .managed(
            target.generation,
            REMOTE,
            &target.scope.runtime_id,
            Arc::new(move || Some(sender.clone())),
            Default::default(),
            INPUT,
            worker.paths.run_dir(&run.task_id, &run.id),
        )
        .unwrap();
    let (worker, drain) = report.attach(worker, run, |_, _| {});
    let mut context = AcpLiveEventContext {
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        run_id: run.id.clone(),
        round_id: run.current_round.clone().unwrap(),
        node_id: run.current_node.clone().unwrap(),
        attempt_id: run.current_attempt.clone().unwrap(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let emit = |ctx, seq, update| {
        let event = gold_band::acp::events::normalize_session_update(seq, None, &update);
        worker.acp_live_update_for(ctx).unwrap()(&event, AcpLiveTimelinePosition::transient(1))
            .unwrap()
    };
    let tools = [
        (
            "Write",
            "edit",
            json!({"file_path":"private/result.json", "content":"unapproved draft"}),
            "file written",
        ),
        ("Bash", "execute", json!({"command":"pwd"}), "/workspace"),
        (
            "Read",
            "read",
            json!({"file_path":"private/result.json"}),
            "unapproved draft",
        ),
    ];
    for (index, (title, kind, input, output)) in tools.iter().enumerate() {
        emit(
            context.clone(),
            index as u64 + 1,
            json!({"sessionUpdate":"tool_call", "toolCallId":format!("tool-{index}"), "kind":kind,
                "status":"completed", "title":title, "rawInput":input, "rawOutput":output}),
        );
    }
    // Same display IDs, but the task's UUID no longer belongs to this producer.
    context.task_uuid = Some("different".into());
    emit(
        context.clone(),
        4,
        json!({"sessionUpdate":"agent_message_chunk", "content":{"type":"text", "text":"unrelated run"}}),
    );
    worker.emit_lifecycle_event(RuntimeLifecycleEvent::RunPaused {
        event_id: "pause".into(),
        occurred_at: run.started_at.clone(),
        scheduled_occurrence_id: None,
        project_id: project,
        task_id: context.task_id,
        task_uuid: run.task_uuid.clone(),
        run_id: context.run_id,
        round_id: context.round_id,
        node_id: context.node_id,
        attempt_id: context.attempt_id,
        node_label: "fixture-node".into(),
        pause_reason: gold_band::domain::PauseReason::ErrorBlocked,
        task_title: None,
    });
    drop(drain);
    // End the loopback server after the actual drain without an idle timeout.
    tauri::async_runtime::block_on(client.daemon_complete_task(REMOTE, None));
    let requests = server.join().unwrap();
    let messages: Vec<_> = requests
        .iter()
        .filter(|r| is_transcript(r))
        .flat_map(|r| {
            let body: serde_json::Value = serde_json::from_str(request_body(r)).unwrap();
            assert_eq!(body["runtime_id"], target.scope.runtime_id);
            body["messages"].as_array().cloned().unwrap_or_default()
        })
        .collect();
    let serial = json!(messages).to_string();
    assert!(!serial.contains("unrelated run"), "{serial}");
    for (tool, _, input, output) in tools {
        assert!(
            messages
                .iter()
                .any(|m| m["type"] == "tool_use" && m["tool"] == tool && m["input"] == input),
            "{serial}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m["type"] == "tool_result" && m["tool"] == tool && m["output"] == output),
            "{serial}"
        );
    }
    assert!(messages.iter().any(|m| m["type"] == "error"), "{serial}");
}

const FILE_DELIVERY_CAPABILITIES: &[&str] =
    &["runtime-task-delivery-v1", "runtime-flow-file-delivery-v1"];

fn claim_with_inputs() -> String {
    let mut claim: serde_json::Value =
        serde_json::from_str(&claim_response("direct fixture request")).unwrap();
    claim["task"]["flow"]["inputs"] = json!([]);
    claim.to_string()
}

fn claim_response(content: &str) -> String {
    json!({
        "task": {
            "id": REMOTE,
            "runtime_id": "runtime",
            "workspace_id": "ws",
            "issue_id": "issue-1",
            "agent_id": "agent-1",
            "issue_description": content,
            "status": "dispatched",
            "flow": {
                "run": { "id": "flow-run-1" },
                "node": { "id": "node-1" },
                "round": 1,
                "output_schema": []
            },
            "auth_token": "mat_http_fixture"
        }
    })
    .to_string()
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn http_gateway_claims_starts_executes_and_submits_pass_over_contract_http() {
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    // Even an unavailable reporting service must not change the result of delivery.
    let (base, server) = mock_with_reporting(
        vec![
            (200, claim_response("direct fixture request")),
            (200, "{}".into()),
            (200, "{}".into()),
        ],
        Some(503),
    );
    let (app, project, target) = configured_desktop(
        home,
        fixture_adapter(exe, "direct-delivery-transcript"),
        base,
    );
    let desktop = app.state::<DesktopState>();
    let paths = desktop.app().unwrap().paths.clone();
    let mut expected_repositories = Vec::new();
    for name in ["api", "web"] {
        let root = paths.repo_root.join(name);
        std::fs::create_dir_all(&root).unwrap();
        let remote = format!("https://git.example.invalid/team/{name}.git");
        for args in [vec!["init"], vec!["remote", "add", "origin", &remote]] {
            let output = gold_band::process::background_command("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        expected_repositories.push(remote);
    }
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    app.manage::<Arc<dyn Gateway>>(Arc::new(HttpGateway::<MockRuntime>::new(
        app.handle().clone(),
    )));

    let (events, completed) = mpsc::sync_channel(4);
    desktop
        .lifecycle_bus()
        .subscribe_inline(Arc::new(move |event| {
            if matches!(event, RuntimeLifecycleEvent::RunCompleted { .. }) {
                let _ = events.try_send(event);
            }
        }));
    let mut request = start_request(
        &target,
        &registration_id,
        &project,
        "direct fixture request",
    );
    request.input.content.push_str("\n\nextra context");
    let settle = completion(&app, &request);
    let started = start_remote_queued_task(app.handle().clone(), request)
        .await
        .expect("real HTTP gateway should confirm the start");
    assert_eq!(started.project_id, project);
    assert!(started.task_uuid.is_some());
    let vm = settle.await;
    assert_eq!(vm["runId"], started.run_id);

    let mut task_id = None;
    let mut collected = Vec::new();
    for event in completed.try_iter() {
        if let RuntimeLifecycleEvent::RunCompleted { task_id: id, .. } = &event {
            task_id = Some(id.clone());
        }
        collected.push(event);
    }
    let direct = task_id
        .map(|id| client::close_direct_conversation(&project, &id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();

    assert_eq!(vm["locator"]["remoteTaskId"], REMOTE);
    assert_eq!(vm["runStatus"], "completed");
    assert_eq!(vm["runOutcome"], "success");
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert!(vm["delivery"].get("confirmed").is_none());
    assert_eq!(vm["delivery"]["submission"], json!({"state": "none"}));
    for event in collected {
        deliver_test_event(app.handle(), event, || {}).await;
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));

    // The worker is gone. Its original run and the pending list must still resolve
    // the same draft; only the explicit command may consume the retained claim.
    let session = get_local_delivery_state(app.handle().clone(), started)
        .await
        .unwrap()
        .expect("the completed session still owns a pending delivery");
    let session = json!(session);
    assert_eq!(session["locator"], vm["locator"]);
    assert_eq!(session["delivery"], vm["delivery"]);
    let page = list_local_pending_submissions(
        app.handle().clone(),
        LocalPendingQuery {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            category: "draft".into(),
            cursor: None,
            registration_id: Some(registration_id),
        },
    )
    .await
    .unwrap();
    let page = json!(page);
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["remoteTaskId"], REMOTE);
    assert_eq!(items[0]["revision"], session["delivery"]["revision"]);
    assert_eq!(items[0]["state"], "none");
    let submitted = submit_local_delivery(
        app.handle().clone(),
        LocalDeliveryRequest {
            locator: serde_json::from_value(session["locator"].clone()).unwrap(),
            revision: session["delivery"]["revision"].as_u64().unwrap(),
        },
    )
    .await
    .unwrap();
    assert_eq!(json!(submitted)["submission"], json!({"state": "accepted"}));

    let mut requests = server.join().unwrap();
    assert!(requests[1].starts_with("POST /api/daemon/tasks/remote-task/start "));
    let mut messages = Vec::new();
    let mut usage = Vec::new();
    let mut repositories = Vec::new();
    for request in requests.iter().filter(|r| is_transcript(r)) {
        assert_eq!(
            header(request, "authorization"),
            Some("Bearer fixture-only")
        );
        assert!(!request.contains("mat_http_fixture"));
        assert!(!request.contains("Gold Band remote task delivery"));
        let body: serde_json::Value = serde_json::from_str(request_body(request)).unwrap();
        assert!(header(request, "x-workspace-id").is_none());
        assert_eq!(body["runtime_id"], target.scope.runtime_id);
        if let Some(batch) = body["messages"].as_array() {
            messages.extend_from_slice(batch);
        }
        if let Some(batch) = body["usage"].as_array() {
            usage.extend_from_slice(batch);
        }
        if let Some(batch) = body["git_repositories"].as_array() {
            for row in batch {
                assert!(row["commit_sha"].is_null(), "unborn HEAD: {row}");
                repositories.push(row["repository"].as_str().unwrap().to_owned());
            }
        }
    }
    repositories.sort();
    assert_eq!(repositories, expected_repositories);
    assert_eq!(
        messages[0],
        json!({"seq":1,"type":"user","content":"direct fixture request\n\nextra context"})
    );
    assert_eq!(messages[1]["type"], "tool_use");
    assert_eq!(messages[2]["type"], "tool_result");
    assert_eq!(
        messages[3],
        json!({"seq":4,"type":"text","content":"fixture answer"})
    );
    assert_eq!(messages.len(), 4);
    assert!(!usage.is_empty(), "missing real ACP journal usage");
    for row in usage {
        assert_eq!(row["input_tokens"], 13, "{row}");
        assert_eq!(row["output_tokens"], 7, "{row}");
    }
    requests.retain(|r| !is_transcript(r));
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests[0]
            .starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/claim HTTP/1.1"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("POST /api/daemon/tasks/remote-task/start HTTP/1.1"),
        "{}",
        requests[1]
    );
    assert!(
        requests[2].starts_with("POST /api/issues/issue-1/flow/complete HTTP/1.1"),
        "{}",
        requests[2]
    );
    assert_eq!(
        header(&requests[0], "authorization"),
        Some("Bearer fixture-only")
    );
    assert_eq!(
        header(&requests[1], "authorization"),
        Some("Bearer fixture-only")
    );
    assert_eq!(
        header(&requests[2], "authorization"),
        Some("Bearer mat_http_fixture")
    );
    // Reference 3.5: a conclusion names its workspace and node.
    assert_eq!(header(&requests[2], "x-workspace-id"), Some("ws"));
    let conclusion: serde_json::Value = serde_json::from_str(request_body(&requests[2])).unwrap();
    assert_eq!(conclusion["node_id"], "node-1", "{conclusion}");
    // The fixture pass carries no fields, so the node id and maybe a note remain.
    assert!(conclusion.get("fields").is_none(), "{conclusion}");
    assert!(conclusion.get("bug_ids").is_none(), "{conclusion}");
    assert!(!request_body(&requests[2]).contains("mat_http_fixture"));
    assert!(
        !requests
            .iter()
            .any(|request| request.contains("mat_http_fixture\r\n\r\n"))
    );

    let wire = std::fs::read_to_string(paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains("direct fixture request"), "{wire}");
}

fn claim_current(gateway: &HttpGateway<MockRuntime>, target: &Target) -> Claim {
    let registration = gateway.claim_registration(target).unwrap();
    gateway
        .claim_queued(target, Some(&registration.registration_id))
        .expect("claim over HTTP")
}

#[test]
fn follow_up_report_403_stops_later_turns_of_the_same_claim() {
    check_follow_up_reports(403, &["https://example.invalid/first.git"]);
}

#[test]
fn follow_up_report_503_does_not_stop_the_next_turn() {
    check_follow_up_reports(
        503,
        &[
            "https://example.invalid/first.git",
            "https://example.invalid/second.git",
        ],
    );
}

fn check_follow_up_reports(status: u16, expected: &[&str]) {
    use crate::multica::{
        task::follow_up,
        transcript::git_report::tests::{record, repository},
    };
    use gold_band::{
        acp::events::{self, AcpLatestTurnStatus, AcpPromptSubmission, AcpTurnExecutionClaim},
        app::AcpLiveEventContext,
        provider::AcpLiveTimelinePosition,
    };

    let Some(home) = isolated_home() else { return };
    let running = (200, json!({"status":"running"}).to_string());
    let (base, server) = mock_with_reporting(
        vec![
            (200, claim_response(INPUT)),
            (200, "{}".into()),
            running.clone(),
            running.clone(),
            running,
        ],
        Some(status),
    );
    let adapter = offline_adapter(&home);
    let (app, project, target) = configured_desktop(home, adapter, base);
    let gateway = Arc::new(HttpGateway::new(app.handle().clone()));
    app.manage::<Arc<dyn Gateway>>(gateway.clone());
    let claim = claim_current(&gateway, &target);
    let local = app
        .state::<DesktopState>()
        .app()
        .unwrap()
        .with_remote_execution();
    let (_task, prepared) = local.prepare_conversation_run(&command()).unwrap();
    let mut run = prepared.run().clone();
    let mut task = unclaimed_task(&target);
    task.owner.project_id = project;
    task.owner.task_uuid = run.task_uuid.clone().unwrap();
    task.owner.run_uuid = run.uuid.clone().unwrap();
    assert!(gateway.register(&target, &task, &run));
    assert!(gateway.start(&target, &task));
    let cursor = run.current_execution_locator().unwrap();
    let source = serde_json::from_value(json!({
        "locator":{"projectId":task.owner.project_id,"taskId":run.task_id,"taskUuid":run.task_uuid,
                   "runId":run.id,"roundId":cursor.round_id,"nodeId":cursor.node_id,
                   "attemptId":cursor.attempt_id,"branchId":"root"},
        "runUuid":run.uuid,"promptId":"initial","promptEventId":"initial-event",
        "retryAttempt":0,"producer":{"direct":"initial"}
    }))
    .unwrap();
    let paths = &local.paths;
    DeliveryStore::open(paths)
        .unwrap()
        .begin(&task, claim.output_schema.as_deref(), source, 0)
        .unwrap();
    run.status = gold_band::domain::RunStatus::Completed;
    run.outcome = Some(RunOutcome::Success);
    run.execution.phase = gold_band::runtime::RuntimeExecutionPhase::Terminal;
    write_json(&paths.run_file(&run.task_id, &run.id), &run).unwrap();
    let snapshot = paths.acp_snapshot_file(
        &run.task_id,
        &run.id,
        &cursor.round_id,
        &cursor.node_id,
        &cursor.attempt_id,
    );
    let dir = snapshot.parent().unwrap();
    let context = AcpLiveEventContext {
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        run_id: run.id.clone(),
        round_id: cursor.round_id,
        node_id: cursor.node_id,
        attempt_id: cursor.attempt_id,
        outer_node_id: None,
        outer_attempt_id: None,
    };
    for id in ["first", "second"] {
        repository(
            &paths.repo_root.join(id),
            &format!("https://example.invalid/{id}.git"),
        );
        let submission = AcpPromptSubmission {
            turn_id: id.into(),
            operation_id: format!("op-{id}"),
            adapter_id: AGENT.into(),
            adapter_display_name: AGENT.into(),
            cwd: dir.to_string(),
            input: INPUT.to_owned().into(),
            attachment_paths: vec![],
            admitted_at: run.updated_at.clone(),
        };
        let AcpTurnExecutionClaim::Claimed(owner) =
            events::admit_session_turn_for_execution(&snapshot, &submission).unwrap()
        else {
            panic!("turn {id} was not admitted")
        };
        let (_worker, guard) = follow_up::bind(
            app.handle(),
            local.clone_for_background().as_turn(),
            Some(&run),
            &owner,
            true,
        )
        .unwrap();
        let guard = guard.expect("report failure must not block follow-up execution");
        let emit = guard.live_update(&context, Arc::new(|_, _, _| Ok(())));
        let event = record(dir, &paths.repo_root, id, &format!("{id}/file"));
        emit(
            context.clone(),
            event,
            AcpLiveTimelinePosition::transient(1),
        )
        .unwrap();
        events::persist_session_terminal(
            &snapshot,
            AcpLatestTurnStatus::Completed,
            "end_turn",
            &run.updated_at,
        )
        .unwrap();
        drop(guard);
    }
    // The last status read closes the mock after both synchronous drains, even if reporting stopped.
    assert!(gateway.live(&target, &task, claim.output_schema.as_deref()));
    assert_eq!(gateway.task_live(&target), Some(true));
    let reported: Vec<_> = server
        .join()
        .unwrap()
        .iter()
        .filter(|r| is_transcript(r))
        .map(|r| {
            let body: serde_json::Value = serde_json::from_str(request_body(r)).unwrap();
            body["git_repositories"][0]["repository"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(reported, expected, "HTTP {status}");
}

#[test]
fn http_gateway_manual_claim_refuses_a_replacement_before_http() {
    use crate::multica::task::execute::start_error;
    let Some(home) = isolated_home() else { return };
    let (base, server) = mock_http(vec![(404, "{}".into())]);
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    let gateway = HttpGateway::new(app.handle().clone());
    let shared = app.state::<SharedMulticaState>();
    let original = shared.lock().unwrap().runtime_ids["ws"].clone();
    gateway.ready(&target).unwrap();
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.into()],
    );
    let current = shared.lock().unwrap().runtime_ids["ws"].clone();
    assert_ne!(original.registration_id, current.registration_id);
    let rejected = |registration: &str| {
        start_error(
            gateway
                .claim_queued(&target, Some(registration))
                .err()
                .unwrap(),
        )
        .code
    };
    assert_eq!(
        rejected(&original.registration_id),
        "multica.runtime-offline"
    );
    assert_eq!(rejected(&current.registration_id), "multica.not-claimable");
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn http_gateway_claim_content_mismatch_releases_over_contract_http() {
    let Some(home) = isolated_home() else {
        return;
    };
    let mut claim: serde_json::Value = serde_json::from_str(&claim_with_inputs()).unwrap();
    claim["task"]["issue_description"] = json!("changed remote content");
    let error = rejected_start(home, (200, claim.to_string()), true).await;
    assert_eq!(error.code, "multica.task-changed");
}

#[tokio::test]
async fn http_gateway_requires_inputs_on_a_claim_only_once_negotiated_via_ipc() {
    let Some(home) = isolated_home() else { return };
    let mut claim: serde_json::Value =
        serde_json::from_str(&claim_response("direct fixture request")).unwrap();
    for explicit_null in [false, true] {
        if explicit_null {
            claim["task"]["flow"]["inputs"] = json!(null);
        }
        let error = rejected_start(home.clone(), (200, claim.to_string()), true).await;
        assert_eq!(error.code, "multica.claim-invalid-field");
        assert_eq!(error.params, json!({"field": "task.flow.inputs"}));
    }
}

#[tokio::test]
async fn http_gateway_claim_failures_are_distinct_and_sanitized() {
    let Some(home) = isolated_home() else { return };
    for (status, body, code) in [
        (401, "private", "multica.token-invalid"),
        (403, "private", "multica.claim-forbidden"),
        (404, "private", "multica.not-claimable"),
        (200, r#"{"task":null}"#, "multica.not-claimable"),
        (200, "private", "multica.claim-invalid-response"),
        (503, "private", "multica.claim-unconfirmed"),
    ] {
        let error = rejected_start(home.clone(), (status, body.into()), false).await;
        assert_eq!(error.code, code);
        assert_eq!(error.params, json!({}));
    }
}

async fn rejected_start(
    home: Utf8PathBuf,
    response: (u16, String),
    release: bool,
) -> crate::commands::CommandErrorVm {
    let mut responses = vec![response];
    if release {
        responses.push((200, "{}".into()));
    }
    let (base, server) = mock_http(responses);
    let adapter = offline_adapter(&home);
    let (app, project, target) = configured_desktop(home, adapter, base);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        FILE_DELIVERY_CAPABILITIES
            .iter()
            .map(|k| k.to_string())
            .collect(),
    );
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let gateway = Arc::new(HttpGateway::new(app.handle().clone()));
    app.manage::<Arc<dyn Gateway>>(gateway.clone());
    let request = start_request(
        &target,
        &registration_id,
        &project,
        "direct fixture request",
    );
    let settled = completion(&app, &request);
    let error = start_remote_queued_task(app.handle().clone(), request)
        .await
        .err()
        .unwrap();
    assert_eq!(settled.await["errorCode"], error.code);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), if release { 2 } else { 1 });
    assert!(requests[0].starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/claim "));
    if release {
        assert!(
            requests[1].starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/release ")
        );
        assert_eq!(
            header(&requests[1], "authorization"),
            Some("Bearer fixture-only")
        );
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
    assert!(!gateway.holds_claim(&target));
    error
}

#[test]
fn http_gateway_verifies_uploads_and_creates_defects_over_contract_http() {
    let Some(home) = isolated_home() else {
        return;
    };
    let attachment = Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
    let defect_ref = Uuid::parse_str("55555555-5555-4555-8555-555555555555").unwrap();
    let blocking = Uuid::parse_str("88888888-8888-4888-8888-888888888888").unwrap();
    let uploaded = Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap();
    let created = Uuid::parse_str("66666666-6666-4666-8666-666666666666").unwrap();
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (
            200,
            json!({
                "id": "issue-1",
                "status_category": "in_progress",
                "attachments": [{
                    "id": attachment.to_string(),
                    "filename": "report.pdf",
                    "content_type": "application/pdf"
                }]
            })
            .to_string(),
        ),
        (
            200,
            json!({"issues": [{
                "id": defect_ref.to_string(),
                "status": "todo",
                "status_category": "todo"
            }]})
            .to_string(),
        ),
        (200, json!({"id": blocking.to_string()}).to_string()),
        (
            200,
            json!({
                "id": uploaded.to_string(),
                "filename": "report.pdf",
                "markdown_url": format!("https://multica.example.invalid/api/attachments/{uploaded}/download"),
                "download_url": format!("https://multica.example.invalid/api/attachments/{uploaded}/download")
            })
            .to_string(),
        ),
        (
            201,
            json!({"issue": {"id": created.to_string()}}).to_string(),
        ),
    ]);
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    let gateway = HttpGateway::<MockRuntime>::new(app.handle().clone());
    let claim = claim_current(&gateway, &target);
    assert_eq!(claim.content, "direct fixture request");
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: claim.agent_id.clone(),
            issue_id: Some(claim.issue_id.clone()),
            project_id: "local-project".into(),
            task_uuid: "task-uuid".into(),
            run_uuid: "run-uuid".into(),
        },
        remote_task_id: target.remote_task_id.clone(),
        flow_run_id: claim.flow_run_id.clone(),
        flow_node_id: claim.flow_node_id.clone(),
        flow_round: claim.flow_round,
    };
    {
        let mut table = gateway.claims.lock().unwrap();
        let stored = table
            .get_mut(&TokenKey::from_target(&target), Instant::now())
            .expect("claimed token stored");
        assert!(apply_registration(stored, &target, &task));
    }

    let references = BTreeSet::from([
        ResourceRef::Attachment(attachment),
        ResourceRef::Defect(defect_ref),
        ResourceRef::BlockingIssue(blocking),
    ]);
    let evidence = gateway
        .verify(
            &target,
            VerificationRequest {
                task: &task,
                revision: 2,
                references: &references,
            },
        )
        .expect("verification over HTTP");
    assert_eq!(evidence.task, task);
    assert_eq!(evidence.revision, 2);
    assert_eq!(evidence.bindings.len(), 3);
    assert!(
        evidence
            .bindings
            .iter()
            .all(|binding| binding.issue_id == "issue-1")
    );

    let mut payload = b"report-bytes".to_vec();
    payload.resize(150 * 1024, b'x');
    let mut reader = std::io::Cursor::new(payload);
    let uploaded_reply = gateway.upload(
        &target,
        UploadRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            field: "report",
            name: "report.pdf",
            bytes: 150 * 1024,
            reader: &mut reader,
        },
    );
    let stable_url = format!("https://multica.example.invalid/api/attachments/{uploaded}/download");
    // F4: the receipt carries the persistent link the server answered.
    assert!(matches!(
        uploaded_reply,
        UploadReply::Confirmed(confirmation)
            if confirmation.attachment_id == uploaded
                && confirmation.field == "report"
                && confirmation.markdown_url.as_deref() == Some(stable_url.as_str())
    ));

    let defect = NewDefect {
        title: "Fixture bug".into(),
        severity: DefectSeverity::Major,
        found_stage: FoundStage::Test,
        description: Some("点击报告里的链接后返回 404".into()),
    };
    // F6: the uploaded file is the defect's evidence, with the link it got.
    let uploaded_id = uploaded.to_string();
    let evidence = [EvidenceRef {
        name: "report.pdf",
        attachment_id: &uploaded_id,
        markdown_url: Some(stable_url.as_str()),
    }];
    let created_reply = gateway.create_defect(
        &target,
        CreateDefectRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            ordinal: 0,
            defect: &defect,
            evidence: &evidence,
        },
    );
    assert!(matches!(
        created_reply,
        CreateDefectReply::Confirmed(confirmation)
            if confirmation.defect_id == created && confirmation.ordinal == 0
    ));

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 6, "{requests:?}");
    assert!(
        requests[1].starts_with("GET /api/issues/issue-1 HTTP/1.1"),
        "{}",
        requests[1]
    );
    assert!(
        requests[2].starts_with("GET /api/issues/issue-1/children HTTP/1.1"),
        "{}",
        requests[2]
    );
    assert!(
        requests[3].starts_with(&format!("GET /api/issues/{blocking} HTTP/1.1")),
        "{}",
        requests[3]
    );
    assert!(
        requests[4].starts_with("POST /api/upload-file HTTP/1.1"),
        "{}",
        requests[4]
    );
    assert!(
        requests[5].starts_with("POST /api/issues HTTP/1.1"),
        "{}",
        requests[5]
    );
    for request in &requests[1..] {
        assert_eq!(
            header(request, "authorization"),
            Some("Bearer mat_http_fixture")
        );
        assert_eq!(header(request, "x-workspace-id"), Some("ws"));
    }
    let upload_body = request_body(&requests[4]);
    assert!(upload_body.contains("name=\"issue_id\""), "{upload_body}");
    assert!(upload_body.contains("issue-1"), "{upload_body}");
    assert!(
        upload_body.contains("filename=\"report.pdf\""),
        "{upload_body}"
    );
    assert!(upload_body.contains("report-bytes"), "{upload_body}");
    assert!(!upload_body.contains("name=\"task_id\""), "{upload_body}");
    // F4: the production client sends the registration capability list by default. The
    // upload replaces it, on that request only, with the stable-URL declaration.
    assert_eq!(
        header(&requests[4], "x-client-capabilities"),
        Some("stable_attachment_urls"),
        "{}",
        requests[4]
    );
    let registration = crate::multica::client::tests::EXPECTED_CLIENT_CAPABILITIES;
    for index in [1, 2, 3, 5] {
        assert_eq!(
            header(&requests[index], "x-client-capabilities"),
            Some(registration),
            "{}",
            requests[index]
        );
    }
    let create: serde_json::Value = serde_json::from_str(request_body(&requests[5])).unwrap();
    assert_eq!(create["type"], "bug");
    assert_eq!(create["title"], "Fixture bug");
    assert_eq!(create["severity"], "major");
    assert_eq!(create["found_stage"], "test");
    assert_eq!(create["parent_issue_id"], "issue-1");
    assert_eq!(create["allow_duplicate"], true);
    // F6: the defect's text, then the evidence with its link; the attachment is not re-bound.
    assert_eq!(
        create["description"],
        format!(
            "点击报告里的链接后返回 404\n\n证据：\n- `report.pdf`（附件 `{uploaded}`） {stable_url}"
        )
    );
    assert!(create.get("attachment_ids").is_none(), "{create}");
}

#[test]
fn http_gateway_retains_claim_after_rejected_send_and_clears_after_acceptance() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (503, "{}".into()),
        (200, "{}".into()),
    ]);
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    let gateway = HttpGateway::<MockRuntime>::new(app.handle().clone());
    let claim = claim_current(&gateway, &target);
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: claim.agent_id.clone(),
            issue_id: Some(claim.issue_id.clone()),
            project_id: "local-project".into(),
            task_uuid: "task-uuid".into(),
            run_uuid: "run-uuid".into(),
        },
        remote_task_id: target.remote_task_id.clone(),
        flow_run_id: claim.flow_run_id.clone(),
        flow_node_id: claim.flow_node_id.clone(),
        flow_round: claim.flow_round,
    };
    {
        let mut table = gateway.claims.lock().unwrap();
        let stored = table
            .get_mut(&TokenKey::from_target(&target), Instant::now())
            .expect("claimed token stored");
        assert!(apply_registration(stored, &target, &task));
    }
    let delivery = Delivery::Pass {
        fields: Default::default(),
        note: None,
    };

    let rejected = gateway.send(
        &target,
        SubmissionRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            delivery: &delivery,
            attachment_ids: Vec::new(),
        },
    );
    assert_eq!(rejected, SubmissionReply::Rejected);
    assert!(
        gateway.live(&target, &task, Some(b"[]")),
        "direction 1 keeps the in-memory claim usable after a definitive refusal"
    );

    let accepted = gateway.send(
        &target,
        SubmissionRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            delivery: &delivery,
            attachment_ids: Vec::new(),
        },
    );
    assert_eq!(accepted, SubmissionReply::Accepted);
    assert!(
        !gateway.live(&target, &task, Some(b"[]")),
        "an accepted conclusion clears the retained claim"
    );

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3, "{requests:?}");
    for request in &requests[1..] {
        assert!(
            request.starts_with("POST /api/issues/issue-1/flow/complete HTTP/1.1"),
            "{request}"
        );
        assert_eq!(
            header(request, "authorization"),
            Some("Bearer mat_http_fixture")
        );
    }
}

#[test]
fn started_claim_loss_is_detected_from_expiration_before_pruning() {
    let Some(home) = isolated_home() else { return };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
    ]);
    let (gateway, target, task, _) = claimed_gateway(home, base);
    assert!(gateway.start(&target, &task));
    assert!(!gateway.claim_lost(&target));
    gateway
        .claims
        .lock()
        .unwrap()
        .get_mut(&TokenKey::from_target(&target), Instant::now())
        .unwrap()
        .expires_at = Instant::now();
    assert!(gateway.claim_lost(&target));
    gateway.forget_claim(&target);
    assert!(gateway.claim_lost(&target));
    assert_eq!(server.join().unwrap().len(), 2);
}

/// The issue detail an accepted conclusion answers with (F5 shape), for the claimed node.
fn issue_snapshot(state: &str, task_status: &str) -> serde_json::Value {
    json!({
        "id": "issue-1",
        "status": "in_progress",
        "flow": {
            "revision": 7,
            "run": {"id": "flow-run-1", "seq": 1, "status": "running"},
            "nodes": [{
                "id": "node-1", "key": "dev", "name": "开发", "round": 1, "state": state,
                "task": {
                    "id": "remote-task",
                    "status": task_status,
                    "live": task_status != "completed"
                },
                "output": {"fields": {}, "note": "done"}
            }]
        }
    })
}

/// F5: an accepted pass is logged against the snapshot the server answered with.
#[test]
fn http_gateway_logs_an_accepted_pass_as_consistent_with_the_answered_snapshot() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, issue_snapshot("done", "completed").to_string()),
    ]);
    let (gateway, target, task, delivery) = claim_pass_gateway(home, base);
    let (reply, checks) = send_recorded(&gateway, &target, &task, &delivery);
    assert_eq!(reply, SubmissionReply::Accepted);
    assert_eq!(
        checks,
        [json!({
            "code": "multica.conclusion_accepted",
            "task": "remote-task",
            "node": "node-1",
            "round": 1,
            "conclusion": "pass",
            "consistent": true,
            "message": "multica conclusion accepted",
        })]
    );
    // The observation changes nothing: the accepted conclusion still clears the claim.
    assert!(!gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(server.join().unwrap().len(), 2);
}

/// F5: a snapshot that does not show the conclusion is logged as inconsistent. The
/// server still accepted the write, so the reply stays Accepted.
#[test]
fn http_gateway_logs_an_accepted_pass_the_snapshot_does_not_show() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, issue_snapshot("running", "running").to_string()),
    ]);
    let (gateway, target, task, delivery) = claim_pass_gateway(home, base);
    let (reply, checks) = send_recorded(&gateway, &target, &task, &delivery);
    assert_eq!(reply, SubmissionReply::Accepted);
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0]["consistent"], false);
    assert_eq!(checks[0]["reason"], json!("node_state"));
    assert!(!gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(server.join().unwrap().len(), 2);
}

/// A blocked round is not compared: nothing is logged for it, even with a snapshot.
#[test]
fn http_gateway_logs_no_acceptance_check_for_an_accepted_block() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
        (200, issue_snapshot("done", "completed").to_string()),
        (200, r#"{"status":"completed"}"#.into()),
    ]);
    let (gateway, target, task, _) = claim_pass_gateway(home, base);
    assert!(gateway.start(&target, &task));
    let blocked = Delivery::Blocked {
        category: BlockCategory::Upstream,
        reason: "waiting upstream".into(),
    };
    let (reply, checks) = send_recorded(&gateway, &target, &task, &blocked);
    assert_eq!(reply, SubmissionReply::Accepted);
    assert!(checks.is_empty(), "{checks:?}");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[3].starts_with("GET /api/daemon/tasks/remote-task/status "));
}

fn claim_pass_gateway(
    home: camino::Utf8PathBuf,
    base: String,
) -> (HttpGateway<MockRuntime>, Target, DeliveryTask, Delivery) {
    let (gateway, target, task, _) = claimed_gateway(home, base);
    let delivery = Delivery::Pass {
        fields: Default::default(),
        note: None,
    };
    (gateway, target, task, delivery)
}

/// A claimed, registered task on a real gateway speaking to `base`, plus
/// the desktop paths that own its delivery store.
fn claimed_gateway(
    home: camino::Utf8PathBuf,
    base: String,
) -> (
    HttpGateway<MockRuntime>,
    Target,
    DeliveryTask,
    gold_band::storage::GoldBandPaths,
) {
    claimed_gateway_as(home, base, &[RUNTIME_TASK_DELIVERY_V1])
}

/// A real gateway on a desktop whose registration negotiated exactly `capabilities`, plus
/// the desktop paths that own its delivery store.
fn capable_desktop(
    home: camino::Utf8PathBuf,
    base: String,
    capabilities: &[&str],
) -> (
    HttpGateway<MockRuntime>,
    Target,
    gold_band::storage::GoldBandPaths,
) {
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    app.state::<SharedMulticaState>()
        .lock()
        .unwrap()
        .set_runtime_id_with_capabilities(
            "ws",
            "runtime",
            capabilities.iter().map(|key| key.to_string()).collect(),
        );
    let paths = app
        .try_state::<crate::state::DesktopState>()
        .and_then(|state| state.app().map(|context| context.paths.clone()).ok())
        .expect("desktop context with storage paths");
    (
        HttpGateway::<MockRuntime>::new(app.handle().clone()),
        target,
        paths,
    )
}

/// [`claimed_gateway`] on a registration that negotiated exactly `capabilities`.
fn claimed_gateway_as(
    home: camino::Utf8PathBuf,
    base: String,
    capabilities: &[&str],
) -> (
    HttpGateway<MockRuntime>,
    Target,
    DeliveryTask,
    gold_band::storage::GoldBandPaths,
) {
    let (gateway, target, paths) = capable_desktop(home, base, capabilities);
    let claim = claim_current(&gateway, &target);
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: claim.agent_id.clone(),
            issue_id: Some(claim.issue_id.clone()),
            project_id: "local-project".into(),
            task_uuid: "task-uuid".into(),
            run_uuid: "run-uuid".into(),
        },
        remote_task_id: target.remote_task_id.clone(),
        flow_run_id: claim.flow_run_id.clone(),
        flow_node_id: claim.flow_node_id.clone(),
        flow_round: claim.flow_round,
    };
    {
        let mut table = gateway.claims.lock().unwrap();
        let stored = table
            .get_mut(&TokenKey::from_target(&target), Instant::now())
            .expect("claimed token stored");
        assert!(apply_registration(stored, &target, &task));
    }
    (gateway, target, task, paths)
}

/// E0/E2: a registration that negotiated `runtime-flow-file-delivery-v1` refuses a claim answered
/// without `flow.inputs` and gives the dispatched task back. An explicit list, empty or not,
/// is accepted and carried as the claim's inputs.
#[test]
fn http_gateway_requires_inputs_on_a_claim_only_once_negotiated() {
    let Some(home) = isolated_home() else {
        return;
    };
    let claim = claim_response("direct fixture request");
    // The same answer satisfies a registration that did not negotiate the key.
    let (base, server) = mock_http(vec![(200, claim.clone())]);
    let (gateway, target, _) = capable_desktop(home.clone(), base, &[RUNTIME_TASK_DELIVERY_V1]);
    let claimed = claim_current(&gateway, &target);
    assert!(claimed.inputs.is_empty());
    assert!(!claimed.inputs_required);
    assert_eq!(server.join().unwrap().len(), 1);

    // An explicit empty list says there are no upstream files; a listed one is carried.
    let mut listed: serde_json::Value = serde_json::from_str(&claim).unwrap();
    listed["task"]["flow"]["inputs"] = json!([]);
    let (base, server) = mock_http(vec![(200, listed.to_string())]);
    let (gateway, target, _) = capable_desktop(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
    let claimed = claim_current(&gateway, &target);
    assert!(claimed.inputs_required);
    assert!(claimed.node_rules.attachment_list);
    assert!(claimed.inputs.is_empty());
    assert_eq!(server.join().unwrap().len(), 1);

    const FIRST: &str = "33333333-3333-4333-8333-333333333333";
    listed["task"]["flow"]["inputs"] = json!([{
        "node_id": "n0", "node_key": "design", "node_name": "设计", "round": 1,
        "attachments": [{"id": FIRST, "filename": "设计说明.md",
                         "content_type": "text/markdown", "size_bytes": 45}]
    }]);
    let (base, server) = mock_http(vec![(200, listed.to_string())]);
    let (gateway, target, _) = capable_desktop(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
    let claimed = claim_current(&gateway, &target);
    assert_eq!(claimed.inputs.len(), 1);
    assert_eq!(
        (
            claimed.inputs[0].id.as_str(),
            claimed.inputs[0].name.as_str(),
            claimed.inputs[0].bytes,
        ),
        (FIRST, "设计说明.md", Some(45))
    );
    assert_eq!(server.join().unwrap().len(), 1);
}

/// E1 through E0: a conclusion carries `attachment_ids` only for a registration that
/// negotiated `runtime-flow-file-delivery-v1`, and never when the list is empty.
#[test]
fn http_gateway_sends_attachment_ids_only_when_the_registration_negotiated_them() {
    let Some(home) = isolated_home() else {
        return;
    };
    let ids = vec!["11111111-1111-4111-8111-111111111111".to_owned()];
    let pass = Delivery::Pass {
        fields: Default::default(),
        note: None,
    };
    let send = |gateway: &HttpGateway<MockRuntime>,
                target: &Target,
                task: &DeliveryTask,
                attachment_ids: Vec<String>| {
        gateway.send(
            target,
            SubmissionRequest {
                task,
                revision: 2,
                operation_id: Uuid::new_v4(),
                delivery: &pass,
                attachment_ids,
            },
        )
    };

    // Not negotiated: the key is left out although the caller listed a file.
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
    ]);
    let (gateway, target, task, _) = claimed_gateway(home.clone(), base);
    assert_eq!(
        send(&gateway, &target, &task, ids.clone()),
        SubmissionReply::Accepted
    );
    let requests = server.join().unwrap();
    let conclusion: serde_json::Value = serde_json::from_str(request_body(&requests[1])).unwrap();
    assert_eq!(conclusion, json!({"node_id": "node-1"}), "{conclusion}");

    // Negotiated: the list binds the files to the node and this round.
    let mut receipt = issue_snapshot("done", "completed");
    receipt["flow"]["nodes"][0]["output"] = json!({"attachments": [{"id": ids[0]}]});
    let (base, server) = mock_http(vec![(200, claim_with_inputs()), (200, receipt.to_string())]);
    let (gateway, target, task, _) =
        claimed_gateway_as(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
    assert_eq!(
        send(&gateway, &target, &task, ids.clone()),
        SubmissionReply::Accepted
    );
    let requests = server.join().unwrap();
    let conclusion: serde_json::Value = serde_json::from_str(request_body(&requests[1])).unwrap();
    assert_eq!(
        conclusion,
        json!({"node_id": "node-1", "attachment_ids": ids}),
        "{conclusion}"
    );
    assert_eq!(
        header(&requests[1], "authorization"),
        Some("Bearer mat_http_fixture")
    );

    // Even a 200 cannot prove binding from the issue's attachment table, a different
    // execution or a different set of files. Keep the claim available for verification.
    for (pointer, value) in [
        ("/flow/run", json!(null)),
        ("/flow/run/id", json!("other-run")),
        ("/flow/nodes/0/task", json!(null)),
        ("/flow/nodes/0/task/id", json!("other-task")),
        ("/flow/nodes/0/round", json!(2)),
        ("/flow/nodes/0/output/attachments", json!(null)),
        (
            "/flow/nodes/0/output/attachments",
            json!([{"id":"other-file"}]),
        ),
    ] {
        let mut wrong = receipt.clone();
        wrong["attachments"] = json!([{"id": ids[0]}]);
        *wrong.pointer_mut(pointer).unwrap() = value;
        let (base, server) = mock_http(vec![(200, claim_with_inputs()), (200, wrong.to_string())]);
        let (gateway, target, task, _) =
            claimed_gateway_as(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
        assert_eq!(
            send(&gateway, &target, &task, ids.clone()),
            SubmissionReply::Unknown,
            "{pointer}"
        );
        assert!(gateway.holds_claim(&target));
        assert_eq!(server.join().unwrap().len(), 2);
    }

    // Negotiated, with nothing to bind: still no key.
    let (base, server) = mock_http(vec![(200, claim_with_inputs()), (200, "{}".into())]);
    let (gateway, target, task, _) =
        claimed_gateway_as(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
    assert_eq!(
        send(&gateway, &target, &task, Vec::new()),
        SubmissionReply::Accepted
    );
    let requests = server.join().unwrap();
    let conclusion: serde_json::Value = serde_json::from_str(request_body(&requests[1])).unwrap();
    assert_eq!(conclusion, json!({"node_id": "node-1"}), "{conclusion}");
}

#[test]
fn free_output_get_reads_text_as_the_submitted_note_without_fields() {
    let Some(home) = isolated_home() else { return };
    let mut claim: serde_json::Value = serde_json::from_str(&claim_with_inputs()).unwrap();
    claim["task"]["flow"]["require_output"] = json!(true);
    let mut snapshot = issue_snapshot("done", "completed");
    snapshot["flow"]["nodes"][0]["output"] = json!({"text": "9 个用例全部通过"});
    let (base, server) = mock_http(vec![(200, claim.to_string()), (200, snapshot.to_string())]);
    let (gateway, target, task, _) = claimed_gateway_as(home, base, FILE_DELIVERY_CAPABILITIES);
    let node = gateway.node_state(&target, &task).unwrap().unwrap();
    let requests = server.join().unwrap();
    assert!(requests[1].starts_with("GET /api/issues/issue-1 HTTP/1.1"));
    assert_eq!(node.note.as_deref(), Some("9 个用例全部通过"));
    assert_eq!(node.fields, None);
}

/// T2/T4: the settlement reads use the daemon credential, never the task token (an accepted
/// conclusion revokes it), and tell an unreadable answer from a node that is not listed.
#[test]
fn http_gateway_reads_task_liveness_and_node_state_with_the_daemon_credential() {
    let Some(home) = isolated_home() else {
        return;
    };
    let mut snapshot = issue_snapshot("done", "completed");
    snapshot["flow"]["nodes"][0]["output"]["attachments"] =
        json!([{"id":"att", "filename":"f.md"}]);
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, r#"{"status":"running"}"#.into()),
        (200, r#"{"status":"completed"}"#.into()),
        (404, r#"{"error":"task not found"}"#.into()),
        (500, "private detail".into()),
        (200, snapshot.to_string()),
        (
            200,
            r#"{"id":"issue-1","flow":{"run":{"id":"flow-run-1"},"nodes":[{"id":"other","key":"test","state":"pending"}]}}"#
                .into(),
        ),
        (200, r#"{"id":"issue-1","flow":{"nodes":[]}}"#.into()),
        (200, r#"{"id":"issue-1","flow":{"run":{"id":"another"},"nodes":[]}}"#.into()),
        (404, r#"{"error":"issue not found"}"#.into()),
        (500, "private detail".into()),
    ]);
    let (gateway, target, task, _) = claimed_gateway(home, base);

    // In flight, terminal, gone, and not readable at all.
    assert_eq!(gateway.task_live(&target), Some(true));
    assert_eq!(gateway.task_live(&target), Some(false));
    assert_eq!(gateway.task_live(&target), Some(false));
    assert_eq!(gateway.task_live(&target), None);

    // The claimed node as listed, a node the issue does not list, and two unreadable issues.
    assert_eq!(
        gateway.node_state(&target, &task),
        Some(Some(NodeState {
            task_id: Some(REMOTE.into()),
            attachment_ids: Some(vec!["att".into()]),
            state: "done".into(),
            round: Some(1),
            conclusion: None,
            fields: Some(json!({})),
            note: Some("done".into()),
        }))
    );
    assert_eq!(gateway.node_state(&target, &task), Some(None));
    assert_eq!(gateway.node_state(&target, &task), None);
    assert_eq!(gateway.node_state(&target, &task), None);
    assert_eq!(gateway.node_state(&target, &task), None);
    assert_eq!(gateway.node_state(&target, &task), None);

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 11, "{requests:?}");
    for request in &requests[1..] {
        assert_eq!(
            header(request, "authorization"),
            Some("Bearer fixture-only"),
            "{request}"
        );
        assert!(!request.contains("mat_http_fixture"), "{request}");
    }
    for request in &requests[1..5] {
        assert!(
            request.starts_with("GET /api/daemon/tasks/remote-task/status HTTP/1.1"),
            "{request}"
        );
        assert!(header(request, "x-workspace-id").is_none(), "{request}");
    }
    for request in &requests[5..] {
        assert!(
            request.starts_with("GET /api/issues/issue-1 HTTP/1.1"),
            "{request}"
        );
        assert_eq!(header(request, "x-workspace-id"), Some("ws"), "{request}");
    }
}

#[test]
fn http_gateway_release_stops_only_its_unstarted_lease_when_the_pin_is_lost() {
    let Some(home) = isolated_home() else { return };
    let (base, server) = mock_http(vec![(200, claim_with_inputs())]);
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration = shared.lock().unwrap().runtime_ids["ws"].clone();
    let gateway = Arc::new(HttpGateway::new(app.handle().clone()));
    claim_current(&gateway, &target);
    assert_eq!(server.join().unwrap().len(), 1);
    let worker = DesktopGateway {
        app: app.handle().clone(),
        shared: shared.clone(),
        gateway: gateway.clone(),
        binding: Arc::new(crate::multica::task::Binding {
            target: target.clone(),
            registration: registration.clone(),
            auto_target: None,
            run: OnceLock::new(),
            control: Default::default(),
        }),
        delivery: Default::default(),
        claim_read: Default::default(),
    };
    let key = TokenKey::from_target(&target);
    let mut table = gateway.claims.lock().unwrap();
    let claim = table.get_mut(&key, Instant::now()).unwrap();
    let lease = claim.lease_stop.clone();
    claim.registration_id = "replacement".into();
    drop(table);
    let busy = shared.lock().unwrap();
    assert!(!worker.release(&target));
    assert!(!lease.load(Ordering::SeqCst));
    gateway
        .claims
        .lock()
        .unwrap()
        .get_mut(&key, Instant::now())
        .unwrap()
        .registration_id = registration.registration_id.clone();
    assert!(!worker.release(&target));
    drop(busy);
    assert!(lease.load(Ordering::SeqCst));
    assert_eq!(gateway.claims.lock().unwrap().len(), 0);
}

/// A task claimed but never started goes back to the queue, and the local claim ends with it.
#[test]
fn http_gateway_release_returns_an_unstarted_task_to_the_queue() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
    ]);
    let (gateway, target, task, _) = claimed_gateway(home, base);
    assert!(gateway.release(&target));
    assert!(
        !gateway.live(&target, &task, Some(b"[]")),
        "the claim is gone once the task is released"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1]
            .starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/release HTTP/1.1"),
        "{}",
        requests[1]
    );
    assert_eq!(
        header(&requests[1], "authorization"),
        Some("Bearer fixture-only")
    );
    assert!(request_body(&requests[1]).is_empty(), "{}", requests[1]);
}

/// T4: the settlement's release ends the task with the summary as its `output`, on the daemon
/// credential, and gives up the local claim only once the server confirms it.
#[test]
fn http_gateway_release_with_output_ends_the_task_and_drops_the_claim() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
        (200, r#"{"status":"running"}"#.into()),
        (200, "not json".into()),
    ]);
    let (gateway, target, task, _) = claimed_gateway(home.clone(), base);
    assert!(gateway.start(&target, &task));
    assert!(gateway.release_with_output(&target, "请人工核实本次结论"));
    assert!(
        !gateway.live(&target, &task, Some(b"[]")),
        "an ended task has nothing left to submit"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(requests[2].starts_with("GET /api/daemon/tasks/remote-task/status "));
    assert_eq!(
        header(&requests[2], "authorization"),
        Some("Bearer fixture-only")
    );
    assert!(
        requests[3].starts_with("POST /api/daemon/tasks/remote-task/complete HTTP/1.1"),
        "{}",
        requests[3]
    );
    assert_eq!(
        header(&requests[3], "authorization"),
        Some("Bearer fixture-only")
    );
    assert!(!requests[3].contains("mat_http_fixture"), "{}", requests[3]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(request_body(&requests[3])).unwrap(),
        json!({"output": "请人工核实本次结论"})
    );

    // A lost reply is not a confirmed release; the retained claim is not a retry instruction.
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
        (200, r#"{"status":"running"}"#.into()),
        (500, "private detail".into()),
        (200, issue_snapshot("running", "running").to_string()),
    ]);
    let (gateway, target, task, _) = claimed_gateway(home.clone(), base);
    assert!(gateway.start(&target, &task));
    assert!(!gateway.release_with_output(&target, "summary"));
    assert!(gateway.live(&target, &task, Some(b"[]")));
    assert_eq!(
        gateway.node_state(&target, &task),
        Some(Some(NodeState {
            task_id: Some(REMOTE.into()),
            attachment_ids: None,
            state: "running".into(),
            round: Some(1),
            conclusion: None,
            fields: Some(json!({})),
            note: Some("done".into()),
        }))
    );
    assert_eq!(server.join().unwrap().len(), 5);
}

#[test]
fn http_gateway_never_completes_a_foreign_or_non_running_task() {
    let Some(home) = isolated_home() else {
        return;
    };
    let mut responses = vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
    ];
    let statuses = ["dispatched", "queued", "completed", "failed", "cancelled"];
    responses.extend(statuses.map(|status| (200, json!({"status":status}).to_string())));
    responses.push((200, r#"{"status":"running"}"#.into()));
    let (base, server) = mock_http(responses);
    let adapter = offline_adapter(&home);
    let (app, _, target) = configured_desktop(home, adapter, base);
    let gateway = HttpGateway::new(app.handle().clone());
    claim_current(&gateway, &target);
    let task = unclaimed_task(&target);
    assert!(apply_registration(
        gateway
            .claims
            .lock()
            .unwrap()
            .get_mut(&TokenKey::from_target(&target), Instant::now())
            .unwrap(),
        &target,
        &task
    ));
    assert!(!gateway.release_with_output(&target, "not started"));
    assert!(gateway.start(&target, &task));
    let mut other = target.clone();
    other.generation += 1;
    assert!(!gateway.release_with_output(&other, "summary"));
    for status in statuses {
        assert!(!gateway.release_with_output(&target, status));
    }
    app.state::<SharedMulticaState>()
        .lock()
        .unwrap()
        .set_runtime_id_with_capabilities("ws", "runtime", vec![RUNTIME_TASK_DELIVERY_V1.into()]);
    assert!(!gateway.release_with_output(&target, "summary"));
    assert_eq!(gateway.task_live(&target), Some(true));
    let requests = server.join().unwrap();
    assert!(requests[1].starts_with("POST /api/daemon/tasks/remote-task/start "));
    assert!(
        requests[2..]
            .iter()
            .all(|r| r.starts_with("GET /api/daemon/tasks/remote-task/status "))
    );
}

/// E2: every input is downloaded with the task token, following the redirect, and written
/// under the server's name, or under the attachment id when that name is not usable.
#[test]
fn http_gateway_downloads_every_input_with_the_task_token_into_the_input_directory() {
    let Some(home) = isolated_home() else {
        return;
    };
    const FIRST: &str = "33333333-3333-4333-8333-333333333333";
    const SECOND: &str = "44444444-4444-4444-8444-444444444444";
    // Larger than one copy buffer, so it arrives in more than one chunk.
    let first = "设计说明正文".repeat(8000);
    let second = "<html>report</html>";
    let (base, server) = mock_http(vec![
        (200, claim_with_inputs()),
        (302, String::new()),
        (200, first.clone()),
        (302, String::new()),
        (200, second.to_owned()),
    ]);
    let (gateway, target, task, paths) = claimed_gateway_as(home, base, FILE_DELIVERY_CAPABILITIES);
    let store = DeliveryStore::open(&paths).unwrap();
    let dir = store.begin_inputs(&task).unwrap();
    let inputs = [
        InputFile {
            id: FIRST.into(),
            name: "设计说明.md".into(),
            bytes: Some(first.len() as u64),
        },
        InputFile {
            id: SECOND.into(),
            name: "../escape.html".into(),
            bytes: None,
        },
    ];
    gateway.prepare_inputs(&target, &dir, &inputs).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("设计说明.md")).unwrap(),
        first
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(SECOND)).unwrap(),
        second
    );

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 5, "{requests:?}");
    for (index, id) in [(1, FIRST), (3, SECOND)] {
        assert!(
            requests[index].starts_with(&format!("GET /api/attachments/{id}/download HTTP/1.1")),
            "{}",
            requests[index]
        );
        assert!(
            requests[index + 1].starts_with("GET /attachment-body HTTP/1.1"),
            "{}",
            requests[index + 1]
        );
        for request in &requests[index..index + 2] {
            assert_eq!(
                header(request, "authorization"),
                Some("Bearer mat_http_fixture"),
                "{request}"
            );
            assert_eq!(header(request, "x-workspace-id"), Some("ws"), "{request}");
            assert!(!request.contains("fixture-only"), "{request}");
        }
    }
}

#[test]
fn http_gateway_inputs_use_unique_ids_and_never_forward_tokens_to_external_downloads() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (external, signed) = mock_http(vec![(200, "first".into())]);
    let (base, server) = mock_http(vec![
        (200, claim_with_inputs()),
        (302, format!("{external}/blob")),
        (200, "second".into()),
    ]);
    let (gateway, target, task, paths) =
        claimed_gateway_as(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
    let store = DeliveryStore::open(&paths).unwrap();
    let dir = store.begin_inputs(&task).unwrap();
    let a = Uuid::new_v4().to_string();
    let b = Uuid::new_v4().to_string();
    let inputs = [&a, &a, &b].map(|id| InputFile {
        id: id.clone(),
        name: "same.md".into(),
        bytes: None,
    });
    gateway.prepare_inputs(&target, &dir, &inputs).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join(&a)).unwrap(),
        "first"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(&b)).unwrap(),
        "second"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    for (request, id) in requests[1..].iter().zip([a, b]) {
        assert!(request.starts_with(&format!("GET /api/attachments/{id}/download ")));
        assert_eq!(
            header(request, "authorization"),
            Some("Bearer mat_http_fixture")
        );
    }
    let signed = signed.join().unwrap();
    assert!(signed[0].starts_with("GET /blob "));
    assert!(header(&signed[0], "authorization").is_none());
    assert!(!signed[0].contains("mat_http_fixture"));

    // A server may return inputs without having negotiated E2. Do not download them.
    let (base, server) = mock_http(vec![
        (200, claim_with_inputs()),
        (200, r#"{"status":"running"}"#.into()),
    ]);
    let (gateway, target, _, _) = claimed_gateway(home, base);
    assert_eq!(
        gateway.prepare_inputs(&target, &dir, &inputs),
        Err(InputsError::Unavailable)
    );
    assert_eq!(gateway.task_live(&target), Some(true));
    assert!(server.join().unwrap()[1].starts_with("GET /api/daemon/tasks/remote-task/status "));
}

/// E2: the first input that fails stops the preparation with its own reason. Nothing is
/// requested without a claim, and nothing is written for a refused download.
#[test]
fn http_gateway_stops_the_inputs_with_the_reason_of_the_first_failure() {
    let Some(home) = isolated_home() else {
        return;
    };
    const ID: &str = "33333333-3333-4333-8333-333333333333";
    let input = |name: &str, bytes: Option<u64>| InputFile {
        id: ID.into(),
        name: name.into(),
        bytes,
    };
    let names = |dir: &gold_band::multica_delivery::local::InputDir| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };

    // No claim to download with: nothing is requested.
    let (base, server) = mock_http(vec![]);
    let (gateway, target, paths) = capable_desktop(home.clone(), base, &[RUNTIME_TASK_DELIVERY_V1]);
    let store = DeliveryStore::open(&paths).unwrap();
    let task = unclaimed_task(&target);
    let dir = store.begin_inputs(&task).unwrap();
    assert_eq!(
        gateway.prepare_inputs(&target, &dir, &[input("a.md", None)]),
        Err(InputsError::Unavailable)
    );
    assert!(names(&dir).is_empty());
    assert!(server.join().unwrap().is_empty());

    let refused = r#"{"error":"attachment not found"}"#.to_owned();
    for (index, (status, body, input, expected, written)) in [
        // Refused by the server: 404 is also its answer for an invisible attachment.
        (
            404,
            refused.as_str(),
            input("a.md", None),
            InputsError::Unavailable,
            false,
        ),
        (
            500,
            "private detail",
            input("a.md", None),
            InputsError::Unavailable,
            false,
        ),
        // Shorter than the size the server named: an incomplete download, never a smaller file.
        (
            200,
            "abc",
            input("a.md", Some(5)),
            InputsError::Unavailable,
            true,
        ),
        // Longer than named: too large.
        (
            200,
            "abc",
            input("a.md", Some(2)),
            InputsError::TooLarge,
            true,
        ),
        // A name the directory refuses is reported as such, after the name check passed here.
        (
            200,
            "abc",
            input("CON.md", Some(3)),
            InputsError::UnsafeName,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (base, server) = mock_http(vec![(200, claim_with_inputs()), (status, body.to_owned())]);
        let (gateway, target, task, paths) =
            claimed_gateway_as(home.clone(), base, FILE_DELIVERY_CAPABILITIES);
        let store = DeliveryStore::open(&paths).unwrap();
        let dir = store.begin_inputs(&task).unwrap();
        assert_eq!(
            gateway.prepare_inputs(&target, &dir, &[input]),
            Err(expected),
            "case {index}"
        );
        // Only a stream that was being written leaves its (partial) file behind.
        let expected_names: Vec<String> = if written {
            vec!["a.md".to_owned()]
        } else {
            Vec::new()
        };
        assert_eq!(names(&dir), expected_names, "case {index}");
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2, "case {index}: {requests:?}");
        assert!(
            requests[1].starts_with(&format!("GET /api/attachments/{ID}/download HTTP/1.1")),
            "case {index}: {}",
            requests[1]
        );
        assert_eq!(
            header(&requests[1], "authorization"),
            Some("Bearer mat_http_fixture"),
            "case {index}"
        );
    }
}

/// A local delivery task for the fixture's remote task, as a claim would bind it, without
/// claiming: for the steps that need only the task's identity.
fn unclaimed_task(target: &Target) -> DeliveryTask {
    DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: "agent-1".into(),
            issue_id: Some("issue-1".into()),
            project_id: "local-project".into(),
            task_uuid: "task-uuid".into(),
            run_uuid: "run-uuid".into(),
        },
        remote_task_id: target.remote_task_id.clone(),
        flow_run_id: "flow-run-1".into(),
        flow_node_id: "node-1".into(),
        flow_round: 1,
    }
}

#[test]
fn http_gateway_conclusion_409_lock_timeout_writes_only_once() {
    let Some(home) = isolated_home() else { return };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (
            409,
            r#"{"error":"另一个操作正在处理这张任务的流程,请稍后重试"}"#.into(),
        ),
        (200, r#"{"status":"running"}"#.into()),
    ]);
    let (gateway, target, task, delivery) = claim_pass_gateway(home, base);
    let (reply, _) = send_recorded(&gateway, &target, &task, &delivery);
    // A replay would consume the response reserved for this explicit read.
    let live = gateway.task_live(&target);
    let requests = server.join().unwrap();
    let writes = requests
        .iter()
        .filter(|request| request.starts_with("POST /api/issues/issue-1/flow/complete "));
    assert_eq!(writes.count(), 1);
    assert!(requests[2].starts_with("GET /api/daemon/tasks/remote-task/status "));
    assert_eq!(live, Some(true));
    assert_eq!(
        reply,
        SubmissionReply::ConclusionRejected {
            http: 409,
            server_code: None
        }
    );
}

/// A blocked round stays with its executor until the block clears. Ending the task releases
/// the local execution, and the server dispatches a new task when the round resumes.
#[test]
fn http_gateway_blocked_conclusion_ends_the_task_for_the_daemon_token() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
        (200, "{}".into()),
        (200, r#"{"status":"running"}"#.into()),
        (200, "{}".into()),
    ]);
    let (gateway, target, task, _) = claim_pass_gateway(home, base);
    assert!(gateway.start(&target, &task));
    let blocked = Delivery::Blocked {
        category: BlockCategory::Upstream,
        reason: "waiting upstream".into(),
    };
    let reply = gateway.send(
        &target,
        SubmissionRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            delivery: &blocked,
            attachment_ids: Vec::new(),
        },
    );
    assert_eq!(reply, SubmissionReply::Accepted);

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 5, "{requests:?}");
    assert!(requests[3].starts_with("GET /api/daemon/tasks/remote-task/status "));
    assert_eq!(
        header(&requests[3], "authorization"),
        Some("Bearer fixture-only")
    );
    assert!(
        requests[2].starts_with("PUT /api/issues/issue-1 HTTP/1.1"),
        "{}",
        requests[2]
    );
    assert!(
        requests[4].starts_with("POST /api/daemon/tasks/remote-task/complete HTTP/1.1"),
        "{}",
        requests[4]
    );
    assert_eq!(
        header(&requests[2], "authorization"),
        Some("Bearer mat_http_fixture")
    );
    assert_eq!(
        header(&requests[4], "authorization"),
        Some("Bearer fixture-only")
    );
    assert!(!requests[4].contains("mat_http_fixture"), "{}", requests[4]);
}

/// A managed run that stops short of success reports it once, with the daemon
/// token: the server takes the node back and the task token stops working.
#[test]
fn http_gateway_reports_a_failed_execution_once_with_the_daemon_token() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
    ]);
    let (gateway, target, task, _) = claim_pass_gateway(home, base);
    assert!(
        gateway.fail(&target, &task, "dev", "agent_error"),
        "the server accepted the failure report"
    );
    assert!(
        !gateway.live(&target, &task, Some(b"[]")),
        "a failed execution keeps no authority to deliver"
    );
    assert!(
        !gateway.fail(&target, &task, "dev", "agent_error"),
        "a failure is reported at most once"
    );

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let request = &requests[1];
    assert!(
        request.starts_with("POST /api/daemon/tasks/remote-task/fail HTTP/1.1"),
        "{request}"
    );
    assert_eq!(
        header(request, "authorization"),
        Some("Bearer fixture-only")
    );
    assert!(
        request_body(request).contains("\"failure_reason\":\"agent_error\""),
        "{request}"
    );
    assert!(!request.contains("mat_http_fixture"), "{request}");
}

#[test]
fn http_gateway_conclusion_400_and_422_keep_the_claim_for_correction() {
    let Some(home) = isolated_home() else { return };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (400, "{}".into()),
        (422, r#"{"code":"invalid_attachment_id"}"#.into()),
    ]);
    let (gateway, target, task, delivery) = claim_pass_gateway(home, base);
    let send = || send_recorded(&gateway, &target, &task, &delivery).0;
    let replies = [send(), send()];
    assert!(gateway.live(&target, &task, Some(b"[]")));
    let requests = server.join().unwrap();
    assert!(
        requests[1..]
            .iter()
            .all(|request| request.starts_with("POST /api/issues/issue-1/flow/complete "))
    );
    assert_eq!(
        replies,
        [
            SubmissionReply::ConclusionRejected {
                http: 400,
                server_code: None
            },
            SubmissionReply::ConclusionRejected {
                http: 422,
                server_code: Some("invalid_attachment_id")
            },
        ]
    );
}

#[test]
fn http_gateway_anchor_mismatch_stops_and_clears_claim_without_retry() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (409, r#"{"error":"任务已变更,本次提交不再有效"}"#.to_owned()),
    ]);
    let (gateway, target, task, delivery) = claim_pass_gateway(home, base);
    let reply = gateway.send(
        &target,
        SubmissionRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            delivery: &delivery,
            attachment_ids: Vec::new(),
        },
    );
    assert_eq!(
        reply,
        SubmissionReply::ConclusionRejected {
            http: 409,
            server_code: None
        }
    );
    assert!(
        !gateway.live(&target, &task, Some(b"[]")),
        "anchor mismatch terminates the old task authority without retry"
    );
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn http_gateway_upload_early_response_does_not_wait_for_producer() {
    let Some(home) = isolated_home() else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        fn read_headers(stream: &mut std::net::TcpStream) -> String {
            let mut raw = Vec::new();
            let mut buffer = [0_u8; 4096];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buffer).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..n]);
            }
            String::from_utf8_lossy(&raw).to_string()
        }
        let (mut claim, _) = listener.accept().unwrap();
        claim
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let _ = read_headers(&mut claim);
        let body = claim_response("direct fixture request");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        claim.write_all(response.as_bytes()).unwrap();
        drop(claim);

        let (mut upload, _) = listener.accept().unwrap();
        upload
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let headers = read_headers(&mut upload);
        assert!(headers.starts_with("POST /api/upload-file HTTP/1.1"));
        upload
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let _ = upload.shutdown(std::net::Shutdown::Both);
    });
    let (gateway, target, task, _) = claim_pass_gateway(home, format!("http://{address}"));
    let payload = vec![b'x'; 8 * 1024 * 1024];
    let mut reader = std::io::Cursor::new(payload);
    let started = Instant::now();
    let reply = gateway.upload(
        &target,
        UploadRequest {
            task: &task,
            revision: 2,
            operation_id: Uuid::new_v4(),
            field: "report",
            name: "report.pdf",
            bytes: 8 * 1024 * 1024,
            reader: &mut reader,
        },
    );
    assert!(matches!(
        reply,
        UploadReply::Rejected | UploadReply::Unknown
    ));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "early response must cancel producer promptly: {:?}",
        started.elapsed()
    );
    server.join().unwrap();
}

#[cfg(windows)]
mod process_memory {
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetCurrentProcess() -> *mut core::ffi::c_void;
        safe fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    /// (working set, private committed bytes) of the running test process.
    pub(super) fn sample() -> (usize, usize) {
        let mut counters = ProcessMemoryCounters {
            cb: size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        // SAFETY: the handle is the pseudo-handle of this process and the
        // struct pointer stays valid with its declared size for the call.
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        assert_ne!(ok, 0, "K32GetProcessMemoryInfo failed");
        (counters.working_set_size, counters.pagefile_usage)
    }

    pub(super) fn baseline() -> (usize, usize) {
        let mut peak = (0, 0);
        for _ in 0..20 {
            let current = sample();
            peak = (peak.0.max(current.0), peak.1.max(current.1));
            std::thread::sleep(Duration::from_millis(5));
        }
        peak
    }
}

#[derive(Clone, Copy)]
struct Fnv(u64);

impl Fnv {
    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= *byte as u64;
            self.0 = self.0.wrapping_mul(0x100_0000_01b3);
        }
    }
}

/// Reads one request head and returns it with any body bytes read past it.
fn read_request_head(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    let mut buffer = [0_u8; 8192];
    let end = loop {
        if let Some(at) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
        let n = stream.read(&mut buffer).unwrap();
        assert!(n > 0, "connection closed before the request head");
        raw.extend_from_slice(&buffer[..n]);
    };
    (
        String::from_utf8_lossy(&raw[..end]).to_string(),
        raw[end..].to_vec(),
    )
}

/// `GB_PERF_UPLOAD_MIB=100` baseline. A real file of that size streams through
/// the production gateway into a loopback server that reads at about
/// 16 MiB/s. Reports the private and working-set growth of this process and
/// checks that another task's database writer is not delayed meanwhile.
#[test]
fn gateway_upload_streams_a_large_attachment_with_bounded_memory() {
    let Ok(mib) = std::env::var("GB_PERF_UPLOAD_MIB") else {
        return;
    };
    let mib: usize = mib.parse().unwrap();
    assert!(mib > 0);
    let Some(home) = isolated_home() else {
        return;
    };
    const MIB: usize = 1024 * 1024;
    const CHUNK: usize = 64 * 1024;
    const RATE_MIB: f64 = 16.0;
    let bytes = mib * MIB;
    let attachment = tempfile::tempdir().unwrap();
    let path = attachment.path().join("perf-attachment.bin");
    let magic = b"GB-PERF-START-00";
    let mut expected = Fnv(0xcbf2_9ce4_8422_2325);
    {
        let mut file = std::fs::File::create(&path).unwrap();
        let mut block = vec![0_u8; CHUNK];
        block[..16].copy_from_slice(magic);
        for index in 0..bytes / CHUNK {
            for (offset, byte) in block.iter_mut().enumerate().skip(16) {
                *byte = ((index * 31 + offset / 4096) % 251) as u8;
            }
            if index + 1 == bytes / CHUNK {
                block[CHUNK - 16..].copy_from_slice(b"GB-PERF-END---ff");
            }
            file.write_all(&block).unwrap();
            expected.update(&block);
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (progress, progress_rx) = mpsc::sync_channel::<usize>(1);
    let (finished, finished_rx) = mpsc::channel::<(usize, u64, Duration)>();
    let server = std::thread::spawn(move || {
        let (mut claim, _) = listener.accept().unwrap();
        let _ = read_request_head(&mut claim);
        let body = claim_response("direct fixture request");
        write!(
            claim,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        drop(claim);

        let (mut upload, _) = listener.accept().unwrap();
        upload
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let (head, leftover) = read_request_head(&mut upload);
        let content_length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap();
        let begin = Instant::now();
        // Body bytes that arrived together with the request head count too.
        let mut received = leftover.len();
        let mut file_bytes = 0usize;
        let mut in_file = false;
        let mut pending = leftover;
        let mut consumed = Vec::new();
        let mut buffer = vec![0_u8; CHUNK];
        let mut hash = Fnv(0xcbf2_9ce4_8422_2325);
        while received < content_length {
            let n = upload.read(&mut buffer).unwrap();
            assert!(n > 0, "connection closed inside the upload body");
            received += n;
            let mut chunk: &[u8] = &buffer[..n];
            if !in_file {
                pending.extend_from_slice(chunk);
                if let Some(at) = pending.windows(magic.len()).position(|w| w == magic) {
                    in_file = true;
                    consumed = pending.split_off(at);
                    pending.clear();
                    chunk = &consumed;
                } else {
                    // Keep only enough to match a marker cut by the read.
                    let keep = pending.len().min(magic.len() - 1);
                    pending.drain(..pending.len() - keep);
                    chunk = &[];
                }
            }
            let take = chunk.len().min(bytes - file_bytes);
            hash.update(&chunk[..take]);
            file_bytes += take;
            // Throttle the reader so the producer has to wait on its queue.
            let due = received as f64 / (RATE_MIB * MIB as f64);
            let behind = due - begin.elapsed().as_secs_f64();
            if behind > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(behind.min(0.05)));
            }
            let _ = progress.try_send(file_bytes);
        }
        let reply =
            r#"{"id":"44444444-4444-4444-8444-444444444444","filename":"perf-attachment.bin"}"#;
        write!(
            upload,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        finished
            .send((file_bytes, hash.0, begin.elapsed()))
            .unwrap();
    });

    let (gateway, target, task, paths) = claimed_gateway(home, base);
    let mut file = std::fs::File::open(&path).unwrap();
    let baseline = process_memory::baseline();
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Mutex::new((0usize, 0usize));
    let (reply, writer) = std::thread::scope(|scope| {
        let sampler = {
            let stop = Arc::clone(&stop);
            let peak = &peak;
            scope.spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let current = process_memory::sample();
                    {
                        let mut peak = peak.lock().unwrap();
                        *peak = (peak.0.max(current.0), peak.1.max(current.1));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        let upload = scope.spawn(|| {
            gateway.upload(
                &target,
                UploadRequest {
                    task: &task,
                    revision: 2,
                    operation_id: Uuid::new_v4(),
                    field: "report",
                    name: "perf-attachment.bin",
                    bytes: bytes as u64,
                    reader: &mut file,
                },
            )
        });
        // The upload is stalled by the slow reader; another task still writes.
        let mut started = 0;
        let deadline = Instant::now() + Duration::from_secs(60);
        while started < CHUNK {
            started = progress_rx.recv_timeout(deadline - Instant::now()).unwrap();
        }
        // Opening the store takes the delivery database writer first.
        let before = Instant::now();
        let _peer = gold_band::multica_delivery::local::DeliveryStore::open(&paths).unwrap();
        let writer = before.elapsed();
        let reply = upload.join().unwrap();
        stop.store(true, Ordering::SeqCst);
        sampler.join().unwrap();
        (reply, writer)
    });
    let (file_bytes, hash, elapsed) = finished_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    server.join().unwrap();
    assert!(
        matches!(reply, UploadReply::Confirmed(confirmation) if confirmation.attachment_id == Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap() && confirmation.field == "report")
    );
    assert_eq!(file_bytes, bytes);
    assert_eq!(hash, expected.0, "the streamed bytes differ from the file");
    assert!(writer < Duration::from_secs(2), "writer waited {writer:?}");
    let peak = peak.into_inner().unwrap();
    let private = peak.1.saturating_sub(baseline.1);
    let working_set = peak.0.saturating_sub(baseline.0);
    eprintln!(
        "perf upload mib={mib} elapsed_ms={:.0} throughput_mib_s={:.1} private_baseline_mib={:.2} private_peak_mib={:.2} private_growth_mib={:.2} working_set_growth_mib={:.2} peer_writer_wait={writer:?}",
        elapsed.as_millis(),
        mib as f64 / elapsed.as_secs_f64(),
        baseline.1 as f64 / MIB as f64,
        peak.1 as f64 / MIB as f64,
        private as f64 / MIB as f64,
        working_set as f64 / MIB as f64,
    );
    assert!(
        private < bytes / 4,
        "the upload buffered {} private bytes for a {bytes} byte file",
        private
    );
}
