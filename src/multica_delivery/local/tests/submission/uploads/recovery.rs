use super::*;
use SubmissionState::{Accepted, Intent, NotSent, Ready, Rejected, Unknown};

fn assert_frozen(store: &DeliveryStore, live: &SubmissionAuthority, op: &Submission) {
    let task = &live.task;
    let detail = record(store, task);
    assert_eq!(detail.submission.as_ref(), Some(op));
    assert_eq!(detail.revision, op.revision);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    assert!(matches!(
        store.begin(
            task,
            live.output_schema.as_deref(),
            retry.source,
            unedited(op.revision)
        ),
        Err(StoreError::Conflict)
    ));
    assert_eq!(observe(store, live, unedited(op.revision)), *op);
    assert_eq!(record(store, task).draft, detail.draft);
}

#[test]
fn an_unproven_upload_never_becomes_a_receipt_or_a_replaceable_rejection() {
    for fault in [
        "lost",
        "unread",
        "short",
        "task",
        "owner",
        "version",
        "operation",
        "field",
        "nil",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish_report(&store, &task, 0, 0, b"bytes");
        let mut sent = None;
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                never_verify,
                |request| {
                    assert_eq!(sent.replace(request.operation_id), None);
                    let mut receipt = confirmation(&request, Uuid::new_v4());
                    match fault {
                        "unread" => (),
                        "short" => request.reader.read_exact(&mut [0; 4]).unwrap(),
                        _ => {
                            assert_eq!(io::copy(&mut *request.reader, &mut io::sink()).unwrap(), 5);
                            match fault {
                                "lost" => return UploadReply::Unknown,
                                "task" => receipt.task.remote_task_id.push('2'),
                                "owner" => receipt.task.owner.issue_id = Some("issue-2".into()),
                                "version" => receipt.revision += 1,
                                "operation" => receipt.operation_id = Uuid::new_v4(),
                                "field" => receipt.field.push('2'),
                                "nil" => receipt.attachment_id = Uuid::nil(),
                                _ => unreachable!(),
                            }
                        }
                    }
                    UploadReply::Confirmed(receipt)
                },
                never_create,
                never_send,
            )
            .unwrap();
        assert_eq!(sent, Some(op.operation_id));
        assert_eq!((op.revision, op.state), (revision, Unknown), "{fault}");
        assert_eq!(op.step, upload_step("report"));
        drop(store);
        let reopened = DeliveryStore::open(&paths).unwrap();
        assert_eq!(receipts(&reopened), 0, "{fault}");
        assert_frozen(&reopened, &live, &op);
    }
}

#[test]
fn losing_the_upload_confirmation_transaction_preserves_only_the_original_intent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_pair(&store, &task, false);
    // Abort after the receipt INSERT, not while acquiring the initial intent.
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER lose_confirmation AFTER INSERT ON delivery_uploads
         BEGIN SELECT RAISE(ABORT,'lost confirmation'); END;",
        )
        .unwrap();
    let mut sent = None;
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || Some(live.clone()),
        never_verify,
        |request| {
            assert_eq!(sent.replace(request.operation_id), None);
            assert_eq!(request.field, "a");
            consume(request, b"producer bytes", Uuid::new_v4())
        },
        never_create,
        never_send,
    );
    assert!(
        matches!(result, Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(_, Some(ref msg)))) if msg == "lost confirmation"),
        "{result:?}"
    );
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_eq!(receipts(&reopened), 0);
    let op = record(&reopened, &task).submission.unwrap();
    assert_eq!(sent, Some(op.operation_id));
    assert_eq!(op.step, upload_step("a"));
    assert_eq!((op.state, op.revision), (Intent, revision));
    assert_frozen(&reopened, &live, &op);
}

