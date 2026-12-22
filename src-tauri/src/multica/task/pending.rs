//! Read-only local pending delivery listing. An opaque cursor never confers authority.

use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::multica_delivery::local::{
    DeliveryStore, PendingCategory, PendingCursor, PendingScope, StoreError, Submission,
    SubmissionMode, SubmissionState, SubmissionStep,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use super::{Access, MulticaError, bridge, with_registration};
use crate::commands::{CommandErrorVm, CommandResult};
use crate::state::DesktopState;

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

fn ipc_error(error: MulticaError) -> CommandErrorVm {
    CommandErrorVm::new(error.code(), serde_json::json!({}))
}

fn conflict() -> CommandErrorVm {
    CommandErrorVm::new("delivery.conflict", serde_json::json!({}))
}

fn store_error(error: StoreError) -> CommandErrorVm {
    match error {
        StoreError::InvalidClaim => ipc_error(MulticaError::RuntimeOffline),
        StoreError::Conflict => conflict(),
        error => CommandErrorVm::new(error.to_string(), serde_json::json!({})),
    }
}

fn mode_str(mode: SubmissionMode) -> &'static str {
    match mode {
        SubmissionMode::Automatic => "automatic",
        SubmissionMode::Explicit => "explicit",
    }
}

fn state_str(state: SubmissionState) -> &'static str {
    match state {
        SubmissionState::Intent => "intent",
        SubmissionState::Ready => "ready",
        SubmissionState::NotSent => "not_sent",
        SubmissionState::Accepted => "accepted",
        SubmissionState::Rejected => "rejected",
        SubmissionState::Unknown => "unknown",
    }
}

fn item_vm(remote_task_id: String, updated_at: i64, submission: Submission) -> LocalPendingItemVm {
    let (step, field, ordinal) = match submission.step {
        SubmissionStep::Upload { field } => ("upload", Some(field), None),
        SubmissionStep::CreateDefect { ordinal } => ("create_defect", None, Some(ordinal as u64)),
        SubmissionStep::Conclusion => ("conclusion", None, None),
    };
    LocalPendingItemVm::Submission {
        remote_task_id,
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
