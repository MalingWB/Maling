//! Explicit local delivery commands: gating, projections and compare-and-set writes.
use super::*;
use crate::multica::{
    client::RUNTIME_TASK_DELIVERY_V1,
    task::{
        board::RemoteQueueLocator,
        delivery_actions::{
            ExportLocalDeliveryFileRequest, LocalDeliveryFileRequest, LocalDeliveryRequest,
            acknowledge_local_delivery as check, export_local_delivery_file as export_file,
            get_local_delivery_state, read_local_delivery_file as read_file,
            review_local_delivery as review, submit_local_delivery as submit,
        },
        pending::{LocalPendingQuery, list_local_pending_submissions as list_pending},
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::multica_delivery::{
    Delivery, FieldValue, NodeRules,
    local::{
        CreateDefectReply, CreateDefectRequest, DefectConfirmation, NodeState, ResourceBinding,
        UploadConfirmation, UploadReply, UploadRequest, VerificationError, VerificationEvidence,
        VerificationRequest,
    },
};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tauri::test::MockRuntime;

use super::pending::{
    BLOCKED, CREATE_UNKNOWN, FAIL, FIELDS, FIELDS_SCHEMA, FILE_SCHEMA, LOST, REJECTED, RELEASED,
    REMOTE_ENDED, REPORT, Seed, database, delivery_root, expect_error, freeze_files, freeze_report,
    seed,
};

const FIXED: &str = "6b8f1d3e-4a25-4c7b-9d0e-2f3a4b5c6d7e";
const UPLOAD: uuid::Uuid = uuid::Uuid::from_u128(0x2a4c_6e8f_1b3d_4f5a_9c7e_8d0b_2f4a_6c8e);
const DEFECT: &str = "11111111-1111-4111-8111-111111111111";
/// The persistent link the fixture server answers for its upload.
const LINK: &str =
    "https://multica.example.invalid/api/attachments/2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e/download";
const CREATED: &[u8] = br#"[{"kind":"defect","ordinal":0,"title":"broken link","defect_id":"11111111-1111-4111-8111-111111111111"}]"#;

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
    /// The settlement reads (T4): whether the remote task is still in flight, its latest
    /// node state (`None` = unreadable, `Some(None)` = not listed), whether a release is
    /// confirmed, and what the releases carried.
    task_live: Mutex<Option<bool>>,
    node: Mutex<Option<Option<NodeState>>>,
    release_reply: AtomicBool,
    released: Mutex<Vec<String>>,
    pauses: AtomicUsize,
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
            // By default the task is in flight and the node has not moved on.
            task_live: Mutex::new(Some(true)),
            node: Mutex::new(Some(Some(NodeState {
                state: "running".into(),
                round: Some(1),
                ..Default::default()
            }))),
            release_reply: AtomicBool::new(true),
            released: Mutex::new(Vec::new()),
            pauses: AtomicUsize::new(0),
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
    fn ready(&self, target: &Target) -> anyhow::Result<()> {
        anyhow::ensure!(
            target.scope == self.scope
                && target.generation == self.generation
                && self.ready.load(Ordering::SeqCst)
        );
        Ok(())
    }

    fn node_rules(&self, target: &Target) -> Option<NodeRules> {
        self.ready(target)
            .is_ok()
            .then(|| *self.rules.lock().unwrap())
    }

    fn registered_task(&self, project_id: &str, task_uuid: &str, run_uuid: &str) -> Option<Target> {
        let (p, t, r, target) = self.registered.get()?;
        (p == project_id && t == task_uuid && r == run_uuid).then(|| target.clone())
    }

    fn holds_claim(&self, target: &Target) -> bool {
        self.ready(target).is_ok()
            && self.live.load(Ordering::SeqCst)
            && self
                .registered
                .get()
                .is_some_and(|(_, _, _, current)| current == target)
    }

    fn claim_queued(&self, _: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        anyhow::bail!("unavailable")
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

    fn claim_lost(&self, _: &Target) -> bool {
        !self.live.load(Ordering::SeqCst)
    }

    fn forget_claim(&self, _: &Target) {
        self.live.store(false, Ordering::SeqCst);
    }

    fn fail(&self, target: &Target, task: &DeliveryTask, _: &str, reason: &str) -> bool {
        assert_eq!(reason, "agent_blocked");
        assert_eq!(target.remote_task_id, task.remote_task_id);
        self.calls.lock().unwrap().push("abandon");
        self.live.swap(false, Ordering::SeqCst)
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

    fn task_live(&self, _: &Target) -> Option<bool> {
        *self.task_live.lock().unwrap()
    }

    fn node_state(&self, target: &Target, task: &DeliveryTask) -> Option<Option<NodeState>> {
        assert_eq!(target.scope, self.scope);
        assert_eq!(target.remote_task_id, task.remote_task_id);
        let mut response = self.node.lock().unwrap().clone()?;
        if let Some(node) = &mut response {
            node.task_id = Some(task.remote_task_id.clone());
        }
        Some(response)
    }

    /// Records the summary and keeps the claim: the store alone then refuses a second send.
    fn release_with_output(&self, _: &Target, output: &str) -> bool {
        self.released.lock().unwrap().push(output.to_owned());
        self.release_reply.load(Ordering::SeqCst)
    }

    fn pause(&self) {
        self.pauses.fetch_add(1, Ordering::SeqCst);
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

async fn writes(handle: &Handle, request: &LocalDeliveryRequest, code: &str) {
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
    assert_eq!(review_result["resubmittable"], false);
    writes(&handle, &request, "delivery.conflict").await;
    assert!(gateway.calls().is_empty());
    shared.lock().unwrap().drop_active_run(REMOTE);
    assert_eq!(
        json!(review(handle.clone(), request.clone()).await.unwrap())["resubmittable"],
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
    // T4: a lost answer is never submitted again, whatever the claim says.
    assert_eq!(vm["delivery"]["resubmittable"], false);
    let request = for_task(&target, &registration_id(&app), REMOTE, 1);
    let resubmittable = || async {
        let run = json!(state(locator()).await.unwrap().unwrap());
        let page = json!(
            list_pending(handle.clone(), pending("attention", target.generation))
                .await
                .unwrap()
        );
        let draft = json!(review(handle.clone(), request.clone()).await.unwrap());
        let flag = &run["delivery"]["resubmittable"];
        assert_eq!(page["items"][0]["remoteTaskId"], REMOTE);
        assert_eq!(&page["items"][0]["resubmittable"], flag);
        assert_eq!(&draft["resubmittable"], flag);
        assert_eq!(draft["staleAfterChange"], false);
        assert!(draft.get("writable").is_none());
        flag.clone()
    };
    let set_row = |state: &'static str, detail: &[u8]| {
        database(&app)
            .execute(
                "UPDATE submissions SET state=?1, detail=?2 WHERE remote_task_id=?3",
                rusqlite::params![state, detail, REMOTE],
            )
            .unwrap();
    };
    // A Workflow whose manifest failed node validation has a reservation but
    // neither a published result nor a confirmed absence. Only the idle owner
    // may abandon it; the rejected candidate is never a draft.
    let source: Vec<u8> = db
        .query_row("SELECT source FROM deliveries", [], |r| r.get(0))
        .unwrap();
    db.execute("UPDATE deliveries SET result=NULL, missing_result=0, source=CAST(json_set(CAST(source AS TEXT),'$.producer','workflow') AS BLOB)", []).unwrap();
    db.execute(
        "UPDATE submissions SET state='none', detail=NULL, step=NULL",
        [],
    )
    .unwrap();
    let invalid = json!(state(locator()).await.unwrap().unwrap());
    assert_eq!(invalid["canAbandon"], true);
    assert_eq!(invalid["delivery"]["missingResult"], true);
    assert_eq!(invalid["delivery"]["resubmittable"], false);
    let owner = crate::multica::task::delivery_actions::resolve_run(&handle, &locator())
        .unwrap()
        .unwrap();
    let busy = crate::multica::task::follow_up::Turn::reserve(&handle, &owner).unwrap();
    assert!(state(locator()).await.unwrap().is_none());
    drop(busy);
    assert!(submit(handle.clone(), request.clone()).await.is_err());
    assert!(gateway.calls().is_empty());
    gateway.live.store(false, Ordering::SeqCst);
    assert!(state(locator()).await.unwrap().is_none());
    gateway.live.store(true, Ordering::SeqCst);
    db.execute(
        "UPDATE deliveries SET source=?1,result=?2",
        rusqlite::params![source, br#"{"conclusion":"pass"}"#.as_slice()],
    )
    .unwrap();
    // A changed workspace preserves the previous result for review, but only a
    // new authorized follow-up may replace it. An admitted turn blocks submit.
    set_row("none", br#"{"code":"delivery.stale_after_change"}"#);
    let stale = json!(state(locator()).await.unwrap().unwrap());
    assert_eq!(stale["staleAfterChange"], true);
    assert_eq!(stale["delivery"]["resubmittable"], false);
    assert_eq!(stale["canAbandon"], true);
    let draft = json!(review(handle.clone(), request.clone()).await.unwrap());
    assert_eq!(draft["staleAfterChange"], true);
    assert_eq!(draft["resubmittable"], false);
    let managed = crate::multica::task::delivery_actions::resolve_run(&handle, &locator())
        .unwrap()
        .unwrap();
    let turn = crate::multica::task::follow_up::Turn::reserve(&handle, &managed).unwrap();
    assert!(managed.current_record().unwrap().replaceable());
    expect_error(
        submit(handle.clone(), request.clone()).await,
        "delivery.conflict",
    );
    assert!(crate::multica::task::follow_up::Turn::reserve(&handle, &managed).is_err());
    drop(turn);
    assert!(gateway.calls().is_empty());
    // A refusal with no remote write can be sent again while the claim is live and no run
    // is active; a running task keeps its previous result read-only.
    set_row("failed", REJECTED);
    assert_eq!(resubmittable().await, true);
    let shared = app.state::<SharedMulticaState>().inner().clone();
    shared.lock().unwrap().register_active_run(
        REMOTE,
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: target.scope.workspace_id.clone(),
            local_project_id: project.clone(),
            local_task_id: "task-1".into(),
            local_run_id: "run-1".into(),
            issue_id: Some("issue-1".into()),
            title: None,
            started_at: "1Z".into(),
            issue_kind: None,
        },
    );
    assert_eq!(resubmittable().await, false);
    shared.lock().unwrap().drop_active_run(REMOTE);
    // A row the remote closed, or one that already wrote remotely, is never submitted again.
    set_row("failed", RELEASED);
    let closed = json!(
        list_pending(handle.clone(), pending("attention", target.generation))
            .await
            .unwrap()
    );
    assert_eq!(closed["items"], json!([]));
    assert_eq!(
        json!(review(handle.clone(), request.clone()).await.unwrap())["resubmittable"],
        false
    );
    let created: &[u8] =
        br#"[{"kind":"upload","field":"report","attachment_id":"2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e"}]"#;
    let set_created = |created: &[u8]| {
        database(&app)
            .execute(
                "UPDATE deliveries SET created=?1
                 WHERE task_key=(SELECT task_key FROM submissions WHERE remote_task_id=?2)",
                rusqlite::params![created, REMOTE],
            )
            .unwrap();
    };
    set_row("failed", REJECTED);
    for fact in [created, CREATED] {
        set_created(fact);
        assert_eq!(resubmittable().await, false);
    }
    // Back to the lost answer the rest of this test reads.
    set_created(b"[]");
    set_row("unknown", LOST);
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
    let archived = json!(state(locator()).await.unwrap().unwrap());
    assert_eq!(archived["delivery"]["submission"]["state"], "unknown");
    assert_eq!(archived["delivery"]["resubmittable"], false);
    assert_eq!(archived["canAbandon"], false);
    assert_eq!(archived["canContinue"], false);
    assert!(
        crate::multica::task::delivery_actions::resolve_run(&handle, &locator())
            .unwrap()
            .is_none()
    );
    gateway.live.store(true, Ordering::SeqCst);
    check(handle.clone(), request.clone()).await.unwrap();
    assert!(state(locator()).await.unwrap().is_none());
    drop((prepared, task));
}

#[tokio::test]
async fn reopened_conversation_can_review_a_completed_delivery_without_restoring_a_claim() {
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
    let (_task, prepared) = local.prepare_conversation_run(&command()).unwrap();
    let mut run = prepared.run().clone();
    run.status = gold_band::domain::RunStatus::Completed;
    run.outcome = Some(RunOutcome::Success);
    run.execution.phase = gold_band::runtime::RuntimeExecutionPhase::Terminal;
    write_json(&local.paths.run_file(&run.task_id, &run.id), &run).unwrap();
    let locator = || ConversationRunLocatorVm {
        project_id: project.clone(),
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        run_id: run.id.clone(),
    };
    let mut report = Seed::new(REMOTE, "none", None, 1);
    report.result = Some(REPORT);
    report.output_schema = Some(FILE_SCHEMA);
    seed(&app, &target.scope.origin, &[report]);
    freeze_report(&app, &target.scope.origin, REMOTE, b"report");
    let db = database(&app);
    db.execute("UPDATE deliveries SET
        task=CAST(json_set(CAST(task AS TEXT),'$.owner.projectId',?1,'$.owner.taskUuid',?2,'$.owner.runUuid',?3) AS BLOB),
        source=CAST(json_set(CAST(source AS TEXT),'$.locator.projectId',?1,'$.locator.taskUuid',?2,'$.runUuid',?3,'$.locator.taskId',?4,'$.locator.runId',?5) AS BLOB)",
        rusqlite::params![project, run.task_uuid, run.uuid, run.task_id, run.id]).unwrap();
    let request = for_task(&target, &registration_id(&app), REMOTE, 1);
    submit(handle.clone(), request.clone()).await.unwrap();
    gateway.live.store(false, Ordering::SeqCst);
    assert!(gateway.registered.get().is_none());
    let sent = gateway.calls();
    let archived = json!(
        get_local_delivery_state(handle.clone(), locator())
            .await
            .unwrap()
            .unwrap()
    );
    assert_eq!(archived["delivery"]["submission"]["state"], "accepted");
    assert_eq!(archived["locator"]["registrationId"], registration_id(&app));
    assert_eq!(archived["locator"]["remoteTaskId"], REMOTE);
    assert_eq!(archived["delivery"]["resubmittable"], false);
    assert_eq!(archived["canAbandon"], false);
    let review_request = LocalDeliveryRequest {
        locator: serde_json::from_value(archived["locator"].clone()).unwrap(),
        revision: archived["delivery"]["revision"].as_u64().unwrap(),
    };
    let detail = json!(review(handle.clone(), review_request).await.unwrap());
    assert_eq!(detail["attachments"][0]["markdownUrl"], LINK);
    assert_eq!(detail["resubmittable"], false);
    // The same identity is not a write capability, even for a clean, retryable draft.
    db.execute(
        "UPDATE deliveries SET result=?1,attachments=NULL,created=X'5B5D',output_schema=NULL",
        [br#"{"conclusion":"pass"}"#.as_slice()],
    )
    .unwrap();
    for detail in [RELEASED, REMOTE_ENDED, REJECTED] {
        db.execute("UPDATE submissions SET state='failed',detail=?1", [detail])
            .unwrap();
        let state = json!(
            get_local_delivery_state(handle.clone(), locator())
                .await
                .unwrap()
                .unwrap()
        );
        assert_eq!(state["delivery"]["resubmittable"], false);
        assert_eq!(state["canAbandon"], false);
        assert!(submit(handle.clone(), request.clone()).await.is_err());
    }
    assert_eq!(gateway.calls(), sent);
    db.execute("UPDATE deliveries SET task=CAST(json_set(CAST(task AS TEXT),'$.owner.origin.account','foreign') AS BLOB)", []).unwrap();
    assert!(
        get_local_delivery_state(handle.clone(), locator())
            .await
            .unwrap()
            .is_none()
    );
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
            "state":"none", "missingResult":true, "resubmittable":false, "canAcknowledge":false,
            "projectId":"project-1", "taskId":"task-1", "runId":"run-1", "staleAfterChange":false
        }])
    );
    assert_eq!(second["nextCursor"], json!(null));
    gateway.live.store(false, Ordering::SeqCst);
    assert_eq!(
        json!(list_pending(handle, next()).await.unwrap())["items"],
        json!([])
    );
}

/// T4: a listing row is resubmittable only with a live claim and a record that may be sent
/// again. A lost answer or a row the remote closed is never resubmittable; a clean refusal is.
#[tokio::test]
async fn pending_rows_are_resubmittable_only_with_a_live_claim_and_a_clean_record() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    seed(
        &app,
        &target.scope.origin,
        &[
            Seed::new("refused-task", "failed", Some(REJECTED), 1),
            Seed::new("released-task", "failed", Some(RELEASED), 2),
            Seed::new("lost-task", "unknown", Some(LOST), 3),
            Seed::new("ended-task", "unknown", Some(REMOTE_ENDED), 4),
        ],
    );
    let items = |category: &'static str| {
        let handle = handle.clone();
        async move {
            json!(
                list_pending(handle, pending(category, target.generation))
                    .await
                    .unwrap()
            )["items"]
                .clone()
        }
    };
    let flags = |category: &'static str| {
        let category = category;
        async move {
            items(category)
                .await
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        item["remoteTaskId"].as_str().unwrap().to_owned(),
                        item["resubmittable"].clone(),
                    )
                })
                .collect::<Vec<_>>()
        }
    };
    // Released and ended executions do not need attention. A clean refusal
    // becomes actionable only while this exact task is held.
    let expected = |claimed| {
        vec![
            ("lost-task".to_owned(), json!(false)),
            ("refused-task".to_owned(), json!(claimed)),
        ]
    };
    assert_eq!(flags("attention").await, expected(false));
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let mut claimed = target.clone();
    claimed.remote_task_id = "refused-task".into();
    assert!(
        gateway
            .registered
            .set((String::new(), String::new(), String::new(), claimed))
            .is_ok()
    );
    assert_eq!(flags("attention").await, expected(true));
    gateway.live.store(false, Ordering::SeqCst);
    assert_eq!(flags("attention").await, expected(false));
}

