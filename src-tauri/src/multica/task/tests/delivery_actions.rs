//! Explicit local delivery commands: gating, projections and compare-and-set writes.
use super::*;
use crate::multica::{
    client::RUNTIME_TASK_DELIVERY_V1,
    task::{
        board::RemoteQueueLocator,
        delivery_actions::{
            DraftInputVm, ExportLocalDeliveryFileRequest, LocalDeliveryFileRequest,
            LocalDeliveryRequest, RecordLocalManualCheckRequest, SaveLocalDeliveryRequest,
            confirm_local_delivery_defects as confirm, export_local_delivery_file as export_file,
            get_local_delivery_state, read_local_delivery_file as read_file,
            record_local_manual_check as check, review_local_delivery as review,
            revoke_local_delivery_defects as revoke, save_local_delivery as save,
            submit_local_delivery as submit,
        },
        pending::{LocalPendingQuery, list_local_pending_submissions as list_pending},
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::multica_delivery::{
    Delivery, FieldValue, NodeRules,
    local::{
        CreateDefectReply, CreateDefectRequest, DefectConfirmation, ResourceBinding,
        UploadConfirmation, UploadReply, UploadRequest, VerificationError, VerificationEvidence,
        VerificationRequest,
    },
};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::test::MockRuntime;

use super::pending::{
    BLOCKED, CREATE_UNKNOWN, FAIL, FIELDS, FIELDS_SCHEMA, FILE_SCHEMA, LOST, REJECTED, REPORT,
    Seed, database, delivery_root, expect_error, freeze_files, freeze_report, seed,
};

const FIXED: &str = "6b8f1d3e-4a25-4c7b-9d0e-2f3a4b5c6d7e";
const UPLOAD: uuid::Uuid = uuid::Uuid::from_u128(0x2a4c_6e8f_1b3d_4f5a_9c7e_8d0b_2f4a_6c8e);
const DEFECT: &str = "11111111-1111-4111-8111-111111111111";
/// The persistent link the fixture server answers for its upload.
const LINK: &str =
    "https://multica.example.invalid/api/attachments/2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e/download";
const CREATED: &[u8] = br#"[{"kind":"defect","ordinal":0,"title":"broken link","defect_id":"11111111-1111-4111-8111-111111111111"}]"#;
/// Definitions without a required field: a note is allowed, not demanded.
const COUNT_SCHEMA: &[u8] = br#"[{"key":"count","name":"Count","type":"number"}]"#;

type Handle = tauri::AppHandle<MockRuntime>;

/// Counts `remote-tasks-updated` emissions; each call reports the ones since the last.
fn updates(app: &tauri::App<MockRuntime>) -> impl Fn() -> usize {
    use tauri::Listener;
    let (sent, received) = mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = sent.send(());
    });
    move || received.try_iter().count()
}

/// Answers from memory and records every transport call in order.
struct FakeGateway {
    scope: PendingScope,
    generation: u64,
    ready: AtomicBool,
    live: AtomicBool,
    rules: Mutex<NodeRules>,
    registered: OnceLock<(String, String, String, Target)>,
    reply: Mutex<SubmissionReply>,
    refuse_defect: AtomicBool,
    calls: Mutex<Vec<&'static str>>,
    sent: Mutex<Option<Delivery>>,
    uploaded: Mutex<Option<Vec<u8>>>,
    /// Each defect to create with its own text and `(name, attachment id, link)` evidence.
    defects: Mutex<Vec<(Option<String>, Vec<(String, String, Option<String>)>)>>,
    /// With `hold` set, `send` waits until the test has looked at the row.
    hold: AtomicBool,
    entered: tokio::sync::mpsc::Sender<()>,
    observed: Mutex<tokio::sync::mpsc::Receiver<()>>,
    release: Mutex<mpsc::Sender<()>>,
    resume: Mutex<mpsc::Receiver<()>>,
}

impl FakeGateway {
    fn new(target: &Target) -> Arc<Self> {
        let (entered, observed) = tokio::sync::mpsc::channel(1);
        let (release, resume) = mpsc::channel();
        Arc::new(Self {
            scope: target.scope.clone(),
            generation: target.generation,
            ready: AtomicBool::new(true),
            live: AtomicBool::new(true),
            rules: Mutex::new(NodeRules::default()),
            registered: OnceLock::new(),
            reply: Mutex::new(SubmissionReply::Accepted),
            refuse_defect: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            sent: Mutex::new(None),
            uploaded: Mutex::new(None),
            defects: Mutex::new(Vec::new()),
            hold: AtomicBool::new(false),
            entered,
            observed: Mutex::new(observed),
            release: Mutex::new(release),
            resume: Mutex::new(resume),
        })
    }

    fn install(self: &Arc<Self>, app: &tauri::App<MockRuntime>) {
        app.manage(self.clone() as Arc<dyn Gateway>);
    }

    fn answer(&self, reply: SubmissionReply) {
        *self.reply.lock().unwrap() = reply;
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    async fn wait_for_send(&self) {
        tokio::time::timeout(WAIT, self.observed.lock().unwrap().recv())
            .await
            .expect("send was never entered")
            .unwrap();
    }

    fn release_send(&self) {
        self.release.lock().unwrap().send(()).unwrap();
    }
}

impl Gateway for FakeGateway {
    fn ready(&self, target: &Target) -> bool {
        target.scope == self.scope
            && target.generation == self.generation
            && self.ready.load(Ordering::SeqCst)
    }

    fn node_rules(&self, target: &Target) -> Option<NodeRules> {
        self.ready(target).then(|| *self.rules.lock().unwrap())
    }

    fn registered_task(&self, project_id: &str, task_uuid: &str, run_uuid: &str) -> Option<Target> {
        let (p, t, r, target) = self.registered.get()?;
        (p == project_id && t == task_uuid && r == run_uuid).then(|| target.clone())
    }

    fn holds_claim(&self, target: &Target) -> bool {
        self.ready(target)
            && self.live.load(Ordering::SeqCst)
            && self
                .registered
                .get()
                .is_some_and(|(_, _, _, current)| current == target)
    }

    fn claim_queued(&self, _: &Target) -> Option<Claim> {
        None
    }

    fn register(&self, _: &Target, _: &DeliveryTask, _: &RunState) -> bool {
        false
    }

    fn start(&self, _: &Target, _: &DeliveryTask) -> bool {
        false
    }

    fn live(&self, target: &Target, _: &DeliveryTask, _: Option<&[u8]>) -> bool {
        target.scope == self.scope
            && target.generation == self.generation
            && self.live.load(Ordering::SeqCst)
    }

