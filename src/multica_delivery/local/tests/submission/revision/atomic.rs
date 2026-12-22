use super::*;
use rusqlite::hooks::{Action, AuthAction, AuthContext, Authorization, TransactionOperation};

#[test]
fn two_stores_saving_the_same_ticket_have_one_winner_and_no_empty_snapshot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let refused = bare(&store, &task, 1);
    let view = refused.review(&store);
    let ticket = view.ticket.clone();
    let claim = || Some(refused.live.clone());
    // Disallow even a transient turn or snapshot, not just an eventual leak.
    for s in [&store, &peer] {
        s.connection()
            .unwrap()
            .authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
                AuthAction::Insert {
                    table_name: "delivery_resources",
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }));
    }
    let (winner, stale) = race_for_writer(
        &store,
        &peer,
        || store.save_revision(&view.ticket, correction("winner"), claim),
        || peer.save_revision(&ticket, correction("late"), claim),
    );
    let next = winner.unwrap();
    assert!(matches!(stale, Err(StoreError::Conflict)), "{stale:?}");
    assert_eq!(next, refused.op.revision + 1);
    let after = record(&peer, &task);
    assert_eq!(after.revision, next);
    assert_eq!(after.submission, None);
    assert!(after.manual_only);
    assert!(
        matches!(after.draft, Some(Delivery::Fail { reason, defects, bug_ids, .. }) if reason == "winner" && defects.len() == 1 && bug_ids == refused.ids)
    );
    assert_receipts(&peer, &task, refused.op.revision, &refused.ids);
    assert!(
        fs::read_dir(&store.root).unwrap().all(|entry| !entry
            .unwrap()
            .file_type()
            .unwrap()
            .is_dir())
    );
}

#[test]
fn revision_boundary_stale_mixed_save_after_peer_reclaims_snapshot_is_conflict_not_file() {
    let (_tmp, paths, task) = setup();
    let winner = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let refused = mixed(&winner, &task, 1);
    let view = refused.review(&winner);
    let old = snapshot(&winner, &task);
    assert!(old.is_dir());

    // RevisionBasis::review has already read the revision and uploads in a WAL
    // read transaction. Pause before the defect ledger, not before the first SELECT.
    let (paused, release) = gate_once(
        &peer,
        AuthAction::Read {
            table_name: "delivery_defects",
            column_name: "defect_id",
        },
        || true,
    );
    let (next, stale) = std::thread::scope(|scope| {
        let pending = scope.spawn(|| {
            peer.save_revision(&view.ticket, correction("late"), || {
                Some(refused.live.clone())
            })
        });
        paused
            .recv_timeout(WATCHDOG)
            .expect("peer missed the defect ledger read");
        let next = refused.save(&winner, &view.ticket, correction("winner"));
        assert!(
            !old.try_exists().unwrap(),
            "peer must resume after retirement"
        );
        release.send(()).expect("peer read gate expired");
        (next, pending.join().unwrap())
    });
    assert!(matches!(stale, Err(StoreError::Conflict)), "{stale:?}");
    let saved = record(&peer, &task);
    assert_eq!(saved.revision, next);
    assert_eq!(saved.submission, None);
    assert_eq!(view.bug_ids, existing());
    assert_eq!(view.locked_bug_ids, refused.ids);
    assert!(
        matches!(saved.draft, Some(Delivery::Fail { reason, bug_ids, .. })
        if reason == "winner" && bug_ids == [existing().as_slice(), &refused.ids].concat())
    );
    assert_receipts(&peer, &task, refused.op.revision, &refused.ids);
    let mut report = peer
        .open_attachment(&task.owner, &task.remote_task_id, next, "report")
        .unwrap();
    let mut buf = [0; REPORT.len()];
    report.read_exact(&mut buf).unwrap();
    assert_eq!(buf.as_slice(), REPORT);
}

#[test]
fn the_save_writer_rechecks_the_claim_and_reviewed_creation_even_after_a_valid_preview() {
    for lose_claim in [true, false] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let refused = bare(&store, &task, 1);
        let old = record(&store, &task);
        let ticket = refused.review(&store).ticket;
        let valid = AtomicBool::new(true);
        let (_, result) = race_for_writer(
            &peer,
            &store,
            || {
                if lose_claim {
                    valid.store(false, Ordering::SeqCst);
                } else {
                    inject_fault(&peer, "DELETE FROM delivery_defects WHERE ordinal=0");
                }
            },
            || {
                store.save_revision(&ticket, correction("late"), || {
                    valid.load(Ordering::SeqCst).then(|| refused.live.clone())
                })
            },
        );
        if lose_claim {
            assert!(
                matches!(result, Err(StoreError::InvalidClaim)),
                "{result:?}"
            );
            assert_receipts(&store, &task, old.revision, &refused.ids);
        } else {
            assert!(
                matches!(result, Err(StoreError::Corrupt | StoreError::Conflict)),
                "{result:?}"
            );
        }
        let after = record(&peer, &task);
        assert_eq!(after.revision, old.revision);
        assert_eq!(after.draft, old.draft);
        assert_eq!(after.submission, old.submission);
        assert!(!after.manual_only);
    }
}

