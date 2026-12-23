use std::cmp::Reverse;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use rusqlite::StatementStatus;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use uuid::Uuid;

use super::*;
use crate::config::RemoteRetryOwner;
use crate::multica_delivery::local::{
    DeliveryTask, DeliveryVersion, ReviewAttachment, SubmissionAuthority, SubmissionCommand,
    SubmissionMode, SubmissionReply, SubmissionState, SubmissionStep, files, source::DirectFixture,
    tests::setup,
};
use crate::multica_delivery::{MAX_NEW_DEFECTS, parse_delivery_v1};
use PendingCategory::{Continue, Revise, Verify};

fn scope(owner: &RemoteRetryOwner) -> PendingScope {
    PendingScope {
        origin: owner.origin.clone(),
        workspace_id: owner.workspace_id.clone(),
        runtime_id: owner.runtime_id.clone(),
    }
}

// Publish a minimal pass draft and occupy its conclusion with the given reply.
fn submit_pass(
    store: &DeliveryStore,
    task: &DeliveryTask,
    reply: SubmissionReply,
) -> (Submission, u64) {
    let fixture = DirectFixture::new(&task.owner, "prompt-1", 0);
    let schema = br#"[{"key":"pr","type":"link","required":true}]"#;
    let turn = store
        .begin(
            task,
            Some(schema),
            fixture.source.clone(),
            DeliveryVersion::unedited(0),
        )
        .unwrap();
    std::fs::write(
        turn.path().join("result.json"),
        br#"{"conclusion":"pass","note":"ready","fields":{"pr":"https://git.test/42"}}"#,
    )
    .unwrap();
    let revision = store.promote(turn, &fixture.finish()).unwrap();
    let live = SubmissionAuthority {
        task: task.clone(),
        source: fixture.source,
        output_schema: Some(schema.to_vec()),
        start_confirmed: true,
    };
    let submission = store
        .submit(
            SubmissionCommand {
                task,
                expected: DeliveryVersion::unedited(revision),
                mode: SubmissionMode::Automatic,
                confirmation: None,
            },
            || Some(live.clone()),
            |_| panic!("a link is not a resource reference"),
            |_| panic!("a link has no local attachment"),
            |_| panic!("a pass has no proposed defect"),
            |_| reply,
        )
        .unwrap();
    (submission, revision)
}

fn draft_command<'a>(
    task: &'a DeliveryTask,
    submission: &'a Submission,
    revision: u64,
) -> PendingDraftCommand<'a> {
    PendingDraftCommand {
        remote_task_id: &task.remote_task_id,
        operation_id: submission.operation_id,
        revision,
        expected_step: &submission.step,
    }
}

#[test]
fn unknown_submission_reopens_as_the_same_operation_for_verification() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let fixture = DirectFixture::new(&task.owner, "prompt-1", 0);
    let schema = br#"[{"key":"pr","type":"link","required":true}]"#;
    let turn = store
        .begin(
            &task,
            Some(schema),
            fixture.source.clone(),
            DeliveryVersion::unedited(0),
        )
        .unwrap();
    std::fs::write(
        turn.path().join("result.json"),
        br#"{"conclusion":"pass","fields":{"pr":"https://git.test/42"}}"#,
    )
    .unwrap();
    let revision = store.promote(turn, &fixture.finish()).unwrap();
    let live = SubmissionAuthority {
        task: task.clone(),
        source: fixture.source,
        output_schema: Some(schema.to_vec()),
        start_confirmed: true,
    };
    let submission = store
        .submit(
            SubmissionCommand {
                task: &task,
                expected: DeliveryVersion::unedited(revision),
                mode: SubmissionMode::Automatic,
                confirmation: None,
            },
            || Some(live.clone()),
            |_| panic!("a link is not a resource reference"),
            |_| panic!("a link has no local attachment"),
            |_| panic!("a pass has no proposed defect"),
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    assert_eq!(submission.step, SubmissionStep::Conclusion);
    assert_eq!(submission.state, SubmissionState::Unknown);
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let current = || Some(scope(&task.owner));
    let page = reopened.pending_submissions(current, Verify, None).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].remote_task_id, task.remote_task_id);
    assert_eq!(page.items[0].submission.as_ref().unwrap(), &submission);
    assert!(page.next_cursor.is_none());
    assert!(
        reopened
            .pending_submissions(current, Revise, None)
            .unwrap()
            .items
            .is_empty()
    );
}

