//! Only the worker that accepted the remote task can resume it. UI commands
//! signal that worker; they never install authority on a generic runtime App.
use super::{
    AppHandle, Arc, Binding, ConversationRunLocatorVm, DeliveryTask, DesktopGateway, DesktopState,
    Gateway, LaunchMode, Manager, OnceLock, RunState, RunStatus, Runtime, SharedMulticaState,
    Target, auto, bridge,
    delivery_actions::{blocking, resolve_run, unavailable},
    follow_up::Turn,
    gateway::task_live_from_status,
    pending,
};
use crate::{
    commands::{AttemptLocator, CommandResult, persist_active_session_stop},
    multica::client::MulticaClient,
};
use gold_band::{
    acp::events::AcpUiEvent,
    app::{
        AcpLiveEventContext, App,
        intervention::{
            InterventionCommand, InterventionCommandResult, InterventionCommandService,
            InterventionError, InterventionErrorCode, InterventionLocator,
            InterventionRequestIdentity,
        },
        is_run_continuable,
        multica_task::ResumeRequest,
        runtime_resume::{
            RuntimeResumeInput, RuntimeResumeKind, RuntimeResumeOffer, RuntimeResumeReadiness,
        },
    },
    domain::PauseReason,
    multica_delivery::local::DeliveryStore,
    storage::read_json,
};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const ABANDON_REASON: &str = "agent_blocked";

/// Transient signals on the existing binding, not a second Run lifecycle.
#[derive(Default)]
pub(super) struct Control {
    // Before any draft exists we still need the owner for stop/fail.
    pub task: OnceLock<DeliveryTask>,
    pub follow_up: bool,
    stopped: AtomicBool,
    // Fence a delayed status check against a later pause of the same worker.
    resume: Mutex<Option<(u64, mpsc::SyncSender<ResumeRequest>)>>,
    interaction: Mutex<Option<Arc<Interaction>>>,
}

impl Control {
    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    pub fn waiting(&self) -> bool {
        !self.stopped() && self.resume.try_lock().is_ok_and(|s| s.is_some())
    }
    fn stop(&self) -> bool {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return false;
        }
        // Closing the only sender also wakes an already paused worker.
        if let Ok(mut pending) = self.resume.lock() {
            pending.take();
        }
        true
    }
    fn attention(&self) -> bool {
        self.waiting()
            || (!self.stopped() && self.interaction.try_lock().is_ok_and(|i| i.is_some()))
    }
}

// The ACP client waits synchronously for one reply per active worker. The
// command service remains authoritative for the actual request and revision.
struct Interaction {
    locator: InterventionLocator,
    request: InterventionRequestIdentity,
    answering: AtomicBool,
}

pub(super) fn observer<R: Runtime>(
    app: &AppHandle<R>,
    binding: &Arc<Binding>,
    bus: gold_band::app::observability::RuntimeLifecycleBus,
) -> impl Fn(&AcpLiveEventContext, &AcpUiEvent) + Send + Sync + Clone + 'static + use<R> {
    let weak = Arc::downgrade(binding);
    let app = app.clone();
    move |context: &AcpLiveEventContext, event: &AcpUiEvent| {
        if matches!(
            event.kind.as_str(),
            "permissionRequest" | "elicitationRequest"
        ) && let Some(b) = weak.upgrade()
        {
            observe(&app, &b, context, event, Some(&bus));
        }
    }
}

fn by_run<R: Runtime>(
    app: &AppHandle<R>,
    project: &str,
    task: &str,
    run: &str,
) -> Option<Arc<Binding>> {
    let shared = bridge::shared_multica_state(app)?;
    let state = shared.lock().ok()?;
    let (remote, active) = state.find_active_run_by_local(project, task, run).ok()??;
    state.delivery_binding(remote, active).cloned()
}

pub(crate) fn observe_follow_up<R: Runtime>(
    app: &AppHandle<R>,
    project: &str,
    context: &AcpLiveEventContext,
    event: &AcpUiEvent,
) {
    if matches!(
        event.kind.as_str(),
        "permissionRequest" | "elicitationRequest"
    ) && let Some(b) = by_run(app, project, &context.task_id, &context.run_id)
        && b.control.follow_up
    {
        observe(app, &b, context, event, None);
    }
}

