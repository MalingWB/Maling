//! One linear submission: verify, upload, create defects, conclude; a failed step ends it.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{TransactionBehavior, params};
use uuid::Uuid;

use super::super::{
    CreatedFact, CreatedFacts, DeliveryRecord, DeliveryStore, DeliveryTask, StoreError, store,
};
use super::{
    CreateDefectReply, CreateDefectRequest, ResourceRef, Stop, Submission, SubmissionAuthority,
    SubmissionReply, SubmissionRequest, SubmissionState, SubmissionStep, UploadReply,
    UploadRequest, VerificationError, VerificationEvidence, VerificationRequest, defects,
    references,
    uploads::{self, PreparedUpload},
};
use crate::multica_delivery::{Delivery, FieldValue};

impl DeliveryStore {
    /// Backend only. `live` is a short local lookup checked once under the writer before
    /// any transport; all file I/O, verification and sends run outside store locks.
    /// Acceptance, refusal and unknown outcomes return the settled row; a stop before
    /// any transport is recorded first and then returned as an error.
    pub fn submit(
        &self,
        task: &DeliveryTask,
        expected_revision: u64,
        mut live: impl FnMut() -> Option<SubmissionAuthority>,
        verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
        mut upload: impl FnMut(UploadRequest<'_>) -> UploadReply,
        mut create: impl FnMut(CreateDefectRequest<'_>) -> CreateDefectReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        let record = self.current(task, expected_revision)?;
        let mut delivery = record.draft.clone().ok_or(StoreError::NotFound)?;
        let (local, required) = references::checked_draft(&record)?;
        let files = match &record.snapshot_id {
            Some(id) => uploads::prepare(&self.root, id, &record.manifest)?,
            None => Vec::new(),
        };
        if local != !files.is_empty() {
            return Err(StoreError::Corrupt);
        }
        let key = store::key(&task.owner, &task.remote_task_id)?;
        let mut drive = Drive {
            store: self,
            key,
            task,
            revision: expected_revision,
            operation_id: Uuid::new_v4(),
            created: record.created.clone(),
            step: SubmissionStep::Verify,
        };
        // Claim the task's single submission slot before any transport, and only for the
        // revision whose attachments were just verified.
        {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            SubmissionAuthority::authorize(&record, live())?;
            if tx.execute(
                "UPDATE submissions SET state='sending',step='verify',detail=NULL,
                        manually_checked_at=NULL,note=NULL,updated_at=?2
                 WHERE task_key=?1 AND state IN ('none','failed','unknown')
                   AND (SELECT revision FROM deliveries WHERE task_key=?1)=?3",
                params![
                    drive.key,
                    chrono::Utc::now().timestamp_millis(),
                    expected_revision,
                ],
            )? != 1
            {
                return Err(StoreError::Conflict);
            }
            // Proposals are created only after the user confirmed this very revision;
            // a refusal here rolls the claim back.
            if !defects::proposals(&record).is_empty()
                && tx.query_row(
                    "SELECT confirmed_revision FROM deliveries WHERE task_key=?1 AND revision=?2",
                    params![drive.key, expected_revision],
                    |row| row.get::<_, Option<u64>>(0),
                )? != Some(expected_revision)
            {
                return Err(StoreError::ConfirmationRequired);
            }
            tx.commit()?;
        }
        drive.run(
            &record,
            &mut delivery,
            files,
            required,
            verify,
            &mut upload,
            &mut create,
            send,
        )
    }
}

/// One execution of a submission, pinned to the revision it claimed.
struct Drive<'a> {
    store: &'a DeliveryStore,
    key: Vec<u8>,
    task: &'a DeliveryTask,
    revision: u64,
    /// Relates the transport requests of this call only; it is never stored.
    operation_id: Uuid,
    created: CreatedFacts,
    step: SubmissionStep,
}

impl Drive<'_> {
    /// Record the step whose transport is about to be entered. One single-row write.
    fn enter(&mut self, step: SubmissionStep) -> Result<(), StoreError> {
        self.store.connection()?.execute(
            "UPDATE submissions SET step=?2 WHERE task_key=?1",
            params![self.key, step.encode()],
        )?;
        self.step = step;
        Ok(())
    }

    /// Append the fact of a step that took effect remotely. One single-row write.
    fn created(&mut self, fact: CreatedFact) -> Result<(), StoreError> {
        self.created.0.push(fact);
        self.store.connection()?.execute(
            "UPDATE deliveries SET created=?2 WHERE task_key=?1",
            params![self.key, store::encode(&self.created)?],
        )?;
        Ok(())
    }

