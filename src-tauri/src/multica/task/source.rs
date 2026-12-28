//! Production read-only task-board source backed by the Multica daemon HTTP
//! endpoints (2026-12-22 contract reply section 2).
//!
//! Every trait call reads the current desktop configuration without caching
//! tokens or board results. Regular pages use one HTTP request; the
//! unscheduled-plan filter pages until one matching group or exhaustion.

use gold_band::app::multica_task::Target;
use gold_band::config::RuntimeConfig;
use tauri::Manager;

use super::board::{
    BoardPage, GROUP_LIMIT, OPTION_LIMIT, OptionsPage, Preview, ReadBinding, RemoteBoardFilter,
    RemoteBoardTaskVm, RemoteTaskBoardQuery, RemoteTaskGroupVm, RemoteTaskOptionVm,
    RemoteTaskOptionsQuery, TaskBoardSource,
};
use crate::multica::client::{
    DaemonProject, DaemonReleasePlan, DaemonReleasePlans, DaemonTask, DaemonTaskBoardIssue,
    DaemonTaskBoardQuery, DaemonTaskBoardResponse, MulticaClient,
};
use crate::multica::config::{get_pat, multica_base_url, multica_settings};
use crate::multica::error::MulticaError;
use crate::state::DesktopState;

const MATERIAL_LIMIT: usize = 50;

pub(crate) struct HttpTaskBoardSource {
    app: tauri::AppHandle,
}

impl HttpTaskBoardSource {
    pub(crate) fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }

    fn client(&self) -> Result<MulticaClient, MulticaError> {
        let desktop = self
            .app
            .try_state::<DesktopState>()
            .ok_or(MulticaError::NodeDeliveryUnavailable)?;
        desktop
            .try_read_config(client_from_config)
            .map_err(|_| MulticaError::NodeDeliveryUnavailable)?
            .flatten()
            .ok_or(MulticaError::NodeDeliveryUnavailable)
    }
}

/// Same admission as `bridge::multica_client`, without cloning the whole
/// desktop context; the config is read fresh on every call.
fn client_from_config(config: &RuntimeConfig) -> Option<MulticaClient> {
    let settings = multica_settings(config);
    if !settings.enabled || !settings.connected {
        return None;
    }
    let base_url = multica_base_url(config)?;
    let pat = get_pat(config)?;
    MulticaClient::new(base_url, Some(pat)).ok()
}

impl TaskBoardSource for HttpTaskBoardSource {
    fn ready(&self, binding: &ReadBinding) -> bool {
        if binding.scope.workspace_id.trim().is_empty()
            || binding.scope.runtime_id.trim().is_empty()
            || binding.registration_id.trim().is_empty()
        {
            return false;
        }
        let Some(desktop) = self.app.try_state::<DesktopState>() else {
            return false;
        };
        desktop
            .try_read_config(|config| {
                client_from_config(config).is_some()
                    && config
                        .desktop_multica_workspaces
                        .iter()
                        .any(|workspace| workspace.id == binding.scope.workspace_id)
            })
            .ok()
            .flatten()
            .unwrap_or(false)
    }

    fn board(
        &self,
        binding: &ReadBinding,
        query: &RemoteTaskBoardQuery,
    ) -> Result<(ReadBinding, BoardPage), MulticaError> {
        let (wire, unscheduled_only) = board_wire_query(query)?;
        let client = self.client()?;
        // Called from board::read's blocking worker, never from an async
        // runtime or event thread.
        if !unscheduled_only {
            let response = tauri::async_runtime::block_on(
                client.daemon_task_board(&binding.scope.runtime_id, &wire),
            )?;
            let page = map_board_page(binding, query, response)?;
            return Ok((binding.clone(), page));
        }
        if query.issue_id.is_some() {
            let response = tauri::async_runtime::block_on(
                client.daemon_task_board(&binding.scope.runtime_id, &wire),
            )?;
            let page = map_unscheduled_issue_page(binding, query, response)?;
            return Ok((binding.clone(), page));
        }
        // Contract reply 二.1: B1 has no unscheduled filter parameter; filter
        // group pages locally and keep paging while a page has no match and a
        // continuation cursor exists. A page advances or fails, never loops.
        let page = collect_unscheduled_groups(binding, &wire, |page_wire| {
            tauri::async_runtime::block_on(
                client.daemon_task_board(&binding.scope.runtime_id, page_wire),
            )
        })?;
        Ok((binding.clone(), page))
    }

