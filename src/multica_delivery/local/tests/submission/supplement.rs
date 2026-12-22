use super::*;
use StoreError::{Conflict, InvalidClaim};

mod content;

fn missing(
    store: &DeliveryStore,
    task: &DeliveryTask,
    schema: Option<&[u8]>,
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, schema, f.source.clone(), unedited(0))
        .unwrap();
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, schema), revision)
}

fn request(task: &DeliveryTask, revision: u64) -> EditCommand<'_> {
    EditCommand {
        task,
        expected_revision: revision,
        expected_edit_generation: 0,
    }
}

#[track_caller]
fn review(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) -> SupplementReview {
    store
        .review_supplement(request(&live.task, revision), || Some(live.clone()))
        .unwrap()
}

fn pass(note: &str) -> Delivery {
    Delivery::Pass {
        fields: Default::default(),
        note: Some(note.into()),
    }
}

#[track_caller]
fn assert_missing(row: &DeliveryRecord, live: &SubmissionAuthority, revision: u64) {
    assert_eq!(row.task, live.task);
    assert_eq!(row.output_schema, live.output_schema);
    assert_eq!(row.source, live.source);
    assert_eq!(row.version(), unedited(revision));
    assert!(row.has_missing_result() && row.draft.is_none());
    assert!(!row.manual_only && !row.is_editing() && row.submission.is_none());
}

#[test]
fn review_neither_occupies_the_turn_nor_supplies_a_default_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, Some(b"[ ]"));
    store
        .connection()
        .unwrap()
        .pragma_update(None, "query_only", true)
        .unwrap();
    for _ in 0..2 {
        let view = review(&store, &live, revision);
        assert_missing(&view.record, &live, revision);
    }
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_missing(&record(&reopened, &task), &live, revision);
    assert!(!has_operation(&reopened));
}

#[test]
fn only_an_exact_confirmed_missing_version_is_eligible() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let claim = || Some(authority(&task, &f, None));
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    write_result(&turn, PASS);
    assert!(matches!(
        store.review_supplement(request(&task, turn.revision()), claim),
        Err(Conflict)
    ));
    let published = store.promote(turn, &f.finish()).unwrap();
    assert!(matches!(
        store.review_supplement(request(&task, published), claim),
        Err(Conflict)
    ));

    let mut empty = task.clone();
    empty.remote_task_id.push_str("-empty");
    let (live, revision) = missing(&store, &empty, None);
    for (expected_revision, expected_edit_generation) in [(revision - 1, 0), (revision, 2)] {
        let cmd = EditCommand {
            task: &empty,
            expected_revision,
            expected_edit_generation,
        };
        assert!(matches!(
            store.review_supplement(cmd, || Some(live.clone())),
            Err(Conflict)
        ));
    }
    // Strip only the terminal marker. After v9 migration even identical empty bytes
    // at the same version must not be interpreted as confirmed absence.
    let ticket = review(&store, &live, revision).ticket;
    restore_legacy(&store, 9);
    drop(store);
    let reopened = reopen_upgraded(&paths, 0);
    let old = record(&reopened, &empty);
    assert!(old.draft.is_none() && !old.has_missing_result());
    let claim = || Some(live.clone());
    assert!(matches!(
        reopened.review_supplement(request(&empty, revision), claim),
        Err(Conflict)
    ));
    assert!(matches!(
        reopened.save_supplement(&ticket, pass("late"), claim),
        Err(Conflict)
    ));
}

