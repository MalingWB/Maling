use super::{REMOTE, SharedMulticaState, Target, WorkspaceSync, desktop, isolated_home};
use crate::commands::CommandResult;
use crate::multica::{
    MulticaError,
    task::board::{
        BoardPage, OptionsPage, Preview, ReadBinding, RemoteBoardFilter, RemoteBoardTaskVm,
        RemoteQueueLocator, RemoteTaskBoardQuery, RemoteTaskGroupVm, RemoteTaskOptionVm,
        RemoteTaskOptionsQuery, TaskBoardSource, get_remote_task_board as board,
        get_remote_task_options as options, preview_remote_queued_task as preview,
    },
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use tauri::Manager;

use crate::multica::client::RUNTIME_TASK_DELIVERY_V1;
use gold_band::{
    app::multica_task::{Claim, Gateway},
    multica_delivery::local::{DeliveryTask, SubmissionReply, SubmissionRequest},
    runtime::RunState,
};

struct InstalledGateway;

impl Gateway for InstalledGateway {
    fn ready(&self, _: &Target) -> anyhow::Result<()> {
        anyhow::bail!("offline")
    }

    fn claim_queued(&self, _: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        anyhow::bail!("unavailable")
    }

    fn register(&self, _: &Target, _: &DeliveryTask, _: &RunState) -> bool {
        false
    }

    fn start(&self, _: &Target, _: &DeliveryTask) -> bool {
        false
    }

    fn live(&self, _: &Target, _: &DeliveryTask, _: Option<&[u8]>) -> bool {
        false
    }

    fn send(&self, _: &Target, _: SubmissionRequest<'_>) -> SubmissionReply {
        SubmissionReply::Unknown
    }
}

const PLAN: &str = "-90071992547409931234";
const UNAVAILABLE: &str = "multica.node-delivery-unavailable";
const STALE: &str = "multica.runtime-offline";
const DENIED: &str = "multica.auth-failed";
const RETRY: &str = "multica.network-failed";
const EXPIRED: &str = "multica.token-invalid";

struct Source {
    target: Target,
    ready: AtomicBool,
    reads: AtomicUsize,
    during_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Source {
    fn new(target: Target) -> Arc<Self> {
        Arc::new(Self {
            target,
            ready: true.into(),
            reads: 0.into(),
            during_read: Mutex::new(None),
        })
    }

    fn read(&self) {
        self.reads.fetch_add(1, SeqCst);
        if let Some(change) = self.during_read.lock().unwrap().take() {
            change();
        }
    }
}

impl TaskBoardSource for Source {
    fn ready(&self, binding: &ReadBinding) -> bool {
        binding.scope == self.target.scope
            && binding.generation == self.target.generation
            && self.ready.load(SeqCst)
    }

    fn board(
        &self,
        binding: &ReadBinding,
        query: &RemoteTaskBoardQuery,
    ) -> Result<(ReadBinding, BoardPage), MulticaError> {
        self.read();
        let mut observed = binding.clone();
        let mut group_count = 1;
        let mut task_count = 1;
        let mut group_start = 0;
        let mut task_start = 0;
        let mut next_cursor = None;
        let mut more_tasks = None;
        match (
            query.search.as_str(),
            query.cursor.as_deref(),
            query.issue_id.as_deref(),
        ) {
            ("GB-201", cursor, issue)
                if query.filter == RemoteBoardFilter::Queued
                    && query.project_id.as_deref() == Some("project")
                    && query.plan_id == Some(Some(PLAN.into())) =>
            {
                match (cursor, issue) {
                    (None, None) => {
                        group_count = 20;
                        task_count = 20;
                        next_cursor = Some("groups".into());
                        more_tasks = Some("tasks".into());
                    }
                    (Some("groups"), None) => group_start = 20,
                    (Some("tasks"), Some("issue-0")) => task_start = 20,
                    _ => return Err(MulticaError::NetworkFailed("invalid cursor".into())),
                }
            }
            ("", None, None) if query.plan_id.is_none() => {}
            ("unscheduled", None, None) if query.plan_id == Some(None) => {}
            ("mixed", ..) => {
                task_count = 4;
                more_tasks = Some("tasks".into());
                next_cursor = Some("groups".into());
            }
            ("history", ..) => {
                group_start = 1;
                group_count = 2;
                task_count = 4;
            }
            ("oversized-groups", ..) => group_count = 21,
            ("oversized-tasks", ..) => task_count = 21,
            ("wrong-group", ..) => group_start = 1,
            ("multiple-groups", ..) => group_count = 2,
            ("repeating", Some(c), ..) => more_tasks = Some(c.into()),
            ("wrong-runtime", ..) => observed.scope.runtime_id = "other".into(),
            ("wrong-workspace", ..) => observed.scope.workspace_id = "other".into(),
            ("wrong-origin", ..) => observed.scope.origin.account = "other".into(),
            ("wrong-generation", ..) => observed.generation += 1,
            ("wrong-registration", ..) => observed.registration_id = "other".into(),
            ("denied", ..) => return Err(MulticaError::AuthFailed("private".into())),
            ("expired", ..) => return Err(MulticaError::TokenInvalid("private".into())),
            _ => return Err(MulticaError::NetworkFailed("private".into())),
        }
        let groups = (group_start..group_start + group_count)
            .map(|i| RemoteTaskGroupVm {
                project_id: Some("project".into()),
                auto_executable: false,
                issue_id: format!("issue-{i}"),
                issue_key: Some("GB-201".into()),
                issue_title: "title".into(),
                issue_status: "review".into(),
                issue_status_name: None,
                project_name: Some("project".into()),
                plan_name: query
                    .plan_id
                    .as_ref()
                    .map(|plan| plan.as_ref().map(|_| "plan".into())),
                tasks: (task_start..task_start + task_count)
                    .map(|j| RemoteBoardTaskVm {
                        auto_execute: None,
                        task_title: None,
                        local_run: None,
                        local_delivery_revision: None,
                        needs_attention: false,
                        is_node_task: Some(true),
                        remote_task_id: match (query.search.as_str(), i, j) {
                            (_, 0, 0) => REMOTE.into(),
                            ("mixed", _, 1) => " ".into(),
                            ("mixed", _, _) => "duplicate".into(),
                            _ => format!("task-{i}-{j}"),
                        },
                        node_name: "node".into(),
                        round: 2,
                        agent_name: "agent".into(),
                        status: if query.search == "history" {
                            "completed".into()
                        } else {
                            "queued".into()
                        },
                    })
                    .collect(),
                next_cursor: if i == 0 { more_tasks.clone() } else { None },
            })
            .collect();
        Ok((
            observed,
            BoardPage {
                groups,
                next_cursor,
            },
        ))
    }

    fn options(
        &self,
        binding: &ReadBinding,
        query: &RemoteTaskOptionsQuery,
    ) -> Result<(ReadBinding, OptionsPage), MulticaError> {
        self.read();
        let mut observed = binding.clone();
        let mut project_id = query.project_id.clone();
        let count = match query.cursor.as_deref() {
            None => 50,
            Some("end") => 0,
            Some("oversized") => 51,
            Some("projects-200") => 200,
            Some("projects-501") => 501,
            Some("wrong-project") => {
                project_id = Some("other".into());
                1
            }
            Some("wrong-scope") => {
                observed.scope.workspace_id = "other".into();
                1
            }
            _ => return Err(MulticaError::NetworkFailed("private".into())),
        };
        let items = (0..count)
            .map(|i| RemoteTaskOptionVm {
                id: if project_id.is_none() {
                    format!("project-{i}")
                } else if i == 0 {
                    PLAN.into()
                } else {
                    i.to_string()
                },
                name: "name".into(),
            })
            .collect();
        let next_cursor = (project_id.is_some() && query.cursor.is_none()).then(|| "end".into());
        Ok((
            observed,
            OptionsPage {
                project_id,
                items,
                // Project lists are unpaginated; only release plans carry a cursor.
                next_cursor,
            },
        ))
    }

    fn progress(
        &self,
        _: &ReadBinding,
        _: uuid::Uuid,
    ) -> Result<Vec<crate::multica::task::board::progress::Node>, MulticaError> {
        self.read();
        Ok(vec![])
    }

    fn preview(&self, _: &ReadBinding, task: &str) -> Result<(Target, Preview), MulticaError> {
        self.read();
        if task == "denied" {
            return Err(MulticaError::AuthFailed("private".into()));
        }
        Ok((
            self.target.clone(),
            Preview {
                auto_target: None,
                goal: "goal".into(),
                content: "goal prompt".into(),
                materials: vec!["ref".into()],
                output_fields: vec![],
                handoff: None,
                is_node_task: true,
            },
        ))
    }
}

fn error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured read failure");
    assert_eq!(error.code, code);
    assert!(!error.params.to_string().contains("private"));
}

fn query(search: &str) -> RemoteTaskBoardQuery {
    serde_json::from_value(json!({
        "workspaceId":"ws", "bindingGeneration":0, "projectId":null, "filter":"all",
        "search":search, "cursor":null, "issueId":null
    }))
    .unwrap()
}

fn locator(registration: &str) -> RemoteQueueLocator {
    RemoteQueueLocator {
        workspace_id: "ws".into(),
        binding_generation: 0,
        runtime_id: "runtime".into(),
        registration_id: registration.into(),
        remote_task_id: REMOTE.into(),
    }
}

fn options_query(project: Option<&str>) -> RemoteTaskOptionsQuery {
    RemoteTaskOptionsQuery {
        workspace_id: "ws".into(),
        binding_generation: 0,
        registration_id: None,
        project_id: project.map(str::to_owned),
        cursor: None,
    }
}

#[tokio::test]
async fn auto_settings_persist_and_only_a_negotiated_registration_discovers_tasks() {
    use crate::multica::{
        client::{test_client, tests::mock_http_responses},
        task::auto,
    };
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, project, target) = desktop(home);
    let handle = app.handle();
    let desktop = app.state::<crate::state::DesktopState>();
    let context = desktop.context().unwrap();
    let local = context.app();
    let mut saved = local.load_settings().unwrap();
    saved.desktop_multica_account = context.config.desktop_multica_account.clone();
    saved.desktop_multica_base_url = context.config.desktop_multica_base_url.clone();
    saved.desktop_multica_pat = context.config.desktop_multica_pat.clone();
    saved.desktop_multica_enabled = Some(true);
    saved.desktop_multica_workspaces = Some(context.config.desktop_multica_workspaces.clone());
    saved.agents = Some(context.config.agents.clone());
    local.save_settings(&saved).unwrap();
    let entry = serde_json::from_value(json!({
        "workspaceId":"ws", "remoteProjectId":"project", "projectId": project,
        "enabled": false, "baseBranch":"main", "direct":{"agentType":super::AGENT}
    }))
    .unwrap();
    let first = auto::save_multica_auto_execute_project(handle.clone(), entry)
        .await
        .unwrap();
    assert_eq!(json!(first)["projects"][0]["enabled"], false);
    error(
        auto::save_multica_auto_execute_concurrency(handle.clone(), 5).await,
        "multica.invalid-auto-setting",
    );
    let updated = auto::save_multica_auto_execute_concurrency(handle.clone(), 3)
        .await
        .unwrap();
    assert_eq!(json!(updated)["concurrency"], 3);
    assert_eq!(
        json!(auto::get_multica_auto_execute_settings(handle.clone()).unwrap()),
        json!(updated)
    );
    let mut saved = local.load_settings().unwrap();
    assert_eq!(saved.desktop_multica_auto_concurrency, Some(3));
    assert_eq!(
        saved.desktop_multica_auto_origin.as_ref(),
        Some(&target.scope.origin)
    );
    // Simulate a previously enabled setting restored at startup. No real service or Git checkout.
    saved.desktop_multica_auto_projects.as_mut().unwrap()[0].enabled = true;
    desktop.update_settings_config(&saved).unwrap();
    app.manage::<Arc<dyn TaskBoardSource>>(Source::new(target.clone()));
    app.manage::<Arc<dyn Gateway>>(Arc::new(InstalledGateway));
    let (base, requests) = mock_http_responses(vec![(503, "unavailable")]);
    let client = test_client(base);
    let before = json!(board(handle.clone(), query("")).await.unwrap());
    auto::discover(handle.clone(), client.clone(), target.generation).await;
    app.state::<SharedMulticaState>()
        .lock()
        .unwrap()
        .set_runtime_id_with_capabilities(
            "ws",
            "runtime",
            vec![
                RUNTIME_TASK_DELIVERY_V1.into(),
                "runtime-flow-auto-execute-v1".into(),
            ],
        );
    let ready = json!(board(handle.clone(), query("")).await.unwrap());
    assert_eq!(ready["groups"][0]["autoExecutable"], true);
    auto::discover(handle.clone(), client, target.generation).await;
    let requests = requests.join().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with(
        "GET /api/daemon/runtimes/runtime/tasks/auto-pending?project_id=project&limit=1 HTTP/"
    ));
    let failed = json!(board(handle.clone(), query("")).await.unwrap());
    assert_eq!(failed["groups"][0]["autoExecutable"], false);
    assert_eq!(before["autoNegotiated"], false);
    assert_eq!(ready["autoNegotiated"], true);
    assert_eq!(failed["autoNegotiated"], true);
}

