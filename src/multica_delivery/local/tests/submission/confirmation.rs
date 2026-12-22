use super::*;
use crate::multica_delivery::{DefectSeverity, DeliveryError, MAX_NEW_DEFECTS};
use StoreError::{Conflict, Corrupt, InvalidClaim, UnsupportedSubmission};
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

const PROPOSAL: &[u8] = br#"{"conclusion":"fail","reason":"mismatch","defects":[
    {"title":"wrong total","severity":"major","found_stage":"test"}]}"#;
const OTHER: &[u8] = br#"{"conclusion":"fail","reason":"mismatch","defects":[
    {"title":"wrong currency","severity":"major","found_stage":"test"}]}"#;

#[track_caller]
fn review(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) -> DefectReview {
    store
        .review_defects(&live.task, revision, || Some(live.clone()))
        .unwrap()
}

#[track_caller]
fn assert_ticket(ticket: &DefectReviewTicket, revision: u64, generation: u64, confirmed: bool) {
    assert_eq!(ticket.revision(), revision);
    assert_eq!(ticket.generation(), generation);
    assert_eq!(ticket.is_confirmed(), confirmed);
}

fn separate_roots(
    paths: &GoldBandPaths,
    task: &DeliveryTask,
) -> (DeliveryStore, DeliveryStore, SubmissionAuthority, u64) {
    let mut other = paths.clone();
    other.user_gold_band_root = paths.user_gold_band_root.with_file_name("second-home");
    let a = DeliveryStore::open(paths).unwrap();
    let b = DeliveryStore::open(&other).unwrap();
    let (live, revision) = publish(&a, task, None, PROPOSAL);
    let (_, other_revision) = publish(&b, task, None, OTHER);
    assert_eq!(revision, other_revision);
    assert_ne!(record(&a, task).draft, record(&b, task).draft);
    (a, b, live, revision)
}

#[test]
fn a_review_ticket_cannot_confirm_a_different_store_root_with_the_same_task_and_revision() {
    let (_tmp, paths, task) = setup();
    let (a, b, live, revision) = separate_roots(&paths, &task);
    let first = review(&a, &live, revision).ticket;
    let second = review(&b, &live, revision).ticket;
    assert_ticket(&first, revision, 0, false);
    assert_ticket(&second, revision, 0, false);
    drop(a);

    let result = b.confirm_defects(&first, || Some(live.clone()));
    assert!(
        result.is_err(),
        "confirmed a different root's draft: {result:?}"
    );
    assert_eq!(review(&b, &live, revision).ticket, second);
    let reopened = DeliveryStore::open(&paths).unwrap();
    let confirmed = reopened
        .confirm_defects(&first, || Some(live.clone()))
        .unwrap();
    assert_ticket(&confirmed, revision, 1, true);
    assert_eq!(review(&reopened, &live, revision).ticket, confirmed);
}

#[test]
fn a_review_ticket_cannot_revoke_a_different_store_root_with_the_same_task_and_revision() {
    let (_tmp, paths, task) = setup();
    let (a, b, live, revision) = separate_roots(&paths, &task);
    let [first, second] = [&a, &b].map(|store| {
        let ticket = review(store, &live, revision).ticket;
        let confirmed = store
            .confirm_defects(&ticket, || Some(live.clone()))
            .unwrap();
        assert_ticket(&confirmed, revision, 1, true);
        confirmed
    });
    let result = b.revoke_defect_confirmation(&first, || Some(live.clone()));
    assert!(
        result.is_err(),
        "revoked a different root's approval: {result:?}"
    );
    assert_eq!(review(&a, &live, revision).ticket, first);
    assert_eq!(review(&b, &live, revision).ticket, second);
    let revoked = b
        .revoke_defect_confirmation(&second, || Some(live.clone()))
        .unwrap();
    assert_ticket(&revoked, revision, 2, false);
    assert_eq!(review(&b, &live, revision).ticket, revoked);
}

