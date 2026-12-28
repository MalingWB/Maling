//! Read-only task discovery. No Issue mirror, local Run or cursor confers authority.

use std::{collections::HashSet, sync::Arc};

use gold_band::{
    app::multica_task::Target,
    multica_delivery::local::{DeliveryStore, PendingScope},
    storage::GoldBandPaths,
};
use serde::{Deserialize, Deserializer, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use super::{Access, MulticaError, bridge, with_registration};
use crate::commands::{CommandErrorVm, CommandResult};
use crate::state::DesktopState;
use crate::view_models_conversation::ConversationRunLocatorVm;

pub(crate) mod progress;

pub(crate) const GROUP_LIMIT: usize = 20;
pub(crate) const TASK_LIMIT: usize = 20;
pub(crate) const OPTION_LIMIT: usize = 50;
/// Server project lists are unpaginated and bounded. Defensive client upper
/// bound until the internal deployment confirms the actual maximum.
pub(crate) const PROJECT_OPTION_LIMIT: usize = 500;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ReadBinding {
    pub scope: PendingScope,
    pub generation: u64,
    pub registration_id: String,
    pub auto_negotiated: bool,
}

/// Installed only by the backend as `Arc<dyn TaskBoardSource>`. Authorize every
/// read independently. Opaque cursors must bind the entire registration, query,
/// first reference time and direction (group page vs tasks of a specific Issue).
/// Return only observed identity and display facts. AuthFailed means loss of
/// workspace access, not a missing project/task; transient errors are NetworkFailed.
pub(crate) trait TaskBoardSource: Send + Sync + 'static {
    /// Local capability check only. No transport or admission side effects.
    fn ready(&self, binding: &ReadBinding) -> bool;
    /// Filter tasks before grouping. Active tasks have no age limit; terminal
    /// tasks are limited to 30 days from the original page's reference time.
    /// One page only (bounded by GROUP_LIMIT and TASK_LIMIT, without detail
    /// reads); the unscheduled-plan filter may follow empty matching pages
    /// internally while preserving the server continuation cursor.
    fn board(
        &self,
        binding: &ReadBinding,
        query: &RemoteTaskBoardQuery,
    ) -> Result<(ReadBinding, BoardPage), MulticaError>;
    /// One page of at most OPTION_LIMIT workspace projects or one project's plans.
    fn options(
        &self,
        binding: &ReadBinding,
        query: &RemoteTaskOptionsQuery,
    ) -> Result<(ReadBinding, OptionsPage), MulticaError>;
    fn progress(
        &self,
        binding: &ReadBinding,
        issue: uuid::Uuid,
    ) -> Result<Vec<progress::Node>, MulticaError>;
    /// Resolve only the named task if still queued in this registration.
    fn preview(
        &self,
        binding: &ReadBinding,
        remote_task_id: &str,
    ) -> Result<(Target, Preview), MulticaError>;
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RemoteBoardFilter {
    All,
    Queued,
    Running,
    Finished,
}

// Missing = no plan filter. Explicit null = only unscheduled tasks. Never
// round-trip a decimal ID through a JavaScript number or a bounded Rust integer.
fn plan_filter<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RemoteTaskBoardQuery {
    pub workspace_id: String,
    pub binding_generation: u64,
    pub registration_id: Option<String>,
    pub filter: RemoteBoardFilter,
    pub project_id: Option<String>,
    #[serde(default, deserialize_with = "plan_filter")]
    pub plan_id: Option<Option<String>>,
    pub search: String,
    pub cursor: Option<String>,
    pub issue_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RemoteTaskOptionsQuery {
    pub workspace_id: String,
    pub binding_generation: u64,
    pub registration_id: Option<String>,
    pub project_id: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RemoteQueueLocator {
    pub workspace_id: String,
    pub binding_generation: u64,
    pub runtime_id: String,
    pub registration_id: String,
    pub remote_task_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteBoardTaskVm {
    pub auto_execute: Option<bool>,
    pub needs_attention: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_node_task: Option<bool>,
    pub remote_task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_run: Option<ConversationRunLocatorVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_delivery_revision: Option<u64>,
    pub node_name: String,
    pub round: u32,
    pub agent_name: String,
    pub status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteTaskGroupVm {
    pub project_id: Option<String>,
    pub auto_executable: bool,
    pub issue_id: String,
    pub issue_key: Option<String>,
    pub issue_title: String,
    pub issue_status: String,
    /// The workspace's own name of a custom status; absent for builtin statuses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_status_name: Option<String>,
    pub project_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<Option<String>>,
    pub tasks: Vec<RemoteBoardTaskVm>,
    pub next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoardPage {
    pub groups: Vec<RemoteTaskGroupVm>,
    pub next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteTaskBoardPageVm {
    execution: Execution,
    auto_negotiated: bool,
    workspace_id: String,
    binding_generation: u64,
    runtime_id: String,
    registration_id: String,
    #[serde(flatten)]
    page: BoardPage,
}

#[derive(Serialize)]
pub(crate) struct RemoteTaskOptionVm {
    pub id: String,
    pub name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OptionsPage {
    pub project_id: Option<String>,
    pub items: Vec<RemoteTaskOptionVm>,
    pub next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteTaskOptionsPageVm {
    workspace_id: String,
    binding_generation: u64,
    registration_id: String,
    #[serde(flatten)]
    page: OptionsPage,
}

#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Execution {
    Ready,
    Capability,
    Gateway,
    Node,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct OutputField {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(rename(deserialize = "type"))]
    kind: String,
    #[serde(default)]
    required: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preview {
    #[serde(skip)]
    pub auto_target: Option<super::auto::AutoTarget>,
    pub goal: String,
    pub content: String,
    pub materials: Vec<String>,
    pub output_fields: Vec<OutputField>,
    pub handoff: Option<String>,
    #[serde(skip)]
    pub is_node_task: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteQueuePreviewVm {
    #[serde(flatten)]
    locator: RemoteQueueLocator,
    #[serde(flatten)]
    pub(super) preview: Preview,
    pub(super) execution: Execution,
}

fn ipc_error(error: MulticaError) -> CommandErrorVm {
    // No transport diagnostics or credentials cross the IPC boundary.
    CommandErrorVm::new(error.code(), serde_json::json!({}))
}

async fn read<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    workspace: String,
    generation: u64,
    registration_id: Option<String>,
    access: Access,
    fetch: impl FnOnce(&dyn TaskBoardSource, &ReadBinding, Execution) -> Result<T, MulticaError>
    + Send
    + 'static,
) -> CommandResult<T> {
    let unavailable = || ipc_error(MulticaError::NodeDeliveryUnavailable);
    let shared = bridge::shared_multica_state(&app).ok_or_else(unavailable)?;
    let Some(source) = app.try_state::<Arc<dyn TaskBoardSource>>() else {
        // Token failures can also be observed by heartbeat without a task source.
        if shared.try_lock().is_ok_and(|state| state.auth_invalidated) {
            return Err(ipc_error(MulticaError::TokenInvalid(String::new())));
        }
        return Err(unavailable());
    };
    let source = source.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        // Pin on the worker before any I/O, then recheck the same instance even
        // when a replacement registration reuses the runtime ID.
        let (binding, registration, sequence) = with_registration(
            &app,
            &shared,
            &workspace,
            generation,
            access,
            |origin, registration, state| {
                let binding = ReadBinding {
                    scope: PendingScope {
                        origin,
                        workspace_id: workspace.clone(),
                        runtime_id: registration.runtime_id.clone(),
                    },
                    generation,
                    registration_id: registration.registration_id.clone(),
                    auto_negotiated: super::auto::negotiated(&registration),
                };
                (binding, registration, state.board_access.begin(generation))
            },
        )?;
        if registration_id
            .as_ref()
            .is_some_and(|id| id != &binding.registration_id)
            || workspace.trim().is_empty()
            || binding.scope.runtime_id.trim().is_empty()
        {
            return Err(MulticaError::RuntimeOffline);
        }
        let check = |decision: Option<bool>| {
            let mut changed = false;
            let checked = with_registration(
                &app,
                &shared,
                &workspace,
                generation,
                access,
                |origin, current, state| {
                    if origin != binding.scope.origin || !Arc::ptr_eq(&current, &registration) {
                        return Err(MulticaError::RuntimeOffline);
                    }
                    if let Some(denied) = decision {
                        changed = state.board_access.observe(&workspace, sequence, denied);
                        if state.board_access.is_inaccessible(generation, &workspace) {
                            return Err(MulticaError::AuthFailed(String::new()));
                        }
                        if denied {
                            // A newer success superseded this refusal. Do not
                            // revoke the UI or return data from the failed read.
                            return Err(MulticaError::NetworkFailed(String::new()));
                        }
                    }
                    Ok(())
                },
            )?;
            if changed {
                bridge::emit_remote_source_settings_updated(&app);
            }
            checked
        };
        if !source.ready(&binding) {
            return Err(MulticaError::NodeDeliveryUnavailable);
        }
        check(None)?;
        // Use the same pinned registration as the data; never fetch a preview per row.
        let execution =
            if !registration.has_capability(crate::multica::client::RUNTIME_TASK_DELIVERY_V1) {
                Execution::Capability
            } else if !super::gateway::execution_enabled(
                &app,
                &binding.scope.workspace_id,
                &binding.registration_id,
            ) {
                Execution::Gateway
            } else {
                Execution::Ready
            };
        let result = fetch(source.as_ref(), &binding, execution);
        check(match &result {
            _ if matches!(access, Access::IssueDetail) => None,
            Ok(_) => Some(false),
            Err(MulticaError::AuthFailed(_)) => Some(true),
            _ => None,
        })?;
        if matches!(result, Err(MulticaError::TokenInvalid(_))) {
            crate::multica::loop_::observe_token_invalid(&app, generation);
        }
        result
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(ipc_error)
}

fn decimal(id: &str) -> bool {
    let digits = id.strip_prefix('-').unwrap_or(id);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn valid_page_request(
    project: Option<&str>,
    cursor: Option<&str>,
    registration: Option<&str>,
) -> bool {
    project.is_none_or(|id| !id.trim().is_empty())
        && cursor.is_none_or(|c| !c.trim().is_empty() && registration.is_some())
}

fn advances(next: Option<&str>, current: Option<&str>, empty: bool) -> bool {
    next.is_none_or(|c| !empty && !c.trim().is_empty() && Some(c) != current)
}

impl BoardPage {
    /// Called on the board's blocking worker, after page validation and before
    /// registration recheck. Local history is optional, not a remote read gate.
    fn link_local_runs<R: Runtime>(&mut self, app: &AppHandle<R>, scope: &PendingScope) {
        let mut tasks = self
            .groups
            .iter()
            .flat_map(|group| {
                group
                    .tasks
                    .iter()
                    .filter(|task| task.status != "queued")
                    .map(move |task| (task.remote_task_id.as_str(), group.issue_id.as_str()))
            })
            .peekable();
        if tasks.peek().is_none() {
            return;
        }
        let Some(context) = app
            .try_state::<DesktopState>()
            .and_then(|state| state.context().ok())
        else {
            return;
        };
        let paths = GoldBandPaths::new(context.repo_root);
        let Ok(mut links) = DeliveryStore::board_run_locators(&paths, scope, tasks) else {
            tracing::debug!(code = "multica.board_links_unavailable");
            return;
        };
        for task in self.groups.iter_mut().flat_map(|group| &mut group.tasks) {
            let link = links.remove(&task.remote_task_id);
            task.local_delivery_revision = link.as_ref().and_then(|link| link.delivery_revision);
            task.local_run = link.map(|link| ConversationRunLocatorVm {
                project_id: link.locator.project_id,
                task_id: link.locator.task_id,
                task_uuid: link.locator.task_uuid,
                run_id: link.locator.run_id,
            });
        }
    }

    fn valid(&self, query: &RemoteTaskBoardQuery) -> bool {
        let cursor = query.cursor.as_deref();
        if self.groups.len() > GROUP_LIMIT
            || !advances(self.next_cursor.as_deref(), cursor, self.groups.is_empty())
            || query.issue_id.is_some() && (self.groups.len() != 1 || self.next_cursor.is_some())
        {
            return false;
        }
        let mut issues = HashSet::new();
        self.groups.iter().all(|group| {
            !group.issue_id.trim().is_empty()
                && issues.insert(&group.issue_id)
                && query
                    .issue_id
                    .as_ref()
                    .is_none_or(|id| id == &group.issue_id)
                && group.tasks.len() <= TASK_LIMIT
                && advances(group.next_cursor.as_deref(), cursor, group.tasks.is_empty())
        })
    }

    /// Validate the raw page first. Drop *all* copies of an ambiguous task,
    /// including collisions across groups, without rewriting source cursors.
    fn retain_identifiable_tasks(&mut self) {
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for task in self.groups.iter().flat_map(|group| &group.tasks) {
            if !seen.insert(&task.remote_task_id) {
                duplicates.insert(task.remote_task_id.clone());
            }
        }
        for group in &mut self.groups {
            group.tasks.retain(|task| {
                !task.remote_task_id.trim().is_empty() && !duplicates.contains(&task.remote_task_id)
            });
        }
    }
}

#[tauri::command]
pub(crate) async fn get_remote_task_board<R: Runtime>(
    app: AppHandle<R>,
    query: RemoteTaskBoardQuery,
) -> CommandResult<RemoteTaskBoardPageVm> {
    if !valid_page_request(
        query.project_id.as_deref(),
        query.cursor.as_deref(),
        query.registration_id.as_deref(),
    ) || query
        .issue_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty() || query.cursor.is_none())
        || (query.plan_id.is_some() && query.project_id.is_none())
        || query
            .plan_id
            .as_ref()
            .is_some_and(|plan| plan.as_deref().is_some_and(|id| !decimal(id)))
    {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    let access = if query.cursor.is_none() {
        Access::BoardProbe
    } else {
        Access::BoardRead
    };
    let snapshot_app = app.clone();
    read(
        app,
        query.workspace_id.clone(),
        query.binding_generation,
        query.registration_id.clone(),
        access,
        move |source, binding, execution| {
            let (observed, mut page) = source.board(binding, &query)?;
            if &observed != binding {
                return Err(MulticaError::RuntimeOffline);
            }
            if !page.valid(&query) {
                return Err(MulticaError::NetworkFailed(String::new()));
            }
            page.retain_identifiable_tasks();
            page.link_local_runs(&snapshot_app, &binding.scope);
            let enabled = if matches!(execution, Execution::Ready) {
                super::auto::board_projects(&snapshot_app, binding)
            } else {
                Default::default()
            };
            for group in &mut page.groups {
                let project = group.project_id.as_ref().and_then(|id| enabled.get(id));
                group.auto_executable = project.is_some();
                for task in &mut group.tasks {
                    task.needs_attention = task.status == "queued"
                        && project.is_some_and(|failed| failed.contains(&task.remote_task_id))
                        || matches!(task.status.as_str(), "running" | "dispatched")
                            && super::interventions::needs_attention(
                                &snapshot_app,
                                &task.remote_task_id,
                            );
                }
            }
            Ok(RemoteTaskBoardPageVm {
                execution,
                auto_negotiated: binding.auto_negotiated,
                workspace_id: observed.scope.workspace_id,
                binding_generation: observed.generation,
                runtime_id: observed.scope.runtime_id,
                registration_id: observed.registration_id,
                page,
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn get_remote_task_options<R: Runtime>(
    app: AppHandle<R>,
    query: RemoteTaskOptionsQuery,
) -> CommandResult<RemoteTaskOptionsPageVm> {
    if !valid_page_request(
        query.project_id.as_deref(),
        query.cursor.as_deref(),
        query.registration_id.as_deref(),
    ) {
        return Err(ipc_error(MulticaError::RuntimeOffline));
    }
    read(
        app,
        query.workspace_id.clone(),
        query.binding_generation,
        query.registration_id.clone(),
        Access::BoardRead,
        move |source, binding, _| {
            let (observed, page) = source.options(binding, &query)?;
            if &observed != binding || page.project_id != query.project_id {
                return Err(MulticaError::RuntimeOffline);
            }
            let plan_options = query.project_id.is_some();
            let page_shape_valid = if plan_options {
                page.items.len() <= OPTION_LIMIT
                    && advances(
                        page.next_cursor.as_deref(),
                        query.cursor.as_deref(),
                        page.items.is_empty(),
                    )
            } else {
                // Projects are returned as one bounded, unpaginated list.
                page.items.len() <= PROJECT_OPTION_LIMIT && page.next_cursor.is_none()
            };
            let mut ids = HashSet::new();
            if !page_shape_valid
                || page.items.iter().any(|item| {
                    item.id.trim().is_empty()
                        || !ids.insert(&item.id)
                        || (plan_options && !decimal(&item.id))
                })
            {
                return Err(MulticaError::NetworkFailed(String::new()));
            }
            Ok(RemoteTaskOptionsPageVm {
                workspace_id: observed.scope.workspace_id,
                binding_generation: observed.generation,
                registration_id: observed.registration_id,
                page,
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn preview_remote_queued_task<R: Runtime>(
    app: AppHandle<R>,
    locator: RemoteQueueLocator,
) -> CommandResult<RemoteQueuePreviewVm> {
    read(
        app,
        locator.workspace_id.clone(),
        locator.binding_generation,
        Some(locator.registration_id.clone()),
        Access::BoardRead,
        move |source, binding, execution| {
            if binding.scope.runtime_id != locator.runtime_id
                || locator.remote_task_id.trim().is_empty()
            {
                return Err(MulticaError::RuntimeOffline);
            }
            let (target, preview) = source.preview(binding, &locator.remote_task_id)?;
            if target.scope != binding.scope
                || target.generation != binding.generation
                || target.remote_task_id != locator.remote_task_id
            {
                return Err(MulticaError::RuntimeOffline);
            }
            Ok(RemoteQueuePreviewVm {
                locator,
                execution: if preview.is_node_task {
                    execution
                } else {
                    Execution::Node
                },
                preview,
            })
        },
    )
    .await
}
