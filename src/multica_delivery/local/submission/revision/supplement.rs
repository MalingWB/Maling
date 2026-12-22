//! A confirmed absence has no draft to occupy. Preview is read-only; the first
//! successful save takes and releases the edit in one local publication.

use std::{fmt, path::PathBuf};

use rusqlite::{TransactionBehavior, params};

use super::super::super::SUPPLEMENT_REVIEW_SQL;
use super::super::DeliveryVersion;
use super::{
    Delivery, DeliveryRecord, DeliverySource, DeliveryStore, DeliveryTask, EditCommand,
    RevisionBasis, StoreError, SubmissionAuthority, changes, checked_schema, edit::Transition,
    store,
};

pub struct SupplementReview {
    pub record: DeliveryRecord,
    pub ticket: SupplementTicket,
}

impl fmt::Debug for SupplementReview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SupplementReview")
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

/// Binds the original turn, not a retained authorization or a mutable form.
#[derive(Clone)]
pub struct SupplementTicket {
    root: PathBuf,
    task: DeliveryTask,
    source: DeliverySource,
    output_schema: Option<Vec<u8>>,
    version: DeliveryVersion,
}

impl fmt::Debug for SupplementTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SupplementTicket")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl SupplementTicket {
    fn authorize(&self, live: Option<SubmissionAuthority>) -> Result<(), StoreError> {
        if live.is_some_and(|a| a.matches(&self.task, &self.source, self.output_schema.as_deref()))
        {
            Ok(())
        } else {
            Err(StoreError::InvalidClaim)
        }
    }
}

impl DeliveryStore {
    /// Neither creates a blank draft nor prevents a new business turn.
    pub fn review_supplement(
        &self,
        cmd: EditCommand<'_>,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<SupplementReview, StoreError> {
        let (claim, record, has_created) = self.load_review(
            cmd.task,
            cmd.expected_revision,
            &mut live,
            SUPPLEMENT_REVIEW_SQL,
            |row, _| Ok(row.get::<_, bool>("has_created")?),
        )?;
        if !record.has_missing_result() || record.edit_generation != cmd.expected_edit_generation {
            return Err(StoreError::Conflict);
        }
        // Only a receipt observed in the very same snapshot as the confirmed
        // absence is contradictory. A later revision may legitimately create one.
        if has_created {
            return Err(StoreError::Corrupt);
        }
        checked_schema(record.output_schema.as_deref()).map_err(|_| StoreError::Corrupt)?;
        let ticket = SupplementTicket {
            root: self.root.clone(),
            task: claim.task,
            source: claim.source,
            output_schema: claim.output_schema,
            version: record.version(),
        };
        ticket.authorize(live())?;
        Ok(SupplementReview { record, ticket })
    }

    /// Publish only. The final `live` lookup holds the writer and must be local,
    /// independent of this store. Remote references remain unverified until submit.
    pub fn save_supplement(
        &self,
        ticket: &SupplementTicket,
        delivery: Delivery,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<DeliveryVersion, StoreError> {
        if self.root != ticket.root {
            return Err(StoreError::InvalidSource);
        }
        ticket.authorize(live())?;
        let revision = store::next_revision(ticket.version.revision)?;
        let edit_generation = Transition::take_and_exit(ticket.version.edit_generation)?;
        let task = &ticket.task;
        let schema =
            checked_schema(ticket.output_schema.as_deref()).map_err(|_| StoreError::Corrupt)?;
        check_input(&delivery)?;
        let body = changes::encode(task, delivery, &schema)?;
        let manifest = b"[]".as_slice();
        let proof = RevisionBasis::supplement_proof(task, revision, &body, manifest)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let raw_task = store::encode(task)?;
        let source = store::encode(&ticket.source)?;

        store::check_root(&self.root)?;
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ticket.authorize(live())?;
        if tx.execute(
            concat!(
                "UPDATE deliveries SET revision=?6, result=?7, attachments=?8, manual_only=1,
                        revision_proof=?9, edit_generation=?10, missing_result=0
                 WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4 AND output_schema IS ?5
                   AND missing_result=1 AND ",
                clean_turn_sql!(),
                " AND NOT EXISTS (SELECT 1 FROM delivery_operations WHERE task_key=?1)
                  AND NOT EXISTS (SELECT 1 FROM delivery_defects WHERE task_key=?1)"
            ),
            params![
                key,
                ticket.version.revision,
                raw_task,
                source,
                ticket.output_schema,
                revision,
                body,
                manifest,
                proof,
                edit_generation
            ],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        tx.commit()?;
        Ok(DeliveryVersion {
            revision,
            edit_generation,
        })
    }
}

fn check_input(delivery: &Delivery) -> Result<(), StoreError> {
    let fields = delivery
        .fields()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key, Some(value)));
    match delivery {
        Delivery::Pass { note, .. } => {
            changes::check_input(fields, note.as_deref(), None, &[], std::iter::empty())
        }
        Delivery::Fail {
            note,
            reason,
            defects,
            bug_ids,
            ..
        } => changes::check_input(
            fields,
            note.as_deref(),
            Some(reason),
            bug_ids,
            defects.iter(),
        ),
        Delivery::Blocked { reason, .. } => {
            changes::check_input(fields, None, Some(reason), &[], std::iter::empty())
        }
    }
}
