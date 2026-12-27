//! The only save path: new revision, frozen attachments kept, confirmation dropped, row reset.

use rusqlite::{TransactionBehavior, params};

use super::super::{DeliveryStore, DeliveryTask, StoreError, checked_schema, settlement, store};
use super::{DraftInput, SubmissionAuthority, changes};

impl DeliveryStore {
    /// Publish the draft without sending; a confirmed missing result is completed here too.
    /// Nothing is written to disk: a task has a single draft, so the frozen attachments
    /// already belong to the new revision. `live` is checked under the writer.
    pub fn save(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        input: DraftInput,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        let record = self.current(task, expected_revision)?;
        if record.submission.state.is_locked() {
            return Err(StoreError::Conflict);
        }
        if !settlement::resubmittable(
            record.submission.state,
            record.submission.detail.as_ref(),
            &record.created,
        ) {
            return Err(StoreError::NotResubmittable);
        }
        let schema = checked_schema(record.output_schema.as_deref())?;
        let rules = input.node_rules;
        let result = changes::encode(
            task,
            changes::merge(&record, input, &schema)?,
            &schema,
            &rules,
            &record.files,
        )?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let revision = store::next_revision(expected_revision)?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        SubmissionAuthority::authorize(&record, live())?;
        // A row that wrote remotely, lost an answer or was closed is never edited into a new draft.
        settlement::check_slot(&tx, &key)?;
        // Both writes are one decision: a draft that started sending meanwhile is left alone.
        if tx.execute(
            "UPDATE deliveries SET revision=?3,result=?4,missing_result=0,confirmed_revision=NULL
             WHERE task_key=?1 AND revision=?2",
            params![key, expected_revision, revision, result],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        if tx.execute(
            "UPDATE submissions SET state='none',step=NULL,detail=NULL,
                    manually_checked_at=NULL,note=NULL,updated_at=?2
             WHERE task_key=?1 AND state NOT IN ('sending','accepted')",
            params![key, chrono::Utc::now().timestamp_millis()],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        tx.commit()?;
        Ok(revision)
    }
}
