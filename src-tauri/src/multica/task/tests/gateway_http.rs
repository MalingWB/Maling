//! Contract-level HTTP integration for the real gateway: claim -> start ->
//! real ACP direct execution -> conclusion over the expected wire paths.

use super::*;
use crate::commands::CommandResult;
use crate::multica::task::{
    board::RemoteQueueLocator,
    execute::{StartRemoteTaskRequest, start_remote_queued_task},
    gateway::HttpGateway,
};
use gold_band::{
    acp::client,
    storage::{StoragePathConfig, active_storage_path_config, configure_storage_paths},
};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Instant;
use tauri::test::MockRuntime;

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

fn start_request(
    target: &Target,
    registration_id: &str,
    project: &str,
    content: &str,
) -> StartRemoteTaskRequest {
    StartRemoteTaskRequest {
        locator: RemoteQueueLocator {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            runtime_id: target.scope.runtime_id.clone(),
            registration_id: registration_id.into(),
            remote_task_id: target.remote_task_id.clone(),
        },
        project_id: project.into(),
        mode: "direct".into(),
        content: content.into(),
        supplement: String::new(),
        agent_type: Some(AGENT.into()),
        workflow_template_id: None,
    }
}

/// Minimal sequential HTTP/1.1 mock: one request per connection, replies in
/// order, captures raw request text for assertions.
fn mock_http(responses: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut requests = Vec::new();
        for (status, body) in responses {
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
            requests.push(String::from_utf8_lossy(&raw).to_string());
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (format!("http://{address}"), handle)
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
    let (base, server) = mock_http(vec![
        (200, claim_response("direct fixture request")),
        (200, "{}".into()),
        (200, "{}".into()),
    ]);
    let (app, project, target) =
        configured_desktop(home, fixture_adapter(exe, "direct-delivery"), base);
    let desktop = app.state::<DesktopState>();
    let paths = desktop.app().unwrap().paths.clone();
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
    let request = start_request(
        &target,
        &registration_id,
        &project,
        "direct fixture request",
    );
    let result = start_remote_queued_task(app.handle().clone(), request).await;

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

    let vm = json!(result.expect("real HTTP gateway run should succeed"));
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["runStatus"], "completed");
    assert_eq!(vm["runOutcome"], "success");
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert_eq!(vm["delivery"]["submission"]["mode"], "automatic");
    assert_eq!(vm["delivery"]["submission"]["step"], "conclusion");
    assert_eq!(vm["delivery"]["submission"]["state"], "accepted");

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests[0]
            .starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/claim HTTP/1.1"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1]
            .starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/start HTTP/1.1"),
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
    assert!(
        request_body(&requests[2]).contains("\"note\"") || request_body(&requests[2]) == "{}",
        "{}",
        requests[2]
    );
    assert!(!request_body(&requests[2]).contains("mat_http_fixture"));
    assert!(
        !requests
            .iter()
            .any(|request| request.contains("mat_http_fixture\r\n\r\n"))
    );

    let wire = std::fs::read_to_string(paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains("direct fixture request"), "{wire}");
    for event in collected {
        deliver_test_event(app.handle(), event, || {}).await;
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
}

#[tokio::test]
async fn http_gateway_claim_content_mismatch_releases_over_contract_http() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (base, server) = mock_http(vec![
        (200, claim_response("changed remote content")),
        (200, "{}".into()),
    ]);
    let adapter = offline_adapter(&home);
    let (app, project, target) = configured_desktop(home, adapter, base);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    app.manage::<Arc<dyn Gateway>>(Arc::new(HttpGateway::<MockRuntime>::new(
        app.handle().clone(),
    )));
    let request = start_request(
        &target,
        &registration_id,
        &project,
        "direct fixture request",
    );
    let result: CommandResult<crate::multica::task::execute::StartRemoteTaskVm> =
        start_remote_queued_task(app.handle().clone(), request).await;
    let error = result.err().expect("content mismatch must fail");
    assert_eq!(error.code, "delivery.invalid_claim");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0]
            .starts_with("POST /api/daemon/runtimes/runtime/tasks/remote-task/claim HTTP/1.1"),
        "{}",
        requests[0]
    );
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
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
}