#[tokio::test]
async fn task_board_links_only_bound_local_runs_after_acceptance_without_active_claims() {
    use super::pending::{Seed, database, seed};
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let source = Source::new(target.clone());
    app.manage::<Arc<dyn TaskBoardSource>>(source.clone());
    let directory = app
        .state::<crate::state::DesktopState>()
        .app()
        .unwrap()
        .paths
        .user_gold_band_dir()
        .join("multica-delivery");
    let read = || board(app.handle().clone(), query("history"));
    let empty = json!(read().await.unwrap());
    assert!(empty["groups"][0]["tasks"][0].get("localRun").is_none());
    assert!(!directory.exists());

    let origin = &target.scope.origin;
    let mut other = origin.clone();
    other.account = "other@example.invalid".into();
    seed(&app, &other, &[Seed::new("task-1-1", "accepted", None, 1)]);
    seed(
        &app,
        origin,
        &[
            Seed::new("task-1-0", "accepted", None, 1),
            Seed::new("task-1-2", "accepted", None, 2),
            Seed::new("task-1-3", "accepted", None, 3),
            Seed::new("task-2-0", "accepted", None, 4),
        ],
    );
    let db = database(&app);
    db.execute_batch(
        "UPDATE deliveries SET source=X'FF' WHERE json_extract(CAST(task AS TEXT),'$.remote_task_id')='task-1-2';
         UPDATE deliveries SET source=CAST(json_set(CAST(source AS TEXT),'$.runUuid','foreign') AS BLOB)
         WHERE json_extract(CAST(task AS TEXT),'$.remote_task_id')='task-1-3';",
    )
    .unwrap();
    let page = json!(read().await.unwrap());
    assert_eq!(source.reads.load(SeqCst), 2);
    assert_eq!(
        page["groups"][0]["tasks"][0]["localRun"],
        json!({
            "projectId":"project-1", "taskId":"task-1", "runId":"run-1",
            "taskUuid":"59c66833-4ebf-46b0-8baf-2566a0649b15"
        })
    );
    assert_eq!(page["groups"][0]["tasks"][0]["localDeliveryRevision"], 1);
    for group in page["groups"].as_array().unwrap() {
        for task in group["tasks"].as_array().unwrap() {
            if task["remoteTaskId"] != "task-1-0" {
                assert!(task.get("localRun").is_none(), "{task}");
                assert!(task.get("localDeliveryRevision").is_none(), "{task}");
            }
        }
    }
    // A conversation survives the loss of a reviewable result.
    for change in [
        "UPDATE submissions SET state='sending'",
        "UPDATE submissions SET state='unknown', manually_checked_at=7",
        "UPDATE submissions SET state='none', manually_checked_at=NULL; UPDATE deliveries SET result=NULL",
    ] {
        db.execute_batch(change).unwrap();
        let refreshed = json!(read().await.unwrap());
        let task = &refreshed["groups"][0]["tasks"][0];
        assert_eq!(task["localRun"], page["groups"][0]["tasks"][0]["localRun"]);
        assert!(task.get("localDeliveryRevision").is_none(), "{task}");
    }
    // A locked local database cannot fail the remote page.
    db.execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE;")
        .unwrap();
    let busy = json!(read().await.unwrap());
    db.execute_batch("ROLLBACK;").unwrap();
    assert_eq!(busy["groups"][0]["tasks"][0]["remoteTaskId"], "task-1-0");
    assert!(busy["groups"][0]["tasks"][0].get("localRun").is_none());

    // An incompatible store must not be reset or upgraded by a board read.
    db.pragma_update(None, "user_version", 99).unwrap();
    let old = json!(read().await.unwrap());
    assert!(old["groups"][0]["tasks"][0].get("localRun").is_none());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        99
    );
}

