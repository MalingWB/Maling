//! Local approval of one immutable published draft. Neither the preview nor
//! its ticket grants authority to submit, upload or create anything remotely.

use std::collections::BTreeSet;
use std::{fmt, path::PathBuf};

use rusqlite::{Row, TransactionBehavior, params, types::ValueRef};

use super::super::{
    DEFECT_REVIEW_SQL, DeliveryRecord, DeliverySource, DeliveryStore, DeliveryTask,
    DeliveryVersion, StoreError, store,
};
use super::{
    ResourceRef, SubmissionAuthority, SubmissionMode, SubmissionStep, defects, references,
    uploads::Manifest,
};

#[derive(Debug)]
pub struct DraftReview {
    pub record: DeliveryRecord,
    pub attachments: Vec<ReviewAttachment>,
}

#[derive(Debug)]
pub struct DefectReview {
    pub record: DeliveryRecord,
    pub attachments: Vec<ReviewAttachment>,
    /// Typed references in the draft, not evidence of their remote ownership.
    pub references: BTreeSet<ResourceRef>,
    pub ticket: DefectReviewTicket,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewAttachment {
    pub field: String,
    pub name: String,
    pub bytes: u64,
}

/// Issued only by a successful preview or transition. The caller cannot edit
/// the reviewed identity by mutating the independently returned display record.
#[derive(Clone, PartialEq, Eq)]
pub struct DefectReviewTicket {
    // A published revision is immutable only within its canonical delivery root.
    root: PathBuf,
    task: DeliveryTask,
    source: DeliverySource,
    output_schema: Option<Vec<u8>>,
    revision: u64,
    edit_generation: u64,
    generation: u64,
    confirmed: bool,
}

impl fmt::Debug for DefectReviewTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DefectReviewTicket")
            .field("revision", &self.revision)
            .field("generation", &self.generation)
            .field("confirmed", &self.confirmed)
            .finish_non_exhaustive()
    }
}

