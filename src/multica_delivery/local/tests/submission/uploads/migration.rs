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

// v4 (28836cfa8) had an upload ledger but no proof column. Keep the ledger in place.
const RESTORE_V4: &str = "
    CREATE TEMP TABLE prior AS
        SELECT task_key,scope,remote_task_id,operation_id,revision,mode,step_field,state,updated_at
        FROM delivery_operations;
    DROP TABLE delivery_operations;
    CREATE TABLE delivery_operations (
        task_key BLOB PRIMARY KEY NOT NULL,
        scope BLOB NOT NULL,
        remote_task_id TEXT NOT NULL,
        operation_id TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK(revision > 0),
        mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
        step_field TEXT CHECK(step_field IS NULL OR length(step_field) > 0),
        state TEXT NOT NULL CHECK(state IN ('intent','ready','not_sent','accepted','rejected','unknown')),
        updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
        category TEXT GENERATED ALWAYS AS (CASE
            WHEN state IN ('intent','unknown') THEN 'verify'
            WHEN state IN ('not_sent','rejected') THEN 'revise'
            WHEN state = 'ready' THEN 'continue'
        END) VIRTUAL,
        CHECK(state != 'ready' OR step_field IS NOT NULL),
        CHECK(state != 'accepted' OR step_field IS NULL)
    ) STRICT;
    CREATE INDEX delivery_operations_pending ON delivery_operations
        (scope, category, updated_at DESC, task_key DESC);
    INSERT INTO delivery_operations
        (task_key,scope,remote_task_id,operation_id,revision,mode,step_field,state,updated_at)
        SELECT * FROM prior;
    DROP TABLE prior;
    PRAGMA user_version=4;";

// v5 (08d67fcb5) already had the current operations, proofs and upload ledger.
const RESTORE_V5: &str = "PRAGMA user_version=5;";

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
    check_conclusion_upgrade(RESTORE_V3);
}

#[test]
fn v4_upgrade_keeps_all_conclusion_states_pending_evidence_and_the_published_snapshot() {
    check_conclusion_upgrade(RESTORE_V4);
}

fn check_conclusion_upgrade(restore: &str) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let contents = b"published before upgrade";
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
    restore_pre_v6(&store, restore);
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
    assert_eq!(stats, (MIGRATED_VERSION, contents.len()));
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

fn pause_report(
    store: &DeliveryStore,
    task: &DeliveryTask,
    contents: &[u8],
) -> (SubmissionAuthority, Submission, Uuid) {
    let (live, revision) = publish_report(store, task, 0, 0, contents);
    let id = Uuid::new_v4();
    let valid = Cell::new(true);
    let ready = store
        .submit(
            command(task, revision, Automatic),
            || valid.get().then(|| live.clone()),
            never_verify,
            |request| {
                let reply = consume(request, contents, id);
                valid.set(false);
                reply
            },
            never_send,
        )
        .unwrap();
    assert_eq!(ready.state, SubmissionState::Ready);
    assert_eq!(ready.revision, revision);
    assert_eq!(ready.step, upload_step("report"));
    (live, ready, id)
}

