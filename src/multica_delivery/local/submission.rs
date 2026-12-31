//! One submission row per task. It records what happened; it never authorizes a send.

use rusqlite::Row;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    DeliveryRecord, DeliverySource, DeliveryTask, FileError, RemoteRetryOwner, StoreError, store,
    valid_key,
};
use crate::multica_delivery::{Delivery, MAX_NEW_DEFECTS};

mod defects;
pub use defects::{CreateDefectReply, CreateDefectRequest, DefectConfirmation, EvidenceRef};
pub(in crate::multica_delivery::local) mod pending;
pub use pending::*;
mod references;
pub use references::*;
mod steps;
mod uploads;
pub use uploads::{UploadConfirmation, UploadReply, UploadRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionState {
    /// No submission is in progress for the current draft.
    None,
    /// A submission of this process is between its first step and its settlement.
    Sending,
    /// Terminal: the conclusion was accepted. The draft can no longer change.
    Accepted,
    /// The submission did not complete. The user handles the cause and retries.
    Failed,
    /// A step may or may not have taken effect remotely. Never replayed automatically.
    Unknown,
}

impl SubmissionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Sending => "sending",
            Self::Accepted => "accepted",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "sending" => Some(Self::Sending),
            "accepted" => Some(Self::Accepted),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// Neither a new draft nor another submission may replace it.
    pub(super) fn is_locked(self) -> bool {
        matches!(self, Self::Sending | Self::Accepted)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionStep {
    Verify,
    Upload { field: String },
    CreateDefect { ordinal: usize },
    Conclusion,
}

impl SubmissionStep {
    fn encode(&self) -> String {
        match self {
            Self::Verify => "verify".into(),
            Self::Upload { field } => format!("upload:{field}"),
            Self::CreateDefect { ordinal } => format!("create_defect:{ordinal}"),
            Self::Conclusion => "conclusion".into(),
        }
    }

    fn decode(value: &str) -> Option<Self> {
        if let Some(field) = value.strip_prefix("upload:") {
            return valid_key(field).then(|| Self::Upload {
                field: field.to_owned(),
            });
        }
        if let Some(ordinal) = value.strip_prefix("create_defect:") {
            return ordinal
                .parse::<usize>()
                .ok()
                .filter(|ordinal| *ordinal < MAX_NEW_DEFECTS)
                .map(|ordinal| Self::CreateDefect { ordinal });
        }
        match value {
            "verify" => Some(Self::Verify),
            "conclusion" => Some(Self::Conclusion),
            _ => None,
        }
    }
}

/// The remote's answer to the conclusion of one submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionReply {
    Accepted,
    /// A generic refusal without a classified conclusion response.
    Rejected,
    /// The conclusion endpoint rejected the payload (400/422) or reported a conflict (409).
    ConclusionRejected {
        http: u16,
        server_code: Option<&'static str>,
    },
    Unknown,
}

/// Why a submission is not accepted: `{"code": ..., ...parameters}` naming the stopped step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code")]
pub enum Stop {
    #[serde(rename = "delivery.stale_after_change")]
    StaleAfterChange,
    #[serde(rename = "delivery.interrupted")]
    Interrupted,
    #[serde(rename = "delivery.verification.unavailable")]
    VerificationUnavailable,
    #[serde(rename = "delivery.verification.unverified")]
    VerificationUnverified,
    #[serde(rename = "delivery.upload_rejected")]
    UploadRejected { field: String },
    #[serde(rename = "delivery.upload_unknown")]
    UploadUnknown { field: String },
    #[serde(rename = "delivery.create_defect_rejected")]
    CreateDefectRejected { ordinal: usize },
    #[serde(rename = "delivery.create_defect_unknown")]
    CreateDefectUnknown { ordinal: usize },
    #[serde(rename = "delivery.send_rejected")]
    SendRejected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        http: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_code: Option<String>,
    },
    #[serde(rename = "delivery.send_unknown")]
    SendUnknown,
    /// A frozen attachment could not be read before its upload; `reason` is the file error code.
    #[serde(rename = "delivery_file")]
    File { reason: String },
    /// The task was released with a summary after its conclusion could not be
    /// confirmed. Nothing is sent for this row again.
    #[serde(rename = "delivery.released")]
    Released,
    /// The remote ended this task without the conclusion; nothing is sent for it again.
    #[serde(rename = "delivery.remote_ended")]
    RemoteEnded,
}

