use super::{SharedMulticaState, desktop, isolated_home};
use crate::commands::CommandResult;
use crate::multica::task::pending::{
    LocalPendingQuery, list_local_pending_submissions as list_pending,
};
use crate::state::DesktopState;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::config::RemoteTranscriptOrigin;
use gold_band::multica_delivery::local::DeliveryStore;
use gold_band::storage::GoldBandPaths;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;
use tauri::{Manager, test::MockRuntime};

const RUNTIME: &str = "runtime";
/// A plain pass draft.
pub(super) const PASS: &[u8] = br#"{"conclusion":"pass"}"#;
/// A fail draft with one proposed defect and one existing defect reference.
pub(super) const FAIL: &[u8] = br#"{"conclusion":"fail","reason":"mismatch","defects":[{"title":"broken link","severity":"major","found_stage":"test"}],"bug_ids":["6b8f1d3e-4a25-4c7b-9d0e-2f3a4b5c6d7e"]}"#;
/// A pass draft whose only field is a frozen report.
pub(super) const REPORT: &[u8] =
    br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#;
pub(super) const FILE_SCHEMA: &[u8] =
    br#"[{"key":"report","name":"Report","type":"file","required":true}]"#;
/// Every kind of output field, filled in.
pub(super) const FIELDS_SCHEMA: &[u8] = br#"[{"key":"report","name":"Report","type":"file","required":true},{"key":"count","name":"Count","type":"number"},{"key":"kind","name":"Kind","type":"enum","required":true,"options":["a","b"]}]"#;
pub(super) const FIELDS: &[u8] = br#"{"conclusion":"pass","note":"ship it","fields":{"report":{"file":"report.html"},"count":3,"kind":"a"}}"#;
pub(super) const BLOCKED: &[u8] = br#"{"conclusion":"blocked","category":"issue","block_issue_id":"8d3f2b1c-5e6a-4f7b-8c9d-0e1f2a3b4c5d","reason":"waiting"}"#;
/// Stored stops.
pub(super) const REJECTED: &[u8] = br#"{"code":"delivery.send_rejected"}"#;
pub(super) const LOST: &[u8] = br#"{"code":"delivery.send_unknown"}"#;
/// A settlement closed the row: the task was released, or the remote ended it.
pub(super) const RELEASED: &[u8] = br#"{"code":"delivery.released"}"#;
pub(super) const REMOTE_ENDED: &[u8] = br#"{"code":"delivery.remote_ended"}"#;
pub(super) const CREATE_UNKNOWN: &[u8] =
    br#"{"code":"delivery.create_defect_unknown","ordinal":1}"#;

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

pub(super) fn expect_error<T>(result: CommandResult<T>, code: &str) {
    let error = result.err().expect("expected structured failure");
    assert_eq!(error.code, code);
}

pub(super) fn delivery_root(paths: &GoldBandPaths) -> std::path::PathBuf {
    let root = std::fs::canonicalize(
        paths
            .user_gold_band_dir()
            .as_std_path()
            .join("multica-delivery"),
    )
    .unwrap();
    match root.strip_prefix(r"\\?\") {
        Ok(stripped) => stripped.to_path_buf(),
        Err(_) => root,
    }
}

/// The delivery database of the test desktop, opened directly once the store
/// has created its schema.
pub(super) fn database(app: &tauri::App<MockRuntime>) -> rusqlite::Connection {
    let paths = app.state::<DesktopState>().app().unwrap().paths.clone();
    DeliveryStore::open(&paths).unwrap();
    rusqlite::Connection::open(delivery_root(&paths).join("delivery.db")).unwrap()
}

fn keys(
    origin: &RemoteTranscriptOrigin,
    workspace_id: &str,
    remote_task_id: &str,
) -> (Vec<u8>, Vec<u8>) {
    (
        serde_json::to_vec(&json!([
            origin.server,
            origin.account,
            workspace_id,
            RUNTIME,
            remote_task_id
        ]))
        .unwrap(),
        serde_json::to_vec(&json!([
            origin.server,
            origin.account,
            workspace_id,
            RUNTIME
        ]))
        .unwrap(),
    )
}

