//! One durable, non-replayable operation on the current published revision of T.
//! Only the caller that committed a step's intent may enter its injected transport.

use chrono::Utc;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, types::ValueRef,
};
use uuid::Uuid;

use super::{
    Delivery, DeliverySource, DeliveryTask, DeliveryVersion, RemoteRetryOwner, StoreError,
    valid_key,
};
use crate::multica_delivery::MAX_NEW_DEFECTS;

mod confirmation;
pub use confirmation::*;
mod defects;
pub use defects::*;
mod manual;
pub use manual::*;
mod pending;
pub use pending::*;
mod references;
pub use references::*;
mod revision;
pub(super) use revision::RevisionBasis;
pub use revision::{
    EditCommand, EditPreview, EditReview, EditTicket, RevisionChanges, RevisionCommand,
    RevisionConclusion, RevisionNote, RevisionProposal, RevisionReview, RevisionTicket,
    SupplementReview, SupplementTicket,
};
mod steps;
mod uploads;
pub use uploads::*;

pub struct SubmissionCommand<'a> {
    pub task: &'a DeliveryTask,
    pub expected: DeliveryVersion,
    pub mode: SubmissionMode,
    pub confirmation: Option<&'a DefectReviewTicket>,
}

/// Explicitly continue this confirmed step, not whichever step is current later.
pub struct ResumeReadyCommand<'a> {
    pub task: &'a DeliveryTask,
    pub expected_revision: u64,
    pub operation_id: Uuid,
    pub expected_step: &'a SubmissionStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionMode {
    Automatic,
    Explicit,
}

impl SubmissionMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Explicit => "explicit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionStep {
    Upload { field: String },
    CreateDefect { ordinal: usize },
    Conclusion,
}

impl SubmissionStep {
    fn field(&self) -> Option<&str> {
        match self {
            Self::Upload { field } => Some(field),
            _ => None,
        }
    }

    fn ordinal(&self) -> Option<usize> {
        match self {
            Self::CreateDefect { ordinal } => Some(*ordinal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionState {
    /// May already have reached the transport. Never replay after interruption.
    Intent,
    /// This step is confirmed. No intent exists for the next step yet.
    Ready,
    NotSent,
    /// This report was accepted. A blocked report does not end the task.
    Accepted,
    Rejected,
    Unknown,
}

/// Only a definitive refusal is Rejected. Ambiguous or lost replies are Unknown;
/// once entered, the transport cannot certify that nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionReply {
    Accepted,
    Rejected,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub operation_id: Uuid,
    pub revision: u64,
    pub mode: SubmissionMode,
    pub step: SubmissionStep,
    pub state: SubmissionState,
}

/// Backend view pinned to one claim lifetime, never an input from the UI or draft.
/// Return None on loss or replacement of the claim, an unconfirmed author or
/// completion, or a newer turn (including one already queued).
#[derive(Clone)]
pub struct SubmissionAuthority {
    pub task: DeliveryTask,
    pub source: DeliverySource,
    pub output_schema: Option<Vec<u8>>,
    pub start_confirmed: bool,
}

impl SubmissionAuthority {
    fn matches(&self, task: &DeliveryTask, source: &DeliverySource, schema: Option<&[u8]>) -> bool {
        self.start_confirmed
            && self.task == *task
            && self.source == *source
            && self.output_schema.as_deref() == schema
    }
}

pub struct SubmissionRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub delivery: &'a Delivery,
}

type ReadyProof = [u8; blake3::OUT_LEN];

pub(super) fn create_table(tx: &Transaction<'_>, version: i64) -> rusqlite::Result<()> {
    tx.execute_batch(&format!(
        "CREATE TABLE delivery_operations (
            task_key BLOB PRIMARY KEY NOT NULL,
            scope BLOB NOT NULL,
            remote_task_id TEXT NOT NULL,
            operation_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision > 0),
            mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
            step_field TEXT CHECK(step_field IS NULL OR length(step_field) > 0),
            state TEXT NOT NULL CHECK(state IN ('intent','ready','not_sent','accepted','rejected','unknown')),
            updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
            ready_proof BLOB,
            step_ordinal INTEGER CHECK(step_ordinal IS NULL OR
                (step_field IS NULL AND step_ordinal >= 0 AND step_ordinal < {MAX_NEW_DEFECTS})),
            category TEXT GENERATED ALWAYS AS (CASE
                WHEN state = 'ready' AND length(ready_proof)={} THEN 'continue'
                WHEN state IN ('intent','unknown','ready') THEN 'verify'
                WHEN state IN ('not_sent','rejected') THEN 'revise'
            END) VIRTUAL,
            CHECK(state != 'ready' OR step_field IS NOT NULL OR step_ordinal IS NOT NULL),
            CHECK(state != 'accepted' OR (step_field IS NULL AND step_ordinal IS NULL))
        ) STRICT;
        CREATE INDEX delivery_operations_pending ON delivery_operations
            (scope, category, updated_at DESC, task_key DESC);",
        blake3::OUT_LEN,
    ))?;
    if version < 4 {
        uploads::create_table(tx)?;
    }
    defects::create_table(tx)
}