    fn send(&self, _: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        self.calls.lock().unwrap().push("send");
        *self.sent.lock().unwrap() = Some(request.delivery.clone());
        if self.hold.load(Ordering::SeqCst) {
            self.entered.try_send(()).unwrap();
            self.resume.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
        *self.reply.lock().unwrap()
    }

    fn verify(
        &self,
        _: &Target,
        request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        self.calls.lock().unwrap().push("verify");
        Ok(VerificationEvidence {
            task: request.task.clone(),
            revision: request.revision,
            bindings: request
                .references
                .iter()
                .map(|reference| ResourceBinding {
                    reference: *reference,
                    issue_id: "issue-1".into(),
                })
                .collect(),
        })
    }

    fn create_defect(&self, _: &Target, request: CreateDefectRequest<'_>) -> CreateDefectReply {
        self.calls.lock().unwrap().push("create_defect");
        self.defects.lock().unwrap().push((
            request.defect.description.clone(),
            request
                .evidence
                .iter()
                .map(|evidence| {
                    (
                        evidence.name.to_owned(),
                        evidence.attachment_id.to_owned(),
                        evidence.markdown_url.map(str::to_owned),
                    )
                })
                .collect(),
        ));
        if self.refuse_defect.load(Ordering::SeqCst) {
            return CreateDefectReply::Rejected;
        }
        CreateDefectReply::Confirmed(DefectConfirmation {
            task: request.task.clone(),
            revision: request.revision,
            operation_id: request.operation_id,
            ordinal: request.ordinal,
            defect_id: uuid::Uuid::parse_str(DEFECT).unwrap(),
        })
    }

    fn upload(&self, _: &Target, request: UploadRequest<'_>) -> UploadReply {
        self.calls.lock().unwrap().push("upload");
        let mut body = Vec::new();
        request.reader.read_to_end(&mut body).unwrap();
        *self.uploaded.lock().unwrap() = Some(body);
        UploadReply::Confirmed(UploadConfirmation {
            task: request.task.clone(),
            revision: request.revision,
            operation_id: request.operation_id,
            field: request.field.to_owned(),
            attachment_id: UPLOAD,
            markdown_url: Some(LINK.into()),
        })
    }
}

fn registration_id(app: &tauri::App<MockRuntime>) -> String {
    app.state::<SharedMulticaState>()
        .lock()
        .unwrap()
        .runtime_ids["ws"]
        .registration_id
        .clone()
}

fn for_task(
    target: &Target,
    registration_id: &str,
    remote_task_id: &str,
    revision: u64,
) -> LocalDeliveryRequest {
    LocalDeliveryRequest {
        locator: RemoteQueueLocator {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            runtime_id: target.scope.runtime_id.clone(),
            registration_id: registration_id.into(),
            remote_task_id: remote_task_id.into(),
        },
        revision,
    }
}

fn draft(value: serde_json::Value) -> DraftInputVm {
    serde_json::from_value(value).unwrap()
}

fn save_request(request: &LocalDeliveryRequest, draft: DraftInputVm) -> SaveLocalDeliveryRequest {
    SaveLocalDeliveryRequest {
        locator: request.locator.clone(),
        revision: request.revision,
        draft,
    }
}

fn check_request(request: &LocalDeliveryRequest, note: &str) -> RecordLocalManualCheckRequest {
    RecordLocalManualCheckRequest {
        locator: request.locator.clone(),
        revision: request.revision,
        note: note.into(),
    }
}

fn pending(category: &str, generation: u64) -> LocalPendingQuery {
    serde_json::from_value(json!({
        "workspaceId": "ws",
        "bindingGeneration": generation,
        "category": category,
        "cursor": null,
        "registrationId": null,
    }))
    .unwrap()
}

/// The four writes share one chain of local checks and must stop at the same step.
async fn writes(handle: &Handle, request: &LocalDeliveryRequest, code: &str) {
    let note = draft(json!({"conclusion": "pass", "note": "edited"}));
    expect_error(
        save(handle.clone(), save_request(request, note)).await,
        code,
    );
    expect_error(confirm(handle.clone(), request.clone()).await, code);
    expect_error(revoke(handle.clone(), request.clone()).await, code);
    expect_error(submit(handle.clone(), request.clone()).await, code);
}

#[tokio::test]
async fn writes_require_registration_input_gateway_capability_and_readiness() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let origin = target.scope.origin.clone();
    seed(&app, &origin, &[Seed::new("task", "none", None, 1)]);
    let current = || for_task(&target, &registration_id(&app), "task", 1);

    writes(&handle, &current(), "multica.node-delivery-unavailable").await;
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let stale = LocalDeliveryRequest {
        locator: RemoteQueueLocator {
            binding_generation: target.generation + 1,
            ..current().locator
        },
        ..current()
    };
    writes(&handle, &stale, "multica.auth-failed").await;
    writes(
        &handle,
        &for_task(&target, "another-registration", "task", 1),
        "multica.runtime-offline",
    )
    .await;
    shared
        .lock()
        .unwrap()
        .set_runtime_id_with_capabilities("ws", "runtime", Vec::new());
    writes(&handle, &current(), "multica.node-delivery-unavailable").await;
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );

    for bad in [
        for_task(&target, &registration_id(&app), "task", 0),
        for_task(&target, &registration_id(&app), "  ", 1),
    ] {
        writes(&handle, &bad, "delivery.invalid_request").await;
    }
    for bad in [
        json!({"conclusion": "unknown"}),
        json!({"conclusion": "pass", "fields": {"count": true}}),
        json!({"conclusion": "pass", "blockCategory": "upstream"}),
        json!({"conclusion": "blocked", "reason": "x", "blockCategory": "issue"}),
        json!({"conclusion": "fail", "reason": "x", "bugIds": ["not-a-uuid"]}),
        json!({"conclusion": "fail", "reason": "x", "bugIds": [FIXED, FIXED]}),
        json!({"conclusion": "fail", "reason": "x",
               "defects": [{"title": "t", "severity": "huge", "foundStage": "dev"}]}),
    ] {
        expect_error(
            save(handle.clone(), save_request(&current(), draft(bad))).await,
            "delivery.invalid_request",
        );
    }

    gateway.ready.store(false, Ordering::SeqCst);
    writes(&handle, &current(), "multica.runtime-offline").await;
    gateway.ready.store(true, Ordering::SeqCst);
    writes(
        &handle,
        &for_task(&target, &registration_id(&app), "missing", 1),
        "delivery.conflict",
    )
    .await;
    assert!(
        gateway.calls().is_empty(),
        "no refused check reaches transport"
    );
}

#[tokio::test]
async fn previous_result_is_read_only_while_the_task_is_running() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    seed(
        &app,
        &target.scope.origin,
        &[Seed::new(REMOTE, "none", None, 1)],
    );
    let request = for_task(&target, &registration_id(&app), REMOTE, 1);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    shared.lock().unwrap().register_active_run(
        REMOTE,
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: target.scope.workspace_id.clone(),
            local_project_id: "project-1".into(),
            local_task_id: "task-1".into(),
            local_run_id: "run-1".into(),
            issue_id: Some("issue-1".into()),
            title: None,
            started_at: "1Z".into(),
            issue_kind: None,
        },
    );
    let review_result = json!(review(handle.clone(), request.clone()).await.unwrap());
    assert_eq!(review_result["writable"], false);
    writes(&handle, &request, "delivery.conflict").await;
    assert!(gateway.calls().is_empty());
    shared.lock().unwrap().drop_active_run(REMOTE);
    assert_eq!(
        json!(review(handle.clone(), request.clone()).await.unwrap())["writable"],
        true
    );
    submit(handle, request).await.unwrap();
    assert_eq!(gateway.calls(), ["send"]);
}

