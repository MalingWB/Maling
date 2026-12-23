//! Desktop continuation tests: gateway/registration gating, request
//! validation, and the fixture-backed identity/live-authority bridge.

use super::*;
use crate::commands::CommandResult;
use crate::multica::task::{
    board::RemoteQueueLocator,
    execute::{StartRemoteTaskRequest, start_remote_queued_task},
    operations::{ContinueLocalSubmissionRequest, continue_local_pending_submission},
};
use gold_band::{
    acp::client,
    multica_delivery::{
        MAX_NEW_DEFECTS,
        local::{
            CreateDefectReply, CreateDefectRequest, DeliveryStore, DeliveryVersion,
            DefectConfirmation, ResourceBinding, SubmissionAuthority, SubmissionCommand,
            SubmissionMode, SubmissionState, SubmissionStep, UploadReply, UploadRequest,
            VerificationError, VerificationEvidence, VerificationRequest,
        },
    },
    storage::{StoragePathConfig, active_storage_path_config, configure_storage_paths},
};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use uuid::Uuid;

fn op_id(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

#[derive(Clone, Copy)]
struct RequestSpec<'a> {
    remote_task_id: &'a str,
    operation_id: &'a str,
    revision: u64,
    step: &'a str,
    field: Option<&'a str>,
    ordinal: Option<u64>,
}

fn request_from(
    target: &Target,
    registration_id: &str,
    spec: RequestSpec<'_>,
) -> ContinueLocalSubmissionRequest {
    ContinueLocalSubmissionRequest {
        locator: RemoteQueueLocator {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            runtime_id: target.scope.runtime_id.clone(),
            registration_id: registration_id.into(),
            remote_task_id: spec.remote_task_id.into(),
        },
        operation_id: spec.operation_id.into(),
        revision: spec.revision,
        step: spec.step.into(),
        field: spec.field.map(str::to_owned),
        ordinal: spec.ordinal,
    }
}

fn continue_request(
    target: &Target,
    registration_id: &str,
    operation_id: &str,
    revision: u64,
    step: &str,
) -> ContinueLocalSubmissionRequest {
    request_from(
        target,
        registration_id,
        RequestSpec {
            remote_task_id: REMOTE,
            operation_id,
            revision,
            step,
            field: None,
            ordinal: None,
        },
    )
}

fn expect_error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured failure");
    assert_eq!(error.code, code);
}

struct MockGateway {
    target: Target,
    project_id: String,
    content: String,
    ready: AtomicBool,
    live: AtomicBool,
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
            ready: AtomicBool::new(true),
            live: AtomicBool::new(true),
            claims: AtomicUsize::new(0),
            calls: Mutex::new(Vec::new()),
            registered_task: OnceLock::new(),
        })
    }

    fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::SeqCst);
    }

    fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }
}

