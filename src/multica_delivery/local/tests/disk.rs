use super::*;
use std::time::{Duration, Instant};

fn candidate(store: &DeliveryStore, task: &DeliveryTask, size: u64) -> FrozenDelivery {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
        .unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let report = turn.path().join("files/report.html");
    File::create(report).unwrap().set_len(size).unwrap();
    let finish = f.finish();
    store
        .freeze(
            turn,
            &finish.current,
            finish.lifecycle,
            finish.pending_interaction,
        )
        .unwrap()
}

fn publish_report(store: &DeliveryStore, task: &DeliveryTask) -> (u64, PathBuf) {
    let frozen = candidate(store, task, 7);
    let path = store.root.join(format!(
        "snapshot-{}",
        frozen.files.as_ref().unwrap().id().unwrap()
    ));
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    (store.publish(frozen, &f.finish(), None).unwrap(), path)
}

fn committed_bytes(store: &DeliveryStore) -> u64 {
    store
        .connection()
        .unwrap()
        .query_row("SELECT used FROM quota", [], |row| row.get(0))
        .unwrap()
}

fn await_cleanup(done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "cleanup did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Even symlink_metadata can fail during a Windows directory removal. Observe
// the committed retirement (or the injected rollback) before checking the path.
fn assert_reclaimed(paths: &[PathBuf]) {
    for path in paths {
        assert_eq!(
            path.symlink_metadata().unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "expected reclaimed path: {}",
            path.display()
        );
    }
}

fn await_retirement(store: &DeliveryStore, path: PathBuf) {
    // A zero-length attachment has a real registration but never changes quota.
    await_cleanup(|| {
        store
            .connection()
            .unwrap()
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM delivery_resources WHERE kind='retired')",
                [],
                |row| row.get(0),
            )
            .unwrap()
    });
    assert_eq!(committed_bytes(store), 0);
    assert_reclaimed(&[path]);
}

#[test]
fn directory_limit_is_shared_and_rejected_begin_preserves_the_published_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (revision, _) = publish_report(&store, &task);
    let mut turns: Vec<_> = (0..128)
        .map(|_| store.begin_materials(&task).unwrap())
        .collect();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    // First the new turn has no slot. With one slot free the turn fits, but
    // retirement cannot be recorded: the entire replacement must roll back.
    for _ in 0..2 {
        assert!(
            matches!(
                peer.begin(
                    &task,
                    Some(REPORT_SCHEMA),
                    retry.source.clone(),
                    unedited(revision)
                ),
                Err(StoreError::File(FileError::DirectoryCapacity))
            ),
            "a 129th directory revoked the draft"
        );
        assert_eq!(record(&peer, &task).revision, revision);
        peer.open_attachment(&task.owner, &task.remote_task_id, revision, "report")
            .unwrap();
        assert_eq!(committed_bytes(&peer), 7);
        drop(turns.pop().unwrap());
    }
    let next = peer
        .begin(&task, Some(REPORT_SCHEMA), retry.source, unedited(revision))
        .unwrap();
    assert_eq!(next.revision(), revision + 1);
    await_cleanup(|| committed_bytes(&peer) == 0);
    peer.begin_materials(&task).unwrap();
}

fn with_writer_probe<T>(
    store: &DeliveryStore,
    label: &str,
    work: impl FnOnce() -> T,
) -> (T, usize) {
    let probe = Connection::open(store.root.join("delivery.db")).unwrap();
    probe.busy_timeout(Duration::ZERO).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let timer = std::thread::spawn(move || {
        let (mut writes, mut busy, mut longest) = (0, 0, Duration::ZERO);
        let mut last = Instant::now();
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            rx.recv_timeout(Duration::from_millis(5))
        {
            match probe.execute_batch("BEGIN IMMEDIATE; ROLLBACK") {
                Ok(()) => {
                    writes += 1;
                    longest = longest.max(last.elapsed());
                    last = Instant::now();
                }
                Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                    busy += 1
                }
                Err(e) => panic!("{e}"),
            }
        }
        (writes, busy, longest.max(last.elapsed()))
    });
    let start = Instant::now();
    let result = work();
    drop(tx);
    let (writes, busy, gap) = timer.join().unwrap();
    eprintln!(
        "{label}: {:?}; writer probes: {writes} admitted, {busy} busy, longest interval {gap:?}",
        start.elapsed()
    );
    (result, writes)
}

