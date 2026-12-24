use super::*;
use crate::multica_delivery::{DeliveryError, MAX_DELIVERY_BYTES};
use std::io::ErrorKind;

fn freeze(
    store: &DeliveryStore,
    turn: DeliveryTurn,
    finish: &DeliveryFinish<'_>,
) -> Result<FrozenDelivery, StoreError> {
    store.freeze(
        turn,
        &finish.current,
        finish.lifecycle,
        finish.pending_interaction,
    )
}

#[track_caller]
fn assert_pending(store: &DeliveryStore, task: &DeliveryTask, revision: u64) {
    let saved = record(store, task);
    assert_eq!(saved.revision, revision);
    assert!(!saved.has_missing_result());
    assert!(saved.draft.is_none());
    assert_eq!(saved.submission.state, SubmissionState::None);
}

#[test]
fn missing_result_success_advances_once() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    assert_eq!(turn.revision(), 1);
    assert_pending(&store, &task, 1);
    assert_eq!(store.promote(turn, &f.finish()).unwrap(), 2);
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let saved = record(&reopened, &task);
    assert_eq!(saved.task, task);
    assert_eq!(saved.revision, 2);
    assert!(saved.draft.is_none());
    assert_eq!(saved.submission.state, SubmissionState::None);
    assert!(saved.has_missing_result());
    assert_eq!(saved.source, f.source);
    assert_eq!(saved.output_schema, None);
    assert!(saved.attachments.is_empty());
    assert!(saved.snapshot_id.is_none());
    let empty: bool = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT result IS NULL AND snapshot_id IS NULL AND attachments IS NULL
                AND attachment_bytes=0 AND (SELECT used FROM quota)=0
         FROM deliveries",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(empty);
}

#[test]
fn missing_result_freeze_needs_a_matching_success_before_publication() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    for retry in 0..=1 {
        let f = DirectFixture::new(&task.owner, "prompt-1", retry);
        let turn = store
            .begin(&task, Some(b"[]"), f.source.clone(), retry.into())
            .unwrap();
        let revision = turn.revision();
        let path = turn.path().to_owned();
        let mut running = f.run.clone();
        running.status = crate::domain::RunStatus::Running;
        running.outcome = None;
        running.execution.phase = crate::runtime::RuntimeExecutionPhase::RunningNode;
        let mut early = f.finish();
        early.current.run = &running;
        let candidate = freeze(&store, turn, &early).unwrap();
        assert!(candidate.files.is_none());
        assert!(!path.exists());
        let peer = DeliveryStore::open(&paths).unwrap();
        assert_pending(&peer, &task, revision);
        if retry == 0 {
            assert!(matches!(
                store.publish(candidate, &early, None),
                Err(StoreError::InvalidSource)
            ));
            assert_pending(&peer, &task, revision);
        } else {
            assert_eq!(
                store.publish(candidate, &f.finish(), None).unwrap(),
                revision + 1
            );
            let saved = record(&peer, &task);
            assert!(saved.has_missing_result());
            assert_eq!(saved.revision, revision + 1);
            assert_eq!(saved.output_schema.as_deref(), Some(b"[]".as_slice()));
            assert_eq!(saved.source, f.source);
        }
    }
}

#[test]
fn late_missing_candidate_cannot_replace_a_newer_published_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store.begin(&task, None, first.source.clone(), 0).unwrap();
    let candidate = freeze(&store, turn, &first.finish()).unwrap();
    let next = peer.begin(&task, None, retry.source.clone(), 1).unwrap();
    write_result(&next, PASS);
    assert_eq!(peer.promote(next, &retry.finish()).unwrap(), 3);
    assert!(matches!(
        store.publish(candidate, &first.finish(), None),
        Err(StoreError::Conflict)
    ));
    let saved = record(&store, &task);
    assert_eq!(saved.revision, 3);
    assert_eq!(saved.source, retry.source);
    assert!(!saved.has_missing_result());
    assert!(matches!(saved.draft, Some(Delivery::Pass { .. })));
}

