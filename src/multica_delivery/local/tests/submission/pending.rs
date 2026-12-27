use std::cell::Cell;

use super::*;
use crate::multica_delivery::local::store;

fn remote(task: &DeliveryTask, id: &str) -> DeliveryTask {
    let mut task = task.clone();
    task.remote_task_id = id.into();
    task
}

fn settle(
    store: &DeliveryStore,
    task: &DeliveryTask,
    reply: SubmissionReply,
) -> (DirectFixture, u64) {
    let f = DirectFixture::new(&task.owner, &format!("prompt-{}", task.remote_task_id), 0);
    let revision = publish(store, task, &f, None, 0, PASS);
    let auth = authority(task, &f, None);
    let submission = store
        .submit(
            task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| reply,
        )
        .unwrap();
    assert_ne!(submission.state, SubmissionState::None);
    (f, revision)
}

fn pending_ids(page: &PendingPage) -> Vec<&str> {
    page.items
        .iter()
        .map(|item| item.remote_task_id.as_str())
        .collect()
}

#[test]
fn pending_lists_failed_and_unknown_in_separate_categories_within_scope() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let failed = remote(&task, "remote-1");
    settle(&store, &failed, SubmissionReply::Rejected);
    let unknown = remote(&task, "remote-2");
    let (_, unknown_revision) = settle(&store, &unknown, SubmissionReply::Unknown);
    let accepted = remote(&task, "remote-3");
    settle(&store, &accepted, SubmissionReply::Accepted);
    let checked = remote(&task, "remote-4");
    let (_, checked_revision) = settle(&store, &checked, SubmissionReply::Rejected);
    store
        .record_manual_check(&checked, checked_revision, "seen")
        .unwrap();
    let mut foreign_owner = task.owner.clone();
    foreign_owner.workspace_id = "workspace-2".into();
    let mut foreign = remote(&task, "remote-5");
    foreign.owner = foreign_owner;
    settle(&store, &foreign, SubmissionReply::Rejected);

    let current = scope(&task);
    let verify = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Verify, None)
        .unwrap();
    assert_eq!(pending_ids(&verify), ["remote-2"]);
    assert!(verify.next_cursor.is_none());
    let item = &verify.items[0];
    assert_eq!(item.revision, unknown_revision);
    let submission = item.submission.as_ref().unwrap();
    assert_eq!(submission.state, SubmissionState::Unknown);
    assert_eq!(submission.step, Some(SubmissionStep::Conclusion));
    assert_eq!(submission.detail, Some(Stop::SendUnknown));

    let revise = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Revise, None)
        .unwrap();
    assert_eq!(pending_ids(&revise), ["remote-1"]);
    assert!(revise.next_cursor.is_none());
    let item = &revise.items[0];
    let submission = item.submission.as_ref().unwrap();
    assert_eq!(submission.state, SubmissionState::Failed);
    assert_eq!(submission.step, Some(SubmissionStep::Conclusion));
    assert_eq!(submission.detail, Some(Stop::SendRejected));

    assert_eq!(
        store
            .load_scoped(|| Some(current.clone()), "remote-1")
            .unwrap()
            .unwrap()
            .task,
        failed
    );
    assert!(
        store
            .load_scoped(|| Some(current.clone()), "remote-5")
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .load_scoped(|| Some(current.clone()), "missing")
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.load_scoped(|| None, "remote-1"),
        Err(StoreError::InvalidClaim)
    ));
}

