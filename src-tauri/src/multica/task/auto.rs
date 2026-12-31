//! E3 automatic execution. Configuration authorizes future claims, not an already
//! running worker. The ordinary remote execution owns the claim, Run and delivery.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use gold_band::{
    app::multica_task::{LaunchError, Target},
    config::{
        ManagedAgentId, MulticaAutoProjectConfig as Project, RemoteTranscriptOrigin, RuntimeConfig,
        SettingsConfig,
    },
    git::GitSourceControlService,
    multica_delivery::local::{InputsError, StoreError},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use super::{
    Access, MulticaError,
    board::{self, Execution, ReadBinding, RemoteQueueLocator},
    bridge,
    execute::{self, StartRemoteTaskRequest},
    with_registration,
};
use crate::{
    commands::{CommandErrorVm, CommandResult, command_error, resolve_command_app},
    multica::{
        client::{
            MulticaClient, RUNTIME_FLOW_AUTO_EXECUTE_V1, RUNTIME_TASK_DELIVERY_V1,
            daemon_id_segment,
        },
        config::multica_settings,
        loop_::{WorkspaceSync, observe_token_invalid},
        state::{RuntimeRegistration, SharedMulticaState},
        transcript,
    },
    state::DesktopState,
    view_models_conversation::{ConversationCreateInputVm, ConversationWorkLocationVm},
};

pub(crate) use crate::multica::client::DaemonAutoTarget as AutoTarget;

const MAX_CONCURRENCY: u8 = 4;
const INPUT_FAILURE_LIMIT: usize = 16;
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MulticaAutoExecuteSettingsVm {
    concurrency: u8,
    projects: Vec<Project>,
}

/// IPC contains only editable choices, never an origin, registration or task ID.
#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct MulticaAutoProjectConfigVm(Project);

fn invalid() -> CommandErrorVm {
    CommandErrorVm::new("multica.invalid-auto-setting", serde_json::json!({}))
}

fn offline() -> CommandErrorVm {
    CommandErrorVm::new(MulticaError::RuntimeOffline.code(), serde_json::json!({}))
}

fn projects(config: &RuntimeConfig) -> &[Project] {
    if config.desktop_multica_auto_origin.is_some()
        && transcript::origin(config) == config.desktop_multica_auto_origin
    {
        &config.desktop_multica_auto_projects
    } else {
        &[]
    }
}

fn view(config: &RuntimeConfig) -> MulticaAutoExecuteSettingsVm {
    MulticaAutoExecuteSettingsVm {
        concurrency: config.desktop_multica_auto_concurrency,
        projects: projects(config).to_vec(),
    }
}

fn read_config<R: Runtime, T>(
    app: &AppHandle<R>,
    read: impl FnOnce(&RuntimeConfig) -> T,
) -> Option<T> {
    app.try_state::<DesktopState>()?
        .try_read_config(read)
        .ok()?
}

#[tauri::command]
pub(crate) fn get_multica_auto_execute_settings<R: Runtime>(
    app: AppHandle<R>,
) -> CommandResult<MulticaAutoExecuteSettingsVm> {
    read_config(&app, view).ok_or_else(offline)
}

fn valid(entry: &Project) -> bool {
    let nonblank = |s: &str| !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control);
    daemon_id_segment(&entry.workspace_id)
        && daemon_id_segment(&entry.remote_project_id)
        && nonblank(&entry.project_id)
        && nonblank(&entry.base_branch)
        && nonblank(&entry.direct.agent_type)
        && !entry.direct.auto_accept
        && entry.direct.model_id.as_deref().is_none_or(nonblank)
        && entry.direct.permission_mode.as_deref().is_none_or(nonblank)
}

fn enabled(config: &RuntimeConfig, entry: &Project) -> bool {
    entry.enabled
        && valid(entry)
        && entry
            .direct
            .agent_type
            .parse::<ManagedAgentId>()
            .is_ok_and(|agent| config.agents.contains_key(&agent))
}

fn apply_project(
    settings: &mut SettingsConfig,
    origin: RemoteTranscriptOrigin,
    entry: Project,
) -> CommandResult<()> {
    if !valid(&entry)
        || !settings
            .desktop_multica_workspaces
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|workspace| workspace.id == entry.workspace_id)
    {
        return Err(invalid());
    }
    if settings.desktop_multica_auto_origin.as_ref() != Some(&origin) {
        settings.desktop_multica_auto_projects = None;
        settings.desktop_multica_auto_origin = Some(origin);
    }
    let entries = settings
        .desktop_multica_auto_projects
        .get_or_insert_with(Vec::new);
    entries.retain(|old| {
        old.workspace_id != entry.workspace_id || old.remote_project_id != entry.remote_project_id
    });
    entries.push(entry);
    Ok(())
}

