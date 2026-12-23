//! Local delivery action tests: bounded ticket-table semantics, command gating
//! without an ACP fixture, and the fixture-backed review/confirm/submit flow.

use super::*;
use crate::commands::CommandResult;
use crate::multica::task::{
    board::RemoteQueueLocator,
    delivery_actions::{
        DeliveryTicketOwner, DeliveryTicketRequest, DeliveryTicketStore,
        RecordLocalManualCheckRequest, ReviewLocalDeliveryDefectsRequest,
        ReviewLocalDeliveryEditRequest, ReviewLocalDeliveryRevisionRequest,
        ReviewLocalDeliverySupplementRequest, RevisionChangesInput, RevisionNoteInput,
        RevisionProposalEditInput, SaveLocalDeliveryEditRequest, SaveLocalDeliveryRevisionRequest,
        SaveLocalDeliverySupplementRequest, SubmitLocalDeliveryRequest, SupplementDefectInput,
        SupplementDeliveryInput, TICKET_CAPACITY, TicketTable, confirm_local_delivery_defects,
        record_local_manual_check, review_local_delivery_defects, review_local_delivery_edit,
        review_local_delivery_revision, review_local_delivery_supplement,
        revoke_local_delivery_defects, save_local_delivery_edit, save_local_delivery_revision,
        save_local_delivery_supplement, submit_local_delivery,
    },
    execute::{StartRemoteTaskRequest, start_remote_queued_task},
};
use crate::state::DesktopState;
use gold_band::{
    acp::client,
    config::{RemoteRetryOwner, RemoteTranscriptOrigin},
    multica_delivery::local::{
        CreateDefectReply, CreateDefectRequest, DefectConfirmation, DeliverySource, DeliveryTask,
        DeliveryStore, PendingCategory, ResourceBinding, UploadReply, UploadRequest,
        VerificationError, VerificationEvidence, VerificationRequest,
    },
    storage::{StoragePathConfig, active_storage_path_config, configure_storage_paths},
};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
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

#[track_caller]
fn expect_error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured failure");
    assert_eq!(error.code, code);
}

fn locator(target: &Target, registration_id: &str) -> RemoteQueueLocator {
    RemoteQueueLocator {
        workspace_id: target.scope.workspace_id.clone(),
        binding_generation: target.generation,
        runtime_id: target.scope.runtime_id.clone(),
        registration_id: registration_id.into(),
        remote_task_id: REMOTE.into(),
    }
}

fn review_request(
    target: &Target,
    registration_id: &str,
    revision: u64,
) -> ReviewLocalDeliveryDefectsRequest {
    ReviewLocalDeliveryDefectsRequest {
        locator: locator(target, registration_id),
        revision,
    }
}

fn submit_request(
    target: &Target,
    registration_id: &str,
    revision: u64,
    edit_generation: u64,
    confirmation_handle: Option<String>,
) -> SubmitLocalDeliveryRequest {
    SubmitLocalDeliveryRequest {
        locator: locator(target, registration_id),
        revision,
        edit_generation,
        confirmation_handle,
    }
}

fn supplement_review_request(
    target: &Target,
    registration_id: &str,
    revision: u64,
) -> ReviewLocalDeliverySupplementRequest {
    ReviewLocalDeliverySupplementRequest {
        locator: locator(target, registration_id),
        revision,
    }
}

fn supplement_input(conclusion: &str) -> SupplementDeliveryInput {
    SupplementDeliveryInput {
        conclusion: conclusion.into(),
        fields: Default::default(),
        note: None,
        reason: None,
        defects: Vec::new(),
        bug_ids: Vec::new(),
        category: None,
        block_issue_id: None,
    }
}

fn supplement_save_request(
    target: &Target,
    registration_id: &str,
    handle: &str,
    delivery: SupplementDeliveryInput,
) -> SaveLocalDeliverySupplementRequest {
    SaveLocalDeliverySupplementRequest {
        locator: locator(target, registration_id),
        handle: handle.into(),
        delivery,
    }
}

fn revision_review_request(
    target: &Target,
    registration_id: &str,
    revision: u64,
    operation_id: &str,
) -> ReviewLocalDeliveryRevisionRequest {
    ReviewLocalDeliveryRevisionRequest {
        locator: locator(target, registration_id),
        revision,
        operation_id: operation_id.into(),
    }
}

fn revision_changes() -> RevisionChangesInput {
    RevisionChangesInput {
        conclusion: None,
        block_category: None,
        block_issue_id: None,
        fields: Default::default(),
        reason: None,
        note: None,
        bug_ids: None,
        proposals: Vec::new(),
        append_proposals: Vec::new(),
    }
}

fn revision_defect(title: &str, severity: &str, found_stage: &str) -> SupplementDefectInput {
    SupplementDefectInput {
        title: title.into(),
        severity: severity.into(),
        found_stage: found_stage.into(),
    }
}

fn revision_save_request(
    target: &Target,
    registration_id: &str,
    handle: &str,
    changes: RevisionChangesInput,
) -> SaveLocalDeliveryRevisionRequest {
    SaveLocalDeliveryRevisionRequest {
        locator: locator(target, registration_id),
        handle: handle.into(),
        changes,
    }
}

fn edit_review_request(
    target: &Target,
    registration_id: &str,
    revision: u64,
    edit_generation: u64,
) -> ReviewLocalDeliveryEditRequest {
    ReviewLocalDeliveryEditRequest {
        locator: locator(target, registration_id),
        revision,
        edit_generation,
    }
}

fn edit_save_request(
    target: &Target,
    registration_id: &str,
    revision: u64,
    edit_generation: u64,
    changes: RevisionChangesInput,
) -> SaveLocalDeliveryEditRequest {
    SaveLocalDeliveryEditRequest {
        locator: locator(target, registration_id),
        revision,
        edit_generation,
        changes,
    }
}

fn manual_check_request(
    target: &Target,
    registration_id: &str,
    operation_id: &str,
    revision: u64,
    note: &str,
) -> RecordLocalManualCheckRequest {
    RecordLocalManualCheckRequest {
        locator: locator(target, registration_id),
        operation_id: operation_id.into(),
        revision,
        note: note.into(),
    }
}

fn canonical_delivery_db(paths: &gold_band::storage::GoldBandPaths) -> std::path::PathBuf {
    let root = std::fs::canonicalize(
        paths
            .user_gold_band_dir()
            .as_std_path()
            .join("multica-delivery"),
    )
    .unwrap();
    let db = root.join("delivery.db");
    match db.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => db,
    }
}

