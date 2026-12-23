use super::*;
use crate::multica_delivery::SchemaError;
use SubmissionMode::{Automatic, Explicit};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

mod confirmation;
mod content_edit;
mod creation;
mod edit;
mod legacy;
mod preview;
pub(super) use legacy::{MIGRATED_VERSION, reopen_upgraded, restore as restore_legacy};
mod references;
mod revision;
mod supplement;
mod uploads;

const WATCHDOG: Duration = Duration::from_secs(5);
const ID: &str = "153154f9-aa5f-49ea-b808-bb495d4614d7";

fn authority(task: &DeliveryTask, f: &DirectFixture, schema: Option<&[u8]>) -> SubmissionAuthority {
    SubmissionAuthority {
        task: task.clone(),
        source: f.source.clone(),
        output_schema: schema.map(<[u8]>::to_vec),
        start_confirmed: true,
    }
}

fn publish(
    store: &DeliveryStore,
    task: &DeliveryTask,
    schema: Option<&[u8]>,
    result: &[u8],
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, schema, f.source.clone(), unedited(0))
        .unwrap();
    write_result(&turn, result);
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, schema), revision)
}

fn command(
    task: &DeliveryTask,
    expected: DeliveryVersion,
    mode: SubmissionMode,
) -> SubmissionCommand<'_> {
    SubmissionCommand {
        task,
        expected,
        mode,
        confirmation: None,
    }
}

fn never_upload(_: UploadRequest<'_>) -> UploadReply {
    panic!("unexpected attachment upload")
}

fn never_create(_: CreateDefectRequest<'_>) -> CreateDefectReply {
    panic!("unexpected defect creation")
}

fn never_verify(_: VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError> {
    panic!("unexpected resource verification")
}

fn never_send(_: SubmissionRequest<'_>) -> SubmissionReply {
    panic!("unexpected delivery transmission")
}

// Only use this global check in fixtures with at most one submitted task.
fn has_operation(store: &DeliveryStore) -> bool {
    store
        .connection()
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_operations)",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[track_caller]
fn assert_denied(
    store: &DeliveryStore,
    task: &DeliveryTask,
    expected: DeliveryVersion,
    live: Option<&SubmissionAuthority>,
) -> StoreError {
    let result = store.submit(
        command(task, expected, Automatic),
        || live.cloned(),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    let error = result.expect_err("unexpected admission");
    assert!(!has_operation(store));
    error
}

#[track_caller]
fn assert_confirmation_required(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) {
    let error = assert_denied(store, &live.task, unedited(revision), Some(live));
    assert!(
        matches!(error, StoreError::ConfirmationRequired),
        "{error:?}"
    );
}

#[track_caller]
fn observe(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    expected: DeliveryVersion,
) -> Submission {
    store
        .submit(
            command(&live.task, expected, Explicit),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap()
}

#[test]
fn v2_upgrade_preserves_the_published_file_and_quota_without_creating_an_intent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
        .unwrap();
    let contents = b"published report";
    fs::write(turn.path().join("files/report.html"), contents).unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let before = record(&store, &task);
    restore_legacy(&store, 2);
    drop(store);

    let reopened = reopen_upgraded(&paths, contents.len());
    assert!(!has_operation(&reopened));
    let after = record(&reopened, &task);
    assert!(!after.manual_only);
    assert_eq!(after.task, task);
    assert_eq!(after.revision, revision);
    assert_eq!(after.source, before.source);
    assert_eq!(after.output_schema, before.output_schema);
    assert_eq!(after.draft, before.draft);
    assert_eq!(after.submission, None);
    let report = reopened
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    assert_eq!(
        std::io::read_to_string(report).unwrap().as_bytes(),
        contents
    );
    let live = authority(&task, &f, Some(REPORT_SCHEMA));
    uploads::assert_report_uploaded(&reopened, &live, revision, contents);
}

#[test]
fn v10_upgrade_creates_manual_check_table_and_preserves_pending_operation() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let submission = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    restore_legacy(&store, 10);
    let has_table = |store: &DeliveryStore| -> bool {
        store
            .connection()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type='table' AND name='delivery_manual_checks')",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(!has_table(&store));
    drop(store);

    let reopened = reopen_upgraded(&paths, 0);
    assert!(has_table(&reopened));
    assert_eq!(record(&reopened, &task).submission, Some(submission));
    let scope = || {
        Some(PendingScope {
            origin: task.owner.origin.clone(),
            workspace_id: task.owner.workspace_id.clone(),
            runtime_id: task.owner.runtime_id.clone(),
        })
    };
    let pending = reopened
        .pending_submissions(scope, PendingCategory::Verify, None)
        .unwrap();
    assert_eq!(pending.items.len(), 1);
    assert_eq!(pending.items[0].remote_task_id, task.remote_task_id);
}

#[test]
fn admission_requires_confirmed_start_exact_schema_and_current_finished_source() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, Some(b"[ ]"), PASS);
    assert_denied(&store, &task, unedited(revision), None);
    let mut unconfirmed = live.clone();
    unconfirmed.start_confirmed = false;
    assert_denied(&store, &task, unedited(revision), Some(&unconfirmed));
    for schema in [None, Some(b"[]".to_vec())] {
        let mut changed = live.clone();
        changed.output_schema = schema;
        assert_denied(&store, &task, unedited(revision), Some(&changed));
    }
    for (prompt, attempt) in [("prompt-1", 1), ("prompt-2", 0)] {
        let other = DirectFixture::new(&task.owner, prompt, attempt);
        let changed = authority(&task, &other, Some(b"[ ]"));
        assert_denied(&store, &task, unedited(revision), Some(&changed));
    }
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(op.state, SubmissionState::Accepted);
}