#[test]
fn review_and_save_require_live_start_exact_task_source_and_raw_schema() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, Some(b"[ ]"));
    let ticket = review(&store, &live, revision).ticket;
    let cmd = || request(&task, revision);
    let mut once = Some(live.clone());
    assert!(matches!(
        store.review_supplement(cmd(), || once.take()),
        Err(InvalidClaim)
    ));
    let denied = |wrong: Option<SubmissionAuthority>| {
        assert!(matches!(
            store.review_supplement(cmd(), || wrong.clone()),
            Err(InvalidClaim)
        ));
        assert!(matches!(
            store.save_supplement(&ticket, pass("denied"), || wrong.clone()),
            Err(InvalidClaim)
        ));
    };
    denied(None);
    let mut unconfirmed = live.clone();
    unconfirmed.start_confirmed = false;
    denied(Some(unconfirmed));
    for schema in [None, Some(b"[]".to_vec())] {
        let mut wrong = live.clone();
        wrong.output_schema = schema;
        denied(Some(wrong));
    }
    for (prompt, attempt) in [("prompt-1", 1), ("prompt-2", 0)] {
        let mut wrong = live.clone();
        wrong.source = DirectFixture::new(&task.owner, prompt, attempt).source;
        denied(Some(wrong));
    }
    let changes: [fn(&mut DeliveryTask); 13] = [
        |t| t.owner.origin.server = "https://other.test".into(),
        |t| t.owner.origin.account.push('2'),
        |t| t.owner.workspace_id.push('2'),
        |t| t.owner.runtime_id.push('2'),
        |t| t.owner.agent_id.push('2'),
        |t| t.owner.issue_id = Some("issue-2".into()),
        |t| t.owner.project_id.push('2'),
        |t| t.owner.task_uuid = ID.into(),
        |t| t.owner.run_uuid = ID.into(),
        |t| t.remote_task_id.push('2'),
        |t| t.flow_run_id.push('2'),
        |t| t.flow_node_id.push('2'),
        |t| t.flow_round += 1,
    ];
    for change in changes {
        let mut wrong = live.clone();
        change(&mut wrong.task);
        assert!(matches!(
            store.review_supplement(request(&wrong.task, revision), || Some(live.clone())),
            Err(InvalidClaim)
        ));
        denied(Some(wrong));
    }
    assert_missing(&record(&store, &task), &live, revision);
}

#[test]
fn a_ticket_cannot_follow_its_database_to_another_root() {
    let (_tmp, mut paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let ticket = review(&store, &live, revision).ticket;
    drop(store);
    let other = paths.user_gold_band_root.with_file_name("other-home");
    fs::rename(&paths.user_gold_band_root, &other).unwrap();
    paths.user_gold_band_root = other;
    let peer = DeliveryStore::open(&paths).unwrap();
    assert!(matches!(
        peer.save_supplement(&ticket, pass("foreign"), || Some(live.clone())),
        Err(StoreError::InvalidSource)
    ));
    assert_missing(&review(&peer, &live, revision).record, &live, revision);
}

#[test]
fn save_uses_the_ticket_not_the_display_copy_and_leaves_an_editable_manual_pass() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, Some(b"[ ]"));
    let claim = || Some(live.clone());
    let mut view = review(&store, &live, revision);
    view.record.task.flow_round += 1;
    view.record.source = DirectFixture::new(&task.owner, "other", 0).source;
    view.record.output_schema = Some(REPORT_SCHEMA.to_vec());
    view.record.revision += 1;
    view.record.edit_generation = 2;
    view.record.draft = Some(pass("display only"));
    // Not even a temporary snapshot or send intent may be necessary for this save.
    store
        .connection()
        .unwrap()
        .authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Insert {
                table_name: "delivery_resources" | "delivery_operations",
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }));
    let saved = store
        .save_supplement(&view.ticket, pass("manual"), claim)
        .unwrap();
    assert_eq!(
        saved,
        DeliveryVersion {
            revision: revision + 1,
            edit_generation: 2
        }
    );
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let after = record(&reopened, &task);
    assert_eq!(after.version(), saved);
    assert_eq!(after.task, task);
    assert_eq!(after.source, live.source);
    assert_eq!(after.output_schema, live.output_schema);
    assert_eq!(after.draft, Some(pass("manual")));
    assert!(!after.has_missing_result() && after.manual_only && !after.is_editing());
    assert!(after.submission.is_none() && !has_operation(&reopened));
    let local_only: bool = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT attachments IS ?1 AND snapshot_id IS NULL AND attachment_bytes=0
             AND (SELECT used FROM quota)=0 AND NOT EXISTS(SELECT 1 FROM delivery_resources)
             AND confirmation_generation=0 AND defects_confirmed=0 AND revision_proof IS NOT NULL
         FROM deliveries",
            [b"[]".as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(local_only);
    assert!(matches!(
        assert_denied(&reopened, &task, saved, Some(&live)),
        StoreError::ManualSubmissionRequired
    ));
    let edit = reopened
        .take_over_edit(
            EditCommand {
                task: &task,
                expected_revision: saved.revision,
                expected_edit_generation: saved.edit_generation,
            },
            claim,
        )
        .unwrap();
    assert!(edit.record.is_editing() && edit.attachments.is_empty());
    assert_eq!(edit.record.draft, after.draft);
    assert_eq!(edit.ticket.generation(), 3);
    assert_eq!(reopened.discard_edit(&edit.ticket, claim).unwrap(), 4);
}