#[test]
fn review_preserves_the_complete_batch_and_only_needs_frozen_metadata() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let schema = br#"[{"key":"file","type":"file"},{"key":"supplied","type":"file"},
        {"key":"existing","type":"file"},{"key":"copy","type":"file"},
        {"key":"link","type":"file"},{"key":"text","type":"text"}]"#;
    let set = offer(&store, &task);
    let body = json!({"conclusion":"fail","reason":"mismatch","note":"compare","bug_ids":[ID],
        "fields":{"file":{"file":"local.bin"},"supplied":{"material_id":set.files.attachments[0].field},
            "existing":ID,"copy":ID.to_ascii_uppercase(),"link":"https://example.test/report",
            "text":"c07200b9-83bb-414e-aedf-36b7f97af591"},
        "defects":[{"title":"total","severity":"minor","found_stage":"regression"},
                   {"title":"total","severity":"blocker","found_stage":"dev"}]
    }).to_string();
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), unedited(0))
        .unwrap()
        .with_materials(set)
        .unwrap();
    let contents = b"local\0file";
    fs::write(turn.path().join("files/local.bin"), contents).unwrap();
    write_result(&turn, body.as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let live = authority(&task, &f, Some(schema));
    let snapshot: String = store
        .connection()
        .unwrap()
        .query_row("SELECT snapshot_id FROM deliveries", [], |row| row.get(0))
        .unwrap();
    let dir = store.root.join(format!("snapshot-{snapshot}"));
    // Make both blobs inaccessible while leaving the published metadata untouched.
    let offline = tmp.path().join("offline");
    fs::rename(&dir, &offline).unwrap();
    let preview = review(&store, &live, revision);
    assert!(!dir.try_exists().unwrap());
    fs::rename(&offline, &dir).unwrap();

    assert_eq!(preview.record.task, task);
    assert_eq!(preview.record.source, f.source);
    assert_eq!(preview.record.output_schema, live.output_schema);
    assert_eq!(preview.record.revision, revision);
    assert_eq!(preview.record.submission, None);
    assert_eq!(
        preview.record.draft,
        Some(parse_delivery_v1(body.as_bytes()).unwrap())
    );
    let Some(Delivery::Fail { defects, .. }) = &preview.record.draft else {
        panic!("expected fail")
    };
    assert_eq!(
        defects
            .iter()
            .map(|d| (d.title.as_str(), d.severity))
            .collect::<Vec<_>>(),
        [
            ("total", DefectSeverity::Minor),
            ("total", DefectSeverity::Blocker)
        ]
    );
    let id = Uuid::parse_str(ID).unwrap();
    assert_eq!(
        preview.references,
        BTreeSet::from([ResourceRef::Attachment(id), ResourceRef::Defect(id)])
    );
    assert_eq!(
        preview.attachments,
        [
            ReviewAttachment {
                field: "file".into(),
                name: "local.bin".into(),
                bytes: contents.len() as u64
            },
            ReviewAttachment {
                field: "supplied".into(),
                name: "report.html".into(),
                bytes: b"producer bytes".len() as u64
            },
        ]
    );
    assert_ticket(&preview.ticket, revision, 0, false);
    let confirmed = store
        .confirm_defects(&preview.ticket, || Some(live.clone()))
        .unwrap();
    assert_ticket(&confirmed, revision, 1, true);
    assert_confirmation_required(&store, &live, revision);
    let explicit = store.submit(
        command(&task, unedited(revision), Explicit),
        || Some(live.clone()),
        never_verify,
        never_upload,
        never_create,
        never_send,
    );
    assert!(
        matches!(explicit, Err(StoreError::ConfirmationRequired)),
        "{explicit:?}"
    );
    assert!(!has_operation(&store));
    assert_eq!(review(&store, &live, revision).ticket, confirmed);
    assert!(!dir.join(files::EXECUTION_LOCK).try_exists().unwrap());
    let revoked = store
        .revoke_defect_confirmation(&confirmed, || Some(live.clone()))
        .unwrap();
    assert_ticket(&revoked, revision, 2, false);
    assert_eq!(record(&store, &task).draft, preview.record.draft);
    assert!(!dir.join(files::EXECUTION_LOCK).try_exists().unwrap());

    // A missing body is irrelevant to review, but a contradictory manifest is not.
    inject_fault(&store, "UPDATE deliveries SET attachment_bytes=0");
    assert!(
        store
            .review_defects(&task, revision, || Some(live.clone()))
            .is_err()
    );
}