#[tokio::test]
async fn conversation_delivery_is_scoped_to_the_exact_managed_run_and_current_claim() {
    use crate::view_models_conversation::ConversationRunLocatorVm;
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, project, target) = desktop(home);
    let handle = app.handle().clone();
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let local = app
        .state::<DesktopState>()
        .app()
        .unwrap()
        .with_remote_execution();
    let (task, prepared) = local.prepare_conversation_run(&command()).unwrap();
    let mut run = prepared.run().clone();
    let task_uuid = run.task_uuid.clone().unwrap();
    let run_uuid = run.uuid.clone().unwrap();
    assert!(
        gateway
            .registered
            .set((
                project.clone(),
                task_uuid.clone(),
                run_uuid.clone(),
                target.clone()
            ))
            .is_ok()
    );
    let locator = || ConversationRunLocatorVm {
        project_id: project.clone(),
        task_id: run.task_id.clone(),
        task_uuid: Some(task_uuid.clone()),
        run_id: run.id.clone(),
    };
    let state = |input| get_local_delivery_state(handle.clone(), input);
    seed(
        &app,
        &target.scope.origin,
        &[Seed::new(REMOTE, "unknown", Some(LOST), 1)],
    );
    let db = database(&app);
    // The remote id alone cannot authorize a draft produced by a different local task.
    assert!(state(locator()).await.unwrap().is_none());
    db.execute("UPDATE deliveries SET
        task=CAST(json_set(CAST(task AS TEXT),'$.owner.projectId',?1,'$.owner.taskUuid',?2,'$.owner.runUuid',?3) AS BLOB),
        source=CAST(json_set(CAST(source AS TEXT),'$.locator.projectId',?1,'$.locator.taskUuid',?2,'$.runUuid',?3,'$.locator.taskId',?4,'$.locator.runId',?5) AS BLOB)",
        rusqlite::params![project, task_uuid, run_uuid, run.task_id, run.id]).unwrap();
    run.status = gold_band::domain::RunStatus::Completed;
    run.outcome = Some(RunOutcome::Success);
    run.execution.phase = gold_band::runtime::RuntimeExecutionPhase::Terminal;
    let path = local.paths.run_file(&run.task_id, &run.id);
    write_json(&path, &run).unwrap();
    let vm = json!(state(locator()).await.unwrap().unwrap());
    assert_eq!(vm["locator"]["remoteTaskId"], REMOTE);
    assert_eq!(vm["locator"]["registrationId"], registration_id(&app));
    assert_eq!(vm["delivery"]["submission"]["state"], "unknown");
    assert_eq!(vm["delivery"]["conclusion"], "pass");
    assert!(vm["delivery"].get("fields").is_none());
    for wrong in [
        ConversationRunLocatorVm {
            task_uuid: None,
            ..locator()
        },
        ConversationRunLocatorVm {
            task_uuid: Some("wrong".into()),
            ..locator()
        },
        ConversationRunLocatorVm {
            task_id: "../other".into(),
            ..locator()
        },
        ConversationRunLocatorVm {
            project_id: "other".into(),
            ..locator()
        },
    ] {
        assert!(state(wrong).await.unwrap().is_none());
    }
    run.uuid = Some(uuid::Uuid::new_v4().to_string());
    write_json(&path, &run).unwrap();
    assert!(state(locator()).await.unwrap().is_none());
    run.uuid = Some(run_uuid);
    write_json(&path, &run).unwrap();
    gateway.live.store(false, Ordering::SeqCst);
    assert!(state(locator()).await.unwrap().is_none());
    gateway.live.store(true, Ordering::SeqCst);
    let request = for_task(&target, &registration_id(&app), REMOTE, 1);
    check(handle.clone(), check_request(&request, "handled"))
        .await
        .unwrap();
    assert!(state(locator()).await.unwrap().is_none());
    drop((prepared, task));
}

#[tokio::test]
async fn draft_page_preserves_cursor_across_a_full_page_of_expired_claims() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    assert!(
        gateway
            .registered
            .set((String::new(), String::new(), String::new(), target.clone()))
            .is_ok()
    );
    let expired = (0..50)
        .map(|index| format!("expired-{index}"))
        .collect::<Vec<_>>();
    let mut rows = expired
        .iter()
        .enumerate()
        .map(|(i, id)| Seed::new(id, "none", None, 100 + i as i64))
        .collect::<Vec<_>>();
    rows.push(Seed {
        result: None,
        revision: 2,
        ..Seed::new(REMOTE, "none", None, 1)
    });
    seed(&app, &target.scope.origin, &rows);
    let query = || pending("draft", target.generation);
    let first = json!(list_pending(handle.clone(), query()).await.unwrap());
    assert_eq!(first["items"], json!([]));
    let next = || LocalPendingQuery {
        cursor: Some(first["nextCursor"].as_str().unwrap().to_owned()),
        registration_id: Some(registration_id(&app)),
        ..query()
    };
    let second = json!(list_pending(handle.clone(), next()).await.unwrap());
    assert_eq!(
        second["items"],
        json!([{
            "kind":"submission", "remoteTaskId":REMOTE, "revision":2, "updatedAt":1,
            "state":"none", "missingResult":true
        }])
    );
    assert_eq!(second["nextCursor"], json!(null));
    gateway.live.store(false, Ordering::SeqCst);
    assert_eq!(
        json!(list_pending(handle, next()).await.unwrap())["items"],
        json!([])
    );
}

#[tokio::test]
async fn claim_rules_guard_both_edits_and_submissions_before_any_transport() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let long_note = "测".repeat(gold_band::multica_delivery::MAX_OUTPUT_CHARS + 1);
    let long = serde_json::to_vec(&json!({"conclusion":"pass","note":long_note})).unwrap();
    seed(
        &app,
        &target.scope.origin,
        &[
            Seed {
                result: Some(FAIL),
                ..Seed::new("fail", "none", None, 1)
            },
            Seed {
                result: Some(REPORT),
                output_schema: Some(FILE_SCHEMA),
                ..Seed::new("upload", "none", None, 2)
            },
            Seed {
                result: Some(&long),
                ..Seed::new("length", "none", None, 3)
            },
            Seed {
                result: None,
                revision: 2,
                ..Seed::new("edit", "none", None, 4)
            },
        ],
    );
    freeze_report(&app, &target.scope.origin, "upload", b"body");
    let registration = registration_id(&app);
    let edit = for_task(&target, &registration, "edit", 2);
    let proposal = for_task(&target, &registration, "fail", 1);
    confirm(handle.clone(), proposal).await.unwrap();
    *gateway.rules.lock().unwrap() = NodeRules {
        can_fail: false,
        require_output: true,
    };
    let vm = json!(review(handle.clone(), edit.clone()).await.unwrap());
    assert_eq!(vm["canFail"], false);
    assert_eq!(vm["requireOutput"], true);
    for (task, input, code) in [
        (
            "fail",
            json!({"conclusion":"fail","reason":"wrong","note":"n"}),
            "delivery.node_cannot_fail",
        ),
        (
            "upload",
            json!({"conclusion":"pass","note":"  "}),
            "delivery.missing_output_note",
        ),
        (
            "length",
            json!({"conclusion":"pass","note":long_note}),
            "delivery.output_too_long",
        ),
    ] {
        expect_error(
            save(handle.clone(), save_request(&edit, draft(input))).await,
            code,
        );
        let request = for_task(&target, &registration, task, 1);
        expect_error(submit(handle.clone(), request.clone()).await, code);
        assert_eq!(
            json!(review(handle.clone(), request).await.unwrap())["submission"]["state"],
            "none"
        );
    }
    assert!(gateway.calls().is_empty());
    let valid = draft(json!({"conclusion":"pass","note":"done"}));
    assert_eq!(
        json!(save(handle, save_request(&edit, valid)).await.unwrap())["revision"],
        3
    );
}

