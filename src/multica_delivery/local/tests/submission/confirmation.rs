use super::*;
use crate::multica_delivery::{DefectSeverity, FoundStage, NewDefect};

use std::sync::atomic::{AtomicUsize, Ordering};

fn proposal(title: &str) -> NewDefect {
    NewDefect {
        title: title.into(),
        severity: DefectSeverity::Minor,
        found_stage: FoundStage::Regression,
        description: None,
    }
}

fn fail_with_defects(titles: &[&str]) -> Vec<u8> {
    let defects: Vec<_> = titles.iter().map(|title| proposal(title)).collect();
    serde_json::to_vec(&serde_json::json!({
        "conclusion": "fail",
        "reason": "mismatch",
        "defects": defects,
    }))
    .unwrap()
}

#[test]
fn confirmation_is_required_for_proposed_defects_and_binds_revision() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, &fail_with_defects(&["one"]));
    let auth = authority(&task, &f, None);
    let outcome = store.submit(
        &task,
        revision,
        || Some(auth.clone()),
        |_| panic!("verify must not run"),
        |_| panic!("upload must not run"),
        |_| panic!("create must not run"),
        |_| panic!("send must not run"),
    );
    assert!(matches!(outcome, Err(StoreError::ConfirmationRequired)));
    let saved = record(&store, &task);
    assert_eq!(saved.submission.state, SubmissionState::None);
    assert_eq!(saved.confirmed_revision, None);

    assert!(matches!(
        store.confirm_defects(&task, revision + 1, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.confirm_defects(&task, revision, || None),
        Err(StoreError::InvalidClaim)
    ));
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    assert_eq!(record(&store, &task).confirmed_revision, Some(revision));
    assert!(matches!(
        store.confirm_defects(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    let id = Uuid::parse_str(FIXED).unwrap();
    let created = AtomicUsize::new(0);
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| {
                created.fetch_add(1, Ordering::Relaxed);
                assert_eq!(request.ordinal, 0);
                assert_eq!(request.defect, &proposal("one"));
                confirmed_defect(&request, id)
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids == &[id])
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    assert_eq!(created.load(Ordering::Relaxed), 1);
}

#[test]
fn revoke_requires_confirmation_and_save_drops_it() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, &fail_with_defects(&["one"]));
    let auth = authority(&task, &f, None);
    let confirm = || store.confirm_defects(&task, revision, || Some(auth.clone()));
    let revoke = || store.revoke_defect_confirmation(&task, revision, || Some(auth.clone()));
    assert!(matches!(revoke(), Err(StoreError::Conflict)));
    confirm().unwrap();
    assert_eq!(record(&store, &task).confirmed_revision, Some(revision));
    revoke().unwrap();
    assert_eq!(record(&store, &task).confirmed_revision, None);
    confirm().unwrap();
    assert_eq!(record(&store, &task).confirmed_revision, Some(revision));

    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Fail,
                reason: Some("mismatch".into()),
                note: Some("edited".into()),
                // The note needs a node that takes a written result.
                node_rules: written(NodeRules::default()),
                defects: vec![proposal("one")],
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    let saved = record(&store, &task);
    assert_eq!(saved.revision, next);
    assert_eq!(saved.confirmed_revision, None);
    assert_eq!(saved.submission.state, SubmissionState::None);
    let outcome = store.submit(
        &task,
        next,
        || Some(auth.clone()),
        |_| panic!("verify must not run"),
        |_| panic!("upload must not run"),
        |_| panic!("create must not run"),
        |_| panic!("send must not run"),
    );
    assert!(matches!(outcome, Err(StoreError::ConfirmationRequired)));
    assert_eq!(
        record(&store, &task).submission.state,
        SubmissionState::None
    );

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    assert!(matches!(
        store.confirm_defects(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.revoke_defect_confirmation(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
}

#[test]
fn confirmation_cannot_change_while_sending_or_accepted() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, &fail_with_defects(&["one"]));
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    {
        let conn = store.connection().unwrap();
        conn.execute("UPDATE submissions SET state='sending'", [])
            .unwrap();
    }
    assert!(matches!(
        store.confirm_defects(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.revoke_defect_confirmation(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    // The confirmation is kept, so once accepted only the state can refuse a revoke.
    store
        .connection()
        .unwrap()
        .execute("UPDATE submissions SET state='accepted'", [])
        .unwrap();
    assert_eq!(record(&store, &task).confirmed_revision, Some(revision));
    assert!(matches!(
        store.confirm_defects(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.revoke_defect_confirmation(&task, revision, || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    assert_eq!(record(&store, &task).confirmed_revision, Some(revision));
}