#[tokio::test]
async fn task_board_mixed_rows_keep_only_unambiguous_queued_tasks_actionable() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    app.manage::<Arc<dyn TaskBoardSource>>(Source::new(target));
    let page = json!(board(app.handle().clone(), query("mixed")).await.unwrap());
    let actionable = page["groups"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|task| task["status"] == "queued")
        .map(|task| task["remoteTaskId"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(actionable, [REMOTE]);
    assert_eq!(page["nextCursor"], "groups");
    assert_eq!(page["groups"][0]["nextCursor"], "tasks");
}

#[tokio::test]
async fn task_board_preview_denial_reaches_settings_even_when_caller_drops_the_result() {
    use tauri::Listener;
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    app.manage::<Arc<dyn TaskBoardSource>>(Source::new(target));
    let page = json!(board(handle.clone(), query("")).await.unwrap());
    let mut task = locator(page["registrationId"].as_str().unwrap());
    task.remote_task_id = "denied".into();
    let (sent, events) = std::sync::mpsc::channel();
    app.listen_any(
        crate::remote::REMOTE_SOURCE_SETTINGS_UPDATED_EVENT,
        move |_| {
            sent.send(()).unwrap();
        },
    );
    // The Sheet no longer consumes the result. Only the persistent settings
    // listener and a fresh snapshot can invalidate the rest of the page.
    drop(preview(handle.clone(), task).await);
    let summary = crate::multica::commands::get_remote_execution_summary(
        handle.clone(),
        app.state(),
        app.state(),
        "ws".into(),
    )
    .await
    .unwrap();
    assert!(!summary.sync_complete);
    let settings = json!(
        crate::commands::get_multica_settings(app.state(), app.state(), app.state()).unwrap()
    );
    assert_eq!(
        (
            &settings["inaccessibleWorkspaceIds"],
            events.try_iter().count()
        ),
        (&json!(["ws"]), 1)
    );
    board(handle.clone(), query("")).await.unwrap();
    board(handle.clone(), query("")).await.unwrap();
    let restored = json!(
        crate::commands::get_multica_settings(app.state(), app.state(), app.state()).unwrap()
    );
    assert_eq!(restored["inaccessibleWorkspaceIds"], json!([]));
    assert_eq!(
        events.try_iter().count(),
        1,
        "only the grant changes access"
    );
}

#[tokio::test]
async fn task_board_one_page_per_call_with_independent_group_task_and_option_cursors() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    let source = Source::new(target);
    app.manage::<Arc<dyn TaskBoardSource>>(source.clone());
    let filtered = || {
        serde_json::from_value::<RemoteTaskBoardQuery>(json!({
            "workspaceId":"ws", "bindingGeneration":0, "projectId":"project", "planId":PLAN,
            "filter":"queued", "search":"GB-201", "cursor":null, "issueId":null
        }))
        .unwrap()
    };
    let first = json!(board(handle.clone(), filtered()).await.unwrap());
    assert_eq!(
        source.reads.load(SeqCst),
        1,
        "no per-Issue or content reads"
    );
    assert_eq!(first["groups"][0]["projectId"], "project");
    assert_eq!(first["groups"][0]["autoExecutable"], false);
    assert_eq!(first["groups"].as_array().unwrap().len(), 20);
    assert_eq!(first["groups"][0]["tasks"].as_array().unwrap().len(), 20);
    assert_eq!(first["groups"][0]["planName"], "plan");
    assert_eq!(
        first["groups"][0]["tasks"][0],
        json!({
            "autoExecute":null,"needsAttention":false,"remoteTaskId":REMOTE,"isNodeTask":true,"nodeName":"node","round":2,"agentName":"agent","status":"queued"
        })
    );
    assert_eq!(first["workspaceId"], "ws");
    assert_eq!(first["runtimeId"], "runtime");
    assert_eq!(first["bindingGeneration"], 0);
    let id = first["registrationId"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(id).is_ok());
    let next = |cursor: &str, issue: Option<&str>| RemoteTaskBoardQuery {
        registration_id: Some(id.into()),
        cursor: Some(cursor.into()),
        issue_id: issue.map(str::to_owned),
        ..filtered()
    };
    let more = board(
        handle.clone(),
        next(first["nextCursor"].as_str().unwrap(), None),
    )
    .await
    .unwrap();
    assert_eq!(json!(more)["groups"][0]["issueId"], "issue-20");
    let rest = board(
        handle.clone(),
        next(
            first["groups"][0]["nextCursor"].as_str().unwrap(),
            Some("issue-0"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        json!(rest)["groups"][0]["tasks"][0]["remoteTaskId"],
        "task-0-20"
    );
    assert_eq!(source.reads.load(SeqCst), 3);
    error(board(handle.clone(), next("tasks", None)).await, RETRY);
    error(
        board(handle.clone(), next("groups", Some("issue-0"))).await,
        RETRY,
    );
    for search in ["wrong-group", "multiple-groups", "repeating"] {
        error(
            board(
                handle.clone(),
                RemoteTaskBoardQuery {
                    search: search.into(),
                    ..next("tasks", Some("issue-0"))
                },
            )
            .await,
            RETRY,
        );
    }
    for search in ["oversized-groups", "oversized-tasks"] {
        error(board(handle.clone(), query(search)).await, RETRY);
    }
    let unscheduled = serde_json::from_value(json!({
        "workspaceId":"ws","bindingGeneration":0,"projectId":"project", "planId":null,
        "filter":"all","search":"unscheduled","cursor":null,"issueId":null
    }))
    .unwrap();
    let group = &json!(board(handle.clone(), unscheduled).await.unwrap())["groups"][0];
    assert_eq!(group.get("planName"), Some(&serde_json::Value::Null));
    let all = json!(board(handle.clone(), query("")).await.unwrap());
    assert!(all["groups"][0].get("planName").is_none());
    let projects = json!(options(handle.clone(), options_query(None)).await.unwrap());
    assert_eq!(projects["items"][0]["id"], "project-0");
    assert_eq!(projects["registrationId"], id);
    let plans = json!(
        options(handle.clone(), options_query(Some("project-0")))
            .await
            .unwrap()
    );
    assert_eq!(plans["projectId"], "project-0");
    assert_eq!(plans["items"].as_array().unwrap().len(), 50);
    assert_eq!(plans["items"][0], json!({"id":PLAN,"name":"name"}));
    let more_options = |cursor: &str| RemoteTaskOptionsQuery {
        registration_id: Some(id.into()),
        cursor: Some(cursor.into()),
        ..options_query(Some("project-0"))
    };
    let end = options(
        handle.clone(),
        more_options(plans["nextCursor"].as_str().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(json!(end)["items"], json!([]));
    for (cursor, code) in [
        ("oversized", RETRY),
        ("wrong-project", STALE),
        ("wrong-scope", STALE),
    ] {
        error(options(handle.clone(), more_options(cursor)).await, code);
    }
    let before = source.reads.load(SeqCst);
    let detail = preview(handle.clone(), locator(id)).await.unwrap();
    assert_eq!(
        json!(detail),
        json!({
            "workspaceId":"ws", "bindingGeneration":0, "runtimeId":"runtime", "registrationId":id,
            "remoteTaskId":REMOTE, "goal":"goal", "content":"goal prompt",
            "materials":["ref"], "outputFields":[], "handoff":null, "execution":"gateway"
        })
    );
    assert_eq!(source.reads.load(SeqCst), before + 1);
    assert!(
        app.state::<SharedMulticaState>()
            .lock()
            .unwrap()
            .active_runs
            .is_empty()
    );
}

#[tokio::test]
async fn task_board_preview_can_execute_requires_gateway_registration_and_capability() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    app.manage::<Arc<dyn TaskBoardSource>>(Source::new(target));
    let shared = app.state::<SharedMulticaState>().inner().clone();
    shared.lock().unwrap().set_runtime_id_with_capabilities(
        "ws",
        "runtime",
        vec![RUNTIME_TASK_DELIVERY_V1.to_string()],
    );
    let page = json!(board(handle.clone(), query("")).await.unwrap());
    let id = page["registrationId"].as_str().unwrap().to_owned();
    let detail = json!(preview(handle.clone(), locator(&id)).await.unwrap());
    assert_eq!(detail["execution"], "gateway");
    assert_eq!(page["execution"], "gateway");

    app.manage::<Arc<dyn Gateway>>(Arc::new(InstalledGateway));
    let detail = json!(preview(handle.clone(), locator(&id)).await.unwrap());
    assert_eq!(detail["execution"], "ready");

    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    let page = json!(board(handle.clone(), query("")).await.unwrap());
    let no_capability_id = page["registrationId"].as_str().unwrap().to_owned();
    let detail = json!(
        preview(handle.clone(), locator(&no_capability_id))
            .await
            .unwrap()
    );
    assert_eq!(detail["execution"], "capability");
    assert_eq!(page["execution"], "capability");
    error(preview(handle.clone(), locator(&id)).await, STALE);
}

#[tokio::test]
async fn task_board_project_options_are_unpaginated_and_bounded_at_500() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    app.manage::<Arc<dyn TaskBoardSource>>(Source::new(target));
    let page = json!(options(handle.clone(), options_query(None)).await.unwrap());
    let id = page["registrationId"].as_str().unwrap();
    let paged = |cursor: &str| RemoteTaskOptionsQuery {
        registration_id: Some(id.into()),
        cursor: Some(cursor.into()),
        ..options_query(None)
    };
    let many = json!(
        options(handle.clone(), paged("projects-200"))
            .await
            .unwrap()
    );
    assert_eq!(many["items"].as_array().unwrap().len(), 200);
    assert_eq!(many.get("nextCursor"), Some(&serde_json::Value::Null));
    error(options(handle.clone(), paged("projects-501")).await, RETRY);
}

#[tokio::test]
async fn issue_progress_rechecks_registration_and_never_fetches_a_stale_locator() {
    use crate::multica::task::board::progress::{IssueLocator, get_remote_issue_progress};
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let source = Source::new(target);
    app.manage::<Arc<dyn TaskBoardSource>>(source.clone());
    let handle = app.handle();
    let page = json!(board(handle.clone(), query("")).await.unwrap());
    let issue = uuid::Uuid::new_v4();
    let request = IssueLocator {
        workspace_id: "ws".into(),
        binding_generation: 0,
        runtime_id: "runtime".into(),
        registration_id: page["registrationId"].as_str().unwrap().into(),
        issue_id: issue.to_string(),
    };
    assert_eq!(source.reads.load(SeqCst), 1);
    let detail = json!(
        get_remote_issue_progress(handle.clone(), request.clone())
            .await
            .unwrap()
    );
    assert_eq!(detail["issueId"], issue.to_string());
    assert_eq!(detail["nodes"], json!([]));
    let shared = app.state::<SharedMulticaState>().inner().clone();
    *source.during_read.lock().unwrap() = Some(Box::new(move || {
        shared.lock().unwrap().set_runtime_id("ws", "runtime");
    }));
    error(
        get_remote_issue_progress(handle.clone(), request.clone()).await,
        STALE,
    );
    error(
        get_remote_issue_progress(handle.clone(), request).await,
        STALE,
    );
    assert_eq!(source.reads.load(SeqCst), 3);
}

#[tokio::test]
async fn task_board_waits_for_contended_registration_snapshot() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let source = Source::new(target);
    app.manage::<Arc<dyn TaskBoardSource>>(source.clone());
    let mut request = std::pin::pin!(board(app.handle().clone(), query("")));
    // Hold the same binding as the parallel execution summary for exactly one poll.
    let first = {
        let sync = app.state::<WorkspaceSync>();
        let _guard = sync.binding().unwrap();
        request
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    };
    assert!(
        first.is_pending(),
        "unexpected board response: {:?}",
        first.map(|r| r.err().map(|e| e.code))
    );
    let page = json!(request.await.unwrap());
    assert_eq!(page["runtimeId"], "runtime");
    assert_eq!(source.reads.load(SeqCst), 1);
}

#[tokio::test]
async fn task_board_rejects_wrong_scope_and_same_runtime_reregistration_across_calls() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    error(board(handle.clone(), query("")).await, UNAVAILABLE);
    let source = Source::new(target);
    app.manage::<Arc<dyn TaskBoardSource>>(source.clone());
    source.ready.store(false, SeqCst);
    error(
        options(handle.clone(), options_query(None)).await,
        UNAVAILABLE,
    );
    source.ready.store(true, SeqCst);
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                workspace_id: "other".into(),
                ..query("")
            },
        )
        .await,
        DENIED,
    );
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                binding_generation: 1,
                ..query("")
            },
        )
        .await,
        DENIED,
    );
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                plan_id: Some(None),
                ..query("")
            },
        )
        .await,
        STALE,
    );
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                project_id: Some("p".into()),
                plan_id: Some(Some("1.25".into())),
                ..query("")
            },
        )
        .await,
        STALE,
    );
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                cursor: Some("groups".into()),
                ..query("")
            },
        )
        .await,
        STALE,
    );
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                issue_id: Some("i".into()),
                ..query("")
            },
        )
        .await,
        STALE,
    );
    error(
        options(
            handle.clone(),
            RemoteTaskOptionsQuery {
                cursor: Some("end".into()),
                ..options_query(None)
            },
        )
        .await,
        STALE,
    );
    assert_eq!(source.reads.load(SeqCst), 0);
    for search in [
        "wrong-workspace",
        "wrong-origin",
        "wrong-generation",
        "wrong-runtime",
        "wrong-registration",
    ] {
        error(board(handle.clone(), query(search)).await, STALE);
    }
    let page = json!(board(handle.clone(), query("")).await.unwrap());
    let id = page["registrationId"].as_str().unwrap();
    error(
        preview(
            handle.clone(),
            RemoteQueueLocator {
                remote_task_id: "other".into(),
                ..locator(id)
            },
        )
        .await,
        STALE,
    );
    let reads = source.reads.load(SeqCst);
    error(
        preview(
            handle.clone(),
            RemoteQueueLocator {
                runtime_id: "other".into(),
                ..locator(id)
            },
        )
        .await,
        STALE,
    );
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    error(preview(handle.clone(), locator(id)).await, STALE);
    error(
        board(
            handle.clone(),
            RemoteTaskBoardQuery {
                registration_id: Some(id.into()),
                cursor: Some("tasks".into()),
                issue_id: Some("i".into()),
                ..query("")
            },
        )
        .await,
        STALE,
    );
    error(
        options(
            handle.clone(),
            RemoteTaskOptionsQuery {
                registration_id: Some(id.into()),
                cursor: Some("end".into()),
                ..options_query(None)
            },
        )
        .await,
        STALE,
    );
    assert_eq!(
        source.reads.load(SeqCst),
        reads,
        "old registration never reaches the source"
    );
    let replacement = json!(board(handle.clone(), query("")).await.unwrap());
    let new_id = replacement["registrationId"].as_str().unwrap();
    assert_ne!(id, new_id);
    let state = shared.clone();
    *source.during_read.lock().unwrap() = Some(Box::new(move || {
        state.try_lock().unwrap().set_runtime_id("ws", "runtime")
    }));
    error(preview(handle.clone(), locator(new_id)).await, STALE);
    *source.during_read.lock().unwrap() = Some(Box::new(move || {
        shared
            .try_lock()
            .unwrap()
            .board_access
            .revoke_workspace(0, "ws")
    }));
    error(options(handle.clone(), options_query(None)).await, DENIED);
    let reads = source.reads.load(SeqCst);
    error(board(handle.clone(), query("")).await, DENIED);
    assert_eq!(source.reads.load(SeqCst), reads);
}