#[tokio::test]
async fn review_projects_each_draft_and_needs_no_gateway() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[
            Seed {
                output_schema: Some(FIELDS_SCHEMA),
                result: Some(FIELDS),
                ..Seed::new("fields-task", "none", None, 1)
            },
            Seed {
                result: Some(FAIL),
                ..Seed::new("proposal-task", "failed", Some(CREATE_UNKNOWN), 2)
            },
            Seed {
                result: Some(BLOCKED),
                ..Seed::new("blocked-task", "none", None, 3)
            },
            Seed {
                result: None,
                revision: 2,
                output_schema: Some(FIELDS_SCHEMA),
                ..Seed::new("missing-task", "accepted", None, 4)
            },
        ],
    );
    freeze_report(&app, &origin, "fields-task", b"report body");
    let connection = database(&app);
    connection
        .execute(
            "UPDATE submissions SET step='create_defect:1' WHERE remote_task_id='proposal-task'",
            [],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE deliveries SET confirmed_revision=1, created=?1
             WHERE task_key=(SELECT task_key FROM submissions WHERE remote_task_id='proposal-task')",
            [CREATED],
        )
        .unwrap();

    let read = |task: &str, revision: u64| {
        review(
            handle.clone(),
            for_task(&target, &registration, task, revision),
        )
    };
    assert_eq!(
        json!(read("fields-task", 1).await.unwrap()),
        json!({
            "remoteTaskId": "fields-task",
            "revision": 1,
            "missingResult": false,
            "conclusion": "pass",
            "fields": [
                {"key": "report", "name": "Report", "kind": "file", "required": true,
                 "options": [], "current": "report.html", "frozen": true},
                {"key": "count", "name": "Count", "kind": "number", "required": false,
                 "options": [], "current": 3, "frozen": false},
                {"key": "kind", "name": "Kind", "kind": "enum", "required": true,
                 "options": ["a", "b"], "current": "a", "frozen": false}
            ],
            "note": "ship it",
            "attachments": [{"field": "report", "name": "report.html", "bytes": 11,
                             "markdownUrl": null}],
            "defects": [],
            "bugIds": [],
            "bugIdCount": 0,
            "confirmed": false,
            "submission": {"state": "none"},
            "created": [],
            "canFail": true,
            "requireOutput": false,
            "writable": false
        })
    );
    assert_eq!(
        json!(read("proposal-task", 1).await.unwrap()),
        json!({
            "remoteTaskId": "proposal-task",
            "revision": 1,
            "missingResult": false,
            "conclusion": "fail",
            "fields": [],
            "reason": "mismatch",
            "attachments": [],
            "defects": [{"ordinal": 0, "title": "broken link", "severity": "major",
                         "foundStage": "test"}],
            "bugIds": [FIXED],
            "bugIdCount": 1,
            "confirmed": true,
            "submission": {"state": "failed", "step": "create_defect", "ordinal": 1,
                           "detail": {"code": "delivery.create_defect_unknown", "ordinal": 1}},
            "created": [{"kind": "defect", "ordinal": 0, "title": "broken link"}],
            "canFail": true,
            "requireOutput": false,
            "writable": false
        })
    );
    let blocked = json!(read("blocked-task", 1).await.unwrap());
    for (pointer, expected) in [
        ("/conclusion", json!("blocked")),
        ("/reason", json!("waiting")),
        ("/blockCategory", json!("issue")),
        (
            "/blockIssueId",
            json!("8d3f2b1c-5e6a-4f7b-8c9d-0e1f2a3b4c5d"),
        ),
        ("/submission", json!({"state": "none"})),
    ] {
        assert_eq!(blocked.pointer(pointer), Some(&expected), "{pointer}");
    }
    assert!(blocked.get("note").is_none() && blocked.get("fields").unwrap() == &json!([]));
    assert_eq!(
        json!(read("missing-task", 2).await.unwrap()),
        json!({
            "remoteTaskId": "missing-task",
            "revision": 2,
            "missingResult": true,
            "conclusion": null,
            "fields": [
                {"key": "report", "name": "Report", "kind": "file", "required": true, "options": [], "frozen": false},
                {"key": "count", "name": "Count", "kind": "number", "required": false, "options": [], "frozen": false},
                {"key": "kind", "name": "Kind", "kind": "enum", "required": true, "options": ["a", "b"], "frozen": false}
            ],
            "attachments": [],
            "defects": [],
            "bugIds": [],
            "bugIdCount": 0,
            "confirmed": false,
            "submission": {"state": "accepted"},
            "created": [],
            "canFail": true,
            "requireOutput": false,
            "writable": false
        })
    );

    // A review is readable whatever the runtime does; only its writability depends on it.
    expect_error(read("proposal-task", 2).await, "delivery.conflict");
    expect_error(
        review(
            handle.clone(),
            for_task(&target, &registration, "missing-row", 1),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        review(handle.clone(), for_task(&target, &registration, "  ", 1)).await,
        "delivery.invalid_request",
    );
    let stale = LocalDeliveryRequest {
        locator: RemoteQueueLocator {
            binding_generation: target.generation + 1,
            ..for_task(&target, &registration, "task", 1).locator
        },
        revision: 1,
    };
    expect_error(review(handle.clone(), stale).await, "multica.auth-failed");
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    assert_eq!(
        json!(read("proposal-task", 1).await.unwrap())["writable"],
        true
    );
    gateway.ready.store(false, Ordering::SeqCst);
    assert_eq!(
        json!(read("proposal-task", 1).await.unwrap())["writable"],
        false
    );
    // After a restart the claim is gone while the gateway itself is ready again.
    gateway.ready.store(true, Ordering::SeqCst);
    gateway.live.store(false, Ordering::SeqCst);
    assert_eq!(
        json!(read("proposal-task", 1).await.unwrap())["writable"],
        false
    );
    assert!(
        gateway.calls().is_empty(),
        "a review never reaches transport"
    );
}

