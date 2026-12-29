//! Read-only pending list and the projections shared by every delivery view.
//! An opaque cursor or a query identity never confers authority.

use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::app::multica_task::{Gateway, Target};
use gold_band::multica_delivery::local::{
    CreatedFact, DeliveryRecord, DeliveryStore, PendingCategory, PendingCursor, PendingScope,
    StoreError, Submission, SubmissionStep,
};
use gold_band::multica_delivery::{
    BlockCategory, DefectSeverity, Delivery, FieldValue, FoundStage, NodeRules,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use super::{Access, MulticaError, bridge, with_registration};
use crate::commands::{CommandErrorVm, CommandResult};
use crate::state::DesktopState;

/// Bug IDs listed in full; `bugIdCount` still reports the total.
const MAX_LISTED_BUG_IDS: usize = 50;
/// A pending listing is not a claim, so a lost scope is an offline runtime.
const UNCLAIMED: &str = "multica.runtime-offline";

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
    category: PendingCategory,
    items: Vec<LocalPendingItemVm>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum LocalPendingItemVm {
    Submission {
        remote_task_id: String,
        updated_at: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        revision: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        missing_result: Option<bool>,
        stale_after_change: bool,
        /// The row can start a submission now: a live claim, and a record that may be submitted again.
        resubmittable: bool,
        /// A temporary loss of write authority does not make a refusal irreversible.
        can_acknowledge: bool,
        #[serde(flatten)]
        submission: SubmissionVm,
    },
    Corrupt {
        remote_task_id: String,
        updated_at: i64,
    },
}

/// One submission row as the UI shows it: state, the step that stopped, and why.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubmissionVm {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ordinal: Option<u64>,
    /// The stop with its parameters, e.g. `{"code":"delivery.upload_rejected","field":"report"}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<serde_json::Value>,
}

fn submission_vm(submission: &Submission) -> SubmissionVm {
    let (step, field, ordinal) = match &submission.step {
        None => (None, None, None),
        Some(SubmissionStep::Verify) => (Some("verify"), None, None),
        Some(SubmissionStep::Upload { field }) => (Some("upload"), Some(field.clone()), None),
        Some(SubmissionStep::CreateDefect { ordinal }) => {
            (Some("create_defect"), None, Some(*ordinal as u64))
        }
        Some(SubmissionStep::Conclusion) => (Some("conclusion"), None, None),
    };
    SubmissionVm {
        state: submission.state.as_str(),
        step,
        field,
        ordinal,
        detail: submission
            .detail
            .as_ref()
            .and_then(|stop| serde_json::to_value(stop).ok()),
    }
}

pub(super) fn task_idle(
    shared: &crate::multica::state::SharedMulticaState,
    workspace_id: &str,
    remote_task_id: &str,
) -> bool {
    shared.try_lock().is_ok_and(|state| {
        state
            .active_runs
            .get(remote_task_id)
            .is_none_or(|run| run.workspace_id != workspace_id)
    })
}

/// Delivery of one execution result.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeliveryVm {
    pub revision: u64,
    pub conclusion: Option<&'static str>,
    pub missing_result: bool,
    pub submission: SubmissionVm,
    /// The row can start a submission now: writable, nothing sent or the last send refused with
    /// no remote write, and not one that must not be submitted again.
    pub resubmittable: bool,
}

/// The delivery of a finished execution, as its record allows it; the live claim is checked
/// when the session or the task row is read.
pub(super) fn outcome_vm(record: &DeliveryRecord) -> DeliveryVm {
    DeliveryVm {
        revision: record.revision,
        conclusion: record.draft.as_ref().map(conclusion_str),
        missing_result: record.has_missing_result(),
        submission: submission_vm(&record.submission),
        resubmittable: !record.stale_after_change
            && !record.has_missing_result()
            && record
                .submission
                .resubmittable(!record.created.0.is_empty()),
    }
}