/// Resolve only when enabling or when a real candidate is ready. Do not switch
/// the user's checkout; the remote worker forks from the named local branch.
pub(super) async fn preflight<R: Runtime>(app: AppHandle<R>, entry: Project) -> CommandResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app.try_state::<DesktopState>().ok_or_else(offline)?;
        let worker = resolve_command_app(&desktop, Some(&entry.project_id))?;
        if worker.paths.project_id != entry.project_id {
            return Err(invalid());
        }
        crate::conversation_workspace::validate_runtime_workspace_access(
            &entry.project_id,
            worker.paths.repo_root.as_str(),
        )
        .map_err(|_| invalid())?;
        worker
            .paths
            .validate_project_manifest()
            .map_err(|_| invalid())?;
        worker
            .resolve_agent_launch(&entry.direct.agent_type)
            .map_err(|_| invalid())?;
        let snapshot = GitSourceControlService::default()
            .branch_picker_snapshot(&worker.paths.repo_root)
            .map_err(command_error)?;
        if snapshot.lock.locked
            || snapshot.operation_in_progress.is_some()
            || !snapshot
                .branches
                .iter()
                .any(|b| b.name == entry.base_branch && !b.target_oid.is_empty())
        {
            return Err(invalid());
        }
        Ok(())
    })
    .await
    .map_err(|_| offline())?
}

async fn save<R: Runtime>(
    app: AppHandle<R>,
    generation: u64,
    change: impl FnOnce(&mut SettingsConfig, &RuntimeConfig) -> CommandResult<()> + Send + 'static,
) -> CommandResult<MulticaAutoExecuteSettingsVm> {
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app.try_state::<DesktopState>().ok_or_else(offline)?;
        let sync = app.state::<WorkspaceSync>();
        let binding = sync.current_binding(generation).map_err(|_| offline())?;
        let context = desktop.context().map_err(command_error)?;
        let worker = context.app();
        let mut settings = worker.load_settings().map_err(command_error)?;
        change(&mut settings, &context.config)?;
        worker.save_settings(&settings).map_err(command_error)?;
        desktop
            .update_settings_config(&settings)
            .map_err(command_error)?;
        let updated = view(&desktop.context().map_err(command_error)?.config);
        if let Some(shared) = bridge::shared_multica_state(&app)
            && let Ok(mut state) = shared.lock()
        {
            state.auto.reset();
        }
        drop(binding);
        bridge::emit_remote_source_settings_updated(&app);
        Ok(updated)
    })
    .await
    .map_err(|_| offline())?
}

#[tauri::command]
pub(crate) async fn save_multica_auto_execute_project<R: Runtime>(
    app: AppHandle<R>,
    entry: MulticaAutoProjectConfigVm,
) -> CommandResult<MulticaAutoExecuteSettingsVm> {
    let generation = *app
        .state::<WorkspaceSync>()
        .try_binding()
        .map_err(|_| offline())?;
    let entry = entry.0;
    if !valid(&entry) {
        return Err(invalid());
    }
    if entry.enabled {
        preflight(app.clone(), entry.clone()).await?;
    }
    save(app, generation, move |settings, config| {
        let origin = transcript::origin(config).ok_or_else(offline)?;
        let current = config.clone().apply_settings(settings);
        if !multica_settings(&current).connected
            || transcript::origin(&current).as_ref() != Some(&origin)
        {
            return Err(offline());
        }
        apply_project(settings, origin, entry)
    })
    .await
}

#[tauri::command]
pub(crate) async fn save_multica_auto_execute_concurrency<R: Runtime>(
    app: AppHandle<R>,
    value: u8,
) -> CommandResult<MulticaAutoExecuteSettingsVm> {
    if !(1..=MAX_CONCURRENCY).contains(&value) {
        return Err(invalid());
    }
    let generation = *app
        .state::<WorkspaceSync>()
        .try_binding()
        .map_err(|_| offline())?;
    save(app, generation, move |settings, _| {
        settings.desktop_multica_auto_concurrency = Some(value);
        Ok(())
    })
    .await
}

pub(super) fn negotiated(registration: &RuntimeRegistration) -> bool {
    registration.has_capability(RUNTIME_TASK_DELIVERY_V1)
        && registration.has_capability(RUNTIME_FLOW_AUTO_EXECUTE_V1)
}

// A reservation spans admission through worker exit, even before a local Run
// exists. A paused worker keeps its project, but yields its machine slot.
struct Slot {
    entry: Project,
    registration_id: String,
    waiting: bool,
}