#[tokio::test]
async fn confirm_and_revoke_defects_compare_and_set_on_the_revision() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[
            Seed {
                result: Some(FAIL),
                ..Seed::new("proposal-task", "none", None, 1)
            },
            Seed::new("pass-task", "none", None, 2),
        ],
    );
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let request = for_task(&target, &registration, "proposal-task", 1);
    let stored = || async {
        let vm = json!(review(handle.clone(), request.clone()).await.unwrap());
        (vm["confirmed"].clone(), vm["writable"].clone())
    };
    let vm = json!(confirm(handle.clone(), request.clone()).await.unwrap());
    assert_eq!(
        (
            vm["confirmed"].clone(),
            vm["submission"].clone(),
            vm["writable"].clone()
        ),
        (json!(true), json!({"state": "none"}), json!(true))
    );
    expect_error(
        confirm(handle.clone(), request.clone()).await,
        "delivery.conflict",
    );
    expect_error(
        revoke(
            handle.clone(),
            for_task(&target, &registration, "proposal-task", 2),
        )
        .await,
        "delivery.conflict",
    );
    assert_eq!(stored().await, (json!(true), json!(true)));
    assert_eq!(
        json!(revoke(handle.clone(), request.clone()).await.unwrap())["confirmed"],
        false
    );
    expect_error(
        revoke(handle.clone(), request.clone()).await,
        "delivery.conflict",
    );
    // A draft without proposals has nothing to confirm.
    expect_error(
        confirm(
            handle.clone(),
            for_task(&target, &registration, "pass-task", 1),
        )
        .await,
        "delivery.conflict",
    );
    // A lost claim changes nothing.
    gateway.live.store(false, Ordering::SeqCst);
    expect_error(
        confirm(handle.clone(), request.clone()).await,
        "delivery.authority_unavailable",
    );
    // A lost claim leaves the draft readable but no longer writable.
    assert_eq!(stored().await, (json!(false), json!(false)));
    assert!(
        gateway.calls().is_empty(),
        "confirmation never reaches transport"
    );
}

#[tokio::test]
async fn submit_returns_the_settled_row_for_each_outcome() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[
            Seed {
                result: Some(FAIL),
                ..Seed::new("proposal-task", "none", None, 1)
            },
            Seed::new("pass-task", "none", None, 2),
            Seed::new("gated-task", "none", None, 3),
            Seed::new("unclaimed-task", "none", None, 4),
        ],
    );
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let emitted = updates(&app);
    let request = |task: &str| for_task(&target, &registration, task, 1);
    expect_error(
        submit(handle.clone(), request("proposal-task")).await,
        "delivery.confirmation_required",
    );
    assert_eq!(emitted(), 0, "a refused submit emits nothing");
    for (reply, submission) in [
        (
            SubmissionReply::Rejected,
            json!({"state": "failed", "step": "conclusion",
                   "detail": {"code": "delivery.send_rejected"}}),
        ),
        (
            SubmissionReply::Unknown,
            json!({"state": "unknown", "step": "conclusion",
                   "detail": {"code": "delivery.send_unknown"}}),
        ),
        (SubmissionReply::Accepted, json!({"state": "accepted"})),
    ] {
        gateway.answer(reply);
        let vm = json!(submit(handle.clone(), request("pass-task")).await.unwrap());
        assert_eq!(
            (vm["revision"].clone(), vm["submission"].clone()),
            (json!(1), submission)
        );
        assert_eq!(emitted(), 1, "a settled submit emits once");
    }
    // Accepted is final.
    expect_error(
        submit(handle.clone(), request("pass-task")).await,
        "delivery.conflict",
    );
    assert_eq!(emitted(), 0);

    // One submission at a time: a second click while the transport runs is a conflict.
    gateway.hold.store(true, Ordering::SeqCst);
    let first = tokio::spawn(submit(handle.clone(), request("gated-task")));
    gateway.wait_for_send().await;
    let sends = || {
        gateway
            .calls()
            .iter()
            .filter(|call| **call == "send")
            .count()
    };
    let before = sends();
    expect_error(
        submit(handle.clone(), request("gated-task")).await,
        "delivery.conflict",
    );
    assert_eq!(sends(), before);
    assert_eq!(emitted(), 0, "the refused second click emits nothing");
    assert_eq!(
        json!(review(handle.clone(), request("gated-task")).await.unwrap())["submission"],
        json!({"state": "sending", "step": "conclusion"})
    );
    gateway.release_send();
    assert_eq!(
        json!(first.await.unwrap().unwrap())["submission"],
        json!({"state": "accepted"})
    );
    assert_eq!(emitted(), 1);

    // A lost claim stops before any transport and leaves the row untouched.
    gateway.live.store(false, Ordering::SeqCst);
    let before = sends();
    expect_error(
        submit(handle.clone(), request("unclaimed-task")).await,
        "delivery.authority_unavailable",
    );
    assert_eq!(sends(), before);
    assert_eq!(emitted(), 0, "a stop before transport emits nothing");
    assert_eq!(
        json!(
            review(handle.clone(), request("unclaimed-task"))
                .await
                .unwrap()
        )["submission"],
        json!({"state": "none"})
    );
}

#[tokio::test]
async fn submit_creates_confirmed_defects_before_the_conclusion() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    seed(
        &app,
        &target.scope.origin,
        &[Seed {
            result: Some(FAIL),
            ..Seed::new("proposal-task", "none", None, 1)
        }],
    );
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let emitted = updates(&app);
    let request = for_task(&target, &registration, "proposal-task", 1);
    expect_error(
        submit(handle.clone(), request.clone()).await,
        "delivery.confirmation_required",
    );
    assert!(gateway.calls().is_empty(), "{:?}", gateway.calls());
    assert_eq!(emitted(), 0);
    confirm(handle.clone(), request.clone()).await.unwrap();

    // A refused creation stops before the conclusion and says where and why.
    gateway.refuse_defect.store(true, Ordering::SeqCst);
    let refused = json!(submit(handle.clone(), request.clone()).await.unwrap());
    assert_eq!(
        refused["submission"],
        json!({"state": "failed", "step": "create_defect", "ordinal": 0,
               "detail": {"code": "delivery.create_defect_rejected", "ordinal": 0}})
    );
    assert_eq!(gateway.calls(), ["verify", "create_defect"]);
    assert_eq!(refused["created"], json!([]));
    assert_eq!(emitted(), 1);

    gateway.refuse_defect.store(false, Ordering::SeqCst);
    let accepted = json!(submit(handle.clone(), request).await.unwrap());
    assert_eq!(
        (accepted["submission"].clone(), accepted["created"].clone()),
        (
            json!({"state": "accepted"}),
            json!([{"kind": "defect", "ordinal": 0, "title": "broken link"}])
        )
    );
    assert_eq!(emitted(), 1);
    assert_eq!(
        gateway.calls(),
        ["verify", "create_defect", "verify", "create_defect", "send"]
    );
    // The conclusion carries the created defect as an ordinary reference.
    assert!(matches!(
        gateway.sent.lock().unwrap().as_ref(),
        Some(Delivery::Fail { defects, bug_ids, .. })
            if defects.is_empty()
                && bug_ids.iter().map(ToString::to_string).eq([FIXED, DEFECT])
    ));
}

