//! 原会话继续只恢复指定的运行实例。没有在飞归属时，先取得重试子任务的执行权，绝不新建会话。
use super::*;
use crate::commands::{runtime_resume_error, spawn_blocking_command};
use crate::multica::{bridge, loop_::WorkspaceSync, transcript};
use gold_band::app::runtime_resume::{
    RuntimeResumeInput, RuntimeResumeKind, RuntimeResumeOffer, RuntimeResumeOutcome,
    RuntimeResumeReadiness, RuntimeResumeResult,
};
use gold_band::config::StateConfig;
use gold_band::domain::NodeType;
use gold_band::runtime::{NodeState, RunState, WorkerRefState, validate_worker_ref_state};
use gold_band::storage::read_json;
use std::ops::ControlFlow::{Break, Continue};
use tauri::Runtime;

#[cfg(test)]
pub(crate) struct BeforeReporterCommit(pub Box<dyn Fn() + Send + Sync>);

fn unavailable() -> CommandErrorVm {
    CommandErrorVm::new("runtime.continue-not-available", serde_json::json!({}))
}

fn remote_error(error: MulticaError) -> CommandErrorVm {
    if matches!(error, MulticaError::TaskNotFound) {
        CommandErrorVm::new(
            "runtime.continue-not-available",
            serde_json::json!({"reason": error.code()}),
        )
    } else {
        command_error(error.into())
    }
}

// Old runs have no remote_managed marker. An incomplete or conflicting checkpoint for
// this run is not evidence of a local run; unrelated projects may reuse both display IDs.
fn checkpoint<'a>(
    state: &'a StateConfig,
    app: &App,
    task: &str,
    run: &str,
    task_uuid: Option<&str>,
    run_uuid: Option<&str>,
) -> CommandResult<Option<(&'a String, &'a RemoteTaskConversation)>> {
    let matches_instance = |owner: &RemoteRetryOwner| {
        owner.project_id == app.paths.project_id
            && Some(owner.task_uuid.as_str()) == task_uuid
            && Some(owner.run_uuid.as_str()) == run_uuid
    };
    let mut found = None;
    for (remote, row) in state.remote_task_conversations.iter().flatten() {
        if row.local_task_id != task || row.local_run_id != run {
            // A second key for the same instance is a conflict, not an unrelated local run.
            if row.owner.as_ref().is_some_and(matches_instance) {
                return Err(unavailable());
            }
            continue;
        }
        let same_path = checkpoint_matches_project(row, app.paths.repo_root.as_str());
        if !same_path
            && row
                .work_dir
                .as_deref()
                .is_some_and(|dir| !dir.trim().is_empty())
            && row
                .owner
                .as_ref()
                .is_none_or(|o| o.project_id != app.paths.project_id)
        {
            continue;
        }
        let owner = row.owner.as_ref().ok_or_else(unavailable)?;
        if !same_path
            || found.is_some()
            || !matches_instance(owner)
            || [
                remote,
                &owner.agent_id,
                &owner.runtime_id,
                &owner.workspace_id,
            ]
            .iter()
            .any(|id| id.trim().is_empty())
        {
            return Err(unavailable());
        }
        found = Some((remote, row));
    }
    Ok(found)
}

// session_id is the last pin sent by NodeCompleted, not necessarily this attempt's
// session. Recovery of an already completed attempt does not resume an ACP worker.
fn worker(
    app: &App,
    offer: &RuntimeResumeOffer,
) -> CommandResult<Option<(String, serde_json::Value)>> {
    if offer.kind == RuntimeResumeKind::RecoverCompletedAttempt {
        return Ok(None);
    }
    let l = &offer.locator;
    let path = match (&l.outer_node_id, &l.outer_attempt_id) {
        (Some(node), Some(attempt)) => app.paths.dynamic_node_worker_ref_file(
            &l.task_id,
            &l.run_id,
            &l.round_id,
            node,
            attempt,
            &l.node_id,
            &l.attempt_id,
        ),
        (None, None) => {
            let node: NodeState = read_json(&app.paths.node_file(
                &l.task_id,
                &l.run_id,
                &l.round_id,
                &l.node_id,
                &l.attempt_id,
            ))
            .map_err(|_| unavailable())?;
            match node.node_type {
                // The static coordinator resumes its branches, not an ACP session of its own.
                NodeType::ParallelGroup => return Ok(None),
                NodeType::AiDynamic => return Err(unavailable()),
                NodeType::Worker => app.paths.worker_ref_file(
                    &l.task_id,
                    &l.run_id,
                    &l.round_id,
                    &l.node_id,
                    &l.attempt_id,
                ),
            }
        }
        _ => return Err(unavailable()),
    };
    let worker: WorkerRefState = read_json(&path).map_err(|_| unavailable())?;
    if validate_worker_ref_state(&worker).is_err() || !worker.supports_continue_session {
        return Err(unavailable());
    }
    let reference = worker
        .continue_ref
        .filter(|value| {
            value
                .get("acpSessionId")
                .and_then(|id| id.as_str())
                .is_some_and(|id| !id.trim().is_empty())
        })
        .ok_or_else(unavailable)?;
    Ok(Some((worker.provider, reference)))
}

