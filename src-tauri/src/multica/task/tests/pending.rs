use super::{SharedMulticaState, desktop, isolated_home};
use crate::commands::CommandResult;
use crate::multica::task::pending::{
    LocalPendingDraftQuery, LocalPendingQuery, get_local_pending_draft as get_draft,
    list_local_pending_submissions as list_pending,
};
use crate::state::DesktopState;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::config::RemoteTranscriptOrigin;
use gold_band::multica_delivery::MAX_NEW_DEFECTS;
use gold_band::multica_delivery::local::DeliveryStore;
use serde_json::{Value, json};
use std::collections::HashSet;
use tauri::{Manager, test::MockRuntime};

fn query(
    category: &str,
    generation: u64,
    cursor: Option<&str>,
    registration_id: Option<&str>,
) -> LocalPendingQuery {
    serde_json::from_value(json!({
        "workspaceId": "ws",
        "bindingGeneration": generation,
        "category": category,
        "cursor": cursor,
        "registrationId": registration_id,
    }))
    .unwrap()
}

fn error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured read failure");
    assert_eq!(error.code, code);
}

// Canonical lowercase hyphenated version-4 UUID for operation identities.
fn op_id(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

struct Seed<'a> {
    workspace_id: &'a str,
    remote_task_id: &'a str,
    operation_id: Option<&'a str>,
    revision: u64,
    mode: &'a str,
    state: &'a str,
    updated_at: i64,
    step_field: Option<&'a str>,
    step_ordinal: Option<i64>,
    ready_proof: Option<&'a [u8]>,
}

fn database(app: &tauri::App<MockRuntime>) -> rusqlite::Connection {
    let desktop = app.state::<DesktopState>();
    let local = desktop.app().unwrap();
    let paths = &local.paths;
    DeliveryStore::open(paths).unwrap();
    let root = std::fs::canonicalize(
        paths
            .user_gold_band_dir()
            .as_std_path()
            .join("multica-delivery"),
    )
    .unwrap();
    let db = root.join("delivery.db");
    let db = match db.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => db,
    };
    rusqlite::Connection::open(db).unwrap()
}

fn insert_operation(
    connection: &rusqlite::Connection,
    origin: &RemoteTranscriptOrigin,
    workspace_id: &str,
    remote_task_id: &str,
    operation_id: &str,
    revision: u64,
    mode: &str,
    state: &str,
    updated_at: i64,
    step_field: Option<&str>,
    step_ordinal: Option<i64>,
    ready_proof: Option<&[u8]>,
) {
    let scope =
        serde_json::to_vec(&(&origin.server, &origin.account, workspace_id, "runtime")).unwrap();
    let task_key = serde_json::to_vec(&(
        &origin.server,
        &origin.account,
        workspace_id,
        "runtime",
        remote_task_id,
    ))
    .unwrap();
    connection
        .execute(
            "INSERT INTO delivery_operations
                (task_key, scope, remote_task_id, operation_id, revision, mode,
                 step_field, state, updated_at, ready_proof, step_ordinal)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                task_key,
                scope,
                remote_task_id,
                operation_id,
                revision,
                mode,
                step_field,
                state,
                updated_at,
                ready_proof,
                step_ordinal,
            ],
        )
        .unwrap();
}

fn seed(app: &tauri::App<MockRuntime>, origin: &RemoteTranscriptOrigin, rows: &[Seed<'_>]) {
    let connection = database(app);
    for row in rows {
        let operation_id = row
            .operation_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        insert_operation(
            &connection,
            origin,
            row.workspace_id,
            row.remote_task_id,
            &operation_id,
            row.revision,
            row.mode,
            row.state,
            row.updated_at,
            row.step_field,
            row.step_ordinal,
            row.ready_proof,
        );
    }
}

#[derive(serde::Serialize)]
struct SeedAttachment {
    field: String,
    name: String,
    bytes: u64,
    digest: [u8; 32],
}

fn attachment(field: &str, name: &str, bytes: u64, digest: u8) -> SeedAttachment {
    SeedAttachment {
        field: field.into(),
        name: name.into(),
        bytes,
        digest: [digest; 32],
    }
}

fn delivery_task_json(
    origin: &RemoteTranscriptOrigin,
    workspace_id: &str,
    remote_task_id: &str,
) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "owner": {
            "origin": {"server": origin.server, "account": origin.account},
            "workspaceId": workspace_id,
            "runtimeId": "runtime",
            "agentId": "agent",
            "issueId": "issue-1",
            "projectId": "project-1",
            "taskUuid": "59c66833-4ebf-46b0-8baf-2566a0649b15",
            "runUuid": "f23cedf2-45a1-4d48-bc8f-4fd48aef461c"
        },
        "remote_task_id": remote_task_id,
        "flow_run_id": "flow-1",
        "flow_node_id": "dev",
        "flow_round": 1
    }))
    .unwrap()
}

