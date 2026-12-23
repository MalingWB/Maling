//! A durable edit occupation, not a lease. An old ticket cannot be revived by
//! discarding changes or by reopening the store and explicitly taking over again.

use std::fmt;

use rusqlite::{TransactionBehavior, params};
use uuid::Uuid;

use super::{
    DeliveryRecord, DeliveryStore, DeliveryTask, ManualReview, ReviewAttachment, ReviewBinding,
    ReviewTarget, RevisionBasis, RevisionChanges, StoreError, SubmissionAuthority, attachments,
    changes, confirmation, store,
};

pub struct EditCommand<'a> {
    pub task: &'a DeliveryTask,
    pub expected_revision: u64,
    pub expected_edit_generation: u64,
}

#[derive(Debug)]
pub struct EditReview {
    pub record: DeliveryRecord,
    pub attachments: Vec<ReviewAttachment>,
    /// Immutable suffix of the full bug_ids in record.draft.
    pub locked_bug_ids: Vec<Uuid>,
    pub ticket: EditTicket,
}

/// Read-only inspect of a draft that would be eligible for edit takeover.
/// It never allocates an occupation, revokes confirmation, or writes.
#[derive(Debug)]
pub struct EditPreview {
    pub record: DeliveryRecord,
    pub attachments: Vec<ReviewAttachment>,
    pub locked_bug_ids: Vec<Uuid>,
}

#[derive(Clone)]
pub struct EditTicket(ReviewBinding);

impl fmt::Debug for EditTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditTicket")
            .field("revision", &self.revision())
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

impl EditTicket {
    pub fn revision(&self) -> u64 {
        self.0.revision
    }

    pub fn generation(&self) -> u64 {
        self.0.edit_generation
    }

    fn reread(
        &self,
        store: &DeliveryStore,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<ManualReview, StoreError> {
        self.0.reread(
            store,
            ReviewTarget::Unoccupied {
                edit_generation: self.generation(),
            },
            live,
        )
    }
}

pub(super) enum Transition {
    Take,
    Retake,
    Exit,
}

impl Transition {
    pub(super) fn take_and_exit(generation: u64) -> Result<u64, StoreError> {
        Self::Exit.next(Self::Take.next(generation)?)
    }

    pub(super) fn next(self, generation: u64) -> Result<u64, StoreError> {
        let increment = match (self, generation % 2) {
            (Self::Take, 0) | (Self::Exit, 1) => 1,
            (Self::Retake, 1) => 2,
            _ => return Err(StoreError::Conflict),
        };
        // The largest SQLite integer is odd. Never grant an occupation that
        // cannot be ended by either save or discard.
        generation
            .checked_add(increment)
            .filter(|&next| next < i64::MAX as u64)
            .ok_or(StoreError::Conflict)
    }
}

impl DeliveryStore {
    /// Read-only preview of an unoccupied draft for a later save-time takeover.
    /// Requires the same live authority and version identity as takeover, but
    /// deliberately performs no database write.
    pub fn preview_edit(
        &self,
        cmd: EditCommand<'_>,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<EditPreview, StoreError> {
        let ManualReview {
            record,
            basis,
            ..
        } = self.read_manual(
            cmd.task,
            cmd.expected_revision,
            ReviewTarget::Unoccupied {
                edit_generation: cmd.expected_edit_generation,
            },
            live,
        )?;
        if record.is_editing() {
            return Err(StoreError::Conflict);
        }
        let locked_bug_ids = basis.ledger.locked_bug_ids();
        Ok(EditPreview {
            record,
            attachments: attachments(basis.entries),
            locked_bug_ids,
        })
    }

    /// Validate changes without occupying, then take over and save in one call.
    /// Invalid changes leave the draft unoccupied; a takeover whose later save
    /// fails is released best-effort so the draft cannot become permanently locked.
    pub fn edit_and_save(
        &self,
        cmd: EditCommand<'_>,
        changes: RevisionChanges,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        let preview = self.read_manual(
            cmd.task,
            cmd.expected_revision,
            ReviewTarget::Unoccupied {
                edit_generation: cmd.expected_edit_generation,
            },
            &mut live,
        )?;
        if preview.record.is_editing() {
            return Err(StoreError::Conflict);
        }
        let draft = preview.record.draft.clone().ok_or(StoreError::Conflict)?;
        // Validate the exact change set before any occupation or confirmation
        // mutation, including schema/encoded-document checks. save_edit
        // revalidates under its writer below.
        let revised = changes::apply(draft, changes.clone(), &preview.schema, &preview.basis)?;
        let _ = changes::encode(&preview.record.task, revised, &preview.schema)?;
        let taken = self.enter_edit(
            EditCommand {
                task: cmd.task,
                expected_revision: cmd.expected_revision,
                expected_edit_generation: cmd.expected_edit_generation,
            },
            Transition::Take,
            &mut live,
        )?;
        match self.save_edit(&taken.ticket, changes, &mut live) {
            Ok(revision) => Ok(revision),
            Err(error) => {
                let _ = self.discard_edit(&taken.ticket, &mut live);
                Err(error)
            }
        }
    }

