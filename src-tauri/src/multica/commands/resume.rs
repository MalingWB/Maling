//! Local interventions must never advance a remotely managed run.
use super::*;
use crate::commands::{runtime_resume_error, spawn_blocking_command};
use crate::multica::transcript::safe_component;
use gold_band::app::runtime_resume::{RuntimeResumeInput, RuntimeResumeOffer, RuntimeResumeResult};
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
    if !safe_component(task) || !safe_component(run) {
        return Err(unavailable());
    }
    let state: RunState = read_json(&app.paths.run_file(task, run)).map_err(|_| unavailable())?;
    if state.task_id != task || state.id != run {
        return Err(unavailable());
    }
    if app
        .is_remote_managed_run(&state)
        .map_err(runtime_resume_error)?
    {
        return Err(command_error(MulticaError::NodeDeliveryUnavailable.into()));
    }
    // A pre-marker run can still have a live mapping even if its checkpoint was removed.
    if state.execution.remote_managed.is_none()
        && let Some(shared) = handle.try_state::<SharedMulticaState>()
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
    Ok(app)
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
        let app = with_live_execution(&desktop, app, &l.task_id, &l.run_id)?;
        app.execute_runtime_resume(offer, input)
            .map_err(runtime_resume_error)
    })
    .await
}
