//! Manual revisions share one path from the authoritative draft to a new snapshot.
//! Only a refusal correction may release an operation and lock its created prefix.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use rusqlite::{TransactionBehavior, params};
use uuid::Uuid;

use super::super::{
    DEFECT_REVIEW_SQL, DeliveryRecord, DeliverySource, DeliveryStore, DeliveryTask, StoreError,
    checked_schema, files, resources, revision_proof, store,
};
use super::{
    ReviewAttachment, Submission, SubmissionAuthority, SubmissionState, SubmissionStep,
    confirmation, current, defects, operation_scope, release_operation, uploads::Manifest,
};
use crate::multica_delivery::{
    BlockCategory, Delivery, DeliveryFields, FieldValue, NewDefect, OutputSchema,
};

mod changes;
mod edit;
pub use edit::{EditCommand, EditPreview, EditReview, EditTicket};
mod evidence;
pub(super) use evidence::Anchor;
pub(in crate::multica_delivery::local) use evidence::RevisionBasis;
mod supplement;
pub use supplement::{SupplementReview, SupplementTicket};

pub struct RevisionCommand<'a> {
    pub task: &'a DeliveryTask,
    pub expected_revision: u64,
    pub operation_id: Uuid,
}

#[derive(Debug)]
pub struct RevisionReview {
    pub task: DeliveryTask,
    pub revision: u64,
    pub operation: Submission,
    pub conclusion: RevisionConclusion,
    pub fields: DeliveryFields,
    pub reason: Option<String>,
    pub note: Option<String>,
    pub attachments: Vec<ReviewAttachment>,
    /// Ordinary references only, in draft order.
    pub bug_ids: Vec<Uuid>,
    /// Previously created defects followed by this operation's confirmed prefix.
    pub locked_bug_ids: Vec<Uuid>,
    pub remaining: Vec<RevisionProposal>,
    pub ticket: RevisionTicket,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionProposal {
    /// Position in the reviewed revision, not in the filtered display list.
    pub ordinal: usize,
    pub defect: NewDefect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionConclusion {
    Pass,
    Fail,
    Blocked(BlockCategory),
}

impl RevisionConclusion {
    fn of(draft: &Delivery) -> Self {
        match draft {
            Delivery::Pass { .. } => Self::Pass,
            Delivery::Fail { .. } => Self::Fail,
            Delivery::Blocked { category, .. } => Self::Blocked(*category),
        }
    }
}

#[derive(Debug, Default)]
pub struct RevisionChanges {
    pub conclusion: Option<RevisionConclusion>,
    /// Set or remove a declared field, never a frozen local reference.
    pub fields: BTreeMap<String, Option<FieldValue>>,
    pub reason: Option<String>,
    pub note: RevisionNote,
    /// Replace ordinary references only. Locked IDs are appended by the store.
    pub bug_ids: Option<Vec<Uuid>>,
    /// Update or remove an uncreated proposal by its original ordinal.
    pub proposals: BTreeMap<usize, Option<NewDefect>>,
    pub append_proposals: Vec<NewDefect>,
}

#[derive(Debug, Default)]
pub enum RevisionNote {
    #[default]
    Keep,
    Clear,
    Set(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct RevisionTicket {
    binding: ReviewBinding,
    operation: Submission,
    evidence: [u8; blake3::OUT_LEN],
}

#[derive(Clone, PartialEq, Eq)]
struct ReviewBinding {
    root: PathBuf,
    task: DeliveryTask,
    source: DeliverySource,
    output_schema: Option<Vec<u8>>,
    revision: u64,
    edit_generation: u64,
    confirmation_generation: u64,
    anchor: Anchor,
}

enum ReviewTarget {
    Refusal(Uuid),
    Unoccupied { edit_generation: u64 },
}

struct ManualReview {
    record: DeliveryRecord,
    binding: ReviewBinding,
    basis: RevisionBasis,
    schema: OutputSchema,
}

fn attachments(entries: Vec<files::Attachment>) -> Vec<ReviewAttachment> {
    entries
        .into_iter()
        .map(|a| ReviewAttachment {
            field: a.field,
            name: a.name,
            bytes: a.bytes,
        })
        .collect()
}

impl fmt::Debug for RevisionTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevisionTicket")
            .field("revision", &self.operation.revision)
            .finish_non_exhaustive()
    }
}

impl ReviewBinding {
    // A ticket names the exact source to read again. The caller's mutable display
    // projection is never an input to a transition or to the new draft.
    fn reread(
        &self,
        store: &DeliveryStore,
        target: ReviewTarget,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<ManualReview, StoreError> {
        if self.root != store.root {
            return Err(StoreError::InvalidSource);
        }
        let review = store.read_manual(&self.task, self.revision, target, live)?;
        if &review.binding != self {
            return Err(StoreError::Conflict);
        }
        Ok(review)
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

impl DeliveryStore {
    fn read_manual(
        &self,
        task: &DeliveryTask,
        revision: u64,
        target: ReviewTarget,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<ManualReview, StoreError> {
        let (claim, record, metadata) =
            self.load_review(task, revision, live, DEFECT_REVIEW_SQL, |row, published| {
                if !published {
                    return Ok(None);
                }
                Ok(Some((
                    confirmation::read_state(row)?,
                    Anchor::read(row, revision_proof(row)?)?,
                    Manifest::read(row)?,
                )))
            })?;
        let draft = record.draft.as_ref().ok_or(StoreError::Conflict)?;
        let prefix = match (target, &record.submission) {
            (ReviewTarget::Unoccupied { edit_generation }, None)
                if edit_generation == record.edit_generation =>
            {
                0
            }
            (ReviewTarget::Refusal(id), Some(op))
                if op.operation_id == id
                    && matches!(
                        op.state,
                        SubmissionState::Rejected | SubmissionState::NotSent
                    ) =>
            {
                match (&op.step, draft) {
                    (SubmissionStep::Conclusion, _) => defects::proposals(&record).len(),
                    (SubmissionStep::CreateDefect { ordinal }, Delivery::Fail { .. }) => *ordinal,
                    _ => return Err(StoreError::Conflict),
                }
            }
            _ => return Err(StoreError::Conflict),
        };
        let ((generation, confirmed), anchor, manifest) = metadata.ok_or(StoreError::Corrupt)?;
        confirmation::validate_submission(&record, generation, confirmed)?;
        let schema =
            checked_schema(record.output_schema.as_deref()).map_err(|_| StoreError::Corrupt)?;
        schema.validate(draft).map_err(|_| StoreError::Corrupt)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let basis = RevisionBasis::review(self, &key, &record, generation, anchor, manifest)?;
        if basis.ledger.current.len() != prefix {
            return Err(StoreError::Corrupt);
        }
        let binding = ReviewBinding {
            root: self.root.clone(),
            task: claim.task,
            source: claim.source,
            output_schema: claim.output_schema,
            revision,
            edit_generation: record.edit_generation,
            confirmation_generation: generation,
            anchor: basis.anchor.clone(),
        };
        Ok(ManualReview {
            record,
            binding,
            basis,
            schema,
        })
    }

    /// Metadata only. Both live checks are local and outside the delivery connection.
    pub fn review_revision(
        &self,
        command: RevisionCommand<'_>,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<RevisionReview, StoreError> {
        let ManualReview {
            record,
            binding,
            basis,
            ..
        } = self.read_manual(
            command.task,
            command.expected_revision,
            ReviewTarget::Refusal(command.operation_id),
            &mut live,
        )?;
        let ticket = RevisionTicket {
            binding,
            operation: record.submission.clone().ok_or(StoreError::Corrupt)?,
            evidence: basis.ticket_evidence(&record)?,
        };
        let draft = record.draft.ok_or(StoreError::Corrupt)?;
        let mut review = RevisionReview {
            task: record.task,
            revision: record.revision,
            operation: record.submission.ok_or(StoreError::Corrupt)?,
            conclusion: RevisionConclusion::of(&draft),
            fields: DeliveryFields::new(),
            reason: None,
            note: None,
            attachments: attachments(basis.entries),
            bug_ids: Vec::new(),
            locked_bug_ids: basis.ledger.locked_bug_ids(),
            remaining: Vec::new(),
            ticket,
        };
        match draft {
            Delivery::Pass { fields, note } => {
                review.fields = fields;
                review.note = note;
            }
            Delivery::Fail {
                fields,
                reason,
                note,
                defects,
                mut bug_ids,
            } => {
                review.fields = fields;
                review.note = note;
                review.reason = Some(reason);
                // prepare verified that history is exactly the trailing suffix.
                bug_ids.truncate(bug_ids.len() - basis.ledger.history.len());
                review.bug_ids = bug_ids;
                review.remaining = defects
                    .into_iter()
                    .enumerate()
                    .skip(basis.ledger.current.len())
                    .map(|(ordinal, defect)| RevisionProposal { ordinal, defect })
                    .collect();
            }
            Delivery::Blocked { reason, .. } => review.reason = Some(reason),
        }
        review.ticket.binding.authorize(live())?;
        Ok(review)
    }

    /// Publish a new explicitly submitted revision, never send it. The final `live`
    /// check holds the writer; it must not do network I/O or re-enter this store.
    pub fn save_revision(
        &self,
        ticket: &RevisionTicket,
        changes: RevisionChanges,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        let review = ticket.binding.reread(
            self,
            ReviewTarget::Refusal(ticket.operation.operation_id),
            &mut live,
        )?;
        if review.record.submission.as_ref() != Some(&ticket.operation)
            || review.basis.ticket_evidence(&review.record)? != ticket.evidence
        {
            return Err(StoreError::Conflict);
        }
        self.save_manual(review, edit::ManualSave::Correction, changes, live)
    }

    fn save_manual(
        &self,
        review: ManualReview,
        save: edit::ManualSave,
        changes: RevisionChanges,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        let ManualReview {
            record,
            binding,
            basis,
            schema,
        } = review;
        let task = &binding.task;
        let old = binding.revision;
        let revision = store::next_revision(old)?;
        let draft = record.draft.ok_or(StoreError::Corrupt)?;
        let revised = changes::apply(draft, changes, &schema, &basis)?;
        // The entry point fixes the transition. A wrong occupation, such as
        // naming the odd generation of a current editor, is a conflict here
        // rather than an implicit retake.
        let edit_generation = match save {
            // A v8 manual proof is legal only for Fail. Publish the first
            // non-Fail correction as a completed takeover, without exposing
            // an occupation.
            edit::ManualSave::Correction
                if record.edit_generation == 0 && !matches!(revised, Delivery::Fail { .. }) =>
            {
                edit::Transition::take_and_exit(record.edit_generation)?
            }
            edit::ManualSave::Correction => record.edit_generation,
            // An occupying editor exits its occupation.
            edit::ManualSave::EditorExit => edit::Transition::Exit.next(record.edit_generation)?,
            // An unoccupied draft is taken over and released by this same
            // commit, so a failed save can leave neither an occupation nor a
            // revoked approval behind.
            edit::ManualSave::Takeover => {
                edit::Transition::take_and_exit(record.edit_generation)?
            }
        };
        let body = changes::encode(task, revised, &schema)?;
        let proof = basis.next_proof(task, revision, edit_generation, &body)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let scope = operation_scope(&task.owner)?;
        let raw_task = store::encode(task)?;
        let source = store::encode(&binding.source)?;
        let candidate = match files::freeze_revision(
            &self.registry,
            &self.root,
            &key,
            body,
            basis.anchor.snapshot.as_deref(),
            basis.entries.clone(),
        ) {
            Ok(candidate) => candidate,
            Err(error) => {
                // A concurrent winner may have retired the original snapshot while
                // we copied it. Only supersession changes the reported failure.
                let same: bool = self.connection()?.query_row(
                    "SELECT EXISTS(SELECT 1 FROM deliveries
                     WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4
                       AND output_schema IS ?5 AND snapshot_id IS ?6 AND result IS NOT NULL AND missing_result=0
                       AND edit_generation=?7)",
                    params![
                        key,
                        old,
                        raw_task,
                        source,
                        binding.output_schema,
                        basis.anchor.snapshot,
                        binding.edit_generation,
                    ],
                    |row| row.get(0),
                )?;
                return Err(if same { error } else { StoreError::Conflict });
            }
        };
        if candidate.attachments != basis.entries {
            return Err(StoreError::Corrupt);
        }
        store::check_root(&self.root)?;
        // The candidate outlives the transaction and connection on every error path.
        let retired = {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            binding.authorize(live())?;
            // An intent that won after our read may already have produced
            // receipts. It is a conflict, not a damaged basis.
            if current(&tx, &key, &scope, &task.remote_task_id, Some(old))? != record.submission {
                return Err(StoreError::Conflict);
            }
            basis.recheck(&tx, &key, old)?;
            if let Some(operation) = &record.submission {
                release_operation(&tx, &key, operation)?;
            }
            // The manifest and byte count are unchanged and were compared by recheck.
            if tx.execute(
                "UPDATE deliveries SET revision=?6, result=?7, snapshot_id=?8,
                    confirmation_generation=0, defects_confirmed=0, manual_only=1, revision_proof=?9,
                    edit_generation=?10
                 WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4 AND output_schema IS ?5
                   AND edit_generation=?11 AND confirmation_generation=?12
                   AND result IS NOT NULL AND missing_result=0",
                params![
                    key,
                    old,
                    raw_task,
                    source,
                    binding.output_schema,
                    revision,
                    candidate.result,
                    candidate.id(),
                    proof,
                    edit_generation,
                    binding.edit_generation,
                    binding.confirmation_generation
                ],
            )? != 1 {
                return Err(StoreError::Conflict);
            }
            store::transfer_snapshot(&tx, &key, &candidate, basis.total)?;
            let retired = basis
                .anchor
                .snapshot
                .map(|id| resources::Resource::retire(&tx, id, basis.total, key))
                .transpose()?;
            tx.commit()?;
            retired
        };
        candidate.persist();
        if let Some(retired) = retired {
            self.registry.reclaim_retired(&retired);
        }
        Ok(revision)
    }
}