#[tokio::test]
async fn submit_streams_the_frozen_attachment_once_and_keeps_the_fact() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[Seed {
            output_schema: Some(FILE_SCHEMA),
            result: Some(REPORT),
            ..Seed::new("report-task", "none", None, 1)
        }],
    );
    freeze_report(&app, &origin, "report-task", b"<html>report</html>");
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let request = for_task(&target, &registration, "report-task", 1);

    gateway.answer(SubmissionReply::Rejected);
    let rejected = json!(submit(handle.clone(), request.clone()).await.unwrap());
    assert_eq!(
        rejected["submission"]["detail"],
        json!({"code": "delivery.send_rejected"})
    );
    assert_eq!(
        rejected["created"],
        json!([{"kind": "upload", "field": "report"}])
    );
    // F4: once uploaded, the attachment shows the link the upload was answered with.
    assert_eq!(
        rejected["attachments"],
        json!([{"field": "report", "name": "report.html", "bytes": 19,
                "markdownUrl": LINK}])
    );
    assert_eq!(
        gateway.uploaded.lock().unwrap().as_deref(),
        Some(b"<html>report</html>".as_slice())
    );

    // The conclusion was refused, so the same draft is sent again without a second upload.
    gateway.answer(SubmissionReply::Accepted);
    let accepted = json!(submit(handle.clone(), request.clone()).await.unwrap());
    assert_eq!(accepted["submission"], json!({"state": "accepted"}));
    assert_eq!(gateway.calls(), ["upload", "send", "verify", "send"]);
    assert!(matches!(
        gateway.sent.lock().unwrap().as_ref(),
        Some(Delivery::Pass { fields, .. })
            if fields["report"] == FieldValue::Text(UPLOAD.to_string())
    ));
    // A settled row keeps the link, and a fresh projection still reads it from the fact.
    let accepted_vm = json!(review(handle, request).await.unwrap());
    assert_eq!(accepted_vm["attachments"][0]["markdownUrl"], json!(LINK));
}

/// F6: a created defect carries its own text, and every uploaded file of the draft
/// is its evidence with the link the upload was answered with.
#[tokio::test]
async fn submit_creates_the_defect_with_its_description_and_the_uploaded_evidence() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let origin = target.scope.origin.clone();
    // A published fail draft whose proposed defect carries its own text.
    let draft = r#"{"conclusion":"fail","reason":"mismatch","fields":{"report":{"file":"report.html"}},"defects":[{"title":"broken link","severity":"major","found_stage":"test","description":"点击后 404"}]}"#
        .as_bytes();
    seed(
        &app,
        &origin,
        &[Seed {
            output_schema: Some(FILE_SCHEMA),
            result: Some(draft),
            ..Seed::new("evidence-task", "none", None, 1)
        }],
    );
    freeze_report(&app, &origin, "evidence-task", b"report body");
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let request = for_task(&target, &registration_id(&app), "evidence-task", 1);
    confirm(handle.clone(), request.clone()).await.unwrap();
    // The review shows the text so that a later save can send it back unchanged.
    assert_eq!(
        json!(review(handle.clone(), request.clone()).await.unwrap())["defects"],
        json!([{"ordinal": 0, "title": "broken link", "severity": "major",
                "foundStage": "test", "description": "点击后 404"}])
    );
    let accepted = json!(submit(handle, request).await.unwrap());
    assert_eq!(accepted["submission"], json!({"state": "accepted"}));
    // Nothing existing to verify: the file is uploaded, the defect created, the
    // conclusion sent, in that order.
    assert_eq!(gateway.calls(), ["upload", "create_defect", "send"]);
    assert_eq!(
        *gateway.defects.lock().unwrap(),
        [(
            Some("点击后 404".into()),
            vec![("report.html".into(), UPLOAD.to_string(), Some(LINK.into()))]
        )]
    );
}

/// A defect's text belongs to the draft: a save keeps it when the caller sends it
/// back, stores a blank one as none, and keeps the stored text when it is left out.
#[tokio::test]
async fn save_and_review_carry_a_defect_description() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    seed(
        &app,
        &target.scope.origin,
        &[Seed {
            // A node with definitions takes a note; one without output takes none.
            output_schema: Some(COUNT_SCHEMA),
            result: Some(FAIL),
            ..Seed::new("describe-task", "none", None, 1)
        }],
    );
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let registration = registration_id(&app);
    let at = |revision: u64| for_task(&target, &registration, "describe-task", revision);
    let defect = |note: &str, description: Option<&str>| {
        let mut defect = json!({"title": "broken link", "severity": "major", "foundStage": "test"});
        if let Some(description) = description {
            defect["description"] = json!(description);
        }
        draft(
            json!({"conclusion": "fail", "reason": "mismatch", "note": note,
                     "defects": [defect], "bugIds": [FIXED]}),
        )
    };

    // The published draft has no text; a blank one is stored as none.
    let saved = json!(
        save(
            handle.clone(),
            save_request(&at(1), defect("first look", Some("  ")))
        )
        .await
        .unwrap()
    );
    assert_eq!(saved["revision"], 2);
    assert_eq!(
        saved["defects"],
        json!([{"ordinal": 0, "title": "broken link", "severity": "major",
                "foundStage": "test"}])
    );
    let saved = json!(
        save(
            handle.clone(),
            save_request(&at(2), defect("second look", Some("点击后 404")))
        )
        .await
        .unwrap()
    );
    assert_eq!(saved["defects"][0]["description"], "点击后 404");
    // Sending the projection back with another note keeps the text.
    let saved = json!(
        save(
            handle.clone(),
            save_request(&at(3), defect("third look", Some("点击后 404")))
        )
        .await
        .unwrap()
    );
    assert_eq!(
        (
            saved["revision"].clone(),
            saved["defects"][0]["description"].clone()
        ),
        (json!(4), json!("点击后 404"))
    );
    let saved = json!(
        save(
            handle.clone(),
            save_request(&at(4), defect("fourth look", None))
        )
        .await
        .unwrap()
    );
    // A caller that leaves the text out keeps what the draft already holds.
    assert_eq!(saved["defects"][0]["description"], "点击后 404");
    assert!(gateway.calls().is_empty(), "a save never reaches transport");
}

const FILES_SCHEMA: &[u8] = br#"[
    {"key":"report","name":"Report","type":"file","required":true},
    {"key":"shot","name":"Shot","type":"file","required":true},
    {"key":"blob","name":"Blob","type":"file","required":true}
]"#;
const FILES: &[u8] = br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"},"shot":{"file":"shot.png"},"blob":{"file":"notes.txt"}}}"#;

fn file_request(
    target: &Target,
    registration: &str,
    revision: u64,
    field: &str,
) -> LocalDeliveryFileRequest {
    LocalDeliveryFileRequest {
        locator: for_task(target, registration, "files-task", revision).locator,
        revision,
        field: field.into(),
    }
}