fn read_submission(row: &Row<'_>) -> rusqlite::Result<Submission> {
    fn invalid(row: &Row<'_>, column: &str) -> rusqlite::Result<Submission> {
        Err(rusqlite::Error::FromSqlConversionFailure(
            row.as_ref().column_index(column)?,
            row.get_ref(column)?.data_type(),
            Box::new(StoreError::Corrupt),
        ))
    }
    let raw = row.get_ref("operation_id")?.as_str()?;
    let Ok(operation_id) = Uuid::try_parse(raw) else {
        return invalid(row, "operation_id");
    };
    if operation_id.get_variant() != uuid::Variant::RFC4122
        || operation_id.get_version_num() != 4
        || operation_id.to_string() != raw
    {
        return invalid(row, "operation_id");
    }
    let revision = row.get::<_, u64>("revision")?;
    if revision == 0 {
        return invalid(row, "revision");
    }
    let mode = match row.get_ref("mode")?.as_str()? {
        "automatic" => SubmissionMode::Automatic,
        "explicit" => SubmissionMode::Explicit,
        _ => return invalid(row, "mode"),
    };
    let state = match row.get_ref("state")?.as_str()? {
        "intent" => SubmissionState::Intent,
        "ready" => SubmissionState::Ready,
        "not_sent" => SubmissionState::NotSent,
        "accepted" => SubmissionState::Accepted,
        "rejected" => SubmissionState::Rejected,
        "unknown" => SubmissionState::Unknown,
        _ => return invalid(row, "state"),
    };
    let step = match (
        row.get_ref("step_field")?,
        row.get::<_, Option<usize>>("step_ordinal")?,
    ) {
        (ValueRef::Null, None) if state != SubmissionState::Ready => SubmissionStep::Conclusion,
        (ValueRef::Null, Some(ordinal))
            if mode == SubmissionMode::Explicit
                && state != SubmissionState::Accepted
                && ordinal < MAX_NEW_DEFECTS =>
        {
            SubmissionStep::CreateDefect { ordinal }
        }
        (raw @ ValueRef::Text(_), None) if state != SubmissionState::Accepted => {
            let field = raw.as_str()?;
            // A real key fits in its schema. Bound even a corrupt summary before copying.
            if field.len() > super::MAX_SCHEMA_BYTES || !valid_key(field) {
                return invalid(row, "step_field");
            }
            SubmissionStep::Upload {
                field: field.to_owned(),
            }
        }
        _ => return invalid(row, "step_field"),
    };
    Ok(Submission {
        operation_id,
        revision,
        mode,
        step,
        state,
    })
}

pub(super) fn operation_scope(owner: &RemoteRetryOwner) -> Result<Vec<u8>, StoreError> {
    pending::scope_key(&owner.origin, &owner.workspace_id, &owner.runtime_id)
}