impl Gateway for MockGateway {
    fn ready(&self, target: &Target) -> bool {
        self.calls.lock().unwrap().push("ready");
        target == &self.target && self.ready.load(Ordering::SeqCst)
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

    fn live(&self, target: &Target, task: &DeliveryTask, _: Option<&[u8]>) -> bool {
        self.calls.lock().unwrap().push("live");
        target == &self.target
            && task.owner.project_id == self.project_id
            && task.remote_task_id == target.remote_task_id
            && self.live.load(Ordering::SeqCst)
    }

    fn verify(
        &self,
        target: &Target,
        request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        if target != &self.target {
            return Err(VerificationError::Unavailable);
        }
        self.calls.lock().unwrap().push("verify");
        Ok(VerificationEvidence {
            task: request.task.clone(),
            revision: request.revision,
            bindings: request
                .references
                .iter()
                .map(|reference| ResourceBinding {
                    reference: *reference,
                    issue_id: "issue".into(),
                })
                .collect(),
        })
    }

    fn upload(&self, _: &Target, _: UploadRequest<'_>) -> UploadReply {
        self.calls.lock().unwrap().push("upload");
        UploadReply::Rejected
    }

    fn create_defect(&self, _: &Target, _: CreateDefectRequest<'_>) -> CreateDefectReply {
        self.calls.lock().unwrap().push("create_defect");
        CreateDefectReply::Rejected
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
async fn continue_local_submission_requires_gateway_registration_and_valid_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, project, target) = desktop(home);
    let handle = app.handle();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let op = op_id(90);

    // Without an installed trusted Gateway the command stays unavailable.
    expect_error(
        continue_local_pending_submission(
            handle.clone(),
            continue_request(&target, &registration_id, &op, 2, "conclusion"),
        )
        .await,
        "multica.node-delivery-unavailable",
    );

    let gateway = MockGateway::new(&target, &project, "unused");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    let mut stale_generation =
        continue_request(&target, &registration_id, &op, 2, "conclusion");
    stale_generation.locator.binding_generation += 1;
    expect_error(
        continue_local_pending_submission(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );

    let mut retired_registration =
        continue_request(&target, &registration_id, &op, 2, "conclusion");
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        continue_local_pending_submission(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );

    let mut wrong_runtime = continue_request(&target, &registration_id, &op, 2, "conclusion");
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        continue_local_pending_submission(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    let base = RequestSpec {
        remote_task_id: REMOTE,
        operation_id: &op,
        revision: 2,
        step: "conclusion",
        field: None,
        ordinal: None,
    };
    let uppercase = op.to_uppercase();
    let simple = op.replace('-', "");
    let long = "x".repeat(65_537);
    let mut invalid = Vec::new();
    for spec in [
        RequestSpec {
            remote_task_id: "",
            ..base
        },
        RequestSpec {
            remote_task_id: "   ",
            ..base
        },
        RequestSpec {
            revision: 0,
            ..base
        },
        RequestSpec {
            operation_id: "not-a-uuid",
            ..base
        },
        RequestSpec {
            operation_id: uppercase.as_str(),
            ..base
        },
        RequestSpec {
            operation_id: simple.as_str(),
            ..base
        },
        RequestSpec {
            step: "unknown",
            ..base
        },
        RequestSpec {
            step: "upload",
            ..base
        },
        RequestSpec {
            step: "upload",
            field: Some(""),
            ..base
        },
        RequestSpec {
            step: "upload",
            field: Some("   "),
            ..base
        },
        RequestSpec {
            step: "upload",
            field: Some(long.as_str()),
            ..base
        },
        RequestSpec {
            step: "upload",
            field: Some("report"),
            ordinal: Some(0),
            ..base
        },
        RequestSpec {
            step: "create_defect",
            ..base
        },
        RequestSpec {
            step: "create_defect",
            ordinal: Some(MAX_NEW_DEFECTS as u64),
            ..base
        },
        RequestSpec {
            step: "create_defect",
            ordinal: Some(u64::MAX),
            ..base
        },
        RequestSpec {
            step: "create_defect",
            field: Some("report"),
            ordinal: Some(0),
            ..base
        },
        RequestSpec {
            step: "conclusion",
            field: Some("report"),
            ..base
        },
        RequestSpec {
            step: "conclusion",
            ordinal: Some(0),
            ..base
        },
    ] {
        invalid.push(request_from(&target, &registration_id, spec));
    }
    for request in invalid {
        expect_error(
            continue_local_pending_submission(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }

    // Request validation runs before the database/identity load and before any
    // live authority probe, even though the fake gateway reports live=true.
    assert_eq!(gateway.claims.load(Ordering::SeqCst), 0);
    assert!(gateway.calls.lock().unwrap().is_empty());

    // The same local readiness gate as execution start applies before store work.
    gateway.set_ready(false);
    expect_error(
        continue_local_pending_submission(
            handle.clone(),
            continue_request(&target, &registration_id, &op, 2, "conclusion"),
        )
        .await,
        "multica.runtime-offline",
    );
    assert_eq!(*gateway.calls.lock().unwrap(), ["ready"]);
    gateway.set_ready(true);
    gateway.calls.lock().unwrap().clear();

    // Registration replacement without the negotiated capability is unavailable
    // even when the request names the current registration instance.
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        continue_local_pending_submission(
            handle.clone(),
            continue_request(&target, &no_capability, &op, 2, "conclusion"),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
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

fn core_exe() -> String {
    std::env::var("GB_TEST_CORE_ACP_EXE")
        .expect("set GB_TEST_CORE_ACP_EXE to the core libtest executable")
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn continue_local_submission_bridges_identity_and_live_authority() {
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let (app, project, target) = configured_desktop(
        home,
        fixture_adapter(exe, "direct-delivery-fail-defects"),
        "http://127.0.0.1:1".into(),
    );
    let paths = app.state::<DesktopState>().app().unwrap().paths.clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let gateway = MockGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    let start = StartRemoteTaskRequest {
        locator: RemoteQueueLocator {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            runtime_id: target.scope.runtime_id.clone(),
            registration_id: registration_id.clone(),
            remote_task_id: target.remote_task_id.clone(),
        },
        project_id: project.clone(),
        mode: "direct".into(),
        content: "direct fixture request".into(),
        supplement: String::new(),
        agent_type: Some(AGENT.into()),
        workflow_template_id: None,
    };
    let started = start_remote_queued_task(app.handle().clone(), start).await;
    let direct = gateway
        .registered_task
        .get()
        .map(|id| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();

    // The fail-with-defects draft is not auto-submittable: the record exists
    // at revision 2 with no operation, which is the identity anchor below.
    let vm = json!(started.expect("fail-defects direct run should succeed"));
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["delivery"]["revision"], 2);
    assert_eq!(vm["delivery"]["conclusion"], "fail");
    assert!(vm["delivery"]["submission"].is_null());

    let op = op_id(1);
    // Identity loads, then the pinned live closure returns None -> InvalidClaim
    // is wrapped as delivery.authority_unavailable before resume_ready proceeds.
    gateway.set_live(false);
    expect_error(
        continue_local_pending_submission(
            app.handle().clone(),
            continue_request(&target, &registration_id, &op, 2, "conclusion"),
        )
        .await,
        "delivery.authority_unavailable",
    );
    // With live authority confirmed, resume_ready reaches its state check and
    // refuses because no Ready operation exists on this revision.
    gateway.set_live(true);
    expect_error(
        continue_local_pending_submission(
            app.handle().clone(),
            continue_request(&target, &registration_id, &op, 2, "conclusion"),
        )
        .await,
        "delivery.conflict",
    );
    let calls = gateway.calls.lock().unwrap();
    assert!(calls.iter().any(|call| *call == "live"));
    assert!(
        !calls
            .iter()
            .any(|call| matches!(*call, "upload" | "create_defect" | "send"))
    );
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn continue_local_submission_advances_ready_defect_to_accepted_and_emits_update() {
    use tauri::Listener;
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let (app, project, target) = configured_desktop(
        home,
        fixture_adapter(exe, "direct-delivery-fail-defects"),
        "http://127.0.0.1:1".into(),
    );
    let paths = app.state::<DesktopState>().app().unwrap().paths.clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let gateway = MockGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    let start = StartRemoteTaskRequest {
        locator: RemoteQueueLocator {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            runtime_id: target.scope.runtime_id.clone(),
            registration_id: registration_id.clone(),
            remote_task_id: target.remote_task_id.clone(),
        },
        project_id: project.clone(),
        mode: "direct".into(),
        content: "direct fixture request".into(),
        supplement: String::new(),
        agent_type: Some(AGENT.into()),
        workflow_template_id: None,
    };
    let started = start_remote_queued_task(app.handle().clone(), start).await;
    let direct = gateway
        .registered_task
        .get()
        .map(|id| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&paths.repo_root);
    direct.unwrap();
    workspace.unwrap();
    started.expect("fail-defects direct run should succeed");

    // Seed a real Ready defect-creation checkpoint through the delivery store,
    // then let the continuation command finish the conclusion through the
    // trusted gateway. Confirm the defect before submitting.
    let store = DeliveryStore::open(&paths).unwrap();
    let identity = store
        .delivery_identity(|| Some(target.scope.clone()), REMOTE)
        .unwrap()
        .expect("published fail-with-defects identity");
    assert_eq!(identity.revision, 2);
    let authority = SubmissionAuthority {
        task: identity.task.clone(),
        source: identity.source.clone(),
        output_schema: identity.output_schema.clone(),
        start_confirmed: true,
    };
    let live = Arc::new(AtomicBool::new(true));
    let review = store
        .review_defects(&identity.task, identity.revision, || {
            live.load(Ordering::SeqCst).then(|| authority.clone())
        })
        .expect("review proposed defect");
    assert_eq!(review.record.task, identity.task);
    let confirmed = store
        .confirm_defects(&review.ticket, || {
            live.load(Ordering::SeqCst).then(|| authority.clone())
        })
        .expect("confirm proposed defect");
    let defect_id = Uuid::parse_str("66666666-6666-4666-8666-666666666666").unwrap();
    let ready = store
        .submit(
            SubmissionCommand {
                task: &identity.task,
                expected: DeliveryVersion {
                    revision: identity.revision,
                    edit_generation: identity.edit_generation,
                },
                mode: SubmissionMode::Explicit,
                confirmation: Some(&confirmed),
            },
            || live.load(Ordering::SeqCst).then(|| authority.clone()),
            |_| panic!("no existing references to verify before defect creation"),
            |_| panic!("no local attachments to upload before defect creation"),
            |request| {
                assert_eq!(request.ordinal, 0);
                // Losing live authority immediately after this confirmed creation
                // leaves the operation at its durable Ready boundary.
                live.store(false, Ordering::SeqCst);
                CreateDefectReply::Confirmed(DefectConfirmation {
                    task: request.task.clone(),
                    revision: request.revision,
                    operation_id: request.operation_id,
                    ordinal: request.ordinal,
                    defect_id,
                })
            },
            |_| panic!("must stop at Ready before sending the conclusion"),
        )
        .expect("seed Ready operation");
    assert_eq!(ready.state, SubmissionState::Ready);
    assert_eq!(ready.step, SubmissionStep::CreateDefect { ordinal: 0 });

    gateway.calls.lock().unwrap().clear();
    let (events_tx, events_rx) = std::sync::mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = events_tx.send(());
    });
    let result = continue_local_pending_submission(
        app.handle().clone(),
        ContinueLocalSubmissionRequest {
            locator: RemoteQueueLocator {
                workspace_id: target.scope.workspace_id.clone(),
                binding_generation: target.generation,
                runtime_id: target.scope.runtime_id.clone(),
                registration_id,
                remote_task_id: target.remote_task_id.clone(),
            },
            operation_id: ready.operation_id.to_string(),
            revision: identity.revision,
            step: "create_defect".into(),
            field: None,
            ordinal: Some(0),
        },
    )
    .await
    .expect("continue should complete the accepted conclusion");
    let vm = json!(result);
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["revision"], 2);
    assert_eq!(vm["mode"], "explicit");
    assert_eq!(vm["state"], "accepted");
    assert_eq!(vm["step"], "conclusion");
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(calls.contains(&"ready"), "{calls:?}");
    assert!(calls.contains(&"live"), "{calls:?}");
    assert!(calls.contains(&"verify"), "{calls:?}");
    assert!(calls.contains(&"send"), "{calls:?}");
    assert!(!calls.contains(&"create_defect"), "{calls:?}");
    assert!(!calls.contains(&"upload"), "{calls:?}");
    assert_eq!(events_rx.try_iter().count(), 1);
}
