use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    AcpLifecycleHeader, AcpPromptInteractionIdentity, DeliveryCompletion, DeliveryControl,
    DeliveryFinish, DeliveryInvocation, DeliverySource, DeliveryStore, DeliveryTask, DeliveryTurn,
    FrozenDelivery, MAX_COMMITTED_BYTES, RemoteRetryOwner, Stop, StoreError, VerifiedRunEnd, files,
    settlement, submission,
};

const DB_NAME: &str = "delivery.db";
/// The only schema version. A database at any other version is replaced, not migrated.
/// The dev schema may still change until the first release: bump this when it does.
const USER_VERSION: i64 = 100;
pub(super) const DB_TIMEOUT: Duration = Duration::from_secs(3);

const SCHEMA: &str = "CREATE TABLE deliveries (
        task_key BLOB PRIMARY KEY NOT NULL,
        task BLOB NOT NULL, output_schema BLOB,
        revision INTEGER NOT NULL CHECK(revision > 0),
        source BLOB NOT NULL,
        result BLOB,
        snapshot_id TEXT, attachments BLOB,
        attachment_bytes INTEGER NOT NULL DEFAULT 0,
        missing_result INTEGER NOT NULL DEFAULT 0 CHECK(missing_result IN (0,1)),
        confirmed_revision INTEGER CHECK(confirmed_revision > 0),
        created BLOB NOT NULL
    ) STRICT;
    CREATE INDEX deliveries_snapshot_id ON deliveries(snapshot_id) WHERE snapshot_id IS NOT NULL;
    CREATE TABLE submissions (
        task_key BLOB PRIMARY KEY NOT NULL, scope BLOB NOT NULL, remote_task_id TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('none','sending','accepted','failed','unknown')),
        step TEXT CHECK(step IS NULL OR step IN ('verify','conclusion')
                        OR step LIKE 'upload:%' OR step LIKE 'create_defect:%'),
        detail BLOB,
        updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
        manually_checked_at INTEGER,
        note TEXT CHECK(note IS NULL OR length(CAST(note AS BLOB)) BETWEEN 1 AND 4096)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX submissions_pending ON submissions(scope, state, updated_at DESC, task_key DESC)
        WHERE manually_checked_at IS NULL;
    CREATE TABLE quota (used INTEGER NOT NULL CHECK(used >= 0));
    INSERT INTO quota VALUES (0);
    PRAGMA user_version = 100;";

fn delivery_root(user_dir: &Path) -> Result<PathBuf, StoreError> {
    let home = user_dir.symlink_metadata()?;
    if !home.is_dir() || files::is_link(&home) {
        return Err(StoreError::UntrustedRoot);
    }
    Ok(dunce::canonicalize(user_dir)?.join("multica-delivery"))
}

/// Optional board enrichment must never provision, reset, index or clean a store.
pub(super) fn read_only(user_dir: &Path) -> Result<Option<Connection>, StoreError> {
    if !user_dir.is_absolute() {
        return Err(StoreError::UntrustedRoot);
    }
    if !user_dir.try_exists()? {
        return Ok(None);
    }
    let root = delivery_root(user_dir)?;
    if !root.try_exists()? {
        return Ok(None);
    }
    check_root(&root)?;
    if !check_database_files(&root)? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        root.join(DB_NAME),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    let version = db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    Ok((version == USER_VERSION).then_some(db))
}

pub(super) fn private_root(user_dir: &Path) -> Result<PathBuf, StoreError> {
    if !user_dir.is_absolute() {
        return Err(StoreError::UntrustedRoot);
    }
    fs::create_dir_all(user_dir)?;
    let root = delivery_root(user_dir)?;
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&root)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(&root);
    if let Err(err) = created
        && err.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(err.into());
    }
    check_root(&root)?;
    Ok(root)
}

pub(super) fn check_root(root: &Path) -> Result<(), StoreError> {
    let meta = root.symlink_metadata()?;
    if !meta.is_dir() || files::is_link(&meta) || dunce::canonicalize(root)? != root {
        return Err(StoreError::UntrustedRoot);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(StoreError::UntrustedRoot);
        }
    }
    Ok(())
}

