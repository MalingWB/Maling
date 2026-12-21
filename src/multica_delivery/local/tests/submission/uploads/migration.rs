use super::*;
use PendingCategory::{Continue, Revise, Verify};
use SubmissionState::{Accepted, Intent, NotSent, Rejected, Unknown};

fn assert_no_creation(store: &DeliveryStore) {
    let untouched: bool = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM delivery_operations WHERE step_ordinal IS NOT NULL)
                AND NOT EXISTS(SELECT 1 FROM delivery_defects)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(untouched, "legacy submissions cannot imply defect creation");
}

fn updated_at(store: &DeliveryStore, task: &DeliveryTask) -> i64 {
    store
        .connection()
        .unwrap()
        .query_row(
            "SELECT updated_at FROM delivery_operations WHERE remote_task_id=?1",
            [&task.remote_task_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn v3_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    check_conclusion_upgrade(3);
}

#[test]
fn v4_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    check_conclusion_upgrade(4);
}

#[test]
fn v5_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    check_conclusion_upgrade(5);
}

#[test]
fn v6_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    check_conclusion_upgrade(6);
}

#[test]
fn v7_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    check_conclusion_upgrade(7);
}

fn check_conclusion_upgrade(from: u32) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let contents = b"published before upgrade";
    let (report, version) = publish_report(&store, &task, 0, 0, contents);
    let original = record(&store, &task);
    let mut history = Vec::new();
    for (state, mode, category) in [
        (Intent, Automatic, Some(Verify)),
        (NotSent, Explicit, Some(Revise)),
        (Accepted, Automatic, None),
        (Rejected, Automatic, Some(Revise)),
        (Unknown, Explicit, Some(Verify)),
    ] {
        let mut other = task.clone();
        other.remote_task_id = format!("legacy-{state:?}");
        let (live, revision) = publish(&store, &other, None, PASS);
        let veto = veto_next_commit(&store, false);
        let mut sent = None;
        let result = store.submit(
            command(&other, revision, mode),
            || {
                (state != NotSent || record(&peer, &other).submission.is_none())
                    .then(|| live.clone())
            },
            never_verify,
            never_upload,
            never_create,
            |request| {
                sent = Some(request.operation_id);
                match state {
                    Intent => {
                        // Simulate a lost receipt commit, leaving the original durable intent.
                        veto.store(true, Ordering::SeqCst);
                        SubmissionReply::Accepted
                    }
                    Accepted => SubmissionReply::Accepted,
                    Rejected => SubmissionReply::Rejected,
                    Unknown => SubmissionReply::Unknown,
                    _ => panic!("unexpected transmission for {state:?}"),
                }
            },
        );
        let op = record(&peer, &other).submission.unwrap();
        if state == Intent {
            assert!(matches!(result, Err(StoreError::Sqlite(_))));
            assert!(!veto.load(Ordering::SeqCst));
        } else {
            assert_eq!(result.unwrap(), op);
        }
        assert_eq!(sent, (state != NotSent).then_some(op.operation_id));
        assert_eq!((op.state, op.revision, op.mode), (state, revision, mode));
        assert_eq!(op.step, SubmissionStep::Conclusion);
        history.push((live, op, category, updated_at(&peer, &other)));
    }
    drop(peer);
    restore_legacy(&store, from);
    drop(store);

    let reopened = reopen_upgraded(&paths, contents.len());
    assert_no_creation(&reopened);
    assert_eq!(receipts(&reopened), 0);
    let detail = record(&reopened, &task);
    assert!(!detail.manual_only);
    assert_eq!(detail.revision, version);
    assert_eq!(detail.source, report.source);
    assert_eq!(detail.draft, original.draft);
    assert_eq!(detail.submission, None);
    let file = reopened
        .open_attachment(&task.owner, &task.remote_task_id, version, "report")
        .unwrap();
    assert_eq!(io::read_to_string(file).unwrap().as_bytes(), contents);
    for (live, op, _, timestamp) in &history {
        let detail = record(&reopened, &live.task);
        assert_eq!(detail.draft, Some(parse_delivery_v1(PASS).unwrap()));
        assert_eq!(detail.submission.as_ref(), Some(op));
        assert_eq!(updated_at(&reopened, &live.task), *timestamp);
        assert_eq!(observe(&reopened, live, op.revision), *op);
    }
    let scope = PendingScope {
        origin: task.owner.origin.clone(),
        workspace_id: task.owner.workspace_id.clone(),
        runtime_id: task.owner.runtime_id.clone(),
    };
    for category in [Verify, Revise, Continue] {
        let page = reopened
            .pending_submissions(|| Some(scope.clone()), category, None)
            .unwrap();
        assert!(page.next_cursor.is_none());
        let mut expected: std::collections::BTreeMap<_, _> = history
            .iter()
            .filter(|(_, _, c, _)| *c == Some(category))
            .map(|(live, op, _, time)| (live.task.remote_task_id.as_str(), (op, *time)))
            .collect();
        for item in page.items {
            let (op, time) = expected.remove(item.remote_task_id.as_str()).unwrap();
            assert_eq!(
                (item.submission.unwrap(), item.updated_at),
                (op.clone(), time)
            );
        }
        assert!(expected.is_empty());
    }
    assert_report_uploaded(&reopened, &report, version, contents);
}