fn export_request(
    request: &LocalDeliveryFileRequest,
    destination: &str,
) -> ExportLocalDeliveryFileRequest {
    ExportLocalDeliveryFileRequest {
        locator: request.locator.clone(),
        revision: request.revision,
        field: request.field.clone(),
        destination: destination.into(),
    }
}

#[test]
fn file_requests_refuse_unknown_fields() {
    let locator = json!({
        "workspaceId": "ws", "bindingGeneration": 0, "runtimeId": "runtime",
        "registrationId": "registration", "remoteTaskId": "task"
    });
    let read = json!({"locator": locator, "revision": 1, "field": "report"});
    assert!(serde_json::from_value::<LocalDeliveryFileRequest>(read.clone()).is_ok());
    let mut unknown = read.clone();
    unknown["path"] = json!("C:\\anywhere");
    assert!(serde_json::from_value::<LocalDeliveryFileRequest>(unknown).is_err());

    let mut export = read.clone();
    export["destination"] = json!("C:\\out\\report.html");
    assert!(serde_json::from_value::<ExportLocalDeliveryFileRequest>(export.clone()).is_ok());
    export["source"] = json!("C:\\store\\blob");
    assert!(serde_json::from_value::<ExportLocalDeliveryFileRequest>(export).is_err());
    // Without a destination it is not an export.
    assert!(serde_json::from_value::<ExportLocalDeliveryFileRequest>(read).is_err());
}

/// The frozen files of a draft: read as the conversation attachment viewer shows them
/// and exported byte for byte, both bound to the caller's scope and revision.
#[tokio::test]
async fn frozen_files_are_read_and_exported_through_scope_revision_and_recycling() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[Seed {
            output_schema: Some(FILES_SCHEMA),
            result: Some(FILES),
            ..Seed::new("files-task", "none", None, 1)
        }],
    );
    let png = b"\x89PNG\r\n\x1a\nplain bytes: only the name decides".to_vec();
    freeze_files(
        &app,
        &origin,
        "files-task",
        &[
            ("report", "report.html", b"<html>report</html>"),
            ("shot", "shot.png", &png),
            ("blob", "notes.txt", b"ab\0cd"),
        ],
    );
    let registration = registration_id(&app);
    let at = |revision: u64, field: &str| file_request(&target, &registration, revision, field);

    // UTF-8 text comes back as is; an inline image becomes a data URL.
    let text = read_file(handle.clone(), at(1, "report")).await.unwrap();
    assert_eq!(
        (
            text.kind.as_str(),
            text.title.as_str(),
            text.content.as_str()
        ),
        ("remote-delivery-file", "report.html", "<html>report</html>")
    );
    assert_eq!(
        text.metadata,
        json!({"mimeType": "text/html", "isImage": false, "encoding": "text", "size": 19})
    );
    let image = read_file(handle.clone(), at(1, "shot")).await.unwrap();
    assert_eq!(image.title, "shot.png");
    assert_eq!(
        image.content,
        format!("data:image/png;base64,{}", STANDARD.encode(&png))
    );
    assert_eq!(
        image.metadata,
        json!({"mimeType": "image/png", "isImage": true, "encoding": "data-url",
               "size": png.len()})
    );
    // Anything else, here text with a NUL, is reported by name and size only.
    let binary = read_file(handle.clone(), at(1, "blob")).await.unwrap();
    assert_eq!(binary.content, "");
    assert_eq!(
        binary.metadata,
        json!({"mimeType": "text/plain", "isImage": false, "encoding": "binary", "size": 5})
    );

    // Reading is not a write: a ready gateway lets the idle draft be written, while a
    // running task only takes that away. The file stays readable either way.
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let draft_request = for_task(&target, &registration, "files-task", 1);
    macro_rules! writable {
        () => {
            json!(review(handle.clone(), draft_request.clone()).await.unwrap())["writable"].clone()
        };
    }
    assert_eq!(writable!(), true);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    shared.lock().unwrap().register_active_run(
        "files-task",
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: target.scope.workspace_id.clone(),
            local_project_id: "project-1".into(),
            local_task_id: "task-1".into(),
            local_run_id: "run-1".into(),
            issue_id: Some("issue-1".into()),
            title: None,
            started_at: "1Z".into(),
            issue_kind: None,
        },
    );
    assert_eq!(writable!(), false);
    read_file(handle.clone(), at(1, "report")).await.unwrap();
    shared.lock().unwrap().drop_active_run("files-task");
    assert_eq!(writable!(), true);

    // The revision must be the published one, and the field one of its files.
    expect_error(
        read_file(handle.clone(), at(2, "report")).await,
        "delivery.conflict",
    );
    expect_error(
        read_file(handle.clone(), at(1, "other")).await,
        "delivery.conflict",
    );
    expect_error(
        read_file(handle.clone(), at(1, "  ")).await,
        "delivery.invalid_request",
    );
    // Another generation, registration or workspace never reaches the file.
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("exported-report.html");
    let destination = destination.to_str().unwrap();
    for (locator, code) in [
        (
            RemoteQueueLocator {
                binding_generation: target.generation + 1,
                ..at(1, "report").locator
            },
            "multica.auth-failed",
        ),
        (
            RemoteQueueLocator {
                registration_id: "another-registration".into(),
                ..at(1, "report").locator
            },
            "multica.runtime-offline",
        ),
        (
            // A workspace this account cannot see is refused like a lost binding.
            RemoteQueueLocator {
                workspace_id: "other-ws".into(),
                ..at(1, "report").locator
            },
            "multica.auth-failed",
        ),
    ] {
        let scoped = LocalDeliveryFileRequest {
            locator,
            revision: 1,
            field: "report".into(),
        };
        expect_error(read_file(handle.clone(), scoped.clone()).await, code);
        expect_error(
            export_file(handle.clone(), export_request(&scoped, destination)).await,
            code,
        );
    }

    // Export writes the same frozen bytes to the chosen absolute path.
    let request = at(1, "report");
    expect_error(
        export_file(
            handle.clone(),
            export_request(&request, "relative/report.html"),
        )
        .await,
        "delivery.invalid_request",
    );
    expect_error(
        export_file(handle.clone(), export_request(&request, "")).await,
        "delivery.invalid_request",
    );
    export_file(handle.clone(), export_request(&request, destination))
        .await
        .unwrap();
    assert_eq!(std::fs::read(destination).unwrap(), b"<html>report</html>");
    // An existing file is replaced whole, never left half written.
    std::fs::write(destination, b"stale").unwrap();
    export_file(handle.clone(), export_request(&request, destination))
        .await
        .unwrap();
    assert_eq!(std::fs::read(destination).unwrap(), b"<html>report</html>");
    let unwritable = dir.path().join("missing").join("report.html");
    expect_error(
        export_file(
            handle.clone(),
            export_request(&request, unwritable.to_str().unwrap()),
        )
        .await,
        "delivery.io",
    );
    assert!(!dir.path().join("missing").exists());

    // A recycled frozen copy reads as stale as a replaced revision.
    let paths = app.state::<DesktopState>().app().unwrap().paths.clone();
    std::fs::remove_dir_all(
        delivery_root(&paths).join("snapshot-11111111-1111-4111-8111-111111111111"),
    )
    .unwrap();
    expect_error(
        read_file(handle.clone(), at(1, "report")).await,
        "delivery.conflict",
    );
    expect_error(
        export_file(handle, export_request(&request, destination)).await,
        "delivery.conflict",
    );
    assert_eq!(std::fs::read(destination).unwrap(), b"<html>report</html>");
    assert!(
        gateway.calls().is_empty(),
        "reading and exporting never reach transport"
    );
}