#[test]
fn shared_snapshot_limit_counts_candidates_and_admits_just_one_last_byte() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let max = files::MAX_ATTACHMENT_BYTES;
    let start = Instant::now();
    let frozen = candidate(&store, &task, max - 1);
    let mut held = Vec::new();
    let ((), writes) = with_writer_probe(&store, "5 copies", || {
        for i in 0..5 {
            let mut other = task.clone();
            other.remote_task_id = format!("material-{i}");
            let peer = DeliveryStore::open(&paths).unwrap();
            let turn = material_turn(&peer, &other, &["big"]);
            File::create(turn.output.path().join("files/big"))
                .unwrap()
                .set_len(max)
                .unwrap();
            held.push(peer.freeze_materials(turn).unwrap());
        }
    });
    eprintln!("600 MiB - 1 byte: {:?}", start.elapsed());
    assert!(
        writes > 0,
        "independent writer did not enter during the copies"
    );
    let peers = [
        DeliveryStore::open(&paths).unwrap(),
        DeliveryStore::open(&paths).unwrap(),
    ];
    let one = |peer: &DeliveryStore| {
        let turn = material_turn(peer, &task, &["last"]);
        fs::write(turn.output.path().join("files/last"), b"x").unwrap();
        turn
    };
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let freeze = |peer: &DeliveryStore| {
            let turn = one(peer);
            barrier.wait();
            peer.freeze_materials(turn)
        };
        peers
            .each_ref()
            .map(|peer| scope.spawn(move || freeze(peer)))
            .map(|thread| thread.join().unwrap())
    });
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "last byte was oversold"
    );
    assert!(
        results
            .iter()
            .any(|r| matches!(r, Err(StoreError::File(FileError::SnapshotCapacity))))
    );
    let (_other, other_paths, _) = setup();
    let independent = DeliveryStore::open(&other_paths).unwrap();
    independent.freeze_materials(one(&independent)).unwrap();
    drop(frozen);
    store.freeze_materials(one(&store)).unwrap();
    drop((held, results));
}

#[test]
fn fileless_replacement_publishes_in_the_last_directory_slot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, first.source.clone(), unedited(0))
        .unwrap();
    write_result(&turn, PASS);
    let revision = store.promote(turn, &first.finish()).unwrap();
    let held: Vec<_> = (0..127)
        .map(|_| store.begin_materials(&task).unwrap())
        .collect();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store
        .begin(&task, None, retry.source.clone(), unedited(revision))
        .unwrap();
    assert!(matches!(
        store.begin_materials(&task),
        Err(StoreError::File(FileError::DirectoryCapacity))
    ));
    write_result(&turn, PASS);
    let published = store
        .promote(turn, &retry.finish())
        .expect("a fileless draft needs no snapshot slot");
    let current = record(&store, &task);
    assert_eq!(published, revision + 2);
    assert_eq!(current.revision, published);
    assert_eq!(current.source, retry.source);
    assert!(current.draft.is_some());
    assert!(held.iter().all(|turn| turn.output.path().is_dir()));
}

#[test]
fn zero_length_report_transfers_a_snapshot_but_a_fileless_draft_does_not() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let empty = candidate(&store, &task, 0);
    let path = store.root.join(format!(
        "snapshot-{}",
        empty.files.as_ref().unwrap().id().unwrap()
    ));
    let revision = store.publish(empty, &f.finish(), None).unwrap();
    let mut other = task.clone();
    other.remote_task_id = "fileless".into();
    let turn = store
        .begin(&other, None, f.source.clone(), unedited(0))
        .unwrap();
    write_result(&turn, PASS);
    store.promote(turn, &f.finish()).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    assert_eq!(committed_bytes(&peer), 0);
    let registered: usize = peer
        .connection()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM delivery_resources", [], |r| r.get(0))
        .unwrap();
    assert_eq!(registered, 0);
    let snapshots: Vec<_> = fs::read_dir(&peer.root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(snapshots, [path.clone()]);
    let report = peer
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    assert_eq!(report.metadata().unwrap().len(), 0);
    drop(report);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let _turn = peer
        .begin(&task, Some(REPORT_SCHEMA), retry.source, unedited(revision))
        .unwrap();
    await_retirement(&peer, path);
}

#[test]
fn failed_retirement_is_retried_without_replaying_begin() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (revision, snapshot) = publish_report(&store, &task);
    let saved = store.root.join("held");
    fs::rename(&snapshot, &saved).unwrap();
    fs::write(&snapshot, b"not a directory").unwrap();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let next = store
        .begin(&task, Some(REPORT_SCHEMA), retry.source, unedited(revision))
        .unwrap();
    assert_eq!(next.revision(), revision + 1);
    assert!(
        store
            .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
            .is_err()
    );
    assert_eq!(fs::read(&snapshot).unwrap(), b"not a directory");
    assert_eq!(committed_bytes(&store), 7, "failed deletion returned quota");
    fs::remove_file(&snapshot).unwrap();
    fs::rename(saved, &snapshot).unwrap();
    let reopened = DeliveryStore::open(&paths).unwrap();
    await_retirement(&reopened, snapshot);
    assert_eq!(record(&reopened, &task).revision, revision + 1);
    assert!(next.path().exists());
}