/// One task with a published draft and its submission row.
pub(super) struct Seed<'a> {
    pub workspace_id: &'a str,
    pub remote_task_id: &'a str,
    pub revision: u64,
    /// A delivery document; `None` is a confirmed missing result.
    pub result: Option<&'a [u8]>,
    pub output_schema: Option<&'a [u8]>,
    pub state: &'a str,
    /// The stored stop of a failed or unknown row.
    pub detail: Option<&'a [u8]>,
    pub updated_at: i64,
}

impl<'a> Seed<'a> {
    pub(super) fn new(
        remote_task_id: &'a str,
        state: &'a str,
        detail: Option<&'a [u8]>,
        updated_at: i64,
    ) -> Self {
        Self {
            workspace_id: "ws",
            remote_task_id,
            revision: 1,
            result: Some(PASS),
            output_schema: None,
            state,
            detail,
            updated_at,
        }
    }
}

/// Write rows the way the core does, so commands read what a real run leaves behind.
pub(super) fn seed(
    app: &tauri::App<MockRuntime>,
    origin: &RemoteTranscriptOrigin,
    rows: &[Seed<'_>],
) {
    let connection = database(app);
    for row in rows {
        let (task_key, scope) = keys(origin, row.workspace_id, row.remote_task_id);
        let task = json!({
            "owner": {
                "origin": {"server": origin.server, "account": origin.account},
                "workspaceId": row.workspace_id,
                "runtimeId": RUNTIME,
                "agentId": "agent",
                "issueId": "issue-1",
                "projectId": "project-1",
                "taskUuid": "59c66833-4ebf-46b0-8baf-2566a0649b15",
                "runUuid": "f23cedf2-45a1-4d48-bc8f-4fd48aef461c"
            },
            "remote_task_id": row.remote_task_id,
            "flow_run_id": "flow-1",
            "flow_node_id": "dev",
            "flow_round": 1
        });
        let source = json!({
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
        });
        connection
            .execute(
                "INSERT INTO deliveries
                    (task_key, task, output_schema, revision, source, result, missing_result, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, X'5B5D')",
                params![
                    task_key,
                    serde_json::to_vec(&task).unwrap(),
                    row.output_schema,
                    row.revision,
                    serde_json::to_vec(&source).unwrap(),
                    row.result,
                    row.result.is_none(),
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO submissions
                    (task_key, scope, remote_task_id, state, step, detail, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    task_key,
                    scope,
                    row.remote_task_id,
                    row.state,
                    row.detail.is_some().then_some("conclusion"),
                    row.detail,
                    row.updated_at,
                ],
            )
            .unwrap();
    }
}

/// Put a real frozen report on disk and point the draft at it, as a publication does.
/// The draft itself must already name `report.html`.
pub(super) fn freeze_report(
    app: &tauri::App<MockRuntime>,
    origin: &RemoteTranscriptOrigin,
    remote_task_id: &str,
    body: &[u8],
) {
    freeze_files(
        app,
        origin,
        remote_task_id,
        &[("report", "report.html", body)],
    );
}

/// Put real frozen files on disk and point the draft at them, as a publication does.
/// Each entry is `(field, file name, body)`; the draft must already name each file.
pub(super) fn freeze_files(
    app: &tauri::App<MockRuntime>,
    origin: &RemoteTranscriptOrigin,
    remote_task_id: &str,
    files: &[(&str, &str, &[u8])],
) {
    // Open the store before the files exist: a start removes snapshots no row names.
    let connection = database(app);
    let paths = app.state::<DesktopState>().app().unwrap().paths.clone();
    let snapshot = delivery_root(&paths).join("snapshot-11111111-1111-4111-8111-111111111111");
    std::fs::create_dir_all(&snapshot).unwrap();
    let mut manifest = Vec::new();
    let mut bytes = 0_u64;
    for (field, name, body) in files {
        let blob = snapshot.join(blake3::hash(field.as_bytes()).to_hex().to_string());
        std::fs::write(&blob, body).unwrap();
        manifest.push(json!({
            "field": field,
            "name": name,
            "bytes": body.len(),
            "digest": blake3::hash(body).as_bytes(),
        }));
        bytes += body.len() as u64;
    }
    let (task_key, _) = keys(origin, "ws", remote_task_id);
    connection
        .execute(
            "UPDATE deliveries SET snapshot_id='11111111-1111-4111-8111-111111111111',
                    attachments=?2, attachment_bytes=?3
             WHERE task_key=?1",
            params![task_key, serde_json::to_vec(&manifest).unwrap(), bytes],
        )
        .unwrap();
    // A publication charges the same bytes to the shared disk budget.
    connection
        .execute("UPDATE quota SET used=used+?1", [bytes])
        .unwrap();
}

#[tokio::test]
async fn local_pending_lists_only_authorized_scope_and_category() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let origin = &target.scope.origin;
    seed(
        &app,
        origin,
        &[
            Seed::new("revise-task", "failed", Some(REJECTED), 300),
            Seed::new("verify-task", "unknown", Some(LOST), 200),
            Seed::new("accepted-task", "accepted", None, 150),
            Seed::new("idle-task", "none", None, 140),
            Seed::new("checked-task", "failed", Some(REJECTED), 120),
            Seed::new(
                "upload-task",
                "unknown",
                Some(br#"{"code":"delivery.upload_unknown","field":"report"}"#),
                110,
            ),
            Seed::new("hidden-task", "failed", Some(REJECTED), 500),
            Seed {
                workspace_id: "other-ws",
                ..Seed::new("foreign-task", "failed", Some(REJECTED), 400)
            },
        ],
    );
    let connection = database(&app);
    connection
        .execute(
            "UPDATE submissions SET step='upload:report' WHERE remote_task_id='upload-task'",
            [],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE submissions SET manually_checked_at=1
             WHERE remote_task_id='checked-task'",
            [],
        )
        .unwrap();
    // A row whose stop cannot be read keeps its position and shows as corrupt.
    connection
        .execute(
            "UPDATE submissions SET detail=X'00' WHERE remote_task_id='verify-task'",
            [],
        )
        .unwrap();
    // A row whose key belongs to another scope is never exposed, even in this scope's listing.
    let (foreign_key, _) = keys(origin, "other-ws", "hidden-task");
    connection
        .execute(
            "UPDATE submissions SET task_key=?1 WHERE remote_task_id='hidden-task'",
            [foreign_key],
        )
        .unwrap();

    let page = json!(
        list_pending(
            handle.clone(),
            query("attention", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    assert_eq!(
        page,
        json!({
            "workspaceId":"ws", "bindingGeneration":target.generation,"runtimeId":"runtime",
            "registrationId":page["registrationId"], "category":"attention", "nextCursor":null,
            "items":[
                {"kind":"submission", "remoteTaskId":"revise-task", "updatedAt":300, "revision":1, "state":"failed", "step":"conclusion",
                "detail":{"code":"delivery.send_rejected"},"resubmittable":false,"canAcknowledge":false,
                "projectId":"project-1","taskId":"task-1","runId":"run-1", "staleAfterChange":false},
                {"kind": "corrupt", "remoteTaskId": "verify-task", "updatedAt": 200},
                {"kind":"submission","remoteTaskId":"upload-task","updatedAt":110,"revision":1,"state":"unknown","step":"upload","field":"report",
                "detail":{"code":"delivery.upload_unknown","field":"report"},"resubmittable":false,"canAcknowledge":true,
                "projectId":"project-1","taskId":"task-1","runId":"run-1", "staleAfterChange":false}
            ]
        })
    );
    assert!(uuid::Uuid::parse_str(page["registrationId"].as_str().unwrap()).is_ok());

    // A saved draft without a live claim must not appear as actionable after a restart.
    let drafts = list_pending(
        handle.clone(),
        query("draft", target.generation, None, None),
    )
    .await
    .unwrap();
    assert_eq!(json!(drafts)["items"], json!([]));
    for old in ["revise", "verify", "continue"] {
        expect_error(
            list_pending(handle.clone(), query(old, target.generation, None, None)).await,
            "delivery.conflict",
        );
    }
}

#[tokio::test]
async fn local_pending_waits_for_contended_registration_snapshot() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let mut request = std::pin::pin!(list_pending(
        app.handle().clone(),
        query("attention", target.generation, None, None),
    ));
    // A concurrent execution update owns the runtime lock, not a new registration.
    let first = {
        let shared = app.state::<SharedMulticaState>();
        let _guard = shared.lock().unwrap();
        request
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    };
    assert!(
        first.is_pending(),
        "unexpected pending response: {:?}",
        first.map(|r| r.err().map(|e| e.code))
    );
    let page = json!(request.await.unwrap());
    assert_eq!(page["runtimeId"], RUNTIME);
    assert_eq!(page["category"], "attention");
}

#[tokio::test]
async fn local_pending_rejects_invalid_binding_token_and_stale_registration() {
    let Some(home) = isolated_home() else {
        return;
    };
    let (app, _, target) = desktop(home);
    let handle = app.handle().clone();
    let shared = app.state::<SharedMulticaState>().inner().clone();
    expect_error(
        list_pending(
            handle.clone(),
            query("attention", target.generation + 1, None, None),
        )
        .await,
        "multica.auth-failed",
    );
    shared.lock().unwrap().mark_auth_invalidated();
    expect_error(
        list_pending(
            handle.clone(),
            query("attention", target.generation, None, None),
        )
        .await,
        "multica.token-invalid",
    );
    shared.lock().unwrap().reset_auth_state();
    let page = json!(
        list_pending(
            handle.clone(),
            query("attention", target.generation, None, None)
        )
        .await
        .unwrap()
    );
    let old_id = page["registrationId"].as_str().unwrap().to_owned();
    // The same runtime ID is still a new registration.
    shared.lock().unwrap().set_runtime_id("ws", "runtime");
    expect_error(
        list_pending(
            handle.clone(),
            query("attention", target.generation, None, Some(&old_id)),
        )
        .await,
        "multica.runtime-offline",
    );
    let replacement = json!(
        list_pending(handle, query("attention", target.generation, None, None))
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
        .map(|(index, task)| Seed::new(task, "unknown", Some(LOST), 1000 + index as i64))
        .collect::<Vec<_>>();
    rows.push(Seed::new("corrupt-task", "unknown", Some(LOST), 1));
    seed(&app, &target.scope.origin, &rows);
    database(&app)
        .execute(
            "UPDATE submissions SET detail=X'00' WHERE remote_task_id='corrupt-task'",
            [],
        )
        .unwrap();

    let first = json!(
        list_pending(
            handle.clone(),
            query("attention", target.generation, None, None)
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
            query("attention", target.generation, Some(&cursor), None)
        )
        .await
        .unwrap()
    );
    let second_items = second["items"].as_array().unwrap();
    assert_eq!(second["nextCursor"], Value::Null);
    assert_eq!(
        second["items"],
        json!([
            {"kind": "submission", "remoteTaskId": "verify-task-00", "updatedAt": 1000,
             "revision": 1, "state": "unknown", "step": "conclusion", "staleAfterChange":false,
             "projectId":"project-1","taskId":"task-1","runId":"run-1",
             "detail": {"code": "delivery.send_unknown"}, "resubmittable": false, "canAcknowledge":true},
            {"kind": "corrupt", "remoteTaskId": "corrupt-task", "updatedAt": 1}
        ])
    );
    let ids = first_items
        .iter()
        .chain(second_items)
        .map(|item| item["remoteTaskId"].as_str().unwrap())
        .collect::<Vec<_>>();
    let unique = ids.iter().copied().collect::<HashSet<_>>();
    assert_eq!((ids.len(), unique.len()), (52, 52));

    // The cursor is bound to its listing and must be a cursor at all.
    for (category, cursor) in [
        ("draft", cursor.as_str()),
        ("attention", "not-base64"),
        ("attention", STANDARD.encode(b"not-a-cursor").as_str()),
    ] {
        expect_error(
            list_pending(
                handle.clone(),
                query(category, target.generation, Some(cursor), None),
            )
            .await,
            "delivery.conflict",
        );
    }
}