#[test]
fn twenty_proposals_need_no_snapshot_and_an_oversized_batch_never_publishes() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let batch = |count| {
        let items: Vec<_> = (0..count)
            .map(|i| {
                json!({"title":format!("item {i}"),
            "severity":"minor","found_stage":"test"})
            })
            .collect();
        json!({"conclusion":"fail","reason":"x","defects":items}).to_string()
    };
    let (live, revision) = publish(&store, &task, None, batch(MAX_NEW_DEFECTS).as_bytes());
    let preview = review(&store, &live, revision);
    assert!(preview.attachments.is_empty() && preview.references.is_empty());
    let Some(Delivery::Fail { defects, .. }) = preview.record.draft else {
        panic!("expected fail")
    };
    assert_eq!(defects.len(), 20);
    for (i, item) in defects.iter().enumerate() {
        assert_eq!(item.title, format!("item {i}"));
    }
    let confirmed = store
        .confirm_defects(&preview.ticket, || Some(live.clone()))
        .unwrap();
    assert_eq!(review(&store, &live, revision).ticket, confirmed);
    let revoked = store
        .revoke_defect_confirmation(&confirmed, || Some(live.clone()))
        .unwrap();
    assert_ticket(&revoked, revision, 2, false);
    assert!(
        fs::read_dir(&store.root)
            .unwrap()
            .all(|e| !e.unwrap().file_type().unwrap().is_dir())
    );
    assert!(!has_operation(&store));

    let mut other = task.clone();
    other.remote_task_id.push('2');
    let f = DirectFixture::new(&other.owner, "prompt-1", 0);
    let turn = store
        .begin(&other, None, f.source.clone(), unedited(0))
        .unwrap();
    write_result(&turn, batch(MAX_NEW_DEFECTS + 1).as_bytes());
    let err = store.promote(turn, &f.finish()).unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::File(FileError::Delivery(DeliveryError::TooManyDefects))
        ),
        "{err:?}"
    );
    assert!(record(&store, &other).draft.is_none());
}

#[test]
fn only_a_current_published_fail_with_proposals_can_be_reviewed() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let live = authority(&task, &f, None);
    let attempt = |revision| store.review_defects(&task, revision, || Some(live.clone()));
    assert!(matches!(attempt(0), Err(StoreError::NotFound)));
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    write_result(&turn, PROPOSAL);
    let pending = turn.revision();
    assert!(matches!(attempt(pending), Err(StoreError::NotFound)));
    let revision = store.promote(turn, &f.finish()).unwrap();
    assert!(matches!(attempt(pending), Err(StoreError::Conflict)));
    assert!(attempt(revision).is_ok());
    let existing =
        json!({"conclusion":"fail","reason":"x","defects":[],"bug_ids":[ID]}).to_string();
    for (i, body) in [
        PASS,
        br#"{"conclusion":"blocked","category":"other","reason":"waiting"}"#,
        br#"{"conclusion":"fail","reason":"x"}"#,
        existing.as_bytes(),
    ]
    .into_iter()
    .enumerate()
    {
        let mut other = task.clone();
        other.remote_task_id = format!("non-proposal-{i}");
        let (claim, version) = publish(&store, &other, None, body);
        let denied = store.review_defects(&other, version, || Some(claim.clone()));
        assert!(matches!(denied, Err(UnsupportedSubmission)), "{denied:?}");
    }
}

