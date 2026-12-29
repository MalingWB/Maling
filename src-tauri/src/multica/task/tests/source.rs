use super::REMOTE;
use crate::multica::{
    MulticaError,
    client::{
        DaemonProject, DaemonReleasePlan, DaemonReleasePlans, DaemonTask, DaemonTaskBoardIssue,
        DaemonTaskBoardResponse, DaemonTaskBoardRow,
    },
    task::{
        board::{ReadBinding, RemoteBoardFilter, RemoteTaskBoardQuery, RemoteTaskOptionsQuery},
        source::{
            OptionsRequest, board_wire_query, collect_unscheduled_groups, filter_unscheduled_page,
            map_board_page, map_preview, map_project_options, map_release_plan_options,
            map_unscheduled_issue_page, options_request,
        },
    },
};
use gold_band::config::RemoteTranscriptOrigin;
use gold_band::multica_delivery::local::PendingScope;
use serde_json::json;

const PLAN: &str = "-90071992547409931234";

fn binding() -> ReadBinding {
    ReadBinding {
        scope: PendingScope {
            origin: RemoteTranscriptOrigin {
                server: "http://127.0.0.1:1".into(),
                account: "test@example.invalid".into(),
            },
            workspace_id: "ws".into(),
            runtime_id: "runtime".into(),
        },
        generation: 7,
        registration_id: "registration".into(),
        auto_negotiated: false,
    }
}

fn board_query(filter: RemoteBoardFilter) -> RemoteTaskBoardQuery {
    RemoteTaskBoardQuery {
        workspace_id: "ws".into(),
        binding_generation: 7,
        registration_id: None,
        filter,
        project_id: None,
        plan_id: None,
        search: String::new(),
        cursor: None,
        issue_id: None,
    }
}

#[test]
fn ordinary_board_titles_are_display_only_and_wire_cannot_supply_a_local_run() {
    let wire = serde_json::from_value(json!({"issues":[{
        "issue_id":"issue", "title":"Requirement", "tasks":[
            {"task_id":"ordinary", "status":"queued", "thread_name":"Topic", "title":"Other",
             "localRun":{"projectId":"forged"}, "local_run":{"projectId":"forged"}},
            {"task_id":"finished", "status":"completed", "thread_name":"  ", "title":"Work"},
            {"task_id":"untitled", "status":"completed"}
        ]
    }]}))
    .unwrap();
    let page = map_board_page(&binding(), &board_query(RemoteBoardFilter::All), wire).unwrap();
    let tasks = json!(page.groups[0].tasks);
    assert_eq!(tasks[0]["taskTitle"], "Topic");
    assert_eq!(tasks[1]["taskTitle"], "Work");
    assert!(tasks[2].get("taskTitle").is_none());
    for task in tasks.as_array().unwrap() {
        assert!(task.get("localRun").is_none());
        assert!(task.get("isNodeTask").is_none());
        assert_eq!(task["nodeName"], "");
    }
}

fn options_query() -> RemoteTaskOptionsQuery {
    RemoteTaskOptionsQuery {
        workspace_id: "ws".into(),
        binding_generation: 7,
        registration_id: None,
        project_id: None,
        cursor: None,
    }
}

fn issue(issue_id: &str) -> DaemonTaskBoardIssue {
    DaemonTaskBoardIssue {
        issue_id: issue_id.into(),
        ..Default::default()
    }
}

#[test]
fn board_query_maps_filters_and_limits() {
    for (filter, expected) in [
        (RemoteBoardFilter::All, None),
        (RemoteBoardFilter::Queued, Some("queued,active")),
        (RemoteBoardFilter::Running, Some("active")),
        (RemoteBoardFilter::Finished, Some("done")),
    ] {
        let wire = board_wire_query(&board_query(filter))
            .expect("valid board query")
            .0;
        assert_eq!(wire.status_group.as_deref(), expected);
        assert_eq!(wire.limit, Some(20));
        assert!(wire.project_id.is_none());
        assert!(wire.release_plan_id.is_none());
        assert!(wire.q.is_none());
        assert!(wire.cursor.is_none());
        assert!(wire.task_cursor.is_none());
    }
}