#[tokio::test]
async fn claim_rules_guard_submissions_before_any_transport() {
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
                output_schema: Some(b"[]"),
                ..Seed::new("free", "none", None, 2)
            },
            Seed {
                result: Some(&long),
                ..Seed::new("length", "none", None, 3)
            },
            Seed {
                output_schema: Some(FIELDS_SCHEMA),
                result: Some(FIELDS),
                ..Seed::new("no-note", "none", None, 4)
            },
        ],
    );
    freeze_report(&app, &target.scope.origin, "no-note", b"body");
    let registration = registration_id(&app);
    *gateway.rules.lock().unwrap() = NodeRules {
        can_fail: false,
        require_output: true,
        ..Default::default()
    };
    for (task, code) in [
        ("fail", "delivery.node_cannot_fail"),
        ("free", "delivery.missing_output_note"),
        ("length", "delivery.output_too_long"),
    ] {
        let request = for_task(&target, &registration, task, 1);
        expect_error(submit(handle.clone(), request.clone()).await, code);
        assert_eq!(
            json!(review(handle.clone(), request).await.unwrap())["submission"]["state"],
            "none"
        );
    }
    *gateway.rules.lock().unwrap() = NodeRules {
        output_note: false,
        ..Default::default()
    };
    let request = for_task(&target, &registration, "no-note", 1);
    let result = submit(handle, request).await;
    expect_error(result, "delivery.output_not_accepted");
    assert!(gateway.calls().is_empty());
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
            "UPDATE deliveries SET created=?1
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
                {"key":"report","name":"Report","kind":"file","current":"report.html"},
                {"key":"count","name":"Count","kind":"number","current":3},
                {"key":"kind","name":"Kind","kind":"enum","current":"a"}
            ],
            "note": "ship it",
            "attachments": [{"field": "report", "name": "report.html", "bytes": 11,
                             "markdownUrl": null, "independent": false}],
            "defects": [],
            "bugIds": [],
            "bugIdCount": 0,
            "staleAfterChange": false,
            "submission": {"state": "none"},
            "created": [],
            "resubmittable": false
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
            "staleAfterChange": false,
            "submission": {"state": "failed", "step": "create_defect", "ordinal": 1,
                           "detail": {"code": "delivery.create_defect_unknown", "ordinal": 1}},
            "created": [{"kind": "defect", "ordinal": 0, "title": "broken link"}],
            "resubmittable": false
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
                {"key":"report","name":"Report","kind":"file"},
                {"key":"count","name":"Count","kind":"number"},
                {"key":"kind","name":"Kind","kind":"enum"}
            ],
            "attachments": [],
            "defects": [],
            "bugIds": [],
            "bugIdCount": 0,
            "staleAfterChange": false,
            "submission": {"state": "accepted"},
            "created": [],
            "resubmittable": false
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
    let flags = |task: &str| {
        let handle = handle.clone();
        let request = for_task(&target, &registration, task, 1);
        async move {
            let vm = json!(review(handle, request).await.unwrap());
            vm["resubmittable"].clone()
        }
    };
    // A row that already created a defect remotely is never written or sent again (T4),
    // however ready the runtime is.
    assert_eq!(flags("proposal-task").await, json!(false));
    // A row nothing has been sent for can be written and submitted.
    assert_eq!(flags("fields-task").await, json!(true));
    gateway.ready.store(false, Ordering::SeqCst);
    assert_eq!(flags("fields-task").await, json!(false));
    // After a restart the claim is gone while the gateway itself is ready again.
    gateway.ready.store(true, Ordering::SeqCst);
    gateway.live.store(false, Ordering::SeqCst);
    assert_eq!(flags("fields-task").await, json!(false));
    assert!(
        gateway.calls().is_empty(),
        "a review never reaches transport"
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
            // One row per outcome: a row that settled cannot be sent again (T4).
            Seed::new("rejected-task", "none", None, 2),
            Seed::new("unknown-task", "none", None, 3),
            Seed::new("accepted-task", "none", None, 4),
            Seed::new("gated-task", "none", None, 5),
            Seed::new("unclaimed-task", "none", None, 6),
        ],
    );
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let emitted = updates(&app);
    let request = |task: &str| for_task(&target, &registration, task, 1);
    for (task, reply, submission, resubmittable) in [
        (
            "rejected-task",
            SubmissionReply::Rejected,
            json!({"state": "failed", "step": "conclusion",
                   "detail": {"code": "delivery.send_rejected"}}),
            true,
        ),
        // The answer was lost: the task was in flight and the node had not moved on, so the
        // task was released with a summary. Where it stopped stays visible.
        (
            "unknown-task",
            SubmissionReply::Unknown,
            json!({"state": "unknown", "step": "conclusion",
                   "detail": {"code": "delivery.released"}}),
            false,
        ),
        (
            "accepted-task",
            SubmissionReply::Accepted,
            json!({"state": "accepted"}),
            false,
        ),
    ] {
        gateway.answer(reply);
        let vm = json!(submit(handle.clone(), request(task)).await.unwrap());
        assert_eq!(
            (
                vm["revision"].clone(),
                vm["submission"].clone(),
                vm["resubmittable"].clone(),
            ),
            (json!(1), submission, json!(resubmittable)),
            "{task}"
        );
        assert_eq!(emitted(), 1, "a settled submit emits once");
    }
    // Only the lost answer needed the remote: read while in flight, then released.
    assert_eq!(
        gateway.released.lock().unwrap().len(),
        1,
        "only the lost answer released the task"
    );
    assert_eq!(
        gateway.pauses.load(Ordering::SeqCst),
        2,
        "three reads, two pauses"
    );

    // Accepted is final.
    expect_error(
        submit(handle.clone(), request("accepted-task")).await,
        "delivery.conflict",
    );
    assert_eq!(emitted(), 0);

    // A definite refusal with no remote write is the one row that may be sent again.
    gateway.answer(SubmissionReply::Accepted);
    let again = json!(
        submit(handle.clone(), request("rejected-task"))
            .await
            .unwrap()
    );
    assert_eq!(
        (again["submission"].clone(), again["resubmittable"].clone()),
        (json!({"state": "accepted"}), json!(false))
    );
    assert_eq!(emitted(), 1);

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
async fn submit_creates_defects_without_confirmation_before_the_conclusion() {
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

/// A submission that uploaded its file and then had its conclusion refused is a partial
/// success (T4): the file is sent once, the task is released with a summary that names what
/// reached the remote, and nothing is sent for the row again.
#[tokio::test]
async fn submit_releases_a_partial_success_once_and_never_resubmits_it() {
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
    let released = json!(submit(handle.clone(), request.clone()).await.unwrap());
    // The refusal is recorded as a release: the node was not concluded and the task ended.
    assert_eq!(
        released["submission"],
        json!({"state": "failed", "step": "conclusion",
               "detail": {"code": "delivery.released"}})
    );
    assert_eq!(
        released["created"],
        json!([{"kind": "upload", "field": "report"}])
    );
    // F4: once uploaded, the attachment shows the link the upload was answered with.
    assert_eq!(
        released["attachments"],
        json!([{"field": "report", "name": "report.html", "bytes": 19,
                "markdownUrl": LINK, "independent": false}])
    );
    assert_eq!(released["resubmittable"], false);
    assert_eq!(
        gateway.uploaded.lock().unwrap().as_deref(),
        Some(b"<html>report</html>".as_slice())
    );
    assert_eq!(gateway.calls(), ["upload", "send"]);
    // The conclusion named the file by the id of its upload.
    assert!(matches!(
        gateway.sent.lock().unwrap().as_ref(),
        Some(Delivery::Pass { fields, .. })
            if fields["report"] == FieldValue::Text(UPLOAD.to_string())
    ));
    // The one release carries what a person needs to check: the file, its id and its link.
    let summaries = gateway.released.lock().unwrap().clone();
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    let uploaded = UPLOAD.to_string();
    for expected in ["report.html", uploaded.as_str(), LINK] {
        assert!(
            summaries[0].contains(expected),
            "{} lacks {expected}",
            summaries[0]
        );
    }

    // Nothing is sent for the row again: neither a second upload nor a second conclusion.
    gateway.answer(SubmissionReply::Accepted);
    expect_error(
        submit(handle.clone(), request.clone()).await,
        "delivery.not_resubmittable",
    );
    assert_eq!(gateway.calls(), ["upload", "send"]);
    // A fresh projection still reads the link from the fact.
    let vm = json!(review(handle, request).await.unwrap());
    assert_eq!(vm["attachments"][0]["markdownUrl"], json!(LINK));
    assert_eq!(vm["resubmittable"], false);
}

/// T4: a submission whose answer was lost is settled against the remote before the row is
/// shown again. Whatever the remote says, the row is never submitted again.
#[tokio::test]
async fn submit_settles_a_lost_answer_against_the_remote() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    seed(
        &app,
        &target.scope.origin,
        &[
            Seed::new("landed-task", "none", None, 1),
            Seed::new("ended-task", "none", None, 2),
            Seed::new("unreadable-task", "none", None, 3),
            Seed::new("unconfirmed-task", "none", None, 4),
        ],
    );
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let request = |task: &str| for_task(&target, &registration, task, 1);
    gateway.answer(SubmissionReply::Unknown);
    let settled = |task: &str| {
        let handle = handle.clone();
        let request = request(task);
        async move {
            let vm = json!(submit(handle, request).await.unwrap());
            (vm["submission"].clone(), vm["resubmittable"].clone())
        }
    };

    // The conclusion had reached the remote after all: closed as accepted, nothing is sent.
    *gateway.node.lock().unwrap() = Some(Some(NodeState {
        state: "done".into(),
        round: Some(1),
        fields: Some(json!({})),
        ..Default::default()
    }));
    assert_eq!(
        settled("landed-task").await,
        (json!({"state": "accepted"}), json!(false))
    );
    assert_eq!(
        gateway.pauses.load(Ordering::SeqCst),
        0,
        "found on the first read"
    );
    *gateway.node.lock().unwrap() = Some(Some(NodeState {
        state: "running".into(),
        round: Some(1),
        ..Default::default()
    }));

    // The remote had already ended the task: recorded as ended, nothing is sent for it.
    *gateway.task_live.lock().unwrap() = Some(false);
    assert_eq!(
        settled("ended-task").await,
        (
            json!({"state": "unknown", "step": "conclusion",
                   "detail": {"code": "delivery.remote_ended"}}),
            json!(false),
        )
    );

    // Nothing could be read: the lost answer stays as it was and waits for a person.
    *gateway.task_live.lock().unwrap() = None;
    assert_eq!(
        settled("unreadable-task").await,
        (
            json!({"state": "unknown", "step": "conclusion",
                   "detail": {"code": "delivery.send_unknown"}}),
            json!(false),
        )
    );

    // The task is in flight and the node has not moved on, but the release is not confirmed.
    *gateway.task_live.lock().unwrap() = Some(true);
    gateway.release_reply.store(false, Ordering::SeqCst);
    assert_eq!(
        settled("unconfirmed-task").await,
        (
            json!({"state": "unknown", "step": "conclusion",
                   "detail": {"code": "delivery.send_unknown"}}),
            json!(false),
        )
    );
    assert_eq!(gateway.released.lock().unwrap().len(), 1);
    // Three reads of the node, with a pause before the second and the third.
    assert_eq!(gateway.pauses.load(Ordering::SeqCst), 2);
    assert!(
        gateway.calls().iter().all(|call| *call == "send"),
        "{:?}",
        gateway.calls()
    );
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
    macro_rules! submittable {
        () => {
            json!(review(handle.clone(), draft_request.clone()).await.unwrap())["resubmittable"]
                .clone()
        };
    }
    assert_eq!(submittable!(), true);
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
    assert_eq!(submittable!(), false);
    read_file(handle.clone(), at(1, "report")).await.unwrap();
    shared.lock().unwrap().drop_active_run("files-task");
    assert_eq!(submittable!(), true);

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

/// A file the manifest lists on its own, not through a field, is frozen under its own name
/// and projected as independent; a field's file keeps its field and is not.
#[tokio::test]
async fn review_marks_the_files_the_manifest_lists_on_its_own_as_independent() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let registration = registration_id(&app);
    let origin = target.scope.origin.clone();
    // A field can have the same key as its file; only notes.txt stands alone.
    let manifest: &[u8] = br#"{"conclusion":"pass","fields":{"report":{"file":"report"}},"files":[{"file":"notes.txt"}]}"#;
    seed(
        &app,
        &origin,
        &[Seed {
            output_schema: Some(FILE_SCHEMA),
            result: Some(manifest),
            ..Seed::new("listed-task", "none", None, 1)
        }],
    );
    freeze_files(
        &app,
        &origin,
        "listed-task",
        &[
            ("report", "report", b"<html>report</html>"),
            ("notes.txt", "notes.txt", b"plain notes"),
        ],
    );
    let vm = json!(
        review(handle, for_task(&target, &registration, "listed-task", 1))
            .await
            .unwrap()
    );
    assert_eq!(
        vm["attachments"],
        json!([
            {"field": "report", "name": "report", "bytes": 19,
             "markdownUrl": null, "independent": false},
            {"field": "notes.txt", "name": "notes.txt", "bytes": 11,
             "markdownUrl": null, "independent": true}
        ])
    );
}