// Populate only the operation index and rows: the listing cannot rely on a draft.
fn seed(db: &DeliveryStore, owner: &RemoteRetryOwner, count: usize) {
    let key = scope_key(&owner.origin, &owner.workspace_id, &owner.runtime_id).unwrap();
    let mut conn = db.connection().unwrap();
    let tx = conn.transaction().unwrap();
    let mut insert = tx
        .prepare(
            "INSERT INTO delivery_operations
         (task_key, scope, remote_task_id, operation_id, revision, mode, state, updated_at, step_field, step_ordinal, ready_proof)
         VALUES (?1, ?2, ?3, ?4, ?5, 'explicit', ?6, ?7, ?8, ?9, ?10)",
        )
        .unwrap();
    for n in 0..count {
        let id = format!("task-{n:04}");
        // Replace some Unknown uploads with v4 Ready rows in the same Verify window.
        // The index only needs the proof length; listing cannot validate its contents.
        let (state, proof) = match n % 20 {
            9 | 19 => ("ready", Some([1_u8; blake3::OUT_LEN])),
            16 => ("ready", None),
            _ => (
                ["intent", "unknown", "not_sent", "rejected", "accepted"][n % 5],
                None,
            ),
        };
        let step_field = (n % 20 >= 15).then(|| format!("report-{n}"));
        let ordinal = (5..=9)
            .contains(&(n % 20))
            .then_some(n / 20 % MAX_NEW_DEFECTS);
        insert
            .execute(params![
                store::key(owner, &id).unwrap(),
                key,
                id,
                Uuid::new_v4().to_string(),
                n + 1,
                state,
                1_700_000_000_000_i64 + (n % 3) as i64,
                step_field,
                ordinal,
                proof,
            ])
            .unwrap();
    }
    drop(insert);
    tx.commit().unwrap();
}

#[test]
fn cursor_cannot_authorize_or_cross_category_server_account_workspace_or_runtime() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    let owner = task.owner;
    seed(&db, &owner, 126); // 51 to verify, 50 to revise, 12 to continue, 13 accepted.
    let current = || Some(scope(&owner));
    let first = db.pending_submissions(current, Verify, None).unwrap();
    let cursor = first.next_cursor.as_ref();
    assert!(cursor.is_some());
    assert!(matches!(
        db.pending_submissions(|| None, Verify, cursor),
        Err(StoreError::InvalidClaim)
    ));
    for category in [Revise, Continue] {
        assert!(matches!(
            db.pending_submissions(current, category, cursor),
            Err(StoreError::Conflict)
        ));
    }

    let mut others: [RemoteRetryOwner; 4] = std::array::from_fn(|_| owner.clone());
    others[0].origin.server = "https://other.test".into();
    others[1].origin.account = "other@test".into();
    others[2].workspace_id = "workspace-2".into();
    others[3].runtime_id = "runtime-2".into();
    for other in others {
        seed(&db, &other, 1); // Same task-0000, different scope.
        let switched = || Some(scope(&other));
        let page = db.pending_submissions(switched, Verify, None).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].remote_task_id, "task-0000");
        assert!(matches!(
            db.pending_submissions(switched, Verify, cursor),
            Err(StoreError::Conflict)
        ));
    }
    let last = db.pending_submissions(current, Verify, cursor).unwrap();
    assert_eq!(last.items.len(), 1);
    assert_eq!(last.items[0].remote_task_id, "task-0000");
    assert!(last.next_cursor.is_none());
    assert_ne!(
        scope_key(&owner.origin, "a:b", "c").unwrap(),
        scope_key(&owner.origin, "a", "b:c").unwrap()
    );
}

#[test]
fn corrupt_operation_at_page_boundary_preserves_its_locator_neighbors_and_cursor() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 126);
    let current = || Some(scope(&task.owner));
    let original = db.pending_submissions(current, Verify, None).unwrap();
    let boundary = original.items.last().unwrap();
    db.connection()
        .unwrap()
        .execute(
            "UPDATE delivery_operations SET operation_id=?1 WHERE remote_task_id=?2",
            params![Uuid::nil().to_string(), boundary.remote_task_id],
        )
        .unwrap();

    let page = db.pending_submissions(current, Verify, None).unwrap();
    assert_eq!(page.items.len(), PAGE_SIZE);
    let (last, others) = page.items.split_last().unwrap();
    assert!(others.iter().all(|item| item.submission.is_ok()));
    assert_eq!(last.remote_task_id, boundary.remote_task_id);
    assert_eq!(last.updated_at, boundary.updated_at);
    assert!(matches!(&last.submission, Err(StoreError::Corrupt)));
    let next = db
        .pending_submissions(current, Verify, page.next_cursor.as_ref())
        .unwrap();
    assert_eq!(next.items.len(), 1);
    assert_eq!(next.items[0].remote_task_id, "task-0000");
    assert!(next.items[0].submission.is_ok());
}

#[test]
fn invalid_or_revoked_scope_never_returns_a_page() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 1);
    let mut invalid = scope(&task.owner);
    invalid.runtime_id.clear();
    assert!(matches!(
        db.pending_submissions(|| Some(invalid.clone()), Verify, None),
        Err(StoreError::InvalidClaim)
    ));

    let mut switched = scope(&task.owner);
    switched.runtime_id = "runtime-2".into();
    let mut scopes = [scope(&task.owner), switched].into_iter();
    assert!(matches!(
        db.pending_submissions(|| scopes.next(), Verify, None),
        Err(StoreError::InvalidClaim)
    ));

    // Revoke during sqlite3_step, not just before requesting the next page.
    let live = Arc::new(AtomicBool::new(true));
    let revoke = Arc::clone(&live);
    db.connection().unwrap().progress_handler(
        1,
        Some(move || {
            revoke.store(false, Ordering::Relaxed);
            false
        }),
    );
    let current = || live.load(Ordering::Relaxed).then(|| scope(&task.owner));
    assert!(matches!(
        db.pending_submissions(current, Verify, None),
        Err(StoreError::InvalidClaim)
    ));
    assert!(!live.load(Ordering::Relaxed));
}