fn pause_report(
    store: &DeliveryStore,
    task: &DeliveryTask,
    contents: &[u8],
) -> (SubmissionAuthority, Submission, Uuid) {
    let (live, revision) = publish_report(store, task, 0, 0, contents);
    let id = Uuid::new_v4();
    let valid = Cell::new(true);
    let ready = store
        .submit(
            command(task, revision, Automatic),
            || valid.get().then(|| live.clone()),
            never_verify,
            |request| {
                let reply = consume(request, contents, id);
                valid.set(false);
                reply
            },
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(ready.state, SubmissionState::Ready);
    assert_eq!(ready.revision, revision);
    assert_eq!(ready.step, upload_step("report"));
    (live, ready, id)
}

fn report_facts(
    store: &DeliveryStore,
    contents: &[u8],
) -> (u32, Option<[u8; blake3::OUT_LEN]>, String) {
    assert_eq!(receipts(store), 1);
    store
        .connection()
        .unwrap()
        .query_row(
            "SELECT user_version, o.ready_proof, u.attachment_id
             FROM delivery_operations o JOIN delivery_uploads u
               ON u.task_key=o.task_key AND u.field=o.step_field AND u.revision=o.revision
             CROSS JOIN pragma_user_version
             WHERE u.name='report.html' AND u.bytes=?1 AND u.digest=?2",
            rusqlite::params![contents.len(), blake3::hash(contents).as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn assert_ready_pending(
    store: &DeliveryStore,
    task: &DeliveryTask,
    ready: &Submission,
    timestamp: i64,
    expected: PendingCategory,
) {
    let scope = || {
        Some(PendingScope {
            origin: task.owner.origin.clone(),
            workspace_id: task.owner.workspace_id.clone(),
            runtime_id: task.owner.runtime_id.clone(),
        })
    };
    for category in [Continue, Verify, Revise] {
        let page = store.pending_submissions(scope, category, None).unwrap();
        assert!(page.next_cursor.is_none());
        if category != expected {
            assert!(page.items.is_empty());
            continue;
        }
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.remote_task_id, task.remote_task_id);
        assert_eq!(item.submission.as_ref().unwrap(), ready);
        assert_eq!(item.updated_at, timestamp);
    }
}

#[test]
fn v4_ready_preserves_the_receipt_for_verification_without_reconstructing_authority() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let contents = b"confirmed in v4";
    let (live, ready, id) = pause_report(&store, &task, contents);
    let revision = ready.revision;
    let timestamp = updated_at(&store, &task);
    let lock = blobs(&store)
        .into_iter()
        .find(|p| p.ends_with(files::EXECUTION_LOCK))
        .unwrap();
    let saved = tmp.path().join("saved-lock");
    fs::rename(&lock, &saved).unwrap();
    restore_legacy(&store, 4);
    // The v7 list projection cannot run against a real v4 table (no step_ordinal).
    let category: String = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT category FROM delivery_operations WHERE operation_id=?1 AND updated_at=?2",
            params![ready.operation_id.to_string(), timestamp],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(category, "continue");
    drop(store);

    let reopened = reopen_upgraded(&paths, contents.len());
    let assert_preserved = || {
        assert_no_creation(&reopened);
        assert_eq!(record(&reopened, &task).submission.as_ref(), Some(&ready));
        assert_eq!(
            report_facts(&reopened, contents),
            (MIGRATED_VERSION, None, id.to_string())
        );
        assert_ready_pending(&reopened, &task, &ready, timestamp, Verify);
    };
    assert_preserved();
    assert_eq!(observe(&reopened, &live, revision), ready);
    let assert_denied = || {
        let result = reopened.resume_ready(
            ResumeReadyCommand {
                task: &task,
                expected_revision: revision,
                operation_id: ready.operation_id,
                expected_step: &ready.step,
            },
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        );
        assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
        assert_preserved();
    };
    assert_denied();
    assert!(!lock.try_exists().unwrap());
    // Even with a usable lock, a missing proof cannot be inferred from today's receipts.
    fs::rename(saved, lock).unwrap();
    assert_denied();
}

const PROPOSAL: &[u8] = br#"{"conclusion":"fail","reason":"mismatch","defects":[
    {"title":"wrong total","severity":"major","found_stage":"test"}
]}"#;