#[test]
fn review_rechecks_authority_after_reading_and_never_writes() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    // Signal at actual SQLite read authorization, not an assumed live() call number.
    let reading = Arc::new(AtomicBool::new(false));
    let flag = reading.clone();
    store
        .connection()
        .unwrap()
        .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "deliveries",
                column_name: "result",
            } => {
                flag.store(true, Ordering::SeqCst);
                Authorization::Allow
            }
            AuthAction::Read {
                table_name: "deliveries" | "delivery_operations" | "requested",
                ..
            }
            | AuthAction::Select => Authorization::Allow,
            _ => Authorization::Deny,
        }));
    let mut authorized_before_read = false;
    let denied = store.review_defects(&task, revision, || {
        if reading.load(Ordering::SeqCst) {
            return None;
        }
        authorized_before_read = true;
        Some(live.clone())
    });
    assert!(authorized_before_read && reading.load(Ordering::SeqCst));
    assert!(matches!(denied, Err(InvalidClaim)), "{denied:?}");
    assert_ticket(&review(&store, &live, revision).ticket, revision, 0, false);
}

// Apply the one valid action for a real preview/write ticket. Wrong actions are tested directly.
fn change(
    store: &DeliveryStore,
    ticket: &DefectReviewTicket,
    live: impl FnMut() -> Option<SubmissionAuthority>,
) -> Result<DefectReviewTicket, StoreError> {
    if ticket.is_confirmed() {
        store.revoke_defect_confirmation(ticket, live)
    } else {
        store.confirm_defects(ticket, live)
    }
}

#[test]
fn neither_review_nor_writes_can_use_a_stale_claim_or_a_peer_tasks_ticket() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    let mut unconfirmed = live.clone();
    unconfirmed.start_confirmed = false;
    let mut schema = live.clone();
    schema.output_schema = Some(b"[]".to_vec());
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let mut round = live.clone();
    round.task.flow_round += 1;
    let mut issue = live.clone();
    issue.task.owner.issue_id = Some("issue-2".into());
    for other in [&round, &issue] {
        // The requested task and live agree, but share only the lookup key with the draft.
        let denied = store.review_defects(&other.task, revision, || Some(other.clone()));
        assert!(matches!(denied, Err(InvalidClaim)), "{denied:?}");
    }
    let mut remote = task.clone();
    remote.remote_task_id.push('2');
    let mut account = task.clone();
    account.owner.origin.account.push('2');
    let peers = [remote, account].map(|other| {
        let (claim, version) = publish(&store, &other, None, OTHER);
        assert_eq!(version, revision);
        claim
    });
    let invalid = [
        None,
        Some(unconfirmed),
        Some(schema),
        Some(authority(&task, &retry, None)),
        Some(round),
        Some(issue),
        Some(peers[0].clone()),
        Some(peers[1].clone()),
    ];
    let mut ticket = review(&store, &live, revision).ticket;
    for generation in 0..=1 {
        for claim in &invalid {
            let denied = store.review_defects(&task, revision, || claim.clone());
            assert!(matches!(denied, Err(InvalidClaim)), "{denied:?}");
            let denied = change(&store, &ticket, || claim.clone());
            assert!(matches!(denied, Err(InvalidClaim)), "{denied:?}");
        }
        assert_eq!(review(&store, &live, revision).ticket, ticket);
        for peer in &peers {
            let other = review(&store, peer, revision).ticket;
            assert_ticket(&other, revision, generation, ticket.is_confirmed());
            assert_ne!(other, ticket);
            change(&store, &other, || Some(peer.clone())).unwrap();
        }
        ticket = change(&store, &ticket, || Some(live.clone())).unwrap();
    }
    assert_ticket(&ticket, revision, 2, false);
}

