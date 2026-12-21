//! Drive only the steps acquired by this call. A read of Ready is not a continuation.

use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::super::{DeliveryRecord, DeliveryStore, StoreError, store};
use super::uploads::{self, PreparedUpload, UploadOutcome};
use super::{
    Submission, SubmissionAuthority, SubmissionCommand, SubmissionMode, SubmissionReply,
    SubmissionRequest, SubmissionState, SubmissionStep, UploadReply, UploadRequest,
    VerificationError, VerificationEvidence, VerificationRequest, current, operation_scope,
    record_result, references,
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
        mut upload: impl FnMut(UploadRequest<'_>) -> UploadReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let mut published = Published::load(self, &command)?;
        if !published.authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        let record = &published.record;
        let (local, required) = references::checked_draft(record)?;
        let prepared = if local {
            uploads::prepare(self, record, &published.key)
        } else {
            Ok(Default::default())
        }
        .and_then(|(pending, confirmed)| {
            references::verify_batch(record, required, confirmed.values().copied(), verify)?;
            Ok((pending, confirmed))
        });

        let (mut operation, mut pending, mut confirmed) = {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(existing) = published.check(&tx, &mut live)? {
                return Ok(existing);
            }
            // Failed preflight gates a new intent, not observation of a concurrent winner.
            let (pending, confirmed) = prepared?;
            let operation = published.start(&tx, command.mode, next_step(&pending))?;
            tx.commit()?;
            (operation, pending.into_iter(), confirmed)
        };

        while let Some(mut file) = pending.next() {
            if !published.authorized(live()) {
                return published.settle(operation, SubmissionState::NotSent, None);
            }
            let id = match file.send(&record.task, &operation, &mut upload) {
                UploadOutcome::Confirmed(id) => id,
                UploadOutcome::NotSent => {
                    return published.settle(operation, SubmissionState::NotSent, None);
                }
                UploadOutcome::Rejected => {
                    return published.settle(operation, SubmissionState::Rejected, None);
                }
                UploadOutcome::Unknown => {
                    return published.settle(operation, SubmissionState::Unknown, None);
                }
            };
            operation = published.settle(operation, SubmissionState::Ready, Some((&file, id)))?;
            confirmed.insert(file.field().to_owned(), id);
            operation = published.advance(operation, next_step(pending.as_slice()), &mut live)?;
            if operation.state == SubmissionState::Ready {
                return Ok(operation);
            }
        }

        // Consume the single parsed copy, not the persisted draft or the live output.
        let mut delivery = published.record.draft.take().ok_or(StoreError::NotFound)?;
        if local {
            resolve_fields(&mut delivery, confirmed)?;
        }
        let state = if published.authorized(live()) {
            match send(SubmissionRequest {
                task: &published.record.task,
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
        published.settle(operation, state, None)
    }
}

fn next_step(pending: &[PreparedUpload]) -> SubmissionStep {
    match pending.first() {
        Some(file) => SubmissionStep::Upload {
            field: file.field().to_owned(),
        },
        None => SubmissionStep::Conclusion,
    }
}

fn resolve_fields(
    draft: &mut Delivery,
    mut confirmed: BTreeMap<String, Uuid>,
) -> Result<(), StoreError> {
    let fields = match draft {
        Delivery::Pass { fields, .. } | Delivery::Fail { fields, .. } => fields,
        Delivery::Blocked { .. } => return Err(StoreError::Corrupt),
    };
    for (field, value) in fields {
        if matches!(value, FieldValue::File(_) | FieldValue::Material(_)) {
            let id = confirmed.remove(field).ok_or(StoreError::Corrupt)?;
            *value = FieldValue::Text(id.to_string());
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
    fn load(store: &'a DeliveryStore, command: &SubmissionCommand<'_>) -> Result<Self, StoreError> {
        let task = command.task;
        task.validate()?;
        store::check_root(&store.root)?;
        let owner = &task.owner;
        let record = store
            .load(owner, &task.remote_task_id)?
            .ok_or(StoreError::NotFound)?;
        if record.task != *task {
            return Err(StoreError::InvalidClaim);
        }
        if record.revision != command.expected_revision {
            return Err(StoreError::Conflict);
        }
        if !record.source.validate(owner) {
            return Err(StoreError::InvalidSource);
        }
        Ok(Self {
            store,
            key: store::key(owner, &task.remote_task_id)?,
            scope: operation_scope(owner)?,
            binding: store::encode(task)?,
            source: store::encode(&record.source)?,
            record,
        })
    }

    fn authorized(&self, authority: Option<SubmissionAuthority>) -> bool {
        authority.is_some_and(|a| {
            a.start_confirmed
                && a.task == self.record.task
                && a.source == self.record.source
                && a.output_schema == self.record.output_schema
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
        ready: Submission,
        next: SubmissionStep,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Submission, StoreError> {
        let mut db = self.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match self.check(&tx, live) {
            // No successor intent yet. Revocation cannot turn a confirmed upload into NotSent.
            Err(StoreError::InvalidClaim) => return Ok(ready),
            Err(error) => return Err(error),
            Ok(Some(current)) if current == ready => {}
            Ok(_) => return Err(StoreError::Conflict),
        }
        if tx.execute(
            "UPDATE delivery_operations SET state='intent', step_field=?5, updated_at=?6
             WHERE task_key=?1 AND revision=?2 AND operation_id=?3 AND step_field=?4 AND state='ready'",
            params![
                self.key, ready.revision, ready.operation_id.to_string(), ready.step.field(),
                next.field(), Utc::now().timestamp_millis(),
            ],
        )? != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit()?;
        Ok(Submission {
            step: next,
            state: SubmissionState::Intent,
            ..ready
        })
    }

    fn settle(
        &self,
        mut operation: Submission,
        state: SubmissionState,
        confirmation: Option<(&PreparedUpload, Uuid)>,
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
