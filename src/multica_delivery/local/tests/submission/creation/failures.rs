use super::*;

#[track_caller]
fn assert_no_replay(
    paths: &GoldBandPaths,
    live: &SubmissionAuthority,
    ticket: &DefectReviewTicket,
    operation: &Submission,
    confirmed: &[Uuid],
) {
    let store = DeliveryStore::open(paths).unwrap();
    let task = &live.task;
    assert_eq!(record(&store, task).submission.as_ref(), Some(operation));
    assert_eq!(observe(&store, live, ticket.version()), *operation);
    let repeated = store
        .submit(
            approved(task, ticket),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(repeated, *operation);
    let result = store.resume_ready(
        resume(task, operation),
        || Some(live.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(result, Err(StoreError::Conflict)), "{result:?}");
    assert_replacement_preserves_operation(&store, task, operation);
    assert_receipts(&store, task, operation.revision, confirmed);
}

#[test]
fn missing_integrity_rejects_first_execution_registration_after_intent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let ticket = approve(&store, &live, revision);
    // Damage only the marker after admission, before the slot's separate writer.
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TEMP TRIGGER damage_after_intent AFTER INSERT ON delivery_operations
             WHEN NEW.state='intent' AND NEW.mode='explicit' AND NEW.step_ordinal=0
             BEGIN
                 UPDATE deliveries SET missing_result=1 WHERE task_key=NEW.task_key;
             END;",
        )
        .unwrap();
    let result = store.submit(
        approved(&task, &ticket),
        || Some(live.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
    let slots: usize = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM delivery_resources WHERE kind=?1",
            [resources::EXECUTION],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(slots, 0);
    inject_fault(
        &store,
        "UPDATE deliveries SET missing_result=0 WHERE missing_result=1",
    );
    let op = record(&store, &task).submission.unwrap();
    assert_eq!(op.state, SubmissionState::NotSent);
    assert_eq!(op.step, CreateDefect { ordinal: 0 });
    assert_receipts(&store, &task, revision, &[]);
}

#[test]
fn lost_or_mismatched_create_reply_stops_at_unknown_without_recording_or_replaying_it() {
    for fault in [
        "lost",
        "task",
        "issue",
        "round",
        "revision",
        "operation",
        "ordinal",
        "nil",
        "existing",
        "duplicate",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let mut body: serde_json::Value = serde_json::from_slice(PAIR).unwrap();
        body["bug_ids"] = json!([ID]);
        let (live, revision) = publish(&store, &task, None, body.to_string().as_bytes());
        let ticket = approve(&store, &live, revision);
        let prior = Uuid::parse_str(ID).unwrap();
        let first = Uuid::new_v4();
        // Also exercise Unknown before any receipt exists to fence replacement.
        let prefix = usize::from(fault != "lost");
        let mut sent = Vec::new();
        let op = store
            .submit(
                approved(&task, &ticket),
                || Some(live.clone()),
                |_| Ok(evidence(&task, revision, &[Defect(prior)])),
                never_upload,
                |request| {
                    assert_eq!(request.ordinal, sent.len());
                    sent.push(request.operation_id);
                    if request.ordinal < prefix {
                        return created(request, first);
                    }
                    let mut reply = receipt(&request, Uuid::new_v4());
                    match fault {
                        "lost" => return CreateDefectReply::Unknown,
                        "task" => reply.task.remote_task_id.push('2'),
                        "issue" => reply.task.owner.issue_id = Some("issue-2".into()),
                        "round" => reply.task.flow_round += 1,
                        "revision" => reply.revision += 1,
                        "operation" => reply.operation_id = Uuid::new_v4(),
                        "ordinal" => reply.ordinal = 0,
                        "nil" => reply.defect_id = Uuid::nil(),
                        "existing" => reply.defect_id = prior,
                        "duplicate" => reply.defect_id = first,
                        _ => unreachable!(),
                    }
                    CreateDefectReply::Confirmed(reply)
                },
                never_send,
            )
            .unwrap();
        assert_eq!(sent, vec![op.operation_id; prefix + 1], "{fault}");
        assert_eq!(
            (op.state, &op.step),
            (Unknown, &CreateDefect { ordinal: prefix }),
            "{fault}"
        );
        drop(store);
        assert_no_replay(&paths, &live, &ticket, &op, &[first][..prefix]);
    }
}

#[test]
fn failed_second_receipt_commit_keeps_only_the_first_id_and_the_second_intent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let ticket = approve(&store, &live, revision);
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let veto = veto_next_commit(&store, false);
    let mut sent = Vec::new();
    let result = store.submit(
        approved(&task, &ticket),
        || Some(live.clone()),
        never_verify,
        never_upload,
        |request| {
            assert_eq!(request.ordinal, sent.len());
            sent.push(request.operation_id);
            if request.ordinal == 1 {
                // Veto the COMMIT containing this receipt and its Ready proof, not admission.
                veto.store(true, Ordering::SeqCst);
            }
            let id = ids[request.ordinal];
            created(request, id)
        },
        never_send,
    );
    assert!(matches!(result, Err(StoreError::Sqlite(_))), "{result:?}");
    assert!(!veto.load(Ordering::SeqCst));
    let op = record(&store, &task).submission.unwrap();
    assert_eq!(sent, [op.operation_id; 2]);
    assert_eq!((op.state, &op.step), (Intent, &CreateDefect { ordinal: 1 }));
    drop(store);
    assert_no_replay(&paths, &live, &ticket, &op, &ids[..1]);
}

#[test]
fn rejection_after_creation_never_allows_plain_replacement_even_if_the_receipt_disappears() {
    for rejected_step in [CreateDefect { ordinal: 1 }, Conclusion] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let mut body: serde_json::Value = serde_json::from_slice(PAIR).unwrap();
        if rejected_step == Conclusion {
            body["defects"].as_array_mut().unwrap().truncate(1);
        }
        let (live, revision) = publish(&store, &task, None, body.to_string().as_bytes());
        let ticket = approve(&store, &live, revision);
        let first = Uuid::new_v4();
        let op = store.submit(approved(&task, &ticket), || Some(live.clone()), never_verify, never_upload,
            |request| match request.ordinal {
                0 => created(request, first),
                1 => CreateDefectReply::Rejected,
                _ => unreachable!(),
            },
            |request| {
                assert_eq!(rejected_step, Conclusion);
                assert!(matches!(request.delivery, Delivery::Fail { bug_ids, .. } if bug_ids == &[first]));
                SubmissionReply::Rejected
            },
        ).unwrap();
        assert_eq!(op.state, Rejected);
        assert_eq!(op.step, rejected_step);
        drop(store);
        assert_no_replay(&paths, &live, &ticket, &op, &[first]);
        let reopened = DeliveryStore::open(&paths).unwrap();
        // Even with the sole row missing, the real failed step proves prior creation.
        inject_fault(&reopened, "DELETE FROM delivery_defects WHERE ordinal=0");
        assert_replacement_preserves_operation(&reopened, &task, &op);
        assert_eq!(record(&reopened, &task).revision, revision);
    }
}