fn observe<R: Runtime>(
    app: &AppHandle<R>,
    b: &Arc<Binding>,
    context: &AcpLiveEventContext,
    event: &AcpUiEvent,
    initial_bus: Option<&gold_band::app::observability::RuntimeLifecycleBus>,
) {
    if event.status.as_deref() != Some("pending") {
        return;
    }
    let Some((task, active)) = b.control.task.get().zip(b.run.get()) else {
        return;
    };
    if context.task_uuid.as_ref() != Some(&task.owner.task_uuid)
        || context.task_id != active.local_task_id
        || context.run_id != active.local_run_id
        // This notification has no replay. Wait for the short in-memory
        // binding read instead of dropping it on a transient try_lock miss;
        // the response path separately rechecks registration and claim.
        || !by_run(app, &task.owner.project_id, &context.task_id, &context.run_id)
            .is_some_and(|current| Arc::ptr_eq(&current, b))
    {
        return;
    }
    let request = match event.kind.as_str() {
        "permissionRequest" => {
            let Some(id) = event
                .raw
                .as_ref()
                .and_then(|r| r.get("requestId"))
                .and_then(|id| id.as_str())
                .filter(|id| !id.trim().is_empty())
            else {
                return;
            };
            InterventionRequestIdentity::Permission {
                request_id: id.to_owned(),
            }
        }
        "elicitationRequest" if !event.id.trim().is_empty() => {
            InterventionRequestIdentity::Elicitation {
                elicitation_id: event.id.clone(),
            }
        }
        _ => return,
    };
    let locator = InterventionLocator {
        project_id: task.owner.project_id.clone(),
        task_id: context.task_id.clone(),
        run_id: context.run_id.clone(),
        round_id: context.round_id.clone(),
        node_id: context.node_id.clone(),
        attempt_id: context.attempt_id.clone(),
        outer_node_id: context.outer_node_id.clone(),
        outer_attempt_id: context.outer_attempt_id.clone(),
    };
    {
        let Ok(mut current) = b.control.interaction.lock() else {
            return;
        };
        if b.control.stopped()
            || current.as_ref().is_some_and(|i| {
                i.locator == locator && i.request == request && !i.answering.load(Ordering::Acquire)
            })
        {
            return;
        }
        if b.auto_target.is_some() {
            auto::set_waiting(app, &b.target.remote_task_id, true);
        }
        *current = Some(Arc::new(Interaction {
            locator,
            request,
            answering: AtomicBool::new(false),
        }));
    }
    // The initial managed run uses the transcript observer, not the ordinary
    // desktop ACP emitter. Follow-ups already publish these events there.
    if let Some(bus) = initial_bus {
        let project = &task.owner.project_id;
        crate::commands::maybe_emit_permission_intervention(bus, project, None, context, event);
        crate::commands::maybe_emit_elicitation_intervention(bus, project, None, context, event);
    }
    bridge::emit_remote_tasks_updated(app);
}

fn busy() -> InterventionError {
    InterventionError {
        code: InterventionErrorCode::InterventionBusy,
        retryable: true,
        details: Default::default(),
    }
}

pub(crate) fn answer(
    handle: Option<&AppHandle>,
    app: &App,
    command: InterventionCommand,
) -> Result<InterventionCommandResult, InterventionError> {
    let service = InterventionCommandService::new(app);
    let Some(handle) = handle else {
        return service.execute(command);
    };
    let l = &command.locator;
    let Some(b) = by_run(handle, &l.project_id, &l.task_id, &l.run_id) else {
        return service.execute(command);
    };
    let locator = command.locator.clone();
    let request = command.request.clone();
    with_answer(handle, &b, &locator, &request, || service.execute(command))
}