struct Source {
    parent: String,
    checkpoint: RemoteTaskConversation,
    generation: u64,
    run_mode: String,
    worker: Option<(String, serde_json::Value)>,
    _local: LocalStartReservation,
}

fn source<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    offer: &RuntimeResumeOffer,
) -> CommandResult<Option<Source>> {
    let l = &offer.locator;
    if l.project_id != app.paths.project_id
        || ![
            &l.project_id,
            &l.task_id,
            &l.run_id,
            &l.round_id,
            &l.node_id,
            &l.attempt_id,
        ]
        .into_iter()
        .chain(l.outer_node_id.iter())
        .chain(l.outer_attempt_id.iter())
        .all(|id| transcript::safe_component(id))
    {
        return Err(unavailable());
    }
    let Some(mut source) = run_source(handle, app, &l.task_id, &l.run_id)? else {
        return Ok(None);
    };
    let inspection = app
        .inspect_runtime_resume(l.clone())
        .map_err(runtime_resume_error)?;
    if inspection.offer != *offer {
        return Err(unavailable());
    }
    if inspection.readiness != RuntimeResumeReadiness::Ready {
        return Err(busy());
    }
    source.worker = worker(app, offer)?;
    Ok(Some(source))
}

fn busy() -> CommandErrorVm {
    CommandErrorVm::new("runtime.continue-already-active", serde_json::json!({}))
}

fn run_source<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    task: &str,
    run_id: &str,
) -> CommandResult<Option<Source>> {
    let project = &app.paths.project_id;
    let run: RunState = read_json(&app.paths.run_file(task, run_id)).map_err(|_| unavailable())?;
    if run.task_id != task || run.id != run_id {
        return Err(unavailable());
    }
    if run.execution.remote_managed == Some(false) {
        return Ok(None);
    }
    // A local reservation conflict is not a server claim rejection: no HTTP request
    // has been made, and the other click may still be waiting for pending.
    let local = LocalStartReservation::acquire(project, task, run_id).map_err(|_| busy())?;
    let generation = handle
        .try_state::<WorkspaceSync>()
        .map(|sync| sync.binding().map(|g| *g))
        .transpose()
        .map_err(remote_error)?;
    let state = app.load_state().map_err(command_error)?;
    let Some((parent, row)) = checkpoint(
        &state,
        app,
        task,
        run_id,
        run.task_uuid.as_deref(),
        run.uuid.as_deref(),
    )?
    else {
        if run.execution.remote_managed == Some(true) {
            return Err(unavailable());
        }
        if let Some(shared) = handle.try_state::<SharedMulticaState>()
            && shared
                .lock()
                .map_err(|_| lock_error())?
                .find_active_run_by_local(project, task, run_id)
                .map_err(|_| unavailable())?
                .is_some()
        {
            return Err(unavailable());
        }
        return Ok(None);
    };
    if app.lifecycle_bus.transcript_delivery() != TranscriptDelivery::Routed {
        return Err(unavailable());
    }
    let run_mode = resumed_run_mode(&app.paths.task_dir(task), "");
    if !matches!(run_mode.as_str(), "workflow" | "auto") {
        return Err(unavailable());
    }
    Ok(Some(Source {
        parent: parent.clone(),
        checkpoint: row.clone(),
        generation: generation.ok_or_else(unavailable)?,
        run_mode,
        worker: None,
        _local: local,
    }))
}