#[derive(Default)]
pub(in crate::multica) struct Schedule {
    slots: HashMap<String, Slot>,
    next_check: Option<Instant>,
    offset: usize,
    // At most one continuation per enabled project, bound to its registration.
    progress: HashMap<(String, String), ProjectProgress>,
}

#[derive(Default)]
struct ProjectProgress {
    cursor: Option<String>,
    // Projection only: keep a manual entrance visible when automatic preparation failed.
    unavailable: bool,
    // Never evict an earlier failed task and download its files again. Once
    // full, stop discovery for this project until settings or registration reset.
    failed_inputs: HashSet<String>,
}

impl ProjectProgress {
    fn paused(&self) -> bool {
        self.failed_inputs.len() >= INPUT_FAILURE_LIMIT
    }

    fn can_preview(&self, remote: &str) -> bool {
        !self.paused() && !self.failed_inputs.contains(remote)
    }

    fn record(&mut self, remote: &str, error: Option<&CommandErrorVm>) -> bool {
        // Malformed claims and unusable inputs belong to this task only. A transport
        // failure does not establish that the task is bad and must remain retryable.
        let task_failure = error.is_some_and(|e| {
            e.code == InputsError::Unavailable.to_string()
                || e.code == super::gateway::ClaimRejection::CODE
                || e.code == MulticaError::ClaimInvalidResponse.code()
        });
        let unavailable = !task_failure
            && error.is_some_and(|e| {
                e.code != StoreError::InvalidClaim.to_string()
                    && e.code != LaunchError::NotClaimable.to_string()
                    && e.code != LaunchError::TaskChanged.to_string()
                    && e.code != MulticaError::RuntimeBusy.code()
            });
        let added = task_failure && !self.paused() && self.failed_inputs.insert(remote.to_owned());
        self.set_unavailable(unavailable) || added
    }

    fn set_unavailable(&mut self, unavailable: bool) -> bool {
        std::mem::replace(&mut self.unavailable, unavailable) != unavailable
    }
}

impl Schedule {
    pub(in crate::multica) fn contains(&self, remote: &str) -> bool {
        self.slots.contains_key(remote)
    }

    pub(in crate::multica) fn finished(&mut self, remote: &str) {
        // Empty queues, preparation failures and 409s retain the normal backoff.
        if self.contains(remote) {
            self.next_check = None;
        }
    }

    fn reset(&mut self) {
        self.progress.clear();
        self.next_check = None;
        self.offset = 0;
    }

    fn available(&self, limit: u8) -> usize {
        if !(1..=MAX_CONCURRENCY).contains(&limit) {
            return 0;
        }
        usize::from(limit).saturating_sub(self.slots.values().filter(|slot| !slot.waiting).count())
    }

    fn busy(&self, project: &Project) -> bool {
        self.slots.values().any(|slot| {
            slot.entry.workspace_id == project.workspace_id
                && slot.entry.remote_project_id == project.remote_project_id
        })
    }

    fn take(&mut self, remote: &str, entry: Project, registration_id: String, limit: u8) -> bool {
        if self.contains(remote) || self.busy(&entry) || self.available(limit) == 0 {
            return false;
        }
        self.slots.insert(
            remote.to_owned(),
            Slot {
                entry,
                registration_id,
                waiting: false,
            },
        );
        true
    }

    fn set_waiting(&mut self, remote: &str, waiting: bool, limit: u8) -> bool {
        let free = self.available(limit);
        let Some(slot) = self.slots.get_mut(remote) else {
            return true;
        };
        if slot.waiting == waiting {
            return true;
        }
        if !waiting && free == 0 {
            return false;
        }
        slot.waiting = waiting;
        if waiting {
            self.next_check = None;
        }
        true
    }
}

pub(crate) fn set_waiting<R: Runtime>(app: &AppHandle<R>, remote: &str, waiting: bool) -> bool {
    let Some(shared) = bridge::shared_multica_state(app) else {
        return false;
    };
    let limit = read_config(app, |config| config.desktop_multica_auto_concurrency).unwrap_or(0);
    shared
        .lock()
        .is_ok_and(|mut state| state.auto.set_waiting(remote, waiting, limit))
}

pub(super) struct Permit {
    shared: SharedMulticaState,
    remote: String,
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.lock() {
            state.auto.slots.remove(&self.remote);
        }
    }
}