pub(super) fn with_answer<R: Runtime, T>(
    app: &AppHandle<R>,
    b: &Arc<Binding>,
    locator: &InterventionLocator,
    request: &InterventionRequestIdentity,
    execute: impl FnOnce() -> Result<T, InterventionError>,
) -> Result<T, InterventionError> {
    if !bridge::shared_multica_state(app).is_some_and(|s| b.active(app, &s))
        || !app
            .try_state::<Arc<dyn Gateway>>()
            .is_some_and(|g| g.holds_claim(&b.target))
    {
        return Err(busy());
    }
    let interaction = {
        let current = b.control.interaction.lock().map_err(|_| busy())?;
        let pending = current
            .as_ref()
            .filter(|i| &i.locator == locator && &i.request == request)
            .ok_or_else(busy)?;
        if b.control.stopped()
            || pending.answering.load(Ordering::Acquire)
            || (b.auto_target.is_some() && !auto::set_waiting(app, &b.target.remote_task_id, false))
        {
            return Err(busy());
        }
        pending.answering.store(true, Ordering::Release);
        pending.clone()
    };
    // Do not hold a lock across the canonical response write. The next ACP
    // request can already be pending before this call returns.
    let result = execute();
    if let Ok(mut current) = b.control.interaction.lock()
        && current
            .as_ref()
            .is_some_and(|i| Arc::ptr_eq(i, &interaction))
    {
        if result.is_ok() {
            current.take();
        } else {
            if b.auto_target.is_some() {
                auto::set_waiting(app, &b.target.remote_task_id, true);
            }
            interaction.answering.store(false, Ordering::Release);
        }
    }
    bridge::emit_remote_tasks_updated(app);
    result
}

pub(super) fn binding(shared: &SharedMulticaState, remote: &str) -> Option<Arc<Binding>> {
    let state = shared.try_lock().ok()?;
    state
        .delivery_binding(remote, state.active_runs.get(remote)?)
        .cloned()
}

pub(crate) fn needs_attention<R: Runtime>(app: &AppHandle<R>, remote: &str) -> bool {
    bridge::shared_multica_state(app)
        .and_then(|shared| binding(&shared, remote))
        .is_some_and(|binding| binding.control.attention())
}

pub(super) fn wait<R: Runtime>(
    worker: &DesktopGateway<R>,
    target: &Target,
    task: &DeliveryTask,
    run: &RunState,
    mode: LaunchMode,
) -> Option<ResumeRequest> {
    let b = &worker.binding;
    if !is_run_continuable(run)
        || b.target != *target
        || b.control.task.get() != Some(task)
        || !b.active(&worker.app, &worker.shared)
    {
        return None;
    }
    if let Ok(mut pending) = b.control.interaction.lock() {
        pending.take();
    }
    let (tx, rx) = mpsc::sync_channel(1);
    {
        let mut pending = b.control.resume.lock().ok()?;
        if b.control.stopped() || pending.is_some() {
            return None;
        }
        if mode == LaunchMode::Automatic {
            auto::set_waiting(&worker.app, &target.remote_task_id, true);
        }
        *pending = Some((run.execution.revision, tx));
    }
    bridge::emit_remote_tasks_updated(&worker.app);
    loop {
        match rx.recv_timeout(CHECK_INTERVAL) {
            Ok(request) => {
                return (b.active(&worker.app, &worker.shared)
                    && worker.gateway.holds_claim(target))
                .then_some(request);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // The runtime can outlive the task credential. Check the token
                // table independently, never under the shared registration lock.
                if worker.gateway.claim_lost(target) {
                    b.control.stop();
                    return None;
                }
                // A settings writer holding a lock is not cancellation.
                if let Ok(state) = worker.shared.try_lock() {
                    let remote = &target.remote_task_id;
                    let same = state
                        .active_runs
                        .get(remote)
                        .and_then(|r| state.delivery_binding(remote, r))
                        .is_some_and(|current| Arc::ptr_eq(current, b))
                        && state
                            .runtime_ids
                            .get(&target.scope.workspace_id)
                            .is_some_and(|r| Arc::ptr_eq(r, &b.registration));
                    if !same {
                        return None;
                    }
                }
            }
        }
    }
}