#[test]
fn v5_upgrade_never_infers_confirmation_from_a_published_proposal() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    restore_legacy(&store, 5);
    drop(store);

    let reopened = reopen_upgraded(&paths, 0);
    let review = reopened
        .review_defects(&task, revision, || Some(live.clone()))
        .unwrap();
    assert_eq!(
        review.record.draft,
        Some(parse_delivery_v1(PROPOSAL).unwrap())
    );
    assert_eq!(review.record.source, live.source);
    assert_eq!(review.ticket.revision(), revision);
    assert_eq!(review.ticket.generation(), 0);
    assert!(!review.ticket.is_confirmed());
    assert_confirmation_required(&reopened, &live, revision);
}

#[test]
fn v6_upgrade_preserves_revoked_and_reconfirmed_generations_without_creating_defects() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut history = Vec::new();
    for reconfirm in [false, true] {
        let mut other = task.clone();
        other.remote_task_id = format!("legacy-reconfirmed-{reconfirm}");
        let (live, revision) = publish(&store, &other, None, PROPOSAL);
        let claim = || Some(live.clone());
        let review = store.review_defects(&other, revision, claim).unwrap();
        let first = store.confirm_defects(&review.ticket, claim).unwrap();
        let revoked = store.revoke_defect_confirmation(&first, claim).unwrap();
        let current = if reconfirm {
            store.confirm_defects(&revoked, claim).unwrap()
        } else {
            revoked
        };
        assert_eq!(current.generation(), if reconfirm { 3 } else { 2 });
        assert_eq!(current.is_confirmed(), reconfirm);
        history.push((live, first, current));
    }
    restore_legacy(&store, 6);
    drop(store);

    let reopened = reopen_upgraded(&paths, 0);
    for (live, first, expected) in history {
        let claim = || Some(live.clone());
        let revision = expected.revision();
        let review = reopened
            .review_defects(&live.task, revision, claim)
            .unwrap();
        assert_eq!(review.ticket, expected);
        assert_eq!(
            review.record.draft,
            Some(parse_delivery_v1(PROPOSAL).unwrap())
        );
        assert_eq!(review.record.submission, None);
        assert!(matches!(
            reopened.revoke_defect_confirmation(&first, claim),
            Err(StoreError::Conflict)
        ));
        assert_confirmation_required(&reopened, &live, revision);
    }
    assert_no_creation(&reopened);
}

#[test]
fn v5_ready_preserves_the_original_proof_and_can_finish_without_another_upload() {
    check_proven_ready_upgrade(5);
}

#[test]
fn v6_ready_preserves_the_original_proof_and_can_finish_without_another_upload() {
    check_proven_ready_upgrade(6);
}

#[test]
fn v7_ready_preserves_the_original_proof_and_can_finish_without_another_upload() {
    check_proven_ready_upgrade(7);
}