/// The delivery of one pending conversation, with whether it can start a submission now.
pub(super) fn delivery_vm(
    state: &gold_band::multica_delivery::local::PendingRunState,
    resubmittable: bool,
) -> DeliveryVm {
    DeliveryVm {
        revision: state.revision,
        conclusion: state.conclusion,
        missing_result: state.conclusion.is_none(),
        submission: submission_vm(&state.submission),
        resubmittable: resubmittable && !state.stale_after_change && state.conclusion.is_some(),
    }
}

/// One field of the output schema with the draft's current value.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftFieldVm {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FieldSpec {
    key: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftAttachmentVm {
    field: String,
    name: String,
    bytes: u64,
    /// The persistent link of this field's uploaded copy (F4); null until it has one.
    markdown_url: Option<String>,
    /// The manifest lists the file on its own, not through a field; `field` is then the file name.
    independent: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftDefectVm {
    ordinal: usize,
    title: String,
    severity: DefectSeverity,
    found_stage: FoundStage,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

/// Something an earlier submission already created remotely.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CreatedVm {
    Upload { field: String },
    Defect { ordinal: usize, title: String },
}

/// One published or missing draft, with whether it can be written now.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryDraftVm {
    remote_task_id: String,
    revision: u64,
    missing_result: bool,
    conclusion: Option<&'static str>,
    fields: Vec<DraftFieldVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_issue_id: Option<String>,
    attachments: Vec<DraftAttachmentVm>,
    defects: Vec<DraftDefectVm>,
    bug_ids: Vec<String>,
    bug_id_count: usize,
    stale_after_change: bool,
    submission: SubmissionVm,
    created: Vec<CreatedVm>,
    resubmittable: bool,
}

pub(crate) fn draft_vm(
    record: &DeliveryRecord,
    rules: Option<NodeRules>,
) -> CommandResult<LocalDeliveryDraftVm> {
    let resubmittable = rules.is_some()
        && !record.stale_after_change
        && !record.has_missing_result()
        && record
            .submission
            .resubmittable(!record.created.0.is_empty());
    let corrupt = || coded("delivery.corrupt");
    let value = |key: &str| {
        record
            .draft
            .as_ref()
            .and_then(Delivery::fields)
            .and_then(|fields| fields.get(key))
    };
    let mut fields = Vec::new();
    if let Some(bytes) = record.output_schema.as_deref() {
        let specs: Vec<FieldSpec> = serde_json::from_slice(bytes).map_err(|_| corrupt())?;
        for spec in specs {
            let current = value(&spec.key);
            fields.push(DraftFieldVm {
                kind: match spec.kind.as_str() {
                    "number" => "number",
                    "text" => "text",
                    "long" => "long",
                    "enum" => "enum",
                    "date" => "date",
                    "link" => "link",
                    "file" => "file",
                    _ => return Err(corrupt()),
                },
                current: current.map(|value| match value {
                    FieldValue::Number(number) => serde_json::Value::Number(number.clone()),
                    FieldValue::Text(text) | FieldValue::File(text) => {
                        serde_json::Value::String(text.clone())
                    }
                }),
                key: spec.key,
                name: spec.name,
            });
        }
    }
    let (conclusion, reason, note, block, defects, bug_ids) = match &record.draft {
        None => (None, None, None, None, Vec::new(), Vec::new()),
        Some(Delivery::Pass { note, .. }) => (
            Some("pass"),
            None,
            note.clone(),
            None,
            Vec::new(),
            Vec::new(),
        ),
        Some(Delivery::Fail {
            note,
            reason,
            defects,
            bug_ids,
            ..
        }) => (
            Some("fail"),
            Some(reason.clone()),
            note.clone(),
            None,
            defects
                .iter()
                .enumerate()
                .map(|(ordinal, defect)| DraftDefectVm {
                    ordinal,
                    title: defect.title.clone(),
                    severity: defect.severity,
                    found_stage: defect.found_stage,
                    description: defect.description.clone(),
                })
                .collect(),
            bug_ids.iter().map(ToString::to_string).collect(),
        ),
        Some(Delivery::Blocked { category, reason }) => (
            Some("blocked"),
            Some(reason.clone()),
            None,
            Some(match category {
                BlockCategory::Upstream => ("upstream", None),
                BlockCategory::Issue(id) => ("issue", Some(id.to_string())),
                BlockCategory::Other => ("other", None),
            }),
            Vec::new(),
            Vec::new(),
        ),
    };
    let block_issue_id = block.as_ref().and_then(|(_, id)| id.clone());
    let block_category = block.map(|(category, _)| category);
    Ok(LocalDeliveryDraftVm {
        remote_task_id: record.task.remote_task_id.clone(),
        revision: record.revision,
        missing_result: record.has_missing_result(),
        conclusion,
        fields,
        reason,
        note,
        block_category,
        block_issue_id,
        attachments: record
            .attachments
            .iter()
            .map(|attachment| DraftAttachmentVm {
                field: attachment.field.clone(),
                name: attachment.name.clone(),
                bytes: attachment.bytes,
                markdown_url: record.created.0.iter().rev().find_map(|fact| match fact {
                    CreatedFact::Upload {
                        field,
                        url: Some(url),
                        ..
                    } if field == &attachment.field => Some(url.clone()),
                    _ => None,
                }),
                independent: !matches!(
                    value(&attachment.field),
                    Some(FieldValue::File(name)) if name == &attachment.name
                ),
            })
            .collect(),
        defects,
        bug_id_count: bug_ids.len(),
        bug_ids: bug_ids.iter().take(MAX_LISTED_BUG_IDS).cloned().collect(),
        stale_after_change: record.stale_after_change,
        submission: submission_vm(&record.submission),
        created: record
            .created
            .0
            .iter()
            .filter_map(|fact| match fact {
                CreatedFact::Upload { field, .. } => Some(CreatedVm::Upload {
                    field: field.clone(),
                }),
                CreatedFact::Defect { ordinal, title, .. } => Some(CreatedVm::Defect {
                    ordinal: *ordinal,
                    title: title.clone(),
                }),
            })
            .collect(),
        resubmittable,
    })
}

