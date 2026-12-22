//! One durable row per unpublished or retired directory or snapshot-free execution.
//! A slot lock protects live ownership; the row continues to count after a crash.
//! There is no scan of the root, the delivery history, or unregistered paths.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::{
    FileError, StoreError,
    files::{self, Cleanup},
    store,
};

mod execution;
pub(super) use execution::ExecutionSlot;

const MAX_SLOTS: usize = 128;
const MAX_SNAPSHOT_BYTES: u64 = 6 * files::MAX_ATTACHMENT_BYTES;
const TURN: &str = "turn";
const SNAPSHOT: &str = "snapshot";
const RETIRED: &str = "retired";
pub(super) const EXECUTION: &str = "execution";

// A registration's task key identifies its observed row, not the owner of
// the files. Any published reference vetoes deletion, even for a damaged row.
const DELETABLE_SQL: &str = "SELECT EXISTS(SELECT 1 FROM delivery_resources
    WHERE slot=?1 AND id=?2 AND kind=?3 AND bytes=?4 AND task_key IS ?5
      AND NOT EXISTS(SELECT 1 FROM deliveries WHERE snapshot_id=?2))";

// Don't compete with a resume for a dormant Ready lock. This bounded pass is
// only a candidate list: liveness and operation identity are checked again.
const SWEEP_SQL: &str = "SELECT slot,id,kind,bytes,task_key FROM delivery_resources r
    WHERE kind != ?1 OR EXISTS(SELECT 1 FROM delivery_operations o
        WHERE o.task_key=r.task_key AND o.operation_id=r.id AND o.state!='ready')";

pub(super) fn create_table(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    create_registry(tx)?;
    tx.execute_batch(
        "CREATE INDEX deliveries_snapshot_id ON deliveries(snapshot_id)
            WHERE snapshot_id IS NOT NULL;",
    )
}

// Only the registry CHECK changes. The existing index belongs to deliveries.
pub(super) fn upgrade_execution(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch("ALTER TABLE delivery_resources RENAME TO delivery_resources_old;")?;
    create_registry(tx)?;
    tx.execute_batch(
        "INSERT INTO delivery_resources (slot,id,kind,bytes,task_key)
         SELECT slot,id,kind,bytes,task_key FROM delivery_resources_old;
         DROP TABLE delivery_resources_old;",
    )
}

fn create_registry(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(&format!(
        "CREATE TABLE delivery_resources (
            slot INTEGER PRIMARY KEY CHECK(slot >= 0 AND slot < {MAX_SLOTS}),
            id TEXT NOT NULL UNIQUE,
            kind TEXT NOT NULL CHECK(kind IN ('{TURN}', '{SNAPSHOT}', '{RETIRED}', '{EXECUTION}')),
            bytes INTEGER NOT NULL CHECK(bytes BETWEEN 0 AND {}),
            task_key BLOB,
            CHECK(kind != '{TURN}' OR (bytes = 0 AND task_key IS NULL)),
            CHECK(kind != '{RETIRED}' OR task_key IS NOT NULL),
            CHECK(kind != '{EXECUTION}' OR (bytes = 0 AND task_key IS NOT NULL AND length(task_key) > 0))
        ) STRICT;",
        files::MAX_ATTACHMENT_BYTES,
    ))
}

#[derive(Debug)]
pub(super) struct Registry {
    root: PathBuf,
    db: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub(super) struct Resource {
    slot: usize,
    id: String,
    kind: String,
    bytes: u64,
    task_key: Option<Vec<u8>>,
}

fn free_slots(db: &Connection) -> Result<impl Iterator<Item = usize> + use<>, StoreError> {
    let mut free = [true; MAX_SLOTS];
    let mut stmt = db.prepare("SELECT slot FROM delivery_resources")?;
    for slot in stmt.query_map([], |row| row.get::<_, usize>(0))? {
        *free.get_mut(slot?).ok_or(StoreError::Corrupt)? = false;
    }
    Ok(free
        .into_iter()
        .enumerate()
        .filter_map(|(slot, available)| available.then_some(slot)))
}

impl Resource {
    fn insert(&self, tx: &Transaction<'_>) -> Result<(), StoreError> {
        if tx.execute(
            "INSERT INTO delivery_resources (slot,id,kind,bytes,task_key) VALUES (?1,?2,?3,?4,?5)",
            params![self.slot, self.id, self.kind, self.bytes, self.task_key],
        )? != 1
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }

