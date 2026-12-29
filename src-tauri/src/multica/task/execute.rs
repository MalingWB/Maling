//! Start one previewed task. The response is the confirmed local conversation
//! identity, not a prediction of the later execution or delivery outcome.

use std::sync::Arc;

use gold_band::{
    app::{
        CreateConversationTaskCommand,
        multica_task::{Gateway, LaunchError, LaunchMode, Target},
    },
    multica_delivery::local::{InputsError, PendingScope, StoreError},
    provider::ConversationPromptInput,
};
use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::{
    Access, Launch, MulticaError, auto, board::RemoteQueueLocator, bridge, pending,
    with_registration,
};
use crate::{
    commands::{self, CommandErrorVm, CommandResult, command_error},
    multica::client::RUNTIME_TASK_DELIVERY_V1,
    state::DesktopState,
    view_models_conversation::{
        ConversationCreateInputVm, ConversationRunLocatorVm, conversation_create_command,
    },
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartRemoteTaskRequest {
    pub locator: RemoteQueueLocator,
    /// The original issue description, before the user edited the composer.
    pub source_content: String,
    pub input: ConversationCreateInputVm,
}

fn ipc_error(error: MulticaError) -> CommandErrorVm {
    CommandErrorVm::new(error.code(), serde_json::json!({}))
}

fn invalid_request() -> CommandErrorVm {
    CommandErrorVm::new("delivery.invalid_request", serde_json::json!({}))
}

pub(super) fn start_error(error: anyhow::Error) -> CommandErrorVm {
    if let Some(rejection) = error.downcast_ref::<super::gateway::ClaimRejection>() {
        return CommandErrorVm::new(
            super::gateway::ClaimRejection::CODE,
            serde_json::json!({"field": rejection.to_string()}),
        );
    }
    if let Some(error) = error.downcast_ref::<LaunchError>() {
        return CommandErrorVm::new(error.to_string(), serde_json::json!({}));
    }
    if let Some(error) = error.downcast_ref::<StoreError>() {
        return CommandErrorVm::new(error.to_string(), serde_json::json!({}));
    }
    // An input file that could not be fetched keeps its reason as a parameter (E2).
    if let Some(error) = error.downcast_ref::<InputsError>() {
        return CommandErrorVm::new(
            error.to_string(),
            serde_json::json!({ "reason": error.reason() }),
        );
    }
    if let Some(error) = error.downcast_ref::<MulticaError>() {
        return CommandErrorVm::new(error.code(), serde_json::json!({}));
    }
    command_error(error)
}

/// Only the ordinary local Direct and saved Workflow choices can accompany a
/// remote task. In particular, the caller cannot supply backend hidden sections.
pub(super) fn remote_command(
    input: &ConversationCreateInputVm,
) -> CommandResult<CreateConversationTaskCommand> {
    if input.project_id.trim().is_empty()
        || input.content.trim().is_empty()
        || input.connection_id.is_some()
        || input.scheduled_task_id.is_some()
        || input.scheduled_content_fingerprint.is_some()
        || input.auto_config.is_some()
        || input.workflow_authoring.is_some()
        || input.first_prompt_hidden_sections.is_some()
        || input.forge_source_task_id.is_some()
        || input.forge_source_session.is_some()
        || input.forge_source_items.is_some()
        || input.forge_source_template_id.is_some()
    {
        return Err(invalid_request());
    }
    match input.run_mode.as_str() {
        "direct" if input.direct_config.is_some() && input.workflow_template_id.is_none() => {}
        "workflow" if input.workflow_template_id.is_some() && input.direct_config.is_none() => {}
        _ => return Err(invalid_request()),
    }
    conversation_create_command(input).map_err(start_error)
}

/// Run the same project/agent/template and prompt validation as local creation
/// before claiming. File reads and workflow resolution stay off the IPC thread.
async fn prepare<R: Runtime>(
    app: AppHandle<R>,
    input: ConversationCreateInputVm,
) -> CommandResult<CreateConversationTaskCommand> {
    tauri::async_runtime::spawn_blocking(move || {
        let command = remote_command(&input)?;
        let desktop = app
            .try_state::<DesktopState>()
            .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
        let prompt = ConversationPromptInput {
            display_text: input.content.clone(),
            quotes: input.quotes.clone(),
            role: input.role.clone(),
            workspace_files: input.workspace_files.clone(),
            context_connections: Vec::new(),
        };
        commands::validate_conversation_prompt_input(&prompt, input.attachment_paths.as_deref())?;
        if !prompt.workspace_files.is_empty() {
            let worker = commands::resolve_command_app(&desktop, Some(&input.project_id))?;
            tauri::async_runtime::block_on(commands::validate_prompt_workspace_files(
                &worker,
                commands::PromptWorkspaceTarget::ProjectRoot,
                &prompt,
                command.attachment_paths.len(),
            ))?;
        }
        let validation = tauri::async_runtime::block_on(
            crate::commands_conversation::validate_conversation_create(desktop, input),
        )
        .map_err(|error| {
            if error.code == "workspace.not-found" {
                invalid_request()
            } else {
                error
            }
        })?;
        if !validation.valid {
            return Err(invalid_request());
        }
        Ok(command)
    })
    .await
    .map_err(|_| ipc_error(MulticaError::NodeDeliveryUnavailable))?
}

#[tauri::command]
pub(crate) async fn start_remote_queued_task<R: Runtime>(
    app: AppHandle<R>,
    request: StartRemoteTaskRequest,
) -> CommandResult<ConversationRunLocatorVm> {
    start(app, request, None).await
}

/// Only the background scheduler can supply a validated automatic candidate.
pub(super) async fn start<R: Runtime>(
    app: AppHandle<R>,
    request: StartRemoteTaskRequest,
    automatic: Option<auto::Candidate>,
) -> CommandResult<ConversationRunLocatorVm> {
    let StartRemoteTaskRequest {
        locator,
        source_content,
        input,
    } = request;
    let gateway = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|state| state.inner().clone())
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let shared = bridge::shared_multica_state(&app)
        .ok_or_else(|| ipc_error(MulticaError::NodeDeliveryUnavailable))?;
    let pin = || {
        with_registration(
            &app,
            &shared,
            &locator.workspace_id,
            locator.binding_generation,
            Access::Admission,
            |origin, registration, _| (origin, registration),
        )
        .map_err(|error| {
            tracing::warn!(stage = "preflight", automatic = automatic.is_some(), task = %locator.remote_task_id,
                code = error.code(), "multica task admission failed");
            ipc_error(error)
        })
    };
    let (origin, registration) = pin()?;
    if locator.runtime_id != registration.runtime_id
        || locator.registration_id != registration.registration_id
    {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    if !registration.has_capability(RUNTIME_TASK_DELIVERY_V1) {
        return Err(ipc_error(MulticaError::NodeDeliveryUnavailable));
    }
    if locator.remote_task_id.trim().is_empty() {
        return Err(invalid_request());
    }
    if let Some(candidate) = &automatic {
        if !candidate.matches(&locator, &input) {
            return Err(invalid_request());
        }
        auto::preflight(app.clone(), candidate.entry.clone()).await?;
    }
    let project_id = input.project_id.clone();
    let command = prepare(app.clone(), input).await?;
    let (current_origin, current) = pin()?;
    if current_origin != origin || !Arc::ptr_eq(&current, &registration) {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    let target = Target {
        scope: PendingScope {
            origin,
            workspace_id: locator.workspace_id.clone(),
            runtime_id: locator.runtime_id.clone(),
        },
        generation: locator.binding_generation,
        remote_task_id: locator.remote_task_id.clone(),
    };
    // Keep the original Arc through the blocking-pool queue wait. The worker
    // rechecks that exact instance at admission, registration, start and bind.
    let (started, receipt) = tokio::sync::oneshot::channel();
    let (mode, auto_target, slot) = match automatic {
        Some(candidate) => {
            let slot = auto::reserve(&app, &shared, &target, &registration, candidate.entry)
                .ok_or_else(|| ipc_error(MulticaError::RuntimeOffline))?;
            (LaunchMode::Automatic, Some(candidate.expected), Some(slot))
        }
        None => (LaunchMode::Manual, None, None),
    };
    let launch = Launch {
        mode,
        auto_target,
        registration: registration.clone(),
        source_content,
        started,
    };
    let worker = tauri::async_runtime::spawn(async move {
        // Keep the permit on the detached worker, never on the discovery/IPC waiter.
        let _slot = slot;
        let result = super::run_pinned(
            app.clone(),
            project_id,
            target.clone(),
            command,
            launch,
            gateway,
        )
        .await
        .map_err(|error| {
            let stage = match error.downcast_ref::<LaunchError>() {
                Some(LaunchError::RegistrationFailed) => "register",
                Some(LaunchError::StartUnconfirmed) => "start",
                Some(_) => "claim",
                None if error.is::<super::gateway::ClaimRejection>()
                    || error.is::<MulticaError>() =>
                {
                    "claim"
                }
                None => return start_error(error),
            };
            let error = start_error(error);
            let automatic = mode == LaunchMode::Automatic;
            if !automatic || error.code != LaunchError::NotClaimable.to_string() {
                tracing::warn!(stage, automatic, task = %target.remote_task_id, code = %error.code,
                    field = error.params["field"].as_str(), "multica task admission failed");
            }
            error
        });
        // The IPC may already have returned. Let listeners re-read the durable
        // state on both outcomes, without sending diagnostics, tokens or prompts.
        let current = with_registration(
            &app,
            &shared,
            &locator.workspace_id,
            locator.binding_generation,
            Access::Required,
            |_, active, _| Arc::ptr_eq(&active, &registration),
        )
        .unwrap_or(false);
        if current {
            if mode == LaunchMode::Automatic
                && let Ok(outcome) = &result
            {
                super::notify_auto_attention(&app, &target, outcome);
            }
            let event = match &result {
                Ok(outcome) => serde_json::json!({
                    "origin": null, "locator": locator, "runId": outcome.run.id,
                    "runStatus": outcome.run.status, "runOutcome": outcome.run.outcome,
                    "delivery": outcome.record.as_ref().map(pending::outcome_vm),
                }),
                Err(error) => {
                    serde_json::json!({"origin": null, "locator": locator, "errorCode": error.code})
                }
            };
            let _ = app.emit(crate::remote::REMOTE_TASKS_UPDATED_EVENT, event);
        } else {
            bridge::emit_remote_tasks_updated(&app);
        }
        result.map(|_| ())
    });
    match receipt.await {
        Ok(locator) => Ok(locator),
        // The sender was dropped before launch, so the worker holds the precise
        // admission error. Never replay claim/start to manufacture a receipt.
        Err(_) => match worker.await {
            Ok(Err(error)) => Err(error),
            _ => Err(ipc_error(MulticaError::NodeDeliveryUnavailable)),
        },
    }
}