#[test]
fn failed_after_defect_creation_is_read_only_in_both_summaries_and_detail() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let draft = br#"{"conclusion":"fail","reason":"mismatch","defects":[{"title":"broken link","severity":"major","found_stage":"test"}]}"#;
    let revision = publish(&store, &task, &f, None, 0, draft);
    let live = || Some(authority(&task, &f, None));
    store.confirm_defects(&task, revision, live).unwrap();
    let failed = store
        .submit(
            &task,
            revision,
            live,
            |_| unreachable!(),
            |_| unreachable!(),
            |request| confirmed_defect(&request, Uuid::new_v4()),
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(failed.detail, Some(Stop::SendRejected));
    let current = || Some(scope(&task));
    let page = store
        .pending_submissions(current, PendingCategory::Revise, None)
        .unwrap();
    let run = store
        .pending_run_state(current, &task.remote_task_id)
        .unwrap()
        .unwrap();
    let detail = store
        .load_scoped(current, &task.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(page.items[0].submission.as_ref().unwrap(), &failed);
    assert_eq!(run.submission, failed);
    assert_eq!(detail.created.0.len(), 1);
    assert!(!page.items[0].resubmittable);
    assert!(!run.resubmittable);
    assert!(matches!(
        store.submit(
            &task,
            revision,
            live,
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::NotResubmittable)
    ));
}

#[test]
fn invalid_created_is_isolated_from_clean_refusals() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    settle(&store, &task, SubmissionReply::Rejected);
    settle(&store, &remote(&task, "bad"), SubmissionReply::Rejected);
    let current = || Some(scope(&task));
    for invalid in [b"{".as_slice(), b"{}"] {
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE deliveries SET created=?1 WHERE task_key=?2",
                rusqlite::params![invalid, scope(&task).key("bad").unwrap()],
            )
            .unwrap();
        let page = store
            .pending_submissions(current, PendingCategory::Revise, None)
            .unwrap();
        assert_eq!(page.items.len(), 2);
        for item in page.items {
            if item.remote_task_id == "bad" {
                assert!(matches!(item.submission, Err(StoreError::Corrupt)));
                assert!(!item.resubmittable);
            } else {
                assert!(item.resubmittable);
            }
        }
        assert!(matches!(
            store.pending_run_state(current, "bad"),
            Err(StoreError::Corrupt)
        ));
    }
}

#[test]
fn draft_page_distinguishes_unpublished_turns_and_confirmed_absence() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let started = remote(&task, "started");
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    drop(store.begin(&started, None, f.source.clone(), 0).unwrap());
    let missing = remote(&task, "missing");
    let turn = store.begin(&missing, None, f.source.clone(), 0).unwrap();
    store.promote(turn, &f.finish()).unwrap();
    let draft = remote(&task, "draft");
    publish(&store, &draft, &f, None, 0, PASS);
    settle(
        &store,
        &remote(&task, "submitted"),
        SubmissionReply::Accepted,
    );
    settle(&store, &remote(&task, "refused"), SubmissionReply::Rejected);
    let page = store
        .pending_submissions(|| Some(scope(&task)), PendingCategory::Draft, None)
        .unwrap();
    let mut rows = page
        .items
        .into_iter()
        .map(|item| {
            assert_eq!(item.submission.unwrap().state, SubmissionState::None);
            (item.remote_task_id, item.missing_result)
        })
        .collect::<Vec<_>>();
    rows.sort();
    assert_eq!(
        rows,
        [("draft".to_owned(), false), ("missing".to_owned(), true)]
    );
    assert!(page.next_cursor.is_none());
}

