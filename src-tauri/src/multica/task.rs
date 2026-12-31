//! Backend-only worker. The injected gateway owns remote admission and transport;
//! neither a desktop registration nor a local Run authorizes a remote write.

use std::sync::{Arc, OnceLock};

use anyhow::{Result, ensure};
use gold_band::{
    app::{
        CreateConversationTaskCommand,
        multica_task::{self, Claim, Gateway, InputFile, LaunchError, LaunchMode, Outcome, Target},
        observability::TranscriptDelivery,
    },
    config::RemoteTranscriptOrigin,
    domain::RunStatus,
    multica_delivery::local::{
        CreateDefectReply, CreateDefectRequest, DeliveryTask, InputDir, InputsError, NodeState,
        StoreError, SubmissionReply, SubmissionRequest, UploadReply, UploadRequest,
        VerificationError, VerificationEvidence, VerificationRequest,
    },
    runtime::RunState,
};
use tauri::{AppHandle, Manager, Runtime};

use super::{
    MulticaError, bridge,
    loop_::WorkspaceSync,
    state::{ActiveRemoteRun, MulticaRuntimeState, RuntimeRegistration, SharedMulticaState},
    transcript,
};
use crate::{
    state::DesktopState,
    view_models_conversation::{ConversationRunLocatorVm, emit_conversation_run_started},
};

pub(super) use super::attention::notify_auto_attention;
pub(crate) mod auto;
pub(crate) mod board;
pub(crate) mod delivery_actions;
pub(crate) mod execute;
pub(crate) mod follow_up;
pub(crate) mod gateway;
pub(crate) mod interventions;
pub(crate) mod pending;
pub(crate) mod source;
#[cfg(test)]
mod tests;

/// Trusted worker fixtures drive the same pinned worker without an IPC waiter.
#[cfg(test)]
async fn run<R: Runtime>(
    app: &AppHandle<R>,
    project_id: &str,
    target: Target,
    command: CreateConversationTaskCommand,
    source_content: Option<&str>,
    gateway: Arc<dyn Gateway>,
) -> Result<Outcome> {
    let shared = bridge::shared_multica_state(app).ok_or(MulticaError::RuntimeOffline)?;
    let registration = shared
        .try_lock()
        .ok()
        .and_then(|state| state.runtime_ids.get(&target.scope.workspace_id).cloned())
        .filter(|registration| registration.runtime_id == target.scope.runtime_id)
        .ok_or(MulticaError::RuntimeOffline)?;
    let (started, _) = tokio::sync::oneshot::channel();
    let source_content = source_content.unwrap_or(&command.content).to_owned();
    run_pinned(
        app.clone(),
        project_id.to_owned(),
        target,
        command,
        Launch {
            mode: LaunchMode::Manual,
            auto_target: None,
            registration,
            source_content,
            started,
        },
        gateway,
    )
    .await
}

/// The preview and the one local launch receipt belong to the original registration,
/// never to whichever registration happens to be current after the queue wait.
struct Launch {
    mode: LaunchMode,
    auto_target: Option<auto::AutoTarget>,
    registration: Arc<RuntimeRegistration>,
    source_content: String,
    started: tokio::sync::oneshot::Sender<ConversationRunLocatorVm>,
}