#[test]
fn two_reviews_have_one_winner_and_neither_old_ticket_can_overwrite_it() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let first = review(&store, &live, revision).ticket;
    let second = review(&peer, &live, revision).ticket;
    let claim = || Some(live.clone());
    let (saved, late) = race_for_writer(
        &store,
        &peer,
        || store.save_supplement(&first, pass("winner"), claim),
        || peer.save_supplement(&second, pass("late"), claim),
    );
    let winner = saved.unwrap();
    assert!(matches!(late, Err(Conflict)), "{late:?}");
    assert!(matches!(
        store.save_supplement(&first, pass("again"), claim),
        Err(Conflict)
    ));
    let current = record(&peer, &task);
    assert_eq!(current.version(), winner);
    assert_eq!(current.draft, Some(pass("winner")));
}

#[test]
fn a_retry_and_a_supplement_fence_each_other_at_the_writer() {
    for retry_first in [true, false] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = missing(&store, &task, None);
        let ticket = review(&store, &live, revision).ticket;
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        let begin = || {
            peer.begin(&task, None, retry.source.clone(), unedited(revision))
                .map(|turn| turn.revision())
        };
        let save = || store.save_supplement(&ticket, pass("manual"), || Some(live.clone()));
        if retry_first {
            let (next, late) = race_for_writer(&peer, &store, begin, save);
            assert!(matches!(late, Err(Conflict)), "{late:?}");
            let current = record(&store, &task);
            assert_eq!(current.version(), unedited(next.unwrap()));
            assert_eq!(current.source, retry.source);
            assert!(current.draft.is_none() && !current.has_missing_result());
        } else {
            let (saved, late) = race_for_writer(&store, &peer, save, begin);
            assert!(matches!(late, Err(Conflict)), "{late:?}");
            let current = record(&peer, &task);
            assert_eq!(current.version(), saved.unwrap());
            assert_eq!(current.draft, Some(pass("manual")));
        }
    }
}

#[test]
fn losing_authority_after_preflight_preserves_the_terminal_fact() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let ticket = review(&store, &live, revision).ticket;
    let valid = AtomicBool::new(true);
    let checked = AtomicBool::new(false);
    let (_, late) = race_for_writer(
        &peer,
        &store,
        || {
            assert!(checked.swap(false, Ordering::SeqCst));
            valid.store(false, Ordering::SeqCst);
        },
        || {
            store.save_supplement(&ticket, pass("late"), || {
                checked.store(true, Ordering::SeqCst);
                valid.load(Ordering::SeqCst).then(|| live.clone())
            })
        },
    );
    assert!(checked.load(Ordering::SeqCst));
    assert!(matches!(late, Err(InvalidClaim)), "{late:?}");
    assert_missing(&record(&peer, &task), &live, revision);
}

