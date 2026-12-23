//! Read-only view of the current published draft behind one pending operation.

use rusqlite::types::ValueRef;

use super::super::super::{
    DELIVERY_IDENTITY_SQL, DeliverySource, DeliveryStore, DeliveryTask, MAX_SCHEMA_BYTES,
    PENDING_REVIEW_SQL, StoreError, checked_missing, files, revision_proof, store,
};
use super::super::{ReviewAttachment, Submission, SubmissionState, SubmissionStep};
use super::{PendingScope, scope_key};
use crate::multica_delivery::{
    Delivery, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, parse_delivery_v1, valid_key,
};

// The same bound as the frozen attachment manifest; payloads are never loaded here.
const MAX_ATTACHMENTS_BYTES: usize =
    MAX_DELIVERY_BYTES + MAX_LOCAL_ATTACHMENTS * (files::MAX_MATERIALS_BYTES + 256);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDraftCommand<'a> {
    pub remote_task_id: &'a str,
    pub operation_id: uuid::Uuid,
    pub revision: u64,
    pub expected_step: &'a SubmissionStep,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDraftReview {
    pub remote_task_id: String,
    pub operation: Submission,
    pub edit_generation: u64,
    pub manual_only: bool,
    pub draft: Delivery,
    pub attachments: Vec<ReviewAttachment>,
}

struct RawPendingDraft {
    task: Vec<u8>,
    revision: u64,
    result: Option<Vec<u8>>,
    missing_result: Result<bool, StoreError>,
    proof: Result<Option<[u8; blake3::OUT_LEN]>, StoreError>,
    edit_generation: Result<u64, StoreError>,
    operation: Option<Result<Submission, StoreError>>,
    attachments: Option<Vec<u8>>,
}

/// Stable identity of one task's current published delivery, without its draft or
/// attachment payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryIdentity {
    pub remote_task_id: String,
    pub task: DeliveryTask,
    pub source: DeliverySource,
    pub output_schema: Option<Vec<u8>>,
    pub revision: u64,
    pub edit_generation: u64,
    pub manual_only: bool,
    pub missing_result: bool,
    pub has_draft: bool,
    pub submission: Option<Submission>,
}

struct RawDeliveryIdentity {
    task: Vec<u8>,
    revision: u64,
    source: Vec<u8>,
    has_draft: bool,
    output_schema: Result<Option<Vec<u8>>, StoreError>,
    missing_result: Result<bool, StoreError>,
    proof: Result<Option<[u8; blake3::OUT_LEN]>, StoreError>,
    edit_generation: Result<u64, StoreError>,
    operation: Option<Result<Submission, StoreError>>,
}