pub(super) fn reserve<R: Runtime>(
    app: &AppHandle<R>,
    shared: &SharedMulticaState,
    target: &Target,
    registration: &Arc<RuntimeRegistration>,
    entry: Project,
) -> Option<Permit> {
    with_registration(
        app,
        shared,
        &target.scope.workspace_id,
        target.generation,
        Access::Required,
        |origin, current, state| {
            if origin != target.scope.origin
                || !Arc::ptr_eq(&current, registration)
                || !negotiated(&current)
                || state.active_runs.contains_key(&target.remote_task_id)
                || entry.workspace_id != target.scope.workspace_id
            {
                return None;
            }
            let limit = read_config(app, |config| {
                (projects(config).contains(&entry) && enabled(config, &entry))
                    .then_some(config.desktop_multica_auto_concurrency)
            })??;
            state
                .auto
                .take(
                    &target.remote_task_id,
                    entry,
                    registration.registration_id.clone(),
                    limit,
                )
                .then(|| Permit {
                    shared: shared.clone(),
                    remote: target.remote_task_id.clone(),
                })
        },
    )
    .ok()?
}

/// Re-check the user's exact choices at the write boundary, after any blocking
/// pool delay. Disabling a project does not cancel an already claimed task.
pub(super) fn claim_allowed<R: Runtime>(
    app: &AppHandle<R>,
    target: &Target,
    registration: &Arc<RuntimeRegistration>,
) -> bool {
    let Some(shared) = bridge::shared_multica_state(app) else {
        return false;
    };
    with_registration(
        app,
        &shared,
        &target.scope.workspace_id,
        target.generation,
        Access::Required,
        |origin, current, state| {
            let Some(slot) = state.auto.slots.get(&target.remote_task_id) else {
                return false;
            };
            origin == target.scope.origin
                && Arc::ptr_eq(&current, registration)
                && negotiated(&current)
                && slot.registration_id == current.registration_id
                && !slot.waiting
                && read_config(app, |config| {
                    projects(config).contains(&slot.entry) && enabled(config, &slot.entry)
                })
                .unwrap_or(false)
        },
    )
    .unwrap_or(false)
}

pub(super) fn board_projects<R: Runtime>(
    app: &AppHandle<R>,
    binding: &ReadBinding,
) -> HashMap<String, HashSet<String>> {
    let Some(shared) = bridge::shared_multica_state(app) else {
        return HashMap::new();
    };
    let Ok(state) = shared.try_lock() else {
        return HashMap::new();
    };
    if !state
        .runtime_ids
        .get(&binding.scope.workspace_id)
        .is_some_and(|r| r.registration_id == binding.registration_id && negotiated(r))
    {
        return HashMap::new();
    }
    read_config(app, |config| {
        if !(1..=MAX_CONCURRENCY).contains(&config.desktop_multica_auto_concurrency) {
            return HashMap::new();
        }
        projects(config)
            .iter()
            .filter(|entry| {
                entry.workspace_id == binding.scope.workspace_id && enabled(config, entry)
            })
            .filter_map(|entry| {
                let project = entry.remote_project_id.clone();
                let progress = state
                    .auto
                    .progress
                    .get(&(binding.registration_id.clone(), project.clone()));
                if progress.is_some_and(|p| p.unavailable || p.paused()) {
                    return None;
                }
                Some((
                    project,
                    progress
                        .map(|p| p.failed_inputs.clone())
                        .unwrap_or_default(),
                ))
            })
            .collect()
    })
    .unwrap_or_default()
}

pub(super) struct Candidate {
    pub entry: Project,
    pub expected: AutoTarget,
}

impl Candidate {
    pub(super) fn matches(
        &self,
        locator: &RemoteQueueLocator,
        input: &ConversationCreateInputVm,
    ) -> bool {
        let entry = &self.entry;
        valid(entry)
            && entry.enabled
            && entry.workspace_id == locator.workspace_id
            && self.expected.project_id == entry.remote_project_id
            && input.run_mode == "direct"
            && input.project_id == entry.project_id
            && input.work_location == ConversationWorkLocationVm::Worktree
            && input.selected_branch.as_ref() == Some(&entry.base_branch)
            && input.direct_config.as_ref() == Some(&entry.direct)
    }
}