#[test]
fn both_live_and_requested_task_must_match_the_full_published_binding() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let changes: [fn(&mut DeliveryTask); 13] = [
        |t| t.owner.origin.server = "https://other.test".into(),
        |t| t.owner.origin.account.push('2'),
        |t| t.owner.workspace_id.push('2'),
        |t| t.owner.runtime_id.push('2'),
        |t| t.owner.agent_id.push('2'),
        |t| t.owner.issue_id = Some("issue-2".into()),
        |t| t.owner.project_id.push('2'),
        |t| t.owner.task_uuid = ID.into(),
        |t| t.owner.run_uuid = ID.into(),
        |t| t.remote_task_id.push('2'),
        |t| t.flow_run_id.push('2'),
        |t| t.flow_node_id.push('2'),
        |t| t.flow_round += 1,
    ];
    for change in changes {
        let mut other = live.clone();
        change(&mut other.task);
        assert_denied(&store, &task, unedited(revision), Some(&other));
        assert_denied(&store, &other.task, unedited(revision), Some(&live));
        // Caller and authority agree, but the same lookup key may still name a different binding.
        other.source = DirectFixture::new(&other.task.owner, "prompt-1", 0).source;
        assert_denied(&store, &other.task, unedited(revision), Some(&other));
    }
}

#[test]
fn neither_a_result_on_disk_nor_a_stale_revision_is_a_published_pass() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let live = authority(&task, &f, None);
    assert_denied(&store, &task, unedited(0), Some(&live));
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    let pending = turn.revision();
    write_result(&turn, PASS);
    assert_denied(&store, &task, unedited(pending), Some(&live));
    let revision = store.promote(turn, &f.finish()).unwrap();
    assert!(revision > pending);
    assert!(matches!(
        assert_denied(&store, &task, unedited(pending), Some(&live)),
        StoreError::Conflict
    ));
}

#[test]
fn a_confirmed_missing_result_is_neither_a_draft_nor_a_resumable_operation() {
    use StoreError::{Conflict, NotFound};

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    let revision = store.promote(turn, &f.finish()).unwrap();
    let before = record(&store, &task);
    assert!(before.has_missing_result() && before.draft.is_none());
    assert_eq!(before.version(), unedited(revision));
    let claim = || Some(authority(&task, &f, None));
    assert!(matches!(
        store.review_draft(&task, revision, claim),
        Err(NotFound)
    ));
    assert!(matches!(
        store.review_defects(&task, revision, claim),
        Err(NotFound)
    ));
    for mode in [Automatic, Explicit] {
        let result = store.submit(
            command(&task, before.version(), mode),
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        );
        assert!(matches!(result, Err(NotFound)), "{mode:?}: {result:?}");
    }

    let edit = || EditCommand {
        task: &task,
        expected_revision: revision,
        expected_edit_generation: before.edit_generation,
    };
    assert!(matches!(store.take_over_edit(edit(), claim), Err(Conflict)));
    assert!(matches!(store.retake_edit(edit(), claim), Err(Conflict)));
    let operation_id = uuid::Uuid::new_v4();
    let revise = RevisionCommand {
        task: &task,
        expected_revision: revision,
        operation_id,
    };
    assert!(matches!(
        store.review_revision(revise, claim),
        Err(Conflict)
    ));
    let resume = store.resume_ready(
        ResumeReadyCommand {
            task: &task,
            expected_revision: revision,
            operation_id,
            expected_step: &SubmissionStep::CreateDefect { ordinal: 0 },
        },
        claim,
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(resume, Err(Conflict)), "{resume:?}");
    let after = record(&store, &task);
    assert_eq!(after.version(), before.version());
    assert!(after.has_missing_result() && after.draft.is_none() && !after.manual_only);
    assert!(after.submission.is_none() && !has_operation(&store));
}

