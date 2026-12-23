//! Backend-only delivery candidates. Call from a blocking worker. No claim credentials,
//! remote writes or inference of execution success from the presence of a file.

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde::{Deserialize, Serialize};

use super::{Delivery, OutputSchema, parse_delivery_v1, valid_key};
use crate::acp::{events::AcpLifecycleHeader, interaction::AcpPromptInteractionIdentity};
use crate::config::RemoteRetryOwner;
use crate::storage::GoldBandPaths;

mod files;
pub use files::FileError;
mod prompt;
pub use prompt::DeliveryPromptError;
mod resources;
mod source;
pub use source::*;
// Both an unfinished turn and a confirmed absence must be free of draft state.
// Keep these predicates in CASE/WHERE conditions: IS NULL only needs the column
// type, not the manifest bytes. Operations are checked by the keyed lookup.
macro_rules! clean_turn_sql {
    () => {
        "result IS NULL AND snapshot_id IS NULL AND attachment_bytes=0
         AND confirmation_generation=0 AND defects_confirmed=0
         AND manual_only=0 AND revision_proof IS NULL AND edit_generation=0
         AND attachments IS NULL"
    };
}

macro_rules! checked_missing_sql {
    () => {
        concat!(
            "CASE WHEN missing_result=0 THEN 0 WHEN missing_result=1 AND ",
            clean_turn_sql!(),
            " THEN 1 END AS checked_missing"
        )
    };
}

mod store;
mod submission;
pub use submission::*;
#[cfg(test)]
mod tests;

const MAX_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_COMMITTED_BYTES: u64 = 10 * files::MAX_ATTACHMENT_BYTES;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("delivery.invalid_claim")]
    InvalidClaim,
    #[error("delivery.invalid_schema")]
    InvalidSchema,
    #[error("delivery.invalid_source")]
    InvalidSource,
    #[error("delivery.unsupported_submission")]
    UnsupportedSubmission,
    #[error("delivery.confirmation_required")]
    ConfirmationRequired,
    #[error("delivery.manual_submission_required")]
    ManualSubmissionRequired,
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

/// Immutable identity from the claim. `flow_node_id` means flow.node.id, not the
/// server's node-run row or the local execution node in `DeliverySource`.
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
        || ![
            origin.server.as_str(),
            &origin.account,
            workspace_id,
            runtime_id,
        ]
        .into_iter()
        .all(valid_key)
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
            || ![
                &owner.agent_id,
                &owner.project_id,
                &owner.task_uuid,
                &owner.run_uuid,
                &self.remote_task_id,
                &self.flow_run_id,
                &self.flow_node_id,
            ]
            .into_iter()
            .all(|s| valid_key(s))
        {
            return Err(StoreError::InvalidClaim);
        }
        Ok(())
    }
}

/// The caller binds this single-use directory to the designated producer invocation.
/// Producing materials never reserves a delivery revision or replaces a draft.
pub(crate) struct MaterialTurn {
    root: PathBuf,
    task: DeliveryTask,
    output: files::OutputDir,
}

/// Temporary, private to the producer's lifetime and the turns explicitly given it.
/// Its random IDs are local to this set, not lookup keys into a persistent registry.
pub(crate) struct FrozenMaterials {
    root: PathBuf,
    task: DeliveryTask,
    files: files::Frozen,
}

/// Non-serializable, single-use authority to freeze this particular invocation.
/// Dropping it abandons the output; it never restores the previous draft.
pub struct DeliveryTurn {
    root: PathBuf,
    task: DeliveryTask,
    revision: u64,
    source: DeliverySource,
    output: files::OutputDir,
    schema: OutputSchema,
    output_schema: Option<Vec<u8>>,
    materials: Vec<Arc<FrozenMaterials>>,
}