/// Open the single-version schema; a database at any other version is deleted whole.
pub(super) fn open(root: &Path) -> Result<Connection, StoreError> {
    let existed = check_database_files(root)?;
    let mut conn = connect(root)?;
    let version = conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    if version != USER_VERSION {
        drop(conn);
        remove_database(root)?;
        conn = connect(root)?;
        conn.execute_batch(SCHEMA)?;
        if existed {
            tracing::warn!(code = "delivery.store_reset");
        }
    }
    submission::pending::index_run_owner(&conn)?;
    Ok(conn)
}

fn connect(root: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open_with_flags(
        root.join(DB_NAME),
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(DB_TIMEOUT)?;
    // Metadata is bounded separately from file payloads: 128 MiB, no eviction.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA max_page_count=32768;",
    )?;
    Ok(conn)
}

/// Existing database files must be regular files at the canonical, private path.
fn check_database_files(root: &Path) -> Result<bool, StoreError> {
    let mut exists = false;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let path = root.join(format!("{DB_NAME}{suffix}"));
        match path.symlink_metadata() {
            Ok(meta)
                if meta.is_file()
                    && !files::is_link(&meta)
                    && dunce::canonicalize(&path)? == path =>
            {
                exists |= suffix.is_empty();
            }
            Ok(_) => return Err(StoreError::UntrustedRoot),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
    }
    Ok(exists)
}

fn remove_database(root: &Path) -> Result<(), StoreError> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        match fs::remove_file(root.join(format!("{DB_NAME}{suffix}"))) {
            Ok(()) => (),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>, StoreError> {
    serde_json::to_vec(value).map_err(|_| StoreError::Corrupt)
}

pub(super) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, StoreError> {
    serde_json::from_slice(bytes).map_err(|_| StoreError::Corrupt)
}

pub(super) fn decode_turn_source(
    bytes: &[u8],
    owner: &RemoteRetryOwner,
    revision: u64,
    missing_result: bool,
) -> Result<DeliverySource, StoreError> {
    let source: DeliverySource = decode(bytes)?;
    // A confirmed absence requires both a begin and a publication by this Run.
    if missing_result && (revision < 2 || !source.validate(owner)) {
        return Err(StoreError::Corrupt);
    }
    Ok(source)
}

// An ordered tuple, never delimiter concatenation; other claim attributes never form a second row.
pub(super) fn key(owner: &RemoteRetryOwner, task: &str) -> Result<Vec<u8>, StoreError> {
    scoped_task_key(&owner.origin, &owner.workspace_id, &owner.runtime_id, task)
}

pub(super) fn scoped_task_key(
    origin: &crate::config::RemoteTranscriptOrigin,
    workspace_id: &str,
    runtime_id: &str,
    task: &str,
) -> Result<Vec<u8>, StoreError> {
    encode(&(
        &origin.server,
        &origin.account,
        workspace_id,
        runtime_id,
        task,
    ))
}

pub(super) fn next_revision(current: u64) -> Result<u64, StoreError> {
    current
        .checked_add(1)
        .filter(|revision| i64::try_from(*revision).is_ok())
        .ok_or(StoreError::Conflict)
}

/// Reserve a turn revision. Only publication can retire a committed snapshot.
pub(crate) struct PendingTurn<'a> {
    tx: rusqlite::Transaction<'a>,
}

