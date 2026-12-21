//! Drive only the steps acquired by this call. A read of Ready is not a continuation.

use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::super::{DeliveryRecord, DeliveryStore, DeliveryTask, StoreError, store};
use super::uploads::{self, Batch, PreparedUpload, Receipt, UploadOutcome};
use super::{
    ReadyProof, ResumeReadyCommand, Submission, SubmissionAuthority, SubmissionCommand,
    SubmissionMode, SubmissionReply, SubmissionRequest, SubmissionState, SubmissionStep,
    UploadReply, UploadRequest, VerificationError, VerificationEvidence, VerificationRequest,
    current, operation_scope, record_result, references,
};
use crate::multica_delivery::{Delivery, FieldValue};

impl DeliveryStore {
    /// Backend only. `live` must be a short, independent local lookup, without
    /// network or delivery DB access. Recheck under each writer and immediately
    /// before transport. All file I/O, verification and sends run outside store locks.
    pub fn submit(
        &self,
        command: SubmissionCommand<'_>,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
        verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
        upload: impl FnMut(UploadRequest<'_>) -> UploadReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let published = Published::load(self, command.task, command.expected_revision, &mut live)?;
        let record = &published.record;
        let purpose = if record.submission.is_some() {
            references::DraftUse::Observe
        } else {
            references::DraftUse::Submit
        };
        let (local, required) = references::checked_draft(record, purpose)?;
        let prepared = if local {
            uploads::prepare(self, record, &published.key)
        } else {
            Ok(Batch::default())
        }
        .and_then(|batch| {
            references::verify_batch(
                record,
                required,
                batch.confirmed.values().map(|r| r.id),
                verify,
            )?;
            Ok(batch)
        });

        let (operation, mut batch) = {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(existing) = published.check(&tx, &mut live)? {
                return Ok(existing);
            }
            // Failed preflight gates a new intent, not observation of a concurrent winner.
            let batch = prepared?;
            let operation = published.start(&tx, command.mode, next_step(batch.first_pending()))?;
            tx.commit()?;
            (operation, batch)
        };
        // Only the first intent's owner may create the execution object. A local
        // failure here proves that transport was never entered.
        if matches!(operation.step, SubmissionStep::Upload { .. })
            && let Err(error) = batch.start(self)
        {
            published.settle(operation, SubmissionState::NotSent, None)?;
            return Err(error);
        }
        published.drive(operation, batch, live, upload, send)
    }

    /// Explicit continuation only. Observing a Ready summary confers no authority.
    pub fn resume_ready(
        &self,
        command: ResumeReadyCommand<'_>,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
        verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
        upload: impl FnMut(UploadRequest<'_>) -> UploadReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let published = Published::load(self, command.task, command.expected_revision, &mut live)?;
        let record = &published.record;
        let ready = record
            .submission
            .as_ref()
            .filter(|op| {
                op.state == SubmissionState::Ready
                    && op.operation_id == command.operation_id
                    && op.step.field() == Some(command.expected_field)
            })
            .ok_or(StoreError::Conflict)?;
        let (local, required) = references::checked_draft(record, references::DraftUse::Submit)?;
        if !local {
            return Err(StoreError::Corrupt);
        }
        let (batch, proof) = uploads::resume(self, record, &published.key, ready)?;
        references::verify_batch(
            record,
            required,
            batch.confirmed.values().map(|r| r.id),
            verify,
        )?;
        batch.check_lock(self)?;
        let operation = published.advance(
            ready,
            proof,
            next_step(batch.first_pending()),
            Some(&batch),
            &mut live,
        )?;
        published.drive(operation, batch, live, upload, send)
    }
}

impl Published<'_> {
    /// The batch owns the non-blocking execution lock across every Ready boundary,
    /// including the final report. No SQLite transaction spans a transport call.
    fn drive(
        mut self,
        mut operation: Submission,
        mut batch: Batch,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
        mut upload: impl FnMut(UploadRequest<'_>) -> UploadReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let mut pending = batch.take_pending().into_iter();
        while let Some(mut file) = pending.next() {
            if !self.authorized(live()) {
                return self.settle(operation, SubmissionState::NotSent, None);
            }
            let id = match file.send(&self.record.task, &operation, &mut upload) {
                UploadOutcome::Confirmed(id) => id,
                UploadOutcome::NotSent => {
                    return self.settle(operation, SubmissionState::NotSent, None);
                }
                UploadOutcome::Rejected => {
                    return self.settle(operation, SubmissionState::Rejected, None);
                }
                UploadOutcome::Unknown => {
                    return self.settle(operation, SubmissionState::Unknown, None);
                }
            };
            let proof = batch.confirm(&operation, id)?;
            let ready = self.settle(operation, SubmissionState::Ready, Some((&file, id, proof)))?;
            batch.check_lock(self.store)?;
            operation = match self.advance(
                &ready,
                proof,
                next_step(pending.as_slice().first()),
                None,
                &mut live,
            ) {
                // This call already confirmed the upload. Losing the claim before
                // acquiring a successor leaves that success at its Ready boundary.
                Err(StoreError::InvalidClaim) => return Ok(ready),
                result => result?,
            };
        }

        // Consume the single parsed copy, not the persisted draft or the live output.
        let mut delivery = self.record.draft.take().ok_or(StoreError::NotFound)?;
        if !batch.confirmed.is_empty() {
            resolve_fields(&mut delivery, batch.confirmed)?;
        }
        let state = if self.authorized(live()) {
            match send(SubmissionRequest {
                task: &self.record.task,
                revision: operation.revision,
                operation_id: operation.operation_id,
                delivery: &delivery,
            }) {
                SubmissionReply::Accepted => SubmissionState::Accepted,
                SubmissionReply::Rejected => SubmissionState::Rejected,
                SubmissionReply::Unknown => SubmissionState::Unknown,
            }
        } else {
            SubmissionState::NotSent
        };
        self.settle(operation, state, None)
    }
}

fn next_step(pending: Option<&PreparedUpload>) -> SubmissionStep {
    match pending {
        Some(file) => SubmissionStep::Upload {
            field: file.field().to_owned(),
        },
        None => SubmissionStep::Conclusion,
    }
}

fn resolve_fields(
    draft: &mut Delivery,
    mut confirmed: BTreeMap<String, Receipt>,
) -> Result<(), StoreError> {
    let fields = match draft {
        Delivery::Pass { fields, .. } | Delivery::Fail { fields, .. } => fields,
        Delivery::Blocked { .. } => return Err(StoreError::Corrupt),
    };
    for (field, value) in fields {
        if matches!(value, FieldValue::File(_) | FieldValue::Material(_)) {
            let receipt = confirmed.remove(field).ok_or(StoreError::Corrupt)?;
            *value = FieldValue::Text(receipt.id.to_string());
        }
    }
    if !confirmed.is_empty() {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

// Encode the immutable binding once. No cached authority or database guard survives a step.
struct Published<'a> {
    store: &'a DeliveryStore,
    record: DeliveryRecord,
    key: Vec<u8>,
    scope: Vec<u8>,
    binding: Vec<u8>,
    source: Vec<u8>,
}

impl<'a> Published<'a> {
    fn load(
        store: &'a DeliveryStore,
        task: &DeliveryTask,
        expected_revision: u64,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Self, StoreError> {
        task.validate()?;
        store::check_root(&store.root)?;
        let owner = &task.owner;
        let record = store
            .load(owner, &task.remote_task_id)?
            .ok_or(StoreError::NotFound)?;
        if record.task != *task {
            return Err(StoreError::InvalidClaim);
        }
        if record.revision != expected_revision {
            return Err(StoreError::Conflict);
        }
        if !record.source.validate(owner) {
            return Err(StoreError::InvalidSource);
        }
        let published = Self {
            store,
            key: store::key(owner, &task.remote_task_id)?,
            scope: operation_scope(owner)?,
            binding: store::encode(task)?,
            source: store::encode(&record.source)?,
            record,
        };
        if !published.authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        Ok(published)
    }

    fn authorized(&self, authority: Option<SubmissionAuthority>) -> bool {
        authority.is_some_and(|a| {
            a.matches(
                &self.record.task,
                &self.record.source,
                self.record.output_schema.as_deref(),
            )
        })
    }

    /// A published revision is immutable. Recheck its binding and publication marker
    /// under the writer, without re-reading the body or any files.
    fn check(
        &self,
        tx: &Transaction<'_>,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Option<Submission>, StoreError> {
        let record = &self.record;
        let published: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND revision=?2
             AND task=?3 AND source=?4 AND output_schema IS ?5 AND result IS NOT NULL)",
            params![
                self.key,
                record.revision,
                self.binding,
                self.source,
                record.output_schema
            ],
            |row| row.get(0),
        )?;
        if !published {
            return Err(StoreError::Conflict);
        }
        if !self.authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        let existing = current(
            tx,
            &self.key,
            &self.scope,
            &record.task.remote_task_id,
            Some(record.revision),
        )?;
        // An observer skipped preflight. Its operation may have progressed while
        // waiting, but cannot disappear or be replaced on the same revision.
        if let Some(observed) = &record.submission
            && existing.as_ref().is_none_or(|op| {
                op.operation_id != observed.operation_id || op.mode != observed.mode
            })
        {
            return Err(StoreError::Corrupt);
        }
        Ok(existing)
    }

    fn start(
        &self,
        tx: &Transaction<'_>,
        mode: SubmissionMode,
        step: SubmissionStep,
    ) -> Result<Submission, StoreError> {
        let operation_id = Uuid::new_v4();
        let revision = self.record.revision;
        if tx.execute(
            "INSERT INTO delivery_operations
                (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at,step_field)
             VALUES (?1,?2,?3,?4,?5,?6,'intent',?7,?8)",
            params![
                self.key, self.scope, self.record.task.remote_task_id, operation_id.to_string(),
                revision, mode.as_str(), Utc::now().timestamp_millis(), step.field(),
            ],
        )? != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(Submission {
            operation_id,
            revision,
            mode,
            step,
            state: SubmissionState::Intent,
        })
    }

    fn advance(
        &self,
        ready: &Submission,
        proof: ReadyProof,
        next: SubmissionStep,
        resuming: Option<&Batch>,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Submission, StoreError> {
        let mut db = self.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.check(&tx, live)?.as_ref() != Some(ready) {
            return Err(StoreError::Conflict);
        }
        if let Some(batch) = resuming {
            batch.recheck(&tx, &self.key, ready.revision)?;
        }
        if tx.execute(
            "UPDATE delivery_operations SET state='intent', step_field=?5, updated_at=?6, ready_proof=NULL
             WHERE task_key=?1 AND revision=?2 AND operation_id=?3 AND step_field=?4
               AND state='ready' AND ready_proof=?7",
            params![
                self.key, ready.revision, ready.operation_id.to_string(), ready.step.field(),
                next.field(), Utc::now().timestamp_millis(), proof,
            ],
        )? != 1 {
            return Err(StoreError::Corrupt);
        }
        tx.commit()?;
        Ok(Submission {
            step: next,
            state: SubmissionState::Intent,
            ..*ready
        })
    }

    fn settle(
        &self,
        mut operation: Submission,
        state: SubmissionState,
        confirmation: Option<(&PreparedUpload, Uuid, ReadyProof)>,
    ) -> Result<Submission, StoreError> {
        operation.state = state;
        let mut db = self.store.connection()?;
        record_result(
            &mut db,
            &self.key,
            &self.scope,
            &self.record.task.remote_task_id,
            &operation,
            confirmation,
        )?;
        Ok(operation)
    }
}