// SQLite authorizes a SELECT at preparation (including automatic reprepare).
// Count actual executions separately via StatementStatus::Run in check_seek.
fn allow_summary_only(db: &DeliveryStore) -> Arc<AtomicUsize> {
    let select_authorizations = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&select_authorizations);
    db.connection()
        .unwrap()
        .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Select => {
                count.fetch_add(1, Ordering::Relaxed);
                Authorization::Allow
            }
            AuthAction::Read {
                table_name: "delivery_operations",
                column_name:
                    "scope" | "category" | "task_key" | "remote_task_id" | "operation_id" | "revision"
                    | "mode" | "state" | "step_field" | "step_ordinal" | "updated_at",
            } => Authorization::Allow,
            _ => Authorization::Deny,
        }));
    select_authorizations
}

fn check_seek(
    db: &DeliveryStore,
    key: &[u8],
    category: PendingCategory,
    after: Option<&PendingCursor>,
) {
    let conn = db.connection().unwrap();
    let sql = page_sql(after);
    let mut explain = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let plan = page_rows(&mut explain, key, category, after)
        .unwrap()
        .mapped(|row| row.get::<_, String>(3))
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        matches!(plan.as_slice(), [step] if step.starts_with("SEARCH delivery_operations ")
        && step.contains("delivery_operations_pending") && step.contains("scope=? AND category=?")
        && (after.is_none() || step.contains("(updated_at,task_key)<(?,?)"))),
        "{plan:?}"
    );

    let mut stmt = conn.prepare(&sql).unwrap();
    assert!(stmt.readonly());
    let mut rows = page_rows(&mut stmt, key, category, after).unwrap();
    let mut fetched = 0;
    while rows.next().unwrap().is_some() {
        fetched += 1;
    }
    drop(rows);
    let runs = stmt.get_status(StatementStatus::Run);
    let reprepares = stmt.get_status(StatementStatus::RePrepare);
    eprintln!(
        "{plan:?}, fetched={fetched}, runs={runs}, reprepares={reprepares}, vm_steps={}",
        stmt.get_status(StatementStatus::VmStep)
    );
    assert_eq!(fetched, PAGE_SIZE + 1);
    assert_eq!(runs, 1);
    assert_eq!(reprepares, 0);
    assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
    assert_eq!(stmt.get_status(StatementStatus::Sort), 0);
}

#[test]
fn five_thousand_mixed_operations_page_by_index_without_details_or_timestamp_gaps() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    let owner = task.owner;
    seed(&db, &owner, 5_000);
    let select_authorizations = allow_summary_only(&db);
    let key = scope_key(&owner.origin, &owner.workspace_id, &owner.runtime_id).unwrap();
    for category in [Verify, Revise, Continue] {
        let mut expected: Vec<_> = (0..5_000_usize)
            .filter_map(|n| {
                let state = match (category, n % 5) {
                    (Verify, 0) => SubmissionState::Intent,
                    (Verify, 1) if n % 20 == 16 => SubmissionState::Ready,
                    (Verify, 1) => SubmissionState::Unknown,
                    (Revise, 2) => SubmissionState::NotSent,
                    (Revise, 3) => SubmissionState::Rejected,
                    (Continue, 4) if n % 10 == 9 => SubmissionState::Ready,
                    _ => return None,
                };
                Some((n, state))
            })
            .collect();
        expected.sort_unstable_by_key(|(n, _)| Reverse((n % 3, *n)));
        let mut cursor = None;
        let pages = expected.chunks(PAGE_SIZE);
        let total = pages.len();
        for (index, chunk) in pages.enumerate() {
            let before = select_authorizations.load(Ordering::Relaxed);
            let start = Instant::now();
            let page = db
                .pending_submissions(|| Some(scope(&owner)), category, cursor.as_ref())
                .unwrap();
            let elapsed = start.elapsed();
            assert_eq!(select_authorizations.load(Ordering::Relaxed), before + 1);
            if index == 0 || index + 2 == total {
                eprintln!(
                    "pending rows=5000 {category:?} page={}/{} read={elapsed:?}",
                    index + 1,
                    total
                );
                check_seek(&db, &key, category, cursor.as_ref());
            }
            assert_eq!(page.items.len(), chunk.len());
            for (item, (n, state)) in page.items.iter().zip(chunk) {
                assert_eq!(item.remote_task_id, format!("task-{n:04}"));
                assert_eq!(item.updated_at, 1_700_000_000_000_i64 + (n % 3) as i64);
                let submission = item.submission.as_ref().unwrap();
                assert_eq!(submission.revision, (*n + 1) as u64);
                assert_eq!(submission.mode, SubmissionMode::Explicit);
                assert_eq!(submission.state, *state);
                let step = match n % 20 {
                    5..=9 => SubmissionStep::CreateDefect {
                        ordinal: n / 20 % MAX_NEW_DEFECTS,
                    },
                    15..=19 => SubmissionStep::Upload {
                        field: format!("report-{n}"),
                    },
                    _ => SubmissionStep::Conclusion,
                };
                assert_eq!(submission.step, step);
            }
            cursor = page.next_cursor;
            assert_eq!(cursor.is_some(), index + 1 < total);
        }
    }
}