impl DeliveryStore {
    /// Read-only point query by current pending scope and remote task id.
    pub fn delivery_identity(
        &self,
        mut current_scope: impl FnMut() -> Option<PendingScope>,
        remote_task_id: &str,
    ) -> Result<Option<DeliveryIdentity>, StoreError> {
        let scope = current_scope().ok_or(StoreError::InvalidClaim)?;
        let scope_bytes = scope_key(&scope.origin, &scope.workspace_id, &scope.runtime_id)?;
        if !valid_key(remote_task_id) {
            return Err(StoreError::NotFound);
        }
        let key = store::scoped_task_key(
            &scope.origin,
            &scope.workspace_id,
            &scope.runtime_id,
            remote_task_id,
        )?;
        let raw = {
            let conn = self.connection()?;
            conn.query_row_and_then(DELIVERY_IDENTITY_SQL, [&key], |row| {
                let has_operation = row.get::<_, bool>("has_operation")?;
                if !row.get::<_, bool>("has_delivery")? {
                    return if has_operation {
                        Err(StoreError::Corrupt)
                    } else {
                        Ok(None)
                    };
                }
                let revision = row.get::<_, u64>("delivery_revision")?;
                let task = row.get::<_, Vec<u8>>("task")?;
                let source = row.get::<_, Vec<u8>>("source")?;
                let output_schema = match row.get_ref("output_schema")? {
                    ValueRef::Null => Ok(None),
                    ValueRef::Blob(bytes) => {
                        if bytes.len() > MAX_SCHEMA_BYTES {
                            Err(StoreError::Corrupt)
                        } else {
                            Ok(Some(bytes.to_vec()))
                        }
                    }
                    _ => Err(StoreError::Corrupt),
                };
                // SQL projects only presence (result IS NOT NULL): never select or
                // materialize the result body in this read-only identity query.
                let has_draft = row.get::<_, bool>("has_draft")?;
                let operation = has_operation.then(|| {
                    super::super::read_bound_submission(
                        row,
                        &scope_bytes,
                        remote_task_id,
                        has_draft.then_some(revision),
                    )
                });
                Ok(Some(RawDeliveryIdentity {
                    task,
                    revision,
                    source,
                    has_draft,
                    output_schema,
                    missing_result: checked_missing(row),
                    proof: revision_proof(row),
                    edit_generation: row
                        .get::<_, u64>("edit_generation")
                        .map_err(|_| StoreError::Corrupt),
                    operation,
                }))
            })?
        };
        if current_scope().as_ref() != Some(&scope) {
            return Err(StoreError::InvalidClaim);
        }
        let Some(raw) = raw else {
            return Ok(None);
        };
        let task: DeliveryTask = store::decode(&raw.task)?;
        task.validate().map_err(|_| StoreError::Corrupt)?;
        if task.owner.origin != scope.origin
            || task.owner.workspace_id != scope.workspace_id
            || task.owner.runtime_id != scope.runtime_id
            || task.remote_task_id != remote_task_id
        {
            return Err(StoreError::NotFound);
        }
        let missing_result = raw.missing_result?;
        let manual_only = raw.proof?.is_some();
        let edit_generation = raw.edit_generation?;
        let output_schema = raw.output_schema?;
        let source =
            store::decode_turn_source(&raw.source, &task.owner, raw.revision, missing_result)?;
        let submission = raw.operation.transpose()?;
        Ok(Some(DeliveryIdentity {
            remote_task_id: remote_task_id.to_owned(),
            task,
            source,
            output_schema,
            revision: raw.revision,
            edit_generation,
            manual_only,
            missing_result,
            has_draft: raw.has_draft,
            submission,
        }))
    }