    fn options(
        &self,
        binding: &ReadBinding,
        query: &RemoteTaskOptionsQuery,
    ) -> Result<(ReadBinding, OptionsPage), MulticaError> {
        let request = options_request(binding, query)?;
        let client = self.client()?;
        let page = match request {
            OptionsRequest::Projects => {
                let projects = tauri::async_runtime::block_on(
                    client.daemon_projects(&binding.scope.workspace_id),
                )?;
                map_project_options(projects)
            }
            OptionsRequest::ReleasePlans {
                workspace_id,
                project_id,
                limit,
                cursor,
            } => {
                let plans = tauri::async_runtime::block_on(client.daemon_release_plans(
                    workspace_id,
                    project_id,
                    limit,
                    cursor,
                ))?;
                map_release_plan_options(project_id, plans)
            }
        };
        Ok((binding.clone(), page))
    }

    fn progress(
        &self,
        binding: &ReadBinding,
        issue: uuid::Uuid,
    ) -> Result<Vec<super::board::progress::Node>, MulticaError> {
        let bytes = tauri::async_runtime::block_on(
            self.client()?
                .issue_progress_body(&binding.scope.workspace_id, issue),
        )?;
        super::board::progress::parse(&bytes, &binding.scope.workspace_id, issue)
    }

    fn preview(
        &self,
        binding: &ReadBinding,
        remote_task_id: &str,
    ) -> Result<(Target, Preview), MulticaError> {
        let client = self.client()?;
        let task = tauri::async_runtime::block_on(
            client.daemon_task_preview(&binding.scope.runtime_id, remote_task_id),
        )?;
        let preview = map_preview(binding, remote_task_id, task)?;
        Ok((
            Target {
                scope: binding.scope.clone(),
                generation: binding.generation,
                remote_task_id: remote_task_id.to_owned(),
            },
            preview,
        ))
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

pub(super) fn board_wire_query(
    query: &RemoteTaskBoardQuery,
) -> Result<(DaemonTaskBoardQuery, bool), MulticaError> {
    let status_group = match query.filter {
        RemoteBoardFilter::All => None,
        RemoteBoardFilter::Queued => Some("queued,active".to_owned()),
        RemoteBoardFilter::Running => Some("active".to_owned()),
        RemoteBoardFilter::Finished => Some("done".to_owned()),
    };
    let (release_plan_id, unscheduled_only) = match &query.plan_id {
        None => (None, false),
        Some(Some(id)) => (Some(id.clone()), false),
        // Contract reply 二.1: no B1 wire parameter for unscheduled; the
        // source filters response groups by `release_plan_id == null` locally.
        Some(None) => (None, true),
    };
    let (cursor, task_cursor) = match query.issue_id.as_deref() {
        Some(_) => {
            let cursor = non_empty(query.cursor.clone()).ok_or_else(|| {
                MulticaError::NetworkFailed("task cursor is required for issue task page".into())
            })?;
            // Deep read of one issue: only task_cursor is sent (contract 2.3).
            (None, Some(cursor))
        }
        None => (query.cursor.clone(), None),
    };
    Ok((
        DaemonTaskBoardQuery {
            status_group,
            project_id: non_empty(query.project_id.clone()),
            release_plan_id,
            q: search_query(&query.search),
            limit: Some(GROUP_LIMIT as u32),
            cursor,
            task_cursor,
        },
        unscheduled_only,
    ))
}

/// What the server receives for the search box (2026-12-25 reference 3.7): `q`
/// is an issue number only when purely numeric, and a title substring otherwise.
/// The board shows keys such as `WHRD-36085`, so a bare key searches its number.
pub(super) fn search_query(search: &str) -> Option<String> {
    let trimmed = search.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.split_once('-') {
        Some((prefix, number))
            if !prefix.is_empty()
                && prefix.bytes().all(|byte| byte.is_ascii_alphabetic())
                && !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            Some(number.to_owned())
        }
        _ => Some(trimmed.to_owned()),
    }
}

/// The status categories a workspace status can inherit from (2026-12-25
/// reference 4). An id outside this list is a status the workspace defined itself.
const ISSUE_STATUS_CATEGORIES: [&str; 7] = [
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "blocked",
    "done",
    "cancelled",
];

fn ensure_board_runtime(
    binding: &ReadBinding,
    response: &DaemonTaskBoardResponse,
) -> Result<(), MulticaError> {
    if response
        .runtime_id
        .as_deref()
        .is_some_and(|runtime_id| runtime_id != binding.scope.runtime_id)
    {
        return Err(MulticaError::NetworkFailed(
            "task-board runtime does not match registration".into(),
        ));
    }
    Ok(())
}

/// Keep only unscheduled groups (`release_plan_id` absent/blank) and preserve
/// the server continuation cursor.
pub(super) fn filter_unscheduled_page(
    response: DaemonTaskBoardResponse,
) -> (Vec<RemoteTaskGroupVm>, Option<String>) {
    let groups = response
        .issues
        .into_iter()
        .filter(|issue| {
            issue
                .release_plan_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
        })
        .map(map_group)
        .collect();
    (groups, non_empty(response.next_cursor))
}

/// Follow server group pages while the unscheduled filter yields no group,
/// stopping at the first matching page or at cursor exhaustion.
pub(super) fn collect_unscheduled_groups(
    binding: &ReadBinding,
    wire: &DaemonTaskBoardQuery,
    mut fetch: impl FnMut(&DaemonTaskBoardQuery) -> Result<DaemonTaskBoardResponse, MulticaError>,
) -> Result<BoardPage, MulticaError> {
    let mut cursor = wire.cursor.clone();
    let mut seen = std::collections::HashSet::new();
    loop {
        let mut page_wire = wire.clone();
        page_wire.cursor = cursor.clone();
        let response = fetch(&page_wire)?;
        ensure_board_runtime(binding, &response)?;
        let (groups, next_cursor) = filter_unscheduled_page(response);
        if !groups.is_empty() || next_cursor.is_none() {
            return Ok(BoardPage {
                groups,
                next_cursor,
            });
        }
        let next_cursor = next_cursor.expect("checked some cursor");
        if cursor.as_deref() == Some(next_cursor.as_str()) || !seen.insert(next_cursor.clone()) {
            return Err(MulticaError::NetworkFailed(
                "task-board cursor did not advance".into(),
            ));
        }
        cursor = Some(next_cursor);
    }
}

/// Deep task-page continuation under the unscheduled filter must still name an
/// unscheduled group.
pub(super) fn map_unscheduled_issue_page(
    binding: &ReadBinding,
    query: &RemoteTaskBoardQuery,
    response: DaemonTaskBoardResponse,
) -> Result<BoardPage, MulticaError> {
    let page = map_board_page(binding, query, response)?;
    if page
        .groups
        .first()
        .is_some_and(|group| group.plan_name != Some(None))
    {
        return Err(MulticaError::NetworkFailed(
            "task-board issue is no longer unscheduled".into(),
        ));
    }
    Ok(page)
}

pub(super) fn map_board_page(
    binding: &ReadBinding,
    query: &RemoteTaskBoardQuery,
    response: DaemonTaskBoardResponse,
) -> Result<BoardPage, MulticaError> {
    ensure_board_runtime(binding, &response)?;
    if let Some(issue_id) = query.issue_id.as_deref() {
        let mut issues = response.issues;
        if issues.len() != 1 || issues[0].issue_id.as_str() != issue_id {
            return Err(MulticaError::NetworkFailed(
                "task-board issue does not match task cursor".into(),
            ));
        }
        let group = map_group(issues.pop().expect("checked single issue"));
        return Ok(BoardPage {
            groups: vec![group],
            next_cursor: None,
        });
    }
    Ok(BoardPage {
        groups: response.issues.into_iter().map(map_group).collect(),
        next_cursor: non_empty(response.next_cursor),
    })
}

fn map_group(issue: DaemonTaskBoardIssue) -> RemoteTaskGroupVm {
    let issue_id = issue.issue_id;
    let issue_key = non_empty(issue.issue_key);
    let issue_title = non_empty(issue.title)
        .or(issue_key.clone())
        .unwrap_or_else(|| issue_id.clone());
    // The category is what the board translates; a status id outside the categories
    // is the workspace's own and is shown by the name the server gives for it.
    let raw_status = non_empty(issue.status);
    let issue_status = non_empty(issue.status_category)
        .or(raw_status.clone())
        .unwrap_or_default();
    let issue_status_name = match (raw_status, non_empty(issue.status_name)) {
        (Some(raw), Some(name)) if !ISSUE_STATUS_CATEGORIES.contains(&raw.as_str()) => Some(name),
        _ => None,
    };
    let project_id = non_empty(issue.project_id);
    let project_name = non_empty(issue.project_name);
    // null/empty plan id = unscheduled; id without name = unresolvable plan.
    let plan_name = match non_empty(issue.release_plan_id) {
        None => Some(None),
        Some(_) => non_empty(issue.release_plan_name).map(Some),
    };
    let tasks = issue
        .tasks
        .into_iter()
        .map(|row| {
            let node_name = non_empty(row.node_name).or_else(|| non_empty(row.node_key));
            RemoteBoardTaskVm {
                // A task from another project must never disappear from the manual queue.
                auto_execute: row.auto_execute.filter(|flag| {
                    !*flag
                        || (row.project_id == project_id
                            && project_id.is_some()
                            && non_empty(row.flow_node_run_id).is_some())
                }),
                needs_attention: false,
                is_node_task: (node_name.is_some() || non_empty(row.node_id).is_some())
                    .then_some(true),
                remote_task_id: row.task_id,
                task_title: non_empty(row.thread_name).or_else(|| non_empty(row.title)),
                local_run: None,
                node_name: node_name.unwrap_or_default(),
                round: row.round.unwrap_or(0),
                agent_name: non_empty(row.agent_name)
                    .or_else(|| non_empty(row.agent_id))
                    .unwrap_or_default(),
                status: row.status,
            }
        })
        .collect();
    RemoteTaskGroupVm {
        project_id,
        auto_executable: false,
        issue_id,
        issue_key,
        issue_title,
        issue_status,
        issue_status_name,
        project_name,
        plan_name,
        tasks,
        next_cursor: non_empty(issue.next_tasks_cursor),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum OptionsRequest<'a> {
    Projects,
    ReleasePlans {
        workspace_id: &'a str,
        project_id: &'a str,
        limit: u32,
        cursor: Option<&'a str>,
    },
}

pub(super) fn options_request<'a>(
    binding: &'a ReadBinding,
    query: &'a RemoteTaskOptionsQuery,
) -> Result<OptionsRequest<'a>, MulticaError> {
    let Some(project_id) = query.project_id.as_deref() else {
        if query.cursor.is_some() {
            return Err(MulticaError::NetworkFailed(
                "project options are not paginated".into(),
            ));
        }
        return Ok(OptionsRequest::Projects);
    };
    Ok(OptionsRequest::ReleasePlans {
        workspace_id: &binding.scope.workspace_id,
        project_id,
        limit: OPTION_LIMIT as u32,
        cursor: query.cursor.as_deref(),
    })
}