fn assert_verify_pages_with_one_corrupt_id(
    db: &DeliveryStore,
    owner: &RemoteRetryOwner,
    corrupt_id: &str,
) {
    let current = || Some(scope(owner));
    let first = db.pending_submissions(current, Verify, None).unwrap();
    assert_eq!(first.items.len(), PAGE_SIZE);
    let cursor = first
        .next_cursor
        .expect("51 pending tasks require a second page");
    let last = db
        .pending_submissions(current, Verify, Some(&cursor))
        .unwrap();
    assert!(last.next_cursor.is_none());
    let mut items = first.items;
    items.extend(last.items);
    assert_eq!(items.len(), 51);

    // Check membership and binding independently of how a damaged row is ordered.
    items.sort_unstable_by(|a, b| a.remote_task_id.cmp(&b.remote_task_id));
    let expected = (0_u64..126).filter(|n| n % 5 < 2);
    for (item, n) in items.iter().zip(expected) {
        let id = format!("task-{n:04}");
        assert_eq!(item.remote_task_id, id);
        if id == corrupt_id {
            assert!(matches!(&item.submission, Err(StoreError::Corrupt)));
        } else {
            assert_eq!(item.submission.as_ref().unwrap().revision, n + 1, "{id}");
        }
    }
}

#[test]
fn corrupt_creation_step_keeps_its_locator_and_does_not_break_paging() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 126);
    for (field, ordinal) in [
        (None, -1_i64),
        (None, MAX_NEW_DEFECTS as i64),
        (Some("report"), 0),
    ] {
        {
            let conn = db.connection().unwrap();
            conn.pragma_update(None, "ignore_check_constraints", true)
                .unwrap();
            assert_eq!(conn.execute(
                "UPDATE delivery_operations SET step_field=?1, step_ordinal=?2 WHERE remote_task_id='task-0005'",
                params![field, ordinal],
            ).unwrap(), 1);
            conn.pragma_update(None, "ignore_check_constraints", false)
                .unwrap();
        }
        assert_verify_pages_with_one_corrupt_id(&db, &task.owner, "task-0005");
    }
}

#[test]
fn corrupt_projection_invalid_utf8_preserves_original_task_and_neighbors() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 126);
    let changed = db.connection().unwrap().execute(
        "UPDATE delivery_operations SET remote_task_id=CAST(X'FF' AS TEXT) WHERE remote_task_id='task-0125'",
        [],
    ).unwrap();
    assert_eq!(changed, 1);
    assert_verify_pages_with_one_corrupt_id(&db, &task.owner, "task-0125");
}

#[test]
fn corrupt_projection_duplicate_sort_key_cannot_hide_or_impersonate_a_task_across_pages() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 126);
    // Rows 50 and 51 now have the same updated_at and projected remote_task_id.
    let changed = db.connection().unwrap().execute(
        "UPDATE delivery_operations SET remote_task_id='task-0006' WHERE remote_task_id='task-0000'",
        [],
    ).unwrap();
    assert_eq!(changed, 1);
    assert_verify_pages_with_one_corrupt_id(&db, &task.owner, "task-0000");
}

#[test]
fn corrupt_projection_wrong_scope_never_exposes_foreign_identity_or_operation() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 126);
    let mut other = scope(&task.owner);
    other.origin.account = "other@test".into();
    let key = scope_key(&other.origin, &other.workspace_id, &other.runtime_id).unwrap();
    let changed = db
        .connection()
        .unwrap()
        .execute(
            "UPDATE delivery_operations SET scope=?1 WHERE remote_task_id='task-0125'",
            [key],
        )
        .unwrap();
    assert_eq!(changed, 1);

    // The other account owns no tasks. A redacted error or omission is acceptable.
    let page = db
        .pending_submissions(|| Some(other.clone()), Verify, None)
        .unwrap();
    for item in page.items {
        assert_ne!(item.remote_task_id, "task-0125");
        assert!(item.submission.is_err());
    }
}

#[test]
fn corrupt_projection_entire_hidden_page_advances_to_the_first_authorized_row() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    seed(&db, &task.owner, 126);
    let mut other = task.owner.clone();
    // The other account's one legitimate row sorts after all 50 misplaced rows.
    other.origin.account = "a@test".into();
    seed(&db, &other, 1);
    let key = scope_key(&other.origin, &other.workspace_id, &other.runtime_id).unwrap();
    let changed = db
        .connection()
        .unwrap()
        .execute(
            "UPDATE delivery_operations SET scope=?1
         WHERE category='verify' AND remote_task_id<>'task-0000'",
            [key],
        )
        .unwrap();
    assert_eq!(changed, PAGE_SIZE);

    let current = || Some(scope(&other));
    let first = db.pending_submissions(current, Verify, None).unwrap();
    assert!(first.items.is_empty());
    let cursor = first.next_cursor.unwrap();
    let hidden_key = store::key(&task.owner, "task-0006").unwrap();
    let debug = format!("{cursor:?}");
    assert!(!debug.contains("task-0006") && !debug.contains(&format!("{hidden_key:?}")));
    let last = db
        .pending_submissions(current, Verify, Some(&cursor))
        .unwrap();
    assert_eq!(last.items.len(), 1);
    assert_eq!(last.items[0].remote_task_id, "task-0000");
    assert!(last.items[0].submission.is_ok());
    assert!(last.next_cursor.is_none());
}

