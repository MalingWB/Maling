//! One durable, non-replayable operation on the current published revision of T.
//! Only the caller that committed the intent may enter the injected transport.

use chrono::Utc;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, types::ValueRef,
};
use uuid::Uuid;

use super::{
    Delivery, DeliverySource, DeliveryStore, DeliveryTask, RemoteRetryOwner, StoreError, store,
};

mod pending;
pub use pending::*;
mod references;
pub use references::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionMode {
    Automatic,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionState {
    /// May already have reached the transport. Never replay after interruption.
    Intent,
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

pub struct SubmissionRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub delivery: &'a Delivery,
}

pub(super) fn create_table(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE delivery_operations (
            task_key BLOB PRIMARY KEY NOT NULL,
            scope BLOB NOT NULL,
            remote_task_id TEXT NOT NULL,
            operation_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision > 0),
            mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
            state TEXT NOT NULL CHECK(state IN ('intent','not_sent','accepted','rejected','unknown')),
            updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
            category TEXT GENERATED ALWAYS AS (CASE
                WHEN state IN ('intent','unknown') THEN 'verify'
                WHEN state IN ('not_sent','rejected') THEN 'revise'
            END) VIRTUAL
        ) STRICT;
        CREATE INDEX delivery_operations_pending ON delivery_operations
            (scope, category, updated_at DESC, task_key DESC);",
    )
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
        "not_sent" => SubmissionState::NotSent,
        "accepted" => SubmissionState::Accepted,
        "rejected" => SubmissionState::Rejected,
        "unknown" => SubmissionState::Unknown,
        _ => return invalid(row, "state"),
    };
    Ok(Submission {
        operation_id,
        revision,
        mode,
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
        "SELECT scope,remote_task_id,operation_id,revision,mode,state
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
             AND state IN ('not_sent','rejected')",
            params![key, operation.revision, operation.operation_id.to_string()],
        )? != 1
    {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

impl DeliveryStore {
    /// Backend only. `live` must be a short, independent local lookup, without
    /// network or delivery DB access. It runs again after acquiring the writer,
    /// then immediately before the single simulated send, outside all store locks.
    /// `verify` is a read-only batch lookup outside the transaction. Competing
    /// callers may both verify, but only one can commit an intent and send.
    pub fn submit(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        mode: SubmissionMode,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
        verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        task.validate()?;
        store::check_root(&self.root)?;
        let owner = &task.owner;
        let record = self
            .load(owner, &task.remote_task_id)?
            .ok_or(StoreError::NotFound)?;
        if record.task != *task {
            return Err(StoreError::InvalidClaim);
        }
        if record.revision != expected_revision {
            return Err(StoreError::Conflict);
        }
        if !record.source.validate(owner) {
            return Err(StoreError::InvalidSource);
        }
        let authorized = |authority: Option<SubmissionAuthority>| {
            authority.is_some_and(|a| {
                a.start_confirmed
                    && a.task == record.task
                    && a.source == record.source
                    && a.output_schema == record.output_schema
            })
        };
        if !authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        let (draft, required) = references::checked_draft(&record)?;
        let verification = references::verify_batch(&record, required, verify);

        // A published revision is immutable. Only recheck its binding and publication
        // marker under the writer; never read or parse the body a second time.
        let key = store::key(owner, &task.remote_task_id)?;
        let scope = operation_scope(owner)?;
        let binding = store::encode(task)?;
        let source = store::encode(&record.source)?;
        let operation_id = Uuid::new_v4();
        {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let published: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND revision=?2
                 AND task=?3 AND source=?4 AND output_schema IS ?5 AND result IS NOT NULL)",
                params![
                    key,
                    expected_revision,
                    binding,
                    source,
                    record.output_schema
                ],
                |row| row.get(0),
            )?;
            if !published {
                return Err(StoreError::Conflict);
            }
            if !authorized(live()) {
                return Err(StoreError::InvalidClaim);
            }
            let existing = current(
                &tx,
                &key,
                &scope,
                &task.remote_task_id,
                Some(expected_revision),
            )?;
            // An observer skipped verification. Its operation can settle while
            // waiting, but cannot disappear or be replaced on the same revision.
            if let Some(observed) = &record.submission
                && existing
                    .as_ref()
                    .is_none_or(|op| op.operation_id != observed.operation_id)
            {
                return Err(StoreError::Corrupt);
            }
            if let Some(existing) = existing {
                return Ok(existing);
            }
            // Evidence gates a new intent, not observation of a concurrent winner.
            verification?;
            let initiation = match mode {
                SubmissionMode::Automatic => "automatic",
                SubmissionMode::Explicit => "explicit",
            };
            if tx.execute(
                "INSERT INTO delivery_operations
                    (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,'intent',?7)",
                params![
                    key,
                    scope,
                    task.remote_task_id,
                    operation_id.to_string(),
                    expected_revision,
                    initiation,
                    Utc::now().timestamp_millis()
                ],
            )? != 1
            {
                return Err(StoreError::Conflict);
            }
            tx.commit()?;
        }
        let state = if authorized(live()) {
            match send(SubmissionRequest {
                task: &record.task,
                revision: expected_revision,
                operation_id,
                delivery: draft,
            }) {
                SubmissionReply::Accepted => SubmissionState::Accepted,
                SubmissionReply::Rejected => SubmissionState::Rejected,
                SubmissionReply::Unknown => SubmissionState::Unknown,
            }
        } else {
            SubmissionState::NotSent
        };
        // Revocation after entering the transport cannot redirect or discard a
        // receipt. A failed commit leaves the original intent for verification.
        let result = Submission {
            operation_id,
            revision: expected_revision,
            mode,
            state,
        };
        let mut db = self.connection()?;
        record_result(&mut db, &key, &result)?;
        Ok(result)
    }
}