fn report_facts(
    store: &DeliveryStore,
    contents: &[u8],
) -> (u32, Option<[u8; blake3::OUT_LEN]>, String) {
    assert_eq!(receipts(store), 1);
    store
        .connection()
        .unwrap()
        .query_row(
            "SELECT user_version, o.ready_proof, u.attachment_id
             FROM delivery_operations o JOIN delivery_uploads u
               ON u.task_key=o.task_key AND u.field=o.step_field AND u.revision=o.revision
             CROSS JOIN pragma_user_version
             WHERE u.name='report.html' AND u.bytes=?1 AND u.digest=?2",
            rusqlite::params![contents.len(), blake3::hash(contents).as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

#[test]
fn v4_ready_preserves_the_receipt_for_verification_without_reconstructing_authority() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let contents = b"confirmed in v4";
    let (live, ready, id) = pause_report(&store, &task, contents);
    let revision = ready.revision;
    let timestamp = updated_at(&store, &task);
    let scope = || {
        Some(PendingScope {
            origin: task.owner.origin.clone(),
            workspace_id: task.owner.workspace_id.clone(),
            runtime_id: task.owner.runtime_id.clone(),
        })
    };
    let assert_listed = |db: &DeliveryStore, category| {
        let page = db.pending_submissions(scope, category, None).unwrap();
        assert!(page.next_cursor.is_none());
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.remote_task_id, task.remote_task_id);
        assert_eq!(item.submission.as_ref().unwrap(), &ready);
        assert_eq!(item.updated_at, timestamp);
    };
    let lock = blobs(&store)
        .into_iter()
        .find(|p| p.ends_with(files::EXECUTION_LOCK))
        .unwrap();
    let saved = tmp.path().join("saved-lock");
    fs::rename(&lock, &saved).unwrap();
    restore_pre_v6(&store, RESTORE_V4);
    assert_listed(&store, Continue);
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let assert_preserved = || {
        assert_eq!(record(&reopened, &task).submission.as_ref(), Some(&ready));
        assert_eq!(
            report_facts(&reopened, contents),
            (MIGRATED_VERSION, None, id.to_string())
        );
        assert_listed(&reopened, Verify);
        for category in [Continue, Revise] {
            let page = reopened.pending_submissions(scope, category, None).unwrap();
            assert!(page.items.is_empty() && page.next_cursor.is_none());
        }
    };
    assert_preserved();
    assert_eq!(observe(&reopened, &live, revision), ready);
    let assert_denied = || {
        let result = reopened.resume_ready(
            ResumeReadyCommand {
                task: &task,
                expected_revision: revision,
                operation_id: ready.operation_id,
                expected_field: "report",
            },
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_send,
        );
        assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
        assert_preserved();
    };
    assert_denied();
    assert!(!lock.try_exists().unwrap());
    // Even with a usable lock, a missing proof cannot be inferred from today's receipts.
    fs::rename(saved, lock).unwrap();
    assert_denied();
}

#[test]
fn v5_upgrade_never_infers_confirmation_from_a_published_proposal() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let proposal = br#"{"conclusion":"fail","reason":"mismatch","defects":[
        {"title":"wrong total","severity":"major","found_stage":"test"}
    ]}"#;
    let (live, revision) = publish(&store, &task, None, proposal);
    restore_pre_v6(&store, RESTORE_V5);
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let review = reopened
        .review_defects(&task, revision, || Some(live.clone()))
        .unwrap();
    assert_eq!(
        review.record.draft,
        Some(parse_delivery_v1(proposal).unwrap())
    );
    assert_eq!(review.record.source, live.source);
    assert_eq!(review.ticket.revision(), revision);
    assert_eq!(review.ticket.generation(), 0);
    assert!(!review.ticket.is_confirmed());
    assert_unsupported(&reopened, &live, revision);
}

#[test]
fn v5_ready_preserves_the_original_proof_and_can_finish_without_another_upload() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let contents = b"confirmed in v5";
    let (live, ready, id) = pause_report(&store, &task, contents);
    let revision = ready.revision;
    restore_pre_v6(&store, RESTORE_V5);
    let (version, proof, attachment) = report_facts(&store, contents);
    assert_eq!(version, 5);
    assert!(proof.is_some());
    assert_eq!(attachment, id.to_string());
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_eq!(
        report_facts(&reopened, contents),
        (MIGRATED_VERSION, proof, attachment)
    );
    assert_eq!(observe(&reopened, &live, revision), ready);
    let verified = Cell::new(false);
    let mut sent = None;
    let completed = reopened
        .resume_ready(
            ResumeReadyCommand {
                task: &task,
                expected_revision: revision,
                operation_id: ready.operation_id,
                expected_field: "report",
            },
            || Some(live.clone()),
            |request| {
                let refs = [ResourceRef::Attachment(id)];
                assert_eq!(request.references, &std::collections::BTreeSet::from(refs));
                verified.set(true);
                Ok(evidence(&task, revision, &refs))
            },
            never_upload,
            |request| {
                assert!(verified.get());
                sent = Some(request.operation_id);
                assert_eq!(
                    request.delivery.fields().unwrap()["report"],
                    FieldValue::Text(id.to_string())
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(sent, Some(ready.operation_id));
    assert_eq!(
        completed,
        Submission {
            state: Accepted,
            step: SubmissionStep::Conclusion,
            ..ready
        }
    );
    assert_eq!(receipts(&reopened), 1);
}
