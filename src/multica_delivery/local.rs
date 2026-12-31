//! Backend-only delivery candidates. Call from a blocking worker. No claim credentials,
//! remote writes or inference of execution success from the presence of a file.

use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde::{Deserialize, Serialize};

use super::{
    Delivery, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, NodeRules, OutputSchema,
    parse_manifest_v1, valid_key,
};
use crate::acp::{events::AcpLifecycleHeader, interaction::AcpPromptInteractionIdentity};
use crate::config::RemoteRetryOwner;
use crate::storage::GoldBandPaths;

mod cleanup;
mod files;
pub use files::FileError;
mod inputs;
pub use inputs::{InputDir, InputsError};
mod prompt;
pub use prompt::DeliveryPromptError;
mod settlement;
pub use settlement::{NodeState, RemoteState, Settlement};
mod source;
pub use source::*;
mod store;
mod submission;
pub use submission::*;

#[cfg(test)]
mod tests;

const MAX_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_COMMITTED_BYTES: u64 = 10 * files::MAX_ATTACHMENT_BYTES;
// Keys and filenames are already bounded by the result; allow metadata and digest per entry.
const MAX_MANIFEST_BYTES: usize = MAX_DELIVERY_BYTES + MAX_LOCAL_ATTACHMENTS * 256;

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
    #[error(transparent)]
    Verification(#[from] VerificationError),
    #[error("delivery.conflict")]
    Conflict,
    #[error("delivery.not_resubmittable")]
    NotResubmittable,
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
    /// Reading the manifest itself, distinct from resolving its attachments.
    #[error("delivery.file")]
    ResultFile(#[source] FileError),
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

/// One ephemeral files workspace per Workflow binding. Its parent is never
/// a source of result.json, and no directory listing is part of the protocol.
pub(crate) struct WorkflowFiles {
    root: PathBuf,
    task: DeliveryTask,
    output: files::OutputDir,
}

impl WorkflowFiles {
    fn check(&self) -> Result<(), StoreError> {
        store::check_root(&self.root)?;
        self.output.check_anchors(&self.root)?;
        Ok(())
    }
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
    shared_files: Option<Arc<WorkflowFiles>>,
    previous: Option<files::Previous>,
}

impl DeliveryTurn {
    /// What the server lets the claimed node conclude; shapes the prompt and the freeze check.
    pub(crate) fn with_rules(mut self, rules: NodeRules) -> Self {
        self.rules = rules;
        self
    }

    pub(crate) fn with_shared_files(
        mut self,
        shared: Arc<WorkflowFiles>,
    ) -> Result<Self, StoreError> {
        if !self.source.is_workflow() || self.task != shared.task || self.root != shared.root {
            return Err(StoreError::InvalidSource);
        }
        shared.check()?;
        self.shared_files = Some(shared);
        Ok(self)
    }

    pub fn path(&self) -> &Path {
        self.output.path()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Only slots pinned by the preceding published result of this claim.
    pub fn previous_attachments(&self) -> &[ReviewAttachment] {
        self.previous
            .as_ref()
            .map_or(&[], |prior| prior.review.as_slice())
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
    /// Names one state of the row. Each reservation and publication advances it.
    pub revision: u64,
    pub source: DeliverySource,
    /// None until published, or after a successful execution produced no result file.
    pub draft: Option<Delivery>,
    /// The standalone files of the published manifest, as it lists them. They are
    /// frozen attachments like the ones a `file` field names.
    pub files: Vec<String>,
    missing_result: bool,
    /// Metadata of the frozen attachments the published draft references. It outlives
    /// their local copy, which an accepted submission gives up.
    pub attachments: Vec<ReviewAttachment>,
    /// Code changed in a later managed turn without a replacement result.
    pub stale_after_change: bool,
    /// What earlier submissions of this task already created remotely.
    pub created: CreatedFacts,
    pub submission: Submission,
    snapshot_id: Option<String>,
    /// The same attachments with the digests an upload is checked against.
    manifest: Vec<files::Attachment>,
}

impl DeliveryRecord {
    /// Local eligibility only. A stale result can be replaced but cannot be sent.
    pub fn replaceable(&self) -> bool {
        settlement::replaceable(
            self.submission.state,
            self.submission.detail.as_ref(),
            !self.created.0.is_empty(),
        )
    }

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
        if self.missing_result
            && (self.result.is_some() || self.snapshot_id.is_some() || self.attachments.is_some())
        {
            return Err(StoreError::Corrupt);
        }
        // The manifest and the snapshot directory exist together or not at all, except
        // that an accepted submission keeps the metadata after giving up the local copy.
        let manifest: Vec<files::Attachment> = match (&self.snapshot_id, self.attachments) {
            (None, None) => Vec::new(),
            (snapshot, Some(raw))
                if snapshot.is_some() || submission.state == SubmissionState::Accepted =>
            {
                store::decode(&raw)?
            }
            _ => return Err(StoreError::Corrupt),
        };
        let attachments = files::review(&manifest);
        let published = self
            .result
            .as_deref()
            .map(parse_manifest_v1)
            .transpose()
            .map_err(|_| StoreError::Corrupt)?;
        let (draft, files) = published.map_or((None, Vec::new()), |manifest| {
            (Some(manifest.delivery), manifest.files)
        });
        Ok(DeliveryRecord {
            task,
            output_schema: self.output_schema,
            revision: self.revision,
            source,
            draft,
            files,
            missing_result: self.missing_result,
            attachments,
            stale_after_change: submission.stale_after_change(),
            created: store::decode(&self.created)?,
            submission,
            snapshot_id: self.snapshot_id,
            manifest,
        })
    }
}
// Every column of one task. A row without its submission row reads as corrupt.
const RECORD_SQL: &str = "SELECT task, output_schema, revision, source, result, missing_result,
        snapshot_id, attachments, created,
        state, step, detail, updated_at, manually_checked_at
    FROM deliveries LEFT JOIN submissions ON submissions.task_key=deliveries.task_key
    WHERE deliveries.task_key=?1";
pub struct DeliveryStore {
    root: PathBuf,
    db: Mutex<Connection>,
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
        })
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
            && let Err(error) = files::remove_registered(&self.root, id, files::Managed::Snapshot)
        {
            tracing::warn!(code = "delivery.snapshot_cleanup_failed", reason = %error);
        }
    }

    pub(crate) fn workflow_files(
        &self,
        task: &DeliveryTask,
    ) -> Result<Arc<WorkflowFiles>, StoreError> {
        task.validate()?;
        Ok(Arc::new(WorkflowFiles {
            root: self.root.clone(),
            task: task.clone(),
            output: files::OutputDir::create(&self.root)?,
        }))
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
        admit: impl FnOnce(store::PendingTurn<'_>) -> Result<(), E>,
    ) -> Result<DeliveryTurn, E> {
        task.validate()?;
        if !source.validate(&task.owner) {
            return Err(StoreError::InvalidSource.into());
        }
        let schema = checked_schema(output_schema)?;
        let revision = store::next_revision(expected_revision)?;
        store::check_root(&self.root)?;
        let output = files::OutputDir::create(&self.root)?;
        let previous = {
            let mut conn = self.connection()?;
            let (pending, previous) = store::PendingTurn::stage(
                &mut conn,
                task,
                output_schema,
                &source,
                expected_revision,
                revision,
            )?;
            admit(pending)?;
            previous
        };
        Ok(DeliveryTurn {
            root: self.root.clone(),
            task: task.clone(),
            revision,
            source,
            output,
            schema,
            output_schema: output_schema.map(<[u8]>::to_vec),
            rules: NodeRules::default(),
            shared_files: None,
            previous,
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
