//! Read-only evidence for one proposed submission, never permission to send.

use std::collections::BTreeSet;

use uuid::Uuid;

use super::super::{DeliveryRecord, DeliveryTask, FileError, StoreError, checked_schema};
use crate::multica_delivery::{BlockCategory, Delivery, schema::AttachmentRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceRef {
    Attachment(Uuid),
    Defect(Uuid),
    BlockingIssue(Uuid),
}

pub struct VerificationRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub references: &'a BTreeSet<ResourceRef>,
}

pub struct VerificationEvidence {
    pub task: DeliveryTask,
    pub revision: u64,
    pub bindings: Vec<ResourceBinding>,
}

pub struct ResourceBinding {
    pub reference: ResourceRef,
    /// Actual owner of the attachment or defect, or the Issue blocked by BlockingIssue.
    pub issue_id: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum VerificationError {
    #[error("delivery.verification.unavailable")]
    Unavailable,
    #[error("delivery.verification.unverified")]
    Unverified,
}

impl VerificationEvidence {
    fn check(
        self,
        task: &DeliveryTask,
        revision: u64,
        mut required: BTreeSet<ResourceRef>,
    ) -> Result<(), VerificationError> {
        if self.task != *task || self.revision != revision || self.bindings.len() != required.len()
        {
            return Err(VerificationError::Unverified);
        }
        // With equal counts, removing each typed reference exactly once proves coverage.
        for binding in self.bindings {
            if Some(binding.issue_id.as_str()) != task.owner.issue_id.as_deref()
                || !required.remove(&binding.reference)
            {
                return Err(VerificationError::Unverified);
            }
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum DraftUse {
    Observe,
    Submit,
    ReviewDefects,
}

// A claim may carry an opaque Issue ID. When it is a UUID, compare identities
// rather than spellings, both during authoring and before requesting evidence.
pub(super) fn blocks_self(task: &DeliveryTask, id: Uuid) -> bool {
    task.owner
        .issue_id
        .as_deref()
        .is_some_and(|issue| Uuid::try_parse(issue).is_ok_and(|issue| issue == id))
}

pub(super) fn checked_draft(
    record: &DeliveryRecord,
    purpose: DraftUse,
) -> Result<(bool, BTreeSet<ResourceRef>), StoreError> {
    let draft = record.draft.as_ref().ok_or(StoreError::NotFound)?;
    let observe_only = purpose == DraftUse::Observe;
    let schema = checked_schema(record.output_schema.as_deref())?;
    let mut required = BTreeSet::new();
    let mut local = false;
    schema
        .validate_with_attachments(draft, |attachment| match attachment {
            AttachmentRef::Local => local = true,
            AttachmentRef::Existing(id) => {
                if !observe_only {
                    required.insert(ResourceRef::Attachment(id));
                }
            }
        })
        .map_err(FileError::Schema)?;
    // Submission separately requires a confirmed ticket before preparing any resources.
    if purpose == DraftUse::ReviewDefects && super::defects::proposals(record).is_empty() {
        return Err(StoreError::UnsupportedSubmission);
    }
    if observe_only {
        // A read-only preview still needs to check whether a manifest is required.
        return Ok((local, required));
    }
    match draft {
        Delivery::Fail { bug_ids, .. } => {
            required.extend(bug_ids.iter().copied().map(ResourceRef::Defect));
        }
        Delivery::Blocked {
            category: BlockCategory::Issue(id),
            ..
        } => {
            if blocks_self(&record.task, *id) {
                return Err(VerificationError::Unverified.into());
            }
            required.insert(ResourceRef::BlockingIssue(*id));
        }
        Delivery::Pass { .. } | Delivery::Blocked { .. } => {}
    }
    Ok((local, required))
}

pub(super) fn verify_batch(
    record: &DeliveryRecord,
    mut required: BTreeSet<ResourceRef>,
    reused: impl Iterator<Item = Uuid>,
    authorize: impl FnOnce() -> Result<(), StoreError>,
    verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
) -> Result<(), StoreError> {
    // Content identity proves reuse is possible, not that the Issue still owns it.
    required.extend(reused.map(ResourceRef::Attachment));
    if required.is_empty() {
        return Ok(());
    }
    authorize()?;
    let evidence = verify(VerificationRequest {
        task: &record.task,
        revision: record.revision,
        references: &required,
    })?;
    evidence.check(&record.task, record.revision, required)?;
    Ok(())
}
