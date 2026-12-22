use super::*;
use crate::multica_delivery::MAX_NEW_DEFECTS;
use ResourceRef::{Attachment, Defect};
use SubmissionState::{Accepted, Intent, Ready, Rejected, Unknown};
use SubmissionStep::{Conclusion, CreateDefect};
use references::evidence;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Instant;
use uuid::Uuid;

mod failures;
pub(super) mod ready;

pub(super) const PAIR: &[u8] =
    br#"{"conclusion":"fail","reason":"mismatch","note":"compare","defects":[
    {"title":"total","severity":"minor","found_stage":"regression"},
    {"title":"total","severity":"blocker","found_stage":"dev"}]}"#;
pub(super) const MIXED_SCHEMA: &[u8] = br#"[{"key":"report","type":"file","required":true},
    {"key":"previous","type":"file"}]"#;
pub(super) const REPORT: &[u8] = b"frozen\0report";

// Deliberately not UUID order. The existing attachment and the last bug share a UUID.
pub(super) fn existing() -> [Uuid; 2] {
    let id = Uuid::parse_str(ID).unwrap();
    [Uuid::from_u128(id.as_u128() + 1), id]
}

pub(super) fn publish_mixed(
    store: &DeliveryStore,
    task: &DeliveryTask,
    previous: u64,
    attempt: u32,
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", attempt);
    let turn = store
        .begin(
            task,
            Some(MIXED_SCHEMA),
            f.source.clone(),
            unedited(previous),
        )
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), REPORT).unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(PAIR).unwrap();
    body["fields"] = json!({"report":{"file":"report.bin"},"previous":ID});
    body["bug_ids"] = json!(existing().map(|id| id.to_string()));
    write_result(&turn, body.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, Some(MIXED_SCHEMA)), revision)
}

pub(super) fn mixed_refs(uploaded: Option<Uuid>, created: &[Uuid]) -> Vec<ResourceRef> {
    let [first, last] = existing();
    let mut refs = vec![Attachment(last), Defect(first), Defect(last)];
    refs.extend(uploaded.map(Attachment));
    refs.extend(created.iter().copied().map(Defect));
    refs
}

pub(super) fn approve(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    revision: u64,
) -> DefectReviewTicket {
    let review = store
        .review_defects(&live.task, revision, || Some(live.clone()))
        .unwrap();
    store
        .confirm_defects(&review.ticket, || Some(live.clone()))
        .unwrap()
}

pub(super) fn approved<'a>(
    task: &'a DeliveryTask,
    ticket: &'a DefectReviewTicket,
) -> SubmissionCommand<'a> {
    SubmissionCommand {
        confirmation: Some(ticket),
        ..command(task, ticket.version(), Explicit)
    }
}

pub(super) fn resume<'a>(task: &'a DeliveryTask, op: &'a Submission) -> ResumeReadyCommand<'a> {
    ResumeReadyCommand {
        task,
        expected_revision: op.revision,
        operation_id: op.operation_id,
        expected_step: &op.step,
    }
}

pub(super) fn upload_report(request: UploadRequest<'_>, attachment_id: Uuid) -> UploadReply {
    assert_eq!((request.field, request.name), ("report", "report.bin"));
    assert_eq!(request.bytes, REPORT.len() as u64);
    let mut bytes = Vec::new();
    request.reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, REPORT);
    UploadReply::Confirmed(UploadConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        field: request.field.to_owned(),
        attachment_id,
    })
}

fn receipt(request: &CreateDefectRequest<'_>, defect_id: Uuid) -> DefectConfirmation {
    DefectConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        ordinal: request.ordinal,
        defect_id,
    }
}

pub(super) fn created(request: CreateDefectRequest<'_>, id: Uuid) -> CreateDefectReply {
    CreateDefectReply::Confirmed(receipt(&request, id))
}

