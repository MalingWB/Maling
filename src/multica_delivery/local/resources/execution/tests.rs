use super::*;
use crate::multica_delivery::local::{DeliveryStore, submission::operation_scope, tests::setup};
use crate::process::{ManagedProcessGroup, background_command};
use std::io::Read;
use std::time::Instant;

// Model the database immediately after the first creation Intent commits. The
// end-to-end submission tests own the ticket, proposal and receipt protocol.
fn fixture() -> (tempfile::TempDir, Arc<Registry>, Vec<u8>, Uuid) {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let id = Uuid::new_v4();
    {
        let db = store.connection().unwrap();
        db.execute(
            "INSERT INTO deliveries (task_key,task,revision,source,result,confirmation_generation,defects_confirmed)
             VALUES (?1,?2,1,x'00',x'00',1,1)",
            params![key, store::encode(&task).unwrap()],
        ).unwrap();
        db.execute(
            "INSERT INTO delivery_operations
             (task_key,scope,remote_task_id,revision,operation_id,mode,state,step_ordinal,updated_at)
             VALUES (?1,?2,?3,1,?4,'explicit','intent',0,0)",
            params![key, operation_scope(&task.owner).unwrap(), task.remote_task_id, id.to_string()],
        ).unwrap();
    }
    (tmp, store.registry, key, id)
}

fn transition(registry: &Registry, state: &str, ordinal: Option<usize>) {
    assert_eq!(
        registry
            .connection()
            .unwrap()
            .execute(
                "UPDATE delivery_operations SET state=?1, step_ordinal=?2,
            ready_proof=CASE WHEN ?1='ready' THEN zeroblob(32) END",
                params![state, ordinal],
            )
            .unwrap(),
        1
    );
}