/// A primary-key hit must agree with both projections and a published revision.
/// Compare the stored bytes to canonical values so malformed text cannot match.
pub(super) fn read_bound_submission(
    row: &Row<'_>,
    scope: &[u8],
    remote_task_id: &str,
    published_revision: Option<u64>,
) -> Result<Submission, StoreError> {
    if row.get_ref("scope")? != ValueRef::Blob(scope)
        || row.get_ref("remote_task_id")? != ValueRef::Text(remote_task_id.as_bytes())
    {
        return Err(StoreError::Corrupt);
    }
    let operation = read_submission(row).map_err(|_| StoreError::Corrupt)?;
    if Some(operation.revision) != published_revision {
        return Err(StoreError::Corrupt);
    }
    Ok(operation)
}

fn current(
    db: &Connection,
    key: &[u8],
    scope: &[u8],
    remote_task_id: &str,
    published_revision: Option<u64>,
) -> Result<Option<Submission>, StoreError> {
    db.query_row(
        "SELECT scope,remote_task_id,operation_id,revision,mode,state,step_field,step_ordinal
         FROM delivery_operations WHERE task_key=?1",
        [key],
        |row| {
            Ok(read_bound_submission(
                row,
                scope,
                remote_task_id,
                published_revision,
            ))
        },
    )
    .optional()?
    .transpose()
}

/// The old source and exact operation (including absence) reviewed with this evidence.
pub(super) struct Replacement {
    pub(super) source: DeliverySource,
    pub(super) operation: Option<Submission>,
    pub(super) basis: RevisionBasis,
}

/// The deletion and replacement share PendingTurn's transaction. A failed CAS,
/// capacity check or admission restores both the old draft and its operation.
/// Confirmed remote attachments outlive even a replaceable operation.
pub(super) fn release_for_replacement(
    tx: &Transaction<'_>,
    key: &[u8],
    scope: &[u8],
    remote_task_id: &str,
    published_revision: Option<u64>,
) -> Result<Option<Submission>, StoreError> {
    let operation = current(tx, key, scope, remote_task_id, published_revision)?;
    // Only a verified revision can carry creations forward as locked references.
    // A lost operation must not leave a reusable proposal when a receipt exists.
    if defects::has_created(tx, key)? {
        return Err(StoreError::Conflict);
    }
    let Some(operation) = operation else {
        return Ok(None);
    };
    if !matches!(
        operation.state,
        SubmissionState::NotSent | SubmissionState::Rejected
    ) {
        return Err(StoreError::Conflict);
    }
    // A later creation or the conclusion of an approved proposal chain implies
    // a non-empty confirmed prefix. Missing evidence is not permission to retry.
    if operation.step.ordinal().is_some_and(|i| i > 0)
        || (operation.step == SubmissionStep::Conclusion && tx.query_row(
            "SELECT defects_confirmed != 0 OR confirmation_generation != 0 FROM deliveries WHERE task_key=?1",
            [key], |row| row.get::<_, bool>(0),
        )?)
    {
        return Err(StoreError::Corrupt);
    }
    release_operation(tx, key, &operation)?;
    Ok(Some(operation))
}

