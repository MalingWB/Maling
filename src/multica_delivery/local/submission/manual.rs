//! A local acknowledgement that hides one pending item; draft, stop and remote stay unchanged.

use rusqlite::params;

use super::super::{DeliveryStore, DeliveryTask, StoreError, store};

pub const MAX_MANUAL_CHECK_NOTE_BYTES: usize = 4096;

impl DeliveryStore {
    /// No claim is required after a restart; the revision must be the one the user saw.
    pub fn record_manual_check(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        note: &str,
    ) -> Result<(), StoreError> {
        task.validate()?;
        if note.trim().is_empty() || note.len() > MAX_MANUAL_CHECK_NOTE_BYTES {
            return Err(StoreError::InvalidRevision);
        }
        store::check_root(&self.root)?;
        let now = chrono::Utc::now().timestamp_millis();
        let key = store::key(&task.owner, &task.remote_task_id)?;
        if self.connection()?.execute(
            "UPDATE submissions SET manually_checked_at=?4, note=?5, updated_at=?4
             WHERE task_key=?1 AND remote_task_id=?2 AND state IN ('failed','unknown')
               AND (SELECT revision FROM deliveries WHERE task_key=?1)=?3",
            params![key, task.remote_task_id, expected_revision, now, note],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }
}