#[test]
fn pending_category_round_trips_lowercase_names() {
    for (category, name) in [
        (Verify, "verify"),
        (Revise, "revise"),
        (Continue, "continue"),
    ] {
        assert_eq!(category.as_str(), name);
        assert_eq!(PendingCategory::parse(name), Some(category));
        assert_eq!(
            serde_json::to_value(category).unwrap(),
            serde_json::json!(name)
        );
        assert_eq!(
            serde_json::from_value::<PendingCategory>(serde_json::json!(name)).unwrap(),
            category
        );
    }
    assert_eq!(PendingCategory::parse("Verify"), None);
    assert_eq!(PendingCategory::parse(""), None);
}

#[test]
fn encoded_cursor_continues_verify_pages_without_overlap() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    let owner = task.owner;
    seed(&db, &owner, 130);
    let current = || Some(scope(&owner));
    let expected = (0..130).filter(|n| n % 5 < 2).count();
    assert!(expected > PAGE_SIZE);

    let first = db.pending_submissions(current, Verify, None).unwrap();
    assert_eq!(first.items.len(), PAGE_SIZE);
    let encoded = first.next_cursor.as_ref().unwrap().encode().unwrap();
    let cursor = PendingCursor::decode(&encoded).unwrap();

    let second = db
        .pending_submissions(current, Verify, Some(&cursor))
        .unwrap();
    assert_eq!(second.items.len(), expected - PAGE_SIZE);
    assert!(second.next_cursor.is_none());

    let mut first_ids: Vec<_> = first
        .items
        .iter()
        .map(|item| item.remote_task_id.clone())
        .collect();
    let mut second_ids: Vec<_> = second
        .items
        .iter()
        .map(|item| item.remote_task_id.clone())
        .collect();
    second_ids.sort_unstable();
    assert!(second_ids.iter().all(|id| !first_ids.contains(id)));
    first_ids.extend(second_ids);
    first_ids.sort_unstable();
    first_ids.dedup();
    assert_eq!(first_ids.len(), expected);
}

#[test]
fn decoded_cursor_is_bound_to_scope_and_category() {
    let (_tmp, paths, task) = setup();
    let db = DeliveryStore::open(&paths).unwrap();
    let owner = task.owner;
    seed(&db, &owner, 130);
    let current = || Some(scope(&owner));
    let first = db.pending_submissions(current, Verify, None).unwrap();
    let cursor = PendingCursor::decode(&first.next_cursor.unwrap().encode().unwrap()).unwrap();

    assert!(matches!(
        db.pending_submissions(current, Revise, Some(&cursor)),
        Err(StoreError::Conflict)
    ));

    let mut other_workspace = owner.clone();
    other_workspace.workspace_id = "workspace-2".into();
    assert!(matches!(
        db.pending_submissions(|| Some(scope(&other_workspace)), Verify, Some(&cursor)),
        Err(StoreError::Conflict)
    ));

    let mut other_runtime = owner.clone();
    other_runtime.runtime_id = "runtime-2".into();
    assert!(matches!(
        db.pending_submissions(|| Some(scope(&other_runtime)), Verify, Some(&cursor)),
        Err(StoreError::Conflict)
    ));

    let second = db
        .pending_submissions(current, Verify, Some(&cursor))
        .unwrap();
    assert_eq!(second.items.len(), 2);
    assert!(second.next_cursor.is_none());
}

#[test]
fn invalid_encoded_cursor_is_rejected_as_conflict() {
    let (_tmp, _paths, task) = setup();
    let cursor = PendingCursor {
        scope: scope(&task.owner),
        category: Verify,
        updated_at: 1,
        task_key: b"task-key".to_vec(),
    };
    let valid: serde_json::Value = serde_json::from_slice(&cursor.encode().unwrap()).unwrap();
    let decode_json =
        |value: &serde_json::Value| PendingCursor::decode(&serde_json::to_vec(value).unwrap());

    assert!(matches!(
        PendingCursor::decode(b"not json"),
        Err(StoreError::Conflict)
    ));

    let mut unknown = valid.clone();
    unknown["unknown"] = serde_json::json!(true);
    assert!(matches!(decode_json(&unknown), Err(StoreError::Conflict)));

    let mut negative = valid.clone();
    negative["updatedAt"] = serde_json::json!(-1);
    assert!(matches!(decode_json(&negative), Err(StoreError::Conflict)));

    let mut empty_key = valid.clone();
    empty_key["taskKey"] = serde_json::json!([]);
    assert!(matches!(decode_json(&empty_key), Err(StoreError::Conflict)));

    let mut long_key = valid.clone();
    long_key["taskKey"] = serde_json::Value::Array(vec![serde_json::json!(0); 8193]);
    assert!(matches!(decode_json(&long_key), Err(StoreError::Conflict)));

    for key in ["workspaceId", "runtimeId"] {
        let mut empty_scope = valid.clone();
        empty_scope["scope"][key] = serde_json::json!("");
        assert!(matches!(
            decode_json(&empty_scope),
            Err(StoreError::Conflict)
        ));
    }
    for key in ["server", "account"] {
        let mut empty_origin = valid.clone();
        empty_origin["scope"]["origin"][key] = serde_json::json!("");
        assert!(matches!(
            decode_json(&empty_origin),
            Err(StoreError::Conflict)
        ));
    }
}

