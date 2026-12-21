use super::*;
use PendingCategory::{Continue, Revise, Verify};
use SubmissionState::{Accepted, Intent, NotSent, Rejected, Unknown};

// Restore the v3 DDL from ab405d636, carrying over only real conclusion operations.
const RESTORE_V3: &str = "
    CREATE TEMP TABLE prior AS
        SELECT task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at
        FROM delivery_operations;
    DROP TABLE delivery_uploads;
    DROP TABLE delivery_operations;
    CREATE TABLE delivery_operations (
        task_key BLOB PRIMARY KEY NOT NULL,
        scope BLOB NOT NULL,
        remote_task_id TEXT NOT NULL,
        operation_id TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK(revision > 0),
        mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
        state TEXT NOT NULL CHECK(state IN ('intent','not_sent','accepted','rejected','unknown')),
        updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
        category TEXT GENERATED ALWAYS AS (CASE
            WHEN state IN ('intent','unknown') THEN 'verify'
            WHEN state IN ('not_sent','rejected') THEN 'revise'
        END) VIRTUAL
    ) STRICT;
    CREATE INDEX delivery_operations_pending ON delivery_operations
        (scope, category, updated_at DESC, task_key DESC);
    INSERT INTO delivery_operations
        (task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at)
        SELECT * FROM prior;
    DROP TABLE prior;
    PRAGMA user_version=3;";

fn updated_at(store: &DeliveryStore, task: &DeliveryTask) -> i64 {
    store
        .connection()
        .unwrap()
        .query_row(
            "SELECT updated_at FROM delivery_operations WHERE remote_task_id=?1",
            [&task.remote_task_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn v3_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let contents = b"published in v3";
    let (report, version) = publish_report(&store, &task, 0, 0, contents);
    let original = record(&store, &task);
    let mut history = Vec::new();
    for (state, mode, category) in [
        (Intent, Automatic, Some(Verify)),
        (NotSent, Explicit, Some(Revise)),
        (Accepted, Automatic, None),
        (Rejected, Automatic, Some(Revise)),
        (Unknown, Explicit, Some(Verify)),
    ] {
        let mut other = task.clone();
        other.remote_task_id = format!("legacy-{state:?}");
        let (live, revision) = publish(&store, &other, None, PASS);
        let veto = veto_next_commit(&store, false);
        let mut sent = None;
        let result = store.submit(
            command(&other, revision, mode),
            || {
                (state != NotSent || record(&peer, &other).submission.is_none())
                    .then(|| live.clone())
            },
            never_verify,
            never_upload,
            |request| {
                sent = Some(request.operation_id);
                match state {
                    Intent => {
                        // Simulate a lost receipt commit, leaving the original durable intent.
                        veto.store(true, Ordering::SeqCst);
                        SubmissionReply::Accepted
                    }
                    Accepted => SubmissionReply::Accepted,
                    Rejected => SubmissionReply::Rejected,
                    Unknown => SubmissionReply::Unknown,
                    _ => panic!("unexpected transmission for {state:?}"),
                }
            },
        );
        let op = record(&peer, &other).submission.unwrap();
        if state == Intent {
            assert!(matches!(result, Err(StoreError::Sqlite(_))));
            assert!(!veto.load(Ordering::SeqCst));
        } else {
            assert_eq!(result.unwrap(), op);
        }
        assert_eq!(sent, (state != NotSent).then_some(op.operation_id));
        assert_eq!((op.state, op.revision, op.mode), (state, revision, mode));
        assert_eq!(op.step, SubmissionStep::Conclusion);
        history.push((live, op, category, updated_at(&peer, &other)));
    }
    drop(peer);
    store
        .connection()
        .unwrap()
        .execute_batch(RESTORE_V3)
        .unwrap();
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let stats: (u32, usize) = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT user_version,used FROM pragma_user_version,quota",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(stats, (4, contents.len()));
    assert_eq!(receipts(&reopened), 0);
    let detail = record(&reopened, &task);
    assert_eq!(detail.revision, version);
    assert_eq!(detail.source, report.source);
    assert_eq!(detail.draft, original.draft);
    assert_eq!(detail.submission, None);
    let file = reopened
        .open_attachment(&task.owner, &task.remote_task_id, version, "report")
        .unwrap();
    assert_eq!(io::read_to_string(file).unwrap().as_bytes(), contents);
    for (live, op, _, timestamp) in &history {
        let detail = record(&reopened, &live.task);
        assert_eq!(detail.draft, Some(parse_delivery_v1(PASS).unwrap()));
        assert_eq!(detail.submission.as_ref(), Some(op));
        assert_eq!(updated_at(&reopened, &live.task), *timestamp);
        assert_eq!(observe(&reopened, live, op.revision), *op);
    }
    let scope = PendingScope {
        origin: task.owner.origin.clone(),
        workspace_id: task.owner.workspace_id.clone(),
        runtime_id: task.owner.runtime_id.clone(),
    };
    for category in [Verify, Revise, Continue] {
        let page = reopened
            .pending_submissions(|| Some(scope.clone()), category, None)
            .unwrap();
        assert!(page.next_cursor.is_none());
        let mut expected: std::collections::BTreeMap<_, _> = history
            .iter()
            .filter(|(_, _, c, _)| *c == Some(category))
            .map(|(live, op, _, time)| (live.task.remote_task_id.as_str(), (op, *time)))
            .collect();
        for item in page.items {
            let (op, time) = expected.remove(item.remote_task_id.as_str()).unwrap();
            assert_eq!(
                (item.submission.unwrap(), item.updated_at),
                (op.clone(), time)
            );
        }
        assert!(expected.is_empty());
    }
    assert_report_uploaded(&reopened, &report, version, contents);
}
