use super::*;
use creation::{assert_receipts, mixed_refs, publish_mixed, upload_report};

#[test]
fn ordinary_replacement_is_bounded_by_encoded_bytes_not_the_creation_limit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let view = take(&store, &live, unedited(revision));
    let replace = |ids| {
        store.save_edit(
            &view.ticket,
            RevisionChanges {
                bug_ids: Some(ids),
                ..Default::default()
            },
            || Some(live.clone()),
        )
    };
    // 7,500 compact UUIDs fit the raw input budget but overflow after JSON quoting.
    let base = existing()[0].as_u128();
    let mut ids: Vec<_> = (0..7500).rev().map(|i| Uuid::from_u128(base + i)).collect();
    invalid(replace(ids.clone()));
    ids.truncate(7000);
    let next = replace(ids.clone()).unwrap();
    let batch = store
        .review_defects(&task, next, || Some(live.clone()))
        .unwrap();
    assert!(
        matches!(batch.record.draft, Some(Delivery::Fail { bug_ids, defects, .. })
        if bug_ids == ids && defects.len() == 2)
    );
}

#[test]
fn same_title_proposals_use_original_ordinals_then_append_and_require_whole_batch_approval() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let claim = || Some(live.clone());
    let old = approve(&store, &live, revision);
    let view = take(&store, &live, unedited(revision));
    let Some(Delivery::Fail { defects, .. }) = view.record.draft else {
        panic!("not Fail")
    };
    let save = |changes| store.save_edit(&view.ticket, changes, claim);
    // Removing the last proposal and appending the same proposal changes nothing.
    invalid(save(RevisionChanges {
        proposals: [(1, None)].into(),
        append_proposals: vec![defects[1].clone()],
        ..Default::default()
    }));
    invalid(save(RevisionChanges {
        proposals: [(2, None)].into(),
        append_proposals: vec![proposal()],
        ..Default::default()
    }));
    invalid(save(RevisionChanges {
        append_proposals: vec![NewDefect {
            title: " ".into(),
            ..proposal()
        }],
        ..Default::default()
    }));
    let expected = vec![proposal(), defects[0].clone(), defects[1].clone()];
    let next = save(RevisionChanges {
        proposals: [(0, None), (1, Some(proposal()))].into(),
        append_proposals: defects,
        ..Default::default()
    })
    .unwrap();
    let batch = store.review_defects(&task, next, claim).unwrap();
    assert!(!batch.ticket.is_confirmed());
    assert!(
        matches!(batch.record.draft, Some(Delivery::Fail { defects, .. }) if defects == expected)
    );
    let denied = |confirmation| {
        store.submit(
            SubmissionCommand {
                confirmation,
                ..command(&task, batch.ticket.version(), Explicit)
            },
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
    };
    assert!(matches!(
        denied(None),
        Err(StoreError::ConfirmationRequired)
    ));
    let approved_again = store.confirm_defects(&batch.ticket, claim).unwrap();
    assert!(matches!(
        denied(Some(&old)),
        Err(StoreError::ConfirmationRequired | StoreError::Conflict)
    ));
    assert!(!has_operation(&store));
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let mut calls = Vec::new();
    let refused = store
        .submit(
            approved(&task, &approved_again),
            claim,
            never_verify,
            never_upload,
            |request| {
                let index = calls.len();
                assert_eq!((request.revision, request.ordinal), (next, index));
                calls.push(request.defect.clone());
                created(request, ids[index])
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                if defects.is_empty() && bug_ids.as_slice() == ids)
                );
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    assert_eq!(refused.state, Rejected);
    assert_eq!(calls, expected);
    // With no local attachments, only the created prefix prevents a switch.
    let review = review(&store, &live, &refused).unwrap();
    assert_eq!(review.locked_bug_ids, ids);
    for changes in [
        switch(Pass, None),
        switch(Blocked(BlockCategory::Other), Some("waiting")),
    ] {
        invalid(store.save_revision(&review.ticket, changes, claim));
    }
    let locked = store
        .save_revision(&review.ticket, RevisionChanges::default(), claim)
        .unwrap();
    let edit = take(
        &store,
        &live,
        DeliveryVersion {
            revision: locked,
            edit_generation: 2,
        },
    );
    assert_eq!(edit.locked_bug_ids, ids);
    invalid(store.save_edit(
        &edit.ticket,
        switch(Blocked(BlockCategory::Other), Some("waiting")),
        claim,
    ));
}