#[test]
fn pending_pages_are_served_by_the_pending_index_without_a_sort() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    settle(&store, &task, SubmissionReply::Rejected);
    let conn = store.connection().unwrap();
    let sql = crate::multica_delivery::local::submission::pending::page_sql;
    for (category, after) in [
        (PendingCategory::Revise, false),
        (PendingCategory::Revise, true),
        (PendingCategory::Draft, false),
        (PendingCategory::Draft, true),
    ] {
        let mut statement = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sql(category, after)))
            .unwrap();
        // The plan does not read the rows, so unbound parameters only need a type.
        let nulls = vec![rusqlite::types::Null; statement.parameter_count()];
        let plan = statement
            .query_map(rusqlite::params_from_iter(nulls), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plan.contains("USING INDEX submissions_pending"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
}

#[test]
fn pending_paginates_fifty_rows_and_cursor_is_strict() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    for index in 0..53 {
        let current = remote(&task, &format!("remote-{index:02}"));
        settle(&store, &current, SubmissionReply::Rejected);
    }
    let current = scope(&task);
    let first = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Revise, None)
        .unwrap();
    assert_eq!(first.items.len(), 50);
    let cursor = first.next_cursor.as_ref().expect("more pages");
    let encoded = cursor.encode().unwrap();
    let decoded = PendingCursor::decode(&encoded).unwrap();
    let second = store
        .pending_submissions(
            || Some(current.clone()),
            PendingCategory::Revise,
            Some(&decoded),
        )
        .unwrap();
    assert_eq!(second.items.len(), 3);
    assert!(second.next_cursor.is_none());
    let mut all: Vec<String> = first
        .items
        .iter()
        .chain(second.items.iter())
        .map(|item| item.remote_task_id.clone())
        .collect();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 53);

    assert!(matches!(
        store.pending_submissions(
            || Some(current.clone()),
            PendingCategory::Verify,
            Some(&decoded)
        ),
        Err(StoreError::Conflict)
    ));
    let other = PendingScope {
        origin: current.origin.clone(),
        workspace_id: "workspace-2".into(),
        runtime_id: current.runtime_id.clone(),
    };
    assert!(matches!(
        store.pending_submissions(
            || Some(other.clone()),
            PendingCategory::Revise,
            Some(&decoded)
        ),
        Err(StoreError::Conflict)
    ));

    let base: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    assert!(base.get("updatedAt").is_some());
    let mut cases = Vec::new();
    let mut value = base.clone();
    value["updatedAt"] = serde_json::json!(-1);
    cases.push(value);
    let mut value = base.clone();
    value["taskKey"] = serde_json::json!([]);
    cases.push(value);
    let mut value = base.clone();
    value["taskKey"] = serde_json::json!(vec![1u8; 8193]);
    cases.push(value);
    let mut value = base.clone();
    value["scope"]["workspaceId"] = serde_json::json!("");
    cases.push(value);
    let mut value = base.clone();
    value["scope"]["origin"]["server"] = serde_json::json!("ftp://cloud.test");
    cases.push(value);
    let mut value = base.clone();
    value["extra"] = serde_json::json!(true);
    cases.push(value);
    for (index, value) in cases.iter().enumerate() {
        let bytes = serde_json::to_vec(value).unwrap();
        assert!(
            matches!(PendingCursor::decode(&bytes), Err(StoreError::Conflict)),
            "case {index}"
        );
    }
    assert!(matches!(
        PendingCursor::decode(b"{"),
        Err(StoreError::Conflict)
    ));
}

#[test]
fn manual_check_hides_only_from_pending_and_keeps_stop() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = settle(&store, &task, SubmissionReply::Rejected);
    assert!(matches!(
        store.record_manual_check(&task, revision, "   "),
        Err(StoreError::InvalidRevision)
    ));
    assert!(matches!(
        store.record_manual_check(&task, revision, &"x".repeat(4097)),
        Err(StoreError::InvalidRevision)
    ));
    assert!(matches!(
        store.record_manual_check(&task, revision + 1, "seen"),
        Err(StoreError::Conflict)
    ));
    store.record_manual_check(&task, revision, "seen").unwrap();
    let current = scope(&task);
    let page = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Revise, None)
        .unwrap();
    assert!(page.items.is_empty());
    let saved = record(&store, &task).submission;
    assert_eq!(saved.state, SubmissionState::Failed);
    assert_eq!(saved.detail, Some(Stop::SendRejected));
    assert!(saved.manually_checked_at.is_some());
    assert_eq!(saved.note.as_deref(), Some("seen"));

    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    let page = reopened
        .pending_submissions(|| Some(current.clone()), PendingCategory::Revise, None)
        .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(
        record(&reopened, &task).submission.note.as_deref(),
        Some("seen")
    );
    let auth = authority(&task, &f, None);
    let accepted = reopened
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    // The submission starts from a clean row: the acknowledgement does not survive it.
    assert!(accepted.manually_checked_at.is_none());
    assert!(accepted.note.is_none());
    assert_eq!(record(&reopened, &task).submission, accepted);
    assert!(matches!(
        reopened.record_manual_check(&task, revision, "again"),
        Err(StoreError::Conflict)
    ));
}