fn assert_intact(
    store: &DeliveryStore,
    refused: &Refusal,
    original: &DeliveryRecord,
    dir: &Path,
    used: u64,
) {
    let task = &refused.live.task;
    let actual = record(store, task);
    assert_eq!(actual.revision, original.revision);
    assert_eq!(actual.source, original.source);
    assert_eq!(actual.draft, original.draft);
    assert_eq!(actual.submission, original.submission);
    assert_eq!(actual.manual_only, original.manual_only);
    assert_eq!(snapshot(store, task), dir);
    assert!(dir.join(files::EXECUTION_LOCK).is_file());
    let mut file = store
        .open_attachment(
            &task.owner,
            &task.remote_task_id,
            original.revision,
            "report",
        )
        .unwrap();
    let mut buffer = [0; REPORT.len()];
    file.read_exact(&mut buffer).unwrap();
    assert_eq!(buffer.as_slice(), REPORT);
    let review = store
        .review_defects(task, actual.revision, || Some(refused.live.clone()))
        .unwrap();
    assert_eq!(review.ticket, refused.approval);
    assert_receipts(store, task, actual.revision, &refused.ids);
    let facts: (u64, u64, String, bool) = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT used, revision, attachment_id, EXISTS(SELECT 1 FROM delivery_resources)
         FROM quota, delivery_uploads WHERE field='report'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        facts,
        (
            used,
            original.revision,
            refused.report.unwrap().to_string(),
            false
        )
    );
    let dirs = fs::read_dir(&store.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    assert_eq!(dirs, [dir.to_path_buf()]);
}

#[test]
fn quota_and_publication_commit_failures_preserve_the_original_snapshot_and_authority() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let refused = mixed(&store, &task, 1);
    let original = record(&store, &task);
    let dir = snapshot(&store, &task);
    let ticket = refused.review(&store).ticket;
    let claim = || Some(refused.live.clone());
    let bytes = REPORT.len() as u64;
    // One byte short while the old snapshot still counts. Do not allocate a GiB.
    let used = MAX_COMMITTED_BYTES - bytes + 1;
    inject_fault(&store, &format!("UPDATE quota SET used={used}"));
    let result = store.save_revision(&ticket, correction("changed"), claim);
    assert!(matches!(result, Err(StoreError::Capacity)), "{result:?}");
    assert_intact(&store, &refused, &original, &dir, used);
    inject_fault(&store, &format!("UPDATE quota SET used={bytes}"));

    // Ignore the temporary snapshot registration. Veto the COMMIT containing the
    // actual delivery row change, after its operation and resource CAS succeeded.
    let veto = veto_next_commit(&store, false);
    let armed = Arc::clone(&veto);
    let updated = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&updated);
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action, _: &str, table: &str, _: i64| {
            if action == Action::SQLITE_UPDATE && table == "deliveries" {
                seen.store(true, Ordering::SeqCst);
                armed.store(true, Ordering::SeqCst);
            }
        }));
    let result = store.save_revision(&ticket, correction("changed"), claim);
    assert!(updated.load(Ordering::SeqCst) && !veto.load(Ordering::SeqCst));
    assert!(matches!(result, Err(StoreError::Sqlite(_))), "{result:?}");
    assert_intact(&store, &refused, &original, &dir, bytes);
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_intact(&reopened, &refused, &original, &dir, bytes);
    refused.save(&reopened, &ticket, correction("changed"));
}

#[test]
fn preview_uses_metadata_but_save_checks_the_original_snapshot_bytes() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let refused = mixed(&store, &task, 1);
    let original = record(&store, &task);
    let dir = snapshot(&store, &task);
    let offline = tmp.path().join("offline");
    fs::rename(&dir, &offline).unwrap();
    let view = refused.review(&store);
    assert_eq!(view.attachments[0].bytes, REPORT.len() as u64);
    fs::rename(&offline, &dir).unwrap();
    let blob = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path != &dir.join(files::EXECUTION_LOCK))
        .unwrap();
    fs::write(&blob, [b'!'; REPORT.len()]).unwrap();
    let result = store.save_revision(&view.ticket, correction("changed"), || {
        Some(refused.live.clone())
    });
    assert!(
        matches!(
            result,
            Err(
                StoreError::File(FileError::Changed | FileError::InvalidSnapshot)
                    | StoreError::Corrupt
            )
        ),
        "{result:?}"
    );
    fs::write(blob, REPORT).unwrap();
    assert_intact(&store, &refused, &original, &dir, REPORT.len() as u64);
}