fn conclusion_str(delivery: &Delivery) -> &'static str {
    match delivery {
        Delivery::Pass { .. } => "pass",
        Delivery::Fail { .. } => "fail",
        Delivery::Blocked { .. } => "blocked",
    }
}

fn coded(code: &str) -> CommandErrorVm {
    CommandErrorVm::new(code, serde_json::json!({}))
}

pub(crate) fn ipc_error(error: MulticaError) -> CommandErrorVm {
    coded(error.code())
}

pub(crate) fn conflict() -> CommandErrorVm {
    coded("delivery.conflict")
}

pub(crate) fn invalid_request() -> CommandErrorVm {
    coded("delivery.invalid_request")
}

/// Store codes reach the UI unchanged, except a missing row and a lost scope.
fn store_error(error: StoreError, lost_scope: &str) -> CommandErrorVm {
    match error {
        StoreError::InvalidClaim => coded(lost_scope),
        StoreError::NotFound => conflict(),
        error => coded(&error.to_string()),
    }
}

pub(crate) fn delivery_action_error(error: StoreError) -> CommandErrorVm {
    store_error(error, "delivery.authority_unavailable")
}

#[tauri::command]
pub(crate) async fn list_local_pending_submissions<R: Runtime>(
    app: AppHandle<R>,
    query: LocalPendingQuery,
) -> CommandResult<LocalPendingPageVm> {
    tauri::async_runtime::spawn_blocking(move || pending_page(app, query))
        .await
        .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
}