    /// A retired snapshot has no live owner. Register it atomically with
    /// revocation; the cleaner competes for the slot only AFTER that commit.
    pub(super) fn retire(
        tx: &Transaction<'_>,
        id: String,
        bytes: u64,
        key: Vec<u8>,
    ) -> Result<Self, StoreError> {
        files::managed_name(&id, false)?;
        let retired = Self {
            slot: free_slots(tx)?.next().ok_or(FileError::DirectoryCapacity)?,
            id,
            kind: RETIRED.into(),
            bytes,
            task_key: Some(key),
        };
        retired.insert(tx)?;
        Ok(retired)
    }

    fn deletable(&self, db: &Connection) -> rusqlite::Result<bool> {
        db.query_row(
            DELETABLE_SQL,
            params![self.slot, self.id, self.kind, self.bytes, self.task_key],
            |row| row.get(0),
        )
    }

    fn unregister(&self, tx: &Transaction<'_>) -> Result<(), StoreError> {
        if tx.execute(
            "DELETE FROM delivery_resources WHERE slot=?1 AND id=?2 AND kind=?3 AND bytes=?4 AND task_key IS ?5",
            params![self.slot, self.id, self.kind, self.bytes, self.task_key],
        )? != 1 {
            return Err(StoreError::Conflict);
        }
        if self.kind == RETIRED
            && self.bytes != 0
            && tx.execute("UPDATE quota SET used=used-?1", [self.bytes])? != 1
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}

impl Registry {
    pub(super) fn open(root: &Path) -> Result<Arc<Self>, StoreError> {
        let db = store::open(root)?;
        let pending: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_resources)",
            [],
            |row| row.get(0),
        )?;
        let registry = Arc::new(Self {
            root: root.to_owned(),
            db: Mutex::new(db),
        });
        if pending {
            registry.schedule();
        }
        Ok(registry)
    }

    pub(super) fn connection(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.db.lock().map_err(|_| StoreError::Unavailable)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn turn(self: &Arc<Self>) -> Result<Directory, StoreError> {
        self.create(TURN, 0, None)
    }

    pub(super) fn snapshot(
        self: &Arc<Self>,
        bytes: u64,
        key: Option<&[u8]>,
    ) -> Result<Directory, StoreError> {
        self.create(SNAPSHOT, bytes, key.map(<[u8]>::to_vec))
    }

    fn create(
        self: &Arc<Self>,
        kind: &str,
        bytes: u64,
        key: Option<Vec<u8>>,
    ) -> Result<Directory, StoreError> {
        let dir = self.register(kind, bytes, key)?;
        // Registration may have waited for another writer. A changed root is
        // never the optional material-directory I/O failure.
        store::check_root(&self.root)?;
        if let Err(e) = fs::create_dir(dir.path()) {
            // An existing path was not created by this reservation. Never let
            // the guard remove it, even on a failed exclusive create.
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                let result = self.forget(&dir.resource, true);
                dir.detach();
                result?;
                return Err(StoreError::UntrustedRoot);
            }
            return Err(FileError::from(e).into());
        }
        Ok(dir)
    }

