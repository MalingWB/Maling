//! Drive only the steps acquired by this call. A read of Ready is not a continuation.

use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::super::{
    DeliveryRecord, DeliveryStore, DeliveryTask, DeliveryVersion, SUBMISSION_DETAIL_SQL,
    StoreError, store,
};
use super::uploads::{self, Batch, PreparedUpload, Receipt, UploadOutcome};
use super::{
    CreateDefectReply, CreateDefectRequest, ReadyProof, ResourceRef, ResumeReadyCommand,
    StepReceipt, Submission, SubmissionAuthority, SubmissionCommand, SubmissionMode,
    SubmissionReply, SubmissionRequest, SubmissionState, SubmissionStep, UploadReply,
    UploadRequest, VerificationError, VerificationEvidence, VerificationRequest, confirmation,
    current, defects, operation_scope, record_result, references,
    revision::{Anchor, RevisionBasis},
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
        create: impl FnMut(CreateDefectRequest<'_>) -> CreateDefectReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let mut published = Published::load(
            self,
            command.task,
            |version| version == command.expected,
            &mut live,
        )?;
        let record = &published.record;
        let observing = record.submission.is_some();
        if !observing && record.manual_only && command.mode != SubmissionMode::Explicit {
            return Err(StoreError::ManualSubmissionRequired);
        }
        let proposals = !defects::proposals(record).is_empty();
        // A same-version retry without a ticket may only observe an occupied
        // operation. An unrelated ticket cannot authorize any kind of submission.
        if proposals && (!observing || command.confirmation.is_some()) {
            if command.mode != SubmissionMode::Explicit
                || !published.confirmed
                || !command
                    .confirmation
                    .is_some_and(|ticket| ticket.approves(self, record, published.generation))
            {
                return Err(StoreError::ConfirmationRequired);
            }
        } else if command.confirmation.is_some() {
            return Err(StoreError::Conflict);
        }
        let purpose = if observing {
            references::DraftUse::Observe
        } else {
            references::DraftUse::Submit
        };
        let (local, required) = references::checked_draft(record, purpose)?;
        let prepared = if !observing && (local || proposals) {
            uploads::prepare(self, record, &published.key, local, published.generation)
        } else {
            Ok(Batch::default())
        }
        .and_then(|batch| {
            if !observing {
                published.basis = published.revision_basis(&batch)?;
                references::verify_batch(
                    &published.record,
                    required,
                    batch.confirmed.values().map(|r| r.id),
                    || published.before_verification(&mut live),
                    verify,
                )?;
            }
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
            let first = next_step(
                &published.record,
                batch.first_pending(),
                batch.created.len(),
            );
            let operation = published.start(&tx, command.mode, first)?;
            tx.commit()?;
            (operation, batch)
        };
        // Only the first intent's owner may create the execution object. A local
        // failure here proves that transport was never entered.
        if operation.step != SubmissionStep::Conclusion
            && let Err(error) = batch.acquire(self, &published.key, operation.operation_id, true)
        {
            published.settle(operation, SubmissionState::NotSent, None)?;
            return Err(error);
        }
        published.drive(operation, batch, live, upload, create, send)
    }

    /// Explicit continuation only. Observing a Ready summary confers no authority.
    pub fn resume_ready(
        &self,
        command: ResumeReadyCommand<'_>,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
        verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
        upload: impl FnMut(UploadRequest<'_>) -> UploadReply,
        create: impl FnMut(CreateDefectRequest<'_>) -> CreateDefectReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        // A continuation is pinned to the operation and step below, not a new intent.
        let mut published = Published::load(
            self,
            command.task,
            |version| version.revision == command.expected_revision,
            &mut live,
        )?;
        let record = &published.record;
        let ready = record
            .submission
            .as_ref()
            .filter(|op| {
                op.state == SubmissionState::Ready
                    && op.operation_id == command.operation_id
                    && &op.step == command.expected_step
            })
            .ok_or(StoreError::Conflict)?;
        let (local, mut required) =
            references::checked_draft(record, references::DraftUse::Submit)?;
        if !local && defects::proposals(record).is_empty() {
            return Err(StoreError::Corrupt);
        }
        let (batch, proof) = uploads::resume(
            self,
            record,
            &published.key,
            local,
            published.generation,
            ready,
        )?;
        published.basis = published.revision_basis(&batch)?;
        required.extend(batch.created.iter().copied().map(ResourceRef::Defect));
        references::verify_batch(
            record,
            required,
            batch.confirmed.values().map(|r| r.id),
            || published.before_verification(&mut live),
            verify,
        )?;
        batch.check_lock(self)?;
        let operation = published.advance(
            ready,
            proof,
            next_step(record, batch.first_pending(), batch.created.len()),
            &batch,
            &mut live,
        )?;
        published.drive(operation, batch, live, upload, create, send)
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
        mut create: impl FnMut(CreateDefectRequest<'_>) -> CreateDefectReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let mut pending = batch.take_pending().into_iter();
        while operation.step != SubmissionStep::Conclusion {
            if !self.authorized(live()) {
                return self.settle(operation, SubmissionState::NotSent, None);
            }
            let mut file = pending.next();
            let receipt = if let Some(file) = file.as_mut() {
                match file.send(&self.record.task, &operation, &mut upload) {
                    UploadOutcome::Confirmed(id) => StepReceipt::Upload(file, id),
                    UploadOutcome::NotSent => {
                        return self.settle(operation, SubmissionState::NotSent, None);
                    }
                    UploadOutcome::Rejected => {
                        return self.settle(operation, SubmissionState::Rejected, None);
                    }
                    UploadOutcome::Unknown => {
                        return self.settle(operation, SubmissionState::Unknown, None);
                    }
                }
            } else {
                match defects::create(&self.record, &operation, &batch.created, &mut create) {
                    Ok(id) => StepReceipt::Defect {
                        ordinal: batch.created.len(),
                        id,
                    },
                    Err(state) => return self.settle(operation, state, None),
                }
            };
            let proof = batch.confirm(&operation, receipt)?;
            let ready = self.settle(operation, SubmissionState::Ready, Some((receipt, proof)))?;
            batch.check_lock(self.store)?;
            operation = match self.advance(
                &ready,
                proof,
                next_step(
                    &self.record,
                    pending.as_slice().first(),
                    batch.created.len(),
                ),
                &batch,
                &mut live,
            ) {
                // Losing the claim before acquiring a successor leaves the already
                // confirmed upload or creation at its Ready boundary.
                Err(StoreError::InvalidClaim) => return Ok(ready),
                result => result?,
            };
        }

        // Consume the single parsed copy, not the persisted draft or the live output.
        let mut delivery = self.record.draft.take().ok_or(StoreError::NotFound)?;
        if !batch.confirmed.is_empty() {
            resolve_fields(&mut delivery, batch.confirmed)?;
        }
        defects::resolve(&mut delivery, &batch.created)?;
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

fn next_step(
    record: &DeliveryRecord,
    pending: Option<&PreparedUpload>,
    created: usize,
) -> SubmissionStep {
    match pending {
        Some(file) => SubmissionStep::Upload {
            field: file.field().to_owned(),
        },
        None if created < defects::proposals(record).len() => {
            SubmissionStep::CreateDefect { ordinal: created }
        }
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
    generation: u64,
    confirmed: bool,
    manual: Option<Anchor>,
    basis: Option<RevisionBasis>,
}

impl<'a> Published<'a> {
    fn load(
        store: &'a DeliveryStore,
        task: &DeliveryTask,
        matches_version: impl FnOnce(DeliveryVersion) -> bool,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Self, StoreError> {
        task.validate()?;
        store::check_root(&store.root)?;
        let owner = &task.owner;
        let (record, state) = store
            .load_detail(
                owner,
                &task.remote_task_id,
                SUBMISSION_DETAIL_SQL,
                |row, _| {
                    Ok(
                        confirmation::read_state(row).and_then(|(generation, confirmed)| {
                            let manual = super::super::revision_proof(row)?
                                .map(|proof| Anchor::read(row, Some(proof)))
                                .transpose()?;
                            Ok((generation, confirmed, manual))
                        }),
                    )
                },
            )?
            .ok_or(StoreError::NotFound)?;
        if record.task != *task {
            return Err(StoreError::InvalidClaim);
        }
        if !matches_version(record.version()) {
            return Err(StoreError::Conflict);
        }
        if !record.source.validate(owner) {
            return Err(StoreError::InvalidSource);
        }
        let (generation, confirmed, manual) = state?;
        confirmation::validate_submission(&record, generation, confirmed)?;
        let published = Self {
            store,
            generation,
            confirmed,
            manual,
            basis: None,
            key: store::key(owner, &task.remote_task_id)?,
            scope: operation_scope(owner)?,
            binding: store::encode(task)?,
            source: store::encode(&record.source)?,
            record,
        };
        if !published.authorized(live()) {
            return Err(StoreError::InvalidClaim);
        }
        if published.record.is_editing() {
            return Err(StoreError::Conflict);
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

    fn revision_basis(&self, batch: &Batch) -> Result<Option<RevisionBasis>, StoreError> {
        self.manual
            .as_ref()
            .map(|anchor| {
                RevisionBasis::for_batch(
                    self.store,
                    &self.key,
                    &self.record,
                    self.generation,
                    anchor,
                    batch,
                )
            })
            .transpose()
    }

    /// Preflight may have outlived the claim, confirmation or original step.
    /// Check one read snapshot and release it before the external lookup. Only
    /// the admission writer can return an operation won by another submitter.
    fn before_verification(
        &self,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<(), StoreError> {
        let mut db = self.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
        if self.check(&tx, live)? != self.record.submission {
            return Err(StoreError::Conflict);
        }
        if let Some(basis) = &self.basis {
            basis.recheck(&tx, &self.key, self.record.revision)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// A published revision is immutable. Recheck its binding and publication
    /// marker without re-reading the body or any files.
    fn check(
        &self,
        tx: &Transaction<'_>,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Option<Submission>, StoreError> {
        let record = &self.record;
        let proof = tx.query_row(
            "SELECT manual_only, revision_proof FROM deliveries WHERE task_key=?1 AND revision=?2
             AND task=?3 AND source=?4 AND output_schema IS ?5 AND result IS NOT NULL
             AND confirmation_generation=?6 AND defects_confirmed=?7 AND edit_generation=?8",
            params![
                self.key,
                record.revision,
                self.binding,
                self.source,
                record.output_schema,
                self.generation,
                self.confirmed,
                record.edit_generation,
            ],
            |row| Ok(super::super::revision_proof(row)),
        ).optional()?.ok_or(StoreError::Conflict)??;
        if proof != self.manual.as_ref().and_then(|anchor| anchor.proof) {
            return Err(StoreError::Corrupt);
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
        // No current creation is legal before the first intent. Only a verified
        // manual revision can carry older creations forward as locked references.
        if self.record.manual_only {
            if mode != SubmissionMode::Explicit {
                return Err(StoreError::ManualSubmissionRequired);
            }
            self.basis.as_ref().ok_or(StoreError::Corrupt)?.recheck(
                tx,
                &self.key,
                self.record.revision,
            )?;
        } else if defects::has_created(tx, &self.key)? {
            return Err(StoreError::Corrupt);
        }
        let operation_id = Uuid::new_v4();
        let revision = self.record.revision;
        if tx.execute(
            "INSERT INTO delivery_operations
                (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at,step_field,step_ordinal)
             VALUES (?1,?2,?3,?4,?5,?6,'intent',?7,?8,?9)",
            params![
                self.key, self.scope, self.record.task.remote_task_id, operation_id.to_string(),
                revision, mode.as_str(), Utc::now().timestamp_millis(), step.field(), step.ordinal(),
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
        batch: &Batch,
        live: impl FnOnce() -> Option<SubmissionAuthority>,
    ) -> Result<Submission, StoreError> {
        let mut db = self.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.check(&tx, live)?.as_ref() != Some(ready) {
            return Err(StoreError::Conflict);
        }
        if self.record.manual_only {
            self.basis
                .as_ref()
                .ok_or(StoreError::Corrupt)?
                .recheck_batch(&tx, &self.key, ready.revision, batch)?;
        } else if self.record.submission.as_ref() == Some(ready) {
            // The original resumed boundary still owns the full prepared file set.
            batch.recheck(&tx, &self.key, ready.revision)?;
        }
        if tx.execute(
            "UPDATE delivery_operations SET state='intent', step_field=?5, step_ordinal=?8, updated_at=?6, ready_proof=NULL
             WHERE task_key=?1 AND revision=?2 AND operation_id=?3 AND step_field IS ?4
               AND state='ready' AND ready_proof=?7 AND step_ordinal IS ?9",
            params![
                self.key, ready.revision, ready.operation_id.to_string(), ready.step.field(),
                next.field(), Utc::now().timestamp_millis(), proof, next.ordinal(), ready.step.ordinal(),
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
        confirmation: Option<(StepReceipt<'_>, ReadyProof)>,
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