fn pending_page<R: Runtime>(
    app: AppHandle<R>,
    query: LocalPendingQuery,
) -> CommandResult<LocalPendingPageVm> {
    let shared = bridge::shared_multica_state(&app)
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    // Pin the exact instance before any storage access.
    let (origin, registration) = with_registration(
        &app,
        &shared,
        &query.workspace_id,
        query.binding_generation,
        Access::BoardRead,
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
    let category = match query.category.as_str() {
        "attention" => PendingCategory::Attention,
        "draft" => PendingCategory::Draft,
        _ => return Err(conflict()),
    };
    let cursor = match query.cursor {
        Some(raw) => Some(
            PendingCursor::decode(&STANDARD.decode(raw).map_err(|_| conflict())?)
                .map_err(|_| conflict())?,
        ),
        None => None,
    };
    let scope = PendingScope {
        origin,
        workspace_id: query.workspace_id.clone(),
        runtime_id: registration.runtime_id.clone(),
    };
    let generation = query.binding_generation;
    let workspace_id = scope.workspace_id.clone();
    let runtime_id = scope.runtime_id.clone();
    let registration_id = registration.registration_id.clone();
    let (items, next_cursor) = {
        let desktop = app
            .try_state::<DesktopState>()
            .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
        let paths = desktop
            .app()
            .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(|error| store_error(error, UNCLAIMED))?;
        // The store invokes this before and after the query, outside the DB lock.
        let current_scope = || {
            with_registration(
                &app,
                &shared,
                &scope.workspace_id,
                generation,
                Access::BoardRead,
                |origin, current, _| origin == scope.origin && Arc::ptr_eq(&current, &registration),
            )?
            .then(|| scope.clone())
            .ok_or(MulticaError::RuntimeOffline)
        };
        // The store accepts Option, but a real token or membership loss must
        // still reach the caller as such, not as an offline runtime.
        let mut lost = None;
        let page = store
            .pending_submissions(
                || current_scope().map_err(|error| lost = Some(error)).ok(),
                category,
                cursor.as_ref(),
            )
            .map_err(|error| {
                lost.map(ipc_error)
                    .unwrap_or_else(|| store_error(error, UNCLAIMED))
            })?;
        let gateway = app.try_state::<Arc<dyn Gateway>>();
        let draft = category == PendingCategory::Draft;
        // Gateway readiness checks the registration and constructs a client, not a task.
        let mut registration_ready = None;
        let mut items = Vec::with_capacity(page.items.len());
        for item in page.items {
            let target = Target {
                scope: scope.clone(),
                generation,
                remote_task_id: item.remote_task_id,
            };
            // Only drafts need a claim to remain visible. Keep the raw cursor even
            // when the whole page is hidden. All per-task checks are in memory.
            let held = (draft || item.resubmittable)
                && gateway.as_ref().is_some_and(|g| g.holds_claim(&target));
            if draft && !held {
                continue;
            }
            items.push(match item.submission {
                Ok(submission) => LocalPendingItemVm::Submission {
                    project_id: item.project_id,
                    task_id: item.task_id,
                    run_id: item.run_id,
                    stale_after_change: item.stale_after_change,
                    can_acknowledge: !draft && !item.resubmittable && !item.stale_after_change,
                    resubmittable: item.resubmittable
                        && !item.stale_after_change
                        && !item.missing_result
                        && held
                        && *registration_ready.get_or_insert_with(|| {
                            gateway.as_ref().is_some_and(|g| g.ready(&target).is_ok())
                        })
                        && task_idle(&shared, &scope.workspace_id, &target.remote_task_id),
                    remote_task_id: target.remote_task_id,
                    updated_at: item.updated_at,
                    revision: item.revision,
                    missing_result: draft.then_some(item.missing_result),
                    submission: submission_vm(&submission),
                },
                Err(_) => LocalPendingItemVm::Corrupt {
                    remote_task_id: target.remote_task_id,
                    updated_at: item.updated_at,
                },
            });
        }
        current_scope().map_err(ipc_error)?;
        (items, page.next_cursor)
    };
    let next_cursor = next_cursor
        .map(|cursor| {
            PendingCursor::encode(&cursor)
                .map(|bytes| STANDARD.encode(bytes))
                .map_err(|error| store_error(error, UNCLAIMED))
        })
        .transpose()?;
    Ok(LocalPendingPageVm {
        workspace_id,
        binding_generation: generation,
        runtime_id,
        registration_id,
        category,
        items,
        next_cursor,
    })
}