fn direct_input(entry: &Project, preview: &board::Preview) -> ConversationCreateInputVm {
    let content = [
        preview.goal.as_str(),
        preview.content.as_str(),
        preview.handoff.as_deref().unwrap_or_default(),
    ]
    .into_iter()
    .filter(|text| !text.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    ConversationCreateInputVm {
        project_id: entry.project_id.clone(),
        content,
        run_mode: "direct".into(),
        direct_config: Some(entry.direct.clone()),
        work_location: ConversationWorkLocationVm::Worktree,
        selected_branch: Some(entry.base_branch.clone()),
        workflow_template_id: None,
        include_optional_entry: None,
        auto_config: None,
        attachment_paths: None,
        scheduled_task_id: None,
        scheduled_content_fingerprint: None,
        workflow_authoring: None,
        first_prompt_hidden_sections: None,
        role: None,
        workspace_files: vec![],
        quotes: vec![],
        connection_id: None,
        forge_source_task_id: None,
        forge_source_session: None,
        forge_source_items: None,
        forge_source_template_id: None,
    }
}

enum DiscoveryFailure {
    Request,
    InvalidCandidate,
    Preview,
    PreviewMismatch,
}

impl DiscoveryFailure {
    fn code(self) -> &'static str {
        match self {
            Self::Request => "multica.auto-pending-failed",
            Self::InvalidCandidate => "multica.auto-invalid-candidate",
            Self::Preview => "multica.auto-preview-failed",
            Self::PreviewMismatch => "multica.auto-preview-mismatch",
        }
    }
}

async fn check_project<R: Runtime>(
    app: AppHandle<R>,
    client: MulticaClient,
    generation: u64,
    entry: Project,
) {
    let Some(shared) = bridge::shared_multica_state(&app) else {
        return;
    };
    let Ok(Some((registration, key, cursor))) = with_registration(
        &app,
        &shared,
        &entry.workspace_id,
        generation,
        Access::Required,
        |_, registration, state| {
            if !negotiated(&registration) || state.auto.busy(&entry) {
                return None;
            }
            let key = (
                registration.registration_id.clone(),
                entry.remote_project_id.clone(),
            );
            let progress = state.auto.progress.entry(key.clone()).or_default();
            if progress.paused() {
                return None;
            }
            let cursor = progress.cursor.take();
            Some((registration, key, cursor))
        },
    ) else {
        return;
    };
    // A failed probe restores the manual entrance, but must not stop discovery.
    // Only publish transitions, after releasing the lock. A save removes the key.
    let finish_probe = |failure: Option<DiscoveryFailure>| {
        let changed = shared.lock().is_ok_and(|mut state| {
            state
                .auto
                .progress
                .get_mut(&key)
                .is_some_and(|progress| progress.set_unavailable(failure.is_some()))
        });
        if changed {
            if let Some(reason) = failure {
                tracing::warn!(
                    reason_code = reason.code(),
                    "multica auto discovery unavailable"
                );
            }
            bridge::emit_remote_tasks_updated(&app);
        }
    };
    let page = match client
        .daemon_auto_pending(
            &registration.runtime_id,
            &entry.remote_project_id,
            cursor.as_deref(),
        )
        .await
    {
        Ok(page) => page,
        Err(MulticaError::TokenInvalid(_)) => {
            observe_token_invalid(&app, generation);
            return;
        }
        Err(_) => return finish_probe(Some(DiscoveryFailure::Request)),
    };
    let Some(task) = page.tasks.into_iter().next() else {
        return finish_probe(None);
    };
    let can_preview = {
        let Ok(mut state) = shared.lock() else {
            return;
        };
        // A save clears progress. Do not restore a stale cursor or failure after it.
        let Some(progress) = state.auto.progress.get_mut(&key) else {
            return;
        };
        progress.cursor = page.next_cursor;
        progress.can_preview(&task.task_id)
    };
    if !daemon_id_segment(&task.task_id)
        || task.target.project_id != entry.remote_project_id
        || !daemon_id_segment(&task.target.issue_id)
        || task.target.flow_node_run_id.trim().is_empty()
        || task.target.run_id.trim().is_empty()
        || task.target.node_id.trim().is_empty()
        || task.target.round == 0
    {
        return finish_probe(Some(DiscoveryFailure::InvalidCandidate));
    }
    if !can_preview {
        return finish_probe(None);
    }
    let locator = RemoteQueueLocator {
        workspace_id: entry.workspace_id.clone(),
        binding_generation: generation,
        runtime_id: registration.runtime_id.clone(),
        registration_id: registration.registration_id.clone(),
        remote_task_id: task.task_id.clone(),
    };
    let Ok(vm) = board::preview_remote_queued_task(app.clone(), locator.clone()).await else {
        return finish_probe(Some(DiscoveryFailure::Preview));
    };
    if !matches!(vm.execution, Execution::Ready)
        || vm.preview.auto_target.as_ref() != Some(&task.target)
    {
        return finish_probe(Some(DiscoveryFailure::PreviewMismatch));
    }
    let input = direct_input(&entry, &vm.preview);
    let request = StartRemoteTaskRequest {
        locator,
        source_content: vm.preview.content,
        input,
    };
    let result = execute::start(
        app.clone(),
        request,
        Some(Candidate {
            entry,
            expected: task.target,
        }),
    )
    .await;
    let changed = shared.lock().is_ok_and(|mut state| {
        state
            .auto
            .progress
            .get_mut(&key)
            .is_some_and(|progress| progress.record(&task.task_id, result.as_ref().err()))
    });
    if changed {
        bridge::emit_remote_tasks_updated(&app);
    }
}