fn assert_accepted_after_reopen(
    paths: &GoldBandPaths,
    live: &SubmissionAuthority,
    expected: &Delivery,
    accepted: &Submission,
) {
    let reopened = DeliveryStore::open(paths).unwrap();
    let task = &live.task;
    // Read before any authorization callback or attempted write. Acceptance seals the report,
    // not necessarily the task: a blocked draft keeps its category, reason and owner.
    let detail = record(&reopened, task);
    assert_eq!(detail.task, *task);
    assert_eq!(detail.source, live.source);
    assert_eq!(detail.output_schema, live.output_schema);
    assert_eq!(detail.revision, accepted.revision);
    assert_eq!(detail.draft.as_ref(), Some(expected));
    assert_eq!(detail.submission.as_ref(), Some(accepted));
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    assert!(matches!(
        reopened.begin(
            task,
            live.output_schema.as_deref(),
            retry.source,
            unedited(accepted.revision)
        ),
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        observe(&reopened, live, unedited(accepted.revision)),
        *accepted
    );
}

#[test]
fn file_links_and_an_ordinary_text_uuid_are_sent_verbatim_as_values() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema = br#"[{"key":"report","type":"file","required":true},{"key":"log","type":"file"},
        {"key":"reference","type":"text"},{"key":"total","type":"number"}]"#;
    let report = "https://EXAMPLE.test:443/a%2fb?view=1#result";
    let log = "http://example.test:80/log";
    let result = serde_json::json!({"conclusion":"pass", "note":"release candidate", "fields":{
        "report":report, "log":log, "reference":ID, "total":0
    }});
    let (live, revision) = publish(&store, &task, Some(schema), result.to_string().as_bytes());
    let published = record(&store, &task);
    assert_eq!(published.submission, None);
    let draft = published.draft.unwrap();
    let mut sent = None;
    let op = store
        .submit(
            command(&task, unedited(revision), Explicit),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |request| {
                sent = Some(request.operation_id);
                assert_eq!(request.task, &task);
                assert_eq!(request.revision, revision);
                assert_eq!(request.delivery, &draft);
                let Delivery::Pass { fields, note } = request.delivery else {
                    panic!("expected the published pass draft");
                };
                assert_eq!(note.as_deref(), Some("release candidate"));
                assert_eq!(fields.len(), 4);
                for (field, value) in [("report", report), ("log", log), ("reference", ID)] {
                    assert_eq!(fields[field], FieldValue::Text(value.into()));
                }
                assert_eq!(fields["total"], FieldValue::Number(0.into()));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(op.operation_id));
    assert_eq!(op.operation_id.get_version_num(), 4);
    assert_eq!(op.revision, revision);
    assert_eq!(op.mode, Explicit);
    assert_eq!(op.state, SubmissionState::Accepted);
    drop(store);
    assert_accepted_after_reopen(&paths, &live, &draft, &op);
}

#[test]
fn fail_and_blocked_reports_keep_their_exact_conclusion_and_payload_after_acceptance() {
    let report = "https://EXAMPLE.test:443/report?a=%2F";
    for (result, expected) in [
        (
            serde_json::json!({"conclusion":"fail", "reason":"mismatch", "note":"see totals",
                "fields":{"report":report}}),
            Delivery::Fail {
                fields: [("report".into(), FieldValue::Text(report.into()))].into(),
                note: Some("see totals".into()),
                reason: "mismatch".into(),
                defects: vec![],
                bug_ids: vec![],
            },
        ),
        (
            serde_json::json!({"conclusion":"blocked", "category":"upstream", "reason":"waiting"}),
            Delivery::Blocked {
                category: BlockCategory::Upstream,
                reason: "waiting".into(),
            },
        ),
        (
            serde_json::json!({"conclusion":"blocked", "category":"other", "reason":"no access"}),
            Delivery::Blocked {
                category: BlockCategory::Other,
                reason: "no access".into(),
            },
        ),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        // Both blocked categories omit the report required for a completed task.
        let (live, revision) = publish(
            &store,
            &task,
            Some(REPORT_SCHEMA),
            result.to_string().as_bytes(),
        );
        let mut sent = None;
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                |request| {
                    assert_eq!(request.task, &task);
                    assert_eq!(request.revision, revision);
                    assert_eq!(request.delivery, &expected);
                    sent = Some(request.operation_id);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!(sent, Some(op.operation_id));
        assert_eq!(op.revision, revision);
        assert_eq!(op.mode, Automatic);
        assert_eq!(op.state, SubmissionState::Accepted);
        drop(store);
        assert_accepted_after_reopen(&paths, &live, &expected, &op);
    }
}

#[test]
fn proposed_defects_are_not_stripped_or_sent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let result = serde_json::json!({"conclusion":"fail", "reason":"mismatch", "defects":[
        {"title":"wrong total", "severity":"major", "found_stage":"test"}
    ]});
    let (live, revision) = publish(&store, &task, None, result.to_string().as_bytes());
    let before = record(&store, &task);
    assert_confirmation_required(&store, &live, revision);
    let after = record(&store, &task);
    assert_eq!(after.revision, revision);
    assert_eq!(after.draft, before.draft);
}

#[test]
fn a_published_material_uploads_from_its_own_snapshot_after_reopening() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let set = offer(&store, &task);
    let result = serde_json::json!({"conclusion":"pass", "fields":{
        "report":{"material_id":set.files.attachments[0].field}
    }});
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
        .unwrap()
        .with_materials(set)
        .unwrap();
    write_result(&turn, result.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let live = authority(&task, &f, Some(REPORT_SCHEMA));
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    uploads::assert_report_uploaded(&reopened, &live, revision, b"producer bytes");
}