#[test]
fn revocation_after_a_confirmed_upload_stops_at_ready_without_transferring_ownership() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_pair(&store, &task, false);
    let valid = Cell::new(true);
    let id = Uuid::new_v4();
    let mut sent = None;
    let ready = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || valid.get().then(|| live.clone()),
            never_verify,
            |request| {
                assert_eq!(request.field, "a");
                assert_eq!(sent.replace(request.operation_id), None);
                let reply = consume(request, b"producer bytes", id);
                valid.set(false);
                reply
            },
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(sent, Some(ready.operation_id));
    assert_eq!(ready.step, upload_step("a"));
    assert_eq!(
        (ready.revision, ready.state, ready.mode),
        (revision, Ready, Automatic)
    );
    assert_eq!(receipts(&peer), 1);
    let stored: String = peer
        .connection()
        .unwrap()
        .query_row("SELECT attachment_id FROM delivery_uploads", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored, id.to_string());
    assert_frozen(&peer, &live, &ready);
    drop((store, peer));
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_frozen(&reopened, &live, &ready);
    assert_eq!(
        reopened
            .submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                never_send
            )
            .unwrap(),
        ready
    );
    let mut other = live.clone();
    other.task.flow_round += 1; // same lookup key, different claim
    let invalid = reopened.submit(
        command(&other.task, unedited(revision), Explicit),
        || Some(other.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(invalid, Err(StoreError::InvalidClaim)));
    assert_eq!(record(&reopened, &task).submission, Some(ready));
    assert_eq!(receipts(&reopened), 1);
}

#[test]
fn revocation_after_each_durable_intent_marks_only_that_unsent_step() {
    for (step, count) in [
        (upload_step("a"), 0),
        (upload_step("z"), 1),
        (SubmissionStep::Conclusion, 2),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish_pair(&store, &task, false);
        let mut sent = 0;
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || {
                    let current = record(&peer, &task).submission;
                    (!current.is_some_and(|op| op.state == Intent && op.step == step))
                        .then(|| live.clone())
                },
                never_verify,
                |request| {
                    assert!(sent < count);
                    let bytes = [b"producer bytes".as_slice(), b"last\0file".as_slice()][sent];
                    sent += 1;
                    consume(request, bytes, Uuid::new_v4())
                },
                never_create,
                never_send,
            )
            .unwrap();
        assert_eq!(op.step, step);
        assert_eq!(op.state, NotSent);
        assert_eq!((sent, receipts(&peer)), (count, count));
        assert_eq!(observe(&peer, &live, unedited(revision)), op);
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        let turn = peer
            .begin(&task, Some(PAIR_SCHEMA), retry.source, unedited(revision))
            .unwrap();
        assert_eq!(turn.revision(), revision + 1);
        assert_eq!(record(&peer, &task).submission, None);
        assert_eq!(receipts(&peer), count);
    }
}

#[test]
fn two_preflighted_stores_cannot_repeat_a_lost_second_upload_or_its_confirmed_predecessor() {
    let (_tmp, paths, task) = setup();
    let leader = DeliveryStore::open(&paths).unwrap();
    let waiter = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_pair(&leader, &task, false);
    let mut sent = Vec::new();
    let (winner, observer) = race_for_writer(
        &leader,
        &waiter,
        || {
            leader
                .submit(
                    command(&task, unedited(revision), Explicit),
                    || Some(live.clone()),
                    never_verify,
                    |request| {
                        sent.push((request.field.to_owned(), request.operation_id));
                        match request.field {
                            "a" => consume(request, b"producer bytes", Uuid::new_v4()),
                            "z" => {
                                assert_eq!(
                                    io::copy(&mut *request.reader, &mut io::sink()).unwrap(),
                                    request.bytes
                                );
                                UploadReply::Unknown
                            }
                            _ => unreachable!(),
                        }
                    },
                    never_create,
                    never_send,
                )
                .unwrap()
        },
        || {
            waiter
                .submit(
                    command(&task, unedited(revision), Automatic),
                    || Some(live.clone()),
                    never_verify,
                    never_upload,
                    never_create,
                    never_send,
                )
                .unwrap()
        },
    );
    assert_eq!(observer, winner);
    assert_eq!((winner.mode, winner.state), (Explicit, Unknown));
    assert_eq!(winner.step, upload_step("z"));
    assert_eq!(
        sent,
        [
            ("a".to_owned(), winner.operation_id),
            ("z".to_owned(), winner.operation_id)
        ]
    );
    drop((leader, waiter));
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_eq!(receipts(&reopened), 1);
    assert_frozen(&reopened, &live, &winner);
}

