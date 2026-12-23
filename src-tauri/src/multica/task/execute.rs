//! Desktop execution entry for one previewed queued remote task.
//!
//! Authorization is pinned to the registration that issued the preview; the
//! trusted `Gateway` still owns admission and transport. A failed run is never
//! replayed automatically.

use std::sync::Arc;

use gold_band::{
    app::{
        CONVERSATION_SOURCE_DESKTOP, CreateConversationTaskCommand,
        multica_task::{Gateway, Outcome, Target},
    },
    config::{ConversationDirectConfig, ConversationRunMode},
    domain::{RunOutcome, RunStatus},
    multica_delivery::{
        Delivery,
        local::{
            DeliveryRecord, PendingScope, StoreError, Submission, SubmissionMode, SubmissionState,
            SubmissionStep,
        },
    },
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use super::{Access, MulticaError, board::RemoteQueueLocator, bridge, with_registration};
use crate::{
    commands::{CommandErrorVm, CommandResult, command_error},
    multica::client::RUNTIME_TASK_DELIVERY_V1,
    state::DesktopState,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartRemoteTaskRequest {
    pub locator: RemoteQueueLocator,
    pub project_id: String,
    pub mode: String,
    pub content: String,
    #[serde(default)]
    pub supplement: String,
    pub agent_type: Option<String>,
    pub workflow_template_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartRemoteTaskVm {
    remote_task_id: String,
    run_id: String,
    run_status: &'static str,
    run_outcome: Option<&'static str>,
    delivery: Option<DeliveryOutcomeVm>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeliveryOutcomeVm {
    revision: u64,
    conclusion: Option<&'static str>,
    missing_result: bool,
    manual_only: bool,
    edit_generation: u64,
    submission: Option<SubmissionOutcomeVm>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubmissionOutcomeVm {
    // Kept crate-visible with `DeliveryOutcomeVm` so local delivery commands
    // can reuse the exact same outcome projection.
    revision: u64,
    mode: &'static str,
    state: &'static str,
    step: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ordinal: Option<u64>,
}

fn ipc_error(error: MulticaError) -> CommandErrorVm {
    CommandErrorVm::new(error.code(), serde_json::json!({}))
}

fn invalid_request() -> CommandErrorVm {
    CommandErrorVm::new("delivery.invalid_request", serde_json::json!({}))
}

fn start_error(error: anyhow::Error) -> CommandErrorVm {
    if let Some(error) = error.downcast_ref::<StoreError>() {
        return CommandErrorVm::new(error.to_string(), serde_json::json!({}));
    }
    if let Some(error) = error.downcast_ref::<MulticaError>() {
        return CommandErrorVm::new(error.code(), serde_json::json!({}));
    }
    command_error(error)
}

fn submission_vm(submission: &Submission) -> SubmissionOutcomeVm {
    let (step, field, ordinal) = match &submission.step {
        SubmissionStep::Upload { field } => ("upload", Some(field.clone()), None),
        SubmissionStep::CreateDefect { ordinal } => ("create_defect", None, Some(*ordinal as u64)),
        SubmissionStep::Conclusion => ("conclusion", None, None),
    };
    SubmissionOutcomeVm {
        revision: submission.revision,
        mode: match submission.mode {
            SubmissionMode::Automatic => "automatic",
            SubmissionMode::Explicit => "explicit",
        },
        state: match submission.state {
            SubmissionState::Intent => "intent",
            SubmissionState::Ready => "ready",
            SubmissionState::NotSent => "not_sent",
            SubmissionState::Accepted => "accepted",
            SubmissionState::Rejected => "rejected",
            SubmissionState::Unknown => "unknown",
        },
        step,
        field,
        ordinal,
    }
}

pub(crate) fn delivery_vm(record: &DeliveryRecord) -> DeliveryOutcomeVm {
    DeliveryOutcomeVm {
        revision: record.revision,
        conclusion: record.draft.as_ref().map(|delivery| match delivery {
            Delivery::Pass { .. } => "pass",
            Delivery::Fail { .. } => "fail",
            Delivery::Blocked { .. } => "blocked",
        }),
        missing_result: record.has_missing_result(),
        manual_only: record.manual_only,
        edit_generation: record.edit_generation,
        submission: record.submission.as_ref().map(submission_vm),
    }
}

fn start_vm(outcome: Outcome) -> StartRemoteTaskVm {
    let Outcome { task, run, record } = outcome;
    let run_status = match run.status {
        RunStatus::Running => "running",
        RunStatus::Paused => "paused",
        RunStatus::Completed => "completed",
    };
    let run_outcome = run.outcome.map(|outcome| match outcome {
        RunOutcome::Success => "success",
        RunOutcome::Failure => "failure",
        RunOutcome::Killed => "killed",
    });
    StartRemoteTaskVm {
        remote_task_id: task.remote_task_id,
        run_id: run.id,
        run_status,
        run_outcome,
        delivery: record.as_ref().map(delivery_vm),
    }
}

/// Reject missing agents or templates against the selected project's own
/// configuration before any admission work starts.
async fn validate_command_target<R: Runtime>(
    app: &AppHandle<R>,
    project_id: &str,
    run_mode: ConversationRunMode,
    agent_type: Option<&str>,
    workflow_template_id: Option<&str>,
) -> CommandResult<()> {
    let app = app.clone();
    let project_id = project_id.to_owned();
    let agent_type = agent_type.map(str::to_owned);
    let workflow_template_id = workflow_template_id.map(str::to_owned);
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app
            .try_state::<DesktopState>()
            .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
        let worker = crate::commands::resolve_command_app(&desktop, Some(&project_id))
            .map_err(|_| invalid_request())?;
        if worker.paths.project_id != project_id {
            return Err(invalid_request());
        }
        match run_mode {
            ConversationRunMode::Direct => {
                let Some(agent_type) = agent_type.as_deref() else {
                    return Err(invalid_request());
                };
                if !worker
                    .config
                    .agents
                    .keys()
                    .any(|key| key.as_str() == agent_type)
                {
                    return Err(invalid_request());
                }
            }
            ConversationRunMode::Workflow => {
                let Some(template_id) = workflow_template_id.as_deref() else {
                    return Err(invalid_request());
                };
                let store = worker.workflow_templates().map_err(|_| invalid_request())?;
                if !store
                    .templates
                    .iter()
                    .any(|template| template.id == template_id)
                {
                    return Err(invalid_request());
                }
            }
            ConversationRunMode::Auto => return Err(invalid_request()),
        }
        Ok(())
    })
    .await
    .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[tauri::command]
pub(crate) async fn start_remote_queued_task<R: Runtime>(
    app: AppHandle<R>,
    request: StartRemoteTaskRequest,
) -> CommandResult<StartRemoteTaskVm> {
    let gateway = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|state| state.inner().clone())
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let shared = bridge::shared_multica_state(&app)
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let (origin, registration) = with_registration(
        &app,
        &shared,
        &request.locator.workspace_id,
        request.locator.binding_generation,
        Access::Required,
        |origin, registration, _| (origin, registration),
    )
    .map_err(ipc_error)?;
    if request.locator.runtime_id != registration.runtime_id
        || request.locator.registration_id != registration.registration_id
    {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    if !registration.has_capability(RUNTIME_TASK_DELIVERY_V1) {
        return Err(ipc_error(MulticaError::NodeDeliveryUnavailable));
    }
    if request.locator.remote_task_id.trim().is_empty()
        || request.project_id.trim().is_empty()
        || request.content.trim().is_empty()
    {
        return Err(invalid_request());
    }
    let run_mode = match request.mode.as_str() {
        "direct" => ConversationRunMode::Direct,
        "workflow" => ConversationRunMode::Workflow,
        _ => return Err(invalid_request()),
    };
    let agent_type = match run_mode {
        ConversationRunMode::Direct => {
            Some(non_empty(request.agent_type.as_deref()).ok_or_else(invalid_request)?)
        }
        _ => None,
    };
    let workflow_template_id = match run_mode {
        ConversationRunMode::Workflow => {
            Some(non_empty(request.workflow_template_id.as_deref()).ok_or_else(invalid_request)?)
        }
        _ => None,
    };
    validate_command_target(
        &app,
        &request.project_id,
        run_mode,
        agent_type.as_deref(),
        workflow_template_id.as_deref(),
    )
    .await?;
    // Validation awaited a blocking pool worker. Re-pin the registration so a
    // replacement while it ran cannot turn this request into a new execution.
    let (current_origin, current) = with_registration(
        &app,
        &shared,
        &request.locator.workspace_id,
        request.locator.binding_generation,
        Access::Required,
        |origin, current, _| (origin, current),
    )
    .map_err(ipc_error)?;
    if current_origin != origin || !Arc::ptr_eq(&current, &registration) {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    let mut command = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        request.content.clone(),
        run_mode,
    );
    match run_mode {
        ConversationRunMode::Direct => {
            command.direct_config = Some(ConversationDirectConfig {
                agent_type: agent_type.ok_or_else(invalid_request)?,
                model_id: None,
                permission_mode: None,
                auto_accept: false,
                config_options: Default::default(),
                model_bound_overrides: Default::default(),
            });
        }
        ConversationRunMode::Workflow => {
            command.workflow_template_id = workflow_template_id;
        }
        ConversationRunMode::Auto => return Err(invalid_request()),
    }
    let target = Target {
        scope: PendingScope {
            origin,
            workspace_id: request.locator.workspace_id.clone(),
            runtime_id: registration.runtime_id.clone(),
        },
        generation: request.locator.binding_generation,
        remote_task_id: request.locator.remote_task_id.clone(),
    };
    let outcome = super::run(
        &app,
        request.project_id.as_str(),
        target,
        command,
        Some(request.supplement.as_str()),
        gateway,
    )
    .await
    .map_err(start_error)?;
    bridge::emit_remote_tasks_updated(&app);
    Ok(start_vm(outcome))
}