// Both replacement paths must wait for the original execution slot to be released.
fn release_operation(
    tx: &Transaction<'_>,
    key: &[u8],
    operation: &Submission,
) -> Result<(), StoreError> {
    let state = match operation.state {
        SubmissionState::NotSent => "not_sent",
        SubmissionState::Rejected => "rejected",
        _ => return Err(StoreError::Conflict),
    };
    if tx.execute(
        "DELETE FROM delivery_operations WHERE task_key=?1 AND revision=?2 AND operation_id=?3
         AND step_field IS ?4 AND step_ordinal IS ?5 AND state=?7 AND mode=?8
         AND NOT EXISTS(SELECT 1 FROM delivery_resources WHERE kind=?6 AND id=?3)",
        params![
            key,
            operation.revision,
            operation.operation_id.to_string(),
            operation.step.field(),
            operation.step.ordinal(),
            super::resources::EXECUTION,
            state,
            operation.mode.as_str(),
        ],
    )? != 1
    {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum StepReceipt<'a> {
    Upload(&'a uploads::PreparedUpload, Uuid),
    Defect { ordinal: usize, id: Uuid },
}

/// No new claim is consulted for a reply. Settle only the exact original intent;
/// if saving its receipt fails the transition to Ready must roll back too.
fn record_result(
    db: &mut Connection,
    key: &[u8],
    scope: &[u8],
    remote_task_id: &str,
    result: &Submission,
    confirmation: Option<(StepReceipt<'_>, ReadyProof)>,
) -> Result<(), StoreError> {
    let field = result.step.field();
    let state = match (result.state, confirmation) {
        (SubmissionState::Ready, Some((StepReceipt::Upload(file, _), _)))
            if field == Some(file.field()) =>
        {
            "ready"
        }
        (SubmissionState::Ready, Some((StepReceipt::Defect { ordinal, .. }, _)))
            if result.step.ordinal() == Some(ordinal) =>
        {
            "ready"
        }
        (SubmissionState::NotSent, None) => "not_sent",
        (SubmissionState::Accepted, None) if result.step == SubmissionStep::Conclusion => {
            "accepted"
        }
        (SubmissionState::Rejected, None) => "rejected",
        (SubmissionState::Unknown, None) => "unknown",
        _ => return Err(StoreError::Conflict),
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "UPDATE delivery_operations SET state=?4, updated_at=?5, ready_proof=?10
         WHERE task_key=?1 AND revision=?2 AND operation_id=?3 AND state='intent'
         AND step_field IS ?6 AND scope=?7 AND remote_task_id=?8 AND mode=?9 AND ready_proof IS NULL
         AND step_ordinal IS ?11",
        params![
            key,
            result.revision,
            result.operation_id.to_string(),
            state,
            Utc::now().timestamp_millis(),
            field,
            scope,
            remote_task_id,
            result.mode.as_str(),
            confirmation.map(|(_, proof)| proof),
            result.step.ordinal(),
        ],
    )? != 1
    {
        return Err(StoreError::Conflict);
    }
    if let Some((receipt, _)) = confirmation {
        match receipt {
            StepReceipt::Upload(file, id) => file.confirm(&tx, key, result.revision, id)?,
            StepReceipt::Defect { ordinal, id } => {
                defects::confirm(&tx, key, result.revision, ordinal, id)?
            }
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_original_intent_can_settle_once_even_for_an_unknown_reply() {
        // Late replies cannot settle another upload, creation or conclusion.
        assert_exclusive_receipt(SubmissionStep::Upload {
            field: "summary".into(),
        });
        assert_exclusive_receipt(SubmissionStep::CreateDefect { ordinal: 1 });
        assert_exclusive_receipt(SubmissionStep::Conclusion);
    }

    fn assert_exclusive_receipt(step: SubmissionStep) {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        create_table(&tx, 0).unwrap();
        let key = b"task".as_slice();
        let operation_id = Uuid::new_v4();
        tx.execute(
            "INSERT INTO delivery_operations
                (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at,step_field,step_ordinal)
             VALUES (?1,X'01','task',?2,4,'explicit','intent',0,?3,?4)",
            params![key, operation_id.to_string(), step.field(), step.ordinal()],
        )
        .unwrap();
        tx.commit().unwrap();
        let mut settle =
            |result: &Submission| record_result(&mut db, key, &[1], "task", result, None);
        let result = Submission {
            operation_id,
            revision: 4,
            mode: SubmissionMode::Explicit,
            step,
            state: SubmissionState::Unknown,
        };
        for stale in [
            Submission {
                step: SubmissionStep::CreateDefect { ordinal: 0 },
                ..result.clone()
            },
            Submission {
                revision: 2,
                ..result.clone()
            },
            Submission {
                operation_id: Uuid::new_v4(),
                ..result.clone()
            },
            Submission {
                step: SubmissionStep::Upload {
                    field: "report".into(),
                },
                ..result.clone()
            },
        ] {
            assert!(matches!(settle(&stale), Err(StoreError::Conflict)));
        }
        settle(&result).unwrap();
        for state in [
            SubmissionState::Unknown,
            SubmissionState::Accepted,
            SubmissionState::Rejected,
        ] {
            let late = Submission {
                state,
                ..result.clone()
            };
            assert!(matches!(settle(&late), Err(StoreError::Conflict)));
        }
        assert_eq!(
            current(&db, key, &[1], "task", Some(result.revision)).unwrap(),
            Some(result)
        );
    }
}
