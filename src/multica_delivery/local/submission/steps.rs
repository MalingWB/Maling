//! One linear submission: verify, upload, create defects, conclude; a failed step ends it.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use super::super::{
    CreatedFact, CreatedFacts, DeliveryRecord, DeliveryStore, DeliveryTask, StoreError, settlement,
    store,
};
use super::{
    CreateDefectReply, CreateDefectRequest, EvidenceRef, ResourceRef, Stop, Submission,
    SubmissionAuthority, SubmissionReply, SubmissionRequest, SubmissionState, SubmissionStep,
    UploadReply, UploadRequest, VerificationError, VerificationEvidence, VerificationRequest,
    defects, references,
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
        // Accepted rows intentionally have metadata but no local snapshot. The
        // transaction below still checks the slot again after file I/O.
        if record.submission.state.is_locked() {
            return Err(StoreError::Conflict);
        }
        // Avoid opening up to 100 MiB of attachments for an already stale result.
        // Recheck under the writer as a marker can arrive during preparation.
        if record.stale_after_change {
            return Err(StoreError::NotResubmittable);
        }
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
        // revision whose attachments were just verified. A row that already wrote
        // remotely, lost an answer or was closed is refused under the same writer.
        {
            let mut db = self.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            SubmissionAuthority::authorize(&record, live())?;
            if settlement::check_slot(&tx, &drive.key)? == Some(Stop::StaleAfterChange) {
                return Err(StoreError::NotResubmittable);
            }
            if tx.execute(
                "UPDATE submissions SET state='sending',step='verify',detail=NULL,
                        manually_checked_at=NULL,updated_at=?2
                 WHERE task_key=?1 AND state IN ('none','failed')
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
    /// Acceptance gives up the local copies in the same transaction; their directory
    /// goes once the writer is released.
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
        let retired = {
            let mut db = self.store.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if tx.execute(
                "UPDATE submissions SET state=?2,step=?3,detail=?4,updated_at=?5
                 WHERE task_key=?1 AND state='sending'",
                params![self.key, state.as_str(), encoded, detail_bytes, updated_at],
            )? != 1
            {
                return Err(StoreError::Conflict);
            }
            // Only acceptance makes the remote the holder of the frozen files.
            let retired = if state == SubmissionState::Accepted {
                DeliveryStore::reclaim(&tx, &self.key)?
            } else {
                None
            };
            tx.commit()?;
            retired
        };
        self.store.discard_snapshot(retired.as_deref());
        Ok(Submission {
            state,
            step,
            detail,
            updated_at,
            manually_checked_at: None,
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
        // Ownership of every reference is verified before the first remote write.
        if let Err(error) = references::verify_batch(record, required, verify) {
            return self.halt(error.into(), Some(error.into()));
        }
        let mut uploaded = BTreeMap::new();
        for mut file in pending {
            let attachment = file.attachment().clone();
            self.enter(SubmissionStep::Upload {
                field: attachment.field.clone(),
            })?;
            // Each frozen file is uploaded once per task. A stop after it ends the
            // submission for good; nothing is uploaded again.
            let (id, url) =
                match file.send(self.task, self.revision, self.operation_id, &mut *upload) {
                    Ok(sent) => sent,
                    Err(halt) => return self.halt(halt.0, halt.1),
                };
            self.created(CreatedFact::Upload {
                field: attachment.field.clone(),
                attachment_id: id.to_string(),
                url: url.clone(),
            })?;
            uploaded.insert(
                attachment.field,
                Uploaded {
                    attachment_id: id.to_string(),
                    url,
                },
            );
        }
        // Every frozen file of the report is evidence of each created defect, in the
        // order the manifest lists them and with the link the server gave it.
        let evidence: Vec<EvidenceRef<'_>> = record
            .attachments
            .iter()
            .map(|attachment| {
                let uploaded = uploaded.get(&attachment.field).ok_or(StoreError::Corrupt)?;
                Ok(EvidenceRef {
                    name: &attachment.name,
                    attachment_id: &uploaded.attachment_id,
                    markdown_url: uploaded.url.as_deref(),
                })
            })
            .collect::<Result<_, StoreError>>()?;
        let mut created = Vec::new();
        for (ordinal, proposal) in defects::proposals(record).iter().enumerate() {
            self.enter(SubmissionStep::CreateDefect { ordinal })?;
            // A defect too is created once per task; a stop after it is never retried.
            let id = match defects::create(
                record,
                self.revision,
                self.operation_id,
                ordinal,
                proposal,
                &evidence,
                &mut *create,
            ) {
                Ok(id) => id,
                Err(halt) => return self.halt(halt.0, halt.1),
            };
            self.created(CreatedFact::Defect {
                ordinal,
                title: proposal.title.clone(),
                defect_id: id.to_string(),
            })?;
            created.push(id);
        }
        resolve_attachments(delivery, &evidence)?;
        defects::resolve(delivery, &created)?;
        self.enter(SubmissionStep::Conclusion)?;
        // The manifest order is the attachment order: field files by field name, then
        // the standalone files. Whether to send the list is the gateway's decision.
        let attachment_ids = evidence
            .iter()
            .map(|file| file.attachment_id.to_owned())
            .collect();
        let stop = match send(SubmissionRequest {
            task: self.task,
            revision: self.revision,
            operation_id: self.operation_id,
            delivery,
            attachment_ids,
        }) {
            SubmissionReply::Accepted => return self.settle(SubmissionState::Accepted, None),
            SubmissionReply::Rejected => Stop::SendRejected {
                http: None,
                server_code: None,
            },
            SubmissionReply::ConclusionRejected { http, server_code } => Stop::SendRejected {
                http: Some(http),
                server_code: server_code.map(str::to_owned),
            },
            SubmissionReply::Unknown => Stop::SendUnknown,
        };
        self.halt(stop, None)
    }
}

impl DeliveryStore {
    /// The accepted conclusion bound the frozen files to the node. The row keeps their
    /// metadata for display and gives up its snapshot and its share of the quota.
    /// Nothing is read from disk: a snapshot that was never there reclaims nothing.
    /// Runs inside the caller's transaction; the directory goes once the writer is released.
    pub(in crate::multica_delivery::local) fn reclaim(
        tx: &rusqlite::Transaction<'_>,
        key: &[u8],
    ) -> Result<Option<String>, StoreError> {
        let (snapshot, bytes): (Option<String>, u64) = tx
            .query_row(
                "SELECT snapshot_id, attachment_bytes FROM deliveries WHERE task_key=?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(StoreError::Corrupt)?;
        if bytes > 0
            && tx.execute(
                "UPDATE quota SET used=used-?1 WHERE used>=?1",
                params![bytes],
            )? != 1
        {
            return Err(StoreError::Corrupt);
        }
        tx.execute(
            "UPDATE deliveries SET snapshot_id=NULL, attachment_bytes=0 WHERE task_key=?1",
            params![key],
        )?;
        Ok(snapshot)
    }
}

/// One frozen file as the remote holds it after this submission's upload step.
struct Uploaded {
    attachment_id: String,
    url: Option<String>,
}

/// The conclusion names each frozen attachment by the ID of its upload.
fn resolve_attachments(draft: &mut Delivery, files: &[EvidenceRef<'_>]) -> Result<(), StoreError> {
    let (Delivery::Pass { fields, .. } | Delivery::Fail { fields, .. }) = draft else {
        return Ok(());
    };
    // Several output fields may reference the same file of this one frozen manifest.
    for value in fields.values_mut() {
        if let FieldValue::File(name) = value {
            let file = files
                .iter()
                .find(|entry| entry.name == name.as_str())
                .ok_or(StoreError::Corrupt)?;
            *value = FieldValue::Text(file.attachment_id.to_owned());
        }
    }
    Ok(())
}
