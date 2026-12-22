use super::*;
use crate::multica_delivery::{MAX_DELIVERY_BYTES, MAX_NEW_DEFECTS, parse_delivery_v1};
use ResourceRef::{Attachment, BlockingIssue};
use creation::{MIXED_SCHEMA, PAIR, approved, created, existing, mixed_refs};
use references::evidence;
use std::collections::BTreeSet;
use uuid::Uuid;

#[test]
fn explicit_submission_verifies_only_the_typed_references_and_sends_the_saved_content() {
    let id = Uuid::parse_str(ID).unwrap();
    let url = "https://EXAMPLE.test:443/a%2fb?view=1#report";
    for (delivery, expected) in [
        (
            Delivery::Pass {
                fields: [
                    ("report".into(), FieldValue::Text(url.into())),
                    ("previous".into(), FieldValue::Text(ID.to_ascii_uppercase())),
                ]
                .into(),
                note: Some("reviewed".into()),
            },
            vec![Attachment(id)],
        ),
        // The same UUID is both a defect and an attachment, not one untyped reference.
        (
            Delivery::Fail {
                fields: [("report".into(), FieldValue::Text(ID.into()))].into(),
                note: None,
                reason: "mismatch".into(),
                defects: vec![],
                bug_ids: existing().to_vec(),
            },
            mixed_refs(None, &[]),
        ),
        (
            Delivery::Blocked {
                category: BlockCategory::Issue(id),
                reason: "waiting".into(),
            },
            vec![BlockingIssue(id)],
        ),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = missing(&store, &task, Some(MIXED_SCHEMA));
        let view = review(&store, &live, revision);
        let claim = || Some(live.clone());
        let saved = store
            .save_supplement(&view.ticket, delivery.clone(), claim)
            .unwrap();
        assert_eq!(record(&store, &task).draft.as_ref(), Some(&delivery));
        assert!(matches!(
            assert_denied(&store, &task, saved, Some(&live)),
            StoreError::ManualSubmissionRequired
        ));
        let incomplete = store.submit(
            command(&task, saved, Explicit),
            claim,
            |_| Ok(evidence(&task, saved.revision, &[])),
            never_upload,
            never_create,
            never_send,
        );
        assert!(matches!(
            incomplete,
            Err(StoreError::Verification(VerificationError::Unverified))
        ));
        assert!(!has_operation(&store));

        let verified = Cell::new(false);
        let op = store
            .submit(
                command(&task, saved, Explicit),
                claim,
                |request| {
                    assert_eq!((request.task, request.revision), (&task, saved.revision));
                    assert_eq!(
                        request.references,
                        &BTreeSet::from_iter(expected.iter().copied())
                    );
                    verified.set(true);
                    Ok(evidence(&task, saved.revision, &expected))
                },
                never_upload,
                never_create,
                |request| {
                    assert!(verified.get());
                    assert_eq!(request.delivery, &delivery);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!((op.mode, op.state), (Explicit, SubmissionState::Accepted));
    }
}

#[test]
fn proposed_defects_require_whole_batch_confirmation_then_explicit_creation_in_order() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let view = review(&store, &live, revision);
    let claim = || Some(live.clone());
    let delivery = parse_delivery_v1(PAIR).unwrap();
    let Delivery::Fail { defects, .. } = &delivery else {
        unreachable!()
    };
    let saved = store
        .save_supplement(&view.ticket, delivery.clone(), claim)
        .unwrap();
    let preview = store.review_defects(&task, saved.revision, claim).unwrap();
    assert_eq!(preview.record.draft.as_ref(), Some(&delivery));
    assert!(!preview.ticket.is_confirmed());
    let denied = |mode, confirmation: Option<&DefectReviewTicket>| {
        let result = store.submit(
            SubmissionCommand {
                confirmation,
                ..command(&task, saved, mode)
            },
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        );
        assert!(!has_operation(&store));
        result.unwrap_err()
    };
    assert!(matches!(
        denied(Explicit, None),
        StoreError::ConfirmationRequired
    ));
    let confirmed = store.confirm_defects(&preview.ticket, claim).unwrap();
    assert!(matches!(
        denied(Automatic, Some(&confirmed)),
        StoreError::ManualSubmissionRequired
    ));
    assert!(matches!(
        denied(Explicit, None),
        StoreError::ConfirmationRequired
    ));

    let revoked = store.revoke_defect_confirmation(&confirmed, claim).unwrap();
    assert!(!revoked.is_confirmed());
    assert!(matches!(
        denied(Explicit, Some(&confirmed)),
        StoreError::ConfirmationRequired
    ));
    let confirmed = store.confirm_defects(&revoked, claim).unwrap();
    let ids = existing();
    let mut count = 0;
    let op = store
        .submit(
            approved(&task, &confirmed),
            claim,
            never_verify,
            never_upload,
            |request| {
                assert_eq!(request.ordinal, count);
                assert_eq!(request.defect, &defects[count]);
                let id = ids[count];
                count += 1;
                created(request, id)
            },
            |request| {
                let Delivery::Fail {
                    defects, bug_ids, ..
                } = request.delivery
                else {
                    panic!("expected the resolved failure")
                };
                assert!(defects.is_empty());
                assert_eq!(bug_ids.as_slice(), ids);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(count, ids.len());
    assert_eq!((op.mode, op.state), (Explicit, SubmissionState::Accepted));
}

#[track_caller]
fn invalid(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    view: &SupplementReview,
    delivery: Delivery,
) {
    let result = store.save_supplement(&view.ticket, delivery, || Some(live.clone()));
    assert!(
        matches!(result, Err(StoreError::InvalidRevision)),
        "{result:?}"
    );
    let current = record(store, &live.task);
    assert_eq!(current.version(), view.record.version());
    assert!(current.has_missing_result() && current.draft.is_none() && !current.manual_only);
    assert!(current.submission.is_none());
}

#[test]
fn self_block_is_rejected_at_save_even_for_a_compact_uppercase_owner_id() {
    let (_tmp, paths, mut task) = setup();
    let id = Uuid::parse_str(ID).unwrap();
    task.owner.issue_id = Some(id.simple().to_string().to_ascii_uppercase());
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let view = review(&store, &live, revision);
    invalid(
        &store,
        &live,
        &view,
        Delivery::Blocked {
            category: BlockCategory::Issue(id),
            reason: "waiting".into(),
        },
    );
}

#[test]
fn local_resources_and_invalid_schema_fields_leave_the_missing_result_intact() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, Some(REPORT_SCHEMA));
    let view = review(&store, &live, revision);
    let reject = |fields| invalid(&store, &live, &view, Delivery::Pass { fields, note: None });
    reject(Default::default());
    invalid(&store, &live, &view, parse_delivery_v1(PAIR).unwrap());
    reject(
        [
            ("report".into(), FieldValue::Text(ID.into())),
            ("unknown".into(), FieldValue::Number(1.into())),
        ]
        .into(),
    );
    for value in [
        FieldValue::File("report.html".into()),
        FieldValue::Material(ID.into()),
        FieldValue::Text(r"C:\private\report.html".into()),
        FieldValue::Text("file:///tmp/report.html".into()),
        FieldValue::Text(Uuid::nil().to_string()),
        FieldValue::Number(1.into()),
    ] {
        reject([("report".into(), value)].into());
    }
}

#[test]
fn invalid_content_and_encoded_size_limits_preserve_the_ticket_for_compact_bug_ids() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let view = review(&store, &live, revision);
    let reject = |delivery| invalid(&store, &live, &view, delivery);
    for note in [
        "x".repeat(MAX_DELIVERY_BYTES + 1),
        "\"".repeat(MAX_DELIVERY_BYTES / 2),
    ] {
        reject(Delivery::Pass {
            fields: Default::default(),
            note: Some(note),
        });
    }
    let fail = |bug_ids, defects| Delivery::Fail {
        fields: Default::default(),
        note: None,
        reason: "mismatch".into(),
        defects,
        bug_ids,
    };
    let Delivery::Fail { defects, .. } = parse_delivery_v1(PAIR).unwrap() else {
        unreachable!()
    };
    reject(fail(vec![], vec![defects[0].clone(); MAX_NEW_DEFECTS + 1]));
    reject(fail(vec![Uuid::nil()], vec![]));
    reject(fail(vec![existing()[0]; 2], vec![]));
    let ids = |count: u128| (1..=count).rev().map(Uuid::from_u128).collect();
    reject(fail(ids(8_000), vec![]));
    // With quotes and separators, 7,000 simple UUIDs fit in 256 KiB but hyphenated ones do not.
    let delivery = fail(ids(7_000), vec![]);
    store
        .save_supplement(&view.ticket, delivery.clone(), || Some(live.clone()))
        .unwrap();
    assert!(record(&store, &task).draft == Some(delivery));
}
