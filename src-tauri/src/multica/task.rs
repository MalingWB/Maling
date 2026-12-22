//! Backend-only worker. The injected gateway owns remote admission and transport;
//! neither a desktop registration nor a local Run authorizes a remote write.

use std::sync::{Arc, OnceLock};

use anyhow::{Result, ensure};
use gold_band::{
    app::{
        CreateConversationTaskCommand,
        multica_task::{self, Claim, Gateway, Outcome, Target},
        observability::TranscriptDelivery,
    },
    domain::RunStatus,
    multica_delivery::local::{DeliveryTask, StoreError, SubmissionReply, SubmissionRequest},
    runtime::RunState,
};
use tauri::{AppHandle, Manager, Runtime};

use super::{
    MulticaError, bridge,
    loop_::WorkspaceSync,
    state::{ActiveRemoteRun, MulticaRuntimeState, SharedMulticaState},
    transcript,
};
use crate::state::DesktopState;

#[cfg(test)]
mod tests;

/// Capture the registration before scheduling: the blocking pool may be busy
/// while an identical runtime ID is returned by a different registration.
pub(crate) async fn run<R: Runtime>(
    app: &AppHandle<R>,
    project_id: &str,
    target: Target,
    command: CreateConversationTaskCommand,
    gateway: Arc<dyn Gateway>,
) -> Result<Outcome> {
    let shared = bridge::shared_multica_state(app).ok_or(MulticaError::RuntimeOffline)?;
    let registration = shared
        .try_lock()
        .ok()
        .and_then(|state| state.runtime_ids.get(&target.scope.workspace_id).cloned())
        .filter(|id| id.as_ref() == target.scope.runtime_id)
        .ok_or(MulticaError::RuntimeOffline)?;
    let binding = Arc::new(Binding {
        target: target.clone(),
        registration,
        run: OnceLock::new(),
    });
    let project_id = project_id.to_owned();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app
            .try_state::<DesktopState>()
            .ok_or(MulticaError::RuntimeOffline)?;
        let worker = crate::commands::resolve_command_app(&desktop, Some(&project_id))
            .map_err(|_| StoreError::InvalidSource)?;
        ensure!(
            worker.paths.project_id == project_id,
            StoreError::InvalidSource
        );
        crate::conversation_workspace::validate_runtime_workspace_access(
            &project_id,
            worker.paths.repo_root.as_str(),
        )
        .map_err(|_| StoreError::InvalidSource)?;
        worker.paths.validate_project_manifest()?;
        // Preserve desktop lifecycle subscribers without borrowing a transcript
        // reporter or usage baseline that happens to have the same local IDs.
        let local_bus = worker.lifecycle_bus.local_only_producer();
        let worker = worker.with_lifecycle_bus(local_bus);
        let gateway = Arc::new(DesktopGateway {
            app: app.clone(),
            shared,
            binding,
            gateway,
            delivery: worker.lifecycle_bus.transcript_delivery(),
        });
        // The guard belongs to the blocking operation, not to its async waiter
        // or to any App clones retained by provider callbacks.
        let mut guard = WorkerGuard {
            gateway: &gateway,
            completed: false,
        };
        let outcome = multica_task::run(&worker, target, command, gateway.clone())?;
        guard.completed = outcome.run.status == RunStatus::Completed;
        Ok(outcome)
    })
    .await?
}

/// No PAT or task credential is stored in the desktop mapping.
pub(super) struct Binding {
    target: Target,
    registration: Arc<str>,
    pub(super) run: OnceLock<ActiveRemoteRun>,
}