#[test]
fn pending_draft_review_returns_current_published_draft_without_writing() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);
    assert_eq!(submission.step, SubmissionStep::Conclusion);
    assert_eq!(submission.state, SubmissionState::Unknown);

    // Only SELECT and column reads are authorized while reviewing.
    let selects = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&selects);
    store
        .connection()
        .unwrap()
        .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Select => {
                count.fetch_add(1, Ordering::Relaxed);
                Authorization::Allow
            }
            AuthAction::Read { .. } => Authorization::Allow,
            _ => Authorization::Deny,
        }));
    let changes = store.connection().unwrap().total_changes();
    let review = store
        .review_pending_draft(
            || Some(scope(&task.owner)),
            draft_command(&task, &submission, revision),
        )
        .unwrap();
    assert!(selects.load(Ordering::Relaxed) > 0);
    assert_eq!(
        review,
        PendingDraftReview {
            remote_task_id: task.remote_task_id.clone(),
            operation: submission.clone(),
            edit_generation: 0,
            manual_only: false,
            draft: parse_delivery_v1(
                br#"{"conclusion":"pass","note":"ready","fields":{"pr":"https://git.test/42"}}"#
            )
            .unwrap(),
            attachments: Vec::new(),
        }
    );
    assert_eq!(store.connection().unwrap().total_changes(), changes);

    let repeated = store
        .review_pending_draft(
            || Some(scope(&task.owner)),
            draft_command(&task, &submission, revision),
        )
        .unwrap();
    assert_eq!(repeated, review);
    assert_eq!(store.connection().unwrap().total_changes(), changes);
}

#[test]
fn pending_draft_review_rejects_stale_or_accepted_bindings() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);

    assert!(matches!(
        store.review_pending_draft(
            || Some(scope(&task.owner)),
            PendingDraftCommand {
                operation_id: Uuid::new_v4(),
                ..draft_command(&task, &submission, revision)
            },
        ),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.review_pending_draft(
            || Some(scope(&task.owner)),
            draft_command(&task, &submission, revision + 1),
        ),
        Err(StoreError::Conflict)
    ));
    let other_step = SubmissionStep::Upload { field: "pr".into() };
    assert!(matches!(
        store.review_pending_draft(
            || Some(scope(&task.owner)),
            PendingDraftCommand {
                expected_step: &other_step,
                ..draft_command(&task, &submission, revision)
            },
        ),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.review_pending_draft(
            || Some(scope(&task.owner)),
            PendingDraftCommand {
                remote_task_id: "missing-task",
                ..draft_command(&task, &submission, revision)
            },
        ),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.review_pending_draft(
            || Some(scope(&task.owner)),
            PendingDraftCommand {
                remote_task_id: "",
                ..draft_command(&task, &submission, revision)
            },
        ),
        Err(StoreError::NotFound)
    ));

    let (_tmp2, paths2, task2) = setup();
    let accepted_store = DeliveryStore::open(&paths2).unwrap();
    let (accepted, accepted_revision) =
        submit_pass(&accepted_store, &task2, SubmissionReply::Accepted);
    assert_eq!(accepted.state, SubmissionState::Accepted);
    let result = accepted_store.review_pending_draft(
        || Some(scope(&task2.owner)),
        draft_command(&task2, &accepted, accepted_revision),
    );
    assert!(matches!(result, Err(StoreError::Conflict)), "{result:?}");

    // A released/replaced operation leaves the published delivery behind. That
    // is a stale pending view, not a corrupt record.
    let (_tmp3, paths3, task3) = setup();
    let stale_store = DeliveryStore::open(&paths3).unwrap();
    let (stale_submission, stale_revision) =
        submit_pass(&stale_store, &task3, SubmissionReply::Unknown);
    let key = store::key(&task3.owner, &task3.remote_task_id).unwrap();
    stale_store
        .connection()
        .unwrap()
        .execute("DELETE FROM delivery_operations WHERE task_key=?1", [&key])
        .unwrap();
    let stale = stale_store.review_pending_draft(
        || Some(scope(&task3.owner)),
        draft_command(&task3, &stale_submission, stale_revision),
    );
    assert!(matches!(stale, Err(StoreError::Conflict)), "{stale:?}");
    stale_store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET result=NULL, revision=revision+1, attachments=X'5b5d' WHERE task_key=?1",
            [&key],
        )
        .unwrap();
    let replaced = stale_store.review_pending_draft(
        || Some(scope(&task3.owner)),
        draft_command(&task3, &stale_submission, stale_revision),
    );
    assert!(
        matches!(replaced, Err(StoreError::Conflict)),
        "{replaced:?}"
    );
}

