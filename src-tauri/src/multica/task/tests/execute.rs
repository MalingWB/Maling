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
    app::multica_task::LaunchMode,
    dsl::WorkflowDsl,
    storage::{StoragePathConfig, active_storage_path_config, configure_storage_paths},
};
use serde_json::json;

/// Use the IPC request shape, including the same Direct configuration as the composer.
pub(super) fn direct_request(
    target: &Target,
    registration_id: &str,
    project: &str,
    content: &str,
) -> StartRemoteTaskRequest {
    let locator = RemoteQueueLocator {
        workspace_id: target.scope.workspace_id.clone(),
        binding_generation: target.generation,
        runtime_id: target.scope.runtime_id.clone(),
        registration_id: registration_id.into(),
        remote_task_id: target.remote_task_id.clone(),
    };
    serde_json::from_value(json!({
        "locator": locator,
        "sourceContent": content,
        "input": {
            "projectId": project,
            "runMode": "direct",
            "content": content,
            "directConfig": { "agentType": AGENT }
        }
    }))
    .unwrap()
}

fn start_request(target: &Target, registration_id: &str, project: &str) -> StartRemoteTaskRequest {
    direct_request(target, registration_id, project, "direct fixture request")
}

/// Subscribe before invoking the command: even a very short run can settle before IPC returns.
/// Only the terminal update of this exact registration/task may release the fixture.
pub(super) fn completion(
    app: &tauri::App<MockRuntime>,
    request: &StartRemoteTaskRequest,
) -> impl std::future::Future<Output = serde_json::Value> + use<> {
    use tauri::Listener;
    let expected = json!(request.locator);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |event| {
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(event.payload()) else {
            return;
        };
        if payload.get("locator") == Some(&expected) {
            let _ = tx.try_send(payload);
        }
    });
    async move {
        tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("worker failed to settle")
            .unwrap()
    }
}

fn expect_error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured failure");
    assert_eq!(error.code, code);
}

/// E2: an input file the execution could not get is one code with the failing step as its reason.
#[test]
fn an_input_file_failure_keeps_its_reason_as_a_parameter() {
    use crate::multica::task::execute::start_error;
    use gold_band::multica_delivery::local::InputsError;
    for (error, reason) in [
        (InputsError::NotLoaded, "not_loaded"),
        (InputsError::Unavailable, "unavailable"),
        (InputsError::TooLarge, "too_large"),
        (InputsError::UnsafeName, "unsafe_name"),
    ] {
        let vm = start_error(anyhow::Error::from(error));
        assert_eq!(vm.code, "multica.inputs-unavailable", "{reason}");
        assert_eq!(vm.params, json!({ "reason": reason }), "{reason}");
    }
}

struct MockGateway {
    target: Target,
    project_id: String,
    content: String,
    claims: AtomicUsize,
    calls: Mutex<Vec<&'static str>>,
    registered_task: OnceLock<String>,
    refuse_start: bool,
    after_claim: Option<Box<dyn Fn() + Send + Sync>>,
    /// The rules of the claimed node; a fixture that writes a note needs a written result.
    rules: Mutex<gold_band::multica_delivery::NodeRules>,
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
            refuse_start: false,
            after_claim: None,
            rules: Mutex::new(Default::default()),
        })
    }
}

impl Gateway for MockGateway {
    fn ready(&self, target: &Target) -> anyhow::Result<()> {
        anyhow::ensure!(target == &self.target);
        Ok(())
    }

    fn claim_queued(&self, target: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        self.claims.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push("claim");
        if let Some(after_claim) = &self.after_claim {
            after_claim();
        }
        anyhow::ensure!(target == &self.target);
        Ok(Claim {
            target: target.clone(),
            agent_id: "agent".into(),
            issue_id: "issue".into(),
            flow_run_id: "flow".into(),
            flow_node_id: "dev".into(),
            flow_node_run_id: None,
            flow_round: 1,
            content: self.content.clone(),
            output_schema: None,
            node_rules: *self.rules.lock().unwrap(),
            inputs: Vec::new(),
            inputs_required: false,
            auto_execute: None,
            project_id: None,
        })
    }