/// Manual checks and retrying a single node advance the same run, but are not
/// requests to claim a retry task. Only reuse a live claim; never query pending.
pub(crate) fn with_live_execution<R: Runtime>(
    handle: &AppHandle<R>,
    app: App,
    task: &str,
    run: &str,
) -> CommandResult<App> {
    let Some(shared) = handle.try_state::<SharedMulticaState>() else {
        return Ok(app);
    };
    if shared
        .lock()
        .map_err(|_| lock_error())?
        .find_active_run_by_local(&app.paths.project_id, task, run)
        .map_err(|_| unavailable())?
        .is_none()
    {
        // The normal core guard rejects an orphan, without changing local errors.
        return Ok(app);
    }
    let source = run_source(handle, &app, task, run)?.ok_or_else(unavailable)?;
    let (active, verify) = source.live_claim(handle)?.ok_or_else(unavailable)?;
    let owner = source.owner().clone();
    let generation = source.generation;
    let remote = source.parent;
    let handle = handle.clone();
    // Do not turn the initial lookup into a permanent boolean grant. The normal
    // core commit reads run this in-memory check again after any async preflight.
    Ok(app.with_live_remote_execution(move |run| {
        if run.task_uuid.as_ref() != Some(&owner.task_uuid)
            || run.uuid.as_ref() != Some(&owner.run_uuid)
            || !active.matches_local_locator(&owner.project_id, &run.task_id, &run.id)
        {
            return false;
        }
        let sync = handle.state::<WorkspaceSync>();
        let Ok(_binding) = sync.current_binding(generation) else {
            return false;
        };
        let shared = handle.state::<SharedMulticaState>();
        let scope = TaskExecutionScope {
            sync: &sync,
            shared: &shared,
            generation,
            workspace: &owner.workspace_id,
            task: &remote,
            runtime: owner.runtime_id.clone(),
        };
        scope.checked_state(TaskRunCheck::Bound).is_ok_and(|state| {
            !state.completing.contains(&remote)
                && state.active_runs.get(&remote).is_some_and(|current| {
                    current.started_at == active.started_at && current.same_execution(&active)
                })
                && verify()
        })
    }))
}

impl Source {
    fn owner(&self) -> &RemoteRetryOwner {
        self.checkpoint
            .owner
            .as_ref()
            .expect("verified remote checkpoint")
    }

    // Caller holds the original binding. The inverse CAS on launch failure cannot
    // overwrite an intervening pin, cancellation, or another run's checkpoint.
    fn transfer(
        &self,
        app: &App,
        offer: &RuntimeResumeOffer,
        from: &str,
        to: &str,
    ) -> CommandResult<()> {
        let moved = app
            .with_state(|state| {
                let current = checkpoint(
                    state,
                    app,
                    &offer.locator.task_id,
                    &offer.locator.run_id,
                    Some(&offer.source_identity.task_uuid),
                    Some(&offer.source_identity.run_uuid),
                );
                if !matches!(current, Ok(Some((id, row))) if id == from && row == &self.checkpoint)
                {
                    return (false, false);
                }
                let moved = state
                    .remote_task_conversations
                    .as_mut()
                    .is_some_and(|map| migrate_resume_index_map(map, from, to, &self.checkpoint));
                (moved, moved)
            })
            .map_err(command_error)?;
        moved.then_some(()).ok_or_else(unavailable)
    }

    fn rollback(&self, app: &App, offer: &RuntimeResumeOffer, child: &str) {
        if let Err(error) = self.transfer(app, offer, child, &self.parent) {
            warn!(task = %child, code = %error.code, "multica resume: checkpoint rollback skipped");
        }
    }