#[test]
fn damaged_published_result_is_reparsed_and_revalidated_against_the_claim() {
    use serde_json::json;
    for mut result in [
        json!({"conclusion":"pass"}),
        json!({"conclusion":"fail", "reason":"mismatch"}),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let no_fields = result.to_string();
        result["fields"] = json!({"report":"https://example.test/report"});
        let (live, revision) = publish(
            &store,
            &task,
            Some(REPORT_SCHEMA),
            result.to_string().as_bytes(),
        );
        // Fault injection only, after a genuine promotion of this conclusion.
        let damaged = |result: &[u8]| {
            let changed = store
                .connection()
                .unwrap()
                .execute("UPDATE deliveries SET result=?1", [result])
                .unwrap();
            assert_eq!(changed, 1);
            assert_denied(&store, &task, unedited(revision), Some(&live))
        };
        let missing = damaged(no_fields.as_bytes());
        assert!(
            matches!(&missing, StoreError::File(FileError::Schema(SchemaError::MissingField { key })) if key == "report"),
            "{missing:?}"
        );
        result["fields"]["report"] = json!(42);
        let invalid = damaged(result.to_string().as_bytes());
        assert!(
            matches!(&invalid, StoreError::File(FileError::Schema(SchemaError::InvalidField { key })) if key == "report"),
            "{invalid:?}"
        );
        // A last-key-wins JSON map would admit this as a valid pass.
        let duplicate = damaged(br#"{"conclusion":"fail","conclusion":"pass","fields":{"report":"https://example.test/report"}}"#);
        assert!(matches!(duplicate, StoreError::Corrupt), "{duplicate:?}");
    }
}

#[test]
fn submit_exposes_a_contradictory_missing_result_only_to_the_exact_task() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    inject_fault(&store, "UPDATE deliveries SET missing_result=1");

    // The caller and live authority agree in every case, and all share the same lookup key.
    let denied = |claim: &SubmissionAuthority| {
        assert_denied(&store, &claim.task, unedited(revision), Some(claim))
    };
    let mut other = live.clone();
    other.task.owner.agent_id.push('2');
    other.source = DirectFixture::new(&other.task.owner, "prompt-1", 0).source;
    assert!(matches!(denied(&other), StoreError::NotFound));
    let mut next = live.clone();
    next.task.flow_round += 1;
    assert!(matches!(denied(&next), StoreError::InvalidClaim));
    assert!(matches!(denied(&live), StoreError::Corrupt));
}

#[test]
fn a_damaged_operation_is_not_absent_and_only_its_owner_sees_the_error() {
    for damage in [
        "UPDATE delivery_operations SET operation_id='not-a-uuid'",
        "UPDATE delivery_operations SET revision=revision+1",
        "UPDATE deliveries SET result=NULL",
        "UPDATE deliveries SET missing_result=1",
        // Leave only the operation in conflict with an otherwise valid missing result.
        "UPDATE deliveries SET missing_result=1, result=NULL, attachments=NULL,
            snapshot_id=NULL, attachment_bytes=0",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PASS);
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                |_| SubmissionReply::Unknown,
            )
            .unwrap();
        assert_eq!(record(&store, &task).submission, Some(op));

        // Same lookup key, different binding. Even operation corruption must stay private.
        let mut other = task.owner.clone();
        other.issue_id = Some("issue-2".into());
        let hidden = || assert!(store.load(&other, &task.remote_task_id).unwrap().is_none());
        hidden();
        // Fault injection only, after publishing and committing the real operation.
        assert_eq!(store.connection().unwrap().execute(damage, []).unwrap(), 1);
        hidden();
        assert!(
            matches!(
                store.load(&task.owner, &task.remote_task_id),
                Err(StoreError::Corrupt)
            ),
            "{damage}"
        );
        let review = store.review_defects(&task, revision, || Some(live.clone()));
        assert!(
            matches!(review, Err(StoreError::Corrupt)),
            "{damage}: review_defects returned {review:?}"
        );
        assert!(
            matches!(
                store.submit(
                    command(&task, unedited(revision), Explicit),
                    || Some(live.clone()),
                    never_verify,
                    never_upload,
                    never_create,
                    never_send
                ),
                Err(StoreError::Corrupt)
            ),
            "{damage}"
        );
        assert!(has_operation(&store));
    }
}

#[track_caller]
fn assert_oversized_hidden(damage: &str, limit: usize) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    publish(&store, &task, Some(b"[]"), PASS);
    let mut other = task.owner.clone();
    other.issue_id = Some("issue-2".into());

    // Inject an oversized blob after publication. Never print the loaded payload.
    let changed = store
        .connection()
        .unwrap()
        .execute(damage, [limit + 1])
        .unwrap();
    assert_eq!(changed, 1);
    let load = |owner| {
        store
            .load(owner, &task.remote_task_id)
            .map(|row| row.map(|_| ()))
    };
    let own = load(&task.owner);
    assert!(
        matches!(own, Err(StoreError::Corrupt)),
        "{damage}: owner={own:?}"
    );
    let hidden = load(&other);
    assert!(matches!(hidden, Ok(None)), "{damage}: other={hidden:?}");
}

