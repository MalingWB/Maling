//! A confirmed absence has no draft to occupy. Preview is read-only; the first
//! successful save takes and releases the edit in one local publication.

use std::{fmt, path::PathBuf};

use rusqlite::{TransactionBehavior, params};

use super::super::super::SUPPLEMENT_REVIEW_SQL;
use super::super::{DeliveryVersion, references};
use super::{
    Delivery, DeliveryRecord, DeliverySource, DeliveryStore, DeliveryTask, EditCommand, FieldValue,
    RevisionBasis, StoreError, SubmissionAuthority, changes, checked_schema, edit::Transition,
    store,
};
use crate::multica_delivery::{BlockCategory, MAX_DELIVERY_BYTES, MAX_NEW_DEFECTS};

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
        let taken = Transition::Take.next(ticket.version.edit_generation)?;
        let edit_generation = Transition::Exit.next(taken)?;
        let task = &ticket.task;
        check_input(task, &delivery)?;
        let schema =
            checked_schema(ticket.output_schema.as_deref()).map_err(|_| StoreError::Corrupt)?;
        let body = changes::encode(delivery, &schema)?;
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

// Unlike an edit, the entire input is caller-supplied. Bound the raw payload
// before building the wire field map; the slice writer enforces the exact JSON
// limit including escaping, and M0 and the claimed schema decide validity.
fn check_input(task: &DeliveryTask, delivery: &Delivery) -> Result<(), StoreError> {
    let mut remaining = MAX_DELIVERY_BYTES;
    let mut charge = |size| -> Result<(), StoreError> {
        remaining = remaining
            .checked_sub(size)
            .ok_or(StoreError::InvalidRevision)?;
        Ok(())
    };
    let note = match delivery {
        Delivery::Pass { note, .. } => note,
        Delivery::Fail {
            note,
            reason,
            defects,
            bug_ids,
            ..
        } => {
            if defects.len() > MAX_NEW_DEFECTS {
                return Err(StoreError::InvalidRevision);
            }
            charge(reason.len())?;
            charge(bug_ids.len().saturating_mul(uuid::fmt::Simple::LENGTH))?;
            for defect in defects {
                charge(defect.title.len())?;
            }
            note
        }
        Delivery::Blocked { category, reason } => {
            if let BlockCategory::Issue(id) = category
                && references::blocks_self(task, *id)
            {
                return Err(StoreError::InvalidRevision);
            }
            return charge(reason.len());
        }
    };
    if let Some(note) = note {
        charge(note.len())?;
    }
    if let Some(fields) = delivery.fields() {
        for (key, value) in fields {
            charge(key.len())?;
            charge(match value {
                FieldValue::Number(_) => 1,
                FieldValue::Text(text) => text.len().max(1),
                FieldValue::File(_) | FieldValue::Material(_) => {
                    return Err(StoreError::InvalidRevision);
                }
            })?;
        }
    }
    Ok(())
}