#[test]
fn rejecting_the_first_creation_allows_new_review_but_never_a_second_upload() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_mixed(&store, &task, 0, 0);
    let ticket = approve(&store, &live, revision);
    let report = Uuid::new_v4();
    let rejected = store
        .submit(
            approved(&task, &ticket),
            || Some(live.clone()),
            |_| Ok(evidence(&task, revision, &mixed_refs(None, &[]))),
            |request| upload_report(request, report),
            |request| {
                assert_eq!(request.ordinal, 0);
                CreateDefectReply::Rejected
            },
            never_send,
        )
        .unwrap();
    assert_eq!(
        (rejected.state, rejected.step),
        (Rejected, CreateDefect { ordinal: 0 })
    );
    assert_receipts(&store, &task, revision, &[]);

    let (next, latest) = publish_mixed(&store, &task, revision, 1);
    assert!(latest > revision);
    let fresh = approve(&store, &next, latest);
    let stale = store.submit(
        SubmissionCommand {
            confirmation: Some(&ticket),
            ..command(&task, unedited(latest), Explicit)
        },
        || Some(next.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(
        matches!(
            stale,
            Err(StoreError::ConfirmationRequired | StoreError::Conflict | StoreError::InvalidClaim)
        ),
        "{stale:?}"
    );
    assert!(!has_operation(&store));

    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let valid = Cell::new(true);
    let ready = store
        .submit(
            approved(&task, &fresh),
            || valid.get().then(|| next.clone()),
            |request| {
                let refs = mixed_refs(Some(report), &[]);
                assert_eq!(
                    request.references,
                    &BTreeSet::from_iter(refs.iter().copied())
                );
                Ok(evidence(&task, latest, &refs))
            },
            never_upload,
            |request| {
                assert_eq!(request.ordinal, 0);
                valid.set(false);
                created(request, ids[0])
            },
            never_send,
        )
        .unwrap();
    assert_ne!(ready.operation_id, rejected.operation_id);
    assert_eq!(
        (ready.state, &ready.step),
        (Ready, &CreateDefect { ordinal: 0 })
    );
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    let accepted = reopened
        .resume_ready(
            resume(&task, &ready),
            || Some(next.clone()),
            |request| {
                let refs = mixed_refs(Some(report), &ids[..1]);
                assert_eq!(
                    request.references,
                    &BTreeSet::from_iter(refs.iter().copied())
                );
                Ok(evidence(&task, latest, &refs))
            },
            never_upload,
            |request| {
                assert_eq!(request.ordinal, 1);
                created(request, ids[1])
            },
            |request| {
                assert_eq!(request.delivery, &mixed_conclusion(report, &ids));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(
        accepted,
        Submission {
            state: Accepted,
            step: Conclusion,
            ..ready
        }
    );
    assert_receipts(&reopened, &task, latest, &ids);
}