#[test]
fn board_query_forwards_filters_and_selects_cursor_layers() {
    let mut query = board_query(RemoteBoardFilter::Running);
    query.project_id = Some("11111111-1111-1111-1111-111111111111".into());
    query.plan_id = Some(Some(PLAN.into()));
    query.search = " GB-201 ".into();

    let group_page = board_wire_query(&query).expect("valid group query").0;
    assert_eq!(group_page.status_group.as_deref(), Some("active"));
    assert_eq!(
        group_page.project_id.as_deref(),
        Some("11111111-1111-1111-1111-111111111111")
    );
    assert_eq!(group_page.release_plan_id.as_deref(), Some(PLAN));
    assert_eq!(group_page.q.as_deref(), Some("201"));
    assert_eq!(group_page.limit, Some(20));
    assert_eq!(group_page.cursor, None);
    assert_eq!(group_page.task_cursor, None);

    query.cursor = Some("group-cursor".into());
    let group_next = board_wire_query(&query)
        .expect("valid group cursor query")
        .0;
    assert_eq!(group_next.cursor.as_deref(), Some("group-cursor"));
    assert_eq!(group_next.task_cursor, None);

    query.issue_id = Some("issue-1".into());
    let issue_page = board_wire_query(&query).expect("valid issue task query").0;
    assert_eq!(issue_page.cursor, None);
    assert_eq!(issue_page.task_cursor.as_deref(), Some("group-cursor"));
    assert_eq!(issue_page.status_group.as_deref(), Some("active"));
    assert_eq!(
        issue_page.project_id.as_deref(),
        Some("11111111-1111-1111-1111-111111111111")
    );
    assert_eq!(issue_page.release_plan_id.as_deref(), Some(PLAN));
    assert_eq!(issue_page.q.as_deref(), Some("201"));
    assert_eq!(issue_page.limit, Some(20));

    let mut missing_cursor = board_query(RemoteBoardFilter::All);
    missing_cursor.issue_id = Some("issue-1".into());
    let Err(error) = board_wire_query(&missing_cursor) else {
        panic!("issue task page without cursor must be rejected");
    };
    assert!(matches!(error, MulticaError::NetworkFailed(_)));
}

#[test]
fn board_query_drops_empty_search_and_project() {
    let mut query = board_query(RemoteBoardFilter::All);
    query.project_id = Some("  ".into());
    query.search = " \t ".into();
    let wire = board_wire_query(&query).expect("valid query").0;
    assert!(wire.project_id.is_none());
    assert!(wire.q.is_none());
}

#[test]
fn board_query_searches_the_number_of_a_displayed_issue_key() {
    // The board shows keys such as GB-201. The server reads `q` as an issue
    // number only when it is purely numeric, and as a title substring otherwise.
    for (input, expected) in [
        (" GB-201 ", "201"),
        ("36085", "36085"),
        ("码灵改造测试", "码灵改造测试"),
        ("GB-201 支持退款", "GB-201 支持退款"),
        ("A-1-B", "A-1-B"),
    ] {
        let mut query = board_query(RemoteBoardFilter::All);
        query.search = input.into();
        let wire = board_wire_query(&query).expect("valid query").0;
        assert_eq!(wire.q.as_deref(), Some(expected), "{input:?}");
    }
}

