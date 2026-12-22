use super::*;

const FAILED: &[u8] = br#"{"conclusion":"fail","reason":"original"}"#;
const BLOCKED: &[u8] = br#"{"conclusion":"blocked","category":"other","reason":"original"}"#;

#[test]
fn refused_and_unsent_conclusions_and_first_creations_can_publish_a_non_fail_and_edit_it_again() {
    for (body, source, step) in [
        (PASS, Pass, Conclusion),
        (FAILED, Fail, Conclusion),
        (BLOCKED, Blocked(BlockCategory::Other), Conclusion),
        (PAIR, Fail, CreateDefect { ordinal: 0 }),
    ] {
        for state in [Rejected, NotSent] {
            let (_tmp, paths, task) = setup();
            let store = DeliveryStore::open(&paths).unwrap();
            let peer = DeliveryStore::open(&paths).unwrap();
            let (live, revision) = publish(&store, &task, None, body);
            let claim = || Some(live.clone());
            let creating = matches!(step, CreateDefect { .. });
            let confirmation = creating.then(|| approve(&store, &live, revision));
            let op = store
                .submit(
                    SubmissionCommand {
                        confirmation: confirmation.as_ref(),
                        ..command(&task, unedited(revision), Explicit)
                    },
                    || (state == Rejected || !has_operation(&peer)).then(|| live.clone()),
                    never_verify,
                    never_upload,
                    |_| {
                        assert!(creating && state == Rejected);
                        CreateDefectReply::Rejected
                    },
                    |_| {
                        assert!(!creating && state == Rejected);
                        SubmissionReply::Rejected
                    },
                )
                .unwrap();
            assert_eq!((op.state, &op.step), (state, &step));
            let view = review(&store, &live, &op).unwrap();
            assert_eq!(view.operation, op);
            assert_eq!(view.conclusion, source);
            assert_eq!(
                view.reason.as_deref(),
                match (&source, creating) {
                    (Pass, _) => None,
                    (Fail, true) => Some("mismatch"),
                    _ => Some("original"),
                }
            );
            assert!(view.locked_bug_ids.is_empty() && view.bug_ids.is_empty());
            assert_eq!(view.remaining.len(), if creating { 2 } else { 0 });
            let save = |changes| store.save_revision(&view.ticket, changes, claim);
            invalid(save(switch(source, None)));
            let next = if source == Pass {
                save(switch(Blocked(BlockCategory::Other), Some("waiting")))
            } else {
                save(switch(Pass, None))
            }
            .unwrap();
            assert_eq!(next, revision + 1);
            drop(peer);
            drop(store);

            let store = DeliveryStore::open(&paths).unwrap();
            let saved = record(&store, &task);
            assert_eq!((saved.revision, saved.edit_generation), (next, 2));
            assert!(saved.manual_only && !saved.is_editing() && saved.submission.is_none());
            assert!(matches!(
                assert_denied(&store, &task, saved.version(), Some(&live)),
                StoreError::ManualSubmissionRequired
            ));
            let again = take(&store, &live, saved.version());
            let change = if source == Pass {
                assert_eq!(
                    again.record.draft,
                    Some(Delivery::Blocked {
                        category: BlockCategory::Other,
                        reason: "waiting".into(),
                    })
                );
                switch(Pass, None)
            } else {
                assert_eq!(
                    again.record.draft,
                    Some(Delivery::Pass {
                        fields: Default::default(),
                        note: creating.then(|| "compare".into()),
                    })
                );
                switch(Fail, Some("rechecked"))
            };
            assert_eq!(
                store.save_edit(&again.ticket, change, claim).unwrap(),
                next + 1
            );
            let edited = record(&store, &task);
            assert_eq!(edited.edit_generation, 4);
            assert!(edited.manual_only && edited.submission.is_none());
        }
    }
}

#[test]
fn new_conclusion_sources_still_exclude_intent_unknown_and_accepted() {
    for (body, reply) in [
        (PASS, SubmissionReply::Unknown),
        (BLOCKED, SubmissionReply::Accepted),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, body);
        let denied = |op: &Submission| {
            assert!(matches!(
                review(&peer, &live, op),
                Err(StoreError::Conflict)
            ));
            assert_eq!(record(&peer, &task).submission.as_ref(), Some(op));
        };
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                |_| {
                    let intent = record(&peer, &task).submission.unwrap();
                    assert_eq!(intent.state, SubmissionState::Intent);
                    denied(&intent);
                    reply
                },
            )
            .unwrap();
        assert_eq!(
            op.state,
            if reply == SubmissionReply::Accepted {
                Accepted
            } else {
                SubmissionState::Unknown
            }
        );
        denied(&op);
    }
}

#[test]
fn rejected_pass_rejects_self_block_and_incomplete_fail_without_releasing_the_operation() {
    let (_tmp, paths, mut task) = setup();
    task.owner.issue_id = Some(ID.into());
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, op) = publish_with_reply(&store, &task, SubmissionReply::Rejected);
    let view = review(&store, &live, &op).unwrap();
    let save = |changes| store.save_revision(&view.ticket, changes, || Some(live.clone()));
    invalid(save(switch(
        Blocked(BlockCategory::Issue(Uuid::parse_str(ID).unwrap())),
        Some("waiting"),
    )));
    invalid(save(switch(Fail, None)));
    assert_eq!(record(&store, &task).submission, Some(op));
    let next = save(RevisionChanges {
        append_proposals: vec![proposal()],
        bug_ids: Some(existing().into()),
        ..switch(Fail, Some("mismatch"))
    })
    .unwrap();
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let review = store
        .review_defects(&task, next, || Some(live.clone()))
        .unwrap();
    assert!(!review.ticket.is_confirmed());
    assert_eq!(
        review.record.draft,
        Some(Delivery::Fail {
            fields: Default::default(),
            note: None,
            reason: "mismatch".into(),
            bug_ids: existing().into(),
            defects: vec![proposal()],
        })
    );
}