#[test]
fn upgrading_v1_keeps_the_published_revision_bytes_and_unknown_directories() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (revision, snapshot) = publish_report(&store, &task);
    let unknown = store.root.join(format!("turn-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&unknown).unwrap();
    // Restore the v1 schema with a live draft, attachment and quota, but no later objects.
    super::submission::restore_legacy(&store, 1);
    drop(store);
    let reopened = super::submission::reopen_upgraded(&paths, 7);
    let detail = record(&reopened, &task);
    assert!(!detail.manual_only && !detail.is_editing());
    assert_eq!(detail.edit_generation, 0);
    assert_eq!(detail.revision, revision);
    let report = reopened
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    assert_eq!(std::io::read_to_string(report).unwrap().as_bytes(), &[0; 7]);
    // The new registry is usable and the old directory is not retroactively claimed.
    let turn = reopened.begin_materials(&task).unwrap();
    assert!(turn.output.path().is_dir() && unknown.is_dir() && snapshot.is_dir());
}

#[test]
fn v2_through_v8_keep_the_live_snapshot_slot_until_publication() {
    for version in 2..=8 {
        assert_live_snapshot_upgrade(version);
    }
}

#[test]
fn v9_keeps_the_live_snapshot_slot_until_publication() {
    assert_live_snapshot_upgrade(9);
}

fn assert_live_snapshot_upgrade(version: u32) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let frozen = candidate(&store, &task, 7);
    let id = frozen.files.as_ref().unwrap().id().unwrap();
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let slot = |db: &DeliveryStore| {
        db.connection()
            .unwrap()
            .query_row(
                "SELECT slot FROM delivery_resources
                     WHERE id=?1 AND kind='snapshot' AND bytes=7 AND task_key=?2",
                params![id, key],
                |row| row.get::<_, usize>(0),
            )
            .unwrap()
    };
    let original = slot(&store);
    super::submission::restore_legacy(&store, version);
    assert_eq!(slot(&store), original);
    drop(store);

    // The candidate retains its own slot lock across the second Store's migration.
    let reopened = super::submission::reopen_upgraded(&paths, 0);
    assert_eq!(slot(&reopened), original, "v{version}");
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = reopened.publish(frozen, &f.finish(), None).unwrap();
    assert_eq!(committed_bytes(&reopened), 7);
    let report = reopened
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    assert_eq!(std::io::read_to_string(report).unwrap().as_bytes(), &[0; 7]);
}

#[test]
fn deleted_before_accounting_is_reconciled_once_without_double_debit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (revision, old) = publish_report(&store, &task);
    let mut other = task.clone();
    other.remote_task_id = "untouched".into();
    let (_, kept) = publish_report(&store, &other);
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER lose_cleanup BEFORE DELETE ON delivery_resources
         WHEN OLD.kind='retired' BEGIN SELECT RAISE(ABORT,'accounting failed'); END;",
        )
        .unwrap();
    // Observe the failed accounting transaction, not merely the earlier unlink.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    store.connection().unwrap().rollback_hook(Some(move || {
        let _ = tx.try_send(());
    }));
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), retry.source, unedited(revision))
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5))
        .expect("no accounting rollback");
    assert_reclaimed(&[old]);
    assert_eq!(committed_bytes(&store), 14);
    store
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER lose_cleanup")
        .unwrap();
    let first = DeliveryStore::open(&paths).unwrap();
    let second = DeliveryStore::open(&paths).unwrap();
    await_cleanup(|| committed_bytes(&first) == 7);
    assert_eq!(committed_bytes(&second), 7);
    assert_eq!(record(&first, &task).revision, turn.revision());
    assert!(turn.path().is_dir() && kept.is_dir());
}