#[test]
fn board_page_reports_a_custom_status_by_category_and_display_name() {
    // A workspace status is custom when its id is not one of the categories.
    let response = DaemonTaskBoardResponse {
        runtime_id: Some("runtime".into()),
        issues: vec![
            DaemonTaskBoardIssue {
                issue_id: "custom".into(),
                status: Some("in_development".into()),
                status_category: Some("in_progress".into()),
                status_name: Some("开发中".into()),
                ..Default::default()
            },
            DaemonTaskBoardIssue {
                issue_id: "builtin".into(),
                status: Some("in_progress".into()),
                status_category: Some("in_progress".into()),
                status_name: Some("In Progress".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let page = map_board_page(&binding(), &board_query(RemoteBoardFilter::All), response)
        .expect("mapped page");
    let custom = &page.groups[0];
    assert_eq!(custom.issue_status, "in_progress");
    assert_eq!(custom.issue_status_name.as_deref(), Some("开发中"));
    let builtin = &page.groups[1];
    assert_eq!(builtin.issue_status, "in_progress");
    assert_eq!(
        builtin.issue_status_name, None,
        "a builtin status is translated locally"
    );
}

#[test]
fn board_query_filters_unscheduled_locally_and_keeps_plan_filter_wire() {
    let mut query = board_query(RemoteBoardFilter::All);
    query.plan_id = Some(None);
    let (wire, unscheduled) = board_wire_query(&query).expect("unscheduled query is valid");
    assert!(unscheduled);
    assert_eq!(wire.release_plan_id, None);

    let mut scheduled = board_query(RemoteBoardFilter::All);
    scheduled.plan_id = Some(Some("42".into()));
    let (wire, unscheduled) = board_wire_query(&scheduled).expect("plan filter is valid");
    assert!(!unscheduled);
    assert_eq!(wire.release_plan_id.as_deref(), Some("42"));
}

#[test]
fn unscheduled_filter_keeps_null_plan_groups_and_continuation() {
    let mut scheduled = issue("scheduled");
    scheduled.release_plan_id = Some("42".into());
    let mut blank = issue("blank");
    blank.release_plan_id = Some(" ".into());
    let response = DaemonTaskBoardResponse {
        runtime_id: Some("runtime".into()),
        issues: vec![scheduled, issue("unscheduled"), blank],
        next_cursor: Some("next".into()),
        ..Default::default()
    };
    let (groups, next) = filter_unscheduled_page(response);
    assert_eq!(
        groups
            .iter()
            .map(|g| g.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["unscheduled", "blank"]
    );
    assert!(groups.iter().all(|g| g.plan_name == Some(None)));
    assert_eq!(next.as_deref(), Some("next"));

    let mut planned = issue("only-scheduled");
    planned.release_plan_id = Some("9".into());
    let (groups, next) = filter_unscheduled_page(DaemonTaskBoardResponse {
        runtime_id: Some("runtime".into()),
        issues: vec![planned],
        next_cursor: Some("more".into()),
        ..Default::default()
    });
    assert!(groups.is_empty());
    assert_eq!(next.as_deref(), Some("more"));
}

#[test]
fn unscheduled_group_loop_follows_empty_pages_and_rejects_stalled_cursors() {
    let binding = binding();
    let (wire, unscheduled) = board_wire_query(&{
        let mut query = board_query(RemoteBoardFilter::All);
        query.plan_id = Some(None);
        query.cursor = Some("start".into());
        query
    })
    .expect("valid unscheduled query");
    assert!(unscheduled);
    let planned = || {
        let mut issue = issue("planned");
        issue.release_plan_id = Some(PLAN.into());
        issue
    };
    let mut cursors = Vec::new();
    let page = collect_unscheduled_groups(&binding, &wire, |page_wire| {
        cursors.push(page_wire.cursor.clone());
        match cursors.len() {
            1 => Ok(DaemonTaskBoardResponse {
                runtime_id: Some("runtime".into()),
                issues: vec![planned()],
                next_cursor: Some("page-2".into()),
                ..Default::default()
            }),
            _ => Ok(DaemonTaskBoardResponse {
                runtime_id: Some("runtime".into()),
                issues: vec![issue("unscheduled")],
                next_cursor: Some("page-3".into()),
                ..Default::default()
            }),
        }
    })
    .expect("second page matches");
    assert_eq!(cursors, vec![Some("start".into()), Some("page-2".into())]);
    assert_eq!(
        page.groups
            .iter()
            .map(|g| g.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["unscheduled"]
    );
    assert_eq!(page.next_cursor.as_deref(), Some("page-3"));

    // Cursor exhaustion returns an empty page without another request.
    let mut calls = 0;
    let page = collect_unscheduled_groups(&binding, &wire, |_| {
        calls += 1;
        Ok(DaemonTaskBoardResponse {
            runtime_id: Some("runtime".into()),
            issues: vec![planned()],
            next_cursor: None,
            ..Default::default()
        })
    })
    .expect("exhausted pages are valid");
    assert_eq!(calls, 1);
    assert!(page.groups.is_empty() && page.next_cursor.is_none());

    // A repeated cursor fails instead of looping forever.
    let mut calls = 0;
    let Err(error) = collect_unscheduled_groups(&binding, &wire, |_| {
        calls += 1;
        Ok(DaemonTaskBoardResponse {
            runtime_id: Some("runtime".into()),
            issues: vec![planned()],
            next_cursor: Some("same".into()),
            ..Default::default()
        })
    }) else {
        panic!("stalled cursor must fail");
    };
    assert!(matches!(error, MulticaError::NetworkFailed(_)));
    assert_eq!(calls, 2);
}

#[test]
fn unscheduled_issue_deep_page_rejects_a_group_that_became_scheduled() {
    let binding = binding();
    let mut query = board_query(RemoteBoardFilter::All);
    query.plan_id = Some(None);
    query.issue_id = Some("issue-1".into());
    query.cursor = Some("task-cursor".into());
    let mut planned = issue("issue-1");
    planned.release_plan_id = Some(PLAN.into());
    let Err(error) = map_unscheduled_issue_page(
        &binding,
        &query,
        DaemonTaskBoardResponse {
            runtime_id: Some("runtime".into()),
            issues: vec![planned],
            ..Default::default()
        },
    ) else {
        panic!("scheduled group must be rejected under unscheduled deep page");
    };
    assert!(matches!(error, MulticaError::NetworkFailed(_)));
    let page = map_unscheduled_issue_page(
        &binding,
        &query,
        DaemonTaskBoardResponse {
            runtime_id: Some("runtime".into()),
            issues: vec![issue("issue-1")],
            ..Default::default()
        },
    )
    .expect("unscheduled group is valid");
    assert_eq!(page.groups.len(), 1);
    assert_eq!(page.groups[0].plan_name, Some(None));
}

#[test]
fn board_page_maps_groups_plan_states_tasks_and_cursors() {
    let binding = binding();
    let query = board_query(RemoteBoardFilter::All);
    let response = DaemonTaskBoardResponse {
        runtime_id: Some("runtime".into()),
        issues: vec![
            DaemonTaskBoardIssue {
                issue_id: "issue-1".into(),
                issue_key: Some("GB-1".into()),
                title: None,
                status: None,
                status_category: Some("review".into()),
                project_id: Some("p".into()),
                project_name: Some("   ".into()),
                release_plan_id: None,
                release_plan_name: Some("ignored".into()),
                tasks: vec![
                    DaemonTaskBoardRow {
                        task_id: "task-1".into(),
                        status: "queued".into(),
                        auto_execute: Some(true),
                        flow_node_run_id: Some("fnr".into()),
                        node_name: Some("  ".into()),
                        node_key: Some("dev".into()),
                        agent_name: Some(" ".into()),
                        agent_id: Some("agent-1".into()),
                        round: None,
                        ..Default::default()
                    },
                    DaemonTaskBoardRow {
                        task_id: "plain-task".into(),
                        status: "queued".into(),
                        auto_execute: Some(true),
                        ..Default::default()
                    },
                ],
                next_tasks_cursor: Some("   ".into()),
                ..Default::default()
            },
            DaemonTaskBoardIssue {
                issue_id: "issue-2".into(),
                issue_key: Some(" ".into()),
                title: Some("  ".into()),
                status: Some("todo".into()),
                status_category: Some("backlog".into()),
                project_name: Some("Project".into()),
                release_plan_id: Some("42".into()),
                release_plan_name: Some("  ".into()),
                tasks: vec![DaemonTaskBoardRow {
                    task_id: "task-2".into(),
                    status: "running".into(),
                    auto_execute: Some(true),
                    flow_node_run_id: Some("fnr-2".into()),
                    node_name: Some("Node".into()),
                    node_key: Some("key".into()),
                    agent_name: Some("Agent".into()),
                    agent_id: Some("agent-2".into()),
                    round: Some(2),
                    ..Default::default()
                }],
                next_tasks_cursor: Some("tasks-2".into()),
                ..Default::default()
            },
            DaemonTaskBoardIssue {
                issue_id: "issue-3".into(),
                issue_key: Some("GB-3".into()),
                title: Some("Title 3".into()),
                release_plan_id: Some(PLAN.into()),
                release_plan_name: Some("Plan 3".into()),
                ..Default::default()
            },
        ],
        next_cursor: Some("groups-2".into()),
        ..Default::default()
    };
    let page = map_board_page(&binding, &query, response).expect("mapped board page");
    assert_eq!(page.next_cursor.as_deref(), Some("groups-2"));
    assert_eq!(page.groups.len(), 3);

    let first = &page.groups[0];
    assert_eq!(first.issue_id, "issue-1");
    assert_eq!(first.issue_key.as_deref(), Some("GB-1"));
    assert_eq!(first.issue_title, "GB-1");
    assert_eq!(first.issue_status, "review");
    assert_eq!(first.project_id.as_deref(), Some("p"));
    assert_eq!(first.tasks[0].auto_execute, Some(true));
    assert_eq!(first.project_name, None);
    assert_eq!(first.plan_name, Some(None));
    assert_eq!(first.next_cursor, None);
    assert_eq!(first.tasks.len(), 2);
    assert_eq!(first.tasks[1].auto_execute, None);
    assert_eq!(first.tasks[0].remote_task_id, "task-1");
    assert_eq!(first.tasks[0].node_name, "dev");
    assert_eq!(first.tasks[0].round, 0);
    assert_eq!(first.tasks[0].agent_name, "agent-1");
    assert_eq!(first.tasks[0].status, "queued");

    let second = &page.groups[1];
    assert_eq!(second.issue_id, "issue-2");
    assert_eq!(second.issue_key, None);
    assert_eq!(second.issue_title, "issue-2");
    // The category decides what the board shows, not the workspace status id.
    assert_eq!(second.issue_status, "backlog");
    assert_eq!(second.project_name.as_deref(), Some("Project"));
    assert_eq!(second.plan_name, None);
    assert_eq!(second.next_cursor.as_deref(), Some("tasks-2"));
    assert_eq!(second.tasks[0].auto_execute, None);
    assert_eq!(second.tasks[0].node_name, "Node");
    assert_eq!(second.tasks[0].round, 2);
    assert_eq!(second.tasks[0].agent_name, "Agent");
    assert_eq!(second.tasks[0].status, "running");

    let third = &page.groups[2];
    assert_eq!(third.issue_title, "Title 3");
    assert_eq!(third.issue_status, "");
    assert_eq!(third.plan_name, Some(Some("Plan 3".into())));
    assert!(third.tasks.is_empty());
}

#[test]
fn board_page_issue_mode_returns_single_group_without_page_cursor() {
    let binding = binding();
    let mut query = board_query(RemoteBoardFilter::Running);
    query.issue_id = Some("issue-1".into());
    query.cursor = Some("task-cursor".into());
    let page = map_board_page(
        &binding,
        &query,
        DaemonTaskBoardResponse {
            runtime_id: Some("runtime".into()),
            issues: vec![DaemonTaskBoardIssue {
                issue_id: "issue-1".into(),
                tasks: vec![DaemonTaskBoardRow {
                    task_id: REMOTE.into(),
                    status: "running".into(),
                    ..Default::default()
                }],
                next_tasks_cursor: Some("next-task-cursor".into()),
                ..Default::default()
            }],
            next_cursor: Some("groups-must-not-leak".into()),
            ..Default::default()
        },
    )
    .expect("mapped issue task page");
    assert_eq!(page.groups.len(), 1);
    assert_eq!(page.groups[0].issue_id, "issue-1");
    assert_eq!(
        page.groups[0].next_cursor.as_deref(),
        Some("next-task-cursor")
    );
    assert_eq!(page.groups[0].tasks[0].remote_task_id, REMOTE);
    // Optional B1 node fields can be absent. Only a preview can then rule out execution.
    let task = serde_json::to_value(&page.groups[0].tasks[0]).unwrap();
    assert!(task.get("isNodeTask").is_none());
    assert_eq!(page.next_cursor, None);
}

#[test]
fn board_page_rejects_runtime_and_issue_mismatches() {
    let binding = binding();
    let query = board_query(RemoteBoardFilter::All);
    let Err(error) = map_board_page(
        &binding,
        &query,
        DaemonTaskBoardResponse {
            runtime_id: Some("other-runtime".into()),
            issues: vec![issue("issue-1")],
            ..Default::default()
        },
    ) else {
        panic!("runtime mismatch must be rejected");
    };
    assert!(matches!(error, MulticaError::NetworkFailed(_)));

    // Missing runtime_id is tolerated: only an explicit mismatch fails.
    map_board_page(
        &binding,
        &query,
        DaemonTaskBoardResponse {
            runtime_id: None,
            issues: vec![issue("issue-1")],
            ..Default::default()
        },
    )
    .expect("missing runtime id does not contradict the registration");

    let mut issue_query = board_query(RemoteBoardFilter::All);
    issue_query.issue_id = Some("issue-1".into());
    issue_query.cursor = Some("task-cursor".into());
    for issues in [
        vec![],
        vec![issue("issue-2")],
        vec![issue("issue-1"), issue("issue-2")],
    ] {
        let Err(error) = map_board_page(
            &binding,
            &issue_query,
            DaemonTaskBoardResponse {
                runtime_id: Some("runtime".into()),
                issues,
                ..Default::default()
            },
        ) else {
            panic!("issue mismatch must be rejected");
        };
        assert!(matches!(error, MulticaError::NetworkFailed(_)));
    }
}

fn preview_task() -> DaemonTask {
    DaemonTask {
        id: Some(REMOTE.into()),
        runtime_id: Some("runtime".into()),
        workspace_id: Some("ws".into()),
        issue_title: Some("Issue title".into()),
        issue_description: Some("  body\nline 2  ".into()),
        thread_name: Some("Thread".into()),
        status: Some("queued".into()),
        handoff_note: Some("clean note".into()),
        flow: Some(serde_json::from_value(json!({
            "run":{"id":"r"},"node":{"id":"dev"},"round":1,
            "output_schema":[{"key":"report","name":"Report","type":"file","required":true,"options":[]}]
        })).unwrap()),
        issue_attachments: vec![
            json!({"filename": "a.txt", "name": "ignored.txt"}),
            json!({"filename": "  ", "name": "b.txt"}),
            json!("c.txt"),
            json!({"name": ""}),
            json!(7),
            json!(null),
            json!({"filename": "d.txt"}),
        ],
        ..Default::default()
    }
}

#[test]
fn preview_maps_authoritative_fields_materials_and_handoff() {
    let preview = map_preview(&binding(), REMOTE, preview_task()).expect("mapped queued preview");
    assert_eq!(preview.goal, "Thread");
    assert_eq!(preview.content, "  body\nline 2  ");
    assert_eq!(
        preview.materials,
        vec![
            "a.txt".to_owned(),
            "b.txt".to_owned(),
            "c.txt".to_owned(),
            "d.txt".to_owned(),
        ]
    );
    assert!(preview.is_node_task);
    assert_eq!(
        json!(preview.output_fields),
        json!([{"key":"report","name":"Report","kind":"file","required":true}])
    );
    assert_eq!(preview.handoff.as_deref(), Some("clean note"));
}

#[test]
fn only_a_complete_opted_in_preview_provides_an_auto_target() {
    for flag in [Some(true), Some(false), None] {
        let mut task = preview_task();
        task.auto_execute = flag;
        task.project_id = Some("p".into());
        task.issue_id = Some("i".into());
        task.flow_node_run_id = Some("fnr".into());
        let preview = map_preview(&binding(), REMOTE, task).unwrap();
        assert_eq!(preview.auto_target.is_some(), flag == Some(true));
        assert!(json!(preview).get("autoTarget").is_none());
    }
    let mut task = preview_task();
    task.auto_execute = Some(true);
    assert!(
        map_preview(&binding(), REMOTE, task)
            .unwrap()
            .auto_target
            .is_none()
    );
}

#[test]
fn preview_empty_fields_and_fallbacks_are_valid() {
    let fallback = map_preview(
        &binding(),
        REMOTE,
        DaemonTask {
            id: Some(REMOTE.into()),
            runtime_id: Some("runtime".into()),
            workspace_id: Some("ws".into()),
            issue_title: Some("Issue title".into()),
            issue_description: Some(String::new()),
            thread_name: Some("  ".into()),
            status: Some("queued".into()),
            handoff_note: Some("raw note".into()),
            ..Default::default()
        },
    )
    .expect("mapped preview with fallbacks");
    assert_eq!(fallback.goal, "Issue title");
    assert_eq!(fallback.content, "");
    assert!(fallback.materials.is_empty());
    assert_eq!(fallback.handoff.as_deref(), Some("raw note"));

    let empty = map_preview(
        &binding(),
        REMOTE,
        DaemonTask {
            id: Some(REMOTE.into()),
            runtime_id: Some("runtime".into()),
            workspace_id: Some("ws".into()),
            status: Some("queued".into()),
            ..Default::default()
        },
    )
    .expect("empty preview fields are valid");
    assert_eq!(empty.goal, "");
    assert_eq!(empty.content, "");
    assert!(empty.materials.is_empty());
    assert!(!empty.is_node_task);
    assert!(empty.output_fields.is_empty());
    assert_eq!(empty.handoff, None);
}

#[test]
fn preview_caps_materials_at_fifty() {
    let attachments = (0..60)
        .map(|index| json!({"filename": format!("file-{index}")}))
        .collect();
    let preview = map_preview(
        &binding(),
        REMOTE,
        DaemonTask {
            id: Some(REMOTE.into()),
            runtime_id: Some("runtime".into()),
            workspace_id: Some("ws".into()),
            status: Some("queued".into()),
            issue_attachments: attachments,
            ..Default::default()
        },
    )
    .expect("mapped preview");
    assert_eq!(preview.materials.len(), 50);
    assert_eq!(
        preview.materials.first().map(String::as_str),
        Some("file-0")
    );
    assert_eq!(
        preview.materials.last().map(String::as_str),
        Some("file-49")
    );
}

#[test]
fn preview_rejects_non_queued_or_missing_status_as_not_found() {
    for status in [
        Some("dispatched"),
        Some("running"),
        Some("completed"),
        Some("failed"),
        Some("cancelled"),
        None,
    ] {
        let mut task = preview_task();
        task.status = status.map(str::to_owned);
        let Err(error) = map_preview(&binding(), REMOTE, task) else {
            panic!("status {status:?} must not expose preview authority");
        };
        assert!(matches!(error, MulticaError::TaskNotFound));
    }
}

#[test]
fn preview_rejects_identity_mismatch() {
    for task in [
        DaemonTask {
            id: Some("other".into()),
            ..preview_task()
        },
        DaemonTask {
            id: None,
            ..preview_task()
        },
        DaemonTask {
            runtime_id: Some("other".into()),
            ..preview_task()
        },
        DaemonTask {
            runtime_id: None,
            ..preview_task()
        },
        DaemonTask {
            workspace_id: Some("other".into()),
            ..preview_task()
        },
        DaemonTask {
            workspace_id: None,
            ..preview_task()
        },
    ] {
        let Err(error) = map_preview(&binding(), REMOTE, task) else {
            panic!("identity mismatch must be rejected");
        };
        assert!(matches!(error, MulticaError::NetworkFailed(_)));
    }
}

#[test]
fn project_options_fall_back_title_name_id() {
    let page = map_project_options(vec![
        DaemonProject {
            id: "p1".into(),
            title: Some("Title 1".into()),
            name: Some("Name 1".into()),
        },
        DaemonProject {
            id: "p2".into(),
            title: Some("  ".into()),
            name: Some("Name 2".into()),
        },
        DaemonProject {
            id: "p3".into(),
            title: None,
            name: Some(" ".into()),
        },
    ]);
    assert_eq!(page.project_id, None);
    assert_eq!(page.next_cursor, None);
    let items: Vec<(String, String)> = page
        .items
        .into_iter()
        .map(|item| (item.id, item.name))
        .collect();
    assert_eq!(
        items,
        vec![
            ("p1".to_owned(), "Title 1".to_owned()),
            ("p2".to_owned(), "Name 2".to_owned()),
            ("p3".to_owned(), "p3".to_owned()),
        ]
    );
}

#[test]
fn release_plan_options_preserve_ids_fallback_names_and_filter_cursor() {
    let page = map_release_plan_options(
        "42",
        DaemonReleasePlans {
            items: vec![
                DaemonReleasePlan {
                    id: PLAN.into(),
                    name: Some("Plan".into()),
                    title: Some("Title".into()),
                },
                DaemonReleasePlan {
                    id: "0".into(),
                    name: Some(" ".into()),
                    title: Some("Title 2".into()),
                },
                DaemonReleasePlan {
                    id: "-1".into(),
                    name: None,
                    title: Some(" ".into()),
                },
            ],
            next_cursor: Some("  ".into()),
        },
    );
    assert_eq!(page.project_id.as_deref(), Some("42"));
    assert_eq!(page.next_cursor, None);
    let items: Vec<(String, String)> = page
        .items
        .into_iter()
        .map(|item| (item.id, item.name))
        .collect();
    assert_eq!(
        items,
        vec![
            (PLAN.to_owned(), "Plan".to_owned()),
            ("0".to_owned(), "Title 2".to_owned()),
            ("-1".to_owned(), "-1".to_owned()),
        ]
    );

    let next = map_release_plan_options(
        "42",
        DaemonReleasePlans {
            items: vec![],
            next_cursor: Some("next-cursor".into()),
        },
    );
    assert_eq!(next.next_cursor.as_deref(), Some("next-cursor"));
}

#[test]
fn options_request_lists_projects_and_paginates_plans() {
    let binding = binding();
    let mut query = options_query();
    match options_request(&binding, &query) {
        Ok(OptionsRequest::Projects) => {}
        other => panic!("expected unpaginated project request: {other:?}"),
    }

    query.cursor = Some("cursor".into());
    let Err(error) = options_request(&binding, &query) else {
        panic!("project options must not accept a cursor");
    };
    assert!(matches!(error, MulticaError::NetworkFailed(_)));

    let mut plan_query = options_query();
    plan_query.project_id = Some("42".into());
    plan_query.cursor = Some("plan-cursor".into());
    match options_request(&binding, &plan_query) {
        Ok(OptionsRequest::ReleasePlans {
            workspace_id,
            project_id,
            limit,
            cursor,
        }) => {
            assert_eq!(workspace_id, "ws");
            assert_eq!(project_id, "42");
            assert_eq!(limit, 50);
            assert_eq!(cursor, Some("plan-cursor"));
        }
        other => panic!("expected paginated release-plan request: {other:?}"),
    }

    plan_query.cursor = None;
    match options_request(&binding, &plan_query) {
        Ok(OptionsRequest::ReleasePlans { limit, cursor, .. }) => {
            assert_eq!(limit, 50);
            assert_eq!(cursor, None);
        }
        other => panic!("expected first release-plan page request: {other:?}"),
    }
}
