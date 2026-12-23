//! Read-only local pending delivery listing and draft review. An opaque cursor
//! or a query identity never confers authority.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::multica_delivery::local::{
    DeliveryStore, PendingCategory, PendingCursor, PendingDraftCommand, PendingDraftReview,
    PendingScope, ReviewAttachment, StoreError, Submission, SubmissionMode, SubmissionState,
    SubmissionStep,
};
use gold_band::multica_delivery::{
    BlockCategory, DefectSeverity, Delivery, FieldValue, FoundStage, MAX_NEW_DEFECTS, NewDefect,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use super::{Access, MulticaError, bridge, with_registration};
use crate::commands::{CommandErrorVm, CommandResult};
use crate::state::DesktopState;

const MAX_REVIEW_BUG_IDS: usize = 50;
const MAX_STEP_FIELD_BYTES: usize = 65_536;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalPendingQuery {
    pub workspace_id: String,
    pub binding_generation: u64,
    pub category: String,
    pub cursor: Option<String>,
    pub registration_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalPendingPageVm {
    workspace_id: String,
    binding_generation: u64,
    runtime_id: String,
    registration_id: String,
    category: &'static str,
    items: Vec<LocalPendingItemVm>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LocalPendingItemVm {
    Submission {
        #[serde(rename = "remoteTaskId")]
        remote_task_id: String,
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "updatedAt")]
        updated_at: i64,
        revision: u64,
        mode: &'static str,
        state: &'static str,
        step: &'static str,
        #[serde(rename = "field", skip_serializing_if = "Option::is_none")]
        field: Option<String>,
        #[serde(rename = "ordinal", skip_serializing_if = "Option::is_none")]
        ordinal: Option<u64>,
    },
    Corrupt {
        #[serde(rename = "remoteTaskId")]
        remote_task_id: String,
        #[serde(rename = "updatedAt")]
        updated_at: i64,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalPendingDraftQuery {
    pub workspace_id: String,
    pub binding_generation: u64,
    pub registration_id: Option<String>,
    pub remote_task_id: String,
    pub operation_id: String,
    pub revision: u64,
    pub step: String,
    pub field: Option<String>,
    pub ordinal: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalPendingDraftVm {
    remote_task_id: String,
    revision: u64,
    edit_generation: u64,
    manual_only: bool,
    operation: PendingOperationVm,
    conclusion: &'static str,
    fields: Vec<PendingFieldVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_issue_id: Option<String>,
    attachments: Vec<PendingAttachmentVm>,
    defects: Vec<PendingDefectVm>,
    bug_ids: Vec<String>,
    bug_id_count: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingOperationVm {
    operation_id: String,
    revision: u64,
    mode: &'static str,
    state: &'static str,
    step: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ordinal: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingFieldVm {
    pub(crate) key: String,
    pub(crate) kind: &'static str,
    pub(crate) value: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingAttachmentVm {
    pub(crate) field: String,
    pub(crate) name: String,
    pub(crate) bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingDefectVm {
    pub(crate) ordinal: u64,
    pub(crate) title: String,
    pub(crate) severity: &'static str,
    pub(crate) found_stage: &'static str,
}

/// Shared projection of one published draft, reused by pending and explicit
/// local delivery review/submission views so the mappings never diverge.
pub(crate) struct DraftParts {
    pub(crate) conclusion: &'static str,
    pub(crate) fields: Vec<PendingFieldVm>,
    pub(crate) reason: Option<String>,
    pub(crate) note: Option<String>,
    pub(crate) block_category: Option<&'static str>,
    pub(crate) block_issue_id: Option<String>,
    pub(crate) defects: Vec<PendingDefectVm>,
    pub(crate) bug_ids: Vec<String>,
    pub(crate) bug_id_count: u64,
}

pub(crate) fn ipc_error(error: MulticaError) -> CommandErrorVm {
    CommandErrorVm::new(error.code(), serde_json::json!({}))
}

pub(crate) fn conflict() -> CommandErrorVm {
    CommandErrorVm::new("delivery.conflict", serde_json::json!({}))
}

pub(crate) fn invalid_request() -> CommandErrorVm {
    CommandErrorVm::new("delivery.invalid_request", serde_json::json!({}))
}

fn store_error(error: StoreError) -> CommandErrorVm {
    match error {
        StoreError::InvalidClaim => ipc_error(MulticaError::RuntimeOffline),
        StoreError::Conflict | StoreError::NotFound => conflict(),
        error => CommandErrorVm::new(error.to_string(), serde_json::json!({})),
    }
}

/// Structured error projection for explicit local delivery actions. The claim
/// is required by those commands, so InvalidClaim maps to authority-unavailable;
/// file/io/sqlite variants collapse to their stable localized delivery codes.
pub(crate) fn delivery_action_error(error: StoreError) -> CommandErrorVm {
    match error {
        StoreError::InvalidClaim => {
            CommandErrorVm::new("delivery.authority_unavailable", serde_json::json!({}))
        }
        StoreError::Conflict | StoreError::NotFound => conflict(),
        StoreError::File(_) => CommandErrorVm::new("delivery.file", serde_json::json!({})),
        StoreError::Io(_) => CommandErrorVm::new("delivery.io", serde_json::json!({})),
        StoreError::Sqlite(_) => CommandErrorVm::new("delivery.sqlite", serde_json::json!({})),
        error => CommandErrorVm::new(error.to_string(), serde_json::json!({})),
    }
}

pub(crate) fn mode_str(mode: SubmissionMode) -> &'static str {
    match mode {
        SubmissionMode::Automatic => "automatic",
        SubmissionMode::Explicit => "explicit",
    }
}

pub(crate) fn state_str(state: SubmissionState) -> &'static str {
    match state {
        SubmissionState::Intent => "intent",
        SubmissionState::Ready => "ready",
        SubmissionState::NotSent => "not_sent",
        SubmissionState::Accepted => "accepted",
        SubmissionState::Rejected => "rejected",
        SubmissionState::Unknown => "unknown",
    }
}

pub(crate) fn step_parts(step: &SubmissionStep) -> (&'static str, Option<String>, Option<u64>) {
    match step {
        SubmissionStep::Upload { field } => ("upload", Some(field.clone()), None),
        SubmissionStep::CreateDefect { ordinal } => ("create_defect", None, Some(*ordinal as u64)),
        SubmissionStep::Conclusion => ("conclusion", None, None),
    }
}

pub(crate) fn parse_draft_step(
    step: &str,
    field: Option<String>,
    ordinal: Option<u64>,
) -> Option<SubmissionStep> {
    match step {
        "upload" => {
            if ordinal.is_some() {
                return None;
            }
            let field = field?;
            (!field.is_empty()
                && field.trim() == field
                && !field.chars().any(char::is_control)
                && field.len() <= MAX_STEP_FIELD_BYTES)
                .then_some(SubmissionStep::Upload { field })
        }
        "create_defect" => {
            if field.is_some() {
                return None;
            }
            let ordinal = usize::try_from(ordinal?)
                .ok()
                .filter(|ordinal| *ordinal < MAX_NEW_DEFECTS)?;
            Some(SubmissionStep::CreateDefect { ordinal })
        }
        "conclusion" => {
            (field.is_none() && ordinal.is_none()).then_some(SubmissionStep::Conclusion)
        }
        _ => None,
    }
}

pub(crate) fn severity_str(severity: DefectSeverity) -> &'static str {
    match severity {
        DefectSeverity::Blocker => "blocker",
        DefectSeverity::Critical => "critical",
        DefectSeverity::Major => "major",
        DefectSeverity::Minor => "minor",
        DefectSeverity::Trivial => "trivial",
    }
}

pub(crate) fn found_stage_str(stage: FoundStage) -> &'static str {
    match stage {
        FoundStage::Dev => "dev",
        FoundStage::Test => "test",
        FoundStage::Regression => "regression",
        FoundStage::Production => "production",
    }
}

fn field_vms(fields: &BTreeMap<String, FieldValue>) -> Vec<PendingFieldVm> {
    fields
        .iter()
        .map(|(key, value)| {
            let (kind, value) = match value {
                FieldValue::Number(number) => ("number", number.to_string()),
                FieldValue::Text(text) => ("text", text.clone()),
                FieldValue::File(name) => ("file", name.clone()),
                FieldValue::Material(id) => ("material", id.clone()),
            };
            PendingFieldVm {
                key: key.clone(),
                kind,
                value,
            }
        })
        .collect()
}

fn defect_vms(defects: &[NewDefect]) -> Vec<PendingDefectVm> {
    defects
        .iter()
        .enumerate()
        .map(|(ordinal, defect)| PendingDefectVm {
            ordinal: ordinal as u64,
            title: defect.title.clone(),
            severity: severity_str(defect.severity),
            found_stage: found_stage_str(defect.found_stage),
        })
        .collect()
}

pub(crate) fn draft_parts(draft: Delivery) -> DraftParts {
    let mut fields = Vec::new();
    let mut reason = None;
    let mut note = None;
    let mut block_category = None;
    let mut block_issue_id = None;
    let mut defects = Vec::new();
    let mut bug_ids = Vec::new();
    let mut bug_id_count = 0;
    let conclusion = match draft {
        Delivery::Pass {
            fields: draft_fields,
            note: draft_note,
        } => {
            fields = field_vms(&draft_fields);
            note = draft_note;
            "pass"
        }
        Delivery::Fail {
            fields: draft_fields,
            note: draft_note,
            reason: draft_reason,
            defects: draft_defects,
            bug_ids: draft_bug_ids,
        } => {
            fields = field_vms(&draft_fields);
            note = draft_note;
            reason = Some(draft_reason);
            defects = defect_vms(&draft_defects);
            bug_id_count = draft_bug_ids.len() as u64;
            bug_ids = draft_bug_ids
                .into_iter()
                .take(MAX_REVIEW_BUG_IDS)
                .map(|id| id.to_string())
                .collect();
            "fail"
        }
        Delivery::Blocked {
            category,
            reason: block_reason,
        } => {
            reason = Some(block_reason);
            match category {
                BlockCategory::Upstream => block_category = Some("upstream"),
                BlockCategory::Issue(id) => {
                    block_category = Some("issue");
                    block_issue_id = Some(id.to_string());
                }
                BlockCategory::Other => block_category = Some("other"),
            }
            "blocked"
        }
    };
    DraftParts {
        conclusion,
        fields,
        reason,
        note,
        block_category,
        block_issue_id,
        defects,
        bug_ids,
        bug_id_count,
    }
}

pub(crate) fn attachment_vm(attachment: ReviewAttachment) -> PendingAttachmentVm {
    PendingAttachmentVm {
        field: attachment.field,
        name: attachment.name,
        bytes: attachment.bytes,
    }
}

fn draft_vm(review: PendingDraftReview) -> LocalPendingDraftVm {
    let PendingDraftReview {
        remote_task_id,
        operation,
        edit_generation,
        manual_only,
        draft,
        attachments,
    } = review;
    let revision = operation.revision;
    let (step, field, ordinal) = step_parts(&operation.step);
    let operation_vm = PendingOperationVm {
        operation_id: operation.operation_id.to_string(),
        revision,
        mode: mode_str(operation.mode),
        state: state_str(operation.state),
        step,
        field,
        ordinal,
    };
    let DraftParts {
        conclusion,
        fields,
        reason,
        note,
        block_category,
        block_issue_id,
        defects,
        bug_ids,
        bug_id_count,
    } = draft_parts(draft);
    LocalPendingDraftVm {
        remote_task_id,
        revision,
        edit_generation,
        manual_only,
        operation: operation_vm,
        conclusion,
        fields,
        reason,
        note,
        block_category,
        block_issue_id,
        attachments: attachments.into_iter().map(attachment_vm).collect(),
        defects,
        bug_ids,
        bug_id_count,
    }
}

fn item_vm(remote_task_id: String, updated_at: i64, submission: Submission) -> LocalPendingItemVm {
    let (step, field, ordinal) = step_parts(&submission.step);
    LocalPendingItemVm::Submission {
        remote_task_id,
        operation_id: submission.operation_id.to_string(),
        updated_at,
        revision: submission.revision,
        mode: mode_str(submission.mode),
        state: state_str(submission.state),
        step,
        field,
        ordinal,
    }
}

#[tauri::command]
pub(crate) async fn list_local_pending_submissions<R: Runtime>(
    app: AppHandle<R>,
    query: LocalPendingQuery,
) -> CommandResult<LocalPendingPageVm> {
    let shared = bridge::shared_multica_state(&app)
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    // Pin the registration before scheduling, then keep it for the whole page.
    let (origin, registration) = with_registration(
        &app,
        &shared,
        &query.workspace_id,
        query.binding_generation,
        Access::Required,
        |origin, registration, _| (origin, registration),
    )
    .map_err(ipc_error)?;
    if query
        .registration_id
        .as_ref()
        .is_some_and(|id| id != &registration.registration_id)
    {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    let Some(category) = PendingCategory::parse(&query.category) else {
        return Err(conflict());
    };
    let cursor = query
        .cursor
        .as_deref()
        .map(|raw| {
            let bytes = STANDARD.decode(raw).map_err(|_| conflict())?;
            PendingCursor::decode(&bytes).map_err(|_| conflict())
        })
        .transpose()?;
    let workspace_id = query.workspace_id;
    let generation = query.binding_generation;
    let scope = PendingScope {
        origin,
        workspace_id: workspace_id.clone(),
        runtime_id: registration.runtime_id.clone(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app
            .try_state::<DesktopState>()
            .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
        let paths = desktop
            .app()
            .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(store_error)?;
        // Recheck the exact registration before and after the database read.
        // with_registration only takes non-blocking locks and reads in-memory config.
        let current_scope = || {
            with_registration(
                &app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let page = store
            .pending_submissions(current_scope, category, cursor.as_ref())
            .map_err(store_error)?;
        let items = page
            .items
            .into_iter()
            .map(|item| match item.submission {
                Ok(submission) => item_vm(item.remote_task_id, item.updated_at, submission),
                Err(_) => LocalPendingItemVm::Corrupt {
                    remote_task_id: item.remote_task_id,
                    updated_at: item.updated_at,
                },
            })
            .collect();
        let next_cursor = page
            .next_cursor
            .map(|cursor| {
                PendingCursor::encode(&cursor)
                    .map(|bytes| STANDARD.encode(bytes))
                    .map_err(store_error)
            })
            .transpose()?;
        Ok(LocalPendingPageVm {
            workspace_id,
            binding_generation: generation,
            runtime_id: registration.runtime_id.clone(),
            registration_id: registration.registration_id.clone(),
            category: category.as_str(),
            items,
            next_cursor,
        })
    })
    .await
    .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
}

#[tauri::command]
pub(crate) async fn get_local_pending_draft<R: Runtime>(
    app: AppHandle<R>,
    query: LocalPendingDraftQuery,
) -> CommandResult<LocalPendingDraftVm> {
    let LocalPendingDraftQuery {
        workspace_id,
        binding_generation,
        registration_id,
        remote_task_id,
        operation_id,
        revision,
        step,
        field,
        ordinal,
    } = query;
    let shared = bridge::shared_multica_state(&app)
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let (origin, registration) = with_registration(
        &app,
        &shared,
        &workspace_id,
        binding_generation,
        Access::Required,
        |origin, registration, _| (origin, registration),
    )
    .map_err(ipc_error)?;
    if registration_id
        .as_ref()
        .is_some_and(|id| id != &registration.registration_id)
    {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    if remote_task_id.trim().is_empty() || revision == 0 {
        return Err(invalid_request());
    }
    let operation_id = Uuid::try_parse(&operation_id)
        .ok()
        .filter(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version_num() == 4
                && id.to_string() == operation_id
        })
        .ok_or_else(invalid_request)?;
    let expected_step = parse_draft_step(&step, field, ordinal).ok_or_else(invalid_request)?;
    let scope = PendingScope {
        origin,
        workspace_id: workspace_id.clone(),
        runtime_id: registration.runtime_id.clone(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app
            .try_state::<DesktopState>()
            .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
        let paths = desktop
            .app()
            .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(store_error)?;
        // Recheck the exact registration before and after the database read.
        // with_registration only takes non-blocking locks and reads in-memory config.
        let current_scope = || {
            with_registration(
                &app,
                &shared,
                &workspace_id,
                binding_generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let review = store
            .review_pending_draft(
                current_scope,
                PendingDraftCommand {
                    remote_task_id: &remote_task_id,
                    operation_id,
                    revision,
                    expected_step: &expected_step,
                },
            )
            .map_err(store_error)?;
        Ok(draft_vm(review))
    })
    .await
    .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
}