async fn run_pinned<R: Runtime>(
    app: AppHandle<R>,
    project_id: String,
    target: Target,
    command: CreateConversationTaskCommand,
    launch: Launch,
    gateway: Arc<dyn Gateway>,
) -> Result<Outcome> {
    let shared = bridge::shared_multica_state(&app).ok_or(MulticaError::RuntimeOffline)?;
    let Launch {
        mode,
        auto_target,
        registration,
        source_content,
        started,
    } = launch;
    ensure!(
        match mode {
            LaunchMode::Manual => auto_target.is_none(),
            LaunchMode::Automatic =>
                auto_target.is_some()
                    && command.run_mode == gold_band::config::ConversationRunMode::Direct,
        },
        StoreError::InvalidSource
    );
    let binding = Arc::new(Binding {
        auto_target,
        control: Default::default(),
        target: target.clone(),
        registration,
        run: OnceLock::new(),
    });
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
            claim_read: Default::default(),
        });
        // The guard belongs to the blocking operation, not to its async waiter
        // or to any App clones retained by provider callbacks.
        let mut guard = WorkerGuard {
            gateway: &gateway,
            completed: false,
        };
        let outcome = multica_task::run(
            &worker,
            target,
            mode,
            &command,
            &source_content,
            gateway.clone(),
            |worker, run, task, content, schema| {
                let _ = gateway.binding.control.task.set(task.clone());
                let locator = ConversationRunLocatorVm {
                    project_id: project_id.clone(),
                    task_id: run.task_id.clone(),
                    task_uuid: run.task_uuid.clone(),
                    run_id: run.id.clone(),
                };
                // A lost IPC waiter does not cancel a server-confirmed run.
                let _ = started.send(locator);
                emit_conversation_run_started(
                    &worker,
                    &project_id,
                    &run.task_id,
                    &run.id,
                    command.run_mode,
                );
                bridge::emit_remote_tasks_updated(&app);
                // Pin daemon credentials now, never resolve them from the active
                // account at flush time. Admission failure only suppresses reporting.
                let observe =
                    interventions::observer(&app, &gateway.binding, worker.lifecycle_bus.clone());
                let without_report = |worker: gold_band::app::App| {
                    let observe = observe.clone();
                    (
                        worker.with_acp_live_update(Arc::new(move |context, event, _| {
                            observe(&context, &event);
                            Ok(())
                        })),
                        None,
                    )
                };
                let Some(registry) = app.try_state::<transcript::TranscriptRegistry>() else {
                    return without_report(worker);
                };
                let Some(client) = bridge::desktop_context(&app)
                    .filter(|ctx| {
                        transcript::origin(&ctx.config).as_ref() == Some(&task.owner.origin)
                    })
                    .and_then(|ctx| bridge::multica_client(&ctx))
                else {
                    return without_report(worker);
                };
                let target = &gateway.binding.target;
                let Some(reporting_stop) = gateway.gateway.reporting_stop(target, task) else {
                    return without_report(worker);
                };
                let active = Arc::downgrade(&gateway);
                let owner = task.clone();
                let schema = schema.map(<[u8]>::to_vec);
                let sender = Arc::new(move || {
                    let gateway = active.upgrade()?;
                    gateway
                        .live(&gateway.binding.target, &owner, schema.as_deref())
                        .then(|| client.clone())
                });
                match registry.managed(
                    target.generation,
                    &target.remote_task_id,
                    &target.scope.runtime_id,
                    sender,
                    reporting_stop,
                    content,
                    worker.paths.run_dir(&run.task_id, &run.id),
                ) {
                    Some(report) => report.attach(worker, run, observe.clone()),
                    None => without_report(worker),
                }
            },
        )?;
        guard.completed = outcome.run.status == RunStatus::Completed;
        Ok(outcome)
    })
    .await?
}

/// No PAT or task credential is stored in the desktop mapping.
pub(super) struct Binding {
    auto_target: Option<auto::AutoTarget>,
    control: interventions::Control,
    target: Target,
    registration: Arc<RuntimeRegistration>,
    pub(super) run: OnceLock<ActiveRemoteRun>,
}

#[derive(Clone, Copy)]
enum Access {
    /// Execution and delivery may already own a transaction; fail closed without waiting.
    Required,
    /// Non-blocking startup snapshot: contention is not proof of lost authority.
    Admission,
    /// Read-only board and pending commands run on a blocking worker without other locks.
    BoardRead,
    IssueDetail,
    BoardProbe,
}

// Only the blocking read paths may wait for an in-memory snapshot. Lock order is
// binding -> config (released) -> runtime. No guard escapes into HTTP or storage.
fn with_registration<R: Runtime, T>(
    app: &AppHandle<R>,
    shared: &SharedMulticaState,
    workspace: &str,
    generation: u64,
    access: Access,
    f: impl FnOnce(RemoteTranscriptOrigin, Arc<RuntimeRegistration>, &mut MulticaRuntimeState) -> T,
) -> Result<T, MulticaError> {
    let sync = app
        .try_state::<WorkspaceSync>()
        .ok_or(MulticaError::RuntimeOffline)?;
    let board_read = matches!(
        access,
        Access::BoardRead | Access::BoardProbe | Access::IssueDetail
    );
    let busy = || match access {
        Access::Admission => MulticaError::RuntimeBusy,
        _ => MulticaError::RuntimeOffline,
    };
    let binding = if board_read {
        sync.binding()?
    } else {
        sync.try_binding().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => busy(),
            _ => MulticaError::RuntimeOffline,
        })?
    };
    if *binding != generation {
        return Err(MulticaError::AuthFailed(String::new()));
    }
    let desktop = app
        .try_state::<DesktopState>()
        .ok_or(MulticaError::RuntimeOffline)?;
    let read_origin = |config: &gold_band::config::RuntimeConfig| {
        config
            .desktop_multica_pat
            .as_deref()
            .filter(|pat| !pat.trim().is_empty())?;
        config
            .desktop_multica_workspaces
            .iter()
            .find(|ws| ws.id == workspace)?;
        transcript::origin(config)
    };
    let origin = if board_read {
        desktop
            .read_config(read_origin)
            .map_err(|_| MulticaError::RuntimeOffline)?
    } else {
        desktop
            .try_read_config(read_origin)
            .map_err(|_| MulticaError::RuntimeOffline)?
            .ok_or_else(busy)?
    }
    .ok_or_else(|| MulticaError::AuthFailed(String::new()))?;
    let mut state = if board_read {
        shared.lock().map_err(|_| MulticaError::RuntimeOffline)?
    } else {
        shared.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => busy(),
            _ => MulticaError::RuntimeOffline,
        })?
    };
    if state.auth_invalidated {
        return Err(MulticaError::TokenInvalid(String::new()));
    }
    if state.board_access.is_inaccessible(generation, workspace)
        && !(matches!(access, Access::BoardProbe)
            && state.board_access.may_probe(generation, workspace))
    {
        return Err(MulticaError::AuthFailed(String::new()));
    }
    let registration = state
        .runtime_ids
        .get(workspace)
        .ok_or(MulticaError::RuntimeOffline)?
        .clone();
    Ok(f(origin, registration, &mut state))
}