    fn scope<'a>(
        &'a self,
        sync: &'a WorkspaceSync,
        shared: &'a SharedMulticaState,
        task: &'a str,
    ) -> TaskExecutionScope<'a> {
        let owner = self.owner();
        TaskExecutionScope {
            sync,
            shared,
            generation: self.generation,
            workspace: &owner.workspace_id,
            task,
            runtime: owner.runtime_id.clone(),
        }
    }

    // Caller holds the original binding. Only a committed, still running producer can
    // reuse its claim. A provisional reporter alone cannot authorize another launch.
    fn active<R: Runtime>(
        &self,
        handle: &AppHandle<R>,
        scope: &TaskExecutionScope<'_>,
    ) -> CommandResult<Option<ActiveRemoteRun>> {
        let owner = self.owner();
        let context = handle
            .try_state::<DesktopState>()
            .ok_or_else(unavailable)?
            .context()
            .map_err(command_error)?;
        if transcript::origin(&context.config).as_ref() != Some(&owner.origin)
            || get_pat(&context.config).is_none()
            || !context
                .config
                .desktop_multica_workspaces
                .iter()
                .any(|w| w.id == owner.workspace_id)
        {
            return Err(unavailable());
        }
        let state = scope
            .checked_state(TaskRunCheck::Bound)
            .map_err(remote_error)?;
        if state.completing.contains(&self.parent)
            || state.launching_tasks.contains_key(&(
                self.generation,
                owner.workspace_id.clone(),
                self.parent.clone(),
            ))
        {
            return Err(unavailable());
        }
        let Some((remote, run)) = state
            .find_active_run_by_local(
                &owner.project_id,
                &self.checkpoint.local_task_id,
                &self.checkpoint.local_run_id,
            )
            .map_err(|_| unavailable())?
        else {
            if state.active_runs.contains_key(&self.parent) {
                return Err(unavailable());
            }
            return Ok(None);
        };
        if remote != &self.parent
            || run.workspace_id != owner.workspace_id
            || run.issue_id != owner.issue_id
            || run.run_mode != self.run_mode
            || run.transcript_delivery != TranscriptDelivery::Routed
        {
            return Err(unavailable());
        }
        Ok(Some(run.clone()))
    }

    fn live_claim<R: Runtime>(
        &self,
        handle: &AppHandle<R>,
    ) -> CommandResult<Option<(ActiveRemoteRun, impl Fn() -> bool + use<R>)>> {
        let sync = handle
            .try_state::<WorkspaceSync>()
            .ok_or_else(unavailable)?;
        let shared = handle
            .try_state::<SharedMulticaState>()
            .ok_or_else(unavailable)?;
        let _binding = sync
            .current_binding(self.generation)
            .map_err(remote_error)?;
        let Some(run) = self.active(handle, &self.scope(&sync, &shared, &self.parent))? else {
            return Ok(None);
        };
        let verify = handle
            .try_state::<transcript::TranscriptRegistry>()
            .and_then(|r| {
                r.active_claim(
                    self.generation,
                    &run.local_project_id,
                    &run.local_task_id,
                    &run.local_run_id,
                    &self.parent,
                )
            })
            .ok_or_else(unavailable)?;
        Ok(Some((run, verify)))
    }
}

async fn start(
    client: &MulticaClient,
    scope: &TaskExecutionScope<'_>,
    issue: Option<&str>,
) -> CommandResult<()> {
    if let Err(error) = scope.launch_reserved(issue, || Ok(())) {
        release_after_run_start_failure(client, &scope.runtime, scope.task).await;
        return Err(command_error(error));
    }
    let Err(error) = client.start_task(scope.task, false).await else {
        return Ok(());
    };
    let status = client.get_task_status(scope.task).await.ok();
    match decide_start_failure_action(status.as_deref()) {
        StartFailureAction::Continue => return Ok(()),
        StartFailureAction::RollbackRelease if status.as_deref() == Some("dispatched") => {
            release_after_run_start_failure(client, &scope.runtime, scope.task).await;
        }
        StartFailureAction::Terminate => fail_after_run_start_failure(client, scope.task).await,
        StartFailureAction::Completed | StartFailureAction::RollbackRelease => {}
    }
    Err(remote_error(error))
}

fn launched(result: &CommandResult<(RuntimeResumeResult, RunState)>) -> bool {
    result
        .as_ref()
        .is_ok_and(|(outcome, _)| outcome.outcome != RuntimeResumeOutcome::LaunchFailed)
}