    fn register(
        self: &Arc<Self>,
        kind: &str,
        bytes: u64,
        key: Option<Vec<u8>>,
    ) -> Result<Directory, StoreError> {
        store::check_root(&self.root)?;
        let id = Uuid::new_v4().to_string();
        let path = self.root.join(files::managed_name(&id, kind == TURN)?);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
            Ok(_) => return Err(StoreError::UntrustedRoot),
        }
        let (resource, lock) = self.reserve(id, kind, bytes, key)?;
        Ok(Directory {
            registry: Arc::clone(self),
            resource,
            path,
            lock: Some(lock),
        })
    }

    fn reserve(
        self: &Arc<Self>,
        id: String,
        kind: &str,
        bytes: u64,
        key: Option<Vec<u8>>,
    ) -> Result<(Resource, File), StoreError> {
        let slots = {
            let db = self.connection()?;
            free_slots(&db)?
        };
        for slot in slots {
            // The initial query is only a hint. File opens and non-blocking lock
            // attempts are outside SQLite; the writer rechecks both constraints.
            let Some(lock) = files::try_slot_lock(&self.root, slot, true)? else {
                continue;
            };
            // A Ready proof can outlive this process and needs the same file.
            if kind == EXECUTION {
                if lock.metadata()?.len() != 0 {
                    return Err(StoreError::Corrupt);
                }
                lock.sync_all()?;
                #[cfg(unix)]
                File::open(&self.root)?.sync_all()?;
            }
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM delivery_resources WHERE slot=?1)",
                [slot],
                |row| row.get::<_, bool>(0),
            )? {
                // A retirement can claim a slot while we wait for the writer.
                // Its first cleanup attempt may have seen our temporary lock.
                drop(tx);
                drop(db);
                drop(lock);
                self.schedule();
                continue;
            }
            if kind == SNAPSHOT {
                let used: u64 = tx.query_row(
                    "SELECT COALESCE(SUM(bytes),0) FROM delivery_resources WHERE kind=?1",
                    [SNAPSHOT],
                    |row| row.get(0),
                )?;
                if used.saturating_add(bytes) > MAX_SNAPSHOT_BYTES {
                    return Err(FileError::SnapshotCapacity.into());
                }
            }
            let resource = Resource {
                slot,
                id,
                kind: kind.into(),
                bytes,
                task_key: key,
            };
            if kind == EXECUTION {
                resource.require_first_intent(&tx)?;
            }
            resource.insert(&tx)?;
            tx.commit()?;
            return Ok((resource, lock));
        }
        Err(FileError::DirectoryCapacity.into())
    }

    // A guard can drop under another caller's admission lock or while its own
    // connection is borrowed. Never wait for the mutex or a busy writer there.
    fn cleanup_db<T>(
        &self,
        background: bool,
        op: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        if background {
            let mut db = self.connection()?;
            return op(&mut db);
        }
        let mut db = self.db.try_lock().map_err(|_| StoreError::Unavailable)?;
        if !db.is_autocommit() {
            return Err(StoreError::Unavailable);
        }
        db.busy_timeout(Duration::ZERO)?;
        let result = op(&mut db);
        db.busy_timeout(store::DB_TIMEOUT)?;
        result
    }

    fn forget(&self, resource: &Resource, background: bool) -> Result<(), StoreError> {
        self.cleanup_db(background, |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            resource.unregister(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    fn cleanup_locked(&self, resource: &Resource, background: bool) -> Result<Cleanup, StoreError> {
        if !matches!(resource.kind.as_str(), TURN | SNAPSHOT | RETIRED) {
            return Err(StoreError::Corrupt);
        }
        // The slot might have been reused, or this very directory promoted,
        // between observation and lock acquisition. No stale read authorizes I/O.
        if !self.cleanup_db(background, |db| Ok(resource.deletable(db)?))? {
            return Ok(Cleanup::Done);
        }
        store::check_root(&self.root)?;
        let result =
            files::remove_registered(&self.root, &resource.id, resource.kind == TURN, background)?;
        // Missing is success too: a crash or a failed DELETE after unlink is
        // retried without either re-deleting another slot or double crediting.
        if result == Cleanup::Done {
            self.forget(resource, background)?;
        }
        Ok(result)
    }

    fn reclaim(&self, resource: &Resource, background: bool) -> Result<Cleanup, StoreError> {
        if resource.slot >= MAX_SLOTS {
            return Err(StoreError::Corrupt);
        }
        store::check_root(&self.root)?;
        if let Some(lock) =
            files::try_slot_lock(&self.root, resource.slot, resource.kind == RETIRED)?
        {
            if resource.kind == EXECUTION {
                self.cleanup_execution(resource, &lock, background)
            } else {
                self.cleanup_locked(resource, background)
            }
        } else if background {
            // A live owner is responsible for the eventual handoff.
            Ok(Cleanup::Done)
        } else {
            Ok(Cleanup::More)
        }
    }

    pub(super) fn reclaim_retired(self: &Arc<Self>, resource: &Resource) {
        self.defer_if_needed(self.reclaim(resource, false));
    }

    fn defer_if_needed(self: &Arc<Self>, result: Result<Cleanup, StoreError>) {
        match result {
            Ok(Cleanup::Done) => return,
            Ok(Cleanup::More) => (),
            Err(error) => {
                tracing::warn!(code = "delivery.snapshot_cleanup_failed", reason = %error);
                // Never keep retrying a redirected or invalid entry. A later open
                // will retry from the durable row after the path has been repaired.
                if matches!(
                    error,
                    StoreError::UntrustedRoot
                        | StoreError::File(FileError::UnsafeFile | FileError::InvalidSnapshot)
                ) {
                    return;
                }
            }
        }
        self.schedule();
    }

    fn sweep(self: &Arc<Self>) -> Result<(), StoreError> {
        let rows = {
            let db = self.connection()?;
            let mut stmt = db.prepare(SWEEP_SQL)?;
            stmt.query_map([EXECUTION], |row| {
                Ok(Resource {
                    slot: row.get(0)?,
                    id: row.get(1)?,
                    kind: row.get(2)?,
                    bytes: row.get(3)?,
                    task_key: row.get(4)?,
                })
            })?
            .collect::<Vec<_>>()
        };
        let mut more = false;
        for row in rows {
            match row
                .map_err(StoreError::from)
                .and_then(|r| self.reclaim(&r, true))
            {
                Ok(Cleanup::Done) => (),
                Ok(Cleanup::More) => more = true,
                Err(error) => {
                    tracing::warn!(code = "delivery.snapshot_cleanup_failed", reason = %error)
                }
            }
        }
        if more {
            self.schedule();
        }
        Ok(())
    }

    fn schedule(self: &Arc<Self>) {
        // One process worker, one pending pass per root. A request arriving
        // during a pass queues one follow-up; durable rows survive backpressure.
        static QUEUE: parking_lot::Mutex<Option<VecDeque<Arc<Registry>>>> =
            parking_lot::Mutex::new(None);
        let mut state = QUEUE.lock();
        if let Some(queue) = state.as_mut() {
            if !queue.iter().any(|next| next.root == self.root) && queue.len() < MAX_SLOTS {
                queue.push_back(Arc::clone(self));
            }
            return;
        }
        *state = Some(VecDeque::from([Arc::clone(self)]));
        if std::thread::Builder::new()
            .name("delivery-cleanup".into())
            .spawn(|| {
                loop {
                    let next = {
                        let mut state = QUEUE.lock();
                        let Some(next) = state.as_mut().and_then(VecDeque::pop_front) else {
                            *state = None;
                            return;
                        };
                        next
                    };
                    if let Err(error) = next.sweep() {
                        tracing::warn!(code = "delivery.cleanup_failed", reason = %error);
                    }
                }
            })
            .is_err()
        {
            *state = None;
            tracing::warn!(code = "delivery.cleanup_unavailable");
        }
    }
}

#[derive(Debug)]
pub(super) struct Directory {
    registry: Arc<Registry>,
    resource: Resource,
    path: PathBuf,
    lock: Option<File>,
}

impl Directory {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
    pub(super) fn id(&self) -> &str {
        &self.resource.id
    }

    pub(super) fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    pub(super) fn transfer(
        &self,
        tx: &Transaction<'_>,
        key: &[u8],
        bytes: u64,
    ) -> Result<(), StoreError> {
        if self.resource.kind != SNAPSHOT
            || self.resource.task_key.as_deref() != Some(key)
            || self.resource.bytes != bytes
        {
            return Err(StoreError::Conflict);
        }
        self.resource.unregister(tx)
    }

    pub(super) fn detach(mut self) {
        self.lock.take();
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            let result = self.registry.cleanup_locked(&self.resource, false);
            drop(lock);
            self.registry.defer_if_needed(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn registry() -> (tempfile::TempDir, Arc<Registry>) {
        let tmp = tempfile::tempdir().unwrap();
        let root = store::private_root(tmp.path()).unwrap();
        (tmp, Registry::open(&root).unwrap())
    }

    fn usage(db: &Connection) -> (usize, u64) {
        db.query_row(
            "SELECT count(*),COALESCE(sum(bytes),0) FROM delivery_resources",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    fn revision_source(registry: &Arc<Registry>, bytes: &[u8]) -> files::Frozen {
        let output = files::OutputDir::create(registry, Some(b"task".to_vec())).unwrap();
        fs::write(output.path().join("files/report"), bytes).unwrap();
        fs::write(
            output.path().join("result.json"),
            br#"{"conclusion":"fail","reason":"old","fields":{"a":{"file":"report"},"b":{"file":"report"}}}"#,
        ).unwrap();
        let schema =
            serde_json::from_str(r#"[{"key":"a","type":"file"},{"key":"b","type":"file"}]"#)
                .unwrap();
        output
            .freeze(registry.root(), &schema, None)
            .unwrap()
            .expect("published draft")
    }

    #[test]
    fn revisions_distinguish_an_absent_snapshot_from_two_empty_files_and_never_copy_locks() {
        let (_tmp, registry) = registry();
        let root = registry.root();
        let key = b"task";
        let empty = files::freeze_revision(
            &registry,
            root,
            key,
            br#"{"conclusion":"fail","reason":"none"}"#.to_vec(),
            None,
            vec![],
        )
        .unwrap();
        assert!(empty.id().is_none() && empty.attachments.is_empty());
        assert_eq!(usage(&registry.connection().unwrap()), (0, 0));
        let original = revision_source(&registry, b"");
        let id = original.id().unwrap();
        let lock = files::ExecutionLock::acquire(root, id, true).unwrap();
        let result = br#"{"conclusion":"fail","reason":"new","fields":{"a":{"file":"report"},"b":{"file":"report"}}}"#;
        let revise = |id: Option<&str>, entries| {
            files::freeze_revision(&registry, root, key, result.to_vec(), id, entries)
        };
        assert!(matches!(revise(Some(id), vec![]), Err(StoreError::Corrupt)));
        assert!(matches!(
            revise(None, original.attachments.clone()),
            Err(StoreError::Corrupt)
        ));
        let candidate = revise(Some(id), original.attachments.clone()).unwrap();
        let fresh = candidate.id().unwrap();
        assert_ne!(id, fresh);
        assert_eq!(candidate.result, result);
        assert_eq!(candidate.attachments, original.attachments);
        assert_eq!(candidate.attachments.len(), 2);
        assert_eq!(usage(&registry.connection().unwrap()), (2, 0));
        let path = root.join(files::managed_name(fresh, false).unwrap());
        assert!(!path.join(files::EXECUTION_LOCK).exists());
        for entry in &candidate.attachments {
            files::open_verified(root, fresh, entry).unwrap();
        }
        {
            let mut db = registry.connection().unwrap();
            let tx = db.transaction().unwrap();
            assert!(matches!(
                candidate.transfer(&tx, b"other", 0),
                Err(StoreError::Conflict)
            ));
            candidate.transfer(&tx, key, 0).unwrap();
            tx.rollback().unwrap();
        }
        drop(candidate);
        assert!(!path.exists());
        assert_eq!(usage(&registry.connection().unwrap()), (1, 0));
        lock.check(root, id).unwrap();
        for entry in &original.attachments {
            files::open_verified(root, id, entry).unwrap();
        }
    }

    #[test]
    fn revision_preflight_partial_copy_and_capacity_failures_leave_only_the_source() {
        let (_tmp, registry) = registry();
        let root = registry.root();
        let original = revision_source(&registry, b"x");
        let id = original.id().unwrap();
        let freeze = |entries| {
            files::freeze_revision(
                &registry,
                root,
                b"task",
                original.result.clone(),
                Some(id),
                entries,
            )
        };
        let mut wrong_length = original.attachments.clone();
        wrong_length[1].bytes += 1;
        assert!(matches!(
            freeze(wrong_length),
            Err(StoreError::File(FileError::InvalidSnapshot))
        ));
        let mut wrong_digest = original.attachments.clone();
        wrong_digest[1].digest = [0; blake3::OUT_LEN];
        assert!(matches!(
            freeze(wrong_digest),
            Err(StoreError::File(FileError::InvalidSnapshot))
        ));
        assert_eq!(usage(&registry.connection().unwrap()), (1, 2));
        assert_eq!(
            fs::read_dir(root)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().path().is_dir())
                .count(),
            1
        );

        let path = root.join(files::managed_name(id, false).unwrap());
        let blob = fs::read_dir(path).unwrap().next().unwrap().unwrap().path();
        let link = root.join("alias");
        fs::hard_link(blob, &link).unwrap();
        assert!(matches!(
            freeze(original.attachments.clone()),
            Err(StoreError::File(FileError::UnsafeFile))
        ));
        fs::remove_file(link).unwrap();

        // The held source occupies two temporary bytes; reserve the rest without
        // writing payloads. A second snapshot must pay the full price again.
        let max = files::MAX_ATTACHMENT_BYTES;
        let full: Vec<_> = (1..MAX_SNAPSHOT_BYTES / max)
            .map(|_| registry.register(SNAPSHOT, max, None).unwrap())
            .collect();
        let last = registry.register(SNAPSHOT, max - 2, None).unwrap();
        assert!(matches!(
            freeze(original.attachments.clone()),
            Err(StoreError::File(FileError::SnapshotCapacity))
        ));
        drop((full, last));
        let candidate = freeze(original.attachments.clone()).unwrap();
        assert_eq!(usage(&registry.connection().unwrap()), (2, 4));
        drop(candidate);
        assert_eq!(usage(&registry.connection().unwrap()), (1, 2));
        for entry in &original.attachments {
            files::open_verified(root, id, entry).unwrap();
        }
    }

    #[test]
    fn interrupted_creation_and_partial_copy_remain_charged_until_reclaimed() {
        let (_tmp, registry) = registry();
        let max = files::MAX_ATTACHMENT_BYTES;
        let missing = registry.register(SNAPSHOT, max, None).unwrap();
        let partial = registry.create(SNAPSHOT, max, None).unwrap();
        let path = partial.path().to_owned();
        fs::write(path.join("partial"), b"x").unwrap();
        let live: Vec<_> = (0..4)
            .map(|_| registry.register(SNAPSHOT, max, None).unwrap())
            .collect();
        registry.sweep().unwrap();
        assert_eq!(
            usage(&registry.connection().unwrap()),
            (6, MAX_SNAPSHOT_BYTES)
        );
        assert!(matches!(
            registry.register(SNAPSHOT, 1, None),
            Err(StoreError::File(FileError::SnapshotCapacity))
        ));
        assert!(!missing.path().exists() && path.is_dir());
        // Release the OS handles without running normal cleanup, as on exit.
        missing.detach();
        partial.detach();
        registry.sweep().unwrap();
        assert!(!path.exists());
        assert_eq!(usage(&registry.connection().unwrap()), (4, 4 * max));
        drop(live);
        assert_eq!(usage(&registry.connection().unwrap()), (0, 0));
    }

    #[test]
    fn linked_entries_are_not_removed_or_credited_until_repaired() {
        let (tmp, registry) = registry();
        let snapshot = registry.create(SNAPSHOT, 1, None).unwrap();
        let path = snapshot.path().to_owned();
        let external = tmp.path().join("outside");
        let link = path.join("entry");
        fs::write(&external, b"a").unwrap();
        fs::hard_link(&external, &link).unwrap();
        drop(snapshot);
        registry.sweep().unwrap();
        assert!(link.is_file());
        assert_eq!(usage(&registry.connection().unwrap()), (1, 1));
        fs::remove_file(&link).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path(), &link).unwrap();
            registry.sweep().unwrap();
            assert!(link.is_symlink());
            fs::remove_file(&link).unwrap();
        }
        registry.sweep().unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(external).unwrap(), b"a");
        assert_eq!(usage(&registry.connection().unwrap()), (0, 0));
    }

    #[test]
    fn observation_before_publication_cannot_delete_the_draft_or_reused_slot() {
        let (_tmp, registry) = registry();
        let key = b"key";
        let draft = registry.create(SNAPSHOT, 3, Some(key.to_vec())).unwrap();
        let path = draft.path().to_owned();
        let observed = draft.resource.clone();
        {
            let mut db = registry.connection().unwrap();
            let tx = db.transaction().unwrap();
            tx.execute("INSERT INTO deliveries (task_key,task,revision,source,snapshot_id,attachment_bytes)
                        VALUES (?1,x'00',1,x'00',?2,3)", params![key.as_slice(), draft.id()]).unwrap();
            draft.transfer(&tx, key, 3).unwrap();
            tx.commit().unwrap();
        }
        // Even an unwind after COMMIT but before detach must not delete a draft.
        drop(draft);
        let replacement = registry.turn().unwrap();
        assert_eq!(replacement.resource.slot, observed.slot);
        let new_path = replacement.path().to_owned();
        replacement.detach();
        registry.reclaim(&observed, true).unwrap();
        assert!(path.is_dir() && new_path.is_dir());
        assert_eq!(usage(&registry.connection().unwrap()), (1, 0));
        registry.sweep().unwrap();
        assert!(!new_path.exists());
        // An inconsistent row alone must not override a still-current reference.
        {
            let mut db = registry.connection().unwrap();
            let tx = db.transaction().unwrap();
            observed.insert(&tx).unwrap();
            tx.commit().unwrap();
        }
        registry.sweep().unwrap();
        assert!(path.is_dir());
        assert_eq!(usage(&registry.connection().unwrap()), (1, 3));
    }

    fn assert_published_attachment_survives(kind: &str, resource_task: Option<&str>) {
        use super::super::{DeliveryStore, DeliveryVersion, source::DirectFixture, tests::setup};

        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let fixture = DirectFixture::new(&task.owner, "prompt-1", 0);
        let schema = br#"[{"key":"report","type":"file","required":true}]"#;
        let turn = store
            .begin(
                &task,
                Some(schema),
                fixture.source.clone(),
                DeliveryVersion::unedited(0),
            )
            .unwrap();
        fs::write(
            turn.path().join("result.json"),
            br#"{"conclusion":"pass","fields":{"report":{"file":"report.txt"}}}"#,
        )
        .unwrap();
        let payload = "published bytes";
        fs::write(turn.path().join("files/report.txt"), payload).unwrap();
        let finish = fixture.finish();
        let draft = store
            .freeze(
                turn,
                &finish.current,
                finish.lifecycle,
                finish.pending_interaction,
            )
            .unwrap();
        // Reuse the actual candidate slot so the lock file exists and is free
        // after publication. A missing lock must not mask a bad reference check.
        let id = draft
            .files
            .as_ref()
            .expect("draft")
            .id()
            .expect("attachment snapshot")
            .to_owned();
        let slot = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT slot FROM delivery_resources WHERE id=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        let revision = store.publish(draft, &finish, None).unwrap();
        let read = |store: &DeliveryStore| {
            let report =
                store.open_attachment(&task.owner, &task.remote_task_id, revision, "report")?;
            Ok::<_, StoreError>(std::io::read_to_string(report)?)
        };
        assert_eq!(read(&store).unwrap(), payload);
        drop(store);

        // Reopen before injecting the damaged registration. No asynchronous
        // open-time sweep can race the synchronous maintenance pass below.
        let reopened = DeliveryStore::open(&paths).unwrap();
        let stale = Resource {
            slot,
            id,
            kind: kind.into(),
            bytes: payload.len() as u64,
            task_key: resource_task.map(|task_id| store::key(&task.owner, task_id).unwrap()),
        };
        {
            let mut db = reopened.connection().unwrap();
            let tx = db.transaction().unwrap();
            stale.insert(&tx).unwrap();
            tx.commit().unwrap();
        }
        reopened.registry.sweep().unwrap();
        assert_eq!(
            read(&reopened).expect("cleanup removed a published attachment"),
            payload
        );
        let used: u64 = reopened
            .connection()
            .unwrap()
            .query_row("SELECT used FROM quota", [], |r| r.get(0))
            .unwrap();
        assert_eq!(used, stale.bytes, "cleanup refunded a published attachment");
    }

    #[test]
    fn cleanup_checks_published_references_by_snapshot_index_without_scanning_deliveries() {
        let (_tmp, registry) = registry();
        let db = registry.connection().unwrap();
        let plan = db
            .prepare(&format!("EXPLAIN QUERY PLAN {DELETABLE_SQL}"))
            .unwrap()
            .query_map(
                params![
                    0,
                    Uuid::new_v4().to_string(),
                    SNAPSHOT,
                    1,
                    Option::<Vec<u8>>::None
                ],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.starts_with("SEARCH deliveries ")
                    && step.contains("deliveries_snapshot_id")
                    && step.contains("snapshot_id=?"))
                && !plan.iter().any(|step| step.starts_with("SCAN deliveries")),
            "expected an indexed snapshot lookup, got {plan:?}"
        );
    }

    #[test]
    fn cleanup_preserves_published_attachment_with_wrong_resource_task_key() {
        assert_published_attachment_survives(RETIRED, Some("different-task"));
    }

    #[test]
    fn cleanup_preserves_published_attachment_with_null_resource_task_key() {
        assert_published_attachment_survives(SNAPSHOT, None);
    }

    #[test]
    fn drop_never_waits_on_a_borrowed_connection_or_a_busy_writer() {
        let (_tmp, registry) = registry();
        let mut peer = store::open(&registry.root).unwrap();
        for own_connection in [true, false] {
            let dir = registry.turn().unwrap();
            let path = dir.path().to_owned();
            let borrowed = own_connection.then(|| registry.connection().unwrap());
            let writer = (!own_connection).then(|| {
                peer.transaction_with_behavior(TransactionBehavior::Immediate)
                    .unwrap()
            });
            let (tx, rx) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                drop(dir);
                let _ = tx.send(());
            });
            // A bounded deadlock watchdog, not a delay to manufacture a race.
            let finished = rx.recv_timeout(Duration::from_secs(1));
            drop((borrowed, writer));
            handle.join().unwrap();
            finished.expect("destructor waited for the connection or SQLite writer");
            let start = Instant::now();
            while usage(&peer) != (0, 0) {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "deferred cleanup was not picked up"
                );
                std::thread::yield_now();
            }
            assert!(!path.exists());
        }
    }
}