#[test]
fn oversized_result_is_hidden_from_other_owner() {
    assert_oversized_hidden(
        "UPDATE deliveries SET result=zeroblob(?1)",
        crate::multica_delivery::MAX_DELIVERY_BYTES,
    );
}

#[test]
fn oversized_schema_is_hidden_from_other_owner() {
    assert_oversized_hidden(
        "UPDATE deliveries SET output_schema=zeroblob(?1)",
        MAX_SCHEMA_BYTES,
    );
}

#[test]
fn detail_load_uses_one_read_only_statement_with_two_primary_key_lookups() {
    use rusqlite::StatementStatus;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::atomic::AtomicUsize;

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let plan = store
        .connection()
        .unwrap()
        .prepare(&format!("EXPLAIN QUERY PLAN {DELIVERY_DETAIL_SQL}"))
        .unwrap()
        .query_map([&key], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    // Only the one-row VALUES input may be scanned. Keep any unexpected step (including
    // business table scans or a temporary sort) so it fails the two-lookup assertion.
    let lookups: Vec<_> = plan
        .iter()
        .filter(|step| {
            !matches!(
                step.as_str(),
                "CO-ROUTINE requested" | "SCAN CONSTANT ROW" | "SCAN requested"
            )
        })
        .collect();
    let point_lookup = |step: &str, index: &str| {
        step.starts_with("SEARCH ")
            && step.contains(index)
            && step.ends_with("(task_key=?) LEFT-JOIN")
    };
    assert!(
        matches!(lookups.as_slice(), [draft, operation]
        if point_lookup(draft, "sqlite_autoindex_deliveries_1")
        && point_lookup(operation, "sqlite_autoindex_delivery_operations_1")),
        "{plan:?}"
    );

    // Step the production statement to completion; query_row alone would mask extra rows.
    {
        let db = store.connection().unwrap();
        let mut stmt = db.prepare(DELIVERY_DETAIL_SQL).unwrap();
        assert!(stmt.readonly());
        let mut rows = stmt.query([&key]).unwrap();
        assert!(rows.next().unwrap().is_some());
        assert!(rows.next().unwrap().is_none());
        drop(rows);
        assert_eq!(stmt.get_status(StatementStatus::Run), 1);
        assert_eq!(stmt.get_status(StatementStatus::RePrepare), 0);
        assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
        assert_eq!(stmt.get_status(StatementStatus::Sort), 0);
    }

    // SQLite authorizes the outer SELECT and its VALUES input separately at prepare time.
    // These callbacks on the real load are not statement execution counts.
    let select_authorizations = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&select_authorizations);
    store
        .connection()
        .unwrap()
        .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Select => {
                count.fetch_add(1, Ordering::Relaxed);
                Authorization::Allow
            }
            AuthAction::Read {
                table_name: "requested" | "deliveries" | "delivery_operations",
                ..
            } => Authorization::Allow,
            _ => Authorization::Deny,
        }));
    let loaded = record(&store, &task);
    assert!(loaded.draft.is_some());
    assert_eq!(loaded.submission, Some(op));
    assert_eq!(select_authorizations.load(Ordering::Relaxed), 2);
}

// busy_handler takes a function pointer. A thread-local one-shot gate pauses the real
// SQLite waiter after its preflight, not at an assumed live() invocation number.
fn race_for_writer<A, B: Send>(
    leader: &DeliveryStore,
    waiter: &DeliveryStore,
    first: impl FnOnce() -> A,
    queued: impl FnOnce() -> B + Send,
) -> (A, B) {
    thread_local! {
        static GATE: Cell<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> = const { Cell::new(None) };
    }
    let (busy, blocked) = mpsc::channel();
    let (resume, retry) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut db = leader.connection().unwrap();
        let writer = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let worker = scope.spawn(move || {
            GATE.set(Some((busy, retry)));
            waiter
                .connection()
                .unwrap()
                .busy_handler(Some(|_| {
                    GATE.take().is_some_and(|(busy, retry)| {
                        busy.send(()).is_ok() && retry.recv_timeout(WATCHDOG).is_ok()
                    })
                }))
                .unwrap();
            let result = queued();
            waiter
                .connection()
                .unwrap()
                .busy_timeout(store::DB_TIMEOUT)
                .unwrap();
            result
        });
        blocked
            .recv_timeout(WATCHDOG)
            .expect("submission never contended for the writer");
        writer.rollback().unwrap();
        drop(db);
        let winner = first();
        resume.send(()).unwrap();
        (winner, worker.join().unwrap())
    })
}

#[test]
fn automatic_and_explicit_racing_after_preflight_share_one_operation() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let mut sent = None;
    let (winner, observed) = race_for_writer(
        &store,
        &peer,
        || {
            store
                .submit(
                    command(&task, unedited(revision), Automatic),
                    || Some(live.clone()),
                    never_verify,
                    never_upload,
                    never_create,
                    |request| {
                        sent = Some(request.operation_id);
                        SubmissionReply::Accepted
                    },
                )
                .unwrap()
        },
        || observe(&peer, &live, unedited(revision)),
    );
    assert_eq!(sent, Some(winner.operation_id));
    assert_eq!(winner.mode, Automatic);
    assert_eq!(winner.state, SubmissionState::Accepted);
    assert_eq!(observed, winner);
}