impl DeliveryTurn {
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

/// A single-use observation of the visible author's output, not yet a terminal fact.
/// Dropping it discards any private snapshot; no lock or live output is retained.
pub struct FrozenDelivery {
    root: PathBuf,
    key: Vec<u8>,
    binding: Vec<u8>,
    output_schema: Option<Vec<u8>>,
    revision: u64,
    source: DeliverySource,
    /// None only for a verified absent result, never an empty draft.
    files: Option<files::Frozen>,
}

impl FrozenDelivery {
    /// The visible business invocation this snapshot was frozen from. A control
    /// proof must name exactly this source; it never supplies the candidate.
    pub(crate) fn source(&self) -> &DeliverySource {
        &self.source
    }
}

/// Capture both counters when forming a request: discarding an edit keeps the revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryVersion {
    pub revision: u64,
    pub edit_generation: u64,
}

impl DeliveryVersion {
    /// For first use (revision zero) or a newly authored, unedited turn.
    pub const fn unedited(revision: u64) -> Self {
        Self {
            revision,
            edit_generation: 0,
        }
    }
}

/// Point-in-time detail for one task, not a projection of the local Run's lifecycle.
#[derive(Debug)]
pub struct DeliveryRecord {
    pub task: DeliveryTask,
    pub output_schema: Option<Vec<u8>>,
    pub revision: u64,
    pub source: DeliverySource,
    /// Takeover persists even after discarding the edit; only explicit submission remains.
    pub manual_only: bool,
    /// Changes on every edit transition, including those that keep the same revision.
    pub edit_generation: u64,
    /// A confirmed missing result has no draft, just like an unfinished turn.
    pub draft: Option<Delivery>,
    missing_result: bool,
    /// None until a submission intent exists for this draft. Never authorizes a send.
    pub submission: Option<Submission>,
}

impl DeliveryRecord {
    /// True only after this invocation finished successfully without a result file.
    pub fn has_missing_result(&self) -> bool {
        self.missing_result
    }

    pub fn version(&self) -> DeliveryVersion {
        DeliveryVersion {
            revision: self.revision,
            edit_generation: self.edit_generation,
        }
    }

    pub fn is_editing(&self) -> bool {
        self.edit_generation % 2 == 1
    }

    /// A URL is just a value. A local file or a remote attachment UUID
    /// requires a separate upload or ownership-verification capability.
    pub(crate) fn is_simple_pass(&self, schema: &OutputSchema) -> bool {
        let Some(draft @ Delivery::Pass { .. }) = self.draft.as_ref() else {
            return false;
        };
        let mut has_attachment = false;
        schema
            .validate_with_attachments(draft, |_| has_attachment = true)
            .is_ok()
            && !has_attachment
    }
}

// Anchor both lookups to the requested key. An orphan, a wrong projection or a
// mismatched revision must remain visible as corruption, not look like absence.
macro_rules! delivery_detail_sql {
    ($result:literal $(, $extra:literal)*) => {
        concat!(
            "SELECT deliveries.task_key IS NOT NULL AS has_delivery,
                    task, output_schema, deliveries.revision AS delivery_revision, source, ", $result, ",
                    manual_only, revision_proof, edit_generation,
                    delivery_operations.task_key IS NOT NULL AS has_operation,
                    scope, remote_task_id, operation_id, delivery_operations.revision AS revision, mode, state, step_field, step_ordinal",
            ", ", checked_missing_sql!() $(, ", ", $extra)*,
            " FROM (VALUES(?1)) AS requested
              LEFT JOIN deliveries ON deliveries.task_key=requested.column1
              LEFT JOIN delivery_operations ON delivery_operations.task_key=requested.column1"
        )
    };
}

const DELIVERY_DETAIL_SQL: &str = delivery_detail_sql!("result", "defects_confirmed");
const DELIVERY_IDENTITY_SQL: &str = delivery_detail_sql!("result IS NOT NULL AS has_draft");
const SUBMISSION_DETAIL_SQL: &str = delivery_detail_sql!(
    "result",
    "confirmation_generation, defects_confirmed, snapshot_id"
);
const PENDING_REVIEW_SQL: &str = delivery_detail_sql!("result", "attachments");
const MANUAL_CHECK_DETAIL_SQL: &str = delivery_detail_sql!(
    "result",
    "delivery_operations.category AS pending_category, defects_confirmed"
);