#[test]
fn pending_draft_review_is_scoped_and_rechecks_authorization() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);
    let base = scope(&task.owner);

    let mut others = vec![base.clone(), base.clone(), base.clone(), base.clone()];
    others[0].origin.server = "https://other.test".into();
    others[1].origin.account = "other@test".into();
    others[2].workspace_id = "workspace-2".into();
    others[3].runtime_id = "runtime-2".into();
    for other in others {
        let result = store.review_pending_draft(
            || Some(other.clone()),
            draft_command(&task, &submission, revision),
        );
        assert!(matches!(result, Err(StoreError::NotFound)), "{result:?}");
    }

    let mut invalid = base.clone();
    invalid.runtime_id.clear();
    let result = store.review_pending_draft(
        || Some(invalid.clone()),
        draft_command(&task, &submission, revision),
    );
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );

    let mut calls = 0;
    let result = store.review_pending_draft(
        || {
            calls += 1;
            (calls == 1).then(|| base.clone())
        },
        draft_command(&task, &submission, revision),
    );
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
    assert_eq!(calls, 2);

    let result = store.review_pending_draft(|| None, draft_command(&task, &submission, revision));
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
}

#[test]
fn pending_draft_review_rejects_corrupt_result() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let changed = store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET result=X'7b' WHERE task_key=?1",
            params![key],
        )
        .unwrap();
    assert_eq!(changed, 1);

    let result = store.review_pending_draft(
        || Some(scope(&task.owner)),
        draft_command(&task, &submission, revision),
    );
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
}

#[test]
fn pending_draft_review_decodes_attachment_manifest_without_opening_snapshot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);
    let entries = vec![files::Attachment {
        field: "report".into(),
        name: "report.html".into(),
        bytes: 12,
        digest: [7; 32],
    }];
    let raw = store::encode(&entries).unwrap();
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let snapshot = Uuid::new_v4().to_string();
    let changed = store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET attachments=?1, snapshot_id=?2 WHERE task_key=?3",
            params![raw, snapshot, key],
        )
        .unwrap();
    assert_eq!(changed, 1);
    assert!(!store.root.join(format!("snapshot-{snapshot}")).exists());

    let review = store
        .review_pending_draft(
            || Some(scope(&task.owner)),
            draft_command(&task, &submission, revision),
        )
        .unwrap();
    assert_eq!(
        review.attachments,
        vec![ReviewAttachment {
            field: "report".into(),
            name: "report.html".into(),
            bytes: 12,
        }]
    );

    let mut noncanonical = raw;
    noncanonical.push(b' ');
    let changed = store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET attachments=?1 WHERE task_key=?2",
            params![noncanonical, key],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let result = store.review_pending_draft(
        || Some(scope(&task.owner)),
        draft_command(&task, &submission, revision),
    );
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
}

#[test]
fn delivery_identity_returns_published_identity_without_writing() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let fixture = DirectFixture::new(&task.owner, "prompt-1", 0);
    let expected_source = fixture.source.clone();
    let schema = br#"[{"key":"pr","type":"link","required":true},
        {"key":"summary","type":"text","required":true}]"#;
    let turn = store
        .begin(
            &task,
            Some(schema),
            fixture.source.clone(),
            DeliveryVersion::unedited(0),
        )
        .unwrap();
    std::fs::write(
        turn.path().join("result.json"),
        br#"{"conclusion":"pass","note":"ready","fields":{"pr":"https://git.test/42","summary":"done"}}"#,
    )
    .unwrap();
    let revision = store.promote(turn, &fixture.finish()).unwrap();
    let live = SubmissionAuthority {
        task: task.clone(),
        source: fixture.source,
        output_schema: Some(schema.to_vec()),
        start_confirmed: true,
    };
    let submission = store
        .submit(
            SubmissionCommand {
                task: &task,
                expected: DeliveryVersion::unedited(revision),
                mode: SubmissionMode::Automatic,
                confirmation: None,
            },
            || Some(live.clone()),
            |_| panic!("a link is not a resource reference"),
            |_| panic!("a link has no local attachment"),
            |_| panic!("a pass has no proposed defect"),
            |_| SubmissionReply::Unknown,
        )
        .unwrap();

    // Only SELECT and reads are authorized; identity must not write.
    let selects = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&selects);
    store
        .connection()
        .unwrap()
        .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Select => {
                count.fetch_add(1, Ordering::Relaxed);
                Authorization::Allow
            }
            AuthAction::Read { .. } => Authorization::Allow,
            _ => Authorization::Deny,
        }));
    let changes = store.connection().unwrap().total_changes();
    let identity = store
        .delivery_identity(|| Some(scope(&task.owner)), &task.remote_task_id)
        .unwrap();
    assert!(selects.load(Ordering::Relaxed) > 0);
    assert_eq!(
        identity,
        Some(DeliveryIdentity {
            remote_task_id: task.remote_task_id.clone(),
            task: task.clone(),
            source: expected_source,
            output_schema: Some(schema.to_vec()),
            revision,
            edit_generation: 0,
            manual_only: false,
            missing_result: false,
            has_draft: true,
            submission: Some(submission),
        })
    );
    assert_eq!(store.connection().unwrap().total_changes(), changes);
}

