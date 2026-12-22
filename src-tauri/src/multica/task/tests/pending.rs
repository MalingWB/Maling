use super::{SharedMulticaState, desktop, isolated_home};
use crate::commands::CommandResult;
use crate::multica::task::pending::{
    LocalPendingQuery, list_local_pending_submissions as list_pending,
};
use crate::state::DesktopState;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::config::RemoteTranscriptOrigin;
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

fn seed(app: &tauri::App<MockRuntime>, origin: &RemoteTranscriptOrigin, rows: &[Seed<'_>]) {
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
    let connection = rusqlite::Connection::open(db).unwrap();
    for row in rows {
        let scope =
            serde_json::to_vec(&(&origin.server, &origin.account, row.workspace_id, "runtime"))
                .unwrap();
        let task_key = serde_json::to_vec(&(
            &origin.server,
            &origin.account,
            row.workspace_id,
            "runtime",
            row.remote_task_id,
        ))
        .unwrap();
        let operation_id = row
            .operation_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        connection
            .execute(
                "INSERT INTO delivery_operations
                    (task_key, scope, remote_task_id, operation_id, revision, mode,
                     step_field, state, updated_at, ready_proof, step_ordinal)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    task_key,
                    scope,
                    row.remote_task_id,
                    operation_id,
                    row.revision,
                    row.mode,
                    row.step_field,
                    row.state,
                    row.updated_at,
                    row.ready_proof,
                    row.step_ordinal,
                ],
            )
            .unwrap();
    }
}

#[tokio::test]
async fn local_pending_lists_only_authorized_scope_and_category() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let proof = [7u8; 32];
    seed(
        &app,
        &target.scope.origin,
        &[
            Seed {
                workspace_id: "ws",
                remote_task_id: "verify-task",
                operation_id: None,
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
                operation_id: None,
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
                operation_id: None,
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
                operation_id: None,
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