    /// The last write of a submission. Nothing else may leave the `sending` state.
    fn settle(
        &mut self,
        state: SubmissionState,
        detail: Option<Stop>,
    ) -> Result<Submission, StoreError> {
        // An accepted submission has no step left to show.
        let step = (state != SubmissionState::Accepted).then(|| self.step.clone());
        let updated_at = chrono::Utc::now().timestamp_millis();
        let encoded = step.as_ref().map(SubmissionStep::encode);
        let detail_bytes = detail.as_ref().map(store::encode).transpose()?;
        if self.store.connection()?.execute(
            "UPDATE submissions SET state=?2,step=?3,detail=?4,updated_at=?5
             WHERE task_key=?1 AND state='sending'",
            params![self.key, state.as_str(), encoded, detail_bytes, updated_at],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        Ok(Submission {
            state,
            step,
            detail,
            updated_at,
            manually_checked_at: None,
            note: None,
        })
    }

    /// End where a step stopped; a local failure is recorded and still returned.
    fn halt(&mut self, stop: Stop, local: Option<StoreError>) -> Result<Submission, StoreError> {
        let state = if stop.is_unknown() {
            SubmissionState::Unknown
        } else {
            SubmissionState::Failed
        };
        let submission = self.settle(state, Some(stop))?;
        match local {
            Some(error) => Err(error),
            None => Ok(submission),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        record: &DeliveryRecord,
        delivery: &mut Delivery,
        pending: Vec<PreparedUpload>,
        required: BTreeSet<ResourceRef>,
        verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
        upload: &mut impl FnMut(UploadRequest<'_>) -> UploadReply,
        create: &mut impl FnMut(CreateDefectRequest<'_>) -> CreateDefectReply,
        send: impl FnOnce(SubmissionRequest<'_>) -> SubmissionReply,
    ) -> Result<Submission, StoreError> {
        // Attachments an earlier submission already uploaded are referenced again.
        let reused = pending
            .iter()
            .filter_map(|file| self.created.upload(&file.attachment().field));
        // Ownership of every reference is verified before the first remote write.
        if let Err(error) = references::verify_batch(record, required, reused, verify) {
            return self.halt(error.into(), Some(error.into()));
        }
        let mut uploaded = BTreeMap::new();
        for mut file in pending {
            let attachment = file.attachment().clone();
            let field = attachment.field.clone();
            // A fact of this field skips the upload: a save never changes a frozen file.
            let id = match self.created.upload(&field) {
                Some(id) => id,
                None => {
                    self.enter(SubmissionStep::Upload {
                        field: field.clone(),
                    })?;
                    match file.send(self.task, self.revision, self.operation_id, &mut *upload) {
                        Ok(id) => {
                            self.created(CreatedFact::Upload {
                                field,
                                attachment_id: id.to_string(),
                            })?;
                            id
                        }
                        Err(halt) => return self.halt(halt.0, halt.1),
                    }
                }
            };
            uploaded.insert(attachment.field, id);
        }
        let mut created = Vec::new();
        for (ordinal, proposal) in defects::proposals(record).iter().enumerate() {
            // A fact of this position with an unchanged title skips the creation.
            let id = match self.created.defect(ordinal, &proposal.title) {
                Some(id) => id,
                None => {
                    self.enter(SubmissionStep::CreateDefect { ordinal })?;
                    match defects::create(
                        record,
                        self.revision,
                        self.operation_id,
                        ordinal,
                        proposal,
                        &mut *create,
                    ) {
                        Ok(id) => {
                            self.created(CreatedFact::Defect {
                                ordinal,
                                title: proposal.title.clone(),
                                defect_id: id.to_string(),
                            })?;
                            id
                        }
                        Err(halt) => return self.halt(halt.0, halt.1),
                    }
                }
            };
            created.push(id);
        }
        resolve_attachments(delivery, &uploaded)?;
        defects::resolve(delivery, &created)?;
        self.enter(SubmissionStep::Conclusion)?;
        let stop = match send(SubmissionRequest {
            task: self.task,
            revision: self.revision,
            operation_id: self.operation_id,
            delivery,
        }) {
            SubmissionReply::Accepted => return self.settle(SubmissionState::Accepted, None),
            SubmissionReply::Rejected => Stop::SendRejected,
            SubmissionReply::Unknown => Stop::SendUnknown,
        };
        self.halt(stop, None)
    }
}

/// The conclusion names each frozen attachment by the ID of its upload.
fn resolve_attachments(
    draft: &mut Delivery,
    uploaded: &BTreeMap<String, Uuid>,
) -> Result<(), StoreError> {
    // A block carries no completion fields, so it names no attachment.
    let (Delivery::Pass { fields, .. } | Delivery::Fail { fields, .. }) = draft else {
        return Ok(());
    };
    for (field, value) in fields {
        if matches!(value, FieldValue::File(_) | FieldValue::Material(_)) {
            *value = FieldValue::Text(uploaded.get(field).ok_or(StoreError::Corrupt)?.to_string());
        }
    }
    Ok(())
}