fn record_result(db: &mut Connection, key: &[u8], result: &Submission) -> Result<(), StoreError> {
    let state = match result.state {
        SubmissionState::Intent => return Err(StoreError::Conflict),
        SubmissionState::NotSent => "not_sent",
        SubmissionState::Accepted => "accepted",
        SubmissionState::Rejected => "rejected",
        SubmissionState::Unknown => "unknown",
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "UPDATE delivery_operations SET state=?4, updated_at=?5
         WHERE task_key=?1 AND revision=?2 AND operation_id=?3 AND state='intent'",
        params![
            key,
            result.revision,
            result.operation_id.to_string(),
            state,
            Utc::now().timestamp_millis()
        ],
    )? != 1
    {
        return Err(StoreError::Conflict);
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_original_intent_can_settle_once_even_for_an_unknown_reply() {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        create_table(&tx).unwrap();
        let key = b"task".as_slice();
        let operation_id = Uuid::new_v4();
        tx.execute(
            "INSERT INTO delivery_operations
                (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at)
             VALUES (?1,X'01','task',?2,4,'automatic','intent',0)",
            params![key, operation_id.to_string()],
        )
        .unwrap();
        tx.commit().unwrap();
        let result = Submission {
            operation_id,
            revision: 4,
            mode: SubmissionMode::Automatic,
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
        ] {
            assert!(matches!(
                record_result(&mut db, key, &stale),
                Err(StoreError::Conflict)
            ));
        }
        record_result(&mut db, key, &result).unwrap();
        for state in [
            SubmissionState::Unknown,
            SubmissionState::Accepted,
            SubmissionState::Rejected,
        ] {
            let late = Submission {
                state,
                ..result.clone()
            };
            assert!(matches!(
                record_result(&mut db, key, &late),
                Err(StoreError::Conflict)
            ));
        }
        assert_eq!(
            current(&db, key, &[1], "task", Some(result.revision)).unwrap(),
            Some(result)
        );
    }
}
