//! Backend-only delivery candidates. Call from a blocking worker. No claim credentials,
//! remote writes or inference of execution success from the presence of a file.

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde::{Deserialize, Serialize};

use super::{
    Delivery, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, NodeRules, OutputSchema,
    parse_delivery_v1, valid_key,
};
use crate::acp::{events::AcpLifecycleHeader, interaction::AcpPromptInteractionIdentity};
use crate::config::RemoteRetryOwner;
use crate::storage::GoldBandPaths;

mod cleanup;
mod files;
pub use files::FileError;
mod prompt;
pub use prompt::DeliveryPromptError;
mod source;
pub use source::*;
mod store;
mod submission;
pub use submission::*;

#[cfg(test)]
mod tests;

const MAX_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_COMMITTED_BYTES: u64 = 10 * files::MAX_ATTACHMENT_BYTES;
// Field keys, file names, JSON keys, length and digest must fit in the manifest.
const MAX_MANIFEST_BYTES: usize =
    MAX_DELIVERY_BYTES + MAX_LOCAL_ATTACHMENTS * (files::MAX_MATERIALS_BYTES + 256);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("delivery.invalid_claim")]
    InvalidClaim,
    #[error("delivery.invalid_schema")]
    InvalidSchema,
    #[error("delivery.{0}")]
    NodeRule(super::SchemaError),
    #[error("delivery.invalid_source")]
    InvalidSource,
    #[error("delivery.confirmation_required")]
    ConfirmationRequired,
    #[error("delivery.invalid_revision")]
    InvalidRevision,
    #[error(transparent)]
    Verification(#[from] VerificationError),
    #[error("delivery.conflict")]
    Conflict,
    #[error("delivery.not_found")]
    NotFound,
    #[error("delivery.capacity")]
    Capacity,
    #[error("delivery.untrusted_root")]
    UntrustedRoot,
    #[error("delivery.unavailable")]
    Unavailable,
    #[error("delivery.corrupt")]
    Corrupt,
    #[error("delivery.file")]
    File(#[from] FileError),
    #[error("delivery.io")]
    Io(#[from] std::io::Error),
    #[error("delivery.sqlite")]
    Sqlite(#[from] rusqlite::Error),
}

/// Immutable claim identity; `flow_node_id` is flow.node.id, not a node-run row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliveryTask {
    pub owner: RemoteRetryOwner,
    pub remote_task_id: String,
    pub flow_run_id: String,
    pub flow_node_id: String,
    pub flow_round: u32,
}

fn validate_scope(
    origin: &crate::config::RemoteTranscriptOrigin,
    workspace_id: &str,
    runtime_id: &str,
) -> Result<(), StoreError> {
    let server = url::Url::parse(&origin.server).map_err(|_| StoreError::InvalidClaim)?;
    if !matches!(server.scheme(), "http" | "https")
        || !server.username().is_empty()
        || server.password().is_some()
        || server.query().is_some()
        || server.fragment().is_some()
        || !valid_key(&origin.server)
        || !valid_key(&origin.account)
        || !valid_key(workspace_id)
        || !valid_key(runtime_id)
    {
        return Err(StoreError::InvalidClaim);
    }
    Ok(())
}

// Parsing and prompts use the same default; the claim binding retains the raw Option.
fn schema_bytes(raw: Option<&[u8]>) -> &[u8] {
    raw.unwrap_or(b"[]")
}

pub(crate) fn checked_schema(raw: Option<&[u8]>) -> Result<OutputSchema, StoreError> {
    let bytes = schema_bytes(raw);
    if bytes.len() > MAX_SCHEMA_BYTES {
        return Err(StoreError::InvalidSchema);
    }
    serde_json::from_slice(bytes).map_err(|_| StoreError::InvalidSchema)
}

impl DeliveryTask {
    pub(crate) fn validate(&self) -> Result<(), StoreError> {
        let owner = &self.owner;
        validate_scope(&owner.origin, &owner.workspace_id, &owner.runtime_id)?;
        if self.flow_round == 0
            || !owner.issue_id.as_deref().is_some_and(valid_key)
            || !valid_key(&owner.agent_id)
            || !valid_key(&owner.project_id)
            || !valid_key(&owner.task_uuid)
            || !valid_key(&owner.run_uuid)
            || !valid_key(&self.remote_task_id)
            || !valid_key(&self.flow_run_id)
            || !valid_key(&self.flow_node_id)
        {
            return Err(StoreError::InvalidClaim);
        }
        Ok(())
    }
}

/// Single-use directory bound to the designated producer; producing reserves no revision.
pub(crate) struct MaterialTurn {
    root: PathBuf,
    task: DeliveryTask,
    output: files::OutputDir,
}

/// Temporary, private to the producer's lifetime and the turns explicitly given it.
pub(crate) struct FrozenMaterials {
    root: PathBuf,
    task: DeliveryTask,
    files: files::Frozen,
}

/// Single-use authority to freeze this invocation; dropping abandons the output.
pub struct DeliveryTurn {
    root: PathBuf,
    task: DeliveryTask,
    revision: u64,
    source: DeliverySource,
    output: files::OutputDir,
    schema: OutputSchema,
    output_schema: Option<Vec<u8>>,
    rules: NodeRules,
    materials: Vec<Arc<FrozenMaterials>>,
}

impl DeliveryTurn {
    /// What the server lets the claimed node conclude; shapes the prompt and the freeze check.
    pub(crate) fn with_rules(mut self, rules: NodeRules) -> Self {
        self.rules = rules;
        self
    }

    pub(crate) fn with_materials(
        mut self,
        materials: Arc<FrozenMaterials>,
    ) -> Result<Self, StoreError> {
        let snapshot = materials.files.id().ok_or(StoreError::InvalidSource)?;
        if self.task != materials.task
            || self.root != materials.root
            || materials.files.attachments.is_empty()
            || self
                .materials
                .iter()
                .any(|set| set.files.id() == Some(snapshot))
        {
            return Err(StoreError::InvalidSource);
        }
        // IDs must be unambiguous across the whole offer, not merely within one producer.
        let mut ids: HashSet<_> = self.material_entries().map(|(_, a)| &a.field).collect();
        if ids.len() + materials.files.attachments.len() > super::MAX_LOCAL_ATTACHMENTS
            || materials
                .files
                .attachments
                .iter()
                .any(|a| !ids.insert(&a.field))
        {
            return Err(StoreError::InvalidSource);
        }
        self.materials.push(materials);
        Ok(self)
    }

    // The prompt and the resolver traverse exactly the same authorized snapshots.
    fn material_entries(&self) -> impl Iterator<Item = (&str, &files::Attachment)> + Clone {
        self.materials.iter().flat_map(|set| {
            let snapshot = set.files.id().expect("snapshot checked by with_materials");
            set.files
                .attachments
                .iter()
                .map(move |attachment| (snapshot, attachment))
        })
    }

    pub fn path(&self) -> &Path {
        self.output.path()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn schema_json(&self) -> &[u8] {
        schema_bytes(self.output_schema.as_deref())
    }
}

/// Single-use observation of the visible author's output; dropping discards its snapshot.
pub struct FrozenDelivery {
    root: PathBuf,
    key: Vec<u8>,
    revision: u64,
    source: DeliverySource,
    /// None only for a verified absent result, never an empty draft.
    files: Option<files::Frozen>,
}

impl FrozenDelivery {
    /// The visible invocation this snapshot came from; a control proof must name it.
    pub(crate) fn source(&self) -> &DeliverySource {
        &self.source
    }
}

/// Point-in-time detail for one task, not a projection of the local Run's lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryRecord {
    pub task: DeliveryTask,
    pub output_schema: Option<Vec<u8>>,
    /// Names one state of the row. Every begin, publication and save advances it.
    pub revision: u64,
    pub source: DeliverySource,
    /// None until published, or after a successful execution produced no result file.
    pub draft: Option<Delivery>,
    missing_result: bool,
    /// Metadata of the frozen attachments the published draft references.
    pub attachments: Vec<ReviewAttachment>,
    /// The revision whose proposed defects the user confirmed as one batch.
    pub confirmed_revision: Option<u64>,
    /// What earlier submissions of this task already created remotely.
    pub created: CreatedFacts,
    pub submission: Submission,
    snapshot_id: Option<String>,
    /// The same attachments with the digests an upload is checked against.
    manifest: Vec<files::Attachment>,
}

impl DeliveryRecord {
    /// True only after this invocation finished successfully without a result file.
    pub fn has_missing_result(&self) -> bool {
        self.missing_result
    }
}

/// Raw columns of one task, copied under the connection guard and decoded outside it.
struct RawRecord {
    task: Vec<u8>,
    output_schema: Option<Vec<u8>>,
    revision: u64,
    source: Vec<u8>,
    result: Option<Vec<u8>>,
    snapshot_id: Option<String>,
    attachments: Option<Vec<u8>>,
    confirmed_revision: Option<u64>,
    created: Vec<u8>,
    missing_result: bool,
}

impl RawRecord {
    // Column names must stay in step with RECORD_SQL.
    fn read(row: &rusqlite::Row<'_>) -> Result<Self, StoreError> {
        let corrupt = |_| StoreError::Corrupt;
        let blob = |column: &str, limit: usize| -> Result<Option<Vec<u8>>, StoreError> {
            match row.get_ref(column).map_err(corrupt)? {
                ValueRef::Null => Ok(None),
                ValueRef::Blob(bytes) if bytes.len() <= limit => Ok(Some(bytes.to_vec())),
                _ => Err(StoreError::Corrupt),
            }
        };
        Ok(Self {
            task: row.get("task").map_err(corrupt)?,
            output_schema: blob("output_schema", MAX_SCHEMA_BYTES)?,
            revision: row.get("revision").map_err(corrupt)?,
            source: row.get("source").map_err(corrupt)?,
            result: blob("result", MAX_DELIVERY_BYTES)?,
            snapshot_id: row.get("snapshot_id").map_err(corrupt)?,
            attachments: blob("attachments", MAX_MANIFEST_BYTES)?,
            confirmed_revision: row.get("confirmed_revision").map_err(corrupt)?,
            created: row.get("created").map_err(corrupt)?,
            missing_result: row.get("missing_result").map_err(corrupt)?,
        })
    }

    fn decode(self, submission: Submission) -> Result<DeliveryRecord, StoreError> {
        let task: DeliveryTask = store::decode(&self.task)?;
        let source = store::decode_turn_source(
            &self.source,
            &task.owner,
            self.revision,
            self.missing_result,
        )?;
        // A confirmed absence carries no draft or attachments.
        if self.missing_result && (self.result.is_some() || self.snapshot_id.is_some()) {
            return Err(StoreError::Corrupt);
        }
        // The manifest and the snapshot directory exist together or not at all.
        let manifest: Vec<files::Attachment> = match (&self.snapshot_id, self.attachments) {
            (None, None) => Vec::new(),
            (Some(_), Some(raw)) => store::decode(&raw)?,
            _ => return Err(StoreError::Corrupt),
        };
        let attachments = manifest
            .iter()
            .map(|entry| ReviewAttachment {
                field: entry.field.clone(),
                name: entry.name.clone(),
                bytes: entry.bytes,
            })
            .collect();
        Ok(DeliveryRecord {
            task,
            output_schema: self.output_schema,
            revision: self.revision,
            source,
            draft: self
                .result
                .as_deref()
                .map(parse_delivery_v1)
                .transpose()
                .map_err(|_| StoreError::Corrupt)?,
            missing_result: self.missing_result,
            attachments,
            confirmed_revision: self.confirmed_revision,
            created: store::decode(&self.created)?,
            submission,
            snapshot_id: self.snapshot_id,
            manifest,
        })
    }
}
// Every column of one task. A row without its submission row reads as corrupt.
const RECORD_SQL: &str = "SELECT task, output_schema, revision, source, result, missing_result,
        snapshot_id, attachments, confirmed_revision, created,
        state, step, detail, updated_at, manually_checked_at, note
    FROM deliveries LEFT JOIN submissions ON submissions.task_key=deliveries.task_key
    WHERE deliveries.task_key=?1";
pub struct DeliveryStore {
    root: PathBuf,
    db: Mutex<Connection>,
    material_budget: Arc<files::MaterialBudget>,
    #[cfg(test)]
    fail_materials_dir: std::sync::atomic::AtomicBool,
}

// Claim admission precedes the first durable row; share the gap across all workers and stores.
static IN_FLIGHT: Mutex<BTreeSet<Vec<u8>>> = Mutex::new(BTreeSet::new());

pub(crate) struct QueuedAdmission(Vec<u8>);

impl Drop for QueuedAdmission {
    fn drop(&mut self) {
        if let Ok(mut active) = IN_FLIGHT.lock() {
            active.remove(&self.0);
        }
    }
}

impl DeliveryStore {
    pub(crate) fn reserve_queued(
        &self,
        scope: &PendingScope,
        remote_task_id: &str,
    ) -> Result<QueuedAdmission, StoreError> {
        validate_scope(&scope.origin, &scope.workspace_id, &scope.runtime_id)?;
        if !valid_key(remote_task_id) {
            return Err(StoreError::InvalidClaim);
        }
        let key = scope.key(remote_task_id)?;
        if !IN_FLIGHT
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .insert(key.clone())
        {
            return Err(StoreError::Conflict);
        }
        let guard = QueuedAdmission(key);
        // Do not use load(owner): UUIDs do not exist yet, and a foreign owner must not look fresh.
        let exists: bool = self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1)",
            [&guard.0],
            |row| row.get(0),
        )?;
        if exists {
            return Err(StoreError::Conflict);
        }
        Ok(guard)
    }

    pub fn open(paths: &GoldBandPaths) -> Result<Self, StoreError> {
        let root = store::private_root(paths.user_gold_band_dir().as_std_path())?;
        let mut db = store::open(&root)?;
        cleanup::prepare(&root, &mut db);
        Ok(Self {
            root,
            db: Mutex::new(db),
            material_budget: Default::default(),
            #[cfg(test)]
            fail_materials_dir: Default::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn fail_next_materials_dir(&self) {
        self.fail_materials_dir
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.db.lock().map_err(|_| StoreError::Unavailable)
    }

    /// The row of one task by its primary key. Only bounded copies happen under the guard.
    fn read(&self, key: &[u8]) -> Result<Option<(RawRecord, Submission)>, StoreError> {
        let row: Result<(RawRecord, Submission), StoreError> = self
            .connection()?
            .query_row_and_then(RECORD_SQL, [key], |row| {
                Ok((RawRecord::read(row)?, Submission::read(row)?))
            });
        match row {
            Ok(found) => Ok(Some(found)),
            Err(StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn current(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
    ) -> Result<DeliveryRecord, StoreError> {
        task.validate()?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let (raw, submission) = self.read(&key)?.ok_or(StoreError::NotFound)?;
        let record = raw.decode(submission)?;
        // A different claim binding for the same remote task is not this task.
        if record.task != *task {
            return Err(StoreError::InvalidClaim);
        }
        if record.revision != expected_revision {
            return Err(StoreError::Conflict);
        }
        Ok(record)
    }

    /// Best effort once unreferenced; startup maintenance removes what a failure leaves.
    fn discard_snapshot(&self, id: Option<&str>) {
        if let Some(id) = id
            && let Err(error) = files::remove_registered(&self.root, id, false)
        {
            tracing::warn!(code = "delivery.snapshot_cleanup_failed", reason = %error);
        }
    }

    pub(crate) fn begin_materials(&self, task: &DeliveryTask) -> Result<MaterialTurn, StoreError> {
        task.validate()?;
        #[cfg(test)]
        if self
            .fail_materials_dir
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(FileError::Io(std::io::ErrorKind::PermissionDenied).into());
        }
        Ok(MaterialTurn {
            root: self.root.clone(),
            task: task.clone(),
            output: files::OutputDir::create(&self.root)?,
        })
    }

    pub(crate) fn freeze_materials(
        &self,
        turn: MaterialTurn,
    ) -> Result<FrozenMaterials, StoreError> {
        if self.root != turn.root {
            return Err(StoreError::InvalidSource);
        }
        store::check_root(&self.root)?;
        Ok(FrozenMaterials {
            root: turn.root,
            task: turn.task,
            files: turn
                .output
                .freeze_materials(&self.root, &self.material_budget)?,
        })
    }

    /// First use expects revision 0; every begin or publication advances it. A failed CAS keeps the draft.
    pub fn begin(
        &self,
        task: &DeliveryTask,
        output_schema: Option<&[u8]>,
        source: DeliverySource,
        expected_revision: u64,
    ) -> Result<DeliveryTurn, StoreError> {
        self.begin_checked(task, output_schema, source, expected_revision, |pending| {
            pending.commit()
        })
    }

    /// Reserve the writer before the caller's admission boundary; only the live check
    /// and commit run there, and directory I/O stays outside both locks.
    pub(crate) fn begin_checked<E: From<StoreError>>(
        &self,
        task: &DeliveryTask,
        output_schema: Option<&[u8]>,
        source: DeliverySource,
        expected_revision: u64,
        admit: impl FnOnce(store::PendingTurn<'_>) -> Result<Option<String>, E>,
    ) -> Result<DeliveryTurn, E> {
        task.validate()?;
        if !source.validate(&task.owner) {
            return Err(StoreError::InvalidSource.into());
        }
        let schema = checked_schema(output_schema)?;
        let revision = store::next_revision(expected_revision)?;
        store::check_root(&self.root)?;
        let output = files::OutputDir::create(&self.root)?;
        let retired = {
            let mut conn = self.connection()?;
            let pending = store::PendingTurn::stage(
                &mut conn,
                task,
                output_schema,
                &source,
                expected_revision,
                revision,
            )?;
            admit(pending)?
        };
        // The new revision is already durable. Never tell the caller to replay it.
        self.discard_snapshot(retired.as_deref());
        Ok(DeliveryTurn {
            root: self.root.clone(),
            task: task.clone(),
            revision,
            source,
            output,
            schema,
            output_schema: output_schema.map(<[u8]>::to_vec),
            rules: NodeRules::default(),
            materials: Vec::new(),
        })
    }

    /// Freeze the visible invocation outside the admission lock; publishes nothing yet.
    pub fn freeze(
        &self,
        turn: DeliveryTurn,
        call: &DeliveryInvocation<'_>,
        lifecycle: &AcpLifecycleHeader,
        pending: Option<&AcpPromptInteractionIdentity>,
    ) -> Result<FrozenDelivery, StoreError> {
        if turn.root != self.root || !turn.source.can_freeze(call, lifecycle, pending) {
            return Err(StoreError::InvalidSource);
        }
        self.freeze_candidate(turn)
    }

    /// Recheck the finish under the caller's boundary; control attests finalization only,
    /// never the candidate. The returned revision names a draft or confirmed absence.
    pub fn publish(
        &self,
        frozen: FrozenDelivery,
        finish: &DeliveryFinish<'_>,
        control: Option<&DeliveryControl<'_>>,
    ) -> Result<u64, StoreError> {
        // Workflow validation can walk the graph; keep that work outside SQLite.
        if frozen.root != self.root || !frozen.source.accepts_frozen(finish, control) {
            return Err(StoreError::InvalidSource);
        }
        self.with_publication(frozen, |pending| pending.commit_candidate())
    }

    /// Synchronous shortcut when the visible invocation is also final. With concurrent
    /// admission use `freeze` then `publish`; failures consume the handle, retry via begin.
    pub fn promote(
        &self,
        turn: DeliveryTurn,
        finish: &DeliveryFinish<'_>,
    ) -> Result<u64, StoreError> {
        if turn.root != self.root || !turn.source.accepts(finish) {
            return Err(StoreError::InvalidSource);
        }
        let frozen = self.freeze_candidate(turn)?;
        self.with_publication(frozen, |pending| pending.commit_candidate())
    }

    pub fn load(
        &self,
        owner: &RemoteRetryOwner,
        remote_task_id: &str,
    ) -> Result<Option<DeliveryRecord>, StoreError> {
        let key = store::key(owner, remote_task_id)?;
        let Some((raw, submission)) = self.read(&key)? else {
            return Ok(None);
        };
        let record = raw.decode(submission)?;
        // An unmatched owner must not turn an earlier execution into a fresh queued task.
        let matches = record.task.owner == *owner && record.task.remote_task_id == remote_task_id;
        Ok(matches.then_some(record))
    }

    /// Resolves just the manifest of that revision; no caller path, snapshot ID or result body.
    pub fn open_attachment(
        &self,
        owner: &RemoteRetryOwner,
        remote_task_id: &str,
        revision: u64,
        field: &str,
    ) -> Result<File, StoreError> {
        let key = store::key(owner, remote_task_id)?;
        let (task, id, manifest, valid): (Vec<u8>, String, Vec<u8>, bool) = self
            .connection()?
            .query_row(
                "SELECT task, snapshot_id, attachments, missing_result=0 AND result IS NOT NULL
                 FROM deliveries WHERE task_key=?1 AND revision=?2 AND snapshot_id IS NOT NULL",
                params![key, revision],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let task: DeliveryTask = store::decode(&task)?;
        if task.owner != *owner || task.remote_task_id != remote_task_id {
            return Err(StoreError::NotFound);
        }
        if !valid {
            return Err(StoreError::Corrupt);
        }
        let attachments: Vec<files::Attachment> = store::decode(&manifest)?;
        let attachment = attachments
            .iter()
            .find(|a| a.field == field)
            .ok_or(StoreError::NotFound)?;
        store::check_root(&self.root)?;
        files::open_verified(&self.root, &id, attachment).map_err(StoreError::File)
    }
}
