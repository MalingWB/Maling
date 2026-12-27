use std::collections::BTreeMap;

use super::*;
use crate::multica_delivery::BlockCategory;

const OPTIONAL_REPORT_SCHEMA: &[u8] = br#"[{"key":"report","type":"file"}]"#;
const REPORT_AND_SUMMARY: &[u8] =
    br#"[{"key":"report","type":"file"},{"key":"summary","type":"text"}]"#;

fn fields(pairs: &[(&str, FieldValue)]) -> BTreeMap<String, FieldValue> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn quota_used(store: &DeliveryStore) -> u64 {
    store
        .connection()
        .unwrap()
        .query_row("SELECT used FROM quota", [], |row| row.get(0))
        .unwrap()
}

fn snapshot_dirs(store: &DeliveryStore) -> usize {
    fs::read_dir(&store.root)
        .unwrap()
        .filter(|entry| {
            let entry = entry.as_ref().unwrap();
            entry.file_type().unwrap().is_dir()
                && entry.file_name().to_str().unwrap().starts_with("snapshot-")
        })
        .count()
}

fn publish_fail_with_report(store: &DeliveryStore, task: &DeliveryTask) -> (DirectFixture, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), b"frozen bytes").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"fail","reason":"bad","fields":{"report":{"file":"report.bin"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    (f, revision)
}

#[test]
fn save_switches_conclusion_and_keeps_frozen_attachment() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_fail_with_report(&store, &task);
    let before = record(&store, &task);
    let old_snapshot = before.snapshot_id.clone().unwrap();
    let quota = quota_used(&store);
    assert!(quota > 0);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Pass,
                fields: fields(&[("report", FieldValue::Text("report.bin".into()))]),
                note: Some("ok".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    let after = record(&store, &task);
    assert!(matches!(
        &after.draft,
        Some(Delivery::Pass { fields, note })
            if fields.get("report") == Some(&FieldValue::File("report.bin".into()))
                && note.as_deref() == Some("ok")
    ));
    // A save touches no file: the new revision keeps the frozen snapshot and its quota.
    assert_eq!(after.snapshot_id.as_deref(), Some(old_snapshot.as_str()));
    assert_eq!(after.attachments.len(), 1);
    assert_eq!(after.attachments[0].field, "report");
    assert_eq!(quota_used(&store), quota);
    assert_eq!(snapshot_dirs(&store), 1);
    let mut bytes = Vec::new();
    store
        .open_attachment(&task.owner, &task.remote_task_id, next, "report")
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"frozen bytes");
    assert!(matches!(
        store.open_attachment(&task.owner, &task.remote_task_id, revision, "report"),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn a_draft_that_is_sending_or_accepted_cannot_be_replaced_by_a_new_turn() {
    for state in ["sending", "accepted"] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let revision = publish(&store, &task, &f, None, 0, PASS);
        store
            .connection()
            .unwrap()
            .execute("UPDATE submissions SET state=?1", [state])
            .unwrap();
        let retry = DirectFixture::new(&task.owner, "prompt-2", 0);
        assert!(
            matches!(
                store.begin(&task, None, retry.source, revision),
                Err(StoreError::Conflict)
            ),
            "{state}"
        );
        let saved = record(&store, &task);
        assert_eq!(
            (saved.revision, saved.submission.state.as_str()),
            (revision, state)
        );
    }
}

#[test]
fn a_draft_whose_defects_were_created_must_stay_a_fail() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let proposal = br#"{"conclusion":"fail","reason":"mismatch","defects":[{"title":"broken link","severity":"major","found_stage":"test"}]}"#;
    let revision = publish(&store, &task, &f, None, 0, proposal);
    let auth = authority(&task, &f, None);
    let pass = |note: &str| DraftInput {
        note: Some(note.into()),
        ..DraftInput::default()
    };
    // Until a defect is created the conclusion is still the user's choice.
    let next = store
        .save(&task, revision, pass("fine"), || Some(auth.clone()))
        .unwrap();
    assert_eq!(next, revision + 1);
    let created = br#"[{"kind":"defect","ordinal":0,"title":"broken link","defect_id":"11111111-1111-4111-8111-111111111111"}]"#;
    store
        .connection()
        .unwrap()
        .execute("UPDATE deliveries SET created=?1", [created])
        .unwrap();
    let blocked = DraftInput {
        conclusion: DraftConclusion::Blocked(BlockCategory::Upstream),
        reason: Some("waiting".into()),
        ..DraftInput::default()
    };
    assert!(matches!(
        store.save(&task, next, pass("fine after all"), || Some(auth.clone())),
        Err(StoreError::InvalidRevision)
    ));
    assert!(matches!(
        store.save(&task, next, blocked, || Some(auth.clone())),
        Err(StoreError::InvalidRevision)
    ));
    assert!(matches!(
        &record(&store, &task).draft,
        Some(Delivery::Pass { note, .. }) if note.as_deref() == Some("fine")
    ));
}

#[test]
fn a_running_turn_cannot_authorize_editing_or_submitting_the_retained_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let published = publish(&store, &task, &f, None, 0, PASS);
    let next = DirectFixture::new(&task.owner, "prompt-2", 0);
    let auth = authority(&task, &next, None);
    let turn = store.begin(&task, None, next.source, published).unwrap();
    let revision = turn.revision();
    // A real change, so only the running turn's authority can refuse the save.
    let edited = DraftInput {
        note: Some("edited while a new turn runs".into()),
        ..DraftInput::default()
    };
    assert!(matches!(
        store.save(&task, revision, edited, || Some(auth.clone())),
        Err(StoreError::InvalidClaim)
    ));
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::InvalidClaim)
    ));
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision);
    assert_eq!(saved.source, f.source);
    assert_eq!(saved.submission.state, SubmissionState::None);
}