#[tokio::test]
async fn task_board_authorization_is_shared_and_stale_token_failures_are_discarded() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle();
    let source = Source::new(target);
    app.manage::<Arc<dyn TaskBoardSource>>(source.clone());
    let summary = || {
        crate::multica::commands::get_remote_execution_summary(
            handle.clone(),
            app.state(),
            app.state(),
            "ws".into(),
        )
    };
    let page = json!(board(handle.clone(), query("")).await.unwrap());
    let id = page["registrationId"].as_str().unwrap();
    error(board(handle.clone(), query("transient")).await, RETRY);
    assert!(summary().await.unwrap().sync_complete);
    error(board(handle.clone(), query("denied")).await, DENIED);
    let reads = source.reads.load(SeqCst);
    error(preview(handle.clone(), locator(id)).await, DENIED);
    error(options(handle.clone(), options_query(None)).await, DENIED);
    assert_eq!(source.reads.load(SeqCst), reads);
    error(board(handle.clone(), query("transient")).await, RETRY);
    assert!(!summary().await.unwrap().sync_complete);
    board(handle.clone(), query("")).await.unwrap();
    assert!(summary().await.unwrap().sync_complete);
    let shared = app.state::<SharedMulticaState>();
    error(board(handle.clone(), query("expired")).await, EXPIRED);
    assert!(shared.lock().unwrap().auth_invalidated);
    let history = crate::multica::commands::get_remote_execution_history(
        handle.clone(),
        app.state(),
        app.state(),
        "ws".into(),
    )
    .await;
    let codes = [summary().await, history].map(|read| read.err().map(|error| error.code));
    assert_eq!(codes, [Some(EXPIRED.to_owned()), Some(EXPIRED.to_owned())]);
    shared.lock().unwrap().reset_auth_state();
    let worker = handle.clone();
    *source.during_read.lock().unwrap() = Some(Box::new(move || {
        *worker.state::<WorkspaceSync>().binding().unwrap() += 1;
    }));
    error(board(handle.clone(), query("expired")).await, DENIED);
    assert!(!shared.lock().unwrap().auth_invalidated);
}