fn delivery_source_json() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "locator": {
            "projectId": "project-1",
            "taskId": "task-1",
            "taskUuid": "59c66833-4ebf-46b0-8baf-2566a0649b15",
            "runId": "run-1",
            "roundId": "round-1",
            "nodeId": "dev",
            "attemptId": "attempt-1",
            "branchId": "root"
        },
        "runUuid": "f23cedf2-45a1-4d48-bc8f-4fd48aef461c",
        "promptId": "prompt-1",
        "promptEventId": "prompt-event-1",
        "retryAttempt": 0,
        "producer": {"direct": "initial"}
    }))
    .unwrap()
}

struct DraftSeed<'a> {
    workspace_id: &'a str,
    remote_task_id: &'a str,
    operation_id: &'a str,
    revision: u64,
    mode: &'a str,
    state: &'a str,
    updated_at: i64,
    step_field: Option<&'a str>,
    step_ordinal: Option<i64>,
    ready_proof: Option<&'a [u8]>,
    task_workspace: Option<&'a str>,
    result: &'a [u8],
    attachments: Option<&'a [u8]>,
}

fn seed_drafts(
    app: &tauri::App<MockRuntime>,
    origin: &RemoteTranscriptOrigin,
    rows: &[DraftSeed<'_>],
) {
    let connection = database(app);
    for row in rows {
        insert_operation(
            &connection,
            origin,
            row.workspace_id,
            row.remote_task_id,
            row.operation_id,
            row.revision,
            row.mode,
            row.state,
            row.updated_at,
            row.step_field,
            row.step_ordinal,
            row.ready_proof,
        );
        let task_key = serde_json::to_vec(&(
            &origin.server,
            &origin.account,
            row.workspace_id,
            "runtime",
            row.remote_task_id,
        ))
        .unwrap();
        let task = delivery_task_json(
            origin,
            row.task_workspace.unwrap_or(row.workspace_id),
            row.remote_task_id,
        );
        let source = delivery_source_json();
        let attachments = row.attachments.unwrap_or(b"[]");
        connection
            .execute(
                "INSERT INTO deliveries
                    (task_key, task, output_schema, revision, source, result,
                     snapshot_id, attachments, attachment_bytes)
                 VALUES (?1, ?2, NULL, ?3, ?4, ?5, NULL, ?6, 0)",
                rusqlite::params![
                    task_key,
                    task,
                    row.revision,
                    source,
                    row.result,
                    attachments
                ],
            )
            .unwrap();
    }
}

#[derive(Clone, Copy)]
struct DraftSpec<'a> {
    remote_task_id: &'a str,
    operation_id: &'a str,
    revision: u64,
    step: &'a str,
    field: Option<&'a str>,
    ordinal: Option<u64>,
}

impl<'a> DraftSpec<'a> {
    fn new(remote_task_id: &'a str, operation_id: &'a str, revision: u64, step: &'a str) -> Self {
        Self {
            remote_task_id,
            operation_id,
            revision,
            step,
            field: None,
            ordinal: None,
        }
    }
}

fn draft_query_for(
    workspace_id: &str,
    generation: u64,
    registration_id: Option<&str>,
    spec: DraftSpec<'_>,
) -> LocalPendingDraftQuery {
    serde_json::from_value(json!({
        "workspaceId": workspace_id,
        "bindingGeneration": generation,
        "registrationId": registration_id,
        "remoteTaskId": spec.remote_task_id,
        "operationId": spec.operation_id,
        "revision": spec.revision,
        "step": spec.step,
        "field": spec.field,
        "ordinal": spec.ordinal,
    }))
    .unwrap()
}