#[test]
fn current_and_historical_creations_share_the_limit_and_survive_replacing_all_ordinary_ids() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, origin) = publish_mixed(&store, &task, 0, 0);
    let claim = || Some(live.clone());
    let report = Uuid::new_v4();
    let [first, second, ordinary] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let approval = approve(&store, &live, origin);
    let refused = store
        .submit(
            approved(&task, &approval),
            claim,
            |request| Ok(verify(request, &task, origin, &mixed_refs(None, &[]))),
            |request| upload_report(request, report),
            |request| match request.ordinal {
                0 => created(request, first),
                1 => CreateDefectReply::Rejected,
                _ => unreachable!(),
            },
            never_send,
        )
        .unwrap();
    let view = review(&store, &live, &refused).unwrap();
    assert_eq!(view.bug_ids, existing());
    assert_eq!(view.locked_bug_ids, [first]);
    assert_eq!(view.remaining.len(), 1);
    assert_eq!(view.remaining[0].ordinal, 1);
    let save = |changes| store.save_revision(&view.ticket, changes, claim);
    invalid(save(switch(Pass, None)));
    invalid(save(RevisionChanges {
        bug_ids: Some(vec![first]),
        ..Default::default()
    }));
    let next = save(RevisionChanges {
        bug_ids: Some(vec![ordinary]),
        proposals: [(1, Some(proposal()))].into(),
        append_proposals: vec![view.remaining[0].defect.clone()],
        ..Default::default()
    })
    .unwrap();
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    assert_eq!(record(&store, &task).version(), unedited(next));
    let approval = approve(&store, &live, next);
    let previous = Attachment(existing()[1]);
    let refs = [
        previous,
        Attachment(report),
        Defect(ordinary),
        Defect(first),
    ];
    let refused = store
        .submit(
            approved(&task, &approval),
            claim,
            |request| Ok(verify(request, &task, next, &refs)),
            never_upload,
            |request| match request.ordinal {
                0 => {
                    assert_eq!(request.defect, &proposal());
                    created(request, second)
                }
                1 => {
                    assert_eq!(request.defect, &view.remaining[0].defect);
                    CreateDefectReply::Rejected
                }
                _ => unreachable!(),
            },
            never_send,
        )
        .unwrap();
    assert_eq!(refused.step, CreateDefect { ordinal: 1 });
    let mut view = review(&store, &live, &refused).unwrap();
    assert_eq!(view.bug_ids, [ordinary]);
    assert_eq!(view.locked_bug_ids, [first, second]);
    assert_eq!(view.remaining.len(), 1);
    assert_eq!(view.remaining[0].ordinal, 1);
    view.locked_bug_ids.clear();
    let save = |changes| store.save_revision(&view.ticket, changes, claim);
    for locked in [first, second] {
        invalid(save(RevisionChanges {
            bug_ids: Some(vec![locked]),
            ..Default::default()
        }));
    }
    invalid(save(RevisionChanges {
        proposals: [(0, None)].into(),
        ..Default::default()
    }));
    // 1 historical + 1 in this prefix + 1 remaining + 17 appended = 20.
    // The two ordinary references do not consume creation slots.
    let fill = |count| RevisionChanges {
        bug_ids: Some(existing().into()),
        append_proposals: vec![proposal(); count],
        ..Default::default()
    };
    invalid(save(fill(18)));
    assert_eq!(record(&store, &task).submission, Some(refused));
    let full = save(fill(17)).unwrap();
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    let mut edit = take(&store, &live, unedited(full));
    assert_eq!(edit.locked_bug_ids, [first, second]);
    let Some(Delivery::Fail {
        bug_ids, defects, ..
    }) = edit.record.draft
    else {
        panic!("not Fail")
    };
    assert_eq!(bug_ids, [existing().as_slice(), &[first, second]].concat());
    assert_eq!(defects.len(), 18);
    edit.locked_bug_ids.clear();
    let save = |changes| store.save_edit(&edit.ticket, changes, claim);
    invalid(save(switch(Pass, None)));
    invalid(save(RevisionChanges {
        append_proposals: vec![proposal()],
        ..Default::default()
    }));
    invalid(save(RevisionChanges {
        bug_ids: Some(vec![second]),
        ..Default::default()
    }));
    let last = save(RevisionChanges {
        bug_ids: Some(vec![]),
        proposals: (0..defects.len()).map(|index| (index, None)).collect(),
        ..Default::default()
    })
    .unwrap();
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    let saved = record(&store, &task);
    assert_eq!((saved.revision, saved.edit_generation), (last, 2));
    let verified = Cell::new(false);
    let accepted = store
        .submit(
            command(&task, saved.version(), Explicit),
            claim,
            |request| {
                verified.set(true);
                Ok(verify(
                    request,
                    &task,
                    last,
                    &[previous, Attachment(report), Defect(first), Defect(second)],
                ))
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                let Delivery::Fail {
                    fields,
                    defects,
                    bug_ids,
                    ..
                } = request.delivery
                else {
                    panic!("not Fail")
                };
                assert_eq!(fields["report"], FieldValue::Text(report.to_string()));
                assert!(defects.is_empty());
                assert_eq!(bug_ids.as_slice(), [first, second]);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, Accepted);
    assert_receipts(&store, &task, origin, &[first]);
    assert_receipts(&store, &task, next, &[second]);
}
