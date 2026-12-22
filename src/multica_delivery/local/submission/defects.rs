//! One creation per position in the reviewed, immutable proposal list. Only
//! confirmed IDs are durable; an ambiguous reply never becomes a retry signal.

use rusqlite::{Connection, Transaction, params};
use uuid::Uuid;

use super::super::{DeliveryRecord, DeliveryTask, StoreError, store};
use super::{Submission, SubmissionState};
use crate::multica_delivery::{Delivery, MAX_NEW_DEFECTS, NewDefect};

pub struct CreateDefectRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub ordinal: usize,
    pub defect: &'a NewDefect,
}

pub enum CreateDefectReply {
    Confirmed(DefectConfirmation),
    Rejected,
    Unknown,
}

pub struct DefectConfirmation {
    pub task: DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub ordinal: usize,
    pub defect_id: Uuid,
}

pub(super) fn create_table(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(&format!(
        "CREATE TABLE delivery_defects (
            task_key BLOB NOT NULL,
            origin_revision INTEGER NOT NULL CHECK(origin_revision > 0),
            ordinal INTEGER NOT NULL CHECK(ordinal >= 0 AND ordinal < {MAX_NEW_DEFECTS}),
            defect_id TEXT NOT NULL,
            PRIMARY KEY(task_key,origin_revision,ordinal),
            UNIQUE(task_key,defect_id)
        ) STRICT, WITHOUT ROWID;"
    ))
}

pub(super) fn proposals(record: &DeliveryRecord) -> &[NewDefect] {
    match &record.draft {
        Some(Delivery::Fail { defects, .. }) => defects,
        _ => &[],
    }
}

pub(super) fn existing(record: &DeliveryRecord) -> &[Uuid] {
    match &record.draft {
        Some(Delivery::Fail { bug_ids, .. }) => bug_ids,
        _ => &[],
    }
}

/// Compute the immutable part once, outside the writer. The draft, not the
/// presence of a receipt or a particular step, selects the proof format.
pub(super) fn binding(
    record: &DeliveryRecord,
    generation: u64,
) -> Result<Option<blake3::Hash>, StoreError> {
    let proposals = proposals(record);
    if proposals.is_empty() {
        return Ok(None);
    }
    let ids: Vec<_> = existing(record).iter().map(Uuid::as_bytes).collect();
    let schema = record.output_schema.as_deref().map(blake3::hash);
    Ok(Some(blake3::hash(&store::encode(&(
        &record.task,
        &record.source,
        schema.as_ref().map(blake3::Hash::as_bytes),
        generation,
        proposals,
        ids,
    ))?)))
}

pub(super) fn create(
    record: &DeliveryRecord,
    operation: &Submission,
    created: &[Uuid],
    send: impl FnOnce(CreateDefectRequest<'_>) -> CreateDefectReply,
) -> Result<Uuid, SubmissionState> {
    let ordinal = created.len();
    if operation.state != SubmissionState::Intent || operation.step.ordinal() != Some(ordinal) {
        return Err(SubmissionState::Unknown);
    }
    let defect = proposals(record)
        .get(ordinal)
        .ok_or(SubmissionState::Unknown)?;
    let reply = send(CreateDefectRequest {
        task: &record.task,
        revision: record.revision,
        operation_id: operation.operation_id,
        ordinal,
        defect,
    });
    match reply {
        CreateDefectReply::Rejected => Err(SubmissionState::Rejected),
        CreateDefectReply::Confirmed(receipt)
            if receipt.task == record.task
                && receipt.revision == record.revision
                && receipt.operation_id == operation.operation_id
                && receipt.ordinal == ordinal
                && !receipt.defect_id.is_nil()
                && !existing(record).contains(&receipt.defect_id)
                && !created.contains(&receipt.defect_id) =>
        {
            Ok(receipt.defect_id)
        }
        CreateDefectReply::Confirmed(_) | CreateDefectReply::Unknown => {
            Err(SubmissionState::Unknown)
        }
    }
}

pub(super) fn confirm(
    tx: &Transaction<'_>,
    key: &[u8],
    revision: u64,
    ordinal: usize,
    id: Uuid,
) -> Result<(), StoreError> {
    if id.is_nil()
        || tx.execute(
            "INSERT INTO delivery_defects(task_key,origin_revision,ordinal,defect_id)
         VALUES (?1,?2,?3,?4)",
            params![key, revision, ordinal, id.to_string()],
        )? != 1
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

pub(super) fn has_created(db: &Connection, key: &[u8]) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_defects WHERE task_key=?1)",
        [key],
        |row| row.get(0),
    )
}