fn check_proven_ready_upgrade(from: u32) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let contents = b"confirmed before upgrade";
    let (live, ready, id) = pause_report(&store, &task, contents);
    let revision = ready.revision;
    let timestamp = updated_at(&store, &task);
    let (_, proof, attachment) = report_facts(&store, contents);
    assert!(proof.is_some());
    assert_eq!(attachment, id.to_string());
    restore_legacy(&store, from);
    assert_eq!(
        report_facts(&store, contents),
        (from, proof, attachment.clone())
    );
    drop(store);

    let reopened = reopen_upgraded(&paths, contents.len());
    assert_no_creation(&reopened);
    assert_eq!(
        report_facts(&reopened, contents),
        (MIGRATED_VERSION, proof, attachment)
    );
    assert_ready_pending(&reopened, &task, &ready, timestamp, Continue);
    assert_eq!(observe(&reopened, &live, revision), ready);
    let verified = Cell::new(false);
    let mut sent = None;
    let completed = reopened
        .resume_ready(
            ResumeReadyCommand {
                task: &task,
                expected_revision: revision,
                operation_id: ready.operation_id,
                expected_step: &ready.step,
            },
            || Some(live.clone()),
            |request| {
                let refs = [ResourceRef::Attachment(id)];
                assert_eq!(request.references, &std::collections::BTreeSet::from(refs));
                verified.set(true);
                Ok(evidence(&task, revision, &refs))
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                sent = Some(request.operation_id);
                assert_eq!(
                    request.delivery.fields().unwrap()["report"],
                    FieldValue::Text(id.to_string())
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(ready.operation_id));
    assert_eq!(
        completed,
        Submission {
            state: Accepted,
            step: SubmissionStep::Conclusion,
            ..ready
        }
    );
    assert_eq!(receipts(&reopened), 1);
}

#[test]
fn v7_creation_ready_keeps_the_original_execution_owner_and_only_creates_the_suffix() {
    for report in [None, Some(Uuid::new_v4())] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, ready, ids) = creation::ready::pause(&store, &task, report, 1);
        let claim = || Some(live.clone());
        let revision = ready.revision;
        let original = store.review_defects(&task, revision, claim).unwrap();
        assert!(original.ticket.is_confirmed());
        let timestamp = updated_at(&store, &task);
        // A snapshot owns its execution lock; only snapshot-free operations own a slot.
        let checkpoint = |db: &DeliveryStore| {
            creation::assert_receipts(db, &task, revision, &ids[..1]);
            assert_eq!(receipts(db), usize::from(report.is_some()));
            db.connection()
                .unwrap()
                .query_row(
                    "SELECT o.ready_proof, d.snapshot_id, r.slot, u.attachment_id
                 FROM delivery_operations o JOIN deliveries d
                   ON d.task_key=o.task_key AND d.revision=o.revision
                 LEFT JOIN delivery_resources r ON r.task_key=o.task_key
                   AND r.id=o.operation_id AND r.kind='execution' AND r.bytes=0
                 LEFT JOIN delivery_uploads u ON u.task_key=o.task_key
                   AND u.revision=o.revision AND u.field='report' AND u.name='report.bin'
                 WHERE o.operation_id=?1",
                    [ready.operation_id.to_string()],
                    |row| {
                        Ok((
                            row.get::<_, [u8; blake3::OUT_LEN]>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<usize>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .unwrap()
        };
        restore_legacy(&store, 7);
        let before = checkpoint(&store);
        let (_, snapshot, slot, attachment) = &before;
        assert_eq!(snapshot.is_some(), report.is_some());
        assert_eq!(slot.is_some(), report.is_none());
        assert_eq!(*attachment, report.map(|id| id.to_string()));
        drop(store);

        let reopened = reopen_upgraded(&paths, report.map_or(0, |_| creation::REPORT.len()));
        assert_eq!(checkpoint(&reopened), before);
        let current = reopened.review_defects(&task, revision, claim).unwrap();
        assert_eq!(current.ticket, original.ticket);
        assert!(!current.record.manual_only);
        assert_eq!(current.record.draft, original.record.draft);
        assert_eq!(current.record.submission.as_ref(), Some(&ready));
        assert_ready_pending(&reopened, &task, &ready, timestamp, Continue);
        assert_eq!(observe(&reopened, &live, revision), ready);

        let refs = match report {
            Some(_) => creation::mixed_refs(report, &ids[..1]),
            None => vec![ResourceRef::Defect(ids[0])],
        };
        let verified = Cell::new(false);
        let mut remaining = Some(ids[1]);
        let mut sent = None;
        let completed = reopened
            .resume_ready(
                creation::resume(&task, &ready),
                claim,
                |request| {
                    assert_eq!(
                        request.references,
                        &std::collections::BTreeSet::from_iter(refs.iter().copied())
                    );
                    verified.set(true);
                    Ok(evidence(&task, revision, &refs))
                },
                never_upload,
                |request| {
                    assert!(verified.get());
                    assert_eq!(
                        (request.operation_id, request.ordinal),
                        (ready.operation_id, 1)
                    );
                    creation::created(request, remaining.take().unwrap())
                },
                |request| {
                    if let Some(id) = report {
                        assert_eq!(request.delivery, &creation::mixed_conclusion(id, &ids));
                    } else {
                        assert!(
                            matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids.as_slice() == ids)
                        );
                    }
                    sent = Some(request.operation_id);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!((remaining, sent), (None, Some(ready.operation_id)));
        assert_eq!(
            completed,
            Submission {
                state: Accepted,
                step: SubmissionStep::Conclusion,
                ..ready
            }
        );
        creation::assert_receipts(&reopened, &task, revision, &ids);
    }
}
