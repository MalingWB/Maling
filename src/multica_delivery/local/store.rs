use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    AcpLifecycleHeader, AcpPromptInteractionIdentity, DeliveryCompletion, DeliveryControl,
    DeliveryFinish, DeliveryInvocation, DeliverySource, DeliveryStore, DeliveryTask, DeliveryTurn,
    DeliveryVersion, FrozenDelivery, MAX_COMMITTED_BYTES, RemoteRetryOwner, StoreError,
    VerifiedRunEnd, files, resources, submission,
};

const DB_NAME: &str = "delivery.db";
pub(super) const DB_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn private_root(user_dir: &Path) -> Result<PathBuf, StoreError> {
    if !user_dir.is_absolute() {
        return Err(StoreError::UntrustedRoot);
    }
    fs::create_dir_all(user_dir)?;
    let home = user_dir.symlink_metadata()?;
    if !home.is_dir() || files::is_link(&home) {
        return Err(StoreError::UntrustedRoot);
    }
    let root = dunce::canonicalize(user_dir)?.join("multica-delivery");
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

pub(super) fn open(root: &Path) -> Result<Connection, StoreError> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let path = root.join(format!("{DB_NAME}{suffix}"));
        match path.symlink_metadata() {
            Ok(meta)
                if meta.is_file()
                    && !files::is_link(&meta)
                    && dunce::canonicalize(&path)? == path =>
            {
                ()
            }
            Ok(_) => return Err(StoreError::UntrustedRoot),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
    }
    let mut conn = Connection::open_with_flags(
        root.join(DB_NAME),
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(DB_TIMEOUT)?;
    // This dedicated database bounds metadata separately from file payloads. SQLite's
    // default 4 KiB pages give 128 MiB. No eviction of outstanding deliveries.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA max_page_count=32768;",
    )?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = tx.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    if !(0..=11).contains(&version) {
        return Err(StoreError::Unavailable);
    }
    if version == 0 {
        tx.execute_batch(
            "CREATE TABLE deliveries (
                task_key BLOB PRIMARY KEY NOT NULL,
                task BLOB NOT NULL, output_schema BLOB,
                revision INTEGER NOT NULL, source BLOB NOT NULL,
                result BLOB, snapshot_id TEXT, attachments BLOB,
                attachment_bytes INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE quota (used INTEGER NOT NULL CHECK(used >= 0));
             INSERT INTO quota VALUES (0);",
        )?;
    }
    if version < 2 {
        resources::create_table(&tx)?;
    } else if version < 7 {
        resources::upgrade_execution(&tx)?;
    }
    if version < 7 {
        // Rebuild the step constraints, never the v4 upload ledger. Preserve v5+
        // proofs verbatim; older Ready rows have no baseline and stay unproven.
        if version >= 3 {
            tx.execute_batch(
                "DROP INDEX delivery_operations_pending;
                 ALTER TABLE delivery_operations RENAME TO delivery_operations_old;",
            )?;
        }
        submission::create_table(&tx, version)?;
        if version >= 3 {
            let field = if version == 3 { "NULL" } else { "step_field" };
            let proof = if version < 5 { "NULL" } else { "ready_proof" };
            tx.execute_batch(&format!(
                "INSERT INTO delivery_operations
                    (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at,step_field,ready_proof)
                 SELECT task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at,{field},{proof}
                 FROM delivery_operations_old;
                 DROP TABLE delivery_operations_old;",
            ))?;
        }
    }
    if version < 6 {
        // A prior submission or upload is not evidence that proposals were reviewed.
        tx.execute_batch(
            "ALTER TABLE deliveries ADD COLUMN confirmation_generation INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE deliveries ADD COLUMN defects_confirmed INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if version < 8 {
        tx.execute_batch(
            "ALTER TABLE deliveries ADD COLUMN manual_only INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE deliveries ADD COLUMN revision_proof BLOB;",
        )?;
    }
    if version < 9 {
        tx.execute_batch(
            "ALTER TABLE deliveries ADD COLUMN edit_generation INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if version < 10 {
        // An old NULL result proves neither a successful finish nor a missing file.
        tx.execute_batch(
            "ALTER TABLE deliveries ADD COLUMN missing_result INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if version < 11 {
        // Local acknowledgement that a human handled one pending verify operation.
        // The operation row stays untouched so pending listing can filter it out.
        tx.execute_batch(
            "CREATE TABLE delivery_manual_checks (
                task_key BLOB NOT NULL,
                operation_id TEXT NOT NULL,
                revision INTEGER NOT NULL CHECK(revision > 0),
                note TEXT NOT NULL CHECK(length(CAST(note AS BLOB)) > 0 AND length(CAST(note AS BLOB)) <= 4096),
                recorded_at INTEGER NOT NULL CHECK(recorded_at >= 0),
                PRIMARY KEY(task_key, operation_id)
             ) STRICT, WITHOUT ROWID;",
        )?;
        tx.pragma_update(None, "user_version", 11)?;
    }
    tx.commit()?;
    Ok(conn)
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

// An ordered tuple, not delimiter concatenation. The remaining claim attributes
// must match the stored binding but can never create a second row for the same T.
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

/// The CAS is staged, not visible. Only a commit under the live admission
/// boundary can return the revision and authorize snapshot retirement.
pub(crate) struct PendingTurn<'a> {
    tx: rusqlite::Transaction<'a>,
    replaced: ReplacedTurn,
}

pub(crate) struct ReplacedTurn {
    pub(super) revision: u64,
    pub(super) retired: Option<resources::Resource>,
}

impl<'a> PendingTurn<'a> {
    pub(super) fn stage(
        conn: &'a mut Connection,
        task: &DeliveryTask,
        schema: Option<&[u8]>,
        next: &DeliverySource,
        expected: DeliveryVersion,
        revision: u64,
        replacement: Option<&submission::Replacement>,
    ) -> Result<Self, StoreError> {
        let key = key(&task.owner, &task.remote_task_id)?;
        let binding = encode(task)?;
        let scope = submission::operation_scope(&task.owner)?;
        let source = encode(next)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = {
            let mut stmt = tx.prepare(concat!(
                "SELECT revision, task=?2 AND output_schema IS ?3 AS matches_claim, source, snapshot_id,
                        attachment_bytes, CASE WHEN result IS NOT NULL THEN 1 ELSE 0 END AS published,
                        manual_only, revision_proof, edit_generation, ",
                checked_missing_sql!(),
                " FROM deliveries WHERE task_key=?1"
            ))?;
            let mut rows = stmt.query(params![key, binding, schema])?;
            if let Some(row) = rows.next()? {
                // Check the full binding before exposing corruption or releasing an operation.
                let actual = row.get::<_, u64>("revision")?;
                if actual == 0
                    || actual != expected.revision
                    || !row.get::<_, bool>("matches_claim")?
                {
                    return Err(StoreError::Conflict);
                }
                let generation = row
                    .get::<_, u64>("edit_generation")
                    .map_err(|_| StoreError::Corrupt)?;
                if generation % 2 == 1 || generation != expected.edit_generation {
                    return Err(StoreError::Conflict);
                }
                // Even the unoccupied fast path must not erase contradictory facts.
                let missing_result = super::checked_missing(row)?;
                Some((
                    row.get::<_, bool>("published")?.then_some(actual),
                    row.get::<_, Vec<u8>>("source")?,
                    missing_result,
                    row.get::<_, Option<String>>("snapshot_id")?,
                    row.get::<_, u64>("attachment_bytes")?,
                    super::revision_proof(row)?,
                ))
            } else if expected == DeliveryVersion::unedited(0) {
                None
            } else {
                return Err(StoreError::Conflict);
            }
        };
        let published_revision = current.as_ref().and_then(|row| row.0);
        let released = submission::release_for_replacement(
            &tx,
            &key,
            &scope,
            &task.remote_task_id,
            published_revision,
        )?;
        // Never commit the release of a different operation, even if it too
        // became replaceable while we were registering the new turn.
        if released.as_ref() != replacement.and_then(|r| r.operation.as_ref()) {
            return Err(StoreError::Conflict);
        }
        let retired = match current {
            None => {
                tx.execute("INSERT INTO deliveries (task_key, task, output_schema, revision, source) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![key, binding, schema, revision, source])?;
                None
            }
            Some((_, prior, missing_result, id, bytes, proof)) => {
                let prior =
                    decode_turn_source(&prior, &task.owner, expected.revision, missing_result)?;
                if let Some(checked) = replacement {
                    if checked.source != prior {
                        return Err(StoreError::Conflict);
                    }
                    checked.basis.recheck(&tx, &key, expected.revision)?;
                } else if proof.is_some() {
                    return Err(StoreError::Corrupt);
                }
                // A fresh revision does not make a replayed ACP invocation newer.
                if prior.locator == next.locator
                    && prior.run_uuid == next.run_uuid
                    && prior.prompt_id == next.prompt_id
                    && next.retry_attempt <= prior.retry_attempt
                {
                    return Err(StoreError::Conflict);
                }
                if tx.execute(
                    "UPDATE deliveries SET revision=?2, source=?3, missing_result=0, result=NULL, snapshot_id=NULL,
                            attachments=NULL, attachment_bytes=0,
                            confirmation_generation=0, defects_confirmed=0,
                            manual_only=0, revision_proof=NULL, edit_generation=0
                     WHERE task_key=?1 AND revision=?4 AND edit_generation=?5",
                    params![
                        key,
                        revision,
                        source,
                        expected.revision,
                        expected.edit_generation
                    ],
                )? != 1
                {
                    return Err(StoreError::Conflict);
                }
                // Until the old files are gone their bytes still belong to quota.
                // If there is no retirement slot, roll the entire replacement back.
                id.map(|id| resources::Resource::retire(&tx, id, bytes, key))
                    .transpose()?
            }
        };
        Ok(Self {
            tx,
            replaced: ReplacedTurn { revision, retired },
        })
    }

    pub(crate) fn commit(self) -> Result<ReplacedTurn, StoreError> {
        self.tx.commit()?;
        Ok(self.replaced)
    }
}

// Preflight and the only publication CAS bind exactly the same unoccupied turn.
macro_rules! pending_turn_sql {
    () => {
        concat!(
            " WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4 AND output_schema IS ?5
              AND missing_result=0 AND ",
            clean_turn_sql!(),
            " AND NOT EXISTS (SELECT 1 FROM delivery_operations WHERE task_key=?1)"
        )
    };
}

impl DeliveryStore {
    pub(super) fn freeze_candidate(
        &self,
        turn: DeliveryTurn,
    ) -> Result<FrozenDelivery, StoreError> {
        let key = key(&turn.task.owner, &turn.task.remote_task_id)?;
        let binding = encode(&turn.task)?;
        let source = encode(&turn.source)?;
        // Reject superseded callbacks before touching their output. Release the read
        // guard here; only the final CAS below fences replacements during the copy.
        let pending: bool = self.connection()?.query_row(
            concat!(
                "SELECT EXISTS(SELECT 1 FROM deliveries",
                pending_turn_sql!(),
                ")"
            ),
            params![key, turn.revision, binding, source, turn.output_schema],
            |row| row.get(0),
        )?;
        if !pending {
            return Err(StoreError::Conflict);
        }
        check_root(&self.root)?;
        let files = turn
            .output
            .freeze(&self.root, &turn.schema, turn.material_entries())?;
        Ok(FrozenDelivery {
            root: turn.root,
            key,
            binding,
            output_schema: turn.output_schema,
            revision: turn.revision,
            source: turn.source,
            files,
        })
    }

    /// Reserve the SQLite writer before entering any turn-admission critical section.
    /// Keep ownership of uncommitted files here so that all failure paths release the
    /// admission locks, transaction and connection before unlinking the snapshot.
    pub(crate) fn with_publication<T, E: From<StoreError>>(
        &self,
        candidate: FrozenDelivery,
        operation: impl FnOnce(PendingPublication<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        if candidate.root != self.root {
            return Err(StoreError::InvalidSource.into());
        }
        check_root(&self.root)?;
        let source = encode(&candidate.source)?;
        let manifest = candidate
            .files
            .as_ref()
            .map(|files| encode(&files.attachments))
            .transpose()?;
        let mut candidate = candidate;
        let mut published = PublishedSnapshot(None);
        let mut conn = self.connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::from)?;
        operation(PendingPublication {
            tx,
            candidate: &mut candidate,
            source: &source,
            manifest: manifest.as_deref(),
            published: &mut published,
        })
    }
}

/// Keep the old snapshot charged until retirement has actually removed its files.
pub(super) fn transfer_snapshot(
    tx: &rusqlite::Transaction<'_>,
    key: &[u8],
    frozen: &files::Frozen,
    bytes: u64,
) -> Result<(), StoreError> {
    if bytes != 0
        && tx.execute(
            "UPDATE quota SET used=used+?1 WHERE used+?1<=?2",
            params![bytes, MAX_COMMITTED_BYTES],
        )? != 1
    {
        return Err(StoreError::Capacity);
    }
    frozen.transfer(tx, key, bytes)
}

// Detach after releasing both locks, even if the caller unwinds after commit.
struct PublishedSnapshot(Option<files::Frozen>);

impl Drop for PublishedSnapshot {
    fn drop(&mut self) {
        if let Some(files) = self.0.take() {
            files.persist();
        }
    }
}

/// A borrowed, one-shot publication capability. No file handles or transaction
/// can escape the scope that acquired the writer.
pub(crate) struct PendingPublication<'a> {
    tx: rusqlite::Transaction<'a>,
    candidate: &'a mut FrozenDelivery,
    source: &'a [u8],
    manifest: Option<&'a [u8]>,
    published: &'a mut PublishedSnapshot,
}

impl PendingPublication<'_> {
    pub(crate) fn commit_direct(self, finish: &DeliveryFinish<'_>) -> Result<u64, StoreError> {
        let candidate = &self.candidate;
        if !matches!(&finish.completion, DeliveryCompletion::Direct { .. })
            || !candidate.source.accepts(finish)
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
            source,
            manifest,
            published,
        } = self;
        let revision = next_revision(candidate.revision)?;
        let (result, snapshot, bytes) = match &candidate.files {
            Some(files) => (
                Some(files.result.as_slice()),
                files.id(),
                files.attachments.iter().map(|a| a.bytes).sum::<u64>(),
            ),
            None => (None, None, 0),
        };
        if tx.execute(
            concat!(
                "UPDATE deliveries SET revision=?6, result=?7, snapshot_id=?8,
                 attachments=?9, attachment_bytes=?10, missing_result=?11",
                pending_turn_sql!()
            ),
            params![
                candidate.key,
                candidate.revision,
                candidate.binding,
                source,
                candidate.output_schema,
                revision,
                result,
                snapshot,
                manifest,
                bytes,
                candidate.files.is_none()
            ],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        if let Some(files) = &candidate.files {
            transfer_snapshot(&tx, &candidate.key, files, bytes)?;
        }
        tx.commit()?;
        published.0 = candidate.files.take();
        Ok(revision)
    }
}
