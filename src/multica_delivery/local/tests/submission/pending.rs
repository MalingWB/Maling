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
fn pending_lists_unsettled_failures_and_unknown_together_within_scope() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let failed = remote(&task, "remote-1");
    settle(&store, &failed, SubmissionReply::Rejected);
    let unknown = remote(&task, "remote-2");
    let (_, unknown_revision) = settle(&store, &unknown, SubmissionReply::Unknown);
    let accepted = remote(&task, "remote-3");
    settle(&store, &accepted, SubmissionReply::Accepted);
    let checked = remote(&task, "remote-4");
    let (_, checked_revision) = settle(&store, &checked, SubmissionReply::Unknown);
    store.acknowledge(&checked, checked_revision).unwrap();
    let mut foreign_owner = task.owner.clone();
    foreign_owner.workspace_id = "workspace-2".into();
    let mut foreign = remote(&task, "remote-5");
    foreign.owner = foreign_owner;
    settle(&store, &foreign, SubmissionReply::Rejected);

    let current = scope(&task);
    let attention = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Attention, None)
        .unwrap();
    let mut ids = pending_ids(&attention);
    ids.sort();
    assert_eq!(ids, ["remote-1", "remote-2"]);
    assert!(attention.next_cursor.is_none());
    let item = attention
        .items
        .iter()
        .find(|i| i.remote_task_id == "remote-2")
        .unwrap();
    let source = record(&store, &unknown).source;
    assert_eq!(item.project_id.as_ref(), Some(&source.locator.project_id));
    assert_eq!(item.task_id.as_ref(), Some(&source.locator.task_id));
    assert_eq!(item.run_id.as_ref(), Some(&source.locator.run_id));
    assert!(!item.resubmittable);
    assert_eq!(item.revision, unknown_revision);
    let submission = item.submission.as_ref().unwrap();
    assert_eq!(submission.state, SubmissionState::Unknown);
    assert_eq!(submission.step, Some(SubmissionStep::Conclusion));
    assert_eq!(submission.detail, Some(Stop::SendUnknown));

    let item = attention
        .items
        .iter()
        .find(|i| i.remote_task_id == "remote-1")
        .unwrap();
    assert!(item.resubmittable);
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
        .pending_submissions(current, PendingCategory::Attention, None)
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
            .pending_submissions(current, PendingCategory::Attention, None)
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
fn a_foreign_source_never_exposes_a_conversation_link_or_authorizes_a_retry() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    settle(&store, &task, SubmissionReply::Rejected);
    let mut other = task.owner.clone();
    other.run_uuid = Uuid::new_v4().to_string();
    let foreign = DirectFixture::new(&other, "foreign", 0);
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET source=?1",
            [store::encode(&foreign.source).unwrap()],
        )
        .unwrap();
    let current = || Some(scope(&task));
    let page = store
        .pending_submissions(current, PendingCategory::Attention, None)
        .unwrap();
    let item = &page.items[0];
    assert!(item.project_id.is_none() && item.task_id.is_none() && item.run_id.is_none());
    assert!(!item.resubmittable);
    assert!(matches!(
        store.pending_run_state(current, &task.remote_task_id),
        Err(StoreError::InvalidSource)
    ));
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
        (PendingCategory::Attention, false),
        (PendingCategory::Attention, true),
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
        settle(
            &store,
            &current,
            if index % 2 == 0 {
                SubmissionReply::Rejected
            } else {
                SubmissionReply::Unknown
            },
        );
    }
    let current = scope(&task);
    let first = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Attention, None)
        .unwrap();
    assert_eq!(first.items.len(), 50);
    let cursor = first.next_cursor.as_ref().expect("more pages");
    let encoded = cursor.encode().unwrap();
    let decoded = PendingCursor::decode(&encoded).unwrap();
    let second = store
        .pending_submissions(
            || Some(current.clone()),
            PendingCategory::Attention,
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
            PendingCategory::Draft,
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
            PendingCategory::Attention,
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
fn acknowledge_only_hides_unresolved_non_replayable_rows_and_preserves_the_stop() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, revision) = settle(&store, &task, SubmissionReply::Unknown);
    let mut foreign = task.clone();
    foreign.flow_round += 1;
    assert!(matches!(
        store.acknowledge(&foreign, revision),
        Err(StoreError::InvalidClaim)
    ));
    assert!(matches!(
        store.acknowledge(&task, revision + 1),
        Err(StoreError::Conflict)
    ));
    store.acknowledge(&task, revision).unwrap();
    let saved = record(&store, &task);
    assert_eq!(saved.submission.state, SubmissionState::Unknown);
    assert_eq!(saved.submission.detail, Some(Stop::SendUnknown));
    assert!(saved.submission.manually_checked_at.is_some());
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    store.acknowledge(&task, revision).unwrap();
    assert_eq!(record(&store, &task), saved);
    let current = || Some(scope(&task));
    assert!(
        store
            .pending_submissions(current, PendingCategory::Attention, None)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        store
            .pending_run_state(current, &task.remote_task_id)
            .unwrap()
            .is_none()
    );
    let retryable = remote(&task, "retryable");
    let (_, revision) = settle(&store, &retryable, SubmissionReply::Rejected);
    assert!(matches!(
        store.acknowledge(&retryable, revision),
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        pending_ids(
            &store
                .pending_submissions(current, PendingCategory::Attention, None)
                .unwrap()
        ),
        ["retryable"]
    );
    let draft = remote(&task, "draft");
    let f = DirectFixture::new(&task.owner, "prompt", 0);
    let revision = publish(&store, &draft, &f, None, 0, PASS);
    assert!(matches!(
        store.acknowledge(&draft, revision),
        Err(StoreError::Conflict)
    ));
    store.mark_remote_ended(&draft, revision).unwrap();
    assert!(
        store
            .pending_submissions(current, PendingCategory::Draft, None)
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        store
            .pending_run_state(current, &draft.remote_task_id)
            .unwrap()
            .unwrap()
            .submission
            .detail,
        Some(Stop::RemoteEnded)
    );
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
    let attention = store
        .pending_submissions(|| Some(current.clone()), PendingCategory::Attention, None)
        .unwrap();
    let mut ids = pending_ids(&attention);
    ids.sort();
    assert_eq!(ids, ["remote-1", "remote-2"]);
    assert!(
        attention
            .items
            .iter()
            .all(|row| matches!(row.submission, Err(StoreError::Corrupt)))
    );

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
        .pending_submissions(|| Some(current.clone()), PendingCategory::Attention, None)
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
            PendingCategory::Attention,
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
            PendingCategory::Attention,
            None,
        );
        assert!(matches!(outcome, Err(StoreError::InvalidClaim)));
        assert_eq!(calls.get(), 2);
    }
}
