//! Desktop execution entry tests: installed-gateway gating, registration and
//! request validation, and the full fixture-driven Direct/Workflow paths.
use super::*;
use crate::commands::CommandResult;
use crate::multica::client::RUNTIME_TASK_DELIVERY_V1;
use crate::multica::task::{
    board::RemoteQueueLocator,
    execute::{StartRemoteTaskRequest, start_remote_queued_task},
};
use gold_band::{
    acp::client,
    dsl::WorkflowDsl,
    storage::{StoragePathConfig, active_storage_path_config, configure_storage_paths},
};
use serde_json::json;

fn start_request(target: &Target, registration_id: &str, project: &str) -> StartRemoteTaskRequest {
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
        content: "direct fixture request".into(),
        supplement: String::new(),
        agent_type: Some(AGENT.into()),
        workflow_template_id: None,
    }
}

fn expect_error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured failure");
    assert_eq!(error.code, code);
}

struct MockGateway {
    target: Target,
    project_id: String,
    content: String,
    claims: AtomicUsize,
    calls: Mutex<Vec<&'static str>>,
    registered_task: OnceLock<String>,
}

impl MockGateway {
    fn new(target: &Target, project_id: &str, content: &str) -> Arc<Self> {
        Arc::new(Self {
            target: target.clone(),
            project_id: project_id.into(),
            content: content.into(),
            claims: AtomicUsize::new(0),
            calls: Mutex::new(Vec::new()),
            registered_task: OnceLock::new(),
        })
    }
}

impl Gateway for MockGateway {
    fn ready(&self, target: &Target) -> bool {
        target == &self.target
    }

    fn claim_queued(&self, target: &Target) -> Option<Claim> {
        self.claims.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push("claim");
        (target == &self.target).then(|| Claim {
            target: target.clone(),
            agent_id: "agent".into(),
            issue_id: "issue".into(),
            flow_run_id: "flow".into(),
            flow_node_id: "dev".into(),
            flow_round: 1,
            content: self.content.clone(),
            output_schema: None,
        })
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        if target != &self.target || task.owner.project_id != self.project_id {
            return false;
        }
        assert_eq!(task.owner.workspace_id, target.scope.workspace_id);
        assert_eq!(task.remote_task_id, target.remote_task_id);
        assert_eq!(run.uuid.as_ref(), Some(&task.owner.run_uuid));
        assert_eq!(run.task_uuid.as_ref(), Some(&task.owner.task_uuid));
        assert_eq!(run.execution.remote_managed, Some(true));
        let _ = self.registered_task.set(run.task_id.clone());
        self.calls.lock().unwrap().push("register");
        true
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        if target != &self.target || task.owner.project_id != self.project_id {
            return false;
        }
        self.calls.lock().unwrap().push("start");
        true
    }

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        target == &self.target
            && task.owner.project_id == self.project_id
            && task.remote_task_id == target.remote_task_id
            && schema.is_none()
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        if target != &self.target || request.task.owner.project_id != self.project_id {
            return SubmissionReply::Rejected;
        }
        self.calls.lock().unwrap().push("send");
        SubmissionReply::Accepted
    }
}

