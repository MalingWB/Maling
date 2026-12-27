//! Confirmation binds to the draft revision only; a confirmed batch is created by submission.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::super::{DeliveryRecord, DeliveryStore, DeliveryTask, StoreError, settlement, store};
use super::{SubmissionAuthority, defects};

impl DeliveryStore {
    /// Confirm this revision's proposed defects as one batch; `live` holds the writer briefly.
    pub fn confirm_defects(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<(), StoreError> {
        let record = self.current(task, expected_revision)?;
        if defects::proposals(&record).is_empty() {
            return Err(StoreError::Conflict);
        }
        self.set_confirmation(&record, true, live)
    }

    /// Withdraw the confirmation. A submission of this revision then needs a new one.
    pub fn revoke_defect_confirmation(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<(), StoreError> {
        let record = self.current(task, expected_revision)?;
        self.set_confirmation(&record, false, live)
    }

    fn set_confirmation(
        &self,
        record: &DeliveryRecord,
        confirmed: bool,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<(), StoreError> {
        let key = store::key(&record.task.owner, &record.task.remote_task_id)?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        SubmissionAuthority::authorize(record, live())?;
        // Confirming or withdrawing is for a row that can still be submitted.
        settlement::check_slot(&tx, &key)?;
        // The revision moved on between the read and this transaction.
        let Some(current) = tx
            .query_row(
                "SELECT confirmed_revision FROM deliveries WHERE task_key=?1 AND revision=?2",
                params![key, record.revision],
                |row| row.get::<_, Option<u64>>(0),
            )
            .optional()?
        else {
            return Err(StoreError::Conflict);
        };
        // Confirming what is already confirmed, or revoking what is not, changes nothing.
        if confirmed != current.is_none() {
            return Err(StoreError::Conflict);
        }
        let confirmed_revision = confirmed.then_some(record.revision);
        if tx.execute(
            "UPDATE deliveries SET confirmed_revision=?3
             WHERE task_key=?1 AND revision=?2 AND confirmed_revision IS ?4
               AND (SELECT state FROM submissions WHERE task_key=?1) NOT IN ('sending','accepted')",
            params![key, record.revision, confirmed_revision, current],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        tx.commit()?;
        Ok(())
    }
}