#[test]
fn delivery_identity_handles_absence_invalid_ids_and_scope_changes() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let base = scope(&task.owner);

    assert_eq!(
        store
            .delivery_identity(|| Some(base.clone()), &task.remote_task_id)
            .unwrap(),
        None
    );
    assert!(matches!(
        store.delivery_identity(|| Some(base.clone()), ""),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.delivery_identity(|| None, &task.remote_task_id),
        Err(StoreError::InvalidClaim)
    ));

    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);
    let identity = store
        .delivery_identity(|| Some(base.clone()), &task.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(identity.revision, revision);
    assert_eq!(identity.submission, Some(submission));

    let mut others = vec![base.clone(), base.clone(), base.clone(), base.clone()];
    others[0].origin.server = "https://other.test".into();
    others[1].origin.account = "other@test".into();
    others[2].workspace_id = "workspace-2".into();
    others[3].runtime_id = "runtime-2".into();
    for other in others {
        // Another scope owns no rows for this task, so its absence is not an error
        // and never leaks the base scope's identity.
        assert_eq!(
            store
                .delivery_identity(|| Some(other.clone()), &task.remote_task_id)
                .unwrap(),
            None
        );
        // A row copied under another scope key still cannot claim a foreign owner.
        let other_key =
            store::scoped_task_key(&other.origin, &other.workspace_id, &other.runtime_id, &task.remote_task_id)
                .unwrap();
        let base_key = store::key(&task.owner, &task.remote_task_id).unwrap();
        store
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO deliveries (task_key, task, revision, source)
                 SELECT ?1, task, revision, source FROM deliveries WHERE task_key=?2",
                params![other_key, base_key],
            )
            .unwrap();
        let result = store.delivery_identity(|| Some(other.clone()), &task.remote_task_id);
        assert!(matches!(result, Err(StoreError::NotFound)), "{result:?}");
    }

    let mut calls = 0;
    let result = store.delivery_identity(
        || {
            calls += 1;
            (calls == 1).then(|| base.clone())
        },
        &task.remote_task_id,
    );
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
    assert_eq!(calls, 2);

    let mut switched = base.clone();
    switched.runtime_id = "runtime-2".into();
    let mut scopes = [base.clone(), switched].into_iter();
    let result = store.delivery_identity(|| scopes.next(), &task.remote_task_id);
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );

    // A stored task whose owner disagrees with the scope projection is not visible.
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let mut foreign = task.clone();
    foreign.owner.workspace_id = "workspace-2".into();
    let changed = store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET task=?1 WHERE task_key=?2",
            params![store::encode(&foreign).unwrap(), key],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let result = store.delivery_identity(|| Some(base.clone()), &task.remote_task_id);
    assert!(matches!(result, Err(StoreError::NotFound)), "{result:?}");

    // An operation without its delivery row is corruption, not absence.
    let changed = store
        .connection()
        .unwrap()
        .execute("DELETE FROM deliveries WHERE task_key=?1", [&key])
        .unwrap();
    assert_eq!(changed, 1);
    let result = store.delivery_identity(|| Some(base.clone()), &task.remote_task_id);
    assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
}

#[test]
fn delivery_identity_ignores_result_and_attachment_payloads() {
    let sql = crate::multica_delivery::local::DELIVERY_IDENTITY_SQL;
    assert!(sql.contains("source, result IS NOT NULL AS has_draft,"));
    assert!(!sql.contains("source, result,"));
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let columns = store
        .connection()
        .unwrap()
        .prepare(sql)
        .unwrap()
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(columns.iter().any(|name| name == "has_draft"));
    assert!(!columns.iter().any(|name| name == "result"));
    let (submission, revision) = submit_pass(&store, &task, SubmissionReply::Unknown);
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let snapshot = Uuid::new_v4().to_string();
    let attachments = vec![0xff_u8; 1_000_000];
    // Oversized/invalid payloads prove identity only asks whether a draft exists
    // and never parses or copies the result/attachment bodies.
    let invalid_result = vec![0xff_u8; 300_000];
    let changed = store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET result=?1, attachments=?2, snapshot_id=?3 WHERE task_key=?4",
            params![invalid_result, attachments, snapshot, key],
        )
        .unwrap();
    assert_eq!(changed, 1);
    assert!(!store.root.join(format!("snapshot-{snapshot}")).exists());

    let identity = store
        .delivery_identity(|| Some(scope(&task.owner)), &task.remote_task_id)
        .unwrap_or_else(|error| panic!("identity must not materialize the result: {error:?}"))
        .unwrap();
    assert!(identity.has_draft);
    assert_eq!(identity.revision, revision);
    assert_eq!(identity.submission, Some(submission));
}