fn checked_missing(row: &rusqlite::Row<'_>) -> Result<bool, StoreError> {
    // The SQL projection returns NULL for an invalid flag or contradictory state.
    row.get("checked_missing").map_err(|_| StoreError::Corrupt)
}

fn revision_proof(row: &rusqlite::Row<'_>) -> Result<Option<[u8; blake3::OUT_LEN]>, StoreError> {
    match (row.get_ref("manual_only")?, row.get_ref("revision_proof")?) {
        (ValueRef::Integer(0), ValueRef::Null) => Ok(None),
        (ValueRef::Integer(1), ValueRef::Blob(proof)) => {
            Ok(Some(proof.try_into().map_err(|_| StoreError::Corrupt)?))
        }
        _ => Err(StoreError::Corrupt),
    }
}
const DEFECT_REVIEW_SQL: &str = delivery_detail_sql!(
    "result",
    "confirmation_generation, defects_confirmed, snapshot_id, attachments, attachment_bytes"
);
const SUPPLEMENT_REVIEW_SQL: &str = delivery_detail_sql!(
    "result",
    "defects_confirmed, EXISTS(SELECT 1 FROM delivery_defects WHERE task_key=?1) AS has_created"
);

pub struct DeliveryStore {
    root: PathBuf,
    registry: Arc<resources::Registry>,
    material_budget: Arc<files::MaterialBudget>,
    #[cfg(test)]
    fail_materials_dir: std::sync::atomic::AtomicBool,
}