impl Binding {
    fn with_current<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        shared: &SharedMulticaState,
        f: impl FnOnce(&mut MulticaRuntimeState) -> bool,
    ) -> bool {
        let scope = &self.target.scope;
        with_registration(
            app,
            shared,
            &scope.workspace_id,
            self.target.generation,
            Access::Required,
            |origin, id, state| {
                origin == scope.origin && Arc::ptr_eq(&id, &self.registration) && f(state)
            },
        )
        .unwrap_or(false)
    }

    pub(super) fn active<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        shared: &SharedMulticaState,
    ) -> bool {
        !self.control.stopped()
            && self.with_current(app, shared, |state| {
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
    // The reporter and producer must not race one another for the same
    // fail-closed try_lock probes. Only local reads, never I/O or callbacks
    // into ACP, are serialized for this single execution.
    claim_read: std::sync::Mutex<()>,
}

impl<R: Runtime> DesktopGateway<R> {
    fn available(&self, target: &Target) -> Result<()> {
        ensure!(*target == self.binding.target, MulticaError::RuntimeOffline);
        with_registration(
            &self.app,
            &self.shared,
            &target.scope.workspace_id,
            target.generation,
            Access::Admission,
            |origin, registration, state| {
                ensure!(
                    origin == target.scope.origin
                        && Arc::ptr_eq(&registration, &self.binding.registration),
                    MulticaError::RuntimeOffline
                );
                ensure!(
                    !state.active_runs.contains_key(&target.remote_task_id),
                    LaunchError::NotClaimable
                );
                Ok(())
            },
        )?
    }

    // Core installs its release guard only after this adapter returns the claim.
    fn check_claim(&self, target: &Target, claim: Claim) -> Result<Claim> {
        self.available(target).inspect_err(|_| {
            self.release(target);
        })?;
        Ok(claim)
    }

    /// The target is this worker's and its registration is still the current one. Used where
    /// no active run exists yet or it no longer matters.
    fn pinned(&self, target: &Target) -> bool {
        *target == self.binding.target
            && self.binding.with_current(&self.app, &self.shared, |_| true)
    }
}

impl<R: Runtime> Gateway for DesktopGateway<R> {
    fn ready(&self, target: &Target) -> Result<()> {
        self.available(target)?;
        self.gateway.ready(target)
    }

    fn claim_queued(&self, target: &Target, expected_registration: Option<&str>) -> Result<Claim> {
        ensure!(
            self.binding.auto_target.is_none(),
            LaunchError::NotClaimable
        );
        self.available(target)?;
        let id = self.binding.registration.registration_id.as_str();
        ensure!(
            expected_registration.is_none_or(|expected| expected == id),
            MulticaError::RuntimeOffline
        );
        self.check_claim(target, self.gateway.claim_queued(target, Some(id))?)
    }

    fn claim_queued_auto(&self, target: &Target) -> Result<Claim> {
        let preview = self
            .binding
            .auto_target
            .as_ref()
            .ok_or(LaunchError::NotClaimable)?;
        self.available(target)?;
        if ![
            &preview.project_id,
            &preview.issue_id,
            &preview.flow_node_run_id,
            &preview.run_id,
            &preview.node_id,
        ]
        .iter()
        .all(|id| !id.trim().is_empty())
            || preview.round == 0
        {
            return Err(LaunchError::NotClaimable.into());
        }
        let claim = self.check_claim(target, self.gateway.claim_queued_auto(target)?)?;
        if claim.target == *target
            && claim.auto_execute == Some(true)
            && claim.project_id.as_ref() == Some(&preview.project_id)
            && claim.issue_id == preview.issue_id
            && claim.flow_node_run_id.as_ref() == Some(&preview.flow_node_run_id)
            && claim.flow_run_id == preview.run_id
            && claim.flow_node_id == preview.node_id
            && claim.flow_round == preview.round
        {
            Ok(claim)
        } else {
            self.release(target);
            Err(LaunchError::TaskChanged.into())
        }
    }

    fn may_report(&self, target: &Target) -> bool {
        self.binding.target == *target && !self.binding.control.stopped()
    }

    fn wait_for_resume(
        &self,
        target: &Target,
        task: &DeliveryTask,
        run: &RunState,
        mode: LaunchMode,
    ) -> Option<multica_task::ResumeRequest> {
        interventions::wait(self, target, task, run, mode)
    }

    fn release(&self, target: &Target) -> bool {
        // Release only happens between claim and the confirmed start, before
        // an ActiveRemoteRun exists. Pin it to this binding/registration rather
        // than active_runs so a partially inserted run cannot block rollback.
        if self.pinned(target) {
            return self.gateway.release(target);
        }
        if self.binding.target == *target {
            self.gateway
                .abandon_unstarted(target, &self.binding.registration.registration_id);
        }
        false
    }

    /// The settlement's release (T4) is pinned the same way: this binding's registration must
    /// still be the current one, whether or not the run is still active.
    fn release_with_output(&self, target: &Target, output: &str) -> bool {
        self.may_report(target)
            && self.pinned(target)
            && self.gateway.release_with_output(target, output)
    }

    fn prepare_inputs(
        &self,
        target: &Target,
        dir: &InputDir,
        inputs: &[InputFile],
    ) -> Result<(), InputsError> {
        // Inputs are fetched between the claim and the confirmed start, on the claim's authority.
        if !self.pinned(target) {
            return Err(InputsError::Unavailable);
        }
        self.gateway.prepare_inputs(target, dir, inputs)
    }

    /// The settlement reads (T4) are pinned like a release: this binding's registration must
    /// still be the current one, but the run need not be active any more.
    fn task_live(&self, target: &Target) -> Option<bool> {
        self.pinned(target)
            .then(|| self.gateway.task_live(target))
            .flatten()
    }

    fn node_state(&self, target: &Target, task: &DeliveryTask) -> Option<Option<NodeState>> {
        self.pinned(target)
            .then(|| self.gateway.node_state(target, task))
            .flatten()
    }

    fn pause(&self) {
        self.gateway.pause();
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        if self.available(target).is_err() || !self.gateway.register(target, task, run) {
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
        self.binding.with_current(&self.app, &self.shared, |state| {
            state.register_delivery(&target.remote_task_id, active, &self.binding)
        })
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        // Never turn a confirmed start back into a refusal. The core accepts
        // both local IDs first, then rechecks authority before driving ACP.
        if !self.binding.active(&self.app, &self.shared) {
            // No start request was sent. The core already disarmed its release guard.
            self.release(target);
            return false;
        }
        let started = self.gateway.start(target, task);
        if !started {
            // The worker is exiting. Only discard any unstarted local preparation;
            // the adapter alone decides the outcome of an attempted remote write.
            self.gateway
                .abandon_unstarted(target, &self.binding.registration.registration_id);
        }
        started
    }

    fn fail(&self, target: &Target, task: &DeliveryTask, error: &str, reason: &str) -> bool {
        // A report is a remote write: it needs the same live claim as a delivery.
        self.binding.active(&self.app, &self.shared)
            && self.gateway.fail(target, task, error, reason)
    }

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        let Ok(_reading) = self.claim_read.lock() else {
            return false;
        };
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

    fn verify(
        &self,
        target: &Target,
        request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        // Fence read-only verification with the same active binding on both
        // sides so a stopped worker never returns evidence for a dead execution.
        if !self.binding.active(&self.app, &self.shared) {
            return Err(VerificationError::Unavailable);
        }
        let verified = self.gateway.verify(target, request);
        if !self.binding.active(&self.app, &self.shared) {
            return Err(VerificationError::Unavailable);
        }
        verified
    }

    fn upload(&self, target: &Target, request: UploadRequest<'_>) -> UploadReply {
        // Inactive: nothing was sent and the outcome cannot be confirmed, so
        // fail closed as Unknown instead of mislabeling a rejection.
        if !self.binding.active(&self.app, &self.shared) {
            return UploadReply::Unknown;
        }
        self.gateway.upload(target, request)
    }

    fn create_defect(
        &self,
        target: &Target,
        request: CreateDefectRequest<'_>,
    ) -> CreateDefectReply {
        // Same fail-closed rule as upload: an inactive binding never sends and
        // cannot claim a rejection.
        if !self.binding.active(&self.app, &self.shared) {
            return CreateDefectReply::Unknown;
        }
        self.gateway.create_defect(target, request)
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