// Both paths hold the local producer reservation through this call. Never hold the
// binding over the provider; revalidate the original run and Reporter together at ACK.
fn resume_bound<R: Runtime>(
    handle: &AppHandle<R>,
    (app, offer, input): (App, RuntimeResumeOffer, RuntimeResumeInput),
    source: &Source,
    remote: &str,
    active: &ActiveRemoteRun,
    commit: impl FnOnce() -> bool,
) -> CommandResult<(RuntimeResumeResult, RunState)> {
    let app = app.with_remote_execution();
    let result = app
        .execute_runtime_resume(offer.clone(), input)
        .map_err(runtime_resume_error);
    #[cfg(test)]
    if let Some(hook) = handle.try_state::<BeforeReporterCommit>() {
        (hook.0)();
    }
    let started = launched(&result);
    let retry = remote != source.parent;
    if !started && !retry {
        return result;
    }
    let sync = handle.state::<WorkspaceSync>();
    let shared = handle.state::<SharedMulticaState>();
    let scope = source.scope(&sync, &shared, remote);
    let same = |r: &ActiveRemoteRun| r.same_execution(active) && r.started_at == active.started_at;
    let binding = sync.binding().map_err(remote_error)?;
    if started
        && *binding == source.generation
        && scope
            .checked_state(TaskRunCheck::Bound)
            .is_ok_and(|state| state.active_runs.get(remote).is_some_and(same) && commit())
    {
        return result;
    }

    // Disconnect may retain the old active; cancellation may already have removed
    // it. Never detach a replacement, even if it reuses the same display IDs.
    let l = &offer.locator;
    let mut state = shared.lock().map_err(|_| lock_error())?;
    let removed = match state.find_active_run_by_local(&l.project_id, &l.task_id, &l.run_id) {
        Ok(Some((id, run))) if id == remote && same(run) => {
            state.drop_active_run(remote);
            state.end_completion(remote);
            true
        }
        Ok(None) => false,
        _ => return Err(unavailable()),
    };
    drop(state);
    if retry && removed {
        source.rollback(&app, &offer, remote);
    }
    drop(binding);
    if !started {
        return result;
    }
    let run: RunState =
        read_json(&app.paths.run_file(&l.task_id, &l.run_id)).map_err(|_| unavailable())?;
    if run.task_uuid.as_ref() != Some(&offer.source_identity.task_uuid)
        || run.uuid.as_ref() != Some(&offer.source_identity.run_uuid)
    {
        return Err(unavailable());
    }
    if run.status == RunStatus::Running {
        bridge::teardown_active_run(&app, &l.task_id, &l.run_id);
    } else if !removed
        && run.status == RunStatus::Completed
        && app.load_state().is_ok_and(|s| {
            // A fast terminal callback can consume the active before launch returns.
            // Local completion alone does not prove the remote handoff succeeded.
            s.remote_completed_tasks.iter().any(|row| {
                row.remote_task_id == remote
                    && row.workspace_id == active.workspace_id
                    && row.local_project_id == l.project_id
                    && row.local_task_id == l.task_id
                    && row.local_run_id == l.run_id
            })
        })
    {
        return result;
    }
    Err(unavailable())
}

fn launch<R: Runtime>(
    handle: &AppHandle<R>,
    (app, offer, input): (App, RuntimeResumeOffer, RuntimeResumeInput),
    source: &Source,
    task: RemoteTask,
    reservation: &LaunchReservation,
    reporter: transcript::ClaimAdmission,
) -> CommandResult<(RuntimeResumeResult, RunState)> {
    let sync = handle.state::<WorkspaceSync>();
    let shared = handle.state::<SharedMulticaState>();
    let owner = source.owner();
    let scope = source.scope(&sync, &shared, &task.id);
    let l = &offer.locator;
    let active = ActiveRemoteRun {
        transcript_delivery: app.lifecycle_bus.transcript_delivery(),
        workspace_id: owner.workspace_id.clone(),
        local_project_id: l.project_id.clone(),
        local_task_id: l.task_id.clone(),
        local_run_id: l.run_id.clone(),
        issue_id: task.issue_id,
        title: task.title,
        started_at: chrono::Utc::now().to_rfc3339(),
        issue_kind: task.issue_kind,
        run_mode: source.run_mode.clone(),
        dpms_required: task.dpms_required == Some(true),
        claim_system_story_id: task.system_story_id,
        confirmed_dpms_report: None,
        rejected_dpms_report: None,
    };
    if worker(&app, &offer)? != source.worker {
        return Err(unavailable());
    }
    {
        // Keep the binding stable across the checkpoint CAS and active registration,
        // but never hold the runtime lock over disk I/O or either lock over launch.
        let _binding = sync
            .current_binding(source.generation)
            .map_err(remote_error)?;
        if source.active(handle, &scope)?.is_some() || !reporter.is_current() {
            return Err(unavailable());
        }
        source.transfer(&app, &offer, &source.parent, &task.id)?;
        let registered = scope
            .checked_state(TaskRunCheck::Launching(active.issue_id.as_deref()))
            .and_then(|mut state| {
                if state.launching_tasks.get(&reservation.key) != Some(&active.issue_id)
                    || state.active_runs.contains_key(&task.id)
                    || state.completing.contains(&task.id)
                {
                    return Err(MulticaError::ClaimConflict);
                }
                state.register_active_run(&task.id, active.clone());
                Ok(())
            });
        if let Err(error) = registered {
            source.rollback(&app, &offer, &task.id);
            return Err(remote_error(error));
        }
    }
    resume_bound(
        handle,
        (app, offer, input),
        source,
        &task.id,
        &active,
        || reporter.try_commit(),
    )
}