    fn claim_queued_auto(&self, target: &Target) -> anyhow::Result<Claim> {
        let mut claim = self.claim_queued(target, None)?;
        claim.auto_execute = Some(true);
        claim.project_id = Some("p".into());
        claim.flow_node_run_id = Some("node-run".into());
        Ok(claim)
    }
    fn release(&self, target: &Target) -> bool {
        assert!(target == &self.target);
        self.calls.lock().unwrap().push("release");
        true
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
        !self.refuse_start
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

#[test]
fn remote_command_preserves_composer_choices_and_rejects_the_old_wire_shape() {
    let input = json!({
        "projectId":"project", "runMode":"direct", "content":"edited",
        "directConfig": {
            "agentType":AGENT, "modelId":"chosen", "permissionMode":"ask",
            "autoAccept":true, "configOptions":{"effort":"high"},
            "modelBoundOverrides":{"chosen":{"effort":"high"}}
        },
        "workLocation":"worktree", "selectedBranch":"topic"
    });
    let command = crate::multica::task::execute::remote_command(
        &serde_json::from_value(input.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(json!(command.direct_config), input["directConfig"]);
    assert_eq!(command.content, "edited");
    assert_eq!(command.selected_branch.as_deref(), Some("topic"));
    assert_eq!(json!(command.work_location), input["workLocation"]);
    let request = json!({
        "locator": { "workspaceId":"ws", "bindingGeneration":0, "runtimeId":"runtime",
            "registrationId":"registration", "remoteTaskId":REMOTE },
        "sourceContent":"preview", "input": input
    });
    assert!(serde_json::from_value::<StartRemoteTaskRequest>(request.clone()).is_ok());
    for (key, value) in [("supplement", "legacy"), ("launchMode", "automatic")] {
        let mut invalid = request.clone();
        invalid[key] = json!(value);
        assert!(serde_json::from_value::<StartRemoteTaskRequest>(invalid).is_err());
    }
}

#[tokio::test]
async fn replacement_after_preflight_cannot_claim_for_the_old_preview() {
    let Some(home) = isolated_home() else { return };
    let (app, project, target) = desktop(home);
    let shared = app.state::<SharedMulticaState>();
    let registration = shared.lock().unwrap().runtime_ids["ws"].clone();
    let gateway = MockGateway::new(&target, &project, INPUT);
    let (started, receipt) = tokio::sync::oneshot::channel();
    let launch = crate::multica::task::Launch {
        mode: LaunchMode::Manual,
        auto_target: None,
        registration,
        source_content: INPUT.into(),
        started,
    };
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    assert!(
        crate::multica::task::run_pinned(
            app.handle().clone(),
            project,
            target,
            command(),
            launch,
            gateway.clone(),
        )
        .await
        .is_err()
    );
    assert!(receipt.await.is_err());
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn manual_claim_recheck_releases_only_under_the_same_registration() {
    let Some(home) = isolated_home() else { return };
    for replace in [false, true] {
        let (app, project, target) = desktop(home.clone());
        let shared = app.state::<SharedMulticaState>().inner().clone();
        let id = shared.lock().unwrap().runtime_ids["ws"]
            .registration_id
            .clone();
        let request = start_request(&target, &id, &project);
        let mut gateway = MockGateway::new(&target, &project, &request.source_content);
        Arc::get_mut(&mut gateway).unwrap().after_claim = Some(Box::new(move || {
            let mut state = shared.lock().unwrap();
            if replace {
                state.set_runtime_id_with_capabilities(
                    "ws",
                    "runtime",
                    vec![RUNTIME_TASK_DELIVERY_V1.into()],
                );
            } else {
                state.register_active_run(
                    REMOTE,
                    ActiveRemoteRun {
                        transcript_delivery: Default::default(),
                        workspace_id: "ws".into(),
                        local_project_id: project.clone(),
                        local_task_id: "task".into(),
                        local_run_id: "run".into(),
                        started_at: "now".into(),
                        issue_id: None,
                        title: None,
                        issue_kind: None,
                    },
                );
            }
        }));
        app.manage::<Arc<dyn Gateway>>(gateway.clone());
        let result = start_remote_queued_task(app.handle().clone(), request).await;
        if replace {
            expect_error(result, "multica.runtime-offline");
            assert_eq!(*gateway.calls.lock().unwrap(), ["claim"]);
        } else {
            expect_error(result, "multica.not-claimable");
            assert_eq!(*gateway.calls.lock().unwrap(), ["claim", "release"]);
        }
    }
}

#[tokio::test]
async fn refused_start_returns_the_error_instead_of_a_conversation_locator() {
    let Some(home) = isolated_home() else { return };
    let (app, project, target) = desktop(home);
    let registration_id = app
        .state::<SharedMulticaState>()
        .lock()
        .unwrap()
        .runtime_ids["ws"]
        .registration_id
        .clone();
    let request = start_request(&target, &registration_id, &project);
    let mut gateway = MockGateway::new(&target, &project, &request.source_content);
    Arc::get_mut(&mut gateway).unwrap().refuse_start = true;
    app.manage::<Arc<dyn Gateway>>(gateway.clone());
    let settled = completion(&app, &request);
    expect_error(
        start_remote_queued_task(app.handle().clone(), request).await,
        "multica.start-unconfirmed",
    );
    assert_eq!(settled.await["errorCode"], "multica.start-unconfirmed");
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        ["claim", "register", "start"]
    );
    assert!(
        !app.state::<SharedMulticaState>()
            .lock()
            .unwrap()
            .active_runs
            .contains_key(REMOTE)
    );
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

    // A contended preflight must fail fast before any claim, not report a retired runtime.
    let shared = app.state::<SharedMulticaState>();
    let busy = shared.lock().unwrap();
    let mut start = std::pin::pin!(start_remote_queued_task(
        handle.clone(),
        start_request(&target, &registration_id, &project),
    ));
    let polled = start
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
    drop(busy);
    let std::task::Poll::Ready(result) = polled else {
        panic!("blocked IPC")
    };
    expect_error(result, "multica.runtime-busy");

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
    auto_mode.input.run_mode = "auto".into();
    expect_error(
        start_remote_queued_task(handle.clone(), auto_mode).await,
        "delivery.invalid_request",
    );

    let unsupported: &[fn(&mut crate::view_models_conversation::ConversationCreateInputVm)] = &[
        |input| input.connection_id = Some("conn".into()),
        |input| input.forge_source_task_id = Some("other".into()),
        |input| input.forge_source_items = Some(Vec::new()),
        |input| input.forge_source_template_id = Some("tpl".into()),
        |input| input.scheduled_task_id = Some("scheduled".into()),
        |input| input.scheduled_content_fingerprint = Some("digest".into()),
        |input| input.first_prompt_hidden_sections = Some(Vec::new()),
        |input| input.workflow_template_id = Some("tpl".into()),
    ];
    for modify in unsupported {
        let mut invalid = start_request(&target, &registration_id, &project);
        modify(&mut invalid.input);
        expect_error(
            start_remote_queued_task(handle.clone(), invalid).await,
            "delivery.invalid_request",
        );
    }

    for agent_type in [None, Some("  "), Some("missing-agent")] {
        let mut invalid = start_request(&target, &registration_id, &project);
        if let Some(id) = agent_type {
            invalid.input.direct_config.as_mut().unwrap().agent_type = id.into();
        } else {
            invalid.input.direct_config = None;
        }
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
        invalid.input.run_mode = "workflow".into();
        invalid.input.direct_config = None;
        invalid.input.workflow_template_id = template_id;
        expect_error(
            start_remote_queued_task(handle.clone(), invalid).await,
            "delivery.invalid_request",
        );
    }

    let mut unknown_project = start_request(&target, &registration_id, &project);
    unknown_project.input.project_id = "missing-project".into();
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
    empty_project.input.project_id.clear();
    expect_error(
        start_remote_queued_task(handle.clone(), empty_project).await,
        "delivery.invalid_request",
    );

    let mut empty_content = start_request(&target, &registration_id, &project);
    empty_content.input.content.clear();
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
    invalid.input.direct_config = None;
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
async fn start_direct_remote_task_executes_and_leaves_a_pending_draft() {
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
    request.input.content = "edited request + handoff + only local note".into();
    let (release, hold) = mpsc::channel();
    // A manual run has no automatic transport to fence. Hold the actual run
    // completion instead: the start receipt must arrive before it is released.
    let hold = Mutex::new(hold);
    desktop
        .lifecycle_bus()
        .subscribe_inline(Arc::new(move |event| {
            if matches!(event, RuntimeLifecycleEvent::RunCompleted { .. }) {
                hold.lock()
                    .unwrap()
                    .recv_timeout(WAIT)
                    .expect("claim IPC waited for run completion");
            }
        }));
    let settled = completion(&app, &request);

    let started = start_remote_queued_task(app.handle().clone(), request)
        .await
        .unwrap();
    assert_eq!(started.project_id, project);
    assert_eq!(&started.task_id, gateway.registered_task.get().unwrap());
    assert!(started.task_uuid.is_some());
    // The command returned while run completion is still fenced by this gate.
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        ["claim", "register", "start"]
    );
    release.send(()).unwrap();
    let vm = settled.await;
    assert_eq!(vm["runId"], started.run_id);
    let direct = gateway
        .registered_task
        .get()
        .map(|id| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();
    assert_eq!(vm["locator"]["remoteTaskId"], REMOTE);
    assert_eq!(vm["runStatus"], "completed");
    assert_eq!(vm["runOutcome"], "success");
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert_eq!(vm["delivery"]["missingResult"], false);
    assert_eq!(vm["delivery"]["submission"], json!({"state": "none"}));
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 1);
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        ["claim", "register", "start"]
    );
    let wire = std::fs::read_to_string(paths.repo_root.join("wire-prompt.json")).unwrap();
    assert!(wire.contains("edited request + handoff"), "{wire}");
    assert!(!wire.contains("direct fixture request"), "{wire}");
    assert!(wire.contains("only local note"), "{wire}");
    for event in events.try_iter() {
        deliver_test_event(app.handle(), event, || {}).await;
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn start_workflow_remote_task_uses_saved_template_and_leaves_a_pending_draft() {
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
    // The workflow fixture writes a note, so its node requires a written result.
    *gateway.rules.lock().unwrap() = gold_band::multica_delivery::NodeRules {
        require_output: true,
        ..Default::default()
    };
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    let mut request = start_request(&target, &registration_id, &project);
    request.input.run_mode = "workflow".into();
    request.source_content = "workflow fixture request".into();
    request.input.content = "workflow local note".into();
    request.input.direct_config = None;
    request.input.workflow_template_id = Some(template_id);
    let settled = completion(&app, &request);

    let started = start_remote_queued_task(app.handle().clone(), request)
        .await
        .unwrap();
    assert_eq!(started.project_id, project);
    assert_eq!(&started.task_id, gateway.registered_task.get().unwrap());
    assert!(started.task_uuid.is_some());
    let vm = settled.await;
    assert_eq!(vm["runId"], started.run_id);
    let direct = gateway
        .registered_task
        .get()
        .map(|id| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();
    assert_eq!(vm["locator"]["remoteTaskId"], REMOTE);
    assert_eq!(vm["runStatus"], "completed");
    assert_eq!(vm["runOutcome"], "success");
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert_eq!(vm["delivery"]["missingResult"], false);
    assert_eq!(vm["delivery"]["submission"], json!({"state": "none"}));
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 1);
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        ["claim", "register", "start"]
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

#[test]
fn automatic_launch_releases_a_changed_preview_without_starting() {
    use crate::multica::task::{Binding, auto::AutoTarget};
    let Some(home) = isolated_home() else { return };
    let (app, project, target) = desktop(home);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration = shared.lock().unwrap().runtime_ids["ws"].clone();
    let fresh = || AutoTarget {
        project_id: "p".into(),
        issue_id: "issue".into(),
        run_id: "flow".into(),
        node_id: "dev".into(),
        round: 1,
        flow_node_run_id: "node-run".into(),
    };
    let changes: &[fn(&mut AutoTarget)] = &[
        |a| a.project_id = "other".into(),
        |a| a.issue_id = "other".into(),
        |a| a.run_id = "other".into(),
        |a| a.node_id = "other".into(),
        |a| a.flow_node_run_id = "other".into(),
        |a| a.round = 2,
    ];
    for change in changes {
        let mut preview = fresh();
        change(&mut preview);
        let gateway = MockGateway::new(&target, &project, INPUT);
        let worker = DesktopGateway {
            app: app.handle().clone(),
            shared: shared.clone(),
            gateway: gateway.clone(),
            binding: Arc::new(Binding {
                target: target.clone(),
                registration: registration.clone(),
                auto_target: Some(preview),
                run: OnceLock::new(),
                control: Default::default(),
            }),
            delivery: Default::default(),
            claim_read: Default::default(),
        };
        assert!(worker.claim_queued(&target, None).is_err());
        assert!(worker.claim_queued_auto(&target).is_err());
        assert_eq!(*gateway.calls.lock().unwrap(), ["claim", "release"]);
    }
}
