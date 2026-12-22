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
    assert_eq!(saved.version(), unedited(revision));
    assert!(!saved.has_missing_result());
    assert!(saved.draft.is_none());
    assert!(saved.submission.is_none());
}

#[test]
fn missing_result_success_advances_once() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    assert_eq!(turn.revision(), 1);
    assert_pending(&store, &task, 1);
    assert_eq!(store.promote(turn, &f.finish()).unwrap(), 2);
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let saved = record(&reopened, &task);
    assert_eq!(saved.task, task);
    assert_eq!(saved.revision, 2);
    assert!(saved.draft.is_none());
    assert!(saved.submission.is_none());
    assert!(saved.has_missing_result());
    assert_eq!(saved.source, f.source);
    assert_eq!(saved.output_schema, None);
    assert!(!saved.manual_only);
    assert_eq!(saved.edit_generation, 0);
    let empty: bool = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT result IS NULL AND snapshot_id IS NULL AND attachments IS NULL
                AND attachment_bytes=0 AND (SELECT used FROM quota)=0
                AND NOT EXISTS(SELECT 1 FROM delivery_resources)
                AND NOT EXISTS(SELECT 1 FROM delivery_operations)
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
            .begin(&task, Some(b"[]"), f.source.clone(), unedited(retry.into()))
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
    let turn = store
        .begin(&task, None, first.source.clone(), unedited(0))
        .unwrap();
    let candidate = freeze(&store, turn, &first.finish()).unwrap();
    let next = peer
        .begin(&task, None, retry.source.clone(), unedited(1))
        .unwrap();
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
    let turn = store
        .begin(&task, None, first.source.clone(), unedited(0))
        .unwrap();
    assert_eq!(store.promote(turn, &first.finish()).unwrap(), 2);
    assert!(matches!(
        peer.begin(&task, None, retry.source.clone(), unedited(1)),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        peer.begin(&task, None, first.source.clone(), unedited(2)),
        Err(StoreError::Conflict)
    ));
    let aborted = peer.begin_checked(&task, None, retry.source.clone(), unedited(2), |_| {
        Err(StoreError::InvalidSource)
    });
    assert!(matches!(aborted, Err(StoreError::InvalidSource)));
    let saved = record(&store, &task);
    assert!(saved.has_missing_result());
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.source, first.source);
    let next = peer
        .begin(&task, None, retry.source.clone(), saved.version())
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
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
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
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_pending(&reopened, &task, 1);
}

#[test]
fn publication_cannot_increment_past_the_last_sqlite_integer() {
    for with_result in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let first = DirectFixture::new(&task.owner, "prompt-1", 0);
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        drop(store.begin(&task, None, first.source, unedited(0)).unwrap());
        store
            .connection()
            .unwrap()
            .execute("UPDATE deliveries SET revision=?1", [i64::MAX - 1])
            .unwrap();
        let max = i64::MAX as u64;
        let turn = store
            .begin(&task, None, retry.source.clone(), unedited(max - 1))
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
fn freeze_and_publication_both_bind_the_full_task_raw_schema_source_and_revision() {
    use rusqlite::types::Value::{Blob, Integer, Null};

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut changed = task.clone();
    changed.flow_round += 1;
    let other = DirectFixture::new(&task.owner, "other", 0);
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let finish = f.finish();
    // Change exactly one fact while retaining the same lookup key. None and []
    // render identically, but neither can stand in for the original claim bytes.
    let explicit = Some(b"[]".as_slice());
    for (column, schema, value) in [
        ("task", None, Blob(store::encode(&changed).unwrap())),
        ("output_schema", None, Blob(b"[]".to_vec())),
        ("output_schema", explicit, Null),
        ("output_schema", explicit, Blob(b"[ ]".to_vec())),
        ("source", None, Blob(store::encode(&other.source).unwrap())),
        ("revision", None, Integer(2)),
        ("missing_result", None, Integer(1)),
    ] {
        for (after_freeze, with_result) in [(false, false), (true, false), (true, true)] {
            let turn = store
                .begin(&task, schema, f.source.clone(), unedited(0))
                .unwrap();
            if with_result {
                write_result(&turn, PASS);
            }
            let mutate = || {
                store
                    .connection()
                    .unwrap()
                    .execute(&format!("UPDATE deliveries SET {column}=?1"), [&value])
                    .unwrap();
            };
            if after_freeze {
                let candidate = freeze(&store, turn, &finish).unwrap();
                mutate();
                assert!(
                    matches!(
                        store.publish(candidate, &finish, None),
                        Err(StoreError::Conflict)
                    ),
                    "CAS: {column} {schema:?} with_result={with_result}"
                );
            } else {
                mutate();
                assert!(
                    matches!(freeze(&store, turn, &finish), Err(StoreError::Conflict)),
                    "preflight: {column} {schema:?}"
                );
            }
            if column == "missing_result" {
                assert!(missing_row_matches(&store, &task, 1, &f.source));
                assert!(matches!(
                    store.load(&task.owner, &task.remote_task_id),
                    Err(StoreError::Corrupt)
                ));
            } else {
                let saved = record(&store, &task);
                assert_eq!(saved.revision, if column == "revision" { 2 } else { 1 });
                assert!(!saved.has_missing_result());
                assert!(saved.draft.is_none());
            }
            store
                .connection()
                .unwrap()
                .execute("DELETE FROM deliveries", [])
                .unwrap();
        }
    }
}

// Inspect the original binding directly: a corrupt row must not be projected by load.
fn missing_row_matches(
    store: &DeliveryStore,
    task: &DeliveryTask,
    revision: u64,
    source: &DeliverySource,
) -> bool {
    store
        .connection()
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND task=?2 AND revision=?3
            AND source=?4 AND output_schema IS NULL AND missing_result=1 AND result IS NULL
            AND snapshot_id IS NULL AND attachments IS NULL AND attachment_bytes=0)",
            params![
                store::key(&task.owner, &task.remote_task_id).unwrap(),
                store::encode(task).unwrap(),
                revision,
                store::encode(source).unwrap(),
            ],
            |row| row.get(0),
        )
        .unwrap()
}