fn draft_query(
    generation: u64,
    registration_id: Option<&str>,
    spec: DraftSpec<'_>,
) -> LocalPendingDraftQuery {
    draft_query_for("ws", generation, registration_id, spec)
}

#[tokio::test]
async fn local_pending_lists_only_authorized_scope_and_category() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let proof = [7u8; 32];
    let verify_op = op_id(1);
    let revise_op = op_id(2);
    let continue_op = op_id(3);
    let foreign_op = op_id(4);
    seed(
        &app,
        &target.scope.origin,
        &[
            Seed {
                workspace_id: "ws",
                remote_task_id: "verify-task",
                operation_id: Some(&verify_op),
                revision: 2,
                mode: "automatic",
                state: "unknown",
                updated_at: 300,
                step_field: Some("report"),
                step_ordinal: None,
                ready_proof: None,
            },
            Seed {
                workspace_id: "ws",
                remote_task_id: "revise-task",
                operation_id: Some(&revise_op),
                revision: 3,
                mode: "explicit",
                state: "rejected",
                updated_at: 200,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
            },
            Seed {
                workspace_id: "ws",
                remote_task_id: "continue-task",
                operation_id: Some(&continue_op),
                revision: 4,
                mode: "explicit",
                state: "ready",
                updated_at: 100,
                step_field: None,
                step_ordinal: Some(0),
                ready_proof: Some(proof.as_slice()),
            },
            Seed {
                workspace_id: "other-ws",
                remote_task_id: "foreign-task",
                operation_id: Some(&foreign_op),
                revision: 1,
                mode: "automatic",
                state: "unknown",
                updated_at: 400,
                step_field: Some("report"),
                step_ordinal: None,
                ready_proof: None,
            },
        ],
    );

    let verify = json!(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_eq!(verify["workspaceId"], "ws");
    assert_eq!(verify["bindingGeneration"], json!(target.generation));
    assert_eq!(verify["runtimeId"], "runtime");
    assert_eq!(verify["category"], "verify");
    let registration_id = verify["registrationId"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(registration_id).is_ok());
    assert_eq!(verify["nextCursor"], Value::Null);
    assert_eq!(
        verify["items"],
        json!([{
            "kind": "submission",
            "remoteTaskId": "verify-task",
            "operationId": verify_op,
            "updatedAt": 300,
            "revision": 2,
            "mode": "automatic",
            "state": "unknown",
            "step": "upload",
            "field": "report"
        }])
    );
    assert!(verify["items"][0].get("ordinal").is_none());

    let revise = json!(
        list_pending(
            handle.clone(),
            query("revise", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_eq!(revise["category"], "revise");
    assert_eq!(revise["registrationId"], registration_id);
    assert_eq!(revise["nextCursor"], Value::Null);
    assert_eq!(
        revise["items"],
        json!([{
            "kind": "submission",
            "remoteTaskId": "revise-task",
            "operationId": revise_op,
            "updatedAt": 200,
            "revision": 3,
            "mode": "explicit",
            "state": "rejected",
            "step": "conclusion"
        }])
    );
    assert!(revise["items"][0].get("field").is_none());
    assert!(revise["items"][0].get("ordinal").is_none());

    let continuing = json!(
        list_pending(
            handle.clone(),
            query("continue", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_eq!(continuing["category"], "continue");
    assert_eq!(continuing["nextCursor"], Value::Null);
    assert_eq!(
        continuing["items"],
        json!([{
            "kind": "submission",
            "remoteTaskId": "continue-task",
            "operationId": continue_op,
            "updatedAt": 100,
            "revision": 4,
            "mode": "explicit",
            "state": "ready",
            "step": "create_defect",
            "ordinal": 0
        }])
    );
    assert!(continuing["items"][0].get("field").is_none());

    error(
        list_pending(
            handle.clone(),
            query("other", target.generation, None, None),
        )
        .await,
        "delivery.conflict",
    );
}

#[tokio::test]
async fn local_pending_rejects_invalid_binding_token_and_stale_registration() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    error(
        list_pending(
            handle.clone(),
            query("verify", target.generation + 1, None, None),
        )
        .await,
        "multica.auth-failed",
    );
    shared.lock().unwrap().mark_auth_invalidated();
    error(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, None),
        )
        .await,
        "multica.token-invalid",
    );
    shared.lock().unwrap().reset_auth_state();
    let page = json!(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    let old_id = page["registrationId"].as_str().unwrap().to_owned();
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    error(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, Some(&old_id)),
        )
        .await,
        "multica.runtime-offline",
    );
    let replacement = json!(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_ne!(replacement["registrationId"].as_str().unwrap(), old_id);
}

#[tokio::test]
async fn local_pending_pages_with_corrupt_isolation_and_bound_cursor() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let tasks = (0..51)
        .map(|index| format!("verify-task-{index:02}"))
        .collect::<Vec<_>>();
    let mut rows = tasks
        .iter()
        .enumerate()
        .map(|(index, task)| Seed {
            workspace_id: "ws",
            remote_task_id: task,
            operation_id: None,
            revision: 1,
            mode: "explicit",
            state: "unknown",
            updated_at: 1000 + index as i64,
            step_field: Some("report"),
            step_ordinal: None,
            ready_proof: None,
        })
        .collect::<Vec<_>>();
    rows.push(Seed {
        workspace_id: "ws",
        remote_task_id: "corrupt-task",
        operation_id: Some("not-a-uuid"),
        revision: 1,
        mode: "explicit",
        state: "unknown",
        updated_at: 1,
        step_field: Some("report"),
        step_ordinal: None,
        ready_proof: None,
    });
    seed(&app, &target.scope.origin, &rows);

    let first = json!(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    let first_items = first["items"].as_array().unwrap();
    assert_eq!(first_items.len(), 50);
    assert!(first_items.iter().all(|item| item["kind"] == "submission"));
    let cursor = first["nextCursor"]
        .as_str()
        .expect("first page must have a cursor")
        .to_owned();

    let second = json!(
        list_pending(
            handle.clone(),
            query("verify", target.generation, Some(&cursor), None),
        )
        .await
        .unwrap()
    );
    let second_items = second["items"].as_array().unwrap();
    assert_eq!(second_items.len(), 2);
    assert_eq!(second["nextCursor"], Value::Null);
    let corrupt = second_items
        .iter()
        .find(|item| item["kind"] == "corrupt")
        .expect("corrupt row isolated");
    assert_eq!(
        corrupt,
        &json!({
            "kind": "corrupt",
            "remoteTaskId": "corrupt-task",
            "updatedAt": 1
        })
    );
    assert!(
        second_items.iter().any(|item| {
            item["kind"] == "submission" && item["remoteTaskId"] == "verify-task-00"
        })
    );
    let ids = first_items
        .iter()
        .chain(second_items)
        .map(|item| item["remoteTaskId"].as_str().unwrap())
        .collect::<Vec<_>>();
    let unique = ids.iter().copied().collect::<HashSet<_>>();
    assert_eq!((ids.len(), unique.len()), (52, 52));

    error(
        list_pending(
            handle.clone(),
            query("revise", target.generation, Some(&cursor), None),
        )
        .await,
        "delivery.conflict",
    );
    error(
        list_pending(
            handle.clone(),
            query("verify", target.generation, Some("not-base64"), None),
        )
        .await,
        "delivery.conflict",
    );
    let garbage = STANDARD.encode(b"not-a-cursor");
    error(
        list_pending(
            handle.clone(),
            query("verify", target.generation, Some(&garbage), None),
        )
        .await,
        "delivery.conflict",
    );
}

#[tokio::test]
async fn local_pending_draft_rejects_invalid_binding_auth_and_input() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let op = op_id(90);
    let base = DraftSpec::new("missing-task", &op, 2, "conclusion");

    error(
        get_draft(
            handle.clone(),
            draft_query(target.generation + 1, None, base),
        )
        .await,
        "multica.auth-failed",
    );
    shared.lock().unwrap().mark_auth_invalidated();
    error(
        get_draft(handle.clone(), draft_query(target.generation, None, base)).await,
        "multica.token-invalid",
    );
    shared.lock().unwrap().reset_auth_state();
    error(
        get_draft(
            handle.clone(),
            draft_query(target.generation, Some(""), base),
        )
        .await,
        "multica.runtime-offline",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                Some("00000000-0000-4000-8000-ffffffffffff"),
                base,
            ),
        )
        .await,
        "multica.runtime-offline",
    );

    let upper = op.to_uppercase();
    let simple = op.replace('-', "");
    let long = "x".repeat(65_537);
    let boundary = "x".repeat(65_536);
    let mut invalid = Vec::new();
    let mut push = |spec: DraftSpec<'_>| invalid.push(draft_query(target.generation, None, spec));
    push(DraftSpec {
        remote_task_id: "",
        ..base
    });
    push(DraftSpec {
        remote_task_id: "   ",
        ..base
    });
    push(DraftSpec {
        revision: 0,
        ..base
    });
    push(DraftSpec {
        operation_id: "not-a-uuid",
        ..base
    });
    push(DraftSpec {
        operation_id: upper.as_str(),
        ..base
    });
    push(DraftSpec {
        operation_id: simple.as_str(),
        ..base
    });
    push(DraftSpec {
        step: "unknown",
        ..base
    });
    push(DraftSpec {
        step: "upload",
        ..base
    });
    push(DraftSpec {
        step: "upload",
        field: Some(""),
        ..base
    });
    push(DraftSpec {
        step: "upload",
        field: Some("   "),
        ..base
    });
    push(DraftSpec {
        step: "upload",
        field: Some(long.as_str()),
        ..base
    });
    push(DraftSpec {
        step: "upload",
        field: Some("report"),
        ordinal: Some(0),
        ..base
    });
    push(DraftSpec {
        step: "create_defect",
        ..base
    });
    push(DraftSpec {
        step: "create_defect",
        ordinal: Some(MAX_NEW_DEFECTS as u64),
        ..base
    });
    push(DraftSpec {
        step: "create_defect",
        ordinal: Some(u64::MAX),
        ..base
    });
    push(DraftSpec {
        step: "create_defect",
        field: Some("report"),
        ordinal: Some(0),
        ..base
    });
    push(DraftSpec {
        step: "conclusion",
        field: Some("report"),
        ..base
    });
    push(DraftSpec {
        step: "conclusion",
        ordinal: Some(0),
        ..base
    });
    drop(push);
    for query in invalid {
        error(
            get_draft(handle.clone(), query).await,
            "delivery.invalid_request",
        );
    }

    // Boundary values pass request validation, then fail as a missing record.
    for spec in [
        DraftSpec {
            step: "upload",
            field: Some(boundary.as_str()),
            ..base
        },
        DraftSpec {
            step: "create_defect",
            ordinal: Some((MAX_NEW_DEFECTS - 1) as u64),
            ..base
        },
        DraftSpec {
            step: "conclusion",
            ..base
        },
    ] {
        error(
            get_draft(handle.clone(), draft_query(target.generation, None, spec)).await,
            "delivery.conflict",
        );
    }
}

