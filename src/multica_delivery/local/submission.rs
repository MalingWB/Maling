//! One durable, non-replayable operation on the current published revision of T.
//! Only the caller that committed a step's intent may enter its injected transport.

use chrono::Utc;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, types::ValueRef,
};
use uuid::Uuid;

use super::{Delivery, DeliverySource, DeliveryTask, RemoteRetryOwner, StoreError, valid_key};

mod confirmation;
pub use confirmation::*;
mod pending;
pub use pending::*;
mod references;
pub use references::*;
mod steps;
mod uploads;
pub use uploads::*;

pub struct SubmissionCommand<'a> {
    pub task: &'a DeliveryTask,
    pub expected_revision: u64,
    pub mode: SubmissionMode,
}

/// Explicitly continue this confirmed upload, not whichever step is current later.
pub struct ResumeReadyCommand<'a> {
    pub task: &'a DeliveryTask,
    pub expected_revision: u64,
    pub operation_id: Uuid,
    pub expected_field: &'a str,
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
    Conclusion,
}

impl SubmissionStep {
    fn field(&self) -> Option<&str> {
        match self {
            Self::Upload { field } => Some(field),
            Self::Conclusion => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionState {
    /// May already have reached the transport. Never replay after interruption.
    Intent,
    /// This upload is confirmed. No intent exists for the next step yet.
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
            category TEXT GENERATED ALWAYS AS (CASE
                WHEN state = 'ready' AND length(ready_proof)={} THEN 'continue'
                WHEN state IN ('intent','unknown','ready') THEN 'verify'
                WHEN state IN ('not_sent','rejected') THEN 'revise'
            END) VIRTUAL,
            CHECK(state != 'ready' OR step_field IS NOT NULL),
            CHECK(state != 'accepted' OR step_field IS NULL)
        ) STRICT;
        CREATE INDEX delivery_operations_pending ON delivery_operations
            (scope, category, updated_at DESC, task_key DESC);",
        blake3::OUT_LEN,
    ))?;
    if version < 4 {
        uploads::create_table(tx)?;
    }
    Ok(())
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
    let step = match row.get_ref("step_field")? {
        ValueRef::Null if state != SubmissionState::Ready => SubmissionStep::Conclusion,
        raw @ ValueRef::Text(_) if state != SubmissionState::Accepted => {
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
        "SELECT scope,remote_task_id,operation_id,revision,mode,state,step_field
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

/// The deletion and replacement share PendingTurn's transaction. A failed CAS,
/// capacity check or admission restores both the old draft and its operation.
/// Confirmed remote attachments outlive even a replaceable operation.
pub(super) fn release_for_replacement(
    tx: &Transaction<'_>,
    key: &[u8],
    scope: &[u8],
    remote_task_id: &str,
    published_revision: Option<u64>,
) -> Result<(), StoreError> {
    if let Some(operation) = current(tx, key, scope, remote_task_id, published_revision)?
        && tx.execute(
            "DELETE FROM delivery_operations WHERE task_key=?1 AND revision=?2 AND operation_id=?3
             AND step_field IS ?4 AND state IN ('not_sent','rejected')",
            params![
                key,
                operation.revision,
                operation.operation_id.to_string(),
                operation.step.field()
            ],
        )? != 1
    {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

/// No new claim is consulted for a reply. Settle only the exact original intent;
/// if saving its attachment fails the transition to Ready must roll back too.
fn record_result(
    db: &mut Connection,
    key: &[u8],
    scope: &[u8],
    remote_task_id: &str,
    result: &Submission,
    confirmation: Option<(&uploads::PreparedUpload, Uuid, ReadyProof)>,
) -> Result<(), StoreError> {
    let field = result.step.field();
    let state = match (result.state, confirmation) {
        (SubmissionState::Ready, Some((file, _, _))) if field == Some(file.field()) => "ready",
        (SubmissionState::NotSent, None) => "not_sent",
        (SubmissionState::Accepted, None) if field.is_none() => "accepted",
        (SubmissionState::Rejected, None) => "rejected",
        (SubmissionState::Unknown, None) => "unknown",
        _ => return Err(StoreError::Conflict),
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "UPDATE delivery_operations SET state=?4, updated_at=?5, ready_proof=?10
         WHERE task_key=?1 AND revision=?2 AND operation_id=?3 AND state='intent'
         AND step_field IS ?6 AND scope=?7 AND remote_task_id=?8 AND mode=?9 AND ready_proof IS NULL",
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
            confirmation.map(|(_, _, proof)| proof),
        ],
    )? != 1
    {
        return Err(StoreError::Conflict);
    }
    if let Some((file, id, _)) = confirmation {
        file.confirm(&tx, key, result.revision, id)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_original_intent_can_settle_once_even_for_an_unknown_reply() {
        // A late report upload cannot settle another upload or the final conclusion.
        assert_exclusive_receipt(SubmissionStep::Upload {
            field: "summary".into(),
        });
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
                (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at,step_field)
             VALUES (?1,X'01','task',?2,4,'automatic','intent',0,?3)",
            params![key, operation_id.to_string(), step.field()],
        )
        .unwrap();
        tx.commit().unwrap();
        let mut settle =
            |result: &Submission| record_result(&mut db, key, &[1], "task", result, None);
        let result = Submission {
            operation_id,
            revision: 4,
            mode: SubmissionMode::Automatic,
            step,
            state: SubmissionState::Unknown,
        };
        for stale in [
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