#[test]
fn only_a_committed_fresh_retry_revokes_confirmed_missing_result() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store.begin(&task, None, first.source.clone(), 0).unwrap();
    assert_eq!(store.promote(turn, &first.finish()).unwrap(), 2);
    assert!(matches!(
        peer.begin(&task, None, retry.source.clone(), 1),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        peer.begin(&task, None, first.source.clone(), 2),
        Err(StoreError::Conflict)
    ));
    let aborted = peer.begin_checked::<StoreError>(&task, None, retry.source.clone(), 2, |_| {
        Err(StoreError::InvalidSource)
    });
    assert!(matches!(aborted, Err(StoreError::InvalidSource)));
    let saved = record(&store, &task);
    assert!(saved.has_missing_result());
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.source, first.source);
    let next = peer
        .begin(&task, None, retry.source.clone(), saved.revision)
        .unwrap();
    assert_eq!(next.revision(), 3);
    assert_pending(&store, &task, 3);
    write_result(&next, PASS);
    assert_eq!(peer.promote(next, &retry.finish()).unwrap(), 4);
    let current = record(&store, &task);
    assert!(!current.has_missing_result());
    assert!(current.draft.is_some());
}

#[test]
fn missing_result_publication_rollback_leaves_no_terminal_fact_after_restart() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_missing AFTER UPDATE ON deliveries WHEN NEW.missing_result=1
         BEGIN SELECT RAISE(ABORT,'publication aborted'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.promote(turn, &f.finish()),
        Err(StoreError::Sqlite(_))
    ));
    let root = store.root.clone();
    drop(store);
    crate::multica_delivery::local::cleanup::reset(&root);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_pending(&reopened, &task, 1);
}

#[test]
fn save_completes_a_confirmed_missing_result_with_a_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    assert_eq!(store.promote(turn, &f.finish()).unwrap(), 2);
    let live = || Some(authority(&task, &f, None));
    let saved = store.save(&task, 2, DraftInput::default(), live).unwrap();
    assert_eq!(saved, 3);
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    let record = record(&store, &task);
    assert_eq!(record.revision, 3);
    assert!(!record.has_missing_result());
    assert!(matches!(
        &record.draft,
        Some(Delivery::Pass { fields, note }) if fields.is_empty() && note.is_none()
    ));
    assert_eq!(record.submission.state, SubmissionState::None);
}

#[test]
fn save_completing_a_missing_result_still_enforces_the_claim_schema() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    assert_eq!(store.promote(turn, &f.finish()).unwrap(), 2);
    let live = || Some(authority(&task, &f, Some(REPORT_SCHEMA)));
    assert!(matches!(
        store.save(&task, 2, DraftInput::default(), live),
        Err(StoreError::InvalidRevision)
    ));
    let current = record(&store, &task);
    assert_eq!(current.revision, 2);
    assert!(current.has_missing_result());
    assert!(current.draft.is_none());
}

#[test]
fn submit_on_missing_result_is_not_found() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    store.promote(turn, &f.finish()).unwrap();
    let result = store.submit(
        &task,
        2,
        || Some(authority(&task, &f, None)),
        |_| panic!("verify must not run"),
        |_| panic!("upload must not run"),
        |_| panic!("create must not run"),
        |_| panic!("send must not run"),
    );
    assert!(matches!(result, Err(StoreError::NotFound)));
    assert_eq!(
        record(&store, &task).submission.state,
        SubmissionState::None
    );
}

#[test]
fn publication_cannot_increment_past_the_last_sqlite_integer() {
    for with_result in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let first = DirectFixture::new(&task.owner, "prompt-1", 0);
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        drop(store.begin(&task, None, first.source, 0).unwrap());
        store
            .connection()
            .unwrap()
            .execute("UPDATE deliveries SET revision=?1", [i64::MAX - 1])
            .unwrap();
        let max = i64::MAX as u64;
        let turn = store
            .begin(&task, None, retry.source.clone(), max - 1)
            .unwrap();
        assert_eq!(turn.revision(), max);
        if with_result {
            write_result(&turn, PASS);
        }
        assert!(matches!(
            store.promote(turn, &retry.finish()),
            Err(StoreError::Conflict)
        ));
        assert_pending(&store, &task, max);
    }
}