impl Binding {
    // Fail closed on contention. In particular, live() can run under a delivery
    // writer and must not wait for a settings transaction or perform any I/O.
    fn with_current<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        shared: &SharedMulticaState,
        f: impl FnOnce(&mut MulticaRuntimeState) -> bool,
    ) -> bool {
        let Some(sync) = app.try_state::<WorkspaceSync>() else {
            return false;
        };
        let Ok(generation) = sync.try_binding() else {
            return false;
        };
        let scope = &self.target.scope;
        if *generation != self.target.generation {
            return false;
        }
        let Some(desktop) = app.try_state::<DesktopState>() else {
            return false;
        };
        let member = desktop.try_read_config(|config| {
            config
                .desktop_multica_pat
                .as_deref()
                .is_some_and(|pat| !pat.trim().is_empty())
                && config
                    .desktop_multica_workspaces
                    .iter()
                    .any(|ws| ws.id == scope.workspace_id)
                && transcript::origin(config).as_ref() == Some(&scope.origin)
        });
        if !matches!(member, Ok(Some(true))) {
            return false;
        }
        let Ok(mut state) = shared.try_lock() else {
            return false;
        };
        !state.auth_invalidated
            && !state
                .board_access
                .is_inaccessible(*generation, &scope.workspace_id)
            && state
                .runtime_ids
                .get(&scope.workspace_id)
                .is_some_and(|id| Arc::ptr_eq(id, &self.registration))
            && f(&mut state)
    }

    pub(super) fn active<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        shared: &SharedMulticaState,
    ) -> bool {
        self.with_current(app, shared, |state| {
            let remote = &self.target.remote_task_id;
            state
                .active_runs
                .get(remote)
                .and_then(|run| state.delivery_binding(remote, run))
                .is_some_and(|binding| Arc::ptr_eq(binding, self))
        })
    }
}

struct DesktopGateway<R: Runtime> {
    app: AppHandle<R>,
    shared: SharedMulticaState,
    binding: Arc<Binding>,
    gateway: Arc<dyn Gateway>,
    delivery: TranscriptDelivery,
}

impl<R: Runtime> DesktopGateway<R> {
    fn available(&self, target: &Target) -> bool {
        *target == self.binding.target
            && self.binding.with_current(&self.app, &self.shared, |state| {
                !state.active_runs.contains_key(&target.remote_task_id)
            })
    }
}

impl<R: Runtime> Gateway for DesktopGateway<R> {
    fn ready(&self, target: &Target) -> bool {
        self.available(target) && self.gateway.ready(target)
    }

    fn claim_queued(&self, target: &Target) -> Option<Claim> {
        if !self.available(target) {
            return None;
        }
        let claim = self.gateway.claim_queued(target)?;
        self.available(target).then_some(claim)
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        if !self.available(target) || !self.gateway.register(target, task, run) {
            return false;
        }
        let active = ActiveRemoteRun {
            transcript_delivery: self.delivery,
            workspace_id: task.owner.workspace_id.clone(),
            local_project_id: task.owner.project_id.clone(),
            local_task_id: run.task_id.clone(),
            local_run_id: run.id.clone(),
            issue_id: task.owner.issue_id.clone(),
            title: None,
            started_at: run.started_at.clone(),
            issue_kind: None,
        };
        let inserted = self.binding.with_current(&self.app, &self.shared, |state| {
            state.register_delivery(&target.remote_task_id, active, &self.binding)
        });
        if inserted {
            bridge::emit_remote_tasks_updated(&self.app);
        }
        inserted
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        // Never turn a confirmed start back into a refusal. The core accepts
        // both local IDs first, then rechecks authority before driving ACP.
        self.binding.active(&self.app, &self.shared) && self.gateway.start(target, task)
    }

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        self.binding.active(&self.app, &self.shared)
            && self.gateway.live(target, task, schema)
            && self.binding.active(&self.app, &self.shared)
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        if !self.binding.active(&self.app, &self.shared) {
            return SubmissionReply::Unknown;
        }
        self.gateway.send(target, request)
    }
}

struct WorkerGuard<'a, R: Runtime> {
    gateway: &'a DesktopGateway<R>,
    completed: bool,
}

impl<R: Runtime> Drop for WorkerGuard<'_, R> {
    fn drop(&mut self) {
        let gw = self.gateway;
        let binding = &gw.binding;
        if binding.run.get().is_some()
            && MulticaRuntimeState::lock_degraded(&gw.shared).is_some_and(|mut state| {
                state.finish_worker(&binding.target.remote_task_id, binding, self.completed)
            })
        {
            bridge::emit_remote_tasks_updated(&gw.app);
        }
    }
}