#[test]
fn replacement_winning_the_writer_fences_a_previously_read_pass() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let (latest, stale) = race_for_writer(
        &peer,
        &store,
        || {
            let turn = peer
                .begin(&task, None, retry.source.clone(), unedited(revision))
                .unwrap();
            write_result(&turn, PASS);
            peer.promote(turn, &retry.finish()).unwrap()
        },
        || {
            store.submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(matches!(stale, Err(StoreError::Conflict)), "{stale:?}");
    assert!(!has_operation(&store));
    assert!(latest > revision);
    let current = record(&store, &task);
    assert_eq!(current.revision, latest);
    assert_eq!(current.source, retry.source);
}

#[test]
fn losing_authority_while_waiting_for_the_writer_leaves_no_intent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let valid = AtomicBool::new(true);
    let mut saw_revocation = false;
    let (_, result) = race_for_writer(
        &peer,
        &store,
        || valid.store(false, Ordering::SeqCst),
        || {
            store.submit(
                command(&task, unedited(revision), Automatic),
                || {
                    if valid.load(Ordering::SeqCst) {
                        Some(live.clone())
                    } else {
                        saw_revocation = true;
                        None
                    }
                },
                never_verify,
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(saw_revocation);
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
    assert!(!has_operation(&peer));
}

#[test]
fn transport_releases_the_connection_and_writer_but_the_intent_fences_replacement() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let mut sent = None;
    // The scope outlives submit so a failed watchdog can unwind and release a held mutex.
    let accepted = std::thread::scope(|scope| {
        let store = &store;
        let task = &task;
        store.submit(
            command(task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |request| {
                sent = Some(request.operation_id);
                let (tx, rx) = mpsc::channel();
                scope.spawn(move || {
                    let _ = tx.send(store.begin_materials(task));
                });
                drop(
                    rx.recv_timeout(WATCHDOG)
                        .expect("transport held its connection")
                        .unwrap(),
                );
                let reopened = DeliveryStore::open(&paths).unwrap();
                let detail = record(&reopened, task);
                assert_eq!(detail.draft.as_ref(), Some(request.delivery));
                let intent = observe(&reopened, &live, unedited(revision));
                assert_eq!(detail.submission.as_ref(), Some(&intent));
                assert_eq!(intent.operation_id, request.operation_id);
                assert_eq!(intent.revision, revision);
                assert_eq!(intent.mode, Automatic);
                assert_eq!(intent.state, SubmissionState::Intent);
                assert!(
                    reopened
                        .begin(task, None, retry.source.clone(), unedited(revision))
                        .is_err()
                );
                assert_eq!(observe(&reopened, &live, unedited(revision)), intent);
                SubmissionReply::Accepted
            },
        )
    })
    .unwrap();
    assert_eq!(sent, Some(accepted.operation_id));
    assert_eq!(accepted.state, SubmissionState::Accepted);
}

fn assert_replaceable(store: &DeliveryStore, live: &SubmissionAuthority, previous: Submission) {
    let task = &live.task;
    let revision = previous.revision;
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let original = record(store, task);
    assert_eq!(original.revision, revision);
    assert!(original.draft.is_some());
    assert_eq!(original.submission.as_ref(), Some(&previous));
    assert_eq!(observe(store, live, unedited(revision)), previous);
    assert!(
        store
            .begin(task, None, retry.source.clone(), unedited(revision - 1))
            .is_err()
    );
    // Abort after staging, when both the draft change and the operation deletion must roll back.
    let aborted = store.begin_checked(
        task,
        None,
        retry.source.clone(),
        unedited(revision),
        |_staged| Err(StoreError::Unavailable),
    );
    assert!(matches!(aborted, Err(StoreError::Unavailable)));
    let restored = record(store, task);
    assert_eq!(restored.revision, revision);
    assert_eq!(restored.source, original.source);
    assert_eq!(restored.draft, original.draft);
    assert_eq!(restored.submission, original.submission);
    assert_eq!(observe(store, live, unedited(revision)), previous);

    let next = store
        .begin(task, None, retry.source.clone(), unedited(revision))
        .unwrap();
    assert!(!has_operation(store));
    let pending = record(store, task);
    assert_eq!(pending.revision, next.revision());
    assert_eq!(pending.draft, None);
    assert_eq!(pending.submission, None);
    write_result(&next, br#"{"conclusion":"pass","note":"replacement"}"#);
    let latest = store.promote(next, &retry.finish()).unwrap();
    assert!(latest > revision);
    let replacement = record(store, task);
    assert_eq!(replacement.revision, latest);
    assert_eq!(replacement.submission, None);
    assert_denied(store, task, unedited(revision), Some(live));
    let mut sent = None;
    let fresh = store
        .submit(
            command(task, unedited(latest), Explicit),
            || Some(authority(task, &retry, None)),
            never_verify,
            never_upload,
            never_create,
            |request| {
                assert_eq!(request.revision, latest);
                assert_eq!(Some(request.delivery), replacement.draft.as_ref());
                assert!(matches!(request.delivery, Delivery::Pass { note: Some(note), .. } if note == "replacement"));
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(fresh.operation_id));
    assert_ne!(fresh.operation_id, previous.operation_id);
    assert_eq!(fresh.revision, latest);
    assert_eq!(fresh.state, SubmissionState::Accepted);
    assert_eq!(record(store, task).submission, Some(fresh));
}

#[test]
fn authority_lost_after_durable_intent_is_not_sent_and_only_a_new_revision_can_send() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || (!has_operation(&peer)).then(|| live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(op.state, SubmissionState::NotSent);
    assert_eq!(op.revision, revision);
    assert_replaceable(&peer, &live, op);
}

#[test]
fn confirmed_rejection_survives_reopen_and_allows_only_atomic_replacement() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let mut sent = None;
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |request| {
                sent = Some(request.operation_id);
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    assert_eq!(sent, Some(op.operation_id));
    assert_eq!(op.state, SubmissionState::Rejected);
    assert_eq!(op.revision, revision);
    drop(store);
    assert_replaceable(&DeliveryStore::open(&paths).unwrap(), &live, op);
}

#[test]
fn accepted_and_unknown_remain_bound_after_loss_of_authority_in_transport() {
    for (reply, state) in [
        (SubmissionReply::Accepted, SubmissionState::Accepted),
        (SubmissionReply::Unknown, SubmissionState::Unknown),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PASS);
        let sent = Cell::new(None);
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || sent.get().is_none().then(|| live.clone()),
                never_verify,
                never_upload,
                never_create,
                |request| {
                    sent.set(Some(request.operation_id));
                    reply
                },
            )
            .unwrap();
        assert_eq!(sent.get(), Some(op.operation_id));
        assert_eq!(op.state, state);
        drop(store);
        let reopened = DeliveryStore::open(&paths).unwrap();
        let detail = record(&reopened, &task);
        assert_eq!(detail.submission.as_ref(), Some(&op));
        assert_eq!(detail.revision, revision);
        assert!(matches!(detail.draft, Some(Delivery::Pass { .. })));
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        assert!(
            reopened
                .begin(&task, None, retry.source, unedited(revision))
                .is_err()
        );
        assert_eq!(record(&reopened, &task).revision, revision);
        assert_eq!(observe(&reopened, &live, unedited(revision)), op);
    }
}

// Returning true vetoes an actual SQLite COMMIT. Arm by phase, not commit count.
fn veto_next_commit(store: &DeliveryStore, armed: bool) -> Arc<AtomicBool> {
    let veto = Arc::new(AtomicBool::new(armed));
    let hook = veto.clone();
    store
        .connection()
        .unwrap()
        .commit_hook(Some(move || hook.swap(false, Ordering::SeqCst)));
    veto
}

#[test]
fn failed_intent_commit_never_reaches_transport() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let veto = veto_next_commit(&store, true);
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || Some(live.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(!veto.load(Ordering::SeqCst));
    assert!(result.is_err());
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert!(!has_operation(&reopened));
    let detail = record(&reopened, &task);
    assert_eq!(detail.revision, revision);
    assert_eq!(detail.submission, None);
}

fn assert_unresolved(
    paths: &GoldBandPaths,
    live: &SubmissionAuthority,
    revision: u64,
    sent: uuid::Uuid,
) {
    let reopened = DeliveryStore::open(paths).unwrap();
    let detail = record(&reopened, &live.task);
    let op = observe(&reopened, live, unedited(revision));
    assert_eq!(detail.submission.as_ref(), Some(&op));
    assert_eq!(op.operation_id, sent);
    assert_eq!(op.revision, revision);
    assert_eq!(op.mode, Automatic);
    assert_eq!(op.state, SubmissionState::Intent);
    let retry = DirectFixture::new(&live.task.owner, "prompt-1", 1);
    assert!(
        reopened
            .begin(&live.task, None, retry.source, unedited(revision))
            .is_err()
    );
    assert_eq!(observe(&reopened, live, unedited(revision)), op);
}

#[test]
fn failed_receipt_commit_cannot_report_acceptance_or_replay_on_reopen() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let veto = veto_next_commit(&store, false);
    let mut sent = None;
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || Some(live.clone()),
        never_verify,
        never_upload,
        never_create,
        |request| {
            sent = Some(request.operation_id);
            veto.store(true, Ordering::SeqCst);
            SubmissionReply::Accepted
        },
    );
    assert!(result.is_err());
    assert!(!veto.load(Ordering::SeqCst));
    drop(store);
    assert_unresolved(&paths, &live, revision, sent.unwrap());
}

#[test]
fn interruption_inside_transport_leaves_only_the_original_intent_on_restart() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |request| std::panic::panic_any(request.operation_id),
        )
    }))
    .expect_err("transport interruption was swallowed");
    let sent = *interrupted
        .downcast::<uuid::Uuid>()
        .expect("unrelated panic");
    drop(store);
    assert_unresolved(&paths, &live, revision, sent);
}