#[test]
fn save_rejects_bad_field_values_and_missing_frozen_reference() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_fail_with_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    for bad in [
        fields(&[("report", FieldValue::File("report.bin".into()))]),
        fields(&[("report", FieldValue::Text("other.bin".into()))]),
        fields(&[]),
    ] {
        let outcome = store.save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Pass,
                fields: bad,
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        );
        assert!(
            matches!(outcome, Err(StoreError::InvalidRevision)),
            "{outcome:?}"
        );
    }
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision);
    assert!(matches!(&saved.draft, Some(Delivery::Fail { .. })));

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    for (conclusion, reason) in [
        (DraftConclusion::Fail, Some("   ".into())),
        (DraftConclusion::Fail, None),
        (
            DraftConclusion::Blocked(BlockCategory::Upstream),
            Some(" ".into()),
        ),
        (DraftConclusion::Blocked(BlockCategory::Upstream), None),
    ] {
        let outcome = store.save(
            &task,
            revision,
            DraftInput {
                conclusion,
                reason,
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        );
        assert!(
            matches!(outcome, Err(StoreError::InvalidRevision)),
            "{outcome:?}"
        );
    }
    assert!(matches!(
        store.save(&task, revision, DraftInput::default(), || Some(
            auth.clone()
        )),
        Err(StoreError::InvalidRevision)
    ));
    assert_eq!(record(&store, &task).revision, revision);
}