#[test]
fn revocation_and_reconfirmation_survive_reopen_without_reviving_old_tickets() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    let claim = || Some(live.clone());
    let zero = review(&store, &live, revision).ticket;
    assert_ticket(&zero, revision, 0, false);
    assert!(matches!(
        store.revoke_defect_confirmation(&zero, claim),
        Err(Conflict)
    ));
    let one = store.confirm_defects(&zero, claim).unwrap();
    assert_ticket(&one, revision, 1, true);
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    assert_eq!(review(&store, &live, revision).ticket, one);
    for ticket in [&zero, &one] {
        assert!(matches!(
            store.confirm_defects(ticket, claim),
            Err(Conflict)
        ));
    }
    let two = store.revoke_defect_confirmation(&one, claim).unwrap();
    assert_ticket(&two, revision, 2, false);
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    assert_eq!(review(&store, &live, revision).ticket, two);
    assert!(matches!(store.confirm_defects(&zero, claim), Err(Conflict)));
    let three = store.confirm_defects(&two, claim).unwrap();
    assert_ticket(&three, revision, 3, true);
    assert!(matches!(
        store.revoke_defect_confirmation(&one, claim),
        Err(Conflict)
    ));
    assert_eq!(review(&store, &live, revision).ticket, three);
}

#[test]
fn only_one_writer_can_change_each_generation_and_waiting_writers_must_recheck_authority() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    let mut ticket = review(&store, &live, revision).ticket;
    for (generation, confirmed) in [(1, true), (2, false)] {
        let valid = AtomicBool::new(true);
        let checked = AtomicBool::new(false);
        let (_, denied) = race_for_writer(
            &store,
            &peer,
            || {
                assert!(checked.load(Ordering::SeqCst));
                valid.store(false, Ordering::SeqCst);
            },
            || {
                change(&peer, &ticket, || {
                    checked.store(true, Ordering::SeqCst);
                    valid.load(Ordering::SeqCst).then(|| live.clone())
                })
            },
        );
        assert!(matches!(denied, Err(InvalidClaim)), "{denied:?}");
        assert_eq!(review(&store, &live, revision).ticket, ticket);

        let (winner, loser) = race_for_writer(
            &store,
            &peer,
            || change(&store, &ticket, || Some(live.clone())),
            || change(&peer, &ticket, || Some(live.clone())),
        );
        ticket = winner.unwrap();
        assert!(matches!(loser, Err(Conflict)), "{loser:?}");
        assert_ticket(&ticket, revision, generation, confirmed);
        assert_eq!(review(&peer, &live, revision).ticket, ticket);
    }
}

#[test]
fn a_failed_confirmation_or_revocation_commit_preserves_the_last_durable_ticket() {
    let (_tmp, paths, task) = setup();
    let mut store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    let mut ticket = review(&store, &live, revision).ticket;
    for (generation, confirmed) in [(1, true), (2, false)] {
        let veto = veto_next_commit(&store, true);
        assert!(change(&store, &ticket, || Some(live.clone())).is_err());
        assert!(!veto.load(Ordering::SeqCst));
        drop(store);
        store = DeliveryStore::open(&paths).unwrap();
        assert_eq!(review(&store, &live, revision).ticket, ticket);
        ticket = change(&store, &ticket, || Some(live.clone())).unwrap();
        assert_ticket(&ticket, revision, generation, confirmed);
    }
}

#[test]
fn replacement_resets_approval_atomically_and_fences_a_queued_revocation() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    let original = review(&store, &live, revision);
    let approved = store
        .confirm_defects(&original.ticket, || Some(live.clone()))
        .unwrap();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    // Abort after the replacement has been staged, not during turn directory registration.
    let mut staged = false;
    let aborted = store.begin_checked(
        &task,
        None,
        retry.source.clone(),
        unedited(revision),
        |_| {
            staged = true;
            Err(StoreError::Unavailable)
        },
    );
    assert!(staged && matches!(aborted, Err(StoreError::Unavailable)));
    let restored = review(&peer, &live, revision);
    assert_eq!(restored.ticket, approved);
    assert_eq!(restored.record.draft, original.record.draft);

    let current = authority(&task, &retry, None);
    let ((latest, confirmed), stale) = race_for_writer(
        &store,
        &peer,
        || {
            let next = store
                .begin(&task, None, retry.source.clone(), unedited(revision))
                .unwrap();
            write_result(&next, OTHER);
            let latest = store.promote(next, &retry.finish()).unwrap();
            assert!(latest > revision);
            let replacement = review(&store, &current, latest);
            assert_ticket(&replacement.ticket, latest, 0, false);
            assert_ne!(replacement.record.draft, original.record.draft);
            let confirmed = store
                .confirm_defects(&replacement.ticket, || Some(current.clone()))
                .unwrap();
            (latest, confirmed)
        },
        || peer.revoke_defect_confirmation(&approved, || Some(live.clone())),
    );
    assert!(matches!(stale, Err(Conflict)), "{stale:?}");
    assert_ticket(&confirmed, latest, 1, true);
    assert_eq!(review(&peer, &current, latest).ticket, confirmed);
}