#[test]
fn the_writer_matches_the_original_binding_even_if_the_key_and_counters_are_unchanged() {
    let changes: [fn(&mut SubmissionAuthority); 4] = [
        |a| a.task.flow_round += 1,
        |a| a.source = DirectFixture::new(&a.task.owner, "other", 0).source,
        |a| a.output_schema = Some(b"[]".to_vec()),
        |a| a.output_schema = None,
    ];
    for change in changes {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = missing(&store, &task, Some(b"[ ]"));
        let ticket = review(&store, &live, revision).ticket;
        let mut changed = live.clone();
        change(&mut changed);
        let (_, late) = race_for_writer(
            &peer,
            &store,
            || {
                let rows = peer
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE deliveries SET task=?1, source=?2, output_schema=?3",
                        params![
                            store::encode(&changed.task).unwrap(),
                            store::encode(&changed.source).unwrap(),
                            changed.output_schema
                        ],
                    )
                    .unwrap();
                assert_eq!(rows, 1);
            },
            || store.save_supplement(&ticket, pass("late"), || Some(live.clone())),
        );
        assert!(matches!(late, Err(Conflict)), "{late:?}");
        assert_missing(&record(&store, &task), &changed, revision);
    }
}

#[test]
fn neither_an_operation_nor_a_prior_creation_can_be_erased_by_a_supplement() {
    for operation in [true, false] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = missing(&store, &task, None);
        let ticket = review(&store, &live, revision).ticket;
        let claim = || Some(live.clone());
        // Isolate the two guards: inject just one contradictory fact after preflight.
        let (_, late) = race_for_writer(
            &peer,
            &store,
            || {
                let db = peer.connection().unwrap();
                let rows = if operation {
                    let scope =
                        crate::multica_delivery::local::submission::operation_scope(&task.owner)
                            .unwrap();
                    db.execute(
                        "INSERT INTO delivery_operations(task_key,scope,remote_task_id,operation_id,
                             revision,mode,state,updated_at)
                         SELECT task_key,?1,?2,?3,revision,'explicit','rejected',0 FROM deliveries",
                        params![scope, task.remote_task_id, ID],
                    )
                } else {
                    db.execute(
                        "INSERT INTO delivery_defects(task_key,origin_revision,ordinal,defect_id)
                         SELECT task_key,revision-1,0,?1 FROM deliveries",
                        [ID],
                    )
                };
                assert_eq!(rows.unwrap(), 1);
            },
            || store.save_supplement(&ticket, pass("late"), claim),
        );
        assert!(matches!(late, Err(Conflict)), "{late:?}");
        // A different round shares the key, but must not learn about the bad row.
        let mut other = live.clone();
        other.task.flow_round += 1;
        assert!(matches!(
            store.review_supplement(request(&other.task, revision), || Some(other.clone())),
            Err(InvalidClaim)
        ));
        let reviewed = store.review_supplement(request(&task, revision), claim);
        assert!(
            matches!(reviewed, Err(StoreError::Corrupt)),
            "operation={operation}, review={reviewed:?}"
        );
        let intact: bool = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT revision=?1 AND missing_result=1 AND result IS NULL AND edit_generation=0
             AND manual_only=0 AND revision_proof IS NULL AND attachments IS NULL FROM deliveries",
                [revision],
                |row| row.get(0),
            )
            .unwrap();
        assert!(intact);
        assert_eq!(has_operation(&store), operation);
        if !operation {
            creation::assert_receipts(
                &store,
                &task,
                revision - 1,
                &[uuid::Uuid::parse_str(ID).unwrap()],
            );
        }
    }
}

#[test]
fn failed_commit_and_revision_exhaustion_leave_a_reopenable_missing_result() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = missing(&store, &task, None);
    let claim = || Some(live.clone());
    let ticket = review(&store, &live, revision).ticket;
    let veto = veto_next_commit(&store, true);
    assert!(matches!(
        store.save_supplement(&ticket, pass("aborted"), claim),
        Err(StoreError::Sqlite(_))
    ));
    assert!(!veto.load(Ordering::SeqCst));
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_missing(&review(&reopened, &live, revision).record, &live, revision);
    assert_eq!(
        reopened
            .connection()
            .unwrap()
            .execute("UPDATE deliveries SET revision=?1", [i64::MAX])
            .unwrap(),
        1
    );
    let max = i64::MAX as u64;
    let exhausted = review(&reopened, &live, max).ticket;
    assert!(matches!(
        reopened.save_supplement(&exhausted, pass("overflow"), claim),
        Err(Conflict)
    ));
    assert_missing(&record(&reopened, &task), &live, max);
}