#[test]
fn a_rejected_upload_is_not_retried_until_replacement_and_has_no_reusable_receipt() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_report(&store, &task, 0, 0, b"same");
    let rejected = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            |_| UploadReply::Rejected,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(rejected.state, Rejected);
    assert_eq!(rejected.step, upload_step("report"));
    assert_eq!(observe(&store, &live, unedited(revision)), rejected);
    assert_eq!(receipts(&store), 0);
    let (next, latest) = publish_report(&store, &task, revision, 1, b"same");
    assert_report_uploaded(&store, &next, latest, b"same");
    assert_ne!(
        record(&store, &task).submission.unwrap().operation_id,
        rejected.operation_id
    );
}

#[test]
fn replacement_reverifies_identical_content_but_never_reuses_by_name_or_across_tasks() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_report(&store, &task, 0, 0, b"same");
    let id = Uuid::new_v4();
    let first = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            never_verify,
            |request| consume(request, b"same", id),
            never_create,
            |request| {
                assert_eq!(
                    request.delivery.fields().unwrap()["report"],
                    FieldValue::Text(id.to_string())
                );
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    assert_eq!(first.state, Rejected);
    assert_eq!(first.step, SubmissionStep::Conclusion);
    assert_eq!(observe(&store, &live, unedited(revision)), first);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store
        .begin(
            &task,
            Some(REPORT_SCHEMA),
            retry.source.clone(),
            unedited(revision),
        )
        .unwrap();
    fs::write(turn.path().join("files/report.html"), b"same").unwrap();
    let result = json!({"conclusion":"fail", "reason":"second", "bug_ids":[ID], "fields":{"report":{"file":"report.html"}}});
    write_result(&turn, result.to_string().as_bytes());
    let latest = store.promote(turn, &retry.finish()).unwrap();
    let next = authority(&task, &retry, Some(REPORT_SCHEMA));
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    assert_eq!(receipts(&store), 1);
    let bug = ResourceRef::Defect(Uuid::parse_str(ID).unwrap());
    let required = [ResourceRef::Attachment(id), bug];
    let denied = store.submit(
        command(&task, unedited(latest), Automatic),
        || Some(next.clone()),
        |request| {
            assert_eq!(
                request.references,
                &std::collections::BTreeSet::from(required)
            );
            Ok(evidence(&task, latest, &[bug]))
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(
        denied,
        Err(StoreError::Verification(VerificationError::Unverified))
    ));
    assert_eq!(record(&store, &task).submission, None);
    let mut verified = false;
    let second = store
        .submit(
            command(&task, unedited(latest), Explicit),
            || Some(next.clone()),
            |request| {
                assert_eq!((request.task, request.revision), (&task, latest));
                assert_eq!(
                    request.references,
                    &std::collections::BTreeSet::from(required)
                );
                verified = true;
                Ok(evidence(&task, latest, &required))
            },
            never_upload,
            never_create,
            |request| {
                assert_eq!(
                    request.delivery.fields().unwrap()["report"],
                    FieldValue::Text(id.to_string())
                );
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    assert!(verified);
    assert_ne!(first.operation_id, second.operation_id);
    assert_eq!(second.step, SubmissionStep::Conclusion);
    assert_eq!((second.state, second.revision), (Rejected, latest));
    assert_eq!(receipts(&store), 1);

    let mut other = task.clone();
    other.remote_task_id.push_str("-other");
    let (changed, new_revision) = publish_report(&store, &task, latest, 2, b"diff");
    let (separate, other_revision) = publish_report(&store, &other, 0, 0, b"same");
    for (live, version, bytes) in [
        (&changed, new_revision, b"diff"),
        (&separate, other_revision, b"same"),
    ] {
        let fresh = Uuid::new_v4();
        let mut sent = None;
        let op = store
            .submit(
                command(&live.task, unedited(version), Automatic),
                || Some(live.clone()),
                never_verify,
                |request| {
                    assert_eq!(request.task, &live.task);
                    assert_eq!(sent.replace(request.operation_id), None);
                    consume(request, bytes, fresh)
                },
                never_create,
                |request| {
                    assert_eq!(
                        request.delivery.fields().unwrap()["report"],
                        FieldValue::Text(fresh.to_string())
                    );
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!(sent, Some(op.operation_id));
        assert_eq!(op.state, Accepted);
    }
    assert_eq!(receipts(&store), 3);
}