// Claim admission precedes the first durable delivery row. Share that gap
// across all worker Apps, projects, Store opens and registration generations.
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
        let key = store::scoped_task_key(
            &scope.origin,
            &scope.workspace_id,
            &scope.runtime_id,
            remote_task_id,
        )?;
        if !IN_FLIGHT
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .insert(key.clone())
        {
            return Err(StoreError::Conflict);
        }
        let guard = QueuedAdmission(key);
        // Do not use load(owner): UUIDs do not exist yet, and an unmatched
        // owner must not turn an earlier execution into a fresh queued task.
        let exists: bool = self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1)
                 OR EXISTS(SELECT 1 FROM delivery_operations WHERE task_key=?1)",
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
        let registry = resources::Registry::open(&root)?;
        Ok(Self {
            root,
            registry,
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
        self.registry.connection()
    }

    pub(crate) fn begin_materials(&self, task: &DeliveryTask) -> Result<MaterialTurn, StoreError> {
        task.validate()?;
        store::check_root(&self.root)?;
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
            output: files::OutputDir::create(&self.registry, None)?,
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

    /// First use expects `DeliveryVersion::unedited(0)`. Every successful begin or
    /// promotion advances the revision. For the current prompt and execution locator,
    /// only a strictly newer retry may replace the turn. A failed CAS preserves the draft.
    pub fn begin(
        &self,
        task: &DeliveryTask,
        output_schema: Option<&[u8]>,
        source: DeliverySource,
        expected: DeliveryVersion,
    ) -> Result<DeliveryTurn, StoreError> {
        self.begin_checked(task, output_schema, source, expected, |pending| {
            pending.commit()
        })
    }

    /// Reserve the writer before entering the caller's admission boundary. Only
    /// the live check and commit run there; directory I/O stays outside both locks.
    pub(crate) fn begin_checked<E: From<StoreError>>(
        &self,
        task: &DeliveryTask,
        output_schema: Option<&[u8]>,
        source: DeliverySource,
        expected: DeliveryVersion,
        admit: impl FnOnce(store::PendingTurn<'_>) -> Result<store::ReplacedTurn, E>,
    ) -> Result<DeliveryTurn, E> {
        task.validate()?;
        if !source.validate(&task.owner) {
            return Err(StoreError::InvalidSource.into());
        }
        let schema = checked_schema(output_schema)?;
        let revision = store::next_revision(expected.revision)?;
        store::check_root(&self.root)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let replacement =
            submission::Replacement::prepare(self, task, &key, output_schema, expected)?;
        let output = files::OutputDir::create(&self.registry, Some(key))?;
        let store::ReplacedTurn { revision, retired } = {
            let mut conn = self.connection()?;
            let pending = store::PendingTurn::stage(
                &mut conn,
                task,
                output_schema,
                &source,
                expected,
                revision,
                replacement.as_ref(),
            )?;
            admit(pending)?
        };
        if let Some(retired) = retired {
            // The new revision is already durable. Never tell the caller to replay it.
            self.registry.reclaim_retired(&retired);
        }
        Ok(DeliveryTurn {
            root: self.root.clone(),
            task: task.clone(),
            revision,
            source,
            output,
            schema,
            output_schema: output_schema.map(<[u8]>::to_vec),
            materials: Vec::new(),
        })
    }

    /// Freeze the visible business invocation before any hidden control turn or
    /// branch cleanup. Do this outside the admission lock; no draft is published yet.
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

    /// Recheck the overall finish under the caller's admission boundary. Control may
    /// attest to finalization but never supplies the candidate or replaces its author.
    /// The returned revision can represent either a draft or confirmed absence.
    pub fn publish(
        &self,
        frozen: FrozenDelivery,
        finish: &DeliveryFinish<'_>,
        control: Option<&DeliveryControl<'_>>,
    ) -> Result<u64, StoreError> {
        // Workflow/AUTO validation can inspect an entire graph. This synchronous
        // API already has an admission boundary; keep that work outside SQLite.
        if frozen.root != self.root || !frozen.source.accepts_frozen(finish, control) {
            return Err(StoreError::InvalidSource);
        }
        self.with_publication(frozen, |pending| pending.commit_candidate())
    }

    /// Synchronous shortcut when the visible invocation is also the final one. Check
    /// the finish once. With concurrent admission use `freeze` then `publish` instead
    /// of holding the admission lock across filesystem I/O. All failures consume the
    /// handle; retry via a fresh begin, never by re-reading mutable output.
    /// As with `publish`, success does not imply a draft exists.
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
        Ok(self
            .load_detail(owner, remote_task_id, None, DELIVERY_DETAIL_SQL, |_, _| {
                Ok(())
            })?
            .map(|(record, ())| record))
    }

    // A review extends the same point-in-time row, never the ordinary detail projection.
    fn load_detail<T>(
        &self,
        owner: &RemoteRetryOwner,
        remote_task_id: &str,
        expected_task: Option<&DeliveryTask>,
        sql: &str,
        read_extra: impl FnOnce(&rusqlite::Row<'_>, bool) -> Result<T, StoreError>,
    ) -> Result<Option<(DeliveryRecord, T)>, StoreError> {
        let key = store::key(owner, remote_task_id)?;
        let row = self.connection()?.query_row_and_then(sql, [&key], |row| {
            let has_operation = row.get::<_, bool>("has_operation")?;
            if !row.get::<_, bool>("has_delivery")? {
                return if has_operation {
                    Err(StoreError::Corrupt)
                } else {
                    Ok(None)
                };
            }
            let revision = row.get::<_, u64>("delivery_revision")?;
            let result = row.get_ref("result")?;
            let published = result != ValueRef::Null;
            let extra = read_extra(row, published)?;
            // Bound copies under the guard, but keep field and operation errors
            // private until the complete owner has been checked outside it.
            let read_blob = |value: ValueRef<'_>, limit: usize| {
                let bytes = value.as_blob_or_null().map_err(|_| StoreError::Corrupt)?;
                if bytes.is_some_and(|v| v.len() > limit) {
                    return Err(StoreError::Corrupt);
                }
                Ok(bytes.map(<[u8]>::to_vec))
            };
            let operation = has_operation.then(|| {
                submission::read_bound_submission(
                    row,
                    &submission::operation_scope(owner)?,
                    remote_task_id,
                    published.then_some(revision),
                )
            });
            Ok(Some((
                row.get::<_, Vec<u8>>("task")?,
                read_blob(row.get_ref("output_schema")?, MAX_SCHEMA_BYTES),
                revision,
                row.get::<_, Vec<u8>>("source")?,
                read_blob(result, super::MAX_DELIVERY_BYTES),
                checked_missing(row),
                revision_proof(row),
                row.get::<_, u64>("edit_generation")
                    .map_err(|_| StoreError::Corrupt),
                row.get_ref("defects_confirmed")? == ValueRef::Integer(0),
                operation,
                extra,
            )))
        })?;
        let Some((
            task,
            output_schema,
            revision,
            source,
            result,
            missing_result,
            proof,
            edit_generation,
            unconfirmed,
            operation,
            extra,
        )) = row
        else {
            return Ok(None);
        };
        let task: DeliveryTask = store::decode(&task)?;
        if task.owner != *owner || task.remote_task_id != remote_task_id {
            return Ok(None);
        }
        if expected_task.is_some_and(|expected| expected != &task) {
            return Err(StoreError::InvalidClaim);
        }
        let missing_result = missing_result?;
        let submission = operation.transpose()?;
        let manual_only = proof?.is_some();
        let output_schema = output_schema?;
        let draft = result?
            .as_deref()
            .map(parse_delivery_v1)
            .transpose()
            .map_err(|_| StoreError::Corrupt)?;
        let record = DeliveryRecord {
            task,
            output_schema,
            revision,
            manual_only,
            edit_generation: edit_generation?,
            source: store::decode_turn_source(&source, owner, revision, missing_result)?,
            draft,
            missing_result,
            submission,
        };
        // Untouched v8 manual rows were exclusively refusal corrections of Fail.
        if (record.edit_generation == 0
            && manual_only
            && !matches!(record.draft, Some(Delivery::Fail { .. })))
            || (record.edit_generation != 0 && (!manual_only || record.draft.is_none()))
            || (record.is_editing() && (!unconfirmed || record.submission.is_some()))
        {
            return Err(StoreError::Corrupt);
        }
        Ok(Some((record, extra)))
    }

    /// No client-provided path or snapshot ID. Resolve just the current manifest, not
    /// the result body. Recheck the revision after the potentially slow verified open.
    pub fn open_attachment(
        &self,
        owner: &RemoteRetryOwner,
        remote_task_id: &str,
        revision: u64,
        field: &str,
    ) -> Result<File, StoreError> {
        let key = store::key(owner, remote_task_id)?;
        let (task, snapshot) = self
            .connection()?
            .query_row(
                "SELECT task, CASE WHEN missing_result=0 AND result IS NOT NULL THEN 1 ELSE 0 END,
                        snapshot_id, attachments
                 FROM deliveries WHERE task_key=?1 AND revision=?2 AND snapshot_id IS NOT NULL",
                params![key, revision],
                |row| {
                    let snapshot = if row.get::<_, bool>(1)? {
                        Some((row.get::<_, String>(2)?, row.get::<_, Vec<u8>>(3)?))
                    } else {
                        None
                    };
                    Ok((row.get::<_, Vec<u8>>(0)?, snapshot))
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let task: DeliveryTask = store::decode(&task)?;
        if task.owner != *owner || task.remote_task_id != remote_task_id {
            return Err(StoreError::NotFound);
        }
        let (id, manifest) = snapshot.ok_or(StoreError::Corrupt)?;
        let attachments: Vec<files::Attachment> = store::decode(&manifest)?;
        let attachment = attachments
            .iter()
            .find(|a| a.field == field)
            .ok_or(StoreError::NotFound)?;
        store::check_root(&self.root)?;
        let file = files::open_verified(&self.root, &id, attachment)?;
        let current: bool = self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND revision=?2 AND snapshot_id=?3
             AND result IS NOT NULL AND missing_result=0)",
            params![key, revision, id], |row| row.get(0),
        )?;
        if !current {
            return Err(StoreError::Conflict);
        }
        Ok(file)
    }
}