#[tokio::test]
async fn save_publishes_a_new_revision_and_clears_the_submission() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[
            Seed {
                // A node with definitions takes a note; one without output takes none.
                output_schema: Some(COUNT_SCHEMA),
                ..Seed::new("failed-task", "failed", Some(REJECTED), 1)
            },
            Seed {
                output_schema: Some(FILE_SCHEMA),
                result: Some(REPORT),
                ..Seed::new("frozen-task", "none", None, 2)
            },
            Seed::new("accepted-task", "accepted", None, 3),
            Seed {
                output_schema: Some(COUNT_SCHEMA),
                result: None,
                revision: 2,
                ..Seed::new("missing-task", "none", None, 4)
            },
        ],
    );
    freeze_report(&app, &origin, "frozen-task", b"frozen report");
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let at = |task: &str, revision: u64| for_task(&target, &registration, task, revision);

    let saved = json!(
        save(
            handle.clone(),
            save_request(
                &at("failed-task", 1),
                draft(json!({"conclusion": "pass", "note": "double checked"}))
            )
        )
        .await
        .unwrap()
    );
    assert_eq!(
        (
            saved["revision"].clone(),
            saved["note"].clone(),
            saved["submission"].clone()
        ),
        (json!(2), json!("double checked"), json!({"state": "none"}))
    );
    // An unchanged draft, a stale revision and content the rules refuse all change nothing.
    expect_error(
        save(
            handle.clone(),
            save_request(
                &at("failed-task", 2),
                draft(json!({"conclusion": "pass", "note": "double checked"})),
            ),
        )
        .await,
        "delivery.invalid_revision",
    );
    expect_error(
        save(
            handle.clone(),
            save_request(&at("failed-task", 1), draft(json!({"conclusion": "pass"}))),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        save(
            handle.clone(),
            save_request(&at("failed-task", 2), draft(json!({"conclusion": "fail"}))),
        )
        .await,
        "delivery.invalid_revision",
    );
    assert_eq!(
        json!(review(handle.clone(), at("failed-task", 2)).await.unwrap())["note"],
        "double checked"
    );

    // A frozen attachment is named by its stored reference or not at all.
    expect_error(
        save(
            handle.clone(),
            save_request(
                &at("frozen-task", 1),
                draft(json!({"conclusion": "pass", "fields": {"report": "other.html"}})),
            ),
        )
        .await,
        "delivery.invalid_revision",
    );
    let frozen = json!(
        save(
            handle.clone(),
            save_request(&at("frozen-task", 1), draft(json!({"conclusion": "pass", "fields": {"report": "report.html"}, "note": "checked"})))
        )
        .await
        .unwrap()
    );
    assert_eq!(
        (
            frozen["revision"].clone(),
            frozen["fields"][0]["frozen"].clone(),
            frozen["attachments"].clone()
        ),
        (
            json!(2),
            json!(true),
            json!([{"field": "report", "name": "report.html", "bytes": 13,
                    "markdownUrl": null}])
        )
    );
    // An accepted conclusion is final.
    expect_error(
        save(
            handle.clone(),
            save_request(
                &at("accepted-task", 1),
                draft(json!({"conclusion": "pass", "note": "late"})),
            ),
        )
        .await,
        "delivery.conflict",
    );

    // A missing result is completed here, and the completed draft can be sent.
    let completed = json!(
        save(
            handle.clone(),
            save_request(
                &at("missing-task", 2),
                draft(json!({"conclusion": "pass", "note": "written by hand"}))
            )
        )
        .await
        .unwrap()
    );
    assert_eq!(
        (
            completed["revision"].clone(),
            completed["missingResult"].clone(),
            completed["conclusion"].clone()
        ),
        (json!(3), json!(false), json!("pass"))
    );
    assert_eq!(
        json!(submit(handle.clone(), at("missing-task", 3)).await.unwrap())["submission"],
        json!({"state": "accepted"})
    );
    assert_eq!(gateway.calls(), ["send"]);
}

#[tokio::test]
async fn manual_check_hides_failed_and_unknown_rows_without_a_claim() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    seed(
        &app,
        &origin,
        &[
            Seed::new("failed-task", "failed", Some(REJECTED), 1),
            Seed::new("unknown-task", "unknown", Some(LOST), 2),
            Seed::new("idle-task", "none", None, 3),
        ],
    );
    let at = |task: &str, revision: u64| for_task(&target, &registration, task, revision);
    let emitted = updates(&app);
    // No gateway is installed: the acknowledgement is a local bookkeeping write that
    // leaves every draft row as it was.
    let drafts = || -> Vec<(Vec<u8>, i64)> {
        let connection = database(&app);
        let mut statement = connection
            .prepare("SELECT result, revision FROM deliveries ORDER BY task_key")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before = drafts();
    assert_eq!(before.len(), 3);
    for task in ["failed-task", "unknown-task"] {
        assert_eq!(
            json!(
                check(
                    handle.clone(),
                    check_request(&at(task, 1), "handled offline")
                )
                .await
                .unwrap()
            ),
            json!({"remoteTaskId": task, "revision": 1})
        );
    }
    // Acknowledging again only replaces the note.
    check(
        handle.clone(),
        check_request(&at("failed-task", 1), "seen twice"),
    )
    .await
    .unwrap();
    expect_error(
        check(handle.clone(), check_request(&at("idle-task", 1), "x")).await,
        "delivery.conflict",
    );
    expect_error(
        check(handle.clone(), check_request(&at("failed-task", 2), "x")).await,
        "delivery.conflict",
    );
    expect_error(
        check(handle.clone(), check_request(&at("failed-task", 1), "   ")).await,
        "delivery.invalid_revision",
    );
    expect_error(
        check(handle.clone(), check_request(&at("failed-task", 0), "x")).await,
        "delivery.invalid_request",
    );

    // Both lists are empty and the drafts were not touched.
    for category in ["verify", "revise"] {
        let page = json!(
            list_pending(handle.clone(), pending(category, target.generation))
                .await
                .unwrap()
        );
        assert_eq!(page["items"], json!([]), "{category}");
    }
    assert_eq!(drafts(), before);
    assert_eq!(emitted(), 0, "an acknowledgement emits nothing");
    let connection = database(&app);
    let notes = connection
        .prepare("SELECT remote_task_id, note FROM submissions WHERE note IS NOT NULL ORDER BY 1")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [
            ("failed-task".to_owned(), "seen twice".to_owned()),
            ("unknown-task".to_owned(), "handled offline".to_owned()),
        ]
    );
}