#[test]
fn invalid_or_oversized_result_and_missing_attachment_keep_their_file_errors() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let oversized = vec![b' '; MAX_DELIVERY_BYTES + 1];
    for (retry, (bytes, expected)) in [
        (
            b"{".as_slice(),
            FileError::Delivery(DeliveryError::InvalidJson),
        ),
        (
            oversized.as_slice(),
            FileError::Delivery(DeliveryError::TooLarge),
        ),
        (
            br#"{"conclusion":"pass","fields":{"report":{"file":"missing.html"}}}"#.as_slice(),
            FileError::Io(ErrorKind::NotFound),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let f = DirectFixture::new(&task.owner, "prompt-1", retry as u32);
        let turn = store
            .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), retry as u64)
            .unwrap();
        write_result(&turn, bytes);
        let result = store.promote(turn, &f.finish());
        assert!(
            matches!(&result, Err(StoreError::File(error)) if error == &expected),
            "{result:?}"
        );
        assert_pending(&store, &task, retry as u64 + 1);
    }
}

#[test]
fn non_file_result_is_not_absence() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    fs::create_dir(turn.path().join("result.json")).unwrap();
    assert!(matches!(
        store.promote(turn, &f.finish()),
        Err(StoreError::File(FileError::UnsafeFile))
    ));
    assert_pending(&store, &task, 1);
}

#[test]
fn foreign_run_source_in_a_missing_row_is_rejected_by_load() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    let revision = store.promote(turn, &f.finish()).unwrap();
    assert_eq!(revision, 2);
    assert!(record(&store, &task).has_missing_result());

    let mut other = task.owner.clone();
    other.run_uuid = uuid::Uuid::new_v4().to_string();
    let foreign = DirectFixture::new(&other, "prompt-1", 0);
    assert!(foreign.source.validate(&other));
    assert!(!foreign.source.validate(&task.owner));
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET source=?1",
            [store::encode(&foreign.source).unwrap()],
        )
        .unwrap();
    assert!(matches!(
        store.load(&task.owner, &task.remote_task_id),
        Err(StoreError::Corrupt)
    ));
    // A fresh retry replaces the damaged row with the source of its own turn.
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    store.begin(&task, None, retry.source, revision).unwrap();
    assert!(store.load(&task.owner, &task.remote_task_id).is_ok());
}

#[test]
fn inconsistent_missing_rows_are_rejected_by_load() {
    for damage in [
        "result=X'5B5D'",
        "attachments=X'5B5D'",
        "snapshot_id='unexpected'",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
        store.promote(turn, &f.finish()).unwrap();
        store
            .connection()
            .unwrap()
            .execute(&format!("UPDATE deliveries SET {damage}"), [])
            .unwrap();
        assert!(
            matches!(
                store.load(&task.owner, &task.remote_task_id),
                Err(StoreError::Corrupt)
            ),
            "{damage}"
        );
    }
}

#[test]
fn missing_material_manifest_or_authorized_blob_is_not_a_missing_result() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let producer = material_turn(&store, &task, &["report.html"]);
    let materials = Arc::new(store.freeze_materials(producer).unwrap());
    let id = &materials.files.attachments[0].field;
    let result = serde_json::json!({"conclusion":"pass","fields":{"report":{"material_id":id}}});
    let dir = files::managed_name(materials.files.id().unwrap(), false).unwrap();
    let mut entries = fs::read_dir(store.root.join(dir)).unwrap();
    let blob = entries.next().unwrap().unwrap().path();
    assert!(entries.next().is_none());
    drop(entries);
    fs::remove_file(blob).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap()
        .with_materials(materials)
        .unwrap();
    write_result(&turn, result.to_string().as_bytes());
    assert!(matches!(
        store.promote(turn, &f.finish()),
        Err(StoreError::File(FileError::Io(ErrorKind::NotFound)))
    ));
    assert_pending(&store, &task, 1);
}