impl DefectReviewTicket {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn version(&self) -> DeliveryVersion {
        DeliveryVersion {
            revision: self.revision,
            edit_generation: self.edit_generation,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_confirmed(&self) -> bool {
        self.confirmed
    }

    pub(super) fn approves(
        &self,
        store: &DeliveryStore,
        record: &DeliveryRecord,
        generation: u64,
    ) -> bool {
        self.confirmed
            && self.root == store.root
            && self.task == record.task
            && self.source == record.source
            && self.output_schema == record.output_schema
            && self.revision == record.revision
            && self.edit_generation == record.edit_generation
            && self.generation == generation
    }

    fn authorize(&self, live: Option<SubmissionAuthority>) -> Result<(), StoreError> {
        if live.is_some_and(|a| a.matches(&self.task, &self.source, self.output_schema.as_deref()))
        {
            Ok(())
        } else {
            Err(StoreError::InvalidClaim)
        }
    }
}

// Confirmation starts revoked and alternates on each successful CAS. Both the
// review and submission admission must reject impossible or untyped pairs.
pub(super) fn read_state(row: &Row<'_>) -> Result<(u64, bool), StoreError> {
    let generation = row
        .get::<_, u64>("confirmation_generation")
        .map_err(|_| StoreError::Corrupt)?;
    let confirmed = row
        .get::<_, u64>("defects_confirmed")
        .map_err(|_| StoreError::Corrupt)?;
    if generation % 2 != confirmed {
        return Err(StoreError::Corrupt);
    }
    Ok((generation, confirmed == 1))
}

pub(super) fn next_generation(current: u64) -> Result<u64, StoreError> {
    if current >= i64::MAX as u64 {
        return Err(StoreError::Conflict);
    }
    Ok(current + 1)
}

pub(super) fn validate_submission(
    record: &DeliveryRecord,
    generation: u64,
    confirmed: bool,
) -> Result<(), StoreError> {
    let count = defects::proposals(record).len();
    if (count == 0 && generation != 0)
        || record.submission.as_ref().is_some_and(|op| {
            (count > 0 && !confirmed)
                || ((count > 0 || record.manual_only) && op.mode != SubmissionMode::Explicit)
                || (record.manual_only
                    && record.edit_generation == 0
                    && matches!(op.step, SubmissionStep::Upload { .. }))
                || op.step.ordinal().is_some_and(|ordinal| ordinal >= count)
        })
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn read_preview(
    row: &Row<'_>,
    published: bool,
) -> Result<(u64, bool, Option<Manifest>), StoreError> {
    let (generation, confirmed) = read_state(row)?;
    let manifest = if published {
        Manifest::read(row)?
    } else {
        None
    };
    Ok((generation, confirmed, manifest))
}

fn review_attachments(
    record: &DeliveryRecord,
    local: bool,
    manifest: Option<Manifest>,
) -> Result<Vec<ReviewAttachment>, StoreError> {
    match (local, manifest) {
        (false, None) => Ok(Vec::new()),
        (true, Some(manifest)) => Ok(manifest
            .entries(record)?
            .into_iter()
            .map(|entry| ReviewAttachment {
                field: entry.field,
                name: entry.name,
                bytes: entry.bytes,
            })
            .collect()),
        _ => Err(StoreError::Corrupt),
    }
}

impl DeliveryStore {
    // All reviews bind the same raw task, source, schema and revision before
    // accessing the extra metadata specific to each review.
    pub(super) fn load_review<T>(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
        sql: &str,
        extra: impl FnOnce(&Row<'_>, bool) -> Result<T, StoreError>,
    ) -> Result<(SubmissionAuthority, DeliveryRecord, T), StoreError> {
        task.validate()?;
        store::check_root(&self.root)?;
        let claim = live()
            .filter(|a| a.start_confirmed && a.task == *task && a.source.validate(&task.owner))
            .ok_or(StoreError::InvalidClaim)?;
        let binding = store::encode(task)?;
        let source = store::encode(&claim.source)?;
        let (record, metadata) = self
            .load_detail(
                &task.owner,
                &task.remote_task_id,
                None,
                sql,
                |row, published| {
                    // Compare the full identity before copying any draft or manifest bytes.
                    if row.get_ref("task")? != ValueRef::Blob(&binding) {
                        return Err(StoreError::InvalidClaim);
                    }
                    if row.get::<_, u64>("delivery_revision")? != expected_revision {
                        return Err(StoreError::Conflict);
                    }
                    if row.get_ref("source")? != ValueRef::Blob(&source)
                        || row
                            .get_ref("output_schema")?
                            .as_blob_or_null()
                            .map_err(|_| StoreError::Corrupt)?
                            != claim.output_schema.as_deref()
                    {
                        return Err(StoreError::InvalidClaim);
                    }
                    if expected_revision == 0 {
                        return Err(StoreError::Corrupt);
                    }
                    extra(row, published)
                },
            )?
            .ok_or(StoreError::NotFound)?;
        Ok((claim, record, metadata))
    }

    /// Inspect the published draft and frozen attachment metadata, even during
    /// an edit. This neither acquires an edit nor changes submission eligibility.
    pub fn review_draft(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<DraftReview, StoreError> {
        let (_, record, (generation, confirmed, manifest)) = self.load_review(
            task,
            expected_revision,
            &mut live,
            DEFECT_REVIEW_SQL,
            read_preview,
        )?;
        validate_submission(&record, generation, confirmed)?;
        let (local, _) = references::checked_draft(&record, references::DraftUse::Observe)?;
        let attachments = review_attachments(&record, local, manifest)?;
        if !live().is_some_and(|a| {
            a.matches(
                &record.task,
                &record.source,
                record.output_schema.as_deref(),
            )
        }) {
            return Err(StoreError::InvalidClaim);
        }
        Ok(DraftReview {
            record,
            attachments,
        })
    }

    /// One read snapshot. Inspect the frozen manifest, never the files or the
    /// mutable producer output. Both live checks run outside the connection.
    pub fn review_defects(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<DefectReview, StoreError> {
        let (claim, record, (generation, confirmed, manifest)) = self.load_review(
            task,
            expected_revision,
            &mut live,
            DEFECT_REVIEW_SQL,
            read_preview,
        )?;
        if record.is_editing() {
            return Err(StoreError::Conflict);
        }
        let (local, references) =
            references::checked_draft(&record, references::DraftUse::ReviewDefects)?;
        let attachments = review_attachments(&record, local, manifest)?;
        let ticket = DefectReviewTicket {
            root: self.root.clone(),
            task: claim.task,
            source: claim.source,
            output_schema: claim.output_schema,
            revision: record.revision,
            edit_generation: record.edit_generation,
            generation,
            confirmed,
        };
        ticket.authorize(live())?;
        Ok(DefectReview {
            record,
            attachments,
            references,
            ticket,
        })
    }

    /// Confirm the reviewed batch locally. The final `live` check holds the delivery
    /// connection and writer transaction. Keep it short and read-only; never re-enter
    /// the delivery database or use the network.
    pub fn confirm_defects(
        &self,
        ticket: &DefectReviewTicket,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<DefectReviewTicket, StoreError> {
        self.change_confirmation(ticket, true, live)
    }

    /// Revoke local approval. The final `live` check holds the delivery connection
    /// and writer transaction. Keep it short and read-only; never re-enter the
    /// delivery database or use the network.
    pub fn revoke_defect_confirmation(
        &self,
        ticket: &DefectReviewTicket,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<DefectReviewTicket, StoreError> {
        self.change_confirmation(ticket, false, live)
    }

    fn change_confirmation(
        &self,
        ticket: &DefectReviewTicket,
        confirmed: bool,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<DefectReviewTicket, StoreError> {
        if ticket.root != self.root {
            return Err(StoreError::InvalidSource);
        }
        ticket.authorize(live())?;
        if ticket.confirmed == confirmed {
            return Err(StoreError::Conflict);
        }
        let generation = next_generation(ticket.generation)?;
        store::check_root(&self.root)?;
        let key = store::key(&ticket.task.owner, &ticket.task.remote_task_id)?;
        let binding = store::encode(&ticket.task)?;
        let source = store::encode(&ticket.source)?;
        {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ticket.authorize(live())?;
            // Publication fixes the body and manifest for this revision. The same
            // writer serializes replacement and intent acquisition with this CAS.
            if tx.execute(
                "UPDATE deliveries SET confirmation_generation=?8, defects_confirmed=?9
                 WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4
                   AND output_schema IS ?5 AND result IS NOT NULL AND missing_result=0
                   AND confirmation_generation=?6 AND defects_confirmed=?7 AND edit_generation=?10
                   AND NOT EXISTS (SELECT 1 FROM delivery_operations WHERE task_key=?1)",
                params![
                    key,
                    ticket.revision,
                    binding,
                    source,
                    ticket.output_schema,
                    ticket.generation,
                    ticket.confirmed,
                    generation,
                    confirmed,
                    ticket.edit_generation,
                ],
            )? != 1
            {
                return Err(StoreError::Conflict);
            }
            tx.commit()?;
        }
        Ok(DefectReviewTicket {
            generation,
            confirmed,
            ..ticket.clone()
        })
    }
}