/// One wake-up slot for the delivery notice and the conversation composer.
fn dispatch_resume<R: Runtime>(
    app: &AppHandle<R>,
    run: &ConversationRunLocatorVm,
    request: ResumeRequest,
) -> CommandResult<()> {
    let managed = resolve_run(app, run)?.ok_or_else(unavailable)?;
    let b = managed
        .active()
        .filter(|b| b.control.waiting() && is_run_continuable(&managed.snapshot))
        .ok_or_else(pending::conflict)?;
    if let ResumeRequest::WithInput { offer, .. } = &request {
        let l = &offer.locator;
        if offer.kind != RuntimeResumeKind::ContinueCurrentAttempt
            || l.outer_node_id.is_some()
            || l.outer_attempt_id.is_some()
        {
            return Err(unavailable());
        }
        let inspected = managed
            .local
            .inspect_runtime_resume_with_state(l.clone(), &managed.snapshot, None)
            .map_err(crate::commands::runtime_resume_error)?;
        if inspected.offer != *offer || inspected.readiness != RuntimeResumeReadiness::Ready {
            return Err(pending::conflict());
        }
    }
    if managed.gateway.task_live(&b.target) != Some(true)
        || !managed.gateway.holds_claim(&b.target)
        || !b.active(app, &managed.pinned.shared)
    {
        return Err(unavailable());
    }
    {
        let mut pending = b.control.resume.lock().map_err(|_| unavailable())?;
        if b.control.stopped()
            || pending
                .as_ref()
                .is_none_or(|(revision, _)| *revision != managed.snapshot.execution.revision)
        {
            return Err(pending::conflict());
        }
        if b.auto_target.is_some() && !auto::set_waiting(app, &b.target.remote_task_id, false) {
            return Err(pending::conflict());
        }
        let (_, sender) = pending.take().ok_or_else(pending::conflict)?;
        sender.send(request).map_err(|_| pending::conflict())?;
    }
    bridge::emit_remote_tasks_updated(app);
    Ok(())
}

/// Called on the command blocking pool. Only await the worker's launch ACK,
/// never the execution or delivery, and never while holding the binding lock.
pub(crate) fn resume_with_input<R: Runtime>(
    app: &AppHandle<R>,
    offer: RuntimeResumeOffer,
    input: RuntimeResumeInput,
) -> CommandResult<RunState> {
    let run = ConversationRunLocatorVm {
        project_id: offer.locator.project_id.clone(),
        task_id: offer.locator.task_id.clone(),
        task_uuid: Some(offer.source_identity.task_uuid.clone()),
        run_id: offer.locator.run_id.clone(),
    };
    let (started, ack) = mpsc::channel();
    dispatch_resume(
        app,
        &run,
        ResumeRequest::WithInput {
            offer,
            input,
            started,
        },
    )?;
    ack.recv().map_err(|_| unavailable())?.map_err(|info| {
        crate::commands::command_error(gold_band::runtime_error::runtime_error(info))
    })
}

#[tauri::command]
pub(crate) async fn continue_remote_task<R: Runtime>(
    app: AppHandle<R>,
    run: ConversationRunLocatorVm,
) -> CommandResult<()> {
    blocking(move || dispatch_resume(&app, &run, ResumeRequest::Continue)).await
}

/// A confirmed remote end retires a still editable row. Never overwrite the
/// evidence of a submission in progress or an ambiguous previous write.
pub(super) fn retire_draft(local: &App, task: &DeliveryTask) {
    if let Ok(store) = DeliveryStore::open(&local.paths)
        && let Ok(Some(row)) = store.load(&task.owner, &task.remote_task_id)
        && row.task == *task
        && row.replaceable()
    {
        let _ = store.mark_remote_ended(task, row.revision);
    }
}

