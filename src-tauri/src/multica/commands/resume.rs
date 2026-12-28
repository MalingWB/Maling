//! Local interventions must never advance a remotely managed run.
use super::*;
use crate::commands::{runtime_resume_error, spawn_blocking_command};
use crate::multica::transcript::safe_component;
use gold_band::app::{
    intervention::InterventionLocator,
    runtime_resume::{
        RuntimeResumeBoundary, RuntimeResumeInput, RuntimeResumeKind, RuntimeResumeOffer,
        RuntimeResumeOutcome, RuntimeResumeResult, RuntimeResumeSourceIdentity,
    },
};
use gold_band::runtime::RunState;
use gold_band::storage::read_json;
use tauri::Runtime;

fn unavailable() -> CommandErrorVm {
    CommandErrorVm::new("runtime.continue-not-available", serde_json::json!({}))
}

/// Manual checks, single-node retries and resume share the same provenance check.
/// Core revalidates the persisted ownership at commit; no remote authority is installed here.
pub(crate) fn with_live_execution<R: Runtime>(
    handle: &AppHandle<R>,
    app: App,
    task: &str,
    run: &str,
) -> CommandResult<App> {
    if managed_run(handle, &app, task, run)? {
        return Err(command_error(MulticaError::NodeDeliveryUnavailable.into()));
    }
    Ok(app)
}

/// Only an explicit marker can route to a bound worker. Legacy provenance
/// still blocks local writes but never grants permission to resume remotely.
fn managed_run<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    task: &str,
    run: &str,
) -> CommandResult<bool> {
    if !safe_component(task) || !safe_component(run) {
        return Err(unavailable());
    }
    let state: RunState = read_json(&app.paths.run_file(task, run)).map_err(|_| unavailable())?;
    if state.task_id != task || state.id != run {
        return Err(unavailable());
    }
    if let Some(managed) = state.execution.remote_managed {
        return Ok(managed);
    }
    if app
        .is_remote_managed_run(&state)
        .map_err(runtime_resume_error)?
    {
        return Err(command_error(MulticaError::NodeDeliveryUnavailable.into()));
    }
    // A pre-marker run can still have a live mapping even if its checkpoint was removed.
    if let Some(shared) = handle.try_state::<SharedMulticaState>()
        && !matches!(
            shared
                .lock()
                .map_err(|_| lock_error())?
                .find_active_run_by_local(&app.paths.project_id, task, run),
            Ok(None)
        )
    {
        return Err(command_error(MulticaError::NodeDeliveryUnavailable.into()));
    }
    Ok(false)
}

/// Plain sends have no UI offer. Pin the expected boundary to the snapshot
/// from prompt admission; dispatch compares it to a fresh canonical offer
/// exactly as for an explicit continue, before consuming the wake-up slot.
pub(crate) fn composer_offer(
    run: RunState,
    locator: InterventionLocator,
) -> CommandResult<RuntimeResumeOffer> {
    if run.execution.remote_managed != Some(true)
        || !gold_band::app::is_run_continuable(&run)
        || locator.task_id != run.task_id
        || locator.run_id != run.id
        || run.current_round.as_ref() != Some(&locator.round_id)
        || run.current_node.as_ref() != Some(&locator.node_id)
        || run.current_attempt.as_ref() != Some(&locator.attempt_id)
        || locator.outer_node_id.is_some()
        || locator.outer_attempt_id.is_some()
    {
        return Err(unavailable());
    }
    Ok(RuntimeResumeOffer {
        locator,
        source_identity: RuntimeResumeSourceIdentity {
            task_uuid: run.task_uuid.ok_or_else(unavailable)?,
            run_uuid: run.uuid.ok_or_else(unavailable)?,
        },
        kind: RuntimeResumeKind::ContinueCurrentAttempt,
        boundary: RuntimeResumeBoundary::RunExecution {
            revision: run.execution.revision,
        },
    })
}

pub(crate) async fn execute<R: Runtime>(
    handle: &AppHandle<R>,
    app: App,
    offer: RuntimeResumeOffer,
    input: RuntimeResumeInput,
) -> CommandResult<(RuntimeResumeResult, RunState)> {
    let desktop = handle.clone();
    spawn_blocking_command(move || {
        let l = &offer.locator;
        if l.project_id != app.paths.project_id
            || ![&l.project_id, &l.round_id, &l.node_id, &l.attempt_id]
                .into_iter()
                .chain(l.outer_node_id.iter())
                .chain(l.outer_attempt_id.iter())
                .all(|id| safe_component(id))
        {
            return Err(unavailable());
        }
        if managed_run(&desktop, &app, &l.task_id, &l.run_id)? {
            let kind = offer.kind;
            let run =
                crate::multica::task::interventions::resume_with_input(&desktop, offer, input)?;
            let result = RuntimeResumeResult {
                kind,
                revision: run.execution.revision,
                outcome: if run.status == RunStatus::Completed {
                    RuntimeResumeOutcome::Completed
                } else {
                    RuntimeResumeOutcome::Started
                },
                error: None,
            };
            return Ok((result, run));
        }
        app.execute_runtime_resume(offer, input)
            .map_err(runtime_resume_error)
    })
    .await
}