#[tokio::test]
async fn local_pending_draft_rejects_stale_conflicting_and_corrupt_records() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let op = op_id(10);
    let accepted_op = op_id(11);
    let corrupt_op = op_id(12);
    let other_op = op_id(13);
    let pass_draft: &[u8] = br#"{"conclusion":"pass","note":"ok"}"#;
    let corrupt_result: &[u8] = b"not-json";
    seed_drafts(
        &app,
        &target.scope.origin,
        &[
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "conflict-task",
                operation_id: op.as_str(),
                revision: 2,
                mode: "automatic",
                state: "unknown",
                updated_at: 300,
                step_field: Some("report"),
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: pass_draft,
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "accepted-task",
                operation_id: accepted_op.as_str(),
                revision: 2,
                mode: "explicit",
                state: "accepted",
                updated_at: 200,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: pass_draft,
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "corrupt-task",
                operation_id: corrupt_op.as_str(),
                revision: 2,
                mode: "automatic",
                state: "unknown",
                updated_at: 100,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: corrupt_result,
                attachments: None,
            },
        ],
    );

    let base = DraftSpec {
        field: Some("report"),
        ..DraftSpec::new("conflict-task", &op, 2, "upload")
    };
    let ok = json!(
        get_draft(handle.clone(), draft_query(target.generation, None, base))
            .await
            .unwrap()
    );
    assert_eq!(ok["remoteTaskId"], "conflict-task");
    assert_eq!(ok["operation"]["operationId"], op.as_str());

    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec {
                    operation_id: other_op.as_str(),
                    ..base
                },
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec {
                    revision: 3,
                    ..base
                },
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("conflict-task", &op, 2, "conclusion"),
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec {
                    field: Some("other"),
                    ..base
                },
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec {
                    step: "create_defect",
                    field: None,
                    ordinal: Some(0),
                    ..base
                },
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("missing-task", &op, 2, "conclusion"),
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("accepted-task", &accepted_op, 2, "conclusion"),
            ),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("corrupt-task", &corrupt_op, 2, "conclusion"),
            ),
        )
        .await,
        "delivery.corrupt",
    );
}