#[test]
fn save_blocked_requires_no_attachments_and_accepts_issue_category() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Blocked(BlockCategory::Upstream),
                reason: Some("waiting".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    assert!(matches!(
        &record(&store, &task).draft,
        Some(Delivery::Blocked {
            category: BlockCategory::Upstream,
            reason,
        }) if reason == "waiting"
    ));

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_fail_with_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    assert!(matches!(
        store.save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Blocked(BlockCategory::Upstream),
                reason: Some("waiting".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        ),
        Err(StoreError::InvalidRevision)
    ));

    let (_tmp, paths, mut task) = setup();
    task.owner.issue_id = Some(FIXED.into());
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let self_id = Uuid::parse_str(FIXED).unwrap();
    assert!(matches!(
        store.save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Blocked(BlockCategory::Issue(self_id)),
                reason: Some("waiting".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        ),
        Err(StoreError::InvalidRevision)
    ));
    let other = Uuid::new_v4();
    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Blocked(BlockCategory::Issue(other)),
                reason: Some("waiting".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert!(matches!(
        &record(&store, &task).draft,
        Some(Delivery::Blocked {
            category: BlockCategory::Issue(id),
            ..
        }) if *id == other
    ));
    assert_eq!(next, revision + 1);
}

#[test]
fn save_rejects_unchanged_draft_and_resets_submission_state() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let failed = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(failed.state, SubmissionState::Failed);
    store
        .record_manual_check(&task, revision, "checked")
        .unwrap();
    assert!(
        record(&store, &task)
            .submission
            .manually_checked_at
            .is_some()
    );
    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                note: Some("new".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    let saved = record(&store, &task);
    assert_eq!(saved.submission.state, SubmissionState::None);
    assert_eq!(saved.submission.step, None);
    assert_eq!(saved.submission.detail, None);
    assert_eq!(saved.submission.manually_checked_at, None);
    assert_eq!(saved.submission.note, None);
    assert_eq!(saved.confirmed_revision, None);
    assert!(matches!(
        &saved.draft,
        Some(Delivery::Pass { note, .. }) if note.as_deref() == Some("new")
    ));
    assert!(matches!(
        store.save(
            &task,
            next,
            DraftInput {
                note: Some("new".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        ),
        Err(StoreError::InvalidRevision)
    ));
    assert_eq!(record(&store, &task).revision, next);
}

#[test]
fn save_requires_authority_and_cas_revision() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(OPTIONAL_REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), b"bytes").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.bin"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let auth = authority(&task, &f, Some(OPTIONAL_REPORT_SCHEMA));
    let input = |note: &str| DraftInput {
        conclusion: DraftConclusion::Pass,
        fields: fields(&[("report", FieldValue::Text("report.bin".into()))]),
        note: Some(note.into()),
        ..DraftInput::default()
    };
    assert_eq!(snapshot_dirs(&store), 1);
    assert!(matches!(
        store.save(&task, revision, input("a"), || None),
        Err(StoreError::InvalidClaim)
    ));
    assert_eq!(snapshot_dirs(&store), 1, "a refused save touches no file");
    assert!(matches!(
        store.save(&task, revision + 1, input("b"), || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    assert_eq!(snapshot_dirs(&store), 1);
    let peer = DeliveryStore::open(&paths).unwrap();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let newer = peer
        .begin(
            &task,
            Some(OPTIONAL_REPORT_SCHEMA),
            retry.source.clone(),
            revision,
        )
        .unwrap();
    assert_eq!(newer.revision(), revision + 1);
    assert!(matches!(
        store.save(&task, revision, input("c"), || Some(auth.clone())),
        Err(StoreError::Conflict)
    ));
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision + 1);
    assert_eq!(saved.source, f.source);
    assert!(matches!(saved.draft, Some(Delivery::Pass { .. })));
    assert_eq!(snapshot_dirs(&store), 1);
}

#[test]
fn save_after_sending_is_conflict() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    store
        .connection()
        .unwrap()
        .execute("UPDATE submissions SET state='sending'", [])
        .unwrap();
    assert!(matches!(
        store.save(
            &task,
            revision,
            DraftInput {
                note: Some("late".into()),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        ),
        Err(StoreError::Conflict)
    ));
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision);
    assert_eq!(saved.submission.state, SubmissionState::Sending);
}

#[test]
fn save_validates_against_claim_schema() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_AND_SUMMARY), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), b"bytes").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.bin"},"summary":"old"}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let auth = authority(&task, &f, Some(REPORT_AND_SUMMARY));
    assert!(matches!(
        store.save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Pass,
                fields: fields(&[
                    ("report", FieldValue::Text("report.bin".into())),
                    ("summary", FieldValue::Number(1.into())),
                ]),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        ),
        Err(StoreError::InvalidRevision)
    ));
    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Pass,
                fields: fields(&[
                    ("report", FieldValue::Text("report.bin".into())),
                    ("summary", FieldValue::Text("new".into())),
                ]),
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    assert!(matches!(
        &record(&store, &task).draft,
        Some(Delivery::Pass { fields, .. })
            if fields.get("summary") == Some(&FieldValue::Text("new".into()))
                && fields.get("report") == Some(&FieldValue::File("report.bin".into()))
    ));
}