#[tokio::test]
async fn start_remote_task_requires_gateway_valid_registration_and_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, project, target) = desktop(home);
    let handle = app.handle();
    let registration_id = app
        .state::<SharedMulticaState>()
        .lock()
        .unwrap()
        .runtime_ids["ws"]
        .registration_id
        .clone();

    // Without an installed trusted Gateway the command stays unavailable.
    expect_error(
        start_remote_queued_task(
            handle.clone(),
            start_request(&target, &registration_id, &project),
        )
        .await,
        "multica.node-delivery-unavailable",
    );

    let gateway = MockGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    let mut stale_generation = start_request(&target, &registration_id, &project);
    stale_generation.locator.binding_generation += 1;
    expect_error(
        start_remote_queued_task(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );

    let mut retired_registration = start_request(&target, &registration_id, &project);
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        start_remote_queued_task(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );

    let mut wrong_runtime = start_request(&target, &registration_id, &project);
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        start_remote_queued_task(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    let mut auto_mode = start_request(&target, &registration_id, &project);
    auto_mode.mode = "auto".into();
    expect_error(
        start_remote_queued_task(handle.clone(), auto_mode).await,
        "delivery.invalid_request",
    );

    for agent_type in [
        None,
        Some("  ".to_owned()),
        Some("missing-agent".to_owned()),
    ] {
        let mut invalid = start_request(&target, &registration_id, &project);
        invalid.agent_type = agent_type;
        expect_error(
            start_remote_queued_task(handle.clone(), invalid).await,
            "delivery.invalid_request",
        );
    }

    for template_id in [
        None,
        Some("  ".to_owned()),
        Some("missing-template".to_owned()),
    ] {
        let mut invalid = start_request(&target, &registration_id, &project);
        invalid.mode = "workflow".into();
        invalid.agent_type = None;
        invalid.workflow_template_id = template_id;
        expect_error(
            start_remote_queued_task(handle.clone(), invalid).await,
            "delivery.invalid_request",
        );
    }

    let mut unknown_project = start_request(&target, &registration_id, &project);
    unknown_project.project_id = "missing-project".into();
    expect_error(
        start_remote_queued_task(handle.clone(), unknown_project).await,
        "delivery.invalid_request",
    );

    let mut empty_remote = start_request(&target, &registration_id, &project);
    empty_remote.locator.remote_task_id.clear();
    expect_error(
        start_remote_queued_task(handle.clone(), empty_remote).await,
        "delivery.invalid_request",
    );

    let mut empty_project = start_request(&target, &registration_id, &project);
    empty_project.project_id.clear();
    expect_error(
        start_remote_queued_task(handle.clone(), empty_project).await,
        "delivery.invalid_request",
    );

    let mut empty_content = start_request(&target, &registration_id, &project);
    empty_content.content.clear();
    expect_error(
        start_remote_queued_task(handle.clone(), empty_content).await,
        "delivery.invalid_request",
    );

    assert_eq!(gateway.claims.load(Ordering::SeqCst), 0);
    assert!(gateway.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn start_remote_task_requires_enabled_delivery_capability() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, project, target) = desktop(home);
    let handle = app.handle();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let gateway = MockGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        start_remote_queued_task(
            handle.clone(),
            start_request(&target, &registration_id, &project),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 0);
    assert!(gateway.calls.lock().unwrap().is_empty());

    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    // The gate passes once the capability is enabled; the invalid request then
    // reaches its own validation error.
    let mut invalid = start_request(&target, &registration_id, &project);
    invalid.agent_type = None;
    expect_error(
        start_remote_queued_task(handle.clone(), invalid).await,
        "delivery.invalid_request",
    );
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 0);
    assert!(gateway.calls.lock().unwrap().is_empty());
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

fn lifecycle_watermark(desktop: &DesktopState) -> std::sync::mpsc::Receiver<RuntimeLifecycleEvent> {
    // MockRuntime uses the bridge's generic test entry. Hold terminal events
    // until the fixture is closed so the worker-first release order is real.
    let (send, events) = mpsc::sync_channel(2);
    desktop
        .lifecycle_bus()
        .subscribe_inline(Arc::new(move |event| {
            if matches!(
                event,
                RuntimeLifecycleEvent::NodeCompleted { .. }
                    | RuntimeLifecycleEvent::RunCompleted { .. }
            ) {
                send.try_send(event).unwrap();
            }
        }));
    events
}

fn core_exe() -> String {
    std::env::var("GB_TEST_CORE_ACP_EXE")
        .expect("set GB_TEST_CORE_ACP_EXE to the core libtest executable")
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn start_direct_remote_task_executes_and_reports_submission() {
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    // Both doctor scripts verify the issued directory against the canonical
    // fixture-home below their working directory. Only this child changes paths.
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let (app, project, target) =
        desktop_with_adapter(home, fixture_adapter(exe, "direct-delivery"));
    let desktop = app.state::<DesktopState>();
    let paths = desktop.app().unwrap().paths.clone();
    assert_eq!(
        paths.user_gold_band_root,
        paths.repo_root.join("fixture-home")
    );
    let events = lifecycle_watermark(desktop.inner());
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let gateway = MockGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    let mut request = start_request(&target, &registration_id, &project);
    request.content = "direct fixture request".into();
    request.supplement = "only local note".into();
    request.agent_type = Some(AGENT.into());

    let result = start_remote_queued_task(app.handle().clone(), request).await;
    let direct = gateway
        .registered_task
        .get()
        .map(|id| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();
    let vm = json!(result.unwrap());
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["runStatus"], "completed");
    assert_eq!(vm["runOutcome"], "success");
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert_eq!(vm["delivery"]["missingResult"], false);
    assert_eq!(vm["delivery"]["manualOnly"], false);
    assert_eq!(vm["delivery"]["submission"]["mode"], "automatic");
    assert_eq!(vm["delivery"]["submission"]["step"], "conclusion");
    assert_eq!(vm["delivery"]["submission"]["state"], "accepted");
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 1);
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        ["claim", "register", "start", "send"]
    );
    let wire = std::fs::read_to_string(paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains("direct fixture request"), "{wire}");
    assert!(wire.contains("only local note"), "{wire}");
    for event in events.try_iter() {
        deliver_test_event(app.handle(), event, || {}).await;
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn start_workflow_remote_task_uses_saved_template_and_reports_submission() {
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let (app, project, target) =
        desktop_with_adapter(home, fixture_adapter(exe, "delivery-workflow"));
    let desktop = app.state::<DesktopState>();
    let paths = desktop.app().unwrap().paths.clone();
    assert_eq!(
        paths.user_gold_band_root,
        paths.repo_root.join("fixture-home")
    );
    let template_id = {
        let local = desktop.app().unwrap();
        let dsl: WorkflowDsl = serde_json::from_value(json!({
            "version": "0.1", "id": "delivery-fixture", "entry": "dev",
            "control": {"max_attempts": 1, "max_rounds": 1},
            "nodes": [{"id": "dev", "type": "worker", "provider": AGENT,
                "profile": "pf-builtin-dev", "goal": "Complete the requested work and report the result"}],
            "edges": [{"from": "dev", "to": "$end", "on": "success"}]
        }))
        .unwrap();
        local
            .save_workflow_template("Remote test".into(), dsl)
            .unwrap()
            .templates
            .into_iter()
            .find(|template| template.name == "Remote test")
            .expect("saved template is listed")
            .id
    };
    let events = lifecycle_watermark(desktop.inner());
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let gateway = MockGateway::new(&target, &project, "workflow fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    let mut request = start_request(&target, &registration_id, &project);
    request.mode = "workflow".into();
    request.content = "workflow fixture request".into();
    request.supplement = "workflow local note".into();
    request.agent_type = None;
    request.workflow_template_id = Some(template_id);

    let result = start_remote_queued_task(app.handle().clone(), request).await;
    let direct = gateway
        .registered_task
        .get()
        .map(|id| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();
    let vm = json!(result.unwrap());
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["runStatus"], "completed");
    assert_eq!(vm["runOutcome"], "success");
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert_eq!(vm["delivery"]["missingResult"], false);
    assert_eq!(vm["delivery"]["manualOnly"], false);
    assert_eq!(vm["delivery"]["submission"]["mode"], "automatic");
    assert_eq!(vm["delivery"]["submission"]["step"], "conclusion");
    assert_eq!(vm["delivery"]["submission"]["state"], "accepted");
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 1);
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        ["claim", "register", "start", "send"]
    );
    let journal = std::fs::read_to_string(paths.repo_root.join("wire-prompts.jsonl"))
        .expect("workflow fixture journal");
    let rows = journal
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        rows.iter()
            .any(|row| row["node"] == "dev" && row["delivery"] == true),
        "{rows:?}"
    );
    for event in events.try_iter() {
        deliver_test_event(app.handle(), event, || {}).await;
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
}
