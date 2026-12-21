use super::*;
use crate::multica_delivery::SchemaError;
use SubmissionMode::{Automatic, Explicit};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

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
    let turn = store.begin(task, schema, f.source.clone(), 0).unwrap();
    write_result(&turn, result);
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, schema), revision)
}

fn never_send(_: PassRequest<'_>) -> SubmissionReply {
    panic!("unexpected pass transmission")
}

// Each isolated database in this module has at most one submitted task.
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
    revision: u64,
    live: Option<&SubmissionAuthority>,
) -> StoreError {
    let result = store.submit_pass(task, revision, Automatic, || live.cloned(), never_send);
    let error = result.expect_err("unexpected admission");
    assert!(!has_operation(store));
    error
}

#[track_caller]
fn assert_unsupported(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) {
    let error = assert_denied(store, &live.task, revision, Some(live));
    assert!(
        matches!(error, StoreError::UnsupportedSubmission),
        "{error:?}"
    );
}

#[track_caller]
fn observe(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) -> Submission {
    store
        .submit_pass(
            &live.task,
            revision,
            Explicit,
            || Some(live.clone()),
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
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    let contents = b"published report";
    fs::write(turn.path().join("files/report.html"), contents).unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let before = record(&store, &task);
    store
        .connection()
        .unwrap()
        .execute_batch("DROP TABLE delivery_operations; PRAGMA user_version=2;")
        .unwrap();
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let (version, used): (u32, usize) = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT user_version, used FROM pragma_user_version, quota",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((version, used), (3, contents.len()));
    assert!(!has_operation(&reopened));
    let after = record(&reopened, &task);
    assert_eq!(after.task, task);
    assert_eq!(after.revision, revision);
    assert_eq!(after.source, before.source);
    assert_eq!(after.output_schema, before.output_schema);
    assert_eq!(after.draft, before.draft);
    let report = reopened
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    assert_eq!(
        std::io::read_to_string(report).unwrap().as_bytes(),
        contents
    );
    let live = authority(&task, &f, Some(REPORT_SCHEMA));
    assert_unsupported(&reopened, &live, revision);
}

#[test]
fn admission_requires_confirmed_start_exact_schema_and_current_finished_source() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, Some(b"[ ]"), PASS);
    assert_denied(&store, &task, revision, None);
    let mut unconfirmed = live.clone();
    unconfirmed.start_confirmed = false;
    assert_denied(&store, &task, revision, Some(&unconfirmed));
    for schema in [None, Some(b"[]".to_vec())] {
        let mut changed = live.clone();
        changed.output_schema = schema;
        assert_denied(&store, &task, revision, Some(&changed));
    }
    for (prompt, attempt) in [("prompt-1", 1), ("prompt-2", 0)] {
        let other = DirectFixture::new(&task.owner, prompt, attempt);
        let changed = authority(&task, &other, Some(b"[ ]"));
        assert_denied(&store, &task, revision, Some(&changed));
    }
    let op = store
        .submit_pass(
            &task,
            revision,
            Automatic,
            || Some(live.clone()),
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
        assert_denied(&store, &task, revision, Some(&other));
        assert_denied(&store, &other.task, revision, Some(&live));
        // Caller and authority agree, but the same lookup key may still name a different binding.
        other.source = DirectFixture::new(&other.task.owner, "prompt-1", 0).source;
        assert_denied(&store, &other.task, revision, Some(&other));
    }
}

#[test]
fn neither_a_result_on_disk_nor_a_stale_revision_is_a_published_pass() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let live = authority(&task, &f, None);
    assert_denied(&store, &task, 0, Some(&live));
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    let pending = turn.revision();
    write_result(&turn, PASS);
    assert_denied(&store, &task, pending, Some(&live));
    let revision = store.promote(turn, &f.finish()).unwrap();
    assert!(revision > pending);
    assert_denied(&store, &task, pending, Some(&live));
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
    let mut sent = None;
    let op = store
        .submit_pass(
            &task,
            revision,
            Explicit,
            || Some(live.clone()),
            |request| {
                sent = Some(request.operation_id);
                assert_eq!(request.task, &task);
                assert_eq!(request.revision, revision);
                assert_eq!(request.note, Some("release candidate"));
                assert_eq!(request.fields.len(), 4);
                for (field, value) in [("report", report), ("log", log), ("reference", ID)] {
                    assert_eq!(request.fields[field], FieldValue::Text(value.into()));
                }
                assert_eq!(request.fields["total"], FieldValue::Number(0.into()));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(op.operation_id));
    assert_eq!(op.operation_id.get_version_num(), 4);
    assert_eq!(op.revision, revision);
    assert_eq!(op.mode, Explicit);
    assert_eq!(op.state, SubmissionState::Accepted);
}

