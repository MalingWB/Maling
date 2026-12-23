//! Local acknowledgement that a human handled one pending verify operation.
//! The durable operation and delivery stay untouched; only the pending listing
//! hides the exact acknowledged operation revision.

use chrono::Utc;
use rusqlite::{TransactionBehavior, params};
use uuid::Uuid;

use super::super::{DeliveryStore, DeliveryTask, MANUAL_CHECK_DETAIL_SQL, StoreError, store};
use super::{SubmissionAuthority, operation_scope};

pub const MAX_MANUAL_CHECK_NOTE_BYTES: usize = 4096;

impl DeliveryStore {
    /// Record a local manual-handling note for the current pending verify
    /// operation. `live` must be a short, read-only local lookup without
    /// network or delivery DB access; it is rechecked under the writer.
    pub fn record_manual_check(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        operation_id: Uuid,
        note: &str,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<(), StoreError> {
        task.validate()?;
        if note.trim().is_empty() || note.len() > MAX_MANUAL_CHECK_NOTE_BYTES {
            return Err(StoreError::InvalidRevision);
        }
        store::check_root(&self.root)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let scope = operation_scope(&task.owner)?;
        let (record, category) = self
            .load_detail(
                &task.owner,
                &task.remote_task_id,
                None,
                MANUAL_CHECK_DETAIL_SQL,
                |row, _| {
                    row.get::<_, Option<String>>("pending_category")
                        .map_err(|_| StoreError::Corrupt)
                },
            )?
            .ok_or(StoreError::NotFound)?;
        let Some(submission) = record.submission.as_ref() else {
            return Err(StoreError::NotFound);
        };
        if record.task != *task
            || record.revision != expected_revision
            || submission.operation_id != operation_id
            || submission.revision != expected_revision
            || category.as_deref() != Some("verify")
        {
            return Err(StoreError::Conflict);
        }
        let authorized = |authority: Option<SubmissionAuthority>| {
            authority.is_some_and(|authority| {
                authority.start_confirmed
                    && authority.task == *task
                    && authority.source == record.source
                    && authority.output_schema.as_deref() == record.output_schema.as_deref()
            })
        };
        if !authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        let binding = store::encode(task)?;
        let source = store::encode(&record.source)?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        // The read snapshot may have been replaced while waiting for the writer.
        // Keep the exact delivery binding and verify operation as CAS anchors.
        let delivery_matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries
             WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4 AND output_schema IS ?5)",
            params![
                key,
                expected_revision,
                binding,
                source,
                record.output_schema
            ],
            |row| row.get(0),
        )?;
        let operation_matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_operations
             WHERE task_key=?1 AND scope=?2 AND remote_task_id=?3
               AND operation_id=?4 AND revision=?5 AND category='verify')",
            params![
                key,
                scope,
                task.remote_task_id,
                operation_id.to_string(),
                expected_revision
            ],
            |row| row.get(0),
        )?;
        if !delivery_matches || !operation_matches {
            return Err(StoreError::Conflict);
        }
        tx.execute(
            "INSERT INTO delivery_manual_checks
                (task_key, operation_id, revision, note, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(task_key, operation_id) DO UPDATE SET
                revision=excluded.revision,
                note=excluded.note,
                recorded_at=excluded.recorded_at",
            params![
                key,
                operation_id.to_string(),
                expected_revision,
                note,
                Utc::now().timestamp_millis()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}