#[track_caller]
pub(super) fn assert_receipts(
    store: &DeliveryStore,
    task: &DeliveryTask,
    revision: u64,
    ids: &[Uuid],
) -> usize {
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let rows = store
        .connection()
        .unwrap()
        .prepare(
            "SELECT ordinal, defect_id FROM delivery_defects
                  WHERE task_key=?1 AND origin_revision=?2 ORDER BY ordinal",
        )
        .unwrap()
        .query_map(params![key, revision], |r| {
            Ok((r.get::<_, usize>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        rows,
        ids.iter()
            .map(Uuid::to_string)
            .enumerate()
            .collect::<Vec<_>>()
    );
    rows.len()
}

pub(super) fn mixed_conclusion(uploaded: Uuid, created: &[Uuid]) -> Delivery {
    Delivery::Fail {
        fields: [
            ("report".into(), FieldValue::Text(uploaded.to_string())),
            ("previous".into(), FieldValue::Text(ID.into())),
        ]
        .into(),
        reason: "mismatch".into(),
        note: Some("compare".into()),
        defects: vec![],
        bug_ids: [existing().as_slice(), created].concat(),
    }
}

#[test]
fn only_an_explicit_current_confirmation_can_start_even_the_read_only_preflight() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_mixed(&store, &task, 0, 0);
    let claim = || Some(live.clone());
    let preview = store.review_defects(&task, revision, claim).unwrap();
    // Only the published snapshot is offline. An invalid ticket must fail before file preflight.
    let snapshot: String = store
        .connection()
        .unwrap()
        .query_row("SELECT snapshot_id FROM deliveries", [], |r| r.get(0))
        .unwrap();
    let dir = store.root.join(format!("snapshot-{snapshot}"));
    let offline = tmp.path().join("offline");
    fs::rename(&dir, &offline).unwrap();
    let denied = |mode, confirmation: Option<&DefectReviewTicket>| {
        let error = store
            .submit(
                SubmissionCommand {
                    confirmation,
                    ..command(&task, unedited(revision), mode)
                },
                claim,
                never_verify,
                never_upload,
                never_create,
                never_send,
            )
            .unwrap_err();
        assert!(!has_operation(&store));
        error
    };
    assert!(matches!(
        denied(Explicit, None),
        StoreError::ConfirmationRequired
    ));
    assert!(matches!(
        denied(Explicit, Some(&preview.ticket)),
        StoreError::ConfirmationRequired | StoreError::Conflict
    ));
    let confirmed = store.confirm_defects(&preview.ticket, claim).unwrap();
    assert!(matches!(
        denied(Explicit, None),
        StoreError::ConfirmationRequired
    ));
    assert!(matches!(
        denied(Automatic, Some(&confirmed)),
        StoreError::ConfirmationRequired
    ));

    // Equal T, revision, generation, schema and author do not make two roots interchangeable.
    let mut other = paths.clone();
    other.user_gold_band_root = paths.user_gold_band_root.with_file_name("other-home");
    let peer = DeliveryStore::open(&other).unwrap();
    let (other_live, other_revision) = publish_mixed(&peer, &task, 0, 0);
    let foreign = approve(&peer, &other_live, other_revision);
    assert_eq!(
        (foreign.revision(), foreign.generation()),
        (revision, confirmed.generation())
    );
    assert!(matches!(
        denied(Explicit, Some(&foreign)),
        StoreError::InvalidSource
            | StoreError::ConfirmationRequired
            | StoreError::Conflict
            | StoreError::InvalidClaim
    ));

    // A different task in this root can have exactly the same version and confirmation counter.
    let mut sibling = task.clone();
    sibling.remote_task_id.push_str("-sibling");
    let (sibling_live, sibling_revision) = publish_mixed(&store, &sibling, 0, 0);
    let sibling_ticket = approve(&store, &sibling_live, sibling_revision);
    assert_eq!(
        (sibling_ticket.revision(), sibling_ticket.generation()),
        (revision, confirmed.generation())
    );
    assert!(matches!(
        denied(Explicit, Some(&sibling_ticket)),
        StoreError::ConfirmationRequired | StoreError::Conflict | StoreError::InvalidClaim
    ));

    let revoked = store.revoke_defect_confirmation(&confirmed, claim).unwrap();
    assert!(matches!(
        denied(Explicit, Some(&confirmed)),
        StoreError::ConfirmationRequired | StoreError::Conflict
    ));
    let current = store.confirm_defects(&revoked, claim).unwrap();
    assert!(matches!(
        denied(Explicit, Some(&confirmed)),
        StoreError::ConfirmationRequired | StoreError::Conflict
    ));
    let after = store.review_defects(&task, revision, claim).unwrap();
    assert_eq!(after.ticket, current);
    assert_eq!(after.record.draft, preview.record.draft);
    assert_receipts(&store, &task, revision, &[]);
    fs::rename(&offline, &dir).unwrap();
    assert!(!dir.join(files::EXECUTION_LOCK).try_exists().unwrap());
}

// The receipt lookup follows opening and checking the frozen files, before remote verification.
const PREFLIGHT_RECEIPT: AuthAction<'static> = AuthAction::Read {
    table_name: "delivery_uploads",
    column_name: "attachment_id",
};

// Only signal from SQLite's authorizer. The caller runs the change on a separate
// connection (or the live claim), never by re-entering the paused Store.
fn race_at_read<A, B: Send>(
    store: &DeliveryStore,
    read: AuthAction<'static>,
    change: impl FnOnce() -> A,
    pending: impl FnOnce() -> B + Send,
) -> (A, B) {
    std::thread::scope(|scope| {
        let (arrived, paused) = mpsc::sync_channel(1);
        let (release, proceed) = mpsc::sync_channel(1);
        let mut gate = Some((arrived, proceed));
        store
            .connection()
            .unwrap()
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if ctx.action == read
                    && let Some((arrived, proceed)) = gate.take()
                    && (arrived.send(()).is_err() || proceed.recv_timeout(WATCHDOG).is_err())
                {
                    return Authorization::Deny;
                }
                Authorization::Allow
            }));
        let worker = scope.spawn(pending);
        paused
            .recv_timeout(WATCHDOG)
            .expect("preflight missed the read gate");
        let changed = change();
        release
            .send(())
            .expect("read gate expired before the change completed");
        (changed, worker.join().unwrap())
    })
}