fn invalid_revision_changes() -> Vec<(&'static str, RevisionChangesInput)> {
    let valid_uuid = "cccccccc-cccc-4ccc-8ccc-cccccccccccc".to_owned();
    let nil_uuid = "00000000-0000-0000-0000-000000000000".to_owned();
    let mut invalid_changes = Vec::new();

    let mut changes = revision_changes();
    changes.conclusion = Some("blocked".into());
    invalid_changes.push(("blocked without category", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("blocked".into());
    changes.block_category = Some("issue".into());
    invalid_changes.push(("issue without blockIssueId", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("blocked".into());
    changes.block_category = Some("issue".into());
    changes.block_issue_id = Some("not-a-uuid".into());
    invalid_changes.push(("issue with malformed id", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("blocked".into());
    changes.block_category = Some("issue".into());
    changes.block_issue_id = Some(nil_uuid.clone());
    invalid_changes.push(("issue with nil id", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("blocked".into());
    changes.block_category = Some("upstream".into());
    changes.block_issue_id = Some(valid_uuid.clone());
    invalid_changes.push(("upstream with blockIssueId", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("blocked".into());
    changes.block_category = Some("unknown".into());
    invalid_changes.push(("unknown block category", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("pass".into());
    changes.block_category = Some("upstream".into());
    invalid_changes.push(("pass with block category", changes));

    let mut changes = revision_changes();
    changes.conclusion = Some("maybe".into());
    invalid_changes.push(("unknown conclusion", changes));

    let mut changes = revision_changes();
    changes.block_category = Some("upstream".into());
    invalid_changes.push(("block category without conclusion", changes));

    let mut changes = revision_changes();
    changes.note = Some(RevisionNoteInput {
        action: "set".into(),
        value: None,
    });
    invalid_changes.push(("note set without value", changes));

    let mut changes = revision_changes();
    changes.note = Some(RevisionNoteInput {
        action: "replace".into(),
        value: Some("x".into()),
    });
    invalid_changes.push(("unknown note action", changes));

    let mut changes = revision_changes();
    changes.note = Some(RevisionNoteInput {
        action: "clear".into(),
        value: Some("x".into()),
    });
    invalid_changes.push(("clear note with value", changes));

    let mut changes = revision_changes();
    changes
        .fields
        .insert("summary".into(), Some(json!(true)));
    invalid_changes.push(("unsupported field value", changes));

    let mut changes = revision_changes();
    changes.bug_ids = Some(vec!["not-a-uuid".into()]);
    invalid_changes.push(("malformed bugIds", changes));

    let mut changes = revision_changes();
    changes.bug_ids = Some(vec![nil_uuid]);
    invalid_changes.push(("nil bugIds", changes));

    let mut changes = revision_changes();
    changes.bug_ids = Some(vec![valid_uuid.clone(), valid_uuid.replace('-', "")]);
    invalid_changes.push(("duplicate bugIds", changes));

    let mut changes = revision_changes();
    changes.proposals = vec![
        RevisionProposalEditInput {
            ordinal: 0,
            defect: Some(revision_defect("first", "major", "test")),
        },
        RevisionProposalEditInput {
            ordinal: 0,
            defect: None,
        },
    ];
    invalid_changes.push(("duplicate proposal ordinal", changes));

    let mut changes = revision_changes();
    changes.proposals = vec![RevisionProposalEditInput {
        ordinal: 0,
        defect: Some(revision_defect("bad severity", "urgent", "test")),
    }];
    invalid_changes.push(("invalid severity", changes));

    let mut changes = revision_changes();
    changes.proposals = vec![RevisionProposalEditInput {
        ordinal: 0,
        defect: Some(revision_defect("bad stage", "major", "staging")),
    }];
    invalid_changes.push(("invalid foundStage", changes));

    let mut changes = revision_changes();
    changes.append_proposals = vec![revision_defect("bad append", "major", "staging")];
    invalid_changes.push(("invalid append foundStage", changes));

    invalid_changes
}

fn edit_changes(bug_id: Uuid) -> RevisionChangesInput {
    let mut changes = revision_changes();
    changes.reason = Some("edited reason".into());
    changes.note = Some(RevisionNoteInput {
        action: "set".into(),
        value: Some("edited note".into()),
    });
    changes
        .fields
        .insert("summary".into(), Some(json!("edited summary")));
    changes.bug_ids = Some(vec![bug_id.to_string()]);
    changes.proposals.push(RevisionProposalEditInput {
        ordinal: 0,
        defect: Some(revision_defect("Edited defect", "critical", "regression")),
    });
    changes
        .append_proposals
        .push(revision_defect("Added defect", "minor", "dev"));
    changes
}

fn owner(remote_task_id: &str, revision: u64) -> DeliveryTicketOwner {
    DeliveryTicketOwner {
        workspace_id: "ws".into(),
        binding_generation: 1,
        runtime_id: "runtime".into(),
        registration_id: "registration".into(),
        remote_task_id: remote_task_id.into(),
        revision,
        edit_generation: 0,
    }
}

#[test]
fn ticket_table_prunes_expires_evicts_earliest_and_enforces_owner_replace() {
    let ttl = Duration::from_secs(60);
    let now = Instant::now();

    let mut table = TicketTable::new(TICKET_CAPACITY, ttl);
    assert_eq!(TICKET_CAPACITY, 256);
    table.insert("a".into(), 1u64, owner(REMOTE, 1), now);
    assert_eq!(table.len(), 1);
    assert_eq!(
        table
            .get("a", now + Duration::from_secs(59))
            .map(|entry| entry.ticket),
        Some(1)
    );
    // Entries expire exactly at insertion + TTL and are pruned on read.
    assert!(table.get("a", now + ttl).is_none());
    assert_eq!(table.len(), 0);

    // Capacity eviction drops the earliest-expiring entry.
    let mut table = TicketTable::new(2, ttl);
    table.insert("a".into(), 1u64, owner("task-a", 1), now);
    table.insert("b".into(), 2u64, owner("task-b", 1), now + Duration::from_secs(10));
    table.insert("c".into(), 3u64, owner("task-c", 1), now + Duration::from_secs(5));
    assert_eq!(table.len(), 2);
    assert!(table.get("a", now + Duration::from_secs(6)).is_none());
    assert_eq!(
        table
            .get("b", now + Duration::from_secs(6))
            .map(|entry| entry.ticket),
        Some(2)
    );
    assert_eq!(
        table
            .get("c", now + Duration::from_secs(6))
            .map(|entry| entry.ticket),
        Some(3)
    );

    // Replace is bound to the exact owner; missing entries are refused.
    let wrong_owner = owner("other-task", 1);
    assert!(!table.replace("b", 20, wrong_owner, now + Duration::from_secs(7)));
    assert_eq!(
        table
            .get("b", now + Duration::from_secs(7))
            .map(|entry| entry.ticket),
        Some(2)
    );
    assert!(table.replace("b", 22, owner("task-b", 1), now + Duration::from_secs(7)));
    assert_eq!(
        table
            .get("b", now + Duration::from_secs(7))
            .map(|entry| entry.ticket),
        Some(22)
    );
    assert!(!table.replace("missing", 9, owner("task-b", 1), now + Duration::from_secs(7)));

    assert!(table.remove("b", now + Duration::from_secs(7)).is_some());
    assert!(table.remove("b", now + Duration::from_secs(7)).is_none());

    // Bound is enforced regardless of insertion count.
    for index in 0..1_000u64 {
        table.insert(
            format!("h{index}"),
            index,
            owner("bulk", index),
            now + Duration::from_secs(index),
        );
        assert!(table.len() <= 2);
    }

    // Production capacity: the 257th distinct handle evicts the earliest expiry.
    let long_ttl = Duration::from_secs(1_000);
    let mut bounded = TicketTable::new(TICKET_CAPACITY, long_ttl);
    for index in 0..TICKET_CAPACITY as u64 {
        bounded.insert(
            format!("h{index}"),
            index,
            owner("capacity", index),
            now + Duration::from_secs(index),
        );
    }
    assert_eq!(bounded.len(), TICKET_CAPACITY);
    bounded.insert(
        "extra".into(),
        u64::MAX,
        owner("capacity", u64::MAX),
        now + Duration::from_secs(TICKET_CAPACITY as u64),
    );
    assert_eq!(bounded.len(), TICKET_CAPACITY);
    assert!(bounded
        .get("h0", now + Duration::from_secs(TICKET_CAPACITY as u64))
        .is_none());
    assert!(bounded
        .get("extra", now + Duration::from_secs(TICKET_CAPACITY as u64))
        .is_some());

    let mut disabled = TicketTable::new(0, ttl);
    disabled.insert("a".into(), 1u64, owner(REMOTE, 1), now);
    assert_eq!(disabled.len(), 0);
    let _ = DeliveryTicketStore::default();
}

struct GatingGateway {
    target: Target,
    ready: AtomicBool,
    live: AtomicBool,
    calls: Mutex<Vec<&'static str>>,
}

impl GatingGateway {
    fn new(target: &Target) -> Arc<Self> {
        Arc::new(Self {
            target: target.clone(),
            ready: AtomicBool::new(true),
            live: AtomicBool::new(true),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }

    fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::SeqCst);
    }
}

impl Gateway for GatingGateway {
    fn ready(&self, target: &Target) -> bool {
        self.calls.lock().unwrap().push("ready");
        target == &self.target && self.ready.load(Ordering::SeqCst)
    }

    fn claim_queued(&self, _: &Target) -> Option<Claim> {
        None
    }

    fn register(&self, _: &Target, _: &DeliveryTask, _: &gold_band::runtime::RunState) -> bool {
        false
    }

    fn start(&self, _: &Target, _: &DeliveryTask) -> bool {
        false
    }

    fn live(&self, target: &Target, _: &DeliveryTask, _: Option<&[u8]>) -> bool {
        self.calls.lock().unwrap().push("live");
        target == &self.target && self.live.load(Ordering::SeqCst)
    }

    fn send(&self, _: &Target, _: SubmissionRequest<'_>) -> SubmissionReply {
        self.calls.lock().unwrap().push("send");
        SubmissionReply::Unknown
    }
}

#[tokio::test]
async fn local_delivery_commands_require_gateway_ticket_store_and_valid_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _project, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let valid_handle = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned();

    // Without an installed trusted Gateway every command stays unavailable.
    expect_error(
        review_local_delivery_defects(handle.clone(), review_request(&target, &registration_id, 2))
            .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        confirm_local_delivery_defects(
            handle.clone(),
            DeliveryTicketRequest {
                handle: valid_handle.clone(),
            },
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        revoke_local_delivery_defects(
            handle.clone(),
            DeliveryTicketRequest {
                handle: valid_handle.clone(),
            },
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        submit_local_delivery(
            handle.clone(),
            submit_request(&target, &registration_id, 2, 0, None),
        )
        .await,
        "multica.node-delivery-unavailable",
    );

    let gateway = GatingGateway::new(&target);
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    // Missing managed ticket store is unavailable for all three commands.
    expect_error(
        review_local_delivery_defects(handle.clone(), review_request(&target, &registration_id, 2))
            .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        confirm_local_delivery_defects(
            handle.clone(),
            DeliveryTicketRequest {
                handle: valid_handle.clone(),
            },
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        revoke_local_delivery_defects(
            handle.clone(),
            DeliveryTicketRequest {
                handle: valid_handle.clone(),
            },
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        submit_local_delivery(
            handle.clone(),
            submit_request(&target, &registration_id, 2, 0, None),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    app.manage(DeliveryTicketStore::default());

    let mut stale_generation = review_request(&target, &registration_id, 2);
    stale_generation.locator.binding_generation += 1;
    expect_error(
        review_local_delivery_defects(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );

    let mut retired_registration = review_request(&target, &registration_id, 2);
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        review_local_delivery_defects(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );

    let mut wrong_runtime = review_request(&target, &registration_id, 2);
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        review_local_delivery_defects(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    // Request validation runs before readiness or any store access.
    let simple = valid_handle.replace('-', "");
    let uppercase = valid_handle.to_uppercase();
    expect_error(
        review_local_delivery_defects(handle.clone(), review_request(&target, &registration_id, 0))
            .await,
        "delivery.invalid_request",
    );
    for remote_task_id in ["", "   "] {
        let mut request = review_request(&target, &registration_id, 2);
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            review_local_delivery_defects(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }
    for raw in [
        String::new(),
        "not-a-uuid".to_owned(),
        simple.clone(),
        uppercase.clone(),
        "00000000-0000-0000-0000-000000000000".to_owned(),
    ] {
        expect_error(
            confirm_local_delivery_defects(
                handle.clone(),
                DeliveryTicketRequest {
                    handle: raw.clone(),
                },
            )
            .await,
            "delivery.invalid_request",
        );
        expect_error(
            revoke_local_delivery_defects(handle.clone(), DeliveryTicketRequest { handle: raw.clone() })
                .await,
            "delivery.invalid_request",
        );
        expect_error(
            submit_local_delivery(
                handle.clone(),
                submit_request(&target, &registration_id, 2, 0, Some(raw)),
            )
            .await,
            "delivery.invalid_request",
        );
    }
    expect_error(
        submit_local_delivery(
            handle.clone(),
            submit_request(&target, &registration_id, 0, 0, None),
        )
        .await,
        "delivery.invalid_request",
    );
    for remote_task_id in ["", "   "] {
        let mut request = submit_request(&target, &registration_id, 2, 0, None);
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            submit_local_delivery(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }
    assert!(gateway.calls.lock().unwrap().is_empty());

    // Unknown but canonical handles fail closed as a conflict.
    for _ in 0..2 {
        expect_error(
            confirm_local_delivery_defects(
                handle.clone(),
                DeliveryTicketRequest {
                    handle: valid_handle.clone(),
                },
            )
            .await,
            "delivery.conflict",
        );
        expect_error(
            revoke_local_delivery_defects(
                handle.clone(),
                DeliveryTicketRequest {
                    handle: valid_handle.clone(),
                },
            )
            .await,
            "delivery.conflict",
        );
    }
    assert!(gateway.calls.lock().unwrap().is_empty());

    // Local readiness gates review and submit before store work.
    gateway.set_ready(false);
    expect_error(
        review_local_delivery_defects(handle.clone(), review_request(&target, &registration_id, 2))
            .await,
        "multica.runtime-offline",
    );
    expect_error(
        submit_local_delivery(
            handle.clone(),
            submit_request(&target, &registration_id, 2, 0, None),
        )
        .await,
        "multica.runtime-offline",
    );
    assert_eq!(*gateway.calls.lock().unwrap(), ["ready", "ready"]);
    gateway.set_ready(true);
    gateway.calls.lock().unwrap().clear();

    // Registration replacement without the negotiated capability is unavailable.
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        review_local_delivery_defects(
            handle.clone(),
            review_request(&target, &no_capability, 2),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        submit_local_delivery(
            handle.clone(),
            submit_request(&target, &no_capability, 2, 0, None),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    assert!(gateway.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn record_local_manual_check_requires_gateway_registration_and_valid_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, project, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let operation_id = "11111111-1111-4111-8111-111111111111".to_owned();
    let request = || manual_check_request(&target, &registration_id, &operation_id, 2, "handled");

    // Without an installed trusted Gateway the command stays unavailable.
    expect_error(
        record_local_manual_check(handle.clone(), request()).await,
        "multica.node-delivery-unavailable",
    );

    let gateway = GatingGateway::new(&target);
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    let mut stale_generation = request();
    stale_generation.locator.binding_generation += 1;
    expect_error(
        record_local_manual_check(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );

    let mut retired_registration = request();
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        record_local_manual_check(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );

    let mut wrong_runtime = request();
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        record_local_manual_check(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    // Request validation runs before readiness or any store access.
    for remote_task_id in ["", "   "] {
        let mut request = request();
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            record_local_manual_check(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }
    expect_error(
        record_local_manual_check(
            handle.clone(),
            manual_check_request(&target, &registration_id, &operation_id, 0, "handled"),
        )
        .await,
        "delivery.invalid_request",
    );
    for raw in [
        String::new(),
        "not-a-uuid".to_owned(),
        operation_id.replace('-', ""),
        "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA".to_owned(),
        "00000000-0000-0000-0000-000000000000".to_owned(),
    ] {
        let error = record_local_manual_check(
            handle.clone(),
            manual_check_request(&target, &registration_id, &raw, 2, "handled"),
        )
        .await
        .err()
        .expect("expected structured failure");
        assert_eq!(error.code, "delivery.invalid_request", "raw={raw:?}");
    }
    let long_note = "a".repeat(4097);
    let long_utf8_note = "中".repeat(1366);
    for note in ["", "  \t\n", long_note.as_str(), long_utf8_note.as_str()] {
        expect_error(
            record_local_manual_check(
                handle.clone(),
                manual_check_request(&target, &registration_id, &operation_id, 2, note),
            )
            .await,
            "delivery.invalid_request",
        );
    }
    assert!(gateway.calls.lock().unwrap().is_empty());

    // Local readiness gates the command before store work.
    gateway.set_ready(false);
    expect_error(
        record_local_manual_check(handle.clone(), request()).await,
        "multica.runtime-offline",
    );
    assert_eq!(*gateway.calls.lock().unwrap(), ["ready"]);
    gateway.set_ready(true);
    gateway.calls.lock().unwrap().clear();

    // A missing delivery record conflicts before consulting live authority.
    expect_error(
        record_local_manual_check(handle.clone(), request()).await,
        "delivery.conflict",
    );
    assert_eq!(*gateway.calls.lock().unwrap(), ["ready"]);
    gateway.calls.lock().unwrap().clear();

    // Seed one published delivery with a pending verify operation.
    let paths = app
        .state::<DesktopState>()
        .app()
        .unwrap()
        .paths
        .clone();
    let db_path = canonical_delivery_db(&paths);
    let key = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
        REMOTE,
    ))
    .unwrap();
    let scope = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
    ))
    .unwrap();
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: RemoteTranscriptOrigin {
                server: target.scope.origin.server.clone(),
                account: target.scope.origin.account.clone(),
            },
            workspace_id: target.scope.workspace_id.clone(),
            runtime_id: target.scope.runtime_id.clone(),
            agent_id: "agent".into(),
            issue_id: Some("issue".into()),
            project_id: project.clone(),
            task_uuid: "task-uuid".into(),
            run_uuid: "run-uuid".into(),
        },
        remote_task_id: REMOTE.into(),
        flow_run_id: "flow".into(),
        flow_node_id: "dev".into(),
        flow_round: 1,
    };
    let task = serde_json::to_vec(&task).unwrap();
    let source: DeliverySource = serde_json::from_value(json!({
        "locator": {
            "projectId": project.clone(),
            "taskId": "task-001",
            "taskUuid": "task-uuid",
            "runId": "run-001",
            "roundId": "round-001",
            "nodeId": "direct",
            "attemptId": "attempt-001",
            "branchId": "root",
        },
        "runUuid": "run-uuid",
        "promptId": "prompt-1",
        "promptEventId": "event-1",
        "retryAttempt": 0,
        "producer": {"direct": "initial"},
    }))
    .unwrap();
    let source = serde_json::to_vec(&source).unwrap();
    let pass_result: &[u8] = br#"{"conclusion":"pass"}"#;
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        connection
            .execute(
                "INSERT INTO deliveries (task_key, task, output_schema, revision, source, result)
                 VALUES (?1, ?2, NULL, 2, ?3, ?4)",
                rusqlite::params![
                    key.as_slice(),
                    task.as_slice(),
                    source.as_slice(),
                    pass_result
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO delivery_operations
                    (task_key,scope,remote_task_id,operation_id,revision,mode,step_field,step_ordinal,state,updated_at,ready_proof)
                 VALUES (?1,?2,?3,?4,2,'automatic',NULL,NULL,'unknown',1,NULL)",
                rusqlite::params![
                    key.as_slice(),
                    scope.as_slice(),
                    REMOTE,
                    operation_id
                ],
            )
            .unwrap();
    }

    // Losing live authority reports authority_unavailable and writes nothing.
    gateway.set_live(false);
    expect_error(
        record_local_manual_check(handle.clone(), request()).await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);
    gateway.calls.lock().unwrap().clear();

    let recorded = record_local_manual_check(handle.clone(), request())
        .await
        .expect("manual check should record");
    let vm = json!(recorded);
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["operationId"], operation_id.as_str());
    assert_eq!(vm["revision"], 2);
    assert_eq!(vm["recorded"], true);
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|call| *call == "ready" || *call == "live"),
        "{calls:?}"
    );
    let connection = rusqlite::Connection::open(&db_path).unwrap();
    let rows: u64 = connection
        .query_row("SELECT COUNT(*) FROM delivery_manual_checks", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 1);
    drop(connection);

    // Registration replacement without the negotiated capability is unavailable.
    gateway.calls.lock().unwrap().clear();
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        record_local_manual_check(
            handle.clone(),
            manual_check_request(&target, &no_capability, &operation_id, 2, "handled"),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    assert!(gateway.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn local_delivery_supplement_commands_require_gateway_ticket_store_and_valid_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _project, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let valid_handle = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned();

    // Without an installed trusted Gateway both supplement commands stay unavailable.
    expect_error(
        review_local_delivery_supplement(
            handle.clone(),
            supplement_review_request(&target, &registration_id, 2),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "multica.node-delivery-unavailable",
    );

    let gateway = GatingGateway::new(&target);
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    // Missing managed ticket store is unavailable for both commands.
    expect_error(
        review_local_delivery_supplement(
            handle.clone(),
            supplement_review_request(&target, &registration_id, 2),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    app.manage(DeliveryTicketStore::default());

    // Registration and capability fencing mirrors the existing delivery actions.
    let mut stale_generation = supplement_review_request(&target, &registration_id, 2);
    stale_generation.locator.binding_generation += 1;
    expect_error(
        review_local_delivery_supplement(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );
    let mut retired_registration = supplement_review_request(&target, &registration_id, 2);
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        review_local_delivery_supplement(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );
    let mut wrong_runtime = supplement_review_request(&target, &registration_id, 2);
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        review_local_delivery_supplement(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    // Request validation runs before readiness or any store access.
    expect_error(
        review_local_delivery_supplement(
            handle.clone(),
            supplement_review_request(&target, &registration_id, 0),
        )
        .await,
        "delivery.invalid_request",
    );
    for remote_task_id in ["", "   "] {
        let mut request = supplement_review_request(&target, &registration_id, 2);
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            review_local_delivery_supplement(handle.clone(), request).await,
            "delivery.invalid_request",
        );
        let mut request = supplement_save_request(
            &target,
            &registration_id,
            &valid_handle,
            supplement_input("pass"),
        );
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            save_local_delivery_supplement(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }
    let simple = valid_handle.replace('-', "");
    let uppercase = valid_handle.to_uppercase();
    for raw in [
        String::new(),
        "not-a-uuid".to_owned(),
        simple.clone(),
        uppercase.clone(),
        "00000000-0000-0000-0000-000000000000".to_owned(),
    ] {
        expect_error(
            save_local_delivery_supplement(
                handle.clone(),
                supplement_save_request(&target, &registration_id, &raw, supplement_input("pass")),
            )
            .await,
            "delivery.invalid_request",
        );
    }
    assert!(gateway.calls.lock().unwrap().is_empty());

    // No published record is a conflict for review and for an unknown handle.
    expect_error(
        review_local_delivery_supplement(
            handle.clone(),
            supplement_review_request(&target, &registration_id, 2),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "delivery.conflict",
    );

    // Conclusion-specific members are validated by the v1 parser.
    let mut pass_with_reason = supplement_input("pass");
    pass_with_reason.reason = Some("unexpected".into());
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                pass_with_reason,
            ),
        )
        .await,
        "delivery.invalid_request",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                supplement_input("fail"),
            ),
        )
        .await,
        "delivery.invalid_request",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                supplement_input("blocked"),
            ),
        )
        .await,
        "delivery.invalid_request",
    );

    // Local readiness gates both commands before store work.
    gateway.set_ready(false);
    expect_error(
        review_local_delivery_supplement(
            handle.clone(),
            supplement_review_request(&target, &registration_id, 2),
        )
        .await,
        "multica.runtime-offline",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &registration_id,
                &valid_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "multica.runtime-offline",
    );
    gateway.set_ready(true);
    gateway.calls.lock().unwrap().clear();

    // Registration replacement without the negotiated capability is unavailable.
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        review_local_delivery_supplement(
            handle.clone(),
            supplement_review_request(&target, &no_capability, 2),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_supplement(
            handle.clone(),
            supplement_save_request(
                &target,
                &no_capability,
                &valid_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    assert!(gateway.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn local_delivery_revision_commands_require_gateway_ticket_store_and_valid_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _project, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    let valid_handle = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned();
    let operation_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".to_owned();

    // Without an installed trusted Gateway both revision commands stay unavailable.
    expect_error(
        review_local_delivery_revision(
            handle.clone(),
            revision_review_request(&target, &registration_id, 2, &operation_id),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_revision(
            handle.clone(),
            revision_save_request(&target, &registration_id, &valid_handle, revision_changes()),
        )
        .await,
        "multica.node-delivery-unavailable",
    );

    let gateway = GatingGateway::new(&target);
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);

    // Missing managed ticket store is unavailable for both commands.
    expect_error(
        review_local_delivery_revision(
            handle.clone(),
            revision_review_request(&target, &registration_id, 2, &operation_id),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_revision(
            handle.clone(),
            revision_save_request(&target, &registration_id, &valid_handle, revision_changes()),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    app.manage(DeliveryTicketStore::default());

    // Registration and capability fencing mirrors the existing delivery actions.
    let mut stale_generation =
        revision_review_request(&target, &registration_id, 2, &operation_id);
    stale_generation.locator.binding_generation += 1;
    expect_error(
        review_local_delivery_revision(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );
    let mut retired_registration =
        revision_review_request(&target, &registration_id, 2, &operation_id);
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        review_local_delivery_revision(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );
    let mut wrong_runtime = revision_review_request(&target, &registration_id, 2, &operation_id);
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        review_local_delivery_revision(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    // Request validation runs before readiness or any store access.
    expect_error(
        review_local_delivery_revision(
            handle.clone(),
            revision_review_request(&target, &registration_id, 0, &operation_id),
        )
        .await,
        "delivery.invalid_request",
    );
    for remote_task_id in ["", "   "] {
        let mut request = revision_review_request(&target, &registration_id, 2, &operation_id);
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            review_local_delivery_revision(handle.clone(), request).await,
            "delivery.invalid_request",
        );
        let mut request =
            revision_save_request(&target, &registration_id, &valid_handle, revision_changes());
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            save_local_delivery_revision(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }
    let simple = valid_handle.replace('-', "");
    let uppercase = valid_handle.to_uppercase();
    let nil_uuid = "00000000-0000-0000-0000-000000000000".to_owned();
    let wrong_version = "6ba7b810-9dad-11d1-80b4-00c04fd430c8".to_owned();
    for raw in [
        String::new(),
        "not-a-uuid".to_owned(),
        simple.clone(),
        uppercase.clone(),
        nil_uuid.clone(),
        wrong_version.clone(),
    ] {
        expect_error(
            review_local_delivery_revision(
                handle.clone(),
                revision_review_request(&target, &registration_id, 2, &raw),
            )
            .await,
            "delivery.invalid_request",
        );
        expect_error(
            save_local_delivery_revision(
                handle.clone(),
                revision_save_request(&target, &registration_id, &raw, revision_changes()),
            )
            .await,
            "delivery.invalid_request",
        );
    }
    assert!(gateway.calls.lock().unwrap().is_empty());

    // Invalid revision change payloads are rejected before any store work.
    let valid_uuid = "cccccccc-cccc-4ccc-8ccc-cccccccccccc".to_owned();
    for (label, changes) in invalid_revision_changes() {
        let error = save_local_delivery_revision(
            handle.clone(),
            revision_save_request(&target, &registration_id, &valid_handle, changes),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected invalid_request for {label}"));
        assert_eq!(error.code, "delivery.invalid_request", "{label}");
    }

    // A valid blocked-issue payload parses and reaches the store, which has no
    // published record yet and therefore conflicts.
    let mut blocked_issue = revision_changes();
    blocked_issue.conclusion = Some("blocked".into());
    blocked_issue.block_category = Some("issue".into());
    blocked_issue.block_issue_id = Some(valid_uuid);
    expect_error(
        save_local_delivery_revision(
            handle.clone(),
            revision_save_request(
                &target,
                &registration_id,
                &valid_handle,
                blocked_issue,
            ),
        )
        .await,
        "delivery.conflict",
    );

    // No published record is a conflict for review and for an unknown handle.
    let unknown_handle = "22222222-2222-4222-8222-222222222222".to_owned();
    expect_error(
        review_local_delivery_revision(
            handle.clone(),
            revision_review_request(&target, &registration_id, 2, &operation_id),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        save_local_delivery_revision(
            handle.clone(),
            revision_save_request(
                &target,
                &registration_id,
                &unknown_handle,
                revision_changes(),
            ),
        )
        .await,
        "delivery.conflict",
    );

    // Local readiness gates both commands before store work.
    gateway.calls.lock().unwrap().clear();
    gateway.set_ready(false);
    expect_error(
        review_local_delivery_revision(
            handle.clone(),
            revision_review_request(&target, &registration_id, 2, &operation_id),
        )
        .await,
        "multica.runtime-offline",
    );
    expect_error(
        save_local_delivery_revision(
            handle.clone(),
            revision_save_request(&target, &registration_id, &valid_handle, revision_changes()),
        )
        .await,
        "multica.runtime-offline",
    );
    assert_eq!(*gateway.calls.lock().unwrap(), ["ready", "ready"]);
    gateway.set_ready(true);
    gateway.calls.lock().unwrap().clear();

    // Registration replacement without the negotiated capability is unavailable.
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        review_local_delivery_revision(
            handle.clone(),
            revision_review_request(&target, &no_capability, 2, &operation_id),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_revision(
            handle.clone(),
            revision_save_request(&target, &no_capability, &valid_handle, revision_changes()),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    assert!(gateway.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn local_delivery_edit_commands_require_gateway_registration_and_valid_request() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _project, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let registration_id = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();

    expect_error(
        review_local_delivery_edit(
            handle.clone(),
            edit_review_request(&target, &registration_id, 2, 0),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_edit(
            handle.clone(),
            edit_save_request(&target, &registration_id, 2, 0, revision_changes()),
        )
        .await,
        "multica.node-delivery-unavailable",
    );

    let gateway = GatingGateway::new(&target);
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());

    let mut stale_generation = edit_review_request(&target, &registration_id, 2, 0);
    stale_generation.locator.binding_generation += 1;
    expect_error(
        review_local_delivery_edit(handle.clone(), stale_generation).await,
        "multica.auth-failed",
    );
    let mut retired_registration = edit_review_request(&target, &registration_id, 2, 0);
    retired_registration.locator.registration_id = "retired-registration".into();
    expect_error(
        review_local_delivery_edit(handle.clone(), retired_registration).await,
        "multica.runtime-offline",
    );
    let mut wrong_runtime = edit_review_request(&target, &registration_id, 2, 0);
    wrong_runtime.locator.runtime_id = "other-runtime".into();
    expect_error(
        review_local_delivery_edit(handle.clone(), wrong_runtime).await,
        "multica.runtime-offline",
    );

    expect_error(
        review_local_delivery_edit(
            handle.clone(),
            edit_review_request(&target, &registration_id, 0, 0),
        )
        .await,
        "delivery.invalid_request",
    );
    for remote_task_id in ["", "   "] {
        let mut request = edit_review_request(&target, &registration_id, 2, 0);
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            review_local_delivery_edit(handle.clone(), request).await,
            "delivery.invalid_request",
        );
        let mut request =
            edit_save_request(&target, &registration_id, 2, 0, revision_changes());
        request.locator.remote_task_id = remote_task_id.into();
        expect_error(
            save_local_delivery_edit(handle.clone(), request).await,
            "delivery.invalid_request",
        );
    }
    expect_error(
        save_local_delivery_edit(
            handle.clone(),
            edit_save_request(&target, &registration_id, 0, 0, revision_changes()),
        )
        .await,
        "delivery.invalid_request",
    );
    for (label, changes) in invalid_revision_changes() {
        let error = save_local_delivery_edit(
            handle.clone(),
            edit_save_request(&target, &registration_id, 2, 0, changes),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected invalid_request for {label}"));
        assert_eq!(error.code, "delivery.invalid_request", "{label}");
    }
    assert!(gateway.calls.lock().unwrap().is_empty());

    expect_error(
        review_local_delivery_edit(
            handle.clone(),
            edit_review_request(&target, &registration_id, 2, 0),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        save_local_delivery_edit(
            handle.clone(),
            edit_save_request(&target, &registration_id, 2, 0, revision_changes()),
        )
        .await,
        "delivery.conflict",
    );

    gateway.calls.lock().unwrap().clear();
    gateway.set_ready(false);
    expect_error(
        review_local_delivery_edit(
            handle.clone(),
            edit_review_request(&target, &registration_id, 2, 0),
        )
        .await,
        "multica.runtime-offline",
    );
    expect_error(
        save_local_delivery_edit(
            handle.clone(),
            edit_save_request(&target, &registration_id, 2, 0, revision_changes()),
        )
        .await,
        "multica.runtime-offline",
    );
    assert_eq!(*gateway.calls.lock().unwrap(), ["ready", "ready"]);
    gateway.set_ready(true);
    gateway.calls.lock().unwrap().clear();

    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let no_capability = shared.lock().unwrap().runtime_ids["ws"]
        .registration_id
        .clone();
    expect_error(
        review_local_delivery_edit(
            handle.clone(),
            edit_review_request(&target, &no_capability, 2, 0),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    expect_error(
        save_local_delivery_edit(
            handle.clone(),
            edit_save_request(&target, &no_capability, 2, 0, revision_changes()),
        )
        .await,
        "multica.node-delivery-unavailable",
    );
    assert!(gateway.calls.lock().unwrap().is_empty());
}

struct FixtureGateway {
    target: Target,
    project_id: String,
    content: String,
    output_schema: Option<Vec<u8>>,
    ready: AtomicBool,
    live: AtomicBool,
    calls: Mutex<Vec<&'static str>>,
    registered_task: OnceLock<String>,
    defect_id: Uuid,
}

impl FixtureGateway {
    fn new(target: &Target, project_id: &str, content: &str) -> Arc<Self> {
        Self::new_with_schema(target, project_id, content, None)
    }

    fn new_with_schema(
        target: &Target,
        project_id: &str,
        content: &str,
        output_schema: Option<Vec<u8>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            target: target.clone(),
            project_id: project_id.into(),
            content: content.into(),
            output_schema,
            ready: AtomicBool::new(true),
            live: AtomicBool::new(true),
            calls: Mutex::new(Vec::new()),
            registered_task: OnceLock::new(),
            defect_id: Uuid::parse_str("66666666-6666-4666-8666-666666666666").unwrap(),
        })
    }

    fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::SeqCst);
    }

    fn clear_calls(&self) {
        self.calls.lock().unwrap().clear();
    }
}

impl Gateway for FixtureGateway {
    fn ready(&self, target: &Target) -> bool {
        self.calls.lock().unwrap().push("ready");
        target == &self.target && self.ready.load(Ordering::SeqCst)
    }

    fn claim_queued(&self, target: &Target) -> Option<Claim> {
        self.calls.lock().unwrap().push("claim");
        (target == &self.target).then(|| Claim {
            target: target.clone(),
            agent_id: "agent".into(),
            issue_id: "issue".into(),
            flow_run_id: "flow".into(),
            flow_node_id: "dev".into(),
            flow_round: 1,
            content: self.content.clone(),
            output_schema: self.output_schema.clone(),
        })
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &gold_band::runtime::RunState) -> bool {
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

    fn create_defect(&self, target: &Target, request: CreateDefectRequest<'_>) -> CreateDefectReply {
        if target != &self.target {
            return CreateDefectReply::Rejected;
        }
        self.calls.lock().unwrap().push("create_defect");
        CreateDefectReply::Confirmed(DefectConfirmation {
            task: request.task.clone(),
            revision: request.revision,
            operation_id: request.operation_id,
            ordinal: request.ordinal,
            defect_id: self.defect_id,
        })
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
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn local_delivery_review_confirm_and_submit_roundtrip_emits_update() {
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
    let gateway = FixtureGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());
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
    let started = json!(started.expect("fail-defects direct run should succeed"));
    assert_eq!(started["delivery"]["revision"], 2);
    assert_eq!(started["delivery"]["conclusion"], "fail");
    assert!(started["delivery"]["submission"].is_null());

    // A mismatched revision conflicts before review work.
    expect_error(
        review_local_delivery_defects(app_handle(&app), review_request(&target, &registration_id, 1))
            .await,
        "delivery.conflict",
    );

    // Losing live authority is reported as authority_unavailable.
    gateway.set_live(false);
    expect_error(
        review_local_delivery_defects(app_handle(&app), review_request(&target, &registration_id, 2))
            .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    let review = review_local_delivery_defects(
        app_handle(&app),
        review_request(&target, &registration_id, 2),
    )
    .await
    .expect("review should succeed");
    let review_vm = json!(review);
    let review_handle = review_vm["handle"].as_str().unwrap().to_owned();
    let parsed = Uuid::try_parse(&review_handle).expect("opaque v4 UUID handle");
    assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.to_string(), review_handle);
    assert_eq!(review_vm["remoteTaskId"], REMOTE);
    assert_eq!(review_vm["revision"], 2);
    assert_eq!(review_vm["editGeneration"], 0);
    assert_eq!(review_vm["conclusion"], "fail");
    assert_eq!(review_vm["confirmed"], false);
    assert_eq!(review_vm["defects"].as_array().unwrap().len(), 1);
    assert_eq!(review_vm["defects"][0]["ordinal"], 0);
    assert_eq!(review_vm["defects"][0]["title"], "Fixture defect");
    assert_eq!(review_vm["defects"][0]["severity"], "major");
    assert_eq!(review_vm["defects"][0]["foundStage"], "test");
    assert_eq!(review_vm["bugIds"].as_array().unwrap().len(), 0);
    assert_eq!(review_vm["bugIdCount"], 0);
    assert!(review_vm["attachments"].is_array());

    // Unknown handles conflict across confirm, revoke and submit.
    let unknown_handle = "22222222-2222-4222-8222-222222222222".to_owned();
    expect_error(
        confirm_local_delivery_defects(
            app_handle(&app),
            DeliveryTicketRequest {
                handle: unknown_handle.clone(),
            },
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        revoke_local_delivery_defects(
            app_handle(&app),
            DeliveryTicketRequest {
                handle: unknown_handle.clone(),
            },
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        submit_local_delivery(
            app_handle(&app),
            submit_request(&target, &registration_id, 2, 0, Some(unknown_handle)),
        )
        .await,
        "delivery.conflict",
    );

    let (events_tx, events_rx) = mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = events_tx.send(());
    });

    // An unconfirmed defect draft is refused before create_defect/send.
    gateway.clear_calls();
    expect_error(
        submit_local_delivery(
            app_handle(&app),
            submit_request(&target, &registration_id, 2, 0, None),
        )
        .await,
        "delivery.confirmation_required",
    );
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(!calls.contains(&"create_defect"), "{calls:?}");
    assert!(!calls.contains(&"send"), "{calls:?}");
    assert_eq!(events_rx.try_iter().count(), 0);

    // Confirm -> duplicate confirm conflicts -> revoke -> confirm again.
    let confirmed = confirm_local_delivery_defects(
        app_handle(&app),
        DeliveryTicketRequest {
            handle: review_handle.clone(),
        },
    )
    .await
    .expect("confirm should succeed");
    let confirmed_vm = json!(confirmed);
    assert_eq!(confirmed_vm["handle"], review_handle);
    assert_eq!(confirmed_vm["confirmed"], true);
    assert_eq!(confirmed_vm["revision"], 2);
    assert_eq!(confirmed_vm["editGeneration"], 0);
    expect_error(
        confirm_local_delivery_defects(
            app_handle(&app),
            DeliveryTicketRequest {
                handle: review_handle.clone(),
            },
        )
        .await,
        "delivery.conflict",
    );
    let revoked = revoke_local_delivery_defects(
        app_handle(&app),
        DeliveryTicketRequest {
            handle: review_handle.clone(),
        },
    )
    .await
    .expect("revoke should succeed");
    assert_eq!(json!(revoked)["confirmed"], false);
    let reconfirmed = confirm_local_delivery_defects(
        app_handle(&app),
        DeliveryTicketRequest {
            handle: review_handle.clone(),
        },
    )
    .await
    .expect("re-confirm should succeed");
    assert_eq!(json!(reconfirmed)["confirmed"], true);

    gateway.clear_calls();
    let submitted = submit_local_delivery(
        app_handle(&app),
        submit_request(
            &target,
            &registration_id,
            2,
            0,
            Some(review_handle.clone()),
        ),
    )
    .await
    .expect("confirmed local delivery should submit");
    let submitted_vm = json!(submitted);
    assert_eq!(submitted_vm["remoteTaskId"], REMOTE);
    assert_eq!(submitted_vm["delivery"]["revision"], 2);
    assert_eq!(submitted_vm["delivery"]["conclusion"], "fail");
    assert_eq!(submitted_vm["delivery"]["editGeneration"], 0);
    assert_eq!(submitted_vm["delivery"]["submission"]["mode"], "explicit");
    assert_eq!(submitted_vm["delivery"]["submission"]["state"], "accepted");
    let calls = gateway.calls.lock().unwrap().clone();
    let create = calls
        .iter()
        .position(|call| *call == "create_defect")
        .unwrap_or_else(|| panic!("expected create_defect call: {calls:?}"));
    let send = calls
        .iter()
        .position(|call| *call == "send")
        .unwrap_or_else(|| panic!("expected send call: {calls:?}"));
    assert!(create < send, "{calls:?}");
    assert!(!calls.contains(&"upload"), "{calls:?}");
    assert_eq!(events_rx.try_iter().count(), 1);

    // The successful submission consumed the handle and the published draft
    // can no longer be reviewed as a new submission.
    expect_error(
        review_local_delivery_defects(
            app_handle(&app),
            review_request(&target, &registration_id, 2),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        confirm_local_delivery_defects(
            app_handle(&app),
            DeliveryTicketRequest {
                handle: review_handle.clone(),
            },
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        submit_local_delivery(
            app_handle(&app),
            submit_request(
                &target,
                &registration_id,
                2,
                0,
                Some(review_handle),
            ),
        )
        .await,
        "delivery.conflict",
    );
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn local_delivery_review_and_submit_accepts_no_defect_draft_without_ticket() {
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
    let gateway = FixtureGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());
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
    assert_eq!(
        json!(started.expect("direct run should succeed"))["delivery"]["conclusion"],
        "fail"
    );

    // Rewrite the published result into a no-defect pass draft while keeping
    // the real task/source/schema binding, then drive the no-ticket fallback.
    let root = std::fs::canonicalize(
        paths.user_gold_band_dir().as_std_path().join("multica-delivery"),
    )
    .unwrap();
    let db = root.join("delivery.db");
    let db = match db.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => db,
    };
    let connection = rusqlite::Connection::open(db).unwrap();
    let key = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
        REMOTE,
    ))
    .unwrap();
    let payload = serde_json::to_vec(&json!({"conclusion": "pass"})).unwrap();
    let changed = connection
        .execute(
            "UPDATE deliveries SET result=?1 WHERE task_key=?2",
            rusqlite::params![payload, key],
        )
        .unwrap();
    assert_eq!(changed, 1);
    drop(connection);

    let review = review_local_delivery_defects(
        app_handle(&app),
        review_request(&target, &registration_id, 2),
    )
    .await
    .expect("no-defect draft review should succeed");
    let review_vm = json!(review);
    assert_eq!(review_vm["conclusion"], "pass");
    assert!(review_vm["defects"].as_array().unwrap().is_empty());
    assert_eq!(review_vm["handle"], "");
    assert_eq!(review_vm["confirmed"], false);

    gateway.clear_calls();
    let submitted = submit_local_delivery(
        app_handle(&app),
        submit_request(&target, &registration_id, 2, 0, None),
    )
    .await
    .expect("no-defect draft should submit without confirmation");
    let submitted_vm = json!(submitted);
    assert_eq!(submitted_vm["remoteTaskId"], REMOTE);
    assert_eq!(submitted_vm["delivery"]["conclusion"], "pass");
    assert_eq!(submitted_vm["delivery"]["submission"]["mode"], "explicit");
    assert_eq!(submitted_vm["delivery"]["submission"]["state"], "accepted");
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(calls.contains(&"send"), "{calls:?}");
    assert!(!calls.contains(&"create_defect"), "{calls:?}");
    assert!(!calls.contains(&"upload"), "{calls:?}");

    expect_error(
        review_local_delivery_defects(
            app_handle(&app),
            review_request(&target, &registration_id, 2),
        )
        .await,
        "delivery.conflict",
    );
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn local_delivery_supplement_roundtrip_saves_manual_draft_and_submits() {
    use tauri::Listener;
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let schema = r#"[{"key":"summary","name":"Summary","type":"text","required":false}]"#
        .as_bytes()
        .to_vec();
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
    let gateway = FixtureGateway::new_with_schema(
        &target,
        &project,
        "direct fixture request",
        Some(schema.clone()),
    );
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());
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
    let started = json!(started.expect("fail-defects direct run should succeed"));
    assert_eq!(started["delivery"]["revision"], 2);
    assert_eq!(started["delivery"]["conclusion"], "fail");
    assert!(started["delivery"]["submission"].is_null());

    // A published draft is not a confirmed missing result.
    expect_error(
        review_local_delivery_supplement(
            app_handle(&app),
            supplement_review_request(&target, &registration_id, 2),
        )
        .await,
        "delivery.conflict",
    );

    // Rewrite the published fail draft into the v10 confirmed-missing shape
    // while keeping the original task/source/schema binding intact.
    let root = std::fs::canonicalize(
        paths
            .user_gold_band_dir()
            .as_std_path()
            .join("multica-delivery"),
    )
    .unwrap();
    let db = root.join("delivery.db");
    let db = match db.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => db,
    };
    let connection = rusqlite::Connection::open(db).unwrap();
    let key = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
        REMOTE,
    ))
    .unwrap();
    let changed = connection
        .execute(
            "UPDATE deliveries SET result=NULL, missing_result=1, attachments=NULL, snapshot_id=NULL
             WHERE task_key=?1",
            rusqlite::params![key.as_slice()],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let preserved: (bool, bool, Option<Vec<u8>>, u64, u64) = connection
        .query_row(
            "SELECT task IS NOT NULL, source IS NOT NULL, output_schema, revision, edit_generation
             FROM deliveries WHERE task_key=?1",
            rusqlite::params![key.as_slice()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert!(preserved.0 && preserved.1);
    assert_eq!(preserved.2.as_deref(), Some(schema.as_slice()));
    assert_eq!((preserved.3, preserved.4), (2, 0));
    drop(connection);

    let (events_tx, events_rx) = mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = events_tx.send(());
    });

    // Losing live authority is authority_unavailable and issues no ticket.
    gateway.set_live(false);
    expect_error(
        review_local_delivery_supplement(
            app_handle(&app),
            supplement_review_request(&target, &registration_id, 2),
        )
        .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    let reviewed = review_local_delivery_supplement(
        app_handle(&app),
        supplement_review_request(&target, &registration_id, 2),
    )
    .await
    .expect("missing-result review should succeed");
    let reviewed_vm = json!(reviewed);
    let supplement_handle = reviewed_vm["handle"].as_str().unwrap().to_owned();
    let parsed = Uuid::try_parse(&supplement_handle).expect("opaque v4 UUID handle");
    assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.to_string(), supplement_handle);
    assert_eq!(reviewed_vm["remoteTaskId"], REMOTE);
    assert_eq!(reviewed_vm["revision"], 2);
    assert_eq!(reviewed_vm["editGeneration"], 0);
    let fields = reviewed_vm["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["key"], "summary");
    assert_eq!(fields[0]["name"], "Summary");
    assert_eq!(fields[0]["kind"], "text");
    assert_eq!(fields[0]["required"], false);
    assert!(fields[0]["options"].as_array().unwrap().is_empty());

    // Invalid inputs fail before touching the ticket, so the handle stays usable.
    let mut pass_with_reason = supplement_input("pass");
    pass_with_reason.reason = Some("unexpected".into());
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &supplement_handle,
                pass_with_reason,
            ),
        )
        .await,
        "delivery.invalid_request",
    );
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &supplement_handle,
                supplement_input("fail"),
            ),
        )
        .await,
        "delivery.invalid_request",
    );
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &supplement_handle,
                supplement_input("blocked"),
            ),
        )
        .await,
        "delivery.invalid_request",
    );
    // Schema validation failures are request errors (not a version conflict)
    // and must leave the reviewed ticket usable for a corrected submission.
    let mut wrong_kind = supplement_input("pass");
    wrong_kind.fields.insert("summary".into(), json!(123));
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &supplement_handle,
                wrong_kind,
            ),
        )
        .await,
        "delivery.invalid_request",
    );

    let unknown_handle = "22222222-2222-4222-8222-222222222222".to_owned();
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &unknown_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "delivery.conflict",
    );

    // Losing live authority also preserves the issued ticket.
    gateway.set_live(false);
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &supplement_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    let mut manual_pass = supplement_input("pass");
    manual_pass
        .fields
        .insert("summary".into(), json!("人工补交"));
    manual_pass.note = Some("manual".into());
    let saved = save_local_delivery_supplement(
        app_handle(&app),
        supplement_save_request(
            &target,
            &registration_id,
            &supplement_handle,
            manual_pass,
        ),
    )
    .await
    .expect("valid manual supplement should save");
    let saved_vm = json!(saved);
    assert_eq!(saved_vm["remoteTaskId"], REMOTE);
    assert_eq!(saved_vm["delivery"]["revision"], 3);
    assert_eq!(saved_vm["delivery"]["conclusion"], "pass");
    assert_eq!(saved_vm["delivery"]["editGeneration"], 2);
    assert_eq!(saved_vm["delivery"]["missingResult"], false);
    assert_eq!(saved_vm["delivery"]["manualOnly"], true);
    assert!(saved_vm["delivery"]["submission"].is_null());
    // Local draft saves never emit remote-task updates.
    assert_eq!(events_rx.try_iter().count(), 0);

    // The successful save consumed the handle and left a published draft.
    expect_error(
        save_local_delivery_supplement(
            app_handle(&app),
            supplement_save_request(
                &target,
                &registration_id,
                &supplement_handle,
                supplement_input("pass"),
            ),
        )
        .await,
        "delivery.conflict",
    );
    for revision in [2, 3] {
        expect_error(
            review_local_delivery_supplement(
                app_handle(&app),
                supplement_review_request(&target, &registration_id, revision),
            )
            .await,
            "delivery.conflict",
        );
    }

    // The saved manual pass continues through the standard review/defect flow.
    let defects_review = review_local_delivery_defects(
        app_handle(&app),
        review_request(&target, &registration_id, 3),
    )
    .await
    .expect("manual pass review should succeed");
    let defects_vm = json!(defects_review);
    assert_eq!(defects_vm["conclusion"], "pass");
    assert!(defects_vm["defects"].as_array().unwrap().is_empty());
    assert_eq!(defects_vm["handle"], "");
    assert_eq!(defects_vm["revision"], 3);
    assert_eq!(defects_vm["editGeneration"], 2);

    gateway.clear_calls();
    let submitted = submit_local_delivery(
        app_handle(&app),
        submit_request(&target, &registration_id, 3, 2, None),
    )
    .await
    .expect("manual pass should submit explicitly");
    let submitted_vm = json!(submitted);
    assert_eq!(submitted_vm["remoteTaskId"], REMOTE);
    assert_eq!(submitted_vm["delivery"]["revision"], 3);
    assert_eq!(submitted_vm["delivery"]["conclusion"], "pass");
    assert_eq!(submitted_vm["delivery"]["editGeneration"], 2);
    assert_eq!(submitted_vm["delivery"]["submission"]["mode"], "explicit");
    assert_eq!(submitted_vm["delivery"]["submission"]["state"], "accepted");
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(calls.contains(&"send"), "{calls:?}");
    assert!(!calls.contains(&"create_defect"), "{calls:?}");
    assert!(!calls.contains(&"upload"), "{calls:?}");
    assert_eq!(events_rx.try_iter().count(), 1);

    expect_error(
        review_local_delivery_supplement(
            app_handle(&app),
            supplement_review_request(&target, &registration_id, 3),
        )
        .await,
        "delivery.conflict",
    );
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn local_delivery_revision_roundtrip_edits_rejected_operation_and_continues_review() {
    use tauri::Listener;
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let schema = r#"[{"key":"summary","name":"Summary","type":"text","required":false}]"#
        .as_bytes()
        .to_vec();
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
    let gateway = FixtureGateway::new_with_schema(
        &target,
        &project,
        "direct fixture request",
        Some(schema),
    );
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());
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
    let started = json!(started.expect("fail-defects direct run should succeed"));
    assert_eq!(started["delivery"]["revision"], 2);
    assert_eq!(started["delivery"]["conclusion"], "fail");
    assert!(started["delivery"]["submission"].is_null());

    // Confirm the one proposed defect so the refused operation below passes the
    // store's confirmed-proposal invariant.
    let defects_review = review_local_delivery_defects(
        app_handle(&app),
        review_request(&target, &registration_id, 2),
    )
    .await
    .expect("initial defect review should succeed");
    let defects_vm = json!(defects_review);
    assert_eq!(defects_vm["defects"].as_array().unwrap().len(), 1);
    let defect_handle = defects_vm["handle"].as_str().unwrap().to_owned();
    assert!(!defect_handle.is_empty());
    confirm_local_delivery_defects(
        app_handle(&app),
        DeliveryTicketRequest {
            handle: defect_handle,
        },
    )
    .await
    .expect("confirming the proposal should succeed");

    // A published draft without a rejected/not-sent operation cannot open a
    // revision ticket.
    let operation_id = Uuid::new_v4().to_string();
    expect_error(
        review_local_delivery_revision(
            app_handle(&app),
            revision_review_request(&target, &registration_id, 2, &operation_id),
        )
        .await,
        "delivery.conflict",
    );

    // Insert the rejected create_defect operation that the root revision flow
    // treats as a refusal with a zero-length confirmed prefix.
    let root = std::fs::canonicalize(
        paths
            .user_gold_band_dir()
            .as_std_path()
            .join("multica-delivery"),
    )
    .unwrap();
    let db = root.join("delivery.db");
    let db = match db.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => db,
    };
    let connection = rusqlite::Connection::open(db).unwrap();
    let key = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
        REMOTE,
    ))
    .unwrap();
    let scope = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
    ))
    .unwrap();
    let inserted = connection
        .execute(
            "INSERT INTO delivery_operations
                (task_key,scope,remote_task_id,operation_id,revision,mode,step_field,step_ordinal,state,updated_at,ready_proof)
             VALUES (?1,?2,?3,?4,2,'explicit',NULL,0,'rejected',?5,NULL)",
            rusqlite::params![key.as_slice(), scope.as_slice(), REMOTE, operation_id, 1i64],
        )
        .unwrap();
    assert_eq!(inserted, 1);
    drop(connection);

    let (events_tx, events_rx) = mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = events_tx.send(());
    });

    // A mismatched revision or operation identity conflicts before live lookup.
    expect_error(
        review_local_delivery_revision(
            app_handle(&app),
            revision_review_request(&target, &registration_id, 1, &operation_id),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        review_local_delivery_revision(
            app_handle(&app),
            revision_review_request(
                &target,
                &registration_id,
                2,
                "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
            ),
        )
        .await,
        "delivery.conflict",
    );

    // Losing live authority reports authority_unavailable and issues no ticket.
    gateway.set_live(false);
    expect_error(
        review_local_delivery_revision(
            app_handle(&app),
            revision_review_request(&target, &registration_id, 2, &operation_id),
        )
        .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    let reviewed = review_local_delivery_revision(
        app_handle(&app),
        revision_review_request(&target, &registration_id, 2, &operation_id),
    )
    .await
    .expect("revision review should succeed");
    let reviewed_vm = json!(reviewed);
    let revision_handle = reviewed_vm["handle"].as_str().unwrap().to_owned();
    let parsed = Uuid::try_parse(&revision_handle).expect("opaque v4 UUID handle");
    assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.to_string(), revision_handle);
    assert_eq!(reviewed_vm["remoteTaskId"], REMOTE);
    assert_eq!(reviewed_vm["revision"], 2);
    assert_eq!(reviewed_vm["editGeneration"], 0);
    assert_eq!(reviewed_vm["conclusion"], "fail");
    assert_eq!(reviewed_vm["reason"], "fixture failure");
    assert!(reviewed_vm.get("note").is_none());
    assert!(reviewed_vm.get("blockCategory").is_none());
    assert!(reviewed_vm.get("blockIssueId").is_none());
    let fields = reviewed_vm["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["key"], "summary");
    assert_eq!(fields[0]["name"], "Summary");
    assert_eq!(fields[0]["kind"], "text");
    assert_eq!(fields[0]["required"], false);
    assert!(fields[0]["options"].as_array().unwrap().is_empty());
    assert!(fields[0].get("current").is_none());
    assert_eq!(fields[0]["locked"], false);
    let remaining = reviewed_vm["remaining"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["ordinal"], 0);
    assert_eq!(remaining[0]["title"], "Fixture defect");
    assert_eq!(remaining[0]["severity"], "major");
    assert_eq!(remaining[0]["foundStage"], "test");
    assert!(reviewed_vm["bugIds"].as_array().unwrap().is_empty());
    assert!(reviewed_vm["lockedBugIds"].as_array().unwrap().is_empty());
    assert!(reviewed_vm["attachments"].as_array().unwrap().is_empty());

    // Unknown handles conflict before any store write.
    let unknown_handle = "22222222-2222-4222-8222-222222222222".to_owned();
    expect_error(
        save_local_delivery_revision(
            app_handle(&app),
            revision_save_request(
                &target,
                &registration_id,
                &unknown_handle,
                revision_changes(),
            ),
        )
        .await,
        "delivery.conflict",
    );

    // Losing live authority during save preserves the issued handle.
    gateway.set_live(false);
    let mut corrected = revision_changes();
    corrected.reason = Some("corrected".into());
    expect_error(
        save_local_delivery_revision(
            app_handle(&app),
            revision_save_request(
                &target,
                &registration_id,
                &revision_handle,
                corrected,
            ),
        )
        .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    // An empty change set and a schema-invalid field are request-level revision
    // errors and keep the reviewed handle usable.
    expect_error(
        save_local_delivery_revision(
            app_handle(&app),
            revision_save_request(
                &target,
                &registration_id,
                &revision_handle,
                revision_changes(),
            ),
        )
        .await,
        "delivery.revision_invalid",
    );
    let mut wrong_kind = revision_changes();
    wrong_kind.fields.insert("summary".into(), Some(json!(123)));
    expect_error(
        save_local_delivery_revision(
            app_handle(&app),
            revision_save_request(
                &target,
                &registration_id,
                &revision_handle,
                wrong_kind,
            ),
        )
        .await,
        "delivery.revision_invalid",
    );

    let bug_id = Uuid::new_v4();
    let mut changes = revision_changes();
    changes
        .fields
        .insert("summary".into(), Some(json!("corrected")));
    changes.reason = Some("corrected".into());
    changes.note = Some(RevisionNoteInput {
        action: "set".into(),
        value: Some("revised note".into()),
    });
    changes.bug_ids = Some(vec![bug_id.to_string()]);
    changes.proposals.push(RevisionProposalEditInput {
        ordinal: 0,
        defect: Some(revision_defect(
            "Corrected defect",
            "critical",
            "regression",
        )),
    });
    changes
        .append_proposals
        .push(revision_defect("Additional defect", "minor", "dev"));

    gateway.clear_calls();
    let saved = save_local_delivery_revision(
        app_handle(&app),
        revision_save_request(
            &target,
            &registration_id,
            &revision_handle,
            changes,
        ),
    )
    .await
    .expect("valid revision save should succeed");
    let saved_vm = json!(saved);
    assert_eq!(saved_vm["remoteTaskId"], REMOTE);
    assert_eq!(saved_vm["delivery"]["revision"], 3);
    assert_eq!(saved_vm["delivery"]["conclusion"], "fail");
    assert_eq!(saved_vm["delivery"]["missingResult"], false);
    assert_eq!(saved_vm["delivery"]["manualOnly"], true);
    assert_eq!(saved_vm["delivery"]["editGeneration"], 0);
    assert!(saved_vm["delivery"]["submission"].is_null());
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|call| matches!(*call, "ready" | "live")),
        "{calls:?}"
    );
    // Local draft saves never emit remote-task updates.
    assert_eq!(events_rx.try_iter().count(), 0);

    // The successful save consumed the revision handle.
    let mut again = revision_changes();
    again.reason = Some("again".into());
    expect_error(
        save_local_delivery_revision(
            app_handle(&app),
            revision_save_request(&target, &registration_id, &revision_handle, again),
        )
        .await,
        "delivery.conflict",
    );

    // The revised manual draft continues through the standard R8 defect review.
    let defects_review = review_local_delivery_defects(
        app_handle(&app),
        review_request(&target, &registration_id, 3),
    )
    .await
    .expect("revised draft should review");
    let revised_vm = json!(defects_review);
    assert_eq!(revised_vm["revision"], 3);
    assert_eq!(revised_vm["editGeneration"], 0);
    assert_eq!(revised_vm["conclusion"], "fail");
    assert_eq!(revised_vm["reason"], "corrected");
    assert_eq!(revised_vm["note"], "revised note");
    assert_eq!(revised_vm["bugIds"], json!([bug_id.to_string()]));
    let revised_fields = revised_vm["fields"].as_array().unwrap();
    assert_eq!(revised_fields.len(), 1);
    assert_eq!(revised_fields[0]["key"], "summary");
    assert_eq!(revised_fields[0]["value"], "corrected");
    let defects = revised_vm["defects"].as_array().unwrap();
    assert_eq!(defects.len(), 2);
    assert_eq!(defects[0]["ordinal"], 0);
    assert_eq!(defects[0]["title"], "Corrected defect");
    assert_eq!(defects[0]["severity"], "critical");
    assert_eq!(defects[0]["foundStage"], "regression");
    assert_eq!(defects[1]["ordinal"], 1);
    assert_eq!(defects[1]["title"], "Additional defect");
    assert_eq!(defects[1]["severity"], "minor");
    assert_eq!(defects[1]["foundStage"], "dev");
    assert!(!revised_vm["handle"].as_str().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn local_delivery_edit_roundtrip_review_save_and_rejects_invalid_states() {
    use tauri::Listener;
    let exe = core_exe();
    let Some(home) = isolated_home() else {
        return;
    };
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let schema = r#"[{"key":"summary","name":"Summary","type":"text","required":false}]"#
        .as_bytes()
        .to_vec();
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
    let gateway = FixtureGateway::new_with_schema(
        &target,
        &project,
        "direct fixture request",
        Some(schema),
    );
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());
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
    let started = json!(started.expect("fail-defects direct run should succeed"));
    assert_eq!(started["delivery"]["revision"], 2);
    assert_eq!(started["delivery"]["conclusion"], "fail");
    assert!(started["delivery"]["submission"].is_null());

    expect_error(
        review_local_delivery_edit(
            app_handle(&app),
            edit_review_request(&target, &registration_id, 1, 0),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        review_local_delivery_edit(
            app_handle(&app),
            edit_review_request(&target, &registration_id, 2, 1),
        )
        .await,
        "delivery.conflict",
    );

    gateway.set_live(false);
    expect_error(
        review_local_delivery_edit(
            app_handle(&app),
            edit_review_request(&target, &registration_id, 2, 0),
        )
        .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    let reviewed = review_local_delivery_edit(
        app_handle(&app),
        edit_review_request(&target, &registration_id, 2, 0),
    )
    .await
    .expect("edit review should succeed");
    let reviewed_vm = json!(reviewed);
    assert!(reviewed_vm.get("handle").is_none());
    assert_eq!(reviewed_vm["remoteTaskId"], REMOTE);
    assert_eq!(reviewed_vm["revision"], 2);
    assert_eq!(reviewed_vm["editGeneration"], 0);
    assert_eq!(reviewed_vm["conclusion"], "fail");
    assert_eq!(reviewed_vm["reason"], "fixture failure");
    assert!(reviewed_vm.get("note").is_none());
    let fields = reviewed_vm["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["key"], "summary");
    assert_eq!(fields[0]["name"], "Summary");
    assert_eq!(fields[0]["kind"], "text");
    assert_eq!(fields[0]["required"], false);
    assert!(fields[0]["options"].as_array().unwrap().is_empty());
    assert!(fields[0].get("current").is_none());
    assert_eq!(fields[0]["locked"], false);
    assert!(reviewed_vm["attachments"].as_array().unwrap().is_empty());
    assert!(reviewed_vm["bugIds"].as_array().unwrap().is_empty());
    assert!(reviewed_vm["lockedBugIds"].as_array().unwrap().is_empty());
    let remaining = reviewed_vm["remaining"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["ordinal"], 0);
    assert_eq!(remaining[0]["title"], "Fixture defect");
    let again = review_local_delivery_edit(
        app_handle(&app),
        edit_review_request(&target, &registration_id, 2, 0),
    )
    .await
    .expect("preview must not occupy the draft");
    assert_eq!(json!(again)["editGeneration"], 0);

    let (events_tx, events_rx) = mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = events_tx.send(());
    });

    gateway.set_live(false);
    let mut live_denied = revision_changes();
    live_denied.reason = Some("edited reason".into());
    expect_error(
        save_local_delivery_edit(
            app_handle(&app),
            edit_save_request(&target, &registration_id, 2, 0, live_denied),
        )
        .await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);
    let mut malformed = revision_changes();
    malformed.conclusion = Some("blocked".into());
    expect_error(
        save_local_delivery_edit(
            app_handle(&app),
            edit_save_request(&target, &registration_id, 2, 0, malformed),
        )
        .await,
        "delivery.invalid_request",
    );
    expect_error(
        save_local_delivery_edit(
            app_handle(&app),
            edit_save_request(&target, &registration_id, 2, 0, revision_changes()),
        )
        .await,
        "delivery.revision_invalid",
    );
    let mut wrong_kind = revision_changes();
    wrong_kind.fields.insert("summary".into(), Some(json!(123)));
    expect_error(
        save_local_delivery_edit(
            app_handle(&app),
            edit_save_request(&target, &registration_id, 2, 0, wrong_kind),
        )
        .await,
        "delivery.revision_invalid",
    );
    let still_available = review_local_delivery_edit(
        app_handle(&app),
        edit_review_request(&target, &registration_id, 2, 0),
    )
    .await
    .expect("failed save must not lock the draft");
    assert_eq!(json!(still_available)["editGeneration"], 0);

    let bug_id = Uuid::new_v4();
    gateway.clear_calls();
    let saved = save_local_delivery_edit(
        app_handle(&app),
        edit_save_request(
            &target,
            &registration_id,
            2,
            0,
            edit_changes(bug_id),
        ),
    )
    .await
    .expect("valid edit save should succeed");
    let saved_vm = json!(saved);
    assert_eq!(saved_vm["remoteTaskId"], REMOTE);
    assert_eq!(saved_vm["delivery"]["revision"], 3);
    assert_eq!(saved_vm["delivery"]["conclusion"], "fail");
    assert_eq!(saved_vm["delivery"]["missingResult"], false);
    assert_eq!(saved_vm["delivery"]["manualOnly"], true);
    assert_eq!(saved_vm["delivery"]["editGeneration"], 2);
    assert!(saved_vm["delivery"]["submission"].is_null());
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|call| matches!(*call, "ready" | "live")),
        "{calls:?}"
    );
    for resource_call in ["verify", "upload", "create_defect", "send"] {
        assert!(!calls.contains(&resource_call), "{calls:?}");
    }
    assert_eq!(events_rx.try_iter().count(), 0);

    expect_error(
        save_local_delivery_edit(
            app_handle(&app),
            edit_save_request(&target, &registration_id, 2, 0, revision_changes()),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        review_local_delivery_edit(
            app_handle(&app),
            edit_review_request(&target, &registration_id, 2, 0),
        )
        .await,
        "delivery.conflict",
    );

    let defects_review = review_local_delivery_defects(
        app_handle(&app),
        review_request(&target, &registration_id, 3),
    )
    .await
    .expect("edited draft should review as a standard draft");
    let defects_vm = json!(defects_review);
    assert_eq!(defects_vm["revision"], 3);
    assert_eq!(defects_vm["editGeneration"], 2);
    assert_eq!(defects_vm["reason"], "edited reason");
    assert_eq!(defects_vm["note"], "edited note");
    assert_eq!(defects_vm["bugIds"], json!([bug_id.to_string()]));
    let fields = defects_vm["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["value"], "edited summary");
    let defects = defects_vm["defects"].as_array().unwrap();
    assert_eq!(defects.len(), 2);

    let preview_next = review_local_delivery_edit(
        app_handle(&app),
        edit_review_request(&target, &registration_id, 3, 2),
    )
    .await
    .expect("second edit preview should succeed");
    let next_vm = json!(preview_next);
    assert_eq!(next_vm["revision"], 3);
    assert_eq!(next_vm["editGeneration"], 2);
    assert_eq!(next_vm["reason"], "edited reason");
    assert_eq!(next_vm["note"], "edited note");
    assert_eq!(next_vm["bugIds"], json!([bug_id.to_string()]));
    let fields = next_vm["fields"].as_array().unwrap();
    assert_eq!(fields[0]["current"], "edited summary");
    assert_eq!(next_vm["remaining"].as_array().unwrap().len(), 2);

    let root = std::fs::canonicalize(
        paths
            .user_gold_band_dir()
            .as_std_path()
            .join("multica-delivery"),
    )
    .unwrap();
    let db = root.join("delivery.db");
    let db = match db.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => db,
    };
    let connection = rusqlite::Connection::open(db).unwrap();
    let key = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
        REMOTE,
    ))
    .unwrap();
    let scope = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
    ))
    .unwrap();
    let operation_id = Uuid::new_v4().to_string();
    let inserted = connection
        .execute(
            "INSERT INTO delivery_operations
                (task_key,scope,remote_task_id,operation_id,revision,mode,step_field,step_ordinal,state,updated_at,ready_proof)
             VALUES (?1,?2,?3,?4,3,'explicit',NULL,0,'rejected',?5,NULL)",
            rusqlite::params![key.as_slice(), scope.as_slice(), REMOTE, operation_id, 1i64],
        )
        .unwrap();
    assert_eq!(inserted, 1);
    expect_error(
        review_local_delivery_edit(
            app_handle(&app),
            edit_review_request(&target, &registration_id, 3, 2),
        )
        .await,
        "delivery.conflict",
    );
    let deleted = connection
        .execute(
            "DELETE FROM delivery_operations WHERE task_key=?1",
            rusqlite::params![key.as_slice()],
        )
        .unwrap();
    assert_eq!(deleted, 1);
    let cleared = connection
        .execute(
            "UPDATE deliveries SET result=NULL, missing_result=1, attachments=NULL,
                snapshot_id=NULL, attachment_bytes=0, confirmation_generation=0,
                defects_confirmed=0, manual_only=0, revision_proof=NULL, edit_generation=0
             WHERE task_key=?1",
            rusqlite::params![key.as_slice()],
        )
        .unwrap();
    assert_eq!(cleared, 1);
    drop(connection);
    expect_error(
        review_local_delivery_edit(
            app_handle(&app),
            edit_review_request(&target, &registration_id, 3, 0),
        )
        .await,
        "delivery.conflict",
    );
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn local_manual_check_roundtrip_hides_verify_operation_and_rejects_conflicts() {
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
    let gateway = FixtureGateway::new(&target, &project, "direct fixture request");
    let erased: Arc<dyn Gateway> = gateway.clone();
    app.manage(erased);
    app.manage(DeliveryTicketStore::default());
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
    let started = json!(started.expect("fail-defects direct run should succeed"));
    assert_eq!(started["delivery"]["revision"], 2);
    assert_eq!(started["delivery"]["conclusion"], "fail");

    let db_path = canonical_delivery_db(&paths);
    let operation_id = Uuid::new_v4().to_string();
    let key = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
        REMOTE,
    ))
    .unwrap();
    let scope = serde_json::to_vec(&(
        &target.scope.origin.server,
        &target.scope.origin.account,
        target.scope.workspace_id.as_str(),
        target.scope.runtime_id.as_str(),
    ))
    .unwrap();
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        let inserted = connection
            .execute(
                "INSERT INTO delivery_operations
                    (task_key,scope,remote_task_id,operation_id,revision,mode,step_field,step_ordinal,state,updated_at,ready_proof)
                 VALUES (?1,?2,?3,?4,2,'automatic',NULL,NULL,'unknown',?5,NULL)",
                rusqlite::params![key.as_slice(), scope.as_slice(), REMOTE, operation_id, 1i64],
            )
            .unwrap();
        assert_eq!(inserted, 1);
    }
    let has_pending_verify = || -> bool {
        let store = DeliveryStore::open(&paths).unwrap();
        let current = || Some(target.scope.clone());
        store
            .pending_submissions(current, PendingCategory::Verify, None)
            .unwrap()
            .items
            .iter()
            .any(|item| item.remote_task_id == REMOTE)
    };
    assert!(has_pending_verify());

    let (events_tx, events_rx) = mpsc::channel();
    app.listen_any(crate::remote::REMOTE_TASKS_UPDATED_EVENT, move |_| {
        let _ = events_tx.send(());
    });
    let request = || manual_check_request(&target, &registration_id, &operation_id, 2, "checked manually");
    gateway.clear_calls();

    let recorded = record_local_manual_check(app_handle(&app), request())
        .await
        .expect("manual check should record");
    let vm = json!(recorded);
    assert_eq!(vm["remoteTaskId"], REMOTE);
    assert_eq!(vm["operationId"], operation_id.as_str());
    assert_eq!(vm["revision"], 2);
    assert_eq!(vm["recorded"], true);
    assert!(!has_pending_verify());
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        let (row_task_key, row_operation_id, row_revision, row_note): (Vec<u8>, String, u64, String) =
            connection
                .query_row(
                    "SELECT task_key, operation_id, revision, note FROM delivery_manual_checks",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .unwrap();
        assert_eq!(row_task_key, key);
        assert_eq!(row_operation_id, operation_id);
        assert_eq!(row_revision, 2);
        assert_eq!(row_note, "checked manually");
        let state: String = connection
            .query_row(
                "SELECT state FROM delivery_operations WHERE task_key=?1",
                rusqlite::params![key.as_slice()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "unknown");
    }

    // Repeating the same operation/revision is idempotent and updates its note.
    let repeated = record_local_manual_check(
        app_handle(&app),
        manual_check_request(
            &target,
            &registration_id,
            &operation_id,
            2,
            "checked again",
        ),
    )
    .await
    .expect("repeat record should succeed");
    assert_eq!(json!(repeated)["recorded"], true);
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        let (count, note): (u64, String) = connection
            .query_row(
                "SELECT COUNT(*), MAX(note) FROM delivery_manual_checks",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(note, "checked again");
    }

    // Wrong operation or revision conflicts; losing live authority maps to
    // authority_unavailable.
    expect_error(
        record_local_manual_check(
            app_handle(&app),
            manual_check_request(
                &target,
                &registration_id,
                &Uuid::new_v4().to_string(),
                2,
                "wrong operation",
            ),
        )
        .await,
        "delivery.conflict",
    );
    expect_error(
        record_local_manual_check(
            app_handle(&app),
            manual_check_request(&target, &registration_id, &operation_id, 1, "wrong revision"),
        )
        .await,
        "delivery.conflict",
    );
    gateway.set_live(false);
    expect_error(
        record_local_manual_check(app_handle(&app), request()).await,
        "delivery.authority_unavailable",
    );
    gateway.set_live(true);

    // A non-verify operation (revise, then proven Ready/continue) conflicts.
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        let updated = connection
            .execute(
                "UPDATE delivery_operations SET state='not_sent' WHERE task_key=?1",
                rusqlite::params![key.as_slice()],
            )
            .unwrap();
        assert_eq!(updated, 1);
    }
    expect_error(
        record_local_manual_check(
            app_handle(&app),
            manual_check_request(&target, &registration_id, &operation_id, 2, "not verify"),
        )
        .await,
        "delivery.conflict",
    );
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        let updated = connection
            .execute(
                "UPDATE delivery_operations
                 SET state='ready', step_field='report', ready_proof=?2
                 WHERE task_key=?1",
                rusqlite::params![key.as_slice(), Some([7_u8; blake3::OUT_LEN])],
            )
            .unwrap();
        assert_eq!(updated, 1);
    }
    expect_error(
        record_local_manual_check(
            app_handle(&app),
            manual_check_request(&target, &registration_id, &operation_id, 2, "proven ready"),
        )
        .await,
        "delivery.conflict",
    );

    // Manual checks never emit updates or call submission transport/resources.
    assert_eq!(events_rx.try_iter().count(), 0);
    let calls = gateway.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|call| *call == "ready" || *call == "live"),
        "{calls:?}"
    );
    assert!(!calls.contains(&"send"), "{calls:?}");
    assert!(!calls.contains(&"upload"), "{calls:?}");
    assert!(!calls.contains(&"create_defect"), "{calls:?}");
}

fn app_handle<R: tauri::Runtime>(app: &tauri::App<R>) -> tauri::AppHandle<R> {
    app.handle().clone()
}