/// Shared Stop admission handles both running workers and an ACP follow-up
/// on an already completed run. No stale local locator can stop another run.
fn stop_local(local: &App, b: &Binding) -> CommandResult<()> {
    let active = b.run.get().ok_or_else(unavailable)?;
    let task = b.control.task.get().ok_or_else(unavailable)?;
    let snapshot: RunState = read_json(
        &local
            .paths
            .run_file(&active.local_task_id, &active.local_run_id),
    )
    .map_err(|_| unavailable())?;
    if local.paths.project_id != task.owner.project_id
        || snapshot.task_id != active.local_task_id
        || snapshot.id != active.local_run_id
        || snapshot.task_uuid.as_ref() != Some(&task.owner.task_uuid)
        || snapshot.uuid.as_ref() != Some(&task.owner.run_uuid)
        || snapshot.execution.remote_managed != Some(true)
    {
        return Err(unavailable());
    }
    if snapshot.status == RunStatus::Running || b.control.follow_up {
        if let Some(cursor) = snapshot.current_execution_locator() {
            let locator = AttemptLocator::new(
                snapshot.task_id,
                snapshot.id,
                cursor.round_id,
                cursor.node_id,
                cursor.attempt_id,
                None,
                None,
            );
            persist_active_session_stop(local, &locator, &uuid::Uuid::new_v4().to_string())?;
        } else if snapshot.status == RunStatus::Running {
            local
                .run_pause(
                    &snapshot.task_id,
                    &snapshot.id,
                    PauseReason::ProcessInterrupted,
                )
                .map_err(crate::commands::command_error)?;
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn abandon_remote_task<R: Runtime>(
    app: AppHandle<R>,
    run: ConversationRunLocatorVm,
) -> CommandResult<()> {
    blocking(move || {
        let managed = resolve_run(&app, &run)?.ok_or_else(unavailable)?;
        let _idle;
        let active = managed.active();
        let running = active.is_some();
        let b = if let Some(active) = active {
            // An automatic worker may be submitting after local completion.
            if managed.snapshot.status == RunStatus::Completed && !active.control.follow_up {
                return Err(pending::conflict());
            }
            active
        } else {
            // Reserve the idle slot before reading the draft so neither a
            // submission nor a new turn can overlap the abandonment.
            _idle = Turn::reserve(&app, &managed)?;
            let record = managed.current_record()?;
            let _ = _idle.binding.control.task.set(record.task);
            _idle.binding.clone()
        };
        let task = b.control.task.get().ok_or_else(unavailable)?;
        if !managed.gateway.holds_claim(&b.target)
            || !b.active(&app, &managed.pinned.shared)
            || !b.control.stop()
        {
            return Err(unavailable());
        }
        let stopped = if running {
            stop_local(&managed.local, &b)
        } else {
            Ok(())
        };
        let accepted = b.with_current(&app, &managed.pinned.shared, |_| true)
            && managed
                .gateway
                .fail(&b.target, task, ABANDON_REASON, ABANDON_REASON);
        if accepted {
            retire_draft(&managed.local, task);
        } else {
            managed.gateway.forget_claim(&b.target);
        }
        bridge::emit_remote_tasks_updated(&app);
        stopped?;
        accepted.then_some(()).ok_or_else(unavailable)
    })
    .await
}

/// A completed manual worker relinquishes active_runs, not its claim. Probe
/// only this bounded token table, never the local delivery history.
async fn poll_idle<R: Runtime>(
    app: AppHandle<R>,
    shared: SharedMulticaState,
    gateway: Arc<dyn Gateway>,
    client: MulticaClient,
    target: Target,
) {
    let idle = {
        let (app, gateway, target) = (app.clone(), gateway.clone(), target.clone());
        move || {
            super::with_registration(
                &app,
                &shared,
                &target.scope.workspace_id,
                target.generation,
                super::Access::Required,
                |origin, registration, state| {
                    origin == target.scope.origin
                        && registration.runtime_id == target.scope.runtime_id
                        && !state.active_runs.contains_key(&target.remote_task_id)
                },
            )
            .unwrap_or(false)
                && gateway.holds_claim(&target)
        }
    };
    if !idle() {
        return;
    }
    let Ok(status) = client.daemon_task_status(&target.remote_task_id).await else {
        return;
    };
    if task_live_from_status(status.as_deref()) != Some(false) || !idle() {
        return;
    }
    let handle = app.clone();
    let key = target.clone();
    let retired = tauri::async_runtime::spawn_blocking(move || -> Option<()> {
        let desktop = handle.try_state::<DesktopState>()?;
        let store = DeliveryStore::open(&desktop.app().ok()?.paths).ok()?;
        // A rejected manifest can leave a live claim without any pending item.
        // Only on a confirmed terminal status, look up this exact delivery key.
        if let Some(record) = store
            .load_scoped(|| idle().then(|| key.scope.clone()), &key.remote_task_id)
            .ok()?
        {
            // A concurrent submission owns its own terminal transition. Leave
            // accepted or uncertain evidence untouched when dropping authority.
            if record.submission.state
                == gold_band::multica_delivery::local::SubmissionState::Sending
                || !idle()
            {
                return None;
            }
            if record.replaceable() {
                store
                    .mark_remote_ended(&record.task, record.revision)
                    .ok()?;
            }
        }
        idle().then_some(())
    })
    .await;
    if matches!(retired, Ok(Some(()))) {
        gateway.forget_claim(&target);
        bridge::emit_remote_tasks_updated(&app);
        if status.as_deref() == Some("cancelled") {
            let _ = client.daemon_cancel_ack(&target.remote_task_id).await;
        }
    }
}

/// Called by the single-flight heartbeat. Only in-flight managed bindings are
/// probed; an HTTP failure or an unknown status never implies cancellation.
pub(crate) async fn poll<R: Runtime>(app: AppHandle<R>, client: MulticaClient, generation: u64) {
    let Some(shared) = bridge::shared_multica_state(&app) else {
        return;
    };
    let Some(gateway) = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|g| g.inner().clone())
    else {
        return;
    };
    let mut idle = gateway.started_claims();
    let bindings = {
        let Ok(state) = shared.try_lock() else { return };
        idle.retain(|t| {
            t.generation == generation && !state.active_runs.contains_key(&t.remote_task_id)
        });
        state
            .active_runs
            .iter()
            .filter_map(|(remote, run)| state.delivery_binding(remote, run))
            .filter(|b| b.target.generation == generation && b.control.task.get().is_some())
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut checks = tokio::task::JoinSet::new();
    for b in bindings {
        if checks.len() >= 4 {
            let _ = checks.join_next().await;
        }
        let (app, shared, gateway, client) =
            (app.clone(), shared.clone(), gateway.clone(), client.clone());
        checks.spawn(async move {
            if !b.active(&app, &shared) || !gateway.holds_claim(&b.target) {
                return;
            }
            let remote = &b.target.remote_task_id;
            let Ok(status) = client.daemon_task_status(remote).await else {
                return;
            };
            if task_live_from_status(status.as_deref()) != Some(false)
                || !b.active(&app, &shared)
                || !gateway.holds_claim(&b.target)
                || !b.control.stop()
            {
                return;
            }
            gateway.forget_claim(&b.target);
            let handle = app.clone();
            let stopped = b.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || -> CommandResult<()> {
                let desktop = handle.try_state::<DesktopState>().ok_or_else(unavailable)?;
                let active = stopped.run.get().ok_or_else(unavailable)?;
                let local =
                    crate::commands::resolve_command_app(&desktop, Some(&active.local_project_id))?;
                let result = stop_local(&local, &stopped);
                if let Some(task) = stopped.control.task.get() {
                    retire_draft(&local, task);
                }
                result
            })
            .await;
            bridge::emit_remote_tasks_updated(&app);
            if status.as_deref() == Some("cancelled") && b.with_current(&app, &shared, |_| true) {
                let _ = client.daemon_cancel_ack(remote).await;
            }
        });
    }
    for target in idle {
        if checks.len() >= 4 {
            let _ = checks.join_next().await;
        }
        checks.spawn(poll_idle(
            app.clone(),
            shared.clone(),
            gateway.clone(),
            client.clone(),
            target,
        ));
    }
    while checks.join_next().await.is_some() {}
}