/// The primary-key range for one immutable revision has at most MAX_NEW_DEFECTS
/// entries. An absent ordinal must never shift a later receipt into its place.
pub(super) fn receipts(
    db: &Connection,
    key: &[u8],
    revision: u64,
) -> Result<Vec<Uuid>, StoreError> {
    let mut stmt = db.prepare(
        "SELECT ordinal, defect_id FROM delivery_defects
         WHERE task_key=?1 AND origin_revision=?2 ORDER BY ordinal",
    )?;
    let mut rows = stmt.query(params![key, revision])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        ids.push(read_receipt(row, ids.len())?);
    }
    Ok(ids)
}

fn read_receipt(row: &rusqlite::Row<'_>, expected: usize) -> Result<Uuid, StoreError> {
    let ordinal = row.get::<_, usize>(0).map_err(|_| StoreError::Corrupt)?;
    let raw = row.get_ref(1)?.as_str().map_err(|_| StoreError::Corrupt)?;
    let id = Uuid::try_parse(raw).map_err(|_| StoreError::Corrupt)?;
    if ordinal != expected || ordinal >= MAX_NEW_DEFECTS || id.is_nil() || id.to_string() != raw {
        return Err(StoreError::Corrupt);
    }
    Ok(id)
}

#[derive(PartialEq, Eq)]
pub(super) struct Ledger {
    pub(super) history: Vec<(u64, usize, [u8; 16])>,
    pub(super) current: Vec<Uuid>,
}

impl Ledger {
    /// The suffix of the next draft's references, in creation order across versions.
    pub(super) fn locked_bug_ids(&self) -> Vec<Uuid> {
        self.history
            .iter()
            .map(|(_, _, id)| Uuid::from_bytes(*id))
            .chain(self.current.iter().copied())
            .collect()
    }
}

/// Read the task's cumulative creations in primary-key order, including one
/// extra row to detect excess evidence regardless of proposal edits.
pub(super) fn ledger(db: &Connection, key: &[u8], revision: u64) -> Result<Ledger, StoreError> {
    // A fixed LIMIT avoids SQLite STAT4 repreparing this query at the first step.
    let limit = MAX_NEW_DEFECTS + 1;
    let mut stmt = db.prepare(&format!(
        "SELECT ordinal, defect_id, origin_revision FROM delivery_defects
         WHERE task_key=?1 ORDER BY origin_revision, ordinal LIMIT {limit}"
    ))?;
    let mut rows = stmt.query([key])?;
    let mut history = Vec::new();
    let mut current = Vec::new();
    let mut previous = 0;
    let mut ordinal = 0;
    while let Some(row) = rows.next()? {
        let origin = row.get::<_, u64>(2).map_err(|_| StoreError::Corrupt)?;
        if !(1..=revision).contains(&origin) || history.len() + current.len() >= MAX_NEW_DEFECTS {
            return Err(StoreError::Corrupt);
        }
        if previous != origin {
            previous = origin;
            ordinal = 0;
        }
        let id = read_receipt(row, ordinal)?;
        if origin == revision {
            current.push(id);
        } else {
            history.push((origin, ordinal, *id.as_bytes()));
        }
        ordinal += 1;
    }
    Ok(Ledger { history, current })
}

pub(super) fn resolve(draft: &mut Delivery, created: &[Uuid]) -> Result<(), StoreError> {
    match draft {
        Delivery::Fail {
            defects, bug_ids, ..
        } if defects.len() == created.len() => {
            bug_ids.extend_from_slice(created);
            defects.clear();
        }
        Delivery::Pass { .. } | Delivery::Blocked { .. } if created.is_empty() => (),
        _ => return Err(StoreError::Corrupt),
    }
    Ok(())
}