// Inject inconsistent identities only after the normal publication and receipt commits.
fn publish_with_reply(
    store: &DeliveryStore,
    task: &DeliveryTask,
    reply: SubmissionReply,
) -> (SubmissionAuthority, Submission) {
    let (live, revision) = publish(store, task, None, PASS);
    let op = store
        .submit(
            command(task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            |_| reply,
        )
        .unwrap();
    assert_eq!(op.revision, revision);
    (live, op)
}

#[track_caller]
fn assert_corrupt_binding(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) {
    let task = &live.task;
    let detail = store.load(&task.owner, &task.remote_task_id);
    let repeated = store.submit(
        command(task, unedited(revision), Explicit),
        || Some(live.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(
        matches!(detail, Err(StoreError::Corrupt)) && matches!(repeated, Err(StoreError::Corrupt)),
        "load={detail:?}, submit={repeated:?}"
    );
    assert!(has_operation(store));
}

fn assert_displaced_receipt(change: fn(&mut DeliveryTask)) {
    let (_tmp, paths, a) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut b = a.clone();
    change(&mut b);
    let (live_b, revision) = publish(&store, &b, None, br#"{"conclusion":"pass","note":"B"}"#);
    let (_, accepted) = publish_with_reply(&store, &a, SubmissionReply::Accepted);
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(accepted.revision, revision);
    assert_eq!(record(&store, &b).submission, None);
    // Only move the key. The receipt still projects A's original scope and remote ID.
    let key = store::key(&b.owner, &b.remote_task_id).unwrap();
    let changed = store
        .connection()
        .unwrap()
        .execute("UPDATE delivery_operations SET task_key=?1", [&key])
        .unwrap();
    assert_eq!(changed, 1);
    assert_corrupt_binding(&store, &live_b, revision);
}

#[test]
fn inconsistent_task_key_cannot_transfer_acceptance_to_a_peer_task() {
    assert_displaced_receipt(|b| b.remote_task_id = "remote-2".into());
}

#[test]
fn inconsistent_task_key_cannot_transfer_acceptance_to_another_account_with_the_same_id() {
    assert_displaced_receipt(|b| b.owner.origin.account = "other@test".into());
}

#[track_caller]
fn inject_fault(store: &DeliveryStore, sql: &str) {
    assert_eq!(store.connection().unwrap().execute(sql, []).unwrap(), 1);
}

#[test]
fn inconsistent_non_utf8_remote_id_stays_hidden_from_a_different_owner() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, op) = publish_with_reply(&store, &task, SubmissionReply::Accepted);
    inject_fault(
        &store,
        "UPDATE delivery_operations SET remote_task_id=CAST(X'FF' AS TEXT)",
    );
    let mut other = task.owner.clone();
    other.agent_id.push('2'); // Same key, not the owner of the delivery.
    assert!(store.load(&other, &task.remote_task_id).unwrap().is_none());
    assert_corrupt_binding(&store, &live, op.revision);
}

#[test]
fn inconsistent_orphaned_unknown_is_not_a_missing_task() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    assert!(
        store
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .is_none()
    );
    let (live, op) = publish_with_reply(&store, &task, SubmissionReply::Unknown);
    assert_eq!(op.state, SubmissionState::Unknown);
    inject_fault(&store, "DELETE FROM deliveries");
    assert!(has_operation(&store));
    assert_corrupt_binding(&store, &live, op.revision);
}

const WRONG_REMOTE_ID: &str = "UPDATE delivery_operations SET remote_task_id='remote-2'";

#[test]
fn inconsistent_projection_after_preflight_is_rechecked_by_the_writer() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, op) = publish_with_reply(&store, &task, SubmissionReply::Accepted);
    let (_, result) = race_for_writer(
        &peer,
        &store,
        || inject_fault(&peer, WRONG_REMOTE_ID),
        || {
            store.submit(
                command(&task, unedited(op.revision), Explicit),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
}

#[track_caller]
fn assert_replacement_preserves_operation(
    store: &DeliveryStore,
    task: &DeliveryTask,
    op: &Submission,
) {
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let error = store
        .begin(task, None, retry.source, unedited(op.revision))
        .err();
    let retained: bool = store.connection().unwrap().query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_operations WHERE operation_id=?1 AND revision=?2)",
        params![op.operation_id.to_string(), op.revision], |row| row.get(0),
    ).unwrap();
    assert!(
        matches!(error, Some(StoreError::Corrupt | StoreError::Conflict)) && retained,
        "begin error={error:?}, operation retained={retained}"
    );
}

#[test]
fn inconsistent_rejected_receipt_cannot_be_erased_by_replacement() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, op) = publish_with_reply(&store, &task, SubmissionReply::Rejected);
    assert_eq!(op.state, SubmissionState::Rejected);
    inject_fault(&store, WRONG_REMOTE_ID);
    assert_replacement_preserves_operation(&store, &task, &op);
}

#[test]
fn inconsistent_unsent_operation_cannot_be_erased_by_replacement() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || (!has_operation(&peer)).then(|| live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(op.state, SubmissionState::NotSent);
    inject_fault(&store, "UPDATE delivery_operations SET scope=X'00'");
    assert_replacement_preserves_operation(&store, &task, &op);
}