impl<'a> PendingTurn<'a> {
    pub(super) fn stage(
        conn: &'a mut Connection,
        task: &DeliveryTask,
        schema: Option<&[u8]>,
        next: &DeliverySource,
        expected: u64,
        revision: u64,
    ) -> Result<(Self, Option<files::Previous>), StoreError> {
        let key = key(&task.owner, &task.remote_task_id)?;
        let binding = encode(task)?;
        let scope = submission::operation_scope(&task.owner)?;
        let source = encode(next)?;
        let now = chrono::Utc::now().timestamp_millis();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<(u64, bool, Vec<u8>)> = tx
            .query_row(
                "SELECT revision, task=?2 AND output_schema IS ?3 AS matches_claim, source
                 FROM deliveries WHERE task_key=?1",
                params![key, binding, schema],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let mut previous = None;
        match current {
            None if expected == 0 => {
                tx.execute(
                    "INSERT INTO deliveries (task_key,task,output_schema,revision,source,created)
                     VALUES (?1,?2,?3,?4,?5,X'5B5D')",
                    params![key, binding, schema, revision, source],
                )?;
                tx.execute(
                    "INSERT INTO submissions (task_key,scope,remote_task_id,state,updated_at)
                     VALUES (?1,?2,?3,'none',?4)",
                    params![key, scope, task.remote_task_id, now],
                )?;
            }
            None => return Err(StoreError::Conflict),
            Some((current, matches_claim, prior)) => {
                if current != expected || !matches_claim {
                    return Err(StoreError::Conflict);
                }
                let prior: DeliverySource = decode(&prior)?;
                // A fresh revision does not make a replayed ACP invocation newer.
                if prior.locator == next.locator
                    && prior.run_uuid == next.run_uuid
                    && prior.prompt_id == next.prompt_id
                    && next.retry_attempt <= prior.retry_attempt
                {
                    return Err(StoreError::Conflict);
                }
                // Pin only this claim's preceding snapshot, never a name from the workspace.
                settlement::check_slot(&tx, &key)?;
                if let Some((id, manifest)) = tx
                    .query_row(
                        "SELECT snapshot_id, attachments FROM deliveries WHERE task_key=?1
                         AND result IS NOT NULL AND snapshot_id IS NOT NULL
                         AND length(attachments)<=?2",
                        params![key, super::MAX_MANIFEST_BYTES],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
                    )
                    .optional()?
                {
                    if !prior.validate(&task.owner) {
                        return Err(StoreError::InvalidSource);
                    }
                    previous = Some(files::Previous::new(id, decode(&manifest)?)?);
                }
                // The retained draft still belongs to its author and keeps its remote facts.
                if tx.execute(
                    "UPDATE deliveries SET revision=?2,missing_result=0,
                            source=CASE WHEN result IS NULL THEN ?3 ELSE source END
                     WHERE task_key=?1 AND revision=?4",
                    params![key, revision, source, expected],
                )? != 1
                {
                    return Err(StoreError::Conflict);
                }
            }
        }
        Ok((Self { tx }, previous))
    }

    pub(crate) fn commit(self) -> Result<(), StoreError> {
        self.tx.commit()?;
        Ok(())
    }
}

impl DeliveryStore {
    /// Record an explicit change before validating the new result, even on an aborted
    /// turn. Only publication can clear this block; no result means no new author.
    pub fn observe_changes(&self, turn: &DeliveryTurn) -> Result<(), StoreError> {
        if turn.root != self.root {
            return Err(StoreError::InvalidSource);
        }
        if turn.revision == 1 || !turn.output.changes_pending(&self.root)? {
            return Ok(());
        }
        let key = key(&turn.task.owner, &turn.task.remote_task_id)?;
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        settlement::check_slot(&tx, &key)?;
        tx.execute(
            "UPDATE submissions SET state='none',step=NULL,detail=?2,updated_at=?3
             WHERE task_key=?1 AND EXISTS (SELECT 1 FROM deliveries
                 WHERE task_key=?1 AND revision=?4 AND result IS NOT NULL)",
            params![
                key,
                encode(&Stop::StaleAfterChange)?,
                chrono::Utc::now().timestamp_millis(),
                turn.revision
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn freeze_candidate(
        &self,
        turn: DeliveryTurn,
    ) -> Result<FrozenDelivery, StoreError> {
        let key = key(&turn.task.owner, &turn.task.remote_task_id)?;
        // Reject superseded callbacks before touching output; the final CAS fences replacements.
        let pending: bool = self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND revision=?2)",
            params![key, turn.revision],
            |row| row.get(0),
        )?;
        if !pending {
            return Err(StoreError::Conflict);
        }
        check_root(&self.root)?;
        self.observe_changes(&turn)?;
        let files = turn.output.freeze(
            &self.root,
            &turn.schema,
            &turn.rules,
            turn.shared_files.as_ref().map(|shared| &shared.output),
            turn.previous.as_ref(),
        )?;
        Ok(FrozenDelivery {
            root: self.root.clone(),
            key,
            revision: turn.revision,
            source: turn.source,
            files,
        })
    }

    /// Reserve the SQLite writer before any admission critical section, and keep the
    /// uncommitted files so failure paths release locks before unlinking the snapshot.
    pub(crate) fn with_publication<T, E: From<StoreError>>(
        &self,
        mut candidate: FrozenDelivery,
        operation: impl FnOnce(PendingPublication<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        if candidate.root != self.root {
            return Err(StoreError::InvalidSource.into());
        }
        check_root(&self.root)?;
        let manifest = match candidate.files.as_ref() {
            Some(files) if files.id().is_some() => Some(encode(&files.attachments)?),
            _ => None,
        };
        let mut published = PublishedSnapshot::default();
        let result = {
            let mut conn = self.connection()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(StoreError::Sqlite)?;
            operation(PendingPublication {
                tx,
                candidate: &mut candidate,
                manifest: manifest.as_deref(),
                published: &mut published,
            })
        };
        self.discard_snapshot(published.retired.as_deref());
        result
    }
}

// Detach after releasing both locks, even if the caller unwinds after commit.
#[derive(Default)]
struct PublishedSnapshot {
    files: Option<files::Frozen>,
    retired: Option<String>,
}

impl Drop for PublishedSnapshot {
    fn drop(&mut self) {
        if let Some(files) = self.files.take() {
            files.persist();
        }
    }
}

/// One-shot publication capability; no file handle or transaction escapes its scope.
pub(crate) struct PendingPublication<'a> {
    tx: rusqlite::Transaction<'a>,
    candidate: &'a mut FrozenDelivery,
    manifest: Option<&'a [u8]>,
    published: &'a mut PublishedSnapshot,
}

impl PendingPublication<'_> {
    pub(crate) fn commit_direct(self, finish: &DeliveryFinish<'_>) -> Result<u64, StoreError> {
        let candidate = &self.candidate;
        if !matches!(
            &finish.completion,
            DeliveryCompletion::Direct { .. } | DeliveryCompletion::FollowUp { .. }
        ) || !candidate.source.accepts(finish)
        {
            return Err(StoreError::InvalidSource);
        }
        self.commit_candidate()
    }