/// The heartbeat owns single-flight and generation cancellation. One lightweight
/// page per available slot; advance the starting project even on empty/error pages.
pub(crate) async fn discover<R: Runtime>(
    app: AppHandle<R>,
    client: MulticaClient,
    generation: u64,
) {
    let Some(shared) = bridge::shared_multica_state(&app) else {
        return;
    };
    let entries = {
        let Ok(mut state) = shared.try_lock() else {
            return;
        };
        let now = Instant::now();
        if state.auth_invalidated || state.auto.next_check.is_some_and(|deadline| deadline > now) {
            return;
        }
        let Some((entries, offset)) = read_config(&app, |config| {
            let free = state
                .auto
                .available(config.desktop_multica_auto_concurrency);
            let all = projects(config);
            if free == 0 || all.is_empty() {
                return (Vec::new(), 0);
            }
            let mut offset = state.auto.offset % all.len();
            let mut selected = Vec::with_capacity(free);
            for _ in 0..all.len() {
                let entry = &all[offset];
                offset = (offset + 1) % all.len();
                if enabled(config, entry)
                    && !state.auto.busy(entry)
                    && state.runtime_ids.get(&entry.workspace_id).is_some_and(|r| {
                        negotiated(r)
                            && !state
                                .auto
                                .progress
                                .get(&(r.registration_id.clone(), entry.remote_project_id.clone()))
                                .is_some_and(ProjectProgress::paused)
                    })
                {
                    selected.push(entry.clone());
                    if selected.len() == free {
                        break;
                    }
                }
            }
            (selected, offset)
        }) else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        state.auto.next_check = Some(now + DISCOVERY_INTERVAL);
        state.auto.offset = offset;
        let active: HashSet<_> = state
            .runtime_ids
            .values()
            .map(|r| r.registration_id.clone())
            .collect();
        state
            .auto
            .progress
            .retain(|(registration, _), _| active.contains(registration));
        entries
    };
    let mut checks = tokio::task::JoinSet::new();
    for entry in entries {
        checks.spawn(check_project(
            app.clone(),
            client.clone(),
            generation,
            entry,
        ));
    }
    while checks.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::config::{MulticaAccountRef, RemoteWorkspaceRef};
    use serde_json::json;

    fn entry(project: &str) -> Project {
        serde_json::from_value(json!({
            "workspaceId": "ws", "remoteProjectId": project, "enabled":true,
            "projectId": "local", "baseBranch":"release/1",
            "direct": {"agentType":"fixture", "modelId":"model", "permissionMode":"ask"}
        }))
        .unwrap()
    }

    fn settings() -> SettingsConfig {
        SettingsConfig {
            desktop_multica_base_url: Some("http://example.invalid".into()),
            desktop_multica_account: Some(MulticaAccountRef {
                name: None,
                email: Some("one@example.invalid".into()),
            }),
            desktop_multica_workspaces: Some(vec![RemoteWorkspaceRef {
                id: "ws".into(),
                slug: "ws".into(),
                name: "ws".into(),
                provider: "fixture".into(),
            }]),
            ..Default::default()
        }
    }

    #[test]
    fn settings_round_trip_is_account_scoped_but_concurrency_is_machine_scoped() {
        let mut saved = settings();
        let initial = RuntimeConfig::default().apply_settings(&saved);
        let origin = transcript::origin(&initial).unwrap();
        assert_eq!(view(&initial).concurrency, 2);
        saved.desktop_multica_auto_concurrency = Some(3);
        apply_project(&mut saved, origin.clone(), entry("p")).unwrap();
        let mut updated = entry("p");
        updated.base_branch = "main".into();
        apply_project(&mut saved, origin.clone(), updated.clone()).unwrap();
        let mut other = entry("p");
        other.workspace_id = "not-a-member".into();
        assert!(apply_project(&mut saved, origin, other).is_err());
        let mut saved: SettingsConfig = serde_json::from_value(json!(saved)).unwrap();
        let mut runtime = RuntimeConfig::default().apply_settings(&saved);
        assert_eq!(view(&runtime).projects, vec![updated]);
        let vm = json!(view(&runtime));
        assert_eq!(vm["projects"][0]["direct"]["modelId"], "model");
        assert!(vm["projects"][0].get("worktree").is_none());
        assert!(vm.get("origin").is_none());
        runtime.desktop_multica_account.as_mut().unwrap().email =
            Some("two@example.invalid".into());
        assert!(view(&runtime).projects.is_empty());
        runtime = runtime.apply_settings(&saved);
        runtime.desktop_multica_base_url = Some("https://other.invalid".into());
        assert!(view(&runtime).projects.is_empty());
        let mut disconnected = saved.clone();
        crate::multica::config::clear_multica_session(&mut disconnected);
        assert!(disconnected.desktop_multica_auto_projects.is_none());
        assert_eq!(disconnected.desktop_multica_auto_concurrency, Some(3));
        saved.desktop_multica_workspaces = None;
        assert!(crate::multica::config::retain_multica_auto_projects(
            &mut saved
        ));
        assert!(!crate::multica::config::retain_multica_auto_projects(
            &mut saved
        ));
        assert!(saved.desktop_multica_auto_projects.is_none());
        assert_eq!(saved.desktop_multica_auto_concurrency, Some(3));
    }

    #[test]
    fn only_explicit_local_choices_can_start_a_direct_worktree() {
        let mut project = entry("p");
        let mut request = json!(project);
        request["worktree"] = json!(false);
        assert!(serde_json::from_value::<MulticaAutoProjectConfigVm>(request).is_err());
        let preview = board::Preview {
            auto_target: None,
            goal: "goal".into(),
            content: " body ".into(),
            materials: vec![],
            output_fields: vec![],
            handoff: Some("handoff".into()),
            is_node_task: true,
        };
        let input = direct_input(&project, &preview);
        assert_eq!(input.content, "goal\n\n body \n\nhandoff");
        let command = execute::remote_command(&input).unwrap();
        assert_eq!(
            command.run_mode,
            gold_band::config::ConversationRunMode::Direct
        );
        assert_eq!(command.work_location, ConversationWorkLocationVm::Worktree);
        assert_eq!(command.selected_branch.as_deref(), Some("release/1"));
        assert_eq!(command.direct_config.unwrap(), project.direct);
        let candidate = Candidate {
            entry: project.clone(),
            expected: AutoTarget {
                project_id: "p".into(),
                issue_id: "i".into(),
                flow_node_run_id: "f".into(),
                run_id: "r".into(),
                node_id: "n".into(),
                round: 1,
            },
        };
        let locator = RemoteQueueLocator {
            workspace_id: "ws".into(),
            binding_generation: 1,
            registration_id: "reg".into(),
            runtime_id: "rt".into(),
            remote_task_id: "task".into(),
        };
        assert!(candidate.matches(&locator, &input));
        let mut changed = input;
        changed.work_location = ConversationWorkLocationVm::Main;
        assert!(!candidate.matches(&locator, &changed));
        changed.work_location = ConversationWorkLocationVm::Worktree;
        changed.selected_branch = None;
        assert!(!candidate.matches(&locator, &changed));
        changed.selected_branch = Some(project.base_branch.clone());
        changed.direct_config.as_mut().unwrap().auto_accept = true;
        assert!(!candidate.matches(&locator, &changed));
        project.direct.auto_accept = true;
        assert!(!valid(&project));
        project.direct.auto_accept = false;
        project.base_branch.clear();
        assert!(!valid(&project));
    }

    #[test]
    fn discovery_failure_only_refreshes_on_transition_and_does_not_pause_retries() {
        let mut progress = ProjectProgress::default();
        assert!(progress.set_unavailable(true));
        assert!(!progress.set_unavailable(true));
        assert!(progress.can_preview("next"));
        assert!(progress.set_unavailable(false));
        assert!(!progress.set_unavailable(false));
        assert!(progress.set_unavailable(true));
        assert!(progress.record("next", None));
        assert!(!progress.unavailable);
    }

    #[tokio::test]
    async fn malformed_auto_claim_skips_only_the_bad_task() {
        use crate::multica::client::{test_client, tests::mock_http_with_lengths};
        let (url, requests) = mock_http_with_lengths(vec![
            (200, r#"{"task":"#, Some(32)), // connection closed before Content-Length
            (200, r#"{"task":5}"#, None),
        ]);
        let client = test_client(url);
        let unknown = client
            .daemon_claim_task_auto("runtime", "unknown")
            .await
            .expect_err("incomplete body");
        let error = client
            .daemon_claim_task_auto("runtime", "broken")
            .await
            .expect_err("malformed claim");
        assert_eq!(requests.join().unwrap().len(), 2);
        assert!(
            matches!(unknown, MulticaError::ClaimUnconfirmed),
            "{unknown:?}"
        );
        assert!(matches!(error, MulticaError::ClaimInvalidResponse));
        let mut progress = ProjectProgress::default();
        progress.record("unknown", Some(&execute::start_error(unknown.into())));
        assert!(progress.unavailable && progress.can_preview("unknown"));
        progress.record("broken", Some(&execute::start_error(error.into())));
        assert!(!progress.can_preview("broken"));
        assert!(!progress.unavailable && progress.can_preview("sibling"));
    }

    #[test]
    fn alternating_input_failures_are_bounded_per_registered_project() {
        let mut schedule = Schedule::default();
        let key = ("reg".to_string(), "project".to_string());
        let progress = schedule.progress.entry(key.clone()).or_default();
        let inputs = execute::start_error(InputsError::TooLarge.into());
        let conflict = execute::start_error(LaunchError::NotClaimable.into());
        assert!(progress.record("large", Some(&inputs)));
        assert!(!progress.can_preview("large"));
        assert!(progress.can_preview("other"));
        progress.record("other", Some(&conflict));
        assert!(progress.can_preview("other"));
        assert!(!progress.unavailable);
        progress.record("other", None);
        assert!(!progress.can_preview("large"));
        let invalid = execute::start_error(
            crate::multica::task::gateway::ClaimRejection::MissingInputs.into(),
        );
        progress.record("new", Some(&invalid));
        assert!(!progress.unavailable);
        assert!(!progress.can_preview("large"));
        assert!(!progress.can_preview("new"));
        assert!(progress.can_preview("other"));
        for index in 2..INPUT_FAILURE_LIMIT + 2 {
            progress.record(&format!("task-{index}"), Some(&inputs));
        }
        assert_eq!(progress.failed_inputs.len(), INPUT_FAILURE_LIMIT);
        assert!(!progress.can_preview("other"));
        assert!(
            schedule
                .progress
                .entry(("reg".into(), "other".into()))
                .or_default()
                .can_preview("large")
        );
        assert!(
            schedule
                .progress
                .entry(("new-reg".into(), "project".into()))
                .or_default()
                .can_preview("new")
        );
        schedule.reset();
        assert!(schedule.progress.entry(key).or_default().can_preview("new"));
    }

    #[test]
    fn unavailable_capabilities_and_invalid_limits_never_schedule_claims() {
        let mut registration = RuntimeRegistration {
            runtime_id: "rt".into(),
            registration_id: "r".into(),
            enabled_capabilities: vec![],
        };
        assert!(!negotiated(&registration));
        registration
            .enabled_capabilities
            .push(RUNTIME_FLOW_AUTO_EXECUTE_V1.into());
        assert!(!negotiated(&registration));
        registration
            .enabled_capabilities
            .push(RUNTIME_TASK_DELIVERY_V1.into());
        assert!(negotiated(&registration));
        let mut schedule = Schedule::default();
        for limit in [0, 5] {
            assert!(!schedule.take("a", entry("p"), "r".into(), limit));
        }
    }

    #[test]
    fn waiting_keeps_the_project_and_yields_only_one_global_slot() {
        let mut schedule = Schedule::default();
        assert!(schedule.take("a", entry("p"), "r".into(), 1));
        assert!(!schedule.take("b", entry("q"), "r".into(), 1));
        assert!(!schedule.take("c", entry("p"), "r".into(), 2));
        schedule.next_check = Some(Instant::now() + DISCOVERY_INTERVAL);
        schedule.finished("a");
        assert!(schedule.next_check.is_none());
        assert!(schedule.set_waiting("a", true, 1));
        assert!(schedule.set_waiting("a", true, 1));
        assert!(!schedule.take("b", entry("p"), "r".into(), 1));
        assert!(schedule.take("b", entry("q"), "r".into(), 1));
        schedule.reset();
        assert!(!schedule.set_waiting("a", false, 1));
        assert!(schedule.set_waiting("manual", false, 1));
        assert!(schedule.set_waiting("a", false, 2));
        assert!(schedule.set_waiting("a", false, 2));
        assert_eq!(schedule.available(2), 0);
    }

    #[test]
    fn failed_launch_releases_its_permit_without_spinning() {
        let shared = crate::multica::state::shared_state();
        {
            let mut state = shared.lock().unwrap();
            assert!(state.auto.take("a", entry("p"), "r".into(), 1));
            state.auto.next_check = Some(Instant::now() + DISCOVERY_INTERVAL);
            assert!(state.is_automatic("a"));
        }
        drop(Permit {
            shared: shared.clone(),
            remote: "a".into(),
        });
        let state = shared.lock().unwrap();
        assert!(!state.is_automatic("a"));
        assert!(state.auto.next_check.is_some());
        assert_eq!(state.auto.available(1), 1);
    }
}