pub(crate) async fn execute<R: Runtime>(
    handle: &AppHandle<R>,
    app: App,
    offer: RuntimeResumeOffer,
    input: RuntimeResumeInput,
) -> CommandResult<(RuntimeResumeResult, RunState)> {
    let desktop = handle.clone();
    // Local and already-owned runs need no network round trip. Keep the local
    // reservation in this blocking job through the launch, with no second queue hop.
    let prepared = spawn_blocking_command(move || {
        let Some(current) = source(&desktop, &app, &offer)? else {
            return app
                .execute_runtime_resume(offer, input)
                .map_err(runtime_resume_error)
                .map(Break);
        };
        if let Some((active, verify)) = current.live_claim(&desktop)? {
            return resume_bound(
                &desktop,
                (app, offer, input),
                &current,
                &current.parent,
                &active,
                verify,
            )
            .map(Break);
        }
        // A missing snapshot, agent or role must not consume the last retry.
        // Core revalidates after the network round trip, at actual admission.
        app.preflight_runtime_resume(&offer.locator.task_id, &offer.locator.run_id)
            .map_err(|_| unavailable())?;
        Ok(Continue((app, offer, input, current)))
    })
    .await?;
    let (app, offer, input, source) = match prepared {
        Break(result) => return Ok(result),
        Continue(retry) => retry,
    };
    let sync = handle.state::<WorkspaceSync>();
    let shared = handle.state::<SharedMulticaState>();
    let desktop = handle.state::<DesktopState>();
    let registry = handle
        .try_state::<transcript::TranscriptRegistry>()
        .ok_or_else(unavailable)?;
    let owner = source.owner();
    let generation = source.generation;
    let (parent, context, client) = TaskExecutionScope::capture(
        &sync,
        &shared,
        &desktop,
        generation,
        &owner.workspace_id,
        &source.parent,
        Some(&owner.runtime_id),
    )
    .map_err(command_error)?;
    if transcript::origin(&context.config).as_ref() != Some(&owner.origin)
        || registry
            .connection(generation)
            .is_none_or(|token| token.is_cancelled())
    {
        return Err(unavailable());
    }
    let (task, reservation) = parent.claim_retry(&client, owner).await.map_err(|error| {
        if matches!(error, MulticaError::TokenInvalid(_)) {
            crate::multica::loop_::observe_token_invalid(handle, generation);
        }
        remote_error(error)
    })?;
    let remote = task.id.clone();
    let child = TaskExecutionScope {
        task: &remote,
        ..parent
    };
    let admission = spawn_blocking_command({
        let handle = handle.clone();
        let remote = remote.clone();
        let parent = source.parent.clone();
        move || {
            let l = &offer.locator;
            let usage = transcript::resume_usage_boundary(
                &app.paths.run_dir(&l.task_id, &l.run_id),
                app.resume_usage_attempt_dirs(&l.task_id, &l.run_id),
            );
            let reporter = transcript::admit_run(
                &handle,
                generation,
                &l.project_id,
                &remote,
                &l.task_id,
                &l.run_id,
                None,
                transcript::UsageClaim::Reused(usage),
                Some(&parent),
                false,
            )
            .map_err(remote_error)?
            .ok_or_else(unavailable)?;
            Ok((app, offer, reporter))
        }
    })
    .await;
    let (app, offer, reporter) = match admission {
        Ok(value) => value,
        Err(error) => {
            release_after_run_start_failure(&client, &child.runtime, &remote).await;
            return Err(error);
        }
    };
    start(&client, &child, task.issue_id.as_deref()).await?;
    let desktop = handle.clone();
    let settled = spawn_blocking_command(move || {
        let result = launch(
            &desktop,
            (app, offer, input),
            &source,
            task,
            &reservation,
            reporter,
        );
        // Keep both reservations until any server compensation has finished.
        Ok((result, source._local, reservation))
    })
    .await;
    if !settled.as_ref().is_ok_and(|(result, ..)| launched(result)) {
        fail_after_run_start_failure(&client, &remote).await;
    }
    if sync.current_binding(generation).is_ok() {
        bridge::emit_remote_tasks_updated(handle);
    }
    settled?.0
}