#[test]
fn a_same_revision_operation_acquired_while_waiting_excludes_both_writes() {
    for confirmed in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PROPOSAL);
        let mut ticket = review(&store, &live, revision).ticket;
        if confirmed {
            ticket = store
                .confirm_defects(&ticket, || Some(live.clone()))
                .unwrap();
        }
        let mut other = task.clone();
        other.remote_task_id.push('2');
        let (_, op) = publish_with_reply(&store, &other, SubmissionReply::Unknown);
        assert_eq!(op.revision, revision);
        let key = store::key(&task.owner, &task.remote_task_id).unwrap();
        // Isolate the occupancy check even for the unconfirmed case: inject a real
        // operation of the same scope and revision while the writer is queued.
        let (_, result) = race_for_writer(
            &store,
            &peer,
            || {
                let db = store.connection().unwrap();
                let moved = db
                    .execute(
                        "UPDATE delivery_operations SET task_key=?1, remote_task_id=?2
                     WHERE operation_id=?3",
                        params![key, task.remote_task_id, op.operation_id.to_string()],
                    )
                    .unwrap();
                assert_eq!(moved, 1);
            },
            || change(&peer, &ticket, || Some(live.clone())),
        );
        assert!(matches!(result, Err(Conflict)), "{result:?}");
        let after = review(&store, &live, revision);
        assert_eq!(after.record.submission, Some(op));
        assert_eq!(after.ticket, ticket);
    }
}

#[test]
fn a_confirmed_generation_at_sqlites_integer_limit_cannot_wrap_on_revocation() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PROPOSAL);
    let first = review(&store, &live, revision).ticket;
    store
        .confirm_defects(&first, || Some(live.clone()))
        .unwrap();
    // Advance only the counter to the last representable odd (confirmed) generation.
    assert_eq!(
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE deliveries SET confirmation_generation=?1",
                [i64::MAX]
            )
            .unwrap(),
        1
    );
    let last = review(&store, &live, revision).ticket;
    assert_ticket(&last, revision, i64::MAX as u64, true);
    assert!(
        store
            .revoke_defect_confirmation(&last, || Some(live.clone()))
            .is_err()
    );
    assert_eq!(review(&store, &live, revision).ticket, last);
}

#[test]
fn malformed_confirmation_facts_never_issue_a_ticket_or_allow_a_stale_write() {
    for damage in [
        "UPDATE deliveries SET confirmation_generation=-1",
        "UPDATE deliveries SET confirmation_generation='broken'",
        "UPDATE deliveries SET defects_confirmed='broken'",
        "UPDATE deliveries SET defects_confirmed=2",
        "UPDATE deliveries SET defects_confirmed=1",
        "UPDATE deliveries SET confirmation_generation=1",
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PROPOSAL);
        let ticket = review(&store, &live, revision).ticket;
        inject_fault(&store, damage);
        let attempt = || store.review_defects(&task, revision, || Some(live.clone()));
        assert!(matches!(attempt(), Err(Corrupt)), "{damage}");
        assert!(
            store
                .confirm_defects(&ticket, || Some(live.clone()))
                .is_err(),
            "{damage}"
        );
        assert!(matches!(attempt(), Err(Corrupt)), "{damage}");
    }
}