    pub(crate) fn commit_run_end(
        self,
        end: VerifiedRunEnd<'_>,
        current: &DeliveryInvocation<'_>,
        lifecycle: &AcpLifecycleHeader,
        pending: Option<&AcpPromptInteractionIdentity>,
        control: Option<&DeliveryControl<'_>>,
    ) -> Result<u64, StoreError> {
        let candidate = &self.candidate;
        if !end.accepts(&candidate.source, current, lifecycle, pending, control) {
            return Err(StoreError::InvalidSource);
        }
        self.commit_candidate()
    }

    pub(super) fn commit_candidate(self) -> Result<u64, StoreError> {
        let Self {
            tx,
            candidate,
            manifest,
            published,
        } = self;
        let key = &candidate.key;
        let prev = candidate.revision;
        // The submission slot can change independently of revision. Check both under
        // the writer before touching the old snapshot or its quota.
        settlement::check_slot(&tx, key)?;
        let (has_draft, retired, prior_bytes): (bool, Option<String>, u64) = tx
            .query_row(
                "SELECT result IS NOT NULL, snapshot_id, attachment_bytes
                 FROM deliveries WHERE task_key=?1 AND revision=?2",
                params![key, prev],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(StoreError::Conflict)?;
        if has_draft && candidate.files.is_none() {
            // No publication receipt: returning the reservation revision keeps the
            // previous draft readable without attributing it to this invocation.
            return Ok(prev);
        }
        let next = next_revision(prev)?;
        let (result, snapshot, bytes) = match &candidate.files {
            Some(files) => (
                Some(files.result.as_slice()),
                files.id(),
                files.attachments.iter().map(|a| a.bytes).sum::<u64>(),
            ),
            None => (None, None, 0),
        };
        if tx.execute(
            "UPDATE deliveries SET revision=?3,result=?4,snapshot_id=?5,attachments=?6,
                    attachment_bytes=?7,missing_result=?4 IS NULL,source=?8
             WHERE task_key=?1 AND revision=?2",
            params![
                key,
                prev,
                next,
                result,
                snapshot,
                manifest,
                bytes,
                encode(&candidate.source)?
            ],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        if has_draft {
            tx.execute(
                "UPDATE submissions SET state='none',step=NULL,detail=NULL,
                        manually_checked_at=NULL,updated_at=?2 WHERE task_key=?1",
                params![key, chrono::Utc::now().timestamp_millis()],
            )?;
        }
        if bytes != prior_bytes
            && tx.execute(
                "UPDATE quota SET used=used-?1+?2 WHERE used>=?1 AND used-?1+?2<=?3",
                params![prior_bytes, bytes, MAX_COMMITTED_BYTES],
            )? != 1
        {
            return Err(StoreError::Capacity);
        }
        tx.commit()?;
        published.files = candidate.files.take();
        published.retired = retired;
        Ok(next)
    }
}