    /// Reserve the published draft and revoke any approval in the same writer.
    /// The final `live` lookup must not use the network or re-enter the store.
    pub fn take_over_edit(
        &self,
        cmd: EditCommand<'_>,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<EditReview, StoreError> {
        self.enter_edit(cmd, Transition::Take, live)
    }

    /// Explicitly supersede the current editor. The final `live` lookup holds
    /// the writer and must be local and independent of this store.
    pub fn retake_edit(
        &self,
        cmd: EditCommand<'_>,
        live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<EditReview, StoreError> {
        self.enter_edit(cmd, Transition::Retake, live)
    }

    fn enter_edit(
        &self,
        cmd: EditCommand<'_>,
        transition: Transition,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<EditReview, StoreError> {
        let ManualReview {
            mut record,
            binding,
            basis,
            ..
        } = self.read_manual(
            cmd.task,
            cmd.expected_revision,
            ReviewTarget::Unoccupied {
                edit_generation: cmd.expected_edit_generation,
            },
            &mut live,
        )?;
        let binding = self.change_edit(binding, &basis, transition, live)?;
        record.manual_only = true;
        record.edit_generation = binding.edit_generation;
        Ok(EditReview {
            record,
            attachments: attachments(basis.entries),
            locked_bug_ids: basis.ledger.locked_bug_ids(),
            ticket: EditTicket(binding),
        })
    }

    /// Release only the occupation, not the manual restriction. The final
    /// `live` lookup holds the writer; no network or delivery DB access.
    pub fn discard_edit(
        &self,
        ticket: &EditTicket,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        let review = ticket.reread(self, &mut live)?;
        let binding = self.change_edit(review.binding, &review.basis, Transition::Exit, live)?;
        Ok(binding.edit_generation)
    }

    /// Publish the edited draft without submitting it. The final `live` lookup
    /// holds the writer; no network or delivery DB access.
    pub fn save_edit(
        &self,
        ticket: &EditTicket,
        changes: RevisionChanges,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        let review = ticket.reread(self, &mut live)?;
        self.save_manual(review, changes, live)
    }

    fn change_edit(
        &self,
        mut binding: ReviewBinding,
        basis: &RevisionBasis,
        transition: Transition,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<ReviewBinding, StoreError> {
        let next = transition.next(binding.edit_generation)?;
        let confirmation = if binding.confirmation_generation % 2 == 1 {
            confirmation::next_generation(binding.confirmation_generation)?
        } else {
            binding.confirmation_generation
        };
        let task = &binding.task;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let raw_task = store::encode(task)?;
        let source = store::encode(&binding.source)?;
        let proof = basis.edit_proof(task, binding.revision)?;
        store::check_root(&self.root)?;
        {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            binding.authorize(live())?;
            // An intent that won after our preview may already have produced
            // receipts. It is a conflict, not a damaged unoccupied draft.
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM delivery_operations WHERE task_key=?1)",
                [&key],
                |row| row.get::<_, bool>(0),
            )? {
                return Err(StoreError::Conflict);
            }
            basis.recheck(&tx, &key, binding.revision)?;
            if tx.execute(
                "UPDATE deliveries SET edit_generation=?6, manual_only=1, revision_proof=?7,
                        confirmation_generation=?8, defects_confirmed=0
                 WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4 AND output_schema IS ?5
                   AND edit_generation=?9 AND confirmation_generation=?10 AND result IS NOT NULL AND missing_result=0",
                params![
                    key,
                    binding.revision,
                    raw_task,
                    source,
                    binding.output_schema,
                    next,
                    proof,
                    confirmation,
                    binding.edit_generation,
                    binding.confirmation_generation
                ],
            )? != 1
            {
                return Err(StoreError::Conflict);
            }
            tx.commit()?;
        }
        binding.edit_generation = next;
        binding.confirmation_generation = confirmation;
        binding.anchor.proof = Some(proof);
        Ok(binding)
    }
}