impl Stop {
    pub fn code(&self) -> &'static str {
        match self {
            Self::StaleAfterChange => "delivery.stale_after_change",
            Self::Interrupted => "delivery.interrupted",
            Self::VerificationUnavailable => "delivery.verification.unavailable",
            Self::VerificationUnverified => "delivery.verification.unverified",
            Self::UploadRejected { .. } => "delivery.upload_rejected",
            Self::UploadUnknown { .. } => "delivery.upload_unknown",
            Self::CreateDefectRejected { .. } => "delivery.create_defect_rejected",
            Self::CreateDefectUnknown { .. } => "delivery.create_defect_unknown",
            Self::SendRejected { .. } => "delivery.send_rejected",
            Self::SendUnknown => "delivery.send_unknown",
            Self::File { .. } => "delivery_file",
            Self::Released => "delivery.released",
            Self::RemoteEnded => "delivery.remote_ended",
        }
    }

    pub(super) fn settled(&self) -> bool {
        matches!(self, Self::Released | Self::RemoteEnded)
    }

    /// The remote may already hold the effect of the step that stopped.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Interrupted | Self::SendUnknown)
            || matches!(
                self,
                Self::UploadUnknown { .. } | Self::CreateDefectUnknown { .. }
            )
    }
}

impl From<VerificationError> for Stop {
    fn from(error: VerificationError) -> Self {
        match error {
            VerificationError::Unavailable => Self::VerificationUnavailable,
            VerificationError::Unverified => Self::VerificationUnverified,
        }
    }
}

/// The submission row of one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub state: SubmissionState,
    /// Where a failed or unknown submission stopped. Display only.
    pub step: Option<SubmissionStep>,
    pub detail: Option<Stop>,
    pub updated_at: i64,
    /// A pending item the user acknowledged locally. The draft and the remote are untouched.
    pub manually_checked_at: Option<i64>,
}

impl Submission {
    /// Record eligibility only. Callers still need an idle task and a live claim.
    pub fn resubmittable(&self, has_created: bool) -> bool {
        !self.stale_after_change()
            && super::settlement::replaceable(self.state, self.detail.as_ref(), has_created)
    }

    pub(super) fn stale_after_change(&self) -> bool {
        self.detail == Some(Stop::StaleAfterChange)
    }

    pub(super) fn settled(&self) -> bool {
        self.detail.as_ref().is_some_and(Stop::settled)
    }

    pub(super) fn read(row: &Row<'_>) -> Result<Self, StoreError> {
        let corrupt = |_| StoreError::Corrupt;
        let state: String = row.get("state").map_err(corrupt)?;
        let step: Option<String> = row.get("step").map_err(corrupt)?;
        let detail: Option<Vec<u8>> = row.get("detail").map_err(corrupt)?;
        Ok(Self {
            state: SubmissionState::parse(&state).ok_or(StoreError::Corrupt)?,
            step: step
                .as_deref()
                .map(|text| SubmissionStep::decode(text).ok_or(StoreError::Corrupt))
                .transpose()?,
            detail: detail.as_deref().map(store::decode).transpose()?,
            updated_at: row.get("updated_at").map_err(corrupt)?,
            manually_checked_at: row.get("manually_checked_at").map_err(corrupt)?,
        })
    }
}

/// Backend view pinned to one claim lifetime, never from the UI or draft. None on a lost
/// or replaced claim, unconfirmed author or completion, or a newer turn (even queued).
#[derive(Clone)]
pub struct SubmissionAuthority {
    pub task: DeliveryTask,
    pub source: DeliverySource,
    pub output_schema: Option<Vec<u8>>,
    pub start_confirmed: bool,
}

impl SubmissionAuthority {
    fn authorize(record: &DeliveryRecord, authority: Option<Self>) -> Result<(), StoreError> {
        authority
            .filter(|a| {
                a.start_confirmed
                    && a.task == record.task
                    && a.source == record.source
                    && a.output_schema == record.output_schema
            })
            .is_some()
            .then_some(())
            .ok_or(StoreError::InvalidClaim)
    }
}

pub struct SubmissionRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub delivery: &'a Delivery,
    /// Every attachment of the draft, by upload ID: the files its fields name, by
    /// field name, then its standalone files in manifest order. The gateway sends
    /// them only when the server echoed the capability that takes a file list.
    pub attachment_ids: Vec<String>,
}

/// Metadata of one frozen attachment of the published draft. Payloads are opened separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewAttachment {
    pub field: String,
    pub name: String,
    pub bytes: u64,
}

/// Something a submission created remotely. Once the row holds one it is never
/// submitted again: nothing is replayed, and the facts are what a person checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CreatedFact {
    /// A frozen file, by its slot, that is already an attachment. `url` is the link
    /// the server returned for it, when its reply carried one.
    Upload {
        field: String,
        attachment_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Defect {
        ordinal: usize,
        title: String,
        defect_id: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedFacts(pub Vec<CreatedFact>);

pub(super) fn operation_scope(owner: &RemoteRetryOwner) -> Result<Vec<u8>, StoreError> {
    pending::scope_key(&owner.origin, &owner.workspace_id, &owner.runtime_id)
}

/// A transport call that did not confirm: the stop to record and any local error to return.
pub(super) struct Halt(pub Stop, pub Option<StoreError>);

impl Halt {
    /// A frozen attachment could not be read, so the transport was never entered.
    pub(super) fn local(error: FileError) -> Self {
        Self(
            Stop::File {
                reason: error.to_string(),
            },
            Some(StoreError::File(error)),
        )
    }
}