#[test]
fn provably_unsent_creation_can_be_revised_without_an_execution_slot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let approval = approve(&store, &live, revision);
    let sent = Arc::new(AtomicBool::new(false));
    let intent = Arc::clone(&sent);
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action, _: &str, table: &str, _: i64| {
            if action == Action::SQLITE_INSERT && table == "delivery_operations" {
                intent.store(true, Ordering::SeqCst);
            }
        }));
    let op = store
        .submit(
            approved(&task, &approval),
            || (!sent.load(Ordering::SeqCst)).then(|| live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(
        (op.state, &op.step),
        (NotSent, &CreateDefect { ordinal: 0 })
    );
    let claim = || Some(live.clone());
    let view = store.review_revision(edit(&task, &op), claim).unwrap();
    assert!(view.locked_bug_ids.is_empty());
    assert_eq!(view.remaining.len(), 2);
    let next = store
        .save_revision(&view.ticket, correction("changed"), claim)
        .unwrap();
    assert_manual(&store, &live, next);
}

// Pause *preparation* of the first BEGIN after the event, not a transaction
// holding SQLite's writer. The test action only ever uses another connection.
pub(in super::super) fn gate_next_begin(
    store: &DeliveryStore,
    armed: Arc<AtomicBool>,
) -> (mpsc::Receiver<()>, mpsc::SyncSender<()>) {
    gate_once(
        store,
        AuthAction::Transaction {
            operation: TransactionOperation::Begin,
        },
        move || armed.load(Ordering::SeqCst),
    )
}

fn gate_once(
    store: &DeliveryStore,
    action: AuthAction<'static>,
    armed: impl Fn() -> bool + Send + 'static,
) -> (mpsc::Receiver<()>, mpsc::SyncSender<()>) {
    let (notify, waiting) = mpsc::sync_channel(1);
    let (release, proceed) = mpsc::sync_channel(1);
    let mut gate = Some((notify, proceed));
    store
        .connection()
        .unwrap()
        .authorizer(Some(move |ctx: AuthContext<'_>| {
            if ctx.action == action
                && armed()
                && let Some((notify, proceed)) = gate.take()
                && (notify.send(()).is_err() || proceed.recv_timeout(WATCHDOG).is_err())
            {
                return Authorization::Deny;
            }
            Authorization::Allow
        }));
    (waiting, release)
}

#[test]
fn rejection_does_not_let_an_editor_steal_the_still_held_execution_slot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let approval = approve(&store, &live, revision);
    let claim = || Some(live.clone());
    let rejected = Arc::new(AtomicBool::new(false));
    let callback = Arc::clone(&rejected);
    let committed = Arc::new(AtomicBool::new(false));
    let (waiting, release) = gate_next_begin(&store, Arc::clone(&committed));
    store.connection().unwrap().commit_hook(Some(move || {
        if rejected.load(Ordering::SeqCst) {
            committed.store(true, Ordering::SeqCst);
        }
        false
    }));
    let op =
        std::thread::scope(|scope| {
            let submit = scope.spawn(|| {
                store.submit(
                    approved(&task, &approval),
                    claim,
                    never_verify,
                    never_upload,
                    |_| {
                        callback.store(true, Ordering::SeqCst);
                        CreateDefectReply::Rejected
                    },
                    never_send,
                )
            });
            waiting
                .recv_timeout(WATCHDOG)
                .expect("execution cleanup did not begin");
            let op = record(&peer, &task).submission.unwrap();
            assert_eq!(op.state, Rejected);
            let registered =
                || {
                    peer.connection().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_resources WHERE kind=?1 AND id=?2)",
            params![resources::EXECUTION, op.operation_id.to_string()], |r| r.get::<_, bool>(0),
        ).unwrap()
                };
            assert!(registered());
            let blocked = peer
                .review_revision(edit(&task, &op), claim)
                .and_then(|view| peer.save_revision(&view.ticket, correction("early"), claim));
            assert!(matches!(blocked, Err(StoreError::Conflict)), "{blocked:?}");
            assert!(registered());
            assert_eq!(record(&peer, &task).submission.as_ref(), Some(&op));
            release.send(()).unwrap();
            assert_eq!(submit.join().unwrap().unwrap(), op);
            assert!(!registered());
            op
        });
    let view = peer.review_revision(edit(&task, &op), claim).unwrap();
    assert_eq!(
        peer.save_revision(&view.ticket, correction("released"), claim)
            .unwrap(),
        revision + 1
    );
}
