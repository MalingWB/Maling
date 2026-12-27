use super::*;

fn snapshot_dir(store: &DeliveryStore, id: &str) -> std::path::PathBuf {
    store
        .root
        .join(files::managed_name(id, files::Managed::Snapshot).unwrap())
}

fn turn_dir(store: &DeliveryStore, id: &str) -> std::path::PathBuf {
    store
        .root
        .join(files::managed_name(id, files::Managed::Turn).unwrap())
}

fn inputs_dir(store: &DeliveryStore, id: &str) -> std::path::PathBuf {
    store
        .root
        .join(files::managed_name(id, files::Managed::Inputs).unwrap())
}

fn publish_with_file(
    store: &DeliveryStore,
    task: &DeliveryTask,
    prompt_id: &str,
    retry: u32,
    expected: u64,
) -> (u64, String) {
    let f = DirectFixture::new(&task.owner, prompt_id, retry);
    let turn = store
        .begin(task, Some(REPORT_SCHEMA), f.source.clone(), expected)
        .unwrap();
    fs::write(turn.path().join("files/report.html"), b"report bytes").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let id = record(store, task).snapshot_id.unwrap();
    (revision, id)
}

#[test]
fn startup_recovers_sending_removes_orphans_and_keeps_referenced() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (revision, kept) = publish_with_file(&store, &task, "prompt-1", 0, 0);
    let mut other = task.clone();
    other.remote_task_id = "remote-2".into();
    let f = DirectFixture::new(&other.owner, "prompt-2", 0);
    let turn = store.begin(&other, None, f.source.clone(), 0).unwrap();
    write_result(&turn, PASS);
    store.promote(turn, &f.finish()).unwrap();
    let orphan = uuid::Uuid::new_v4().to_string();
    let turn_id = uuid::Uuid::new_v4().to_string();
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE submissions SET state='sending', step='conclusion'",
            [],
        )
        .unwrap();
    fs::create_dir(snapshot_dir(&store, &orphan)).unwrap();
    fs::write(snapshot_dir(&store, &orphan).join("blob"), b"x").unwrap();
    fs::create_dir(turn_dir(&store, &turn_id)).unwrap();
    fs::write(turn_dir(&store, &turn_id).join("result.json"), b"{}").unwrap();
    // An input directory a crash left behind goes the way of a turn directory.
    let inputs = uuid::Uuid::new_v4().to_string();
    fs::create_dir(inputs_dir(&store, &inputs)).unwrap();
    fs::write(inputs_dir(&store, &inputs).join("spec.md"), b"input").unwrap();
    fs::write(store.root.join(".delivery-0.lock"), b"").unwrap();
    fs::write(store.root.join("notes.txt"), b"keep").unwrap();
    let root = store.root.clone();
    drop(store);
    crate::multica_delivery::local::cleanup::reset(&root);
    let reopened = DeliveryStore::open(&paths).unwrap();
    let recovered = record(&reopened, &task);
    assert_eq!(recovered.submission.state, SubmissionState::Unknown);
    assert_eq!(recovered.submission.step, Some(SubmissionStep::Conclusion));
    assert_eq!(recovered.submission.detail, Some(Stop::Interrupted));
    let other_saved = record(&reopened, &other);
    assert_eq!(other_saved.submission.state, SubmissionState::Unknown);
    assert_eq!(other_saved.submission.detail, Some(Stop::Interrupted));
    assert!(!snapshot_dir(&reopened, &orphan).exists());
    assert!(!turn_dir(&reopened, &turn_id).exists());
    assert!(!inputs_dir(&reopened, &inputs).exists());
    assert!(!reopened.root.join(".delivery-0.lock").exists());
    assert!(reopened.root.join("notes.txt").exists());
    assert!(snapshot_dir(&reopened, &kept).exists());
    let mut bytes = String::new();
    reopened
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap()
        .read_to_string(&mut bytes)
        .unwrap();
    assert_eq!(bytes, "report bytes");
}

#[test]
fn startup_maintenance_runs_once_per_root_per_process() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    fs::create_dir(turn_dir(&store, &id)).unwrap();
    let root = store.root.clone();
    drop(store);
    let again = DeliveryStore::open(&paths).unwrap();
    assert!(turn_dir(&again, &id).exists());
    drop(again);
    crate::multica_delivery::local::cleanup::reset(&root);
    let cleaned = DeliveryStore::open(&paths).unwrap();
    assert!(!turn_dir(&cleaned, &id).exists());
    let _ = task;
}

#[test]
fn legacy_database_is_replaced_and_old_rows_and_snapshots_are_dropped() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, old_snapshot) = publish_with_file(&store, &task, "prompt-1", 0, 0);
    let root = store.root.clone();
    drop(store);

    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = fs::remove_file(root.join(format!("delivery.db{suffix}")));
    }
    {
        let conn = rusqlite::Connection::open(root.join("delivery.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE deliveries (task_key BLOB PRIMARY KEY, revision INTEGER);
             INSERT INTO deliveries VALUES (X'01', 1);
             PRAGMA user_version = 10;",
        )
        .unwrap();
    }
    assert!(snapshot_dir_path(&root, &old_snapshot).exists());
    crate::multica_delivery::local::cleanup::reset(&root);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert!(
        reopened
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .is_none()
    );
    let version: i64 = reopened
        .connection()
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 100);
    let used: u64 = reopened
        .connection()
        .unwrap()
        .query_row("SELECT used FROM quota", [], |row| row.get(0))
        .unwrap();
    assert_eq!(used, 0);
    assert!(!snapshot_dir_path(&root, &old_snapshot).exists());
}

fn snapshot_dir_path(root: &std::path::Path, id: &str) -> std::path::PathBuf {
    root.join(files::managed_name(id, files::Managed::Snapshot).unwrap())
}

#[test]
fn fresh_root_opens_cleanly_and_existing_schema_is_reused() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (revision, snapshot) = publish_with_file(&store, &task, "prompt-1", 0, 0);
    let root = store.root.clone();
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    let saved = record(&reopened, &task);
    assert_eq!(saved.revision, revision);
    assert!(
        reopened
            .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
            .is_ok()
    );
    assert!(snapshot_dir_path(&root, &snapshot).exists());
}