#[track_caller]
fn assert_preflight_revocation(reconfirm: bool) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_mixed(&store, &task, 0, 0);
    let ticket = approve(&store, &live, revision);
    let claim = || Some(live.clone());
    let mut verifications = 0;
    let (current, result) = race_at_read(
        &store,
        PREFLIGHT_RECEIPT,
        || {
            let revoked = peer.revoke_defect_confirmation(&ticket, claim).unwrap();
            if reconfirm {
                peer.confirm_defects(&revoked, claim).unwrap()
            } else {
                revoked
            }
        },
        || {
            store.submit(
                approved(&task, &ticket),
                claim,
                |_| {
                    verifications += 1;
                    Ok(evidence(&task, revision, &mixed_refs(None, &[])))
                },
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(
        matches!(
            result,
            Err(StoreError::Conflict | StoreError::ConfirmationRequired)
        ),
        "{result:?}"
    );
    assert!(!has_operation(&peer));
    assert_eq!(current.is_confirmed(), reconfirm);
    assert!(current.generation() > ticket.generation());
    assert_eq!(
        peer.review_defects(&task, revision, claim).unwrap().ticket,
        current
    );
    assert_eq!(
        verifications, 0,
        "submit verified with a stale confirmation"
    );
}

#[test]
fn preflight_fence_submit_after_revocation() {
    assert_preflight_revocation(false);
}

#[test]
fn preflight_fence_submit_after_reconfirmation() {
    assert_preflight_revocation(true);
}

#[test]
fn preflight_fence_submit_after_claim_loss() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_mixed(&store, &task, 0, 0);
    let ticket = approve(&store, &live, revision);
    let valid = AtomicBool::new(true);
    let mut verifications = 0;
    let ((), result) = race_at_read(
        &store,
        PREFLIGHT_RECEIPT,
        || valid.store(false, Ordering::SeqCst),
        || {
            store.submit(
                approved(&task, &ticket),
                || valid.load(Ordering::SeqCst).then(|| live.clone()),
                |_| {
                    verifications += 1;
                    Ok(evidence(&task, revision, &mixed_refs(None, &[])))
                },
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
    assert!(!has_operation(&peer));
    assert_eq!(verifications, 0, "submit verified after losing its claim");
}

#[test]
fn revocation_during_verification_fences_the_waiting_submit_even_after_reconfirmation() {
    for reconfirm in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish_mixed(&store, &task, 0, 0);
        let ticket = approve(&store, &live, revision);
        let claim = || Some(live.clone());
        let refs = mixed_refs(None, &[]);
        let mut changed = None;
        let result = store.submit(
            approved(&task, &ticket),
            claim,
            |request| {
                assert_eq!(
                    request.references,
                    &BTreeSet::from_iter(refs.iter().copied())
                );
                let revoked = peer.revoke_defect_confirmation(&ticket, claim).unwrap();
                changed = Some(if reconfirm {
                    peer.confirm_defects(&revoked, claim).unwrap()
                } else {
                    revoked
                });
                Ok(evidence(&task, revision, &refs))
            },
            never_upload,
            never_create,
            never_send,
        );
        assert!(
            matches!(
                result,
                Err(StoreError::ConfirmationRequired | StoreError::Conflict)
            ),
            "{result:?}"
        );
        assert!(!has_operation(&peer));
        assert_eq!(
            peer.review_defects(&task, revision, claim).unwrap().ticket,
            changed.unwrap()
        );
        assert_receipts(&peer, &task, revision, &[]);
    }
}

#[test]
fn mixed_fail_verifies_then_uploads_then_creates_by_ordinal_and_sends_one_resolved_copy() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_mixed(&store, &task, 0, 0);
    let original = record(&store, &task).draft.unwrap();
    let Delivery::Fail { defects, .. } = &original else {
        unreachable!()
    };
    assert_eq!(defects[0].title, defects[1].title);
    assert_ne!(defects[0], defects[1]);
    let ticket = approve(&store, &live, revision);
    let claim = || Some(live.clone());
    let refs = mixed_refs(None, &[]);
    let missing = store.submit(
        approved(&task, &ticket),
        claim,
        |_| Ok(evidence(&task, revision, &refs[..1])),
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(
        missing,
        Err(StoreError::Verification(VerificationError::Unverified))
    ));
    assert!(!has_operation(&peer));

    let report = Uuid::new_v4();
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let verified = Cell::new(false);
    let operation = Cell::new(None);
    let mut count = 0;
    let mut sent = None;
    let op = store
        .submit(
            approved(&task, &ticket),
            claim,
            |request| {
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_eq!(
                    request.references,
                    &BTreeSet::from_iter(refs.iter().copied())
                );
                assert!(!has_operation(&peer));
                verified.set(true);
                Ok(evidence(&task, revision, &refs))
            },
            |request| {
                assert!(verified.get());
                assert_eq!(operation.replace(Some(request.operation_id)), None);
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_receipts(&peer, &task, revision, &[]);
                upload_report(request, report)
            },
            |request| {
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_eq!(Some(request.operation_id), operation.get());
                assert_eq!(request.ordinal, count);
                assert_eq!(request.defect, &defects[count]);
                let intent = observe(&peer, &live, unedited(revision));
                assert_eq!(intent.operation_id, request.operation_id);
                assert_eq!(
                    (intent.mode, intent.state, intent.step),
                    (Explicit, Intent, CreateDefect { ordinal: count })
                );
                assert_receipts(&peer, &task, revision, &ids[..count]);
                let stored: String = peer
                    .connection()
                    .unwrap()
                    .query_row(
                        "SELECT attachment_id FROM delivery_uploads WHERE field='report'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(stored, report.to_string());
                assert!(matches!(
                    peer.revoke_defect_confirmation(&ticket, claim),
                    Err(StoreError::Conflict)
                ));
                let id = ids[count];
                count += 1;
                created(request, id)
            },
            |request| {
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_eq!(Some(request.operation_id), operation.get());
                assert_eq!(request.delivery, &mixed_conclusion(report, &ids));
                assert_receipts(&peer, &task, revision, &ids);
                let intent = observe(&peer, &live, unedited(revision));
                assert_eq!((intent.state, intent.step), (Intent, Conclusion));
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!((count, sent), (2, Some(op.operation_id)));
    assert_eq!((op.state, &op.step), (Accepted, &Conclusion));
    drop((store, peer));
    assert_accepted_after_reopen(&paths, &live, &original, &op);
}

#[test]
fn snapshotless_creation_at_shared_slot_capacity_is_not_sent_or_replayed_and_can_be_replaced() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let producer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let ticket = approve(&store, &live, revision);
    let held: Vec<_> = (0..128)
        .map(|_| producer.begin_materials(&task).unwrap())
        .collect();
    let registrations = || {
        store
            .connection()
            .unwrap()
            .prepare("SELECT slot,id,kind FROM delivery_resources ORDER BY slot")
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, usize>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let occupied = registrations();
    assert_eq!(occupied.len(), held.len());
    let submit = || {
        store.submit(
            approved(&task, &ticket),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
    };
    let error = submit().unwrap_err();
    assert!(
        matches!(error, StoreError::File(FileError::DirectoryCapacity)),
        "{error:?}"
    );
    assert_eq!(registrations(), occupied);
    assert!(held.iter().all(|turn| turn.output.path().is_dir()));
    let unsent = record(&store, &task).submission.unwrap();
    assert_eq!(
        (unsent.revision, unsent.mode, unsent.state),
        (revision, Explicit, SubmissionState::NotSent)
    );
    assert_eq!(unsent.step, CreateDefect { ordinal: 0 });
    assert_receipts(&store, &task, revision, &[]);

    // Capacity is available again. Even the original confirmed command may only observe.
    drop(held);
    assert!(registrations().is_empty());
    assert_eq!(submit().unwrap(), unsent);
    assert!(registrations().is_empty());
    assert_receipts(&store, &task, revision, &[]);

    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store
        .begin(&task, None, retry.source.clone(), unedited(revision))
        .unwrap();
    write_result(&turn, PASS);
    let next = store.promote(turn, &retry.finish()).unwrap();
    assert_eq!(next, revision + 2);
    let replaced = record(&store, &task);
    assert_eq!(replaced.revision, next);
    assert_eq!(replaced.submission, None);
}

#[test]
fn full_twenty_item_batch_needs_no_snapshot_or_per_item_verification() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let items: Vec<_> = (0..MAX_NEW_DEFECTS)
        .map(|i| {
            json!({
                "title":format!("item {i}"), "severity":"major", "found_stage":"test"
            })
        })
        .collect();
    let body = json!({"conclusion":"fail", "reason":"bounds", "defects":items});
    let (live, revision) = publish(&store, &task, None, body.to_string().as_bytes());
    let ticket = approve(&store, &live, revision);
    let ids = [(); MAX_NEW_DEFECTS].map(|_| Uuid::new_v4());
    let mut count = 0;
    let mut operation = None;
    let mut sent = None;
    let mut writer_time = None;
    let start = Instant::now();
    let op = store
        .submit(
            approved(&task, &ticket),
            || Some(live.clone()),
            never_verify,
            never_upload,
            |request| {
                assert_eq!(request.ordinal, count);
                assert_eq!(request.defect.title, format!("item {count}"));
                assert_eq!(
                    *operation.get_or_insert(request.operation_id),
                    request.operation_id
                );
                if count == 0 {
                    let empty: bool = peer
                        .connection()
                        .unwrap()
                        .query_row(
                            "SELECT snapshot_id IS NULL AND attachment_bytes=0 FROM deliveries",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert!(empty);
                    assert!(
                        fs::read_dir(&peer.root).unwrap().all(|e| !e
                            .unwrap()
                            .file_type()
                            .unwrap()
                            .is_dir())
                    );
                    let mut other = task.clone();
                    other.remote_task_id.push_str("-independent");
                    let write = Instant::now();
                    let (_, other_revision) = publish(&peer, &other, None, PASS);
                    writer_time = Some(write.elapsed());
                    assert_eq!(record(&peer, &other).revision, other_revision);
                }
                if count + 1 == MAX_NEW_DEFECTS {
                    assert_eq!(
                        record(&peer, &task).submission.unwrap().step,
                        CreateDefect { ordinal: count }
                    );
                }
                let id = ids[count];
                count += 1;
                created(request, id)
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                if defects.is_empty() && bug_ids.as_slice() == ids)
                );
                sent = Some(request.operation_id);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    let elapsed = start.elapsed();
    assert_eq!(count, 20);
    assert_eq!(
        (operation, sent),
        (Some(op.operation_id), Some(op.operation_id))
    );
    assert_eq!((op.state, op.step), (Accepted, Conclusion));
    drop((store, peer));
    let confirmed = assert_receipts(&DeliveryStore::open(&paths).unwrap(), &task, revision, &ids);
    eprintln!(
        "defect submit: confirmed={confirmed} creates={count} conclusions={} independent_writer={:?} elapsed={elapsed:?} debug_assertions={}",
        usize::from(sent.is_some()),
        writer_time.unwrap(),
        cfg!(debug_assertions)
    );
}