#[track_caller]
fn assert_corrupt_missing_survives_retry(
    store: &DeliveryStore,
    task: &DeliveryTask,
    revision: u64,
    source: &DeliverySource,
) {
    assert!(missing_row_matches(store, task, revision, source));
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let loaded = store
        .load(&task.owner, &task.remote_task_id)
        .map(|row| row.map(|saved| (saved.revision, saved.has_missing_result())));
    let begun = store
        .begin(task, None, retry.source, unedited(revision))
        .map(|turn| turn.revision());
    let unchanged = missing_row_matches(store, task, revision, source);
    assert!(
        matches!(loaded, Err(StoreError::Corrupt))
            && matches!(begun, Err(StoreError::Corrupt))
            && unchanged,
        "load={loaded:?}, retry begin={begun:?}, original row unchanged={unchanged}"
    );
}

#[test]
fn missing_integrity_foreign_run_source_rejected_by_load_and_retry() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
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
    assert_corrupt_missing_survives_retry(&store, &task, revision, &foreign.source);
}

#[test]
fn missing_integrity_first_revision_marker_rejected_by_load_and_retry() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    assert_eq!(turn.revision(), 1);
    drop(turn);
    assert_pending(&store, &task, 1);
    store
        .connection()
        .unwrap()
        .execute("UPDATE deliveries SET missing_result=1", [])
        .unwrap();
    assert_corrupt_missing_survives_retry(&store, &task, 1, &f.source);
}

#[test]
fn inconsistent_missing_rows_cannot_be_loaded_or_erased_by_an_ordinary_retry() {
    for damage in [
        "missing_result=2",
        "missing_result=0.5",
        "attachments=X'5B5D'",
        "attachment_bytes=1",
        "snapshot_id='unexpected'",
        "defects_confirmed=1",
        "edit_generation=1",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store
            .begin(&task, None, f.source.clone(), unedited(0))
            .unwrap();
        let revision = store.promote(turn, &f.finish()).unwrap();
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
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        assert!(
            store
                .begin(&task, None, retry.source, unedited(revision))
                .is_err(),
            "{damage}"
        );
        let current: u64 = store
            .connection()
            .unwrap()
            .query_row("SELECT revision FROM deliveries", [], |row| row.get(0))
            .unwrap();
        assert_eq!(current, revision, "{damage}");
    }
}

#[test]
fn missing_marker_on_a_real_draft_blocks_reading_or_replacing_the_attachment() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
        .unwrap();
    fs::write(turn.path().join("files/report.html"), b"original").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let open = || store.open_attachment(&task.owner, &task.remote_task_id, revision, "report");
    store
        .connection()
        .unwrap()
        .execute("UPDATE deliveries SET missing_result=1", [])
        .unwrap();
    assert!(matches!(
        store.load(&task.owner, &task.remote_task_id),
        Err(StoreError::Corrupt)
    ));
    assert!(open().is_err());
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    assert!(
        store
            .begin(&task, Some(REPORT_SCHEMA), retry.source, unedited(revision))
            .is_err()
    );
    store
        .connection()
        .unwrap()
        .execute("UPDATE deliveries SET missing_result=0", [])
        .unwrap();
    assert_eq!(
        std::io::read_to_string(open().unwrap()).unwrap(),
        "original"
    );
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
            .begin(
                &task,
                Some(REPORT_SCHEMA),
                f.source.clone(),
                unedited(retry as u64),
            )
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
fn missing_material_manifest_or_authorized_blob_is_not_a_missing_result() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let producer = store.begin_materials(&task).unwrap();
    assert!(matches!(
        store.freeze_materials(producer),
        Err(StoreError::File(FileError::Io(ErrorKind::NotFound)))
    ));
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
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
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

#[test]
fn non_file_result_is_not_absence() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    #[cfg(windows)]
    assert!(fs::rename(turn.path().join("files"), turn.path().join("original")).is_err());
    fs::create_dir(turn.path().join("result.json")).unwrap();
    assert!(matches!(
        store.promote(turn, &f.finish()),
        Err(StoreError::File(FileError::UnsafeFile))
    ));
    assert_pending(&store, &task, 1);
}

#[cfg(unix)] // Windows pins these directory handles without FILE_SHARE_DELETE.
#[test]
fn missing_or_substituted_files_anchor_cannot_confirm_missing_result() {
    for substitute in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store
            .begin(&task, None, f.source.clone(), unedited(0))
            .unwrap();
        let files = turn.path().join("files");
        fs::rename(&files, turn.path().join("original")).unwrap();
        if substitute {
            fs::create_dir(&files).unwrap();
        }
        let result = store.promote(turn, &f.finish());
        if substitute {
            assert!(matches!(result, Err(StoreError::File(FileError::Changed))));
        } else {
            assert!(matches!(
                result,
                Err(StoreError::File(FileError::Io(ErrorKind::NotFound)))
            ));
        }
        assert_pending(&store, &task, 1);
    }
}
