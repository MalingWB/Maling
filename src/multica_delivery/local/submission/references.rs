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

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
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

// An opaque Issue ID is compared by UUID identity when parseable, never by spelling.
pub(super) fn blocks_self(task: &DeliveryTask, id: Uuid) -> bool {
    task.owner
        .issue_id
        .as_deref()
        .is_some_and(|issue| Uuid::try_parse(issue).is_ok_and(|issue| issue == id))
}

/// Validate against the schema; returns whether it has local attachments and the references to verify.
pub(super) fn checked_draft(
    record: &DeliveryRecord,
) -> Result<(bool, BTreeSet<ResourceRef>), StoreError> {
    let draft = record.draft.as_ref().ok_or(StoreError::NotFound)?;
    let schema = checked_schema(record.output_schema.as_deref())?;
    let mut required = BTreeSet::new();
    // E1 permits a file-only conclusion even when the node defines no fields.
    let mut local = !record.files.is_empty();
    schema
        .validate_with_attachments(draft, |attachment| match attachment {
            AttachmentRef::Local => local = true,
            AttachmentRef::Existing(id) => {
                required.insert(ResourceRef::Attachment(id));
            }
        })
        .map_err(FileError::Schema)?;
    match draft {
        Delivery::Fail { bug_ids, .. } => {
            required.extend(bug_ids.iter().copied().map(ResourceRef::Defect));
        }
        Delivery::Blocked {
            category: BlockCategory::Issue(id),
            ..
        } => {
            if blocks_self(&record.task, *id) {
                return Err(StoreError::Verification(VerificationError::Unverified));
            }
            required.insert(ResourceRef::BlockingIssue(*id));
        }
        Delivery::Pass { .. } | Delivery::Blocked { .. } => {}
    }
    Ok((local, required))
}

/// Every reference is verified before any remote write. Nothing of an earlier
/// submission is verified here: a row that wrote remotely is never submitted again.
pub(super) fn verify_batch(
    record: &DeliveryRecord,
    required: BTreeSet<ResourceRef>,
    verify: impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>,
) -> Result<(), VerificationError> {
    if required.is_empty() {
        return Ok(());
    }
    let evidence = verify(VerificationRequest {
        task: &record.task,
        revision: record.revision,
        references: &required,
    })?;
    evidence.check(&record.task, record.revision, required)
}