    /// Read-only point query of the current published draft for one pending
    /// operation. Never opens attachments, contacts the network, or writes.
    pub fn review_pending_draft(
        &self,
        mut current_scope: impl FnMut() -> Option<PendingScope>,
        command: PendingDraftCommand<'_>,
    ) -> Result<PendingDraftReview, StoreError> {
        let scope = current_scope().ok_or(StoreError::InvalidClaim)?;
        let scope_bytes = scope_key(&scope.origin, &scope.workspace_id, &scope.runtime_id)?;
        if !valid_key(command.remote_task_id) {
            return Err(StoreError::NotFound);
        }
        let key = store::scoped_task_key(
            &scope.origin,
            &scope.workspace_id,
            &scope.runtime_id,
            command.remote_task_id,
        )?;
        let raw = {
            let conn = self.connection()?;
            conn.query_row_and_then(PENDING_REVIEW_SQL, [&key], |row| {
                let has_operation = row.get::<_, bool>("has_operation")?;
                if !row.get::<_, bool>("has_delivery")? {
                    return if has_operation {
                        Err(StoreError::Corrupt)
                    } else {
                        Ok(None)
                    };
                }
                let revision = row.get::<_, u64>("delivery_revision")?;
                let task = row.get::<_, Vec<u8>>("task")?;
                let result = match row.get_ref("result")? {
                    ValueRef::Blob(bytes) => {
                        if bytes.len() > MAX_DELIVERY_BYTES {
                            return Err(StoreError::Corrupt);
                        }
                        Some(bytes.to_vec())
                    }
                    ValueRef::Null => None,
                    _ => return Err(StoreError::Corrupt),
                };
                let attachments = match row.get_ref("attachments")? {
                    ValueRef::Null => None,
                    value => {
                        let bytes = value.as_blob().map_err(|_| StoreError::Corrupt)?;
                        if bytes.len() > MAX_ATTACHMENTS_BYTES {
                            return Err(StoreError::Corrupt);
                        }
                        Some(bytes.to_vec())
                    }
                };
                let operation = has_operation.then(|| {
                    super::super::read_bound_submission(
                        row,
                        &scope_bytes,
                        command.remote_task_id,
                        Some(revision),
                    )
                });
                Ok(Some(RawPendingDraft {
                    task,
                    revision,
                    result,
                    missing_result: checked_missing(row),
                    proof: revision_proof(row),
                    edit_generation: row
                        .get::<_, u64>("edit_generation")
                        .map_err(|_| StoreError::Corrupt),
                    operation,
                    attachments,
                }))
            })?
        };
        if current_scope().as_ref() != Some(&scope) {
            return Err(StoreError::InvalidClaim);
        }
        let Some(raw) = raw else {
            return Err(StoreError::NotFound);
        };
        let task: DeliveryTask = store::decode(&raw.task)?;
        task.validate().map_err(|_| StoreError::Corrupt)?;
        if task.owner.origin != scope.origin
            || task.owner.workspace_id != scope.workspace_id
            || task.owner.runtime_id != scope.runtime_id
            || task.remote_task_id != command.remote_task_id
        {
            return Err(StoreError::NotFound);
        }
        // A removed or replaced operation leaves a valid delivery row behind;
        // that is a stale view (refresh), not a damaged record. Check the pinned
        // operation identity before reading the draft or replacement state.
        let operation = raw.operation.transpose()?;
        let Some(operation) = operation else {
            return Err(StoreError::Conflict);
        };
        if operation.operation_id != command.operation_id
            || operation.revision != command.revision
            || operation.revision != raw.revision
            || &operation.step != command.expected_step
            || operation.state == SubmissionState::Accepted
        {
            return Err(StoreError::Conflict);
        }
        let missing_result = raw.missing_result?;
        if missing_result {
            return Err(StoreError::Corrupt);
        }
        let result = raw.result.ok_or(StoreError::Corrupt)?;
        let draft = parse_delivery_v1(&result).map_err(|_| StoreError::Corrupt)?;
        let manual_only = raw.proof?.is_some();
        let edit_generation = raw.edit_generation?;
        // A pending operation is always present here, so the load_detail editing
        // rule (`is_editing && (!unconfirmed || submission.is_some())`) rejects
        // every odd generation; the draft is always Some in the other branches.
        let inconsistent =
            (edit_generation == 0 && manual_only && !matches!(draft, Delivery::Fail { .. }))
                || (edit_generation != 0 && !manual_only)
                || edit_generation % 2 == 1;
        if inconsistent {
            return Err(StoreError::Corrupt);
        }
        let attachments = match raw.attachments.as_deref() {
            None => Vec::new(),
            Some(raw) => decode_attachments(raw)?,
        };
        Ok(PendingDraftReview {
            remote_task_id: command.remote_task_id.to_owned(),
            operation,
            edit_generation,
            manual_only,
            draft,
            attachments,
        })
    }
}

fn decode_attachments(raw: &[u8]) -> Result<Vec<ReviewAttachment>, StoreError> {
    if raw == b"[]" {
        return Ok(Vec::new());
    }
    let entries: Vec<files::Attachment> = store::decode(raw)?;
    if entries.len() > MAX_LOCAL_ATTACHMENTS || store::encode(&entries)?.as_slice() != raw {
        return Err(StoreError::Corrupt);
    }
    Ok(entries
        .into_iter()
        .map(|entry| ReviewAttachment {
            field: entry.field,
            name: entry.name,
            bytes: entry.bytes,
        })
        .collect())
}