// This fixture spans multiple cleanup passes. Check for progress only on a
// slow pass, not by enumerating the directory on every poll. A lost follow-up
// must still fail, even when the first batch was reclaimed correctly.
fn await_abandoned_cleanup(store: &DeliveryStore, paths: &[PathBuf; 3], files: usize) {
    const PARENT_RESOURCES: usize = 3; // Live turn, materials and unpublished candidate.
    let start = Instant::now();
    let mut checkpoint = start;
    let mut previous = (files, paths.len());
    loop {
        let registrations: usize = store
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM delivery_resources", [], |row| {
                row.get(0)
            })
            .unwrap();
        let dirs = registrations
            .checked_sub(PARENT_RESOURCES)
            .expect("lost a live parent registration");
        if dirs == 0 {
            assert_reclaimed(paths);
            return;
        }
        if checkpoint.elapsed() >= Duration::from_secs(5) {
            let remaining = match fs::read_dir(paths[0].join("unrelated")) {
                Ok(entries) => entries.fold(0, |n, entry| {
                    entry.unwrap();
                    n + 1
                }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(e) => panic!("could not observe cleanup: {e}"),
            };
            eprintln!(
                "reclaim after {:?}: {remaining} files, {dirs} directories left",
                start.elapsed()
            );
            assert!(
                (remaining, dirs) < previous,
                "reclamation stalled: {previous:?}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "reclamation exceeded overall watchdog"
            );
            previous = (remaining, dirs);
            checkpoint = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn process_exit_reclaims_only_registered_unpublished_resources() {
    const EXTRA_FILES: usize = 1024;
    const CHILD: &str = "GOLD_BAND_DISK_FIXTURE";
    if let Some(dir) = std::env::var_os(CHILD) {
        // The parent supplied its own isolated root. Simulate abrupt exit without
        // terminating the test runner: leak only in this exact-filter child.
        let root = PathBuf::from(dir);
        let task: DeliveryTask =
            serde_json::from_slice(&fs::read(root.join("task.json")).unwrap()).unwrap();
        let (paths, _) = setup_in(&root);
        let store = DeliveryStore::open(&paths).unwrap();
        let turn = material_turn(&store, &task, &["file"]);
        // Provider output can be much larger than the manifest it registers.
        let extra = turn.output.path().join("unrelated");
        fs::create_dir(&extra).unwrap();
        for i in 0..EXTRA_FILES {
            File::create_new(extra.join(i.to_string())).unwrap();
        }
        let material = offer(&store, &task);
        let draft = candidate(&store, &task, 9);
        // Three resources belong to the parent and three to this child. The
        // parent's published file and unregistered directory consume no slot.
        let fill: Vec<_> = (6..128)
            .map(|_| store.begin_materials(&task).unwrap())
            .collect();
        assert!(matches!(
            store.begin_materials(&task),
            Err(StoreError::File(FileError::DirectoryCapacity))
        ));
        drop(fill);
        let abandoned = [
            turn.output.path().to_owned(),
            store
                .root
                .join(format!("snapshot-{}", material.files.id().unwrap())),
            store.root.join(format!(
                "snapshot-{}",
                draft.files.as_ref().unwrap().id().unwrap()
            )),
        ];
        fs::write(
            root.join("abandoned.json"),
            serde_json::to_vec(&abandoned).unwrap(),
        )
        .unwrap();
        std::mem::forget((turn, material, draft));
        return;
    }
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (revision, _) = publish_report(&store, &task);
    let turn = material_turn(&store, &task, &["live"]);
    let active = offer(&store, &task);
    let mut next = task.clone();
    next.remote_task_id = "other".into();
    let pending = candidate(&store, &next, 4);
    let unknown = store
        .root
        .join(format!("snapshot-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&unknown).unwrap();
    next.remote_task_id = "abandoned".into();
    fs::write(
        tmp.path().join("task.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    let child = crate::process::background_command(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(std::thread::current().name().unwrap())
        .arg("--nocapture")
        .env(CHILD, tmp.path())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let abandoned: [PathBuf; 3] =
        serde_json::from_slice(&fs::read(tmp.path().join("abandoned.json")).unwrap()).unwrap();
    assert!(abandoned.iter().all(|p| p.is_dir()));
    let (reopened, _) = with_writer_probe(&store, "reclaim abandoned resources", || {
        let start = Instant::now();
        let reopened = DeliveryStore::open(&paths).unwrap();
        eprintln!("reopen before reclamation: {:?}", start.elapsed());
        await_abandoned_cleanup(&reopened, &abandoned, EXTRA_FILES);
        reopened
    });
    assert!(turn.output.path().is_dir() && unknown.is_dir());
    assert!(
        store
            .root
            .join(format!("snapshot-{}", active.files.id().unwrap()))
            .is_dir()
    );
    assert!(record(&reopened, &next).draft.is_none());
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    reopened.publish(pending, &f.finish(), None).unwrap();
    let file = reopened
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    assert_eq!(std::io::read_to_string(file).unwrap().as_bytes(), &[0; 7]);
}