#[test]
fn file_uuid_is_valid_but_requires_attachment_verification() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let attachment = serde_json::json!({"conclusion":"pass", "fields":{"report":ID}}).to_string();
    let (live, revision) = publish(&store, &task, Some(REPORT_SCHEMA), attachment.as_bytes());
    assert_unsupported(&store, &live, revision);
}

#[test]
fn fail_and_blocked_drafts_are_unsupported_even_without_attachments() {
    for result in [
        br#"{"conclusion":"fail","reason":"mismatch"}"#.as_slice(),
        br#"{"conclusion":"blocked","category":"upstream","reason":"waiting"}"#,
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, result);
        assert_unsupported(&store, &live, revision);
    }
}

#[test]
fn a_published_material_is_not_a_remote_file_value() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let set = offer(&store, &task);
    let result = serde_json::json!({"conclusion":"pass", "fields":{
        "report":{"material_id":set.files.attachments[0].field}
    }});
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap()
        .with_materials(set)
        .unwrap();
    write_result(&turn, result.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let live = authority(&task, &f, Some(REPORT_SCHEMA));
    assert_unsupported(&store, &live, revision);
}

#[test]
fn damaged_published_result_is_reparsed_and_revalidated_against_the_claim() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(
        &store,
        &task,
        Some(REPORT_SCHEMA),
        br#"{"conclusion":"pass","fields":{"report":"https://example.test/report"}}"#,
    );
    // Fault injection only, after a genuine promotion.
    let damaged = |result: &[u8]| {
        let changed = store
            .connection()
            .unwrap()
            .execute("UPDATE deliveries SET result=?1", [result])
            .unwrap();
        assert_eq!(changed, 1);
        assert_denied(&store, &task, revision, Some(&live))
    };
    let missing = damaged(PASS);
    assert!(
        matches!(&missing, StoreError::File(FileError::Schema(SchemaError::MissingField { key })) if key == "report"),
        "{missing:?}"
    );
    let invalid = damaged(br#"{"conclusion":"pass","fields":{"report":42}}"#);
    assert!(
        matches!(&invalid, StoreError::File(FileError::Schema(SchemaError::InvalidField { key })) if key == "report"),
        "{invalid:?}"
    );
    // A last-key-wins JSON map would admit this as a valid pass.
    let duplicate = damaged(br#"{"conclusion":"fail","conclusion":"pass","fields":{"report":"https://example.test/report"}}"#);
    assert!(matches!(duplicate, StoreError::Corrupt), "{duplicate:?}");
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
                .submit_pass(
                    &task,
                    revision,
                    Automatic,
                    || Some(live.clone()),
                    |request| {
                        sent = Some(request.operation_id);
                        SubmissionReply::Accepted
                    },
                )
                .unwrap()
        },
        || observe(&peer, &live, revision),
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
                .begin(&task, None, retry.source.clone(), revision)
                .unwrap();
            write_result(&turn, PASS);
            peer.promote(turn, &retry.finish()).unwrap()
        },
        || {
            store.submit_pass(
                &task,
                revision,
                Automatic,
                || Some(live.clone()),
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
            store.submit_pass(
                &task,
                revision,
                Automatic,
                || {
                    if valid.load(Ordering::SeqCst) {
                        Some(live.clone())
                    } else {
                        saw_revocation = true;
                        None
                    }
                },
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
    // The scope outlives submit_pass so a failed watchdog can unwind and release a held mutex.
    let accepted = std::thread::scope(|scope| {
        let store = &store;
        let task = &task;
        store.submit_pass(
            task,
            revision,
            Automatic,
            || Some(live.clone()),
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
                let intent = observe(&reopened, &live, revision);
                assert_eq!(intent.operation_id, request.operation_id);
                assert_eq!(intent.revision, revision);
                assert_eq!(intent.mode, Automatic);
                assert_eq!(intent.state, SubmissionState::Intent);
                assert!(
                    reopened
                        .begin(task, None, retry.source.clone(), revision)
                        .is_err()
                );
                assert_eq!(observe(&reopened, &live, revision), intent);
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
    assert_eq!(observe(store, live, revision), previous);
    assert!(
        store
            .begin(task, None, retry.source.clone(), revision - 1)
            .is_err()
    );
    // Abort after staging, when both the draft change and the operation deletion must roll back.
    let aborted = store.begin_checked(task, None, retry.source.clone(), revision, |_staged| {
        Err(StoreError::Unavailable)
    });
    assert!(matches!(aborted, Err(StoreError::Unavailable)));
    assert_eq!(record(store, task).revision, revision);
    assert_eq!(observe(store, live, revision), previous);

    let next = store
        .begin(task, None, retry.source.clone(), revision)
        .unwrap();
    assert!(!has_operation(store));
    write_result(&next, br#"{"conclusion":"pass","note":"replacement"}"#);
    let latest = store.promote(next, &retry.finish()).unwrap();
    assert!(latest > revision);
    assert_denied(store, task, revision, Some(live));
    let mut sent = None;
    let fresh = store
        .submit_pass(
            task,
            latest,
            Explicit,
            || Some(authority(task, &retry, None)),
            |request| {
                assert_eq!(request.revision, latest);
                assert_eq!(request.note, Some("replacement"));
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(fresh.operation_id));
    assert_ne!(fresh.operation_id, previous.operation_id);
    assert_eq!(fresh.revision, latest);
    assert_eq!(fresh.state, SubmissionState::Accepted);
}

#[test]
fn authority_lost_after_durable_intent_is_not_sent_and_only_a_new_revision_can_send() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let op = store
        .submit_pass(
            &task,
            revision,
            Automatic,
            || (!has_operation(&peer)).then(|| live.clone()),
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
        .submit_pass(
            &task,
            revision,
            Automatic,
            || Some(live.clone()),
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
            .submit_pass(
                &task,
                revision,
                Automatic,
                || sent.get().is_none().then(|| live.clone()),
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
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        assert!(reopened.begin(&task, None, retry.source, revision).is_err());
        assert_eq!(record(&reopened, &task).revision, revision);
        assert_eq!(observe(&reopened, &live, revision), op);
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
    let result = store.submit_pass(
        &task,
        revision,
        Automatic,
        || Some(live.clone()),
        never_send,
    );
    assert!(!veto.load(Ordering::SeqCst));
    assert!(result.is_err());
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert!(!has_operation(&reopened));
    assert_eq!(record(&reopened, &task).revision, revision);
}

fn assert_unresolved(
    paths: &GoldBandPaths,
    live: &SubmissionAuthority,
    revision: u64,
    sent: uuid::Uuid,
) {
    let reopened = DeliveryStore::open(paths).unwrap();
    let op = observe(&reopened, live, revision);
    assert_eq!(op.operation_id, sent);
    assert_eq!(op.revision, revision);
    assert_eq!(op.mode, Automatic);
    assert_eq!(op.state, SubmissionState::Intent);
    let retry = DirectFixture::new(&live.task.owner, "prompt-1", 1);
    assert!(
        reopened
            .begin(&live.task, None, retry.source, revision)
            .is_err()
    );
    assert_eq!(observe(&reopened, live, revision), op);
}

#[test]
fn failed_receipt_commit_cannot_report_acceptance_or_replay_on_reopen() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let veto = veto_next_commit(&store, false);
    let mut sent = None;
    let result = store.submit_pass(
        &task,
        revision,
        Automatic,
        || Some(live.clone()),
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
        store.submit_pass(
            &task,
            revision,
            Automatic,
            || Some(live.clone()),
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