fn count(registry: &Registry) -> usize {
    registry
        .connection()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM delivery_resources WHERE kind=?1",
            [EXECUTION],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn original_slot_survives_ready_and_never_owns_a_directory() {
    let (_tmp, registry, key, id) = fixture();
    let peer = Registry::open(&registry.root).unwrap();
    assert!(registry.execution(&key, id, false).is_err());
    let slot = registry.execution(&key, id, true).unwrap();
    let identity = slot.identity();
    assert!(
        fs::read_dir(&registry.root)
            .unwrap()
            .all(|p| !p.unwrap().path().is_dir())
    );
    let unrelated = registry
        .root
        .join(files::managed_name(&id.to_string(), false).unwrap());
    fs::create_dir(&unrelated).unwrap();
    let marker = unrelated.join("unrelated");
    fs::write(&marker, b"keep").unwrap();
    assert!(matches!(
        peer.execution(&key, id, true),
        Err(StoreError::Conflict)
    ));
    peer.sweep().unwrap();
    slot.check().unwrap();
    transition(&registry, "ready", Some(0));
    for contender in [&registry, &peer] {
        assert!(matches!(
            contender.execution(&key, id, false),
            Err(StoreError::Conflict)
        ));
    }
    let observed = slot.resource.clone();
    drop(slot);
    peer.sweep().unwrap();
    peer.reclaim(&observed, true).unwrap(); // candidate read before Intent became Ready
    assert_eq!(count(&peer), 1);
    assert!(peer.execution(&key, Uuid::new_v4(), false).is_err());
    assert!(peer.execution(&key[1..], id, false).is_err());
    let resumed = peer.execution(&key, id, false).unwrap();
    assert_eq!(resumed.identity(), identity);
    transition(&peer, "intent", None);
    transition(&peer, "accepted", None);
    drop(resumed);
    assert_eq!(count(&peer), 0);
    assert_eq!(fs::read(marker).unwrap(), b"keep");
}

#[test]
fn only_the_first_confirmed_creation_intent_can_register_and_terminal_drops_release_it() {
    let (_tmp, registry, key, id) = fixture();
    for change in [
        "UPDATE delivery_operations SET step_ordinal=1",
        "UPDATE delivery_operations SET mode='automatic'",
        "UPDATE delivery_operations SET revision=2",
        "UPDATE deliveries SET snapshot_id='has-a-snapshot'",
        "UPDATE deliveries SET defects_confirmed=0,confirmation_generation=2",
    ] {
        let db = registry.connection().unwrap();
        db.execute_batch("UPDATE delivery_operations SET step_ordinal=0,mode='explicit',revision=1;
                          UPDATE deliveries SET snapshot_id=NULL,defects_confirmed=1,confirmation_generation=1;").unwrap();
        db.execute(change, []).unwrap();
        drop(db);
        assert!(registry.execution(&key, id, true).is_err(), "{change}");
        assert_eq!(count(&registry), 0);
    }
    for state in ["not_sent", "rejected", "unknown"] {
        let (_tmp, registry, key, id) = fixture();
        let slot = registry.execution(&key, id, true).unwrap();
        transition(&registry, state, Some(0));
        drop(slot);
        assert_eq!(count(&registry), 0, "{state}");
        assert!(registry.execution(&key, id, true).is_err());
    }
}

#[test]
fn missing_integrity_sweep_retains_abandoned_intent_slot_until_marker_repair() {
    let (_tmp, registry, key, id) = fixture();
    let mut slot = registry.execution(&key, id, true).unwrap();
    let original = slot.resource.slot;
    drop(slot.lock.take()); // Process exit leaves the first Intent and its registration.
    drop(slot);
    let set_missing = |missing: bool| {
        assert_eq!(
            registry
                .connection()
                .unwrap()
                .execute(
                    "UPDATE deliveries SET missing_result=?1 WHERE task_key=?2",
                    params![missing, key],
                )
                .unwrap(),
            1
        );
    };
    set_missing(true);
    registry.sweep().unwrap();
    assert_eq!(
        registered_slot(&registry.connection().unwrap(), &key, &id.to_string()).unwrap(),
        Some(original)
    );
    set_missing(false);
    registry.sweep().unwrap();
    assert_eq!(count(&registry), 0);
}

#[test]
fn deferred_cleanup_retains_the_rejected_operation_until_replacement_is_safe() {
    use crate::multica_delivery::local::submission::release_for_replacement;

    let (_tmp, registry, key, id) = fixture();
    let slot = registry.execution(&key, id, true).unwrap();
    transition(&registry, "rejected", Some(0));
    let mut peer = store::open(&registry.root).unwrap();
    let tx = peer
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (scope, task): (Vec<u8>, String) = tx
        .query_row(
            "SELECT scope,remote_task_id FROM delivery_operations WHERE task_key=?1",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let replace = |tx: &Transaction<'_>| release_for_replacement(tx, &key, &scope, &task, Some(1));
    // This writer must not block Drop, and cannot throw away the cleanup binding.
    let (done, wait) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        drop(slot);
        let _ = done.send(());
    });
    let result = wait.recv_timeout(Duration::from_secs(1));
    assert!(matches!(replace(&tx), Err(StoreError::Conflict)));
    drop(tx);
    handle.join().unwrap();
    result.expect("execution destructor waited for the writer");
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(&registry) != 0 {
        assert!(
            Instant::now() < deadline,
            "deferred execution cleanup stalled"
        );
        std::thread::yield_now();
    }
    let tx = peer.transaction().unwrap();
    let state: String = tx
        .query_row("SELECT state FROM delivery_operations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "rejected");
    replace(&tx).unwrap();
}

#[test]
fn missing_or_replaced_file_and_damaged_registration_do_not_restore_the_original_identity() {
    let (tmp, registry, key, id) = fixture();
    let slot = registry.execution(&key, id, true).unwrap();
    let identity = slot.identity();
    let path = registry
        .root
        .join(format!(".delivery-{}.lock", slot.resource.slot));
    transition(&registry, "ready", Some(0));
    drop(slot);
    let saved = tmp.path().join("saved");
    fs::rename(&path, &saved).unwrap();
    assert!(matches!(
        registry.execution(&key, id, false),
        Err(StoreError::Corrupt)
    ));
    assert!(!path.exists());
    fs::hard_link(&saved, &path).unwrap();
    assert!(registry.execution(&key, id, false).is_err());
    fs::remove_file(&path).unwrap();
    fs::copy(&saved, &path).unwrap();
    let mut replacement = registry.execution(&key, id, false).unwrap();
    assert_ne!(replacement.identity(), identity); // the original Ready proof will not match
    registry
        .connection()
        .unwrap()
        .execute("UPDATE delivery_resources SET task_key=x'ff'", [])
        .unwrap();
    assert!(matches!(replacement.check(), Err(StoreError::Corrupt)));
    drop(replacement.lock.take()); // no normal cleanup, as on process exit
    transition(&registry, "intent", Some(1));
    registry.sweep().unwrap();
    assert_eq!(count(&registry), 1);
    assert!(registry.execution(&key, id, false).is_err());
    let db = registry.connection().unwrap();
    db.execute("UPDATE delivery_resources SET task_key=?1", [&key])
        .unwrap();
    db.execute(
        "UPDATE delivery_operations SET operation_id=?1",
        [Uuid::new_v4().to_string()],
    )
    .unwrap();
    drop(db);
    registry.sweep().unwrap();
    assert_eq!(count(&registry), 1);
}

#[test]
fn old_rows_and_index_survive_upgrade_and_all_kinds_share_the_same_capacity() {
    let (_tmp, registry, key, id) = fixture();
    {
        let mut db = registry.connection().unwrap();
        let tx = db.transaction().unwrap();
        let mut original = Vec::new();
        for slot in 0..MAX_SLOTS - 1 {
            let kind = [TURN, SNAPSHOT, RETIRED][slot % 3];
            let row = Resource {
                slot,
                id: Uuid::new_v4().to_string(),
                kind: kind.into(),
                bytes: if kind == TURN { 0 } else { 3 },
                task_key: (kind != TURN).then(|| key.clone()),
            };
            row.insert(&tx).unwrap();
            original.push(row);
        }
        upgrade_execution(&tx).unwrap();
        for row in original {
            assert!(row.deletable(&tx).unwrap());
        }
        tx.prepare("SELECT snapshot_id FROM deliveries INDEXED BY deliveries_snapshot_id WHERE snapshot_id IS NOT NULL").unwrap();
        let plan = tx
            .prepare(&format!("EXPLAIN QUERY PLAN {SWEEP_SQL}"))
            .unwrap()
            .query_map([EXECUTION], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|s| s.starts_with("SEARCH o ") && s.contains("task_key=?")),
            "{plan:?}"
        );
        tx.commit().unwrap();
    }
    let slot = registry.execution(&key, id, true).unwrap();
    let observed = slot.resource.clone();
    assert_eq!(observed.slot, MAX_SLOTS - 1);
    assert!(matches!(
        registry.turn(),
        Err(StoreError::File(FileError::DirectoryCapacity))
    ));
    transition(&registry, "rejected", Some(0));
    drop(slot);
    let turn = registry.turn().unwrap();
    assert_eq!(turn.resource.slot, observed.slot);
    assert!(matches!(
        registry.execution(&key, id, true),
        Err(StoreError::File(FileError::DirectoryCapacity))
    ));
    let path = turn.path().to_owned();
    turn.detach();
    assert!(registry.reclaim(&observed, true).is_err());
    assert!(path.is_dir());
    assert_eq!(count(&registry), 0);
}

#[test]
fn active_process_excludes_resume_and_crashed_intent_loses_only_the_slot() {
    const CHILD: &str = "GOLD_BAND_EXECUTION_SLOT_CHILD_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        assert!(std::env::args().any(|arg| arg == "--exact"));
        let registry = Registry::open(Path::new(&root)).unwrap();
        let (key, id): (Vec<u8>, String) = registry
            .connection()
            .unwrap()
            .query_row(
                "SELECT task_key,operation_id FROM delivery_operations",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let _held = registry
            .execution(&key, Uuid::parse_str(&id).unwrap(), true)
            .unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        panic!("parent released child unexpectedly");
    }
    let (_tmp, registry, key, id) = fixture();
    let mut command = background_command(std::env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg(std::thread::current().name().unwrap())
        .arg("--nocapture")
        .env(CHILD, &registry.root)
        .stdin(std::process::Stdio::piped());
    let mut child = ManagedProcessGroup::spawn(&mut command).unwrap();
    let _pipe = child.take_stdin().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while count(&registry) == 0 {
        assert!(Instant::now() < deadline, "child never registered");
        assert_eq!(child.wait_timeout(Duration::from_millis(20)).unwrap(), None);
    }
    registry.sweep().unwrap();
    assert_eq!(count(&registry), 1);
    transition(&registry, "ready", Some(0));
    assert!(matches!(
        registry.execution(&key, id, false),
        Err(StoreError::Conflict)
    ));
    transition(&registry, "intent", Some(1));
    child.force_kill().unwrap();
    registry.sweep().unwrap();
    assert_eq!(count(&registry), 0);
    let state: (String, String, usize) = registry
        .connection()
        .unwrap()
        .query_row(
            "SELECT operation_id,state,step_ordinal FROM delivery_operations WHERE task_key=?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, (id.to_string(), "intent".to_string(), 1));
    assert!(registry.execution(&key, id, false).is_err());
}