#[tokio::test]
async fn acknowledgement_hides_only_unsettled_irreversible_rows() {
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
    check(handle.clone(), at("unknown-task", 1)).await.unwrap();
    assert_eq!(emitted(), 1);
    // Acknowledging twice has the same result. A clean refusal is still
    // replaceable and must not be hidden, even while offline.
    check(handle.clone(), at("unknown-task", 1)).await.unwrap();
    for task in ["idle-task", "failed-task"] {
        expect_error(
            check(handle.clone(), at(task, 1)).await,
            "delivery.conflict",
        );
    }
    expect_error(
        check(handle.clone(), at("unknown-task", 2)).await,
        "delivery.conflict",
    );
    expect_error(
        check(handle.clone(), at("unknown-task", 0)).await,
        "delivery.invalid_request",
    );
    let page = json!(
        list_pending(handle, pending("attention", target.generation))
            .await
            .unwrap()
    );
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["remoteTaskId"], "failed-task");
    assert_eq!(drafts(), before);
    assert!(
        serde_json::from_value::<LocalDeliveryRequest>(
            json!({"locator":at("unknown-task",1).locator,"revision":1,"note":"obsolete"})
        )
        .is_err()
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Intervention {
    Continue,
    Composer,
    Direct,
    Abandon,
    Cancel,
    Expired,
    Completed,
}

#[test]
fn managed_direct_resume_projects_active_over_previous_cancelled_turn() {
    use crate::view_models_conversation::{conversation_attempt_lifecycle_vm, conversation_run_vm};
    let Some(home) = isolated_home() else { return };
    let (desktop, project, _) = desktop(home);
    let app = desktop
        .state::<DesktopState>()
        .app()
        .unwrap()
        .with_remote_execution();
    let (created, prepared) = app.prepare_conversation_run(&command()).unwrap();
    let (task_id, _, _) = created.accept();
    assert_eq!(
        crate::view_models_conversation::conversation_run_mode(&app, &task_id),
        Some(ConversationRunMode::Direct)
    );
    let run = prepared.run();
    let (task, id) = (&run.task_id, &run.id);
    let (round, node, attempt) = (
        run.current_round.as_deref().unwrap(),
        run.current_node.as_deref().unwrap(),
        run.current_attempt.as_deref().unwrap(),
    );
    // The launch ACK precedes ACP admission. The prior turn is still cancelled.
    write_json(
        &app.paths.acp_snapshot_file(task, id, round, node, attempt),
        &json!({"availability":"restorable", "liveTurnActivity":"idle",
                "latestTurnStatus":"cancelled", "turnId":"previous", "revision":3}),
    )
    .unwrap();
    let lifecycle =
        conversation_attempt_lifecycle_vm(&app, task, id, round, node, attempt, None, None)
            .unwrap();
    let tree = conversation_run_vm(&app, &project, task, id, None).unwrap();
    let leaf = &tree.session_tree.rounds[0].nodes[0].attempts[0];
    for state in [&lifecycle, &leaf.lifecycle] {
        assert_eq!(state.acp.latest_turn_status, "cancelled");
        assert_eq!(state.runtime_display.code, "running");
        assert!(state.runtime.active && state.composer.can_stop);
        assert_eq!(state.composer.submit_target, "queue-prompt");
        assert!(state.continue_kind.is_none());
    }
}

async fn paused_worker(action: Intervention) {
    use crate::{
        multica::{
            bridge,
            task::{
                Binding,
                interventions::{abandon_remote_task, continue_remote_task, needs_attention, poll},
            },
        },
        view_models_conversation::ConversationRunLocatorVm,
    };
    use gold_band::{
        app::multica_task::LaunchMode,
        config::RemoteRetryOwner,
        domain::{PauseReason, RunStatus},
    };
    let Some(home) = isolated_home() else { return };
    let (base, server) = super::gateway_http::mock_http(if action == Intervention::Cancel {
        vec![
            (200, r#"{"status":"cancelled"}"#.into()),
            (200, "{}".into()),
        ]
    } else if action == Intervention::Completed {
        vec![(200, r#"{"status":"completed"}"#.into())]
    } else {
        vec![]
    });
    let adapter = offline_adapter(&home);
    let (app, project, target) = configured_desktop(home, adapter, base);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let gateway = FakeGateway::new(&target);
    gateway.install(&app);
    let local = app
        .state::<DesktopState>()
        .app()
        .unwrap()
        .with_remote_execution();
    let (_task, prepared) = local.prepare_conversation_run(&command()).unwrap();
    let initial = prepared.run();
    if action == Intervention::Composer {
        write_json(
            &local
                .paths
                .task_dir(&initial.task_id)
                .join("authoring/conversation.json"),
            &json!({"runMode":"workflow"}),
        )
        .unwrap();
    }
    let run = local
        .run_pause(
            &initial.task_id,
            &initial.id,
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: target.scope.origin.clone(),
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: "agent".into(),
            issue_id: Some("issue".into()),
            project_id: project.clone(),
            task_uuid: run.task_uuid.clone().unwrap(),
            run_uuid: run.uuid.clone().unwrap(),
        },
        remote_task_id: REMOTE.into(),
        flow_run_id: "flow".into(),
        flow_node_id: "dev".into(),
        flow_round: 1,
    };
    assert!(
        gateway
            .registered
            .set((
                project.clone(),
                task.owner.task_uuid.clone(),
                task.owner.run_uuid.clone(),
                target.clone()
            ))
            .is_ok()
    );
    let locator = || ConversationRunLocatorVm {
        project_id: project.clone(),
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        run_id: run.id.clone(),
    };
    let binding = Arc::new(Binding {
        target: target.clone(),
        registration: shared.lock().unwrap().runtime_ids["ws"].clone(),
        control: Default::default(),
        run: OnceLock::new(),
        auto_target: None,
    });
    assert!(binding.control.task.set(task.clone()).is_ok());
    let active = ActiveRemoteRun {
        transcript_delivery: Default::default(),
        workspace_id: "ws".into(),
        local_project_id: project.clone(),
        local_task_id: run.task_id.clone(),
        local_run_id: run.id.clone(),
        issue_id: task.owner.issue_id.clone(),
        title: None,
        started_at: run.started_at.clone(),
        issue_kind: None,
    };
    assert!(
        shared
            .lock()
            .unwrap()
            .register_delivery(REMOTE, active, &binding)
    );
    let worker = Arc::new(DesktopGateway {
        app: handle.clone(),
        shared: shared.clone(),
        binding: binding.clone(),
        gateway: gateway.clone(),
        delivery: Default::default(),
        claim_read: Default::default(),
    });
    let current = worker.clone();
    let pinned = target.clone();
    use tauri::Listener;
    let (signal, mut ready) = tokio::sync::mpsc::channel(1);
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = signal.try_send(());
    });
    let wait_run = run.clone();
    let (ended, done) = tokio::sync::oneshot::channel();
    let waiting = std::thread::spawn(move || {
        let resumed = current.wait_for_resume(
            &pinned,
            &task,
            &wait_run,
            if action == Intervention::Expired {
                LaunchMode::Automatic
            } else {
                LaunchMode::Manual
            },
        );
        use gold_band::app::multica_task::ResumeRequest;
        match resumed {
            Some(ResumeRequest::WithInput {
                offer,
                input,
                started,
            }) => {
                assert_eq!(
                    offer.source_identity.run_uuid,
                    wait_run.uuid.clone().unwrap()
                );
                assert_eq!(input.prompt_id.as_deref(), Some("resume-1"));
                assert_eq!(input.input.unwrap().display_text, "继续，补充测试");
                if action == Intervention::Composer {
                    assert_eq!(input.attachment_paths, ["resume.txt"]);
                    assert_eq!(input.model_override.as_deref(), Some("model"));
                    assert_eq!(input.permission_mode_override.as_deref(), Some("mode"));
                }
                let mut ack = wait_run;
                ack.status = RunStatus::Running;
                ack.pause_reason = None;
                ack.execution.revision += 1;
                ack.execution.phase = gold_band::runtime::RuntimeExecutionPhase::RunningNode;
                started.send(Ok(ack)).unwrap();
            }
            Some(ResumeRequest::Continue) => assert!(action == Intervention::Continue),
            None => {
                let _ = ended.send(());
                return false;
            }
        }
        true
    });
    tokio::time::timeout(WAIT, ready.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(needs_attention(&handle, REMOTE));
    let state = json!(
        get_local_delivery_state(handle.clone(), locator())
            .await
            .unwrap()
            .unwrap()
    );
    assert_eq!(state["paused"], true);
    assert_eq!(state["canContinue"], true);
    assert_eq!(state["canAbandon"], true);
    assert!(state["delivery"].is_null());
    let other = || ConversationRunLocatorVm {
        task_uuid: Some("wrong".into()),
        ..locator()
    };
    assert!(continue_remote_task(handle.clone(), other()).await.is_err());
    assert!(abandon_remote_task(handle.clone(), other()).await.is_err());
    assert!(needs_attention(&handle, REMOTE));
    match action {
        Intervention::Composer => {
            use gold_band::app::{
                intervention::InterventionLocator, runtime_resume::RuntimeResumeInput,
            };
            let offer = local
                .inspect_runtime_resume(InterventionLocator {
                    project_id: project.clone(),
                    task_id: run.task_id.clone(),
                    run_id: run.id.clone(),
                    round_id: run.current_round.clone().unwrap(),
                    node_id: run.current_node.clone().unwrap(),
                    attempt_id: run.current_attempt.clone().unwrap(),
                    outer_node_id: None,
                    outer_attempt_id: None,
                })
                .unwrap()
                .offer;
            let input = RuntimeResumeInput {
                prompt_id: Some("resume-1".into()),
                input: Some("继续，补充测试".to_string().into()),
                attachment_paths: vec!["resume.txt".into()],
                model_override: Some("model".into()),
                permission_mode_override: Some("mode".into()),
            };
            let execute = |offer, input| {
                crate::multica::commands::resume::execute(
                    &handle,
                    app.state::<DesktopState>().app().unwrap(),
                    offer,
                    input,
                )
            };
            let mut stale = offer.clone();
            stale.boundary = gold_band::app::runtime_resume::RuntimeResumeBoundary::RunExecution {
                revision: run.execution.revision + 1,
            };
            assert!(execute(stale, RuntimeResumeInput::default()).await.is_err());
            let mut child = offer.clone();
            child.locator.outer_node_id = Some("outer".into());
            child.locator.outer_attempt_id = Some("attempt-001".into());
            assert!(execute(child, RuntimeResumeInput::default()).await.is_err());
            *gateway.task_live.lock().unwrap() = None;
            assert!(
                execute(offer.clone(), RuntimeResumeInput::default())
                    .await
                    .is_err()
            );
            *gateway.task_live.lock().unwrap() = Some(true);
            assert!(needs_attention(&handle, REMOTE));
            let (result, started) = tokio::time::timeout(WAIT, execute(offer.clone(), input))
                .await
                .unwrap()
                .expect("the original waiting worker should accept the composer input");
            assert_eq!(started.uuid, run.uuid);
            assert_eq!(result.revision, run.execution.revision + 1);
            assert!(execute(offer, RuntimeResumeInput::default()).await.is_err());
            assert!(
                continue_remote_task(handle.clone(), locator())
                    .await
                    .is_err()
            );
            assert!(gateway.calls().is_empty());
        }
        Intervention::Direct => {
            let cursor = run.current_execution_locator().unwrap();
            let attempt = crate::commands::AttemptLocator::new(
                run.task_id.clone(),
                run.id.clone(),
                cursor.round_id,
                cursor.node_id,
                cursor.attempt_id,
                None,
                None,
            );
            let submit = |attempt| {
                crate::commands::resume_managed_prompt(
                    &handle,
                    app.state::<DesktopState>().app().unwrap(),
                    run.clone(),
                    attempt,
                    "继续，补充测试".to_string().into(),
                    Some("resume-1".into()),
                    None,
                )
            };
            let historical = crate::commands::AttemptLocator::new(
                run.task_id.clone(),
                run.id.clone(),
                run.current_round.clone().unwrap(),
                run.current_node.clone().unwrap(),
                "different-attempt".into(),
                None,
                None,
            );
            assert!(submit(historical).await.is_err());
            assert!(needs_attention(&handle, REMOTE));
            let result = tokio::time::timeout(WAIT, submit(attempt))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.kind, "runtime-continue-started");
            assert_eq!(result.turn_id.as_deref(), Some("resume-1"));
            assert!(gateway.calls().is_empty());
        }
        Intervention::Continue => {
            *gateway.task_live.lock().unwrap() = None;
            assert!(
                continue_remote_task(handle.clone(), locator())
                    .await
                    .is_err()
            );
            assert!(needs_attention(&handle, REMOTE));
            *gateway.task_live.lock().unwrap() = Some(true);
            continue_remote_task(handle.clone(), locator())
                .await
                .unwrap();
            assert!(
                continue_remote_task(handle.clone(), locator())
                    .await
                    .is_err()
            );
        }
        Intervention::Abandon => {
            abandon_remote_task(handle.clone(), locator())
                .await
                .unwrap();
            assert!(
                abandon_remote_task(handle.clone(), locator())
                    .await
                    .is_err()
            );
            assert_eq!(gateway.calls(), ["abandon"]);
        }
        Intervention::Expired => {
            gateway.forget_claim(&target);
            // No heartbeat or user signal: a confirmed credential loss must
            // release the worker even while its runtime registration survives.
            tokio::time::timeout(WAIT, done).await.unwrap().unwrap();
            assert!(gateway.calls().is_empty());
        }
        Intervention::Completed => {
            use gold_band::{
                app::multica_task::close_unfinished,
                multica_delivery::local::{DeliveryStore, Settlement},
            };
            let task = binding.control.task.get().unwrap();
            seed(
                &app,
                &target.scope.origin,
                &[Seed::new(REMOTE, "unknown", Some(LOST), 1)],
            );
            database(&app).execute("UPDATE deliveries SET task=?1, source=CAST(json_set(CAST(source AS TEXT),'$.locator.projectId',?2,'$.locator.taskUuid',?3,'$.runUuid',?4,'$.locator.taskId',?5,'$.locator.runId',?6) AS BLOB)",rusqlite::params![serde_json::to_vec(task).unwrap(), project, task.owner.task_uuid,task.owner.run_uuid,run.task_id,run.id]).unwrap();
            let client =
                bridge::multica_client(&bridge::desktop_context(&handle).unwrap()).unwrap();
            poll(handle.clone(), client, target.generation).await;
            assert!(!worker.may_report(&target));
            assert!(!gateway.holds_claim(&target));
            *gateway.task_live.lock().unwrap() = Some(false);
            *gateway.node.lock().unwrap() = Some(Some(NodeState {
                state: "done".into(),
                round: Some(1),
                fields: Some(json!({})),
                ..Default::default()
            }));
            let store = DeliveryStore::open(&local.paths).unwrap();
            let reader: Arc<dyn Gateway> = worker.clone();
            let closed = close_unfinished(&store, &reader, &target, task, 1, true).unwrap();
            assert!(matches!(closed, Some((_, Settlement::AcceptedLate))));
            assert!(!worker.may_report(&target));
            assert!(gateway.calls().is_empty());
            assert!(gateway.released.lock().unwrap().is_empty());
        }
        Intervention::Cancel => {
            let client =
                bridge::multica_client(&bridge::desktop_context(&handle).unwrap()).unwrap();
            poll(handle.clone(), client.clone(), target.generation + 1).await;
            assert!(needs_attention(&handle, REMOTE));
            poll(handle.clone(), client.clone(), target.generation).await;
            poll(handle.clone(), client, target.generation).await;
            assert!(gateway.calls().is_empty());
        }
    }
    let continued = matches!(
        action,
        Intervention::Continue | Intervention::Composer | Intervention::Direct
    );
    assert_eq!(waiting.join().unwrap(), continued);
    assert_eq!(worker.may_report(&target), continued);
    assert!(!needs_attention(&handle, REMOTE));
    let requests = server.join().unwrap();
    if action == Intervention::Cancel {
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("GET /api/daemon/tasks/remote-task/status "));
        assert!(requests[1].starts_with("POST /api/daemon/tasks/remote-task/cancel-ack "));
        assert!(!gateway.holds_claim(&target));
    }
}

#[tokio::test]
async fn composer_resumes_the_original_registered_worker() {
    paused_worker(Intervention::Composer).await;
}

#[tokio::test]
async fn direct_composer_resumes_the_original_registered_worker_with_turn_id() {
    paused_worker(Intervention::Direct).await;
}

#[tokio::test]
async fn continue_only_wakes_the_authorized_waiting_worker_once() {
    paused_worker(Intervention::Continue).await;
}
#[tokio::test]
async fn abandonment_wakes_waiter_and_reports_agent_blocked_once() {
    paused_worker(Intervention::Abandon).await;
}
#[tokio::test]
async fn heartbeat_cancellation_revokes_and_acknowledges_without_failing() {
    paused_worker(Intervention::Cancel).await;
}

#[tokio::test]
async fn paused_worker_exits_on_claim_expiry_without_registration_change() {
    paused_worker(Intervention::Expired).await;
}

#[tokio::test]
async fn completed_poll_does_not_block_late_acceptance_or_restore_writes() {
    paused_worker(Intervention::Completed).await;
}