#[tokio::test]
async fn local_pending_draft_maps_pass_fail_blocked_and_continue_drafts() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let pass_op = op_id(20);
    let fail_op = op_id(21);
    let blocked_issue_op = op_id(22);
    let blocked_upstream_op = op_id(23);
    let blocked_other_op = op_id(24);
    let continue_op = op_id(25);
    let proof = [7u8; 32];

    let pass_draft: &[u8] = br#"{"conclusion":"pass","note":"ready to ship","fields":{"a_label":"hello","b_count":12.5,"c_report":{"file":"report.html"},"d_material":{"material_id":"mat-1"}}}"#;
    let pass_attachments = serde_json::to_vec(&[
        attachment("c_report", "report.html", 123, 1),
        attachment("d_material", "material.txt", 45, 2),
    ])
    .unwrap();
    let bug_ids: Vec<String> = (1..=60)
        .map(|index| uuid::Uuid::from_u128(index).to_string())
        .collect();
    let fail_draft = serde_json::to_vec(&json!({
        "conclusion": "fail",
        "reason": "test mismatch",
        "note": "needs fix",
        "fields": {"a_label": "failed"},
        "defects": [
            {"title": "Broken login", "severity": "critical", "found_stage": "test"},
            {"title": "Flaky sync", "severity": "minor", "found_stage": "regression"}
        ],
        "bug_ids": bug_ids
    }))
    .unwrap();
    const ISSUE_ID: &str = "153154f9-aa5f-49ea-b808-bb495d4614d7";
    let blocked_issue_draft = serde_json::to_vec(&json!({
        "conclusion": "blocked",
        "category": "issue",
        "block_issue_id": ISSUE_ID,
        "reason": "blocked by upstream issue"
    }))
    .unwrap();
    let blocked_upstream_draft = serde_json::to_vec(&json!({
        "conclusion": "blocked",
        "category": "upstream",
        "reason": "upstream offline"
    }))
    .unwrap();
    let blocked_other_draft = serde_json::to_vec(&json!({
        "conclusion": "blocked",
        "category": "other",
        "reason": "unknown blocker"
    }))
    .unwrap();
    let continue_draft = serde_json::to_vec(&json!({
        "conclusion": "fail",
        "reason": "broken",
        "defects": [{"title": "One", "severity": "blocker", "found_stage": "dev"}]
    }))
    .unwrap();

    seed_drafts(
        &app,
        &target.scope.origin,
        &[
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "draft-pass",
                operation_id: pass_op.as_str(),
                revision: 2,
                mode: "automatic",
                state: "unknown",
                updated_at: 500,
                step_field: Some("c_report"),
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: pass_draft,
                attachments: Some(pass_attachments.as_slice()),
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "draft-fail",
                operation_id: fail_op.as_str(),
                revision: 3,
                mode: "explicit",
                state: "rejected",
                updated_at: 600,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: fail_draft.as_slice(),
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "draft-blocked-issue",
                operation_id: blocked_issue_op.as_str(),
                revision: 4,
                mode: "automatic",
                state: "unknown",
                updated_at: 400,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: blocked_issue_draft.as_slice(),
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "draft-blocked-upstream",
                operation_id: blocked_upstream_op.as_str(),
                revision: 1,
                mode: "explicit",
                state: "unknown",
                updated_at: 300,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: blocked_upstream_draft.as_slice(),
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "draft-blocked-other",
                operation_id: blocked_other_op.as_str(),
                revision: 1,
                mode: "explicit",
                state: "unknown",
                updated_at: 200,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: blocked_other_draft.as_slice(),
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "draft-continue",
                operation_id: continue_op.as_str(),
                revision: 5,
                mode: "explicit",
                state: "ready",
                updated_at: 700,
                step_field: None,
                step_ordinal: Some(0),
                ready_proof: Some(proof.as_slice()),
                task_workspace: None,
                result: continue_draft.as_slice(),
                attachments: None,
            },
        ],
    );

    // No Gateway is installed in the fixture; review succeeds read-only.
    let pass = json!(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec {
                    field: Some("c_report"),
                    ..DraftSpec::new("draft-pass", &pass_op, 2, "upload")
                },
            ),
        )
        .await
        .unwrap()
    );
    assert_eq!(
        pass,
        json!({
            "remoteTaskId": "draft-pass",
            "revision": 2,
            "editGeneration": 0,
            "manualOnly": false,
            "operation": {
                "operationId": pass_op,
                "revision": 2,
                "mode": "automatic",
                "state": "unknown",
                "step": "upload",
                "field": "c_report"
            },
            "conclusion": "pass",
            "fields": [
                {"key": "a_label", "kind": "text", "value": "hello"},
                {"key": "b_count", "kind": "number", "value": "12.5"},
                {"key": "c_report", "kind": "file", "value": "report.html"},
                {"key": "d_material", "kind": "material", "value": "mat-1"}
            ],
            "note": "ready to ship",
            "attachments": [
                {"field": "c_report", "name": "report.html", "bytes": 123},
                {"field": "d_material", "name": "material.txt", "bytes": 45}
            ],
            "defects": [],
            "bugIds": [],
            "bugIdCount": 0
        })
    );

    let first_bug_ids = &bug_ids[..50];
    let fail = json!(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("draft-fail", &fail_op, 3, "conclusion"),
            ),
        )
        .await
        .unwrap()
    );
    assert_eq!(
        fail,
        json!({
            "remoteTaskId": "draft-fail",
            "revision": 3,
            "editGeneration": 0,
            "manualOnly": false,
            "operation": {
                "operationId": fail_op,
                "revision": 3,
                "mode": "explicit",
                "state": "rejected",
                "step": "conclusion"
            },
            "conclusion": "fail",
            "fields": [{"key": "a_label", "kind": "text", "value": "failed"}],
            "reason": "test mismatch",
            "note": "needs fix",
            "attachments": [],
            "defects": [
                {
                    "ordinal": 0,
                    "title": "Broken login",
                    "severity": "critical",
                    "foundStage": "test"
                },
                {
                    "ordinal": 1,
                    "title": "Flaky sync",
                    "severity": "minor",
                    "foundStage": "regression"
                }
            ],
            "bugIds": first_bug_ids,
            "bugIdCount": 60
        })
    );

    let blocked_issue = json!(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("draft-blocked-issue", &blocked_issue_op, 4, "conclusion"),
            ),
        )
        .await
        .unwrap()
    );
    assert_eq!(
        blocked_issue,
        json!({
            "remoteTaskId": "draft-blocked-issue",
            "revision": 4,
            "editGeneration": 0,
            "manualOnly": false,
            "operation": {
                "operationId": blocked_issue_op,
                "revision": 4,
                "mode": "automatic",
                "state": "unknown",
                "step": "conclusion"
            },
            "conclusion": "blocked",
            "fields": [],
            "reason": "blocked by upstream issue",
            "blockCategory": "issue",
            "blockIssueId": ISSUE_ID,
            "attachments": [],
            "defects": [],
            "bugIds": [],
            "bugIdCount": 0
        })
    );

    for (task, operation, mode, reason, category) in [
        (
            "draft-blocked-upstream",
            &blocked_upstream_op,
            "explicit",
            "upstream offline",
            "upstream",
        ),
        (
            "draft-blocked-other",
            &blocked_other_op,
            "explicit",
            "unknown blocker",
            "other",
        ),
    ] {
        let blocked = json!(
            get_draft(
                handle.clone(),
                draft_query(
                    target.generation,
                    None,
                    DraftSpec::new(task, operation, 1, "conclusion"),
                ),
            )
            .await
            .unwrap()
        );
        assert_eq!(
            blocked,
            json!({
                "remoteTaskId": task,
                "revision": 1,
                "editGeneration": 0,
                "manualOnly": false,
                "operation": {
                    "operationId": operation,
                    "revision": 1,
                    "mode": mode,
                    "state": "unknown",
                    "step": "conclusion"
                },
                "conclusion": "blocked",
                "fields": [],
                "reason": reason,
                "blockCategory": category,
                "attachments": [],
                "defects": [],
                "bugIds": [],
                "bugIdCount": 0
            })
        );
    }

    let continuing = json!(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec {
                    step: "create_defect",
                    ordinal: Some(0),
                    ..DraftSpec::new("draft-continue", &continue_op, 5, "create_defect")
                },
            ),
        )
        .await
        .unwrap()
    );
    assert_eq!(
        continuing,
        json!({
            "remoteTaskId": "draft-continue",
            "revision": 5,
            "editGeneration": 0,
            "manualOnly": false,
            "operation": {
                "operationId": continue_op,
                "revision": 5,
                "mode": "explicit",
                "state": "ready",
                "step": "create_defect",
                "ordinal": 0
            },
            "conclusion": "fail",
            "fields": [],
            "reason": "broken",
            "attachments": [],
            "defects": [{
                "ordinal": 0,
                "title": "One",
                "severity": "blocker",
                "foundStage": "dev"
            }],
            "bugIds": [],
            "bugIdCount": 0
        })
    );

    let verify = json!(
        list_pending(
            handle.clone(),
            query("verify", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    let verify_items = verify["items"].as_array().unwrap();
    let pass_item = verify_items
        .iter()
        .find(|item| item["remoteTaskId"] == "draft-pass")
        .unwrap();
    assert_eq!(pass_item["operationId"], pass_op.as_str());
    let revise = json!(
        list_pending(
            handle.clone(),
            query("revise", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_eq!(revise["items"][0]["remoteTaskId"], "draft-fail");
    assert_eq!(revise["items"][0]["operationId"], fail_op.as_str());
    let continue_page = json!(
        list_pending(
            handle.clone(),
            query("continue", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_eq!(continue_page["items"][0]["remoteTaskId"], "draft-continue");
    assert_eq!(
        continue_page["items"][0]["operationId"],
        continue_op.as_str()
    );
}

#[tokio::test]
async fn local_pending_draft_isolates_other_workspace_scope() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let other_op = op_id(30);
    let cross_op = op_id(31);
    let pass_draft: &[u8] = br#"{"conclusion":"pass"}"#;
    seed_drafts(
        &app,
        &target.scope.origin,
        &[
            DraftSeed {
                workspace_id: "other-ws",
                remote_task_id: "other-task",
                operation_id: other_op.as_str(),
                revision: 2,
                mode: "automatic",
                state: "unknown",
                updated_at: 100,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: None,
                result: pass_draft,
                attachments: None,
            },
            DraftSeed {
                workspace_id: "ws",
                remote_task_id: "cross-task",
                operation_id: cross_op.as_str(),
                revision: 2,
                mode: "automatic",
                state: "unknown",
                updated_at: 200,
                step_field: None,
                step_ordinal: None,
                ready_proof: None,
                task_workspace: Some("other-ws"),
                result: pass_draft,
                attachments: None,
            },
        ],
    );

    let other_spec = DraftSpec::new("other-task", &other_op, 2, "conclusion");
    error(
        get_draft(
            handle.clone(),
            draft_query(target.generation, None, other_spec),
        )
        .await,
        "delivery.conflict",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query_for("other-ws", target.generation, None, other_spec),
        )
        .await,
        "multica.auth-failed",
    );
    error(
        get_draft(
            handle.clone(),
            draft_query(
                target.generation,
                None,
                DraftSpec::new("cross-task", &cross_op, 2, "conclusion"),
            ),
        )
        .await,
        "delivery.conflict",
    );
}
