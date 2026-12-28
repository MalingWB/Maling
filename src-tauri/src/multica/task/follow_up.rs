//! A follow-up owns exactly one admitted ACP turn, never the completed Run.
use super::{
    ActiveRemoteRun, AppHandle, Arc, Binding, ConversationRunLocatorVm, MulticaRuntimeState,
    OnceLock, RunState, RunStatus, Runtime, SharedMulticaState, bridge,
    delivery_actions::{ManagedRun, resolve_run, unavailable},
    pending,
};
use crate::commands::{CommandResult, command_error};
use gold_band::{acp::events::AcpLifecycleOwner, app::App, domain::RunOutcome};

/// Reuse active_runs for the submit interlock and remote cancellation. This
/// guard stays on the command stack, not on App clones retained by ACP.
pub(crate) struct Turn<R: Runtime> {
    handle: AppHandle<R>,
    shared: SharedMulticaState,
    pub(super) binding: Arc<Binding>,
}

impl<R: Runtime> Turn<R> {
    pub(super) fn reserve(handle: &AppHandle<R>, managed: &ManagedRun<R>) -> CommandResult<Self> {
        let run = &managed.snapshot;
        if run.status != RunStatus::Completed || run.outcome != Some(RunOutcome::Success) {
            return Err(unavailable());
        }
        let pinned = &managed.pinned;
        let mut binding = Binding {
            target: pinned.target(),
            registration: pinned.registration.clone(),
            auto_target: None,
            run: OnceLock::new(),
            control: Default::default(),
        };
        binding.control.follow_up = true;
        let binding = Arc::new(binding);
        let active = ActiveRemoteRun {
            transcript_delivery: managed
                .local
                .lifecycle_bus
                .local_only_producer()
                .transcript_delivery(),
            workspace_id: binding.target.scope.workspace_id.clone(),
            local_project_id: managed.local.paths.project_id.clone(),
            local_task_id: run.task_id.clone(),
            local_run_id: run.id.clone(),
            issue_id: None,
            title: None,
            started_at: run.started_at.clone(),
            issue_kind: None,
        };
        if !binding.with_current(handle, &pinned.shared, |state| {
            state.register_delivery(&binding.target.remote_task_id, active, &binding)
        }) {
            return Err(pending::conflict());
        }
        Ok(Self {
            handle: handle.clone(),
            shared: pinned.shared.clone(),
            binding,
        })
    }
}

impl<R: Runtime> Drop for Turn<R> {
    fn drop(&mut self) {
        // Follow-up does not emit a second RunCompleted for the original run.
        if MulticaRuntimeState::lock_degraded(&self.shared).is_some_and(|mut state| {
            state.finish_worker(&self.binding.target.remote_task_id, &self.binding, false)
        }) {
            bridge::emit_remote_tasks_updated(&self.handle);
        }
    }
}

pub(crate) fn bind<R: Runtime>(
    handle: &AppHandle<R>,
    app: App,
    run: Option<&RunState>,
    owner: &AcpLifecycleOwner,
    current_root: bool,
) -> CommandResult<(App, Option<Turn<R>>)> {
    let Some(run) = run.filter(|run| run.execution.remote_managed == Some(true)) else {
        return Ok((app, None));
    };
    if !current_root {
        return Err(unavailable());
    }
    let locator = ConversationRunLocatorVm {
        project_id: app.paths.project_id.clone(),
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        run_id: run.id.clone(),
    };
    let managed = resolve_run(handle, &locator)?.ok_or_else(unavailable)?;
    if managed.snapshot.uuid != run.uuid || managed.snapshot.execution != run.execution {
        return Err(unavailable());
    }
    let turn = Turn::reserve(handle, &managed)?;
    let record = managed.current_record()?;
    let target = managed.pinned.target();
    let gateway = managed.gateway;
    let rules = gateway.node_rules(&target).ok_or_else(unavailable)?;
    // The claim may have sat idle since the last turn. Never restart an ended task.
    match gateway.task_live(&target) {
        Some(true) => (),
        ended => {
            if ended == Some(false) {
                gateway.forget_claim(&target);
                super::interventions::retire_draft(&managed.local, &record.task);
            }
            return Err(unavailable());
        }
    }
    let binding = turn.binding.clone();
    let task = record.task.clone();
    let _ = binding.control.task.set(task.clone());
    let schema = record.output_schema.clone();
    let shared = turn.shared.clone();
    let desktop = handle.clone();
    let bus = app.lifecycle_bus.local_only_producer();
    let app = app
        .with_lifecycle_bus(bus)
        .with_live_remote_execution(move |run| {
            run.task_uuid.as_ref() == Some(&task.owner.task_uuid)
                && run.uuid.as_ref() == Some(&task.owner.run_uuid)
                && binding.active(&desktop, &shared)
                && gateway.live(&target, &task, schema.as_deref())
        })
        .with_remote_follow_up_delivery(
            run,
            owner.clone(),
            record.task.clone(),
            record.output_schema,
            rules,
            record.revision,
            move |_| Some(record.task.clone()),
        )
        .map_err(command_error)?;
    bridge::emit_remote_tasks_updated(handle);
    Ok((app, Some(turn)))
}
