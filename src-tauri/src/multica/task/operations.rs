//! Explicit desktop continuation of one ready local delivery step. Authority
//! is pinned to the registration that issued the preview and rechecked through
//! the trusted local `Gateway` on every boundary; the store owns state
//! transitions and never replays an ambiguous transport.

use std::sync::Arc;

use gold_band::{
    app::multica_task::{Gateway, Target},
    multica_delivery::local::{
        DeliveryStore, PendingScope, ResumeReadyCommand, StoreError, SubmissionAuthority,
    },
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use super::{Access, MulticaError, board::RemoteQueueLocator, bridge, pending, with_registration};
use crate::{
    commands::{CommandErrorVm, CommandResult},
    multica::client::RUNTIME_TASK_DELIVERY_V1,
    state::DesktopState,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContinueLocalSubmissionRequest {
    pub locator: RemoteQueueLocator,
    pub operation_id: String,
    pub revision: u64,
    pub step: String,
    pub field: Option<String>,
    pub ordinal: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContinuedSubmissionVm {
    remote_task_id: String,
    revision: u64,
    mode: &'static str,
    state: &'static str,
    step: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ordinal: Option<u64>,
}

fn operation_store_error(error: StoreError) -> CommandErrorVm {
    match error {
        StoreError::InvalidClaim => {
            CommandErrorVm::new("delivery.authority_unavailable", serde_json::json!({}))
        }
        StoreError::Conflict | StoreError::NotFound => pending::conflict(),
        error => CommandErrorVm::new(error.to_string(), serde_json::json!({})),
    }
}

#[tauri::command]
pub(crate) async fn continue_local_pending_submission<R: Runtime>(
    app: AppHandle<R>,
    request: ContinueLocalSubmissionRequest,
) -> CommandResult<ContinuedSubmissionVm> {
    let gateway = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|state| state.inner().clone())
        .ok_or_else(|| pending::ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let shared = bridge::shared_multica_state(&app)
        .ok_or_else(|| pending::ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let ContinueLocalSubmissionRequest {
        locator,
        operation_id,
        revision,
        step,
        field,
        ordinal,
    } = request;
    let (origin, registration) = with_registration(
        &app,
        &shared,
        &locator.workspace_id,
        locator.binding_generation,
        Access::Required,
        |origin, registration, _| (origin, registration),
    )
    .map_err(pending::ipc_error)?;
    if locator.runtime_id != registration.runtime_id
        || locator.registration_id != registration.registration_id
    {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    if !registration.has_capability(RUNTIME_TASK_DELIVERY_V1) {
        return Err(pending::ipc_error(MulticaError::NodeDeliveryUnavailable));
    }
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    let operation_id = Uuid::try_parse(&operation_id)
        .ok()
        .filter(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version_num() == 4
                && id.to_string() == operation_id
        })
        .ok_or_else(pending::invalid_request)?;
    let expected_step = pending::parse_draft_step(&step, field, ordinal)
        .ok_or_else(pending::invalid_request)?;
    let scope = PendingScope {
        origin,
        workspace_id: locator.workspace_id.clone(),
        runtime_id: registration.runtime_id.clone(),
    };
    let target = Target {
        scope: scope.clone(),
        generation: locator.binding_generation,
        remote_task_id: locator.remote_task_id.clone(),
    };
    // Local readiness is the same gate used for starting an execution. Do not
    // reach the store or retained claim when the source is disconnected or its
    // capability negotiation is no longer valid.
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = locator.workspace_id;
    let generation = locator.binding_generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    let vm = tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(|| pending::ipc_error(MulticaError::NodeDeliveryUnavailable))?;
        let paths = desktop
            .app()
            .map_err(|_| pending::ipc_error(MulticaError::NodeDeliveryUnavailable))?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        // Recheck the exact registration before/after every store boundary and
        // before any transport. with_registration only takes non-blocking locks
        // and reads in-memory config; no DB or network work happens here.
        let mut current_scope = || {
            with_registration(
                &worker_app,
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
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        let live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let submission = store
            .resume_ready(
                ResumeReadyCommand {
                    task: &identity.task,
                    expected_revision: revision,
                    operation_id,
                    expected_step: &expected_step,
                },
                live,
                |request| gateway.verify(&target, request),
                |request| gateway.upload(&target, request),
                |request| gateway.create_defect(&target, request),
                |request| gateway.send(&target, request),
            )
            .map_err(operation_store_error)?;
        let (step, field, ordinal) = pending::step_parts(&submission.step);
        Ok::<ContinuedSubmissionVm, CommandErrorVm>(ContinuedSubmissionVm {
            remote_task_id: identity.task.remote_task_id.clone(),
            revision: submission.revision,
            mode: pending::mode_str(submission.mode),
            state: pending::state_str(submission.state),
            step,
            field,
            ordinal,
        })
    })
    .await
    .map_err(|_| pending::ipc_error(MulticaError::NodeDeliveryUnavailable))??;
    bridge::emit_remote_tasks_updated(&app);
    Ok(vm)
}