#[test]
fn corrupt_and_hidden_rows_are_isolated_and_fully_hidden_page_advances() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let failed = remote(&task, "remote-1");
    settle(&store, &failed, SubmissionReply::Rejected);
    let unknown = remote(&task, "remote-2");
    settle(&store, &unknown, SubmissionReply::Unknown);
    let current = scope(&task);
    {
        let conn = store.connection().unwrap();
        conn.execute(
            "UPDATE submissions SET remote_task_id='evil' WHERE task_key=?1",
            [current.key("remote-1").unwrap()],
        )
        .unwrap();
        conn.execute(
            "UPDATE submissions SET detail=X'00' WHERE task_key=?1",
            [current.key("remote-2").unwrap()],
        )
        .unwrap();
    }
    let revise = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Revise, None)
        .unwrap();
    // A damaged projection is reported as corrupt, with the ID recovered from its key.
    assert_eq!(pending_ids(&revise), ["remote-1"]);
    assert!(matches!(
        revise.items[0].submission,
        Err(StoreError::Corrupt)
    ));
    let verify = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Verify, None)
        .unwrap();
    assert_eq!(pending_ids(&verify), ["remote-2"]);
    assert!(matches!(
        verify.items[0].submission,
        Err(StoreError::Corrupt)
    ));

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let visible = remote(&task, "remote-1");
    let (_, _) = settle(&store, &visible, SubmissionReply::Rejected);
    let current = scope(&task);
    let base = record(&store, &task).submission.updated_at;
    let scope_blob = store::encode(&(
        &current.origin.server,
        &current.origin.account,
        &current.workspace_id,
        &current.runtime_id,
    ))
    .unwrap();
    {
        let conn = store.connection().unwrap();
        for index in 0..50i64 {
            let ghost = format!("ghost-{index}");
            let task_key = store::encode(&("x", "x", "x", "x", ghost.as_str())).unwrap();
            conn.execute(
                "INSERT INTO submissions(task_key, scope, remote_task_id, state, updated_at)
                 VALUES (?1, ?2, ?3, 'failed', ?4)",
                rusqlite::params![task_key, scope_blob, ghost, base + 10_000 + index],
            )
            .unwrap();
        }
    }
    let first = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Revise, None)
        .unwrap();
    assert!(first.items.is_empty());
    let cursor = first
        .next_cursor
        .as_ref()
        .expect("hidden page must advance");
    let cursor = PendingCursor::decode(&cursor.encode().unwrap()).unwrap();
    let second = store
        .pending_submissions(
            || Some(current.clone()),
            PendingCategory::Revise,
            Some(&cursor),
        )
        .unwrap();
    assert_eq!(pending_ids(&second), ["remote-1"]);
    assert!(second.next_cursor.is_none());
}

#[test]
fn load_scoped_and_pending_recheck_scope_after_read() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    settle(&store, &task, SubmissionReply::Rejected);
    let current = scope(&task);
    let other = PendingScope {
        origin: current.origin.clone(),
        workspace_id: "workspace-2".into(),
        runtime_id: current.runtime_id.clone(),
    };

    let calls = Cell::new(0u32);
    let outcome = store.load_scoped(
        || {
            let n = calls.get();
            calls.set(n + 1);
            if n == 0 { Some(current.clone()) } else { None }
        },
        "remote-1",
    );
    assert!(matches!(outcome, Err(StoreError::InvalidClaim)));
    assert_eq!(calls.get(), 2);

    let calls = Cell::new(0u32);
    let outcome = store.load_scoped(
        || {
            let n = calls.get();
            calls.set(n + 1);
            if n == 0 {
                Some(current.clone())
            } else {
                Some(other.clone())
            }
        },
        "remote-1",
    );
    assert!(matches!(outcome, Err(StoreError::InvalidClaim)));
    assert_eq!(calls.get(), 2);

    let calls = Cell::new(0u32);
    let outcome = store.load_scoped(
        || {
            let n = calls.get();
            calls.set(n + 1);
            if n == 0 { Some(current.clone()) } else { None }
        },
        "missing",
    );
    assert!(matches!(outcome, Err(StoreError::InvalidClaim)));
    assert_eq!(calls.get(), 2);

    for second in [None, Some(other.clone())] {
        let calls = Cell::new(0u32);
        let outcome = store.pending_submissions(
            || {
                let n = calls.get();
                calls.set(n + 1);
                if n == 0 {
                    Some(current.clone())
                } else {
                    second.clone()
                }
            },
            PendingCategory::Revise,
            None,
        );
        assert!(matches!(outcome, Err(StoreError::InvalidClaim)));
        assert_eq!(calls.get(), 2);
    }
}