pub(super) fn map_project_options(projects: Vec<DaemonProject>) -> OptionsPage {
    let items = projects
        .into_iter()
        .map(|project| {
            let DaemonProject { id, title, name } = project;
            let name = non_empty(title)
                .or(non_empty(name))
                .unwrap_or_else(|| id.clone());
            RemoteTaskOptionVm { id, name }
        })
        .collect();
    OptionsPage {
        project_id: None,
        items,
        next_cursor: None,
    }
}

pub(super) fn map_release_plan_options(project_id: &str, plans: DaemonReleasePlans) -> OptionsPage {
    let items = plans
        .items
        .into_iter()
        .map(|plan| {
            let DaemonReleasePlan { id, name, title } = plan;
            let name = non_empty(name)
                .or(non_empty(title))
                .unwrap_or_else(|| id.clone());
            RemoteTaskOptionVm { id, name }
        })
        .collect();
    OptionsPage {
        project_id: Some(project_id.to_owned()),
        items,
        next_cursor: non_empty(plans.next_cursor),
    }
}

pub(super) fn map_preview(
    binding: &ReadBinding,
    remote_task_id: &str,
    task: DaemonTask,
) -> Result<Preview, MulticaError> {
    if task.id.as_deref() != Some(remote_task_id)
        || task.runtime_id.as_deref() != Some(binding.scope.runtime_id.as_str())
        || task.workspace_id.as_deref() != Some(binding.scope.workspace_id.as_str())
    {
        return Err(MulticaError::NetworkFailed(
            "task preview identity does not match request".into(),
        ));
    }
    // Preview authority exists only while the task is still queued.
    if task.status.as_deref() != Some("queued") {
        return Err(MulticaError::TaskNotFound);
    }
    let goal = non_empty(task.thread_name)
        .or(non_empty(task.issue_title))
        .unwrap_or_default();
    // issue_description is the authoritative body; keep it byte-for-byte.
    let content = task.issue_description.unwrap_or_default();
    let materials = task
        .issue_attachments
        .iter()
        .filter_map(attachment_label)
        .take(MATERIAL_LIMIT)
        .map(str::to_owned)
        .collect();
    // Only a complete node identity can be claimed by the delivery gateway. Ordinary
    // assignments can also have kind=direct, and are preview-only.
    let is_node_task = task.flow.as_ref().is_some_and(|flow| {
        flow.run
            .as_ref()
            .and_then(|r| r.id.as_deref())
            .is_some_and(|id| !id.trim().is_empty())
            && flow
                .node
                .as_ref()
                .and_then(|n| n.id.as_deref())
                .is_some_and(|id| !id.trim().is_empty())
            && flow
                .round
                .or(task.flow_round)
                .is_some_and(|round| round > 0)
    });
    let auto_target = task.flow.as_ref().and_then(|flow| {
        if !is_node_task || task.auto_execute != Some(true) {
            return None;
        }
        Some(super::auto::AutoTarget {
            project_id: non_empty(task.project_id)?,
            issue_id: non_empty(task.issue_id)?,
            flow_node_run_id: non_empty(task.flow_node_run_id)?,
            run_id: flow.run.as_ref()?.id.clone()?,
            node_id: flow.node.as_ref()?.id.clone()?,
            round: flow.round.or(task.flow_round)?,
        })
    });
    let output_fields = task
        .flow
        .and_then(|flow| flow.output_schema)
        .filter(|value| !value.is_null())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| MulticaError::NetworkFailed("invalid preview output fields".into()))?
        .unwrap_or_default();
    Ok(Preview {
        auto_target,
        goal,
        content,
        materials,
        output_fields,
        handoff: non_empty(task.handoff_note),
        is_node_task,
    })
}

fn attachment_label(value: &serde_json::Value) -> Option<&str> {
    match value {
        serde_json::Value::String(text) => (!text.trim().is_empty()).then_some(text.as_str()),
        serde_json::Value::Object(map) => ["filename", "name"].into_iter().find_map(|key| {
            map.get(key)
                .and_then(serde_json::Value::as_str)
                .filter(|text| !text.trim().is_empty())
        }),
        _ => None,
    }
}
