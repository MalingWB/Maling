//! A refusal can be corrected, not replayed. Only the backend can turn the
//! already-created prefix into locked IDs and carry confirmed files forward.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use rusqlite::{TransactionBehavior, params};
use uuid::Uuid;

use super::super::{
    DeliverySource, DeliveryStore, DeliveryTask, StoreError, checked_schema, files, resources,
    revision_proof, store,
};
use super::{
    ReviewAttachment, Submission, SubmissionAuthority, SubmissionState, SubmissionStep,
    confirmation, current, defects, operation_scope, release_operation, uploads::Manifest,
};
use crate::multica_delivery::{Delivery, DeliveryFields, FieldValue, NewDefect, OutputSchema};

mod changes;
mod evidence;
pub(super) use evidence::Anchor;
pub(in crate::multica_delivery::local) use evidence::RevisionBasis;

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
    pub fields: DeliveryFields,
    pub reason: String,
    pub note: Option<String>,
    pub attachments: Vec<ReviewAttachment>,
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

#[derive(Debug, Default)]
pub struct RevisionChanges {
    /// Set or remove a non-file field defined by the original schema.
    pub fields: BTreeMap<String, Option<FieldValue>>,
    pub reason: Option<String>,
    pub note: RevisionNote,
    /// Update or remove an uncreated proposal by its original ordinal.
    pub proposals: BTreeMap<usize, Option<NewDefect>>,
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
    root: PathBuf,
    task: DeliveryTask,
    source: DeliverySource,
    output_schema: Option<Vec<u8>>,
    operation: Submission,
    generation: u64,
    confirmed: bool,
    anchor: Anchor,
    evidence: [u8; blake3::OUT_LEN],
}

impl fmt::Debug for RevisionTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevisionTicket")
            .field("revision", &self.operation.revision)
            .finish_non_exhaustive()
    }
}

impl RevisionTicket {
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
    /// Metadata only. Both live checks are local and outside the delivery connection.
    pub fn review_revision(
        &self,
        command: RevisionCommand<'_>,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<RevisionReview, StoreError> {
        let (review, _, _) = self.read_revision(command, &mut live)?;
        review.ticket.authorize(live())?;
        Ok(review)
    }

    fn read_revision(
        &self,
        command: RevisionCommand<'_>,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<(RevisionReview, RevisionBasis, OutputSchema), StoreError> {
        let task = command.task;
        let (claim, record, metadata) =
            self.load_review(task, command.expected_revision, live, |row, published| {
                if !published {
                    return Ok(None);
                }
                Ok(Some((
                    confirmation::read_state(row)?,
                    Anchor::read(row, revision_proof(row)?)?,
                    Manifest::read(row)?,
                )))
            })?;
        let operation = record
            .submission
            .as_ref()
            .filter(|op| {
                op.operation_id == command.operation_id
                    && matches!(
                        op.state,
                        SubmissionState::Rejected | SubmissionState::NotSent
                    )
                    && matches!(
                        op.step,
                        SubmissionStep::CreateDefect { .. } | SubmissionStep::Conclusion
                    )
            })
            .ok_or(StoreError::Conflict)?;
        let draft @ Delivery::Fail { .. } = record.draft.as_ref().ok_or(StoreError::Corrupt)?
        else {
            return Err(StoreError::Conflict);
        };
        let ((generation, confirmed), anchor, manifest) = metadata.ok_or(StoreError::Corrupt)?;
        confirmation::validate_submission(&record, generation, confirmed)?;
        let (schema, _) =
            checked_schema(record.output_schema.as_deref()).map_err(|_| StoreError::Corrupt)?;
        schema.validate(draft).map_err(|_| StoreError::Corrupt)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let basis = RevisionBasis::review(self, &key, &record, generation, anchor, manifest)?;
        let prefix = operation
            .step
            .ordinal()
            .unwrap_or_else(|| defects::proposals(&record).len());
        if basis.ledger.current.len() != prefix {
            return Err(StoreError::Corrupt);
        }
        let ticket = RevisionTicket {
            root: self.root.clone(),
            task: claim.task,
            source: claim.source,
            output_schema: claim.output_schema,
            operation: operation.clone(),
            generation,
            confirmed,
            anchor: basis.anchor.clone(),
            evidence: basis.ticket_evidence(&record)?,
        };
        let Some(Delivery::Fail {
            fields,
            reason,
            note,
            defects,
            mut bug_ids,
        }) = record.draft
        else {
            return Err(StoreError::Corrupt);
        };
        bug_ids.extend_from_slice(&basis.ledger.current);
        let review = RevisionReview {
            task: record.task,
            revision: record.revision,
            operation: operation.clone(),
            fields,
            reason,
            note,
            attachments: basis
                .entries
                .iter()
                .map(|a| ReviewAttachment {
                    field: a.field.clone(),
                    name: a.name.clone(),
                    bytes: a.bytes,
                })
                .collect(),
            locked_bug_ids: bug_ids,
            remaining: defects
                .into_iter()
                .enumerate()
                .skip(prefix)
                .map(|(ordinal, defect)| RevisionProposal { ordinal, defect })
                .collect(),
            ticket,
        };
        Ok((review, basis, schema))
    }

    /// Publish a new explicitly submitted revision, never send it. The final `live`
    /// check holds the writer; it must not do network I/O or re-enter this store.
    pub fn save_revision(
        &self,
        ticket: &RevisionTicket,
        changes: RevisionChanges,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
    ) -> Result<u64, StoreError> {
        if ticket.root != self.root {
            return Err(StoreError::InvalidSource);
        }
        let task = &ticket.task;
        let old = ticket.operation.revision;
        let command = RevisionCommand {
            task,
            expected_revision: old,
            operation_id: ticket.operation.operation_id,
        };
        // The caller's mutable display projection is never an input to the new body.
        let (review, basis, schema) = self.read_revision(command, &mut live)?;
        if &review.ticket != ticket {
            return Err(StoreError::Conflict);
        }
        let revision = store::next_revision(old)?;
        let body = changes::apply(review, changes, &schema, !basis.ledger.current.is_empty())?;
        let proof = basis.next_proof(task, revision, &body)?;
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let scope = operation_scope(&task.owner)?;
        let binding = store::encode(task)?;
        let source = store::encode(&ticket.source)?;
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
                       AND output_schema IS ?5 AND snapshot_id IS ?6 AND result IS NOT NULL)",
                    params![
                        key,
                        old,
                        binding,
                        source,
                        ticket.output_schema,
                        basis.anchor.snapshot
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
            ticket.authorize(live())?;
            basis.recheck(&tx, &key, old, &basis.ledger.current)?;
            if current(&tx, &key, &scope, &task.remote_task_id, Some(old))?.as_ref()
                != Some(&ticket.operation)
            {
                return Err(StoreError::Conflict);
            }
            release_operation(&tx, &key, &ticket.operation)?;
            // The manifest and byte count are unchanged and were compared by recheck.
            if tx.execute(
                "UPDATE deliveries SET revision=?6, result=?7, snapshot_id=?8,
                    confirmation_generation=0, defects_confirmed=0, manual_only=1, revision_proof=?9
                 WHERE task_key=?1 AND revision=?2 AND task=?3 AND source=?4 AND output_schema IS ?5",
                params![key, old, binding, source, ticket.output_schema, revision, candidate.result, candidate.id(), proof],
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
