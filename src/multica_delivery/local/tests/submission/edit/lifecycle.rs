use super::*;
use StoreError::{InvalidClaim, InvalidSource};
use creation::{PAIR, approve, approved};

fn changed() -> RevisionChanges {
    RevisionChanges {
        note: RevisionNote::Set("edited".into()),
        ..Default::default()
    }
}

#[test]
fn v9_upgrade_preserves_the_saved_manual_draft_and_exact_edit_occupation() {
    for occupied in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PASS);
        let claim = || Some(live.clone());
        let first = take_plain(&store, &live, revision, 0);
        let saved = store.save_edit(&first.ticket, changed(), claim).unwrap();
        let before = if occupied {
            take_plain(&store, &live, saved, 2).record
        } else {
            manual_record(&store, &live, saved, 2)
        };
        restore_legacy(&store, 9);
        drop(store);

        let reopened = DeliveryStore::open(&paths).unwrap();
        let after = record(&reopened, &task);
        assert!(!after.has_missing_result() && after.manual_only);
        assert_eq!(after.version(), before.version());
        assert_eq!(after.is_editing(), occupied);
        assert_eq!(after.draft, before.draft);
        assert_eq!(after.submission, None);
        if occupied {
            conflict(reopened.take_over_edit(edit_cmd(&task, saved, 2), claim));
            let edit = reopened
                .retake_edit(edit_cmd(&task, saved, 3), claim)
                .unwrap();
            assert_eq!(edit.ticket.generation(), 5);
        } else {
            manual_record(&reopened, &live, saved, 2);
        }
    }
}

#[test]
fn only_explicit_retake_recovers_a_reopened_editor_and_only_a_new_turn_restores_auto() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), unedited(0))
        .unwrap();
    let live = authority(&task, &f, None);
    let claim = || Some(live.clone());
    assert!(matches!(
        store.take_over_edit(edit_cmd(&task, turn.revision(), 0), claim),
        Err(StoreError::Conflict | StoreError::NotFound)
    ));
    write_result(&turn, PASS);
    let revision = store.promote(turn, &f.finish()).unwrap();
    let cmd = |generation| edit_cmd(&task, revision, generation);
    conflict(store.retake_edit(cmd(0), claim));
    conflict(store.take_over_edit(edit_cmd(&task, revision + 1, 0), claim));
    conflict(store.take_over_edit(cmd(u64::MAX), claim));
    let first = take_plain(&store, &live, revision, 0);
    let debug = format!("{:?}", first.ticket);
    for private in [
        &task.remote_task_id,
        &task.owner.project_id,
        &task.owner.origin.server,
    ] {
        assert!(!debug.contains(private.as_str()));
    }
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    let held = record(&store, &task);
    assert!(held.manual_only && held.is_editing());
    assert_eq!(held.edit_generation, 1);
    conflict(store.take_over_edit(cmd(0), claim));
    conflict(store.take_over_edit(cmd(1), claim));
    conflict(store.retake_edit(cmd(3), claim));
    for mode in [Automatic, Explicit] {
        conflict(store.submit(
            command(&task, held.version(), mode),
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        ));
    }
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    conflict(store.begin(&task, None, retry.source.clone(), held.version()));
    let mut sibling = task.clone();
    sibling.remote_task_id.push_str("-sibling");
    publish(&store, &sibling, None, PASS);
    let current = store.retake_edit(cmd(1), claim).unwrap();
    assert!(current.record.is_editing() && current.record.manual_only);
    assert_eq!(current.record.edit_generation, 3);
    assert_eq!(current.ticket.generation(), 3);
    assert_eq!(current.ticket.revision(), revision);
    conflict(store.retake_edit(cmd(1), claim));
    conflict(store.save_edit(&first.ticket, changed(), claim));
    conflict(store.discard_edit(&first.ticket, claim));
    assert_eq!(store.discard_edit(&current.ticket, claim).unwrap(), 4);
    conflict(store.discard_edit(&current.ticket, claim));
    conflict(store.save_edit(&current.ticket, changed(), claim));
    conflict(store.take_over_edit(cmd(0), claim));
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let released = manual_record(&store, &live, revision, 4);
    assert_eq!(released.draft, first.record.draft);
    let turn = store
        .begin(&task, None, retry.source.clone(), released.version())
        .unwrap();
    let pending = record(&store, &task);
    assert!(!pending.manual_only && !pending.is_editing());
    assert_eq!(pending.edit_generation, 0);
    write_result(&turn, PASS);
    let next = store.promote(turn, &retry.finish()).unwrap();
    assert_eq!(next, revision + 2);
    let accepted = store
        .submit(
            command(&task, unedited(next), Automatic),
            || Some(authority(&task, &retry, None)),
            never_verify,
            never_upload,
            never_create,
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
}

#[test]
fn before_first_read_discard_fences_an_explicit_submission() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let claim = || Some(live.clone());
    let original = record(&store, &task);
    let queued = command(&original.task, original.version(), Explicit);
    let view = take_plain(&peer, &live, revision, original.edit_generation);
    let generation = peer.discard_edit(&view.ticket, claim).unwrap();

    let sent = Cell::new(None);
    let send = |request: SubmissionRequest<'_>| {
        sent.set(Some(request.operation_id));
        SubmissionReply::Accepted
    };
    let late = store.submit(
        queued,
        claim,
        never_verify,
        never_upload,
        never_create,
        send,
    );
    assert!(
        matches!(late, Err(StoreError::Conflict)) && sent.get().is_none(),
        "submit={late:?}, sent={:?}",
        sent.get()
    );
    let fresh = manual_record(&store, &live, revision, generation);
    assert_eq!(fresh.draft, original.draft);
    let accepted = store
        .submit(
            command(&fresh.task, fresh.version(), Explicit),
            claim,
            never_verify,
            never_upload,
            never_create,
            send,
        )
        .unwrap();
    assert_eq!(sent.get(), Some(accepted.operation_id));
    assert_eq!(accepted.state, SubmissionState::Accepted);
}

#[test]
fn before_first_read_discard_fences_a_retry_begin() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let original = record(&store, &task);
    let retry = DirectFixture::new(&original.task.owner, "prompt-1", 1);
    let source = retry.source.clone();
    let view = take_plain(&peer, &live, revision, original.edit_generation);
    let generation = peer
        .discard_edit(&view.ticket, || Some(live.clone()))
        .unwrap();

    let late = store
        .begin(
            &original.task,
            original.output_schema.as_deref(),
            source,
            original.version(),
        )
        .map(|turn| turn.revision());
    let current = record(&peer, &task);
    assert!(
        matches!(late, Err(StoreError::Conflict)),
        "begin={late:?}, revision={}, manual_only={}",
        current.revision,
        current.manual_only
    );
    let fresh = manual_record(&store, &live, revision, generation);
    assert_eq!(fresh.draft, original.draft);
    let next = store
        .begin(
            &fresh.task,
            fresh.output_schema.as_deref(),
            retry.source.clone(),
            fresh.version(),
        )
        .unwrap();
    assert_eq!(next.revision(), revision + 1);
    assert_eq!(record(&peer, &task).source, retry.source);
}

#[test]
fn the_ticket_cannot_follow_an_identical_database_to_another_root() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let ticket = take_plain(&store, &live, revision, 0).ticket;
    drop(store);
    let mut other = paths.clone();
    other.user_gold_band_root = paths.user_gold_band_root.with_file_name("other-home");
    fs::rename(&paths.user_gold_band_root, &other.user_gold_band_root).unwrap();
    let peer = DeliveryStore::open(&other).unwrap();
    let claim = || Some(live.clone());
    assert!(matches!(
        peer.save_edit(&ticket, changed(), claim),
        Err(InvalidSource)
    ));
    assert!(matches!(
        peer.discard_edit(&ticket, claim),
        Err(InvalidSource)
    ));
    let local = peer
        .retake_edit(edit_cmd(&task, revision, 1), claim)
        .unwrap();
    assert_eq!(peer.discard_edit(&local.ticket, claim).unwrap(), 4);
    manual_record(&peer, &live, revision, 4);
}

#[test]
fn every_edit_transition_requires_the_exact_live_claim_source_and_schema() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let mut other = live.clone();
    other.task.flow_round += 1;
    let mut unconfirmed = live.clone();
    unconfirmed.start_confirmed = false;
    let mut schema = live.clone();
    schema.output_schema = Some(b"[]".to_vec());
    let source = DirectFixture::new(&task.owner, "prompt-1", 1);
    let invalid = [
        None,
        Some(other.clone()),
        Some(unconfirmed),
        Some(schema),
        Some(authority(&task, &source, None)),
    ];
    assert!(matches!(
        store.take_over_edit(edit_cmd(&other.task, revision, 0), || Some(other.clone())),
        Err(InvalidClaim)
    ));
    for wrong in &invalid {
        assert!(matches!(
            store.take_over_edit(edit_cmd(&task, revision, 0), || wrong.clone()),
            Err(InvalidClaim)
        ));
    }
    let ticket = take_plain(&store, &live, revision, 0).ticket;
    for wrong in invalid {
        let claim = || wrong.clone();
        assert!(matches!(
            store.retake_edit(edit_cmd(&task, revision, 1), claim),
            Err(InvalidClaim)
        ));
        assert!(matches!(
            store.save_edit(&ticket, changed(), claim),
            Err(InvalidClaim)
        ));
        assert!(matches!(
            store.discard_edit(&ticket, claim),
            Err(InvalidClaim)
        ));
    }
    assert_eq!(
        store.discard_edit(&ticket, || Some(live.clone())).unwrap(),
        2
    );
}

#[test]
fn queued_takeover_and_save_recheck_authority_at_the_writer() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let valid = AtomicBool::new(true);
    let checked = AtomicBool::new(false);
    let claim = || {
        checked.store(true, Ordering::SeqCst);
        valid.load(Ordering::SeqCst).then(|| live.clone())
    };
    let revoke = || {
        assert!(checked.swap(false, Ordering::SeqCst));
        valid.store(false, Ordering::SeqCst);
    };
    let (_, denied) = race_for_writer(&store, &peer, revoke, || {
        peer.take_over_edit(edit_cmd(&task, revision, 0), claim)
    });
    assert!(matches!(denied, Err(InvalidClaim)));
    assert!(!record(&store, &task).manual_only);
    let ticket = take_plain(&store, &live, revision, 0).ticket;
    valid.store(true, Ordering::SeqCst);
    let (_, denied) = race_for_writer(&store, &peer, revoke, || {
        peer.save_edit(&ticket, changed(), claim)
    });
    assert!(matches!(denied, Err(InvalidClaim)), "{denied:?}");
    assert_eq!(
        store.discard_edit(&ticket, || Some(live.clone())).unwrap(),
        2
    );
}

#[test]
fn two_stores_can_win_each_occupation_or_exit_only_once() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let claim = || Some(live.clone());
    let cmd = |generation| edit_cmd(&task, revision, generation);
    let (first, late) = race_for_writer(
        &store,
        &peer,
        || store.take_over_edit(cmd(0), claim),
        || peer.take_over_edit(cmd(0), claim),
    );
    conflict(late);
    let old = first.unwrap().ticket;
    let (retaken, stale) = race_for_writer(
        &store,
        &peer,
        || store.retake_edit(cmd(1), claim),
        || peer.save_edit(&old, changed(), claim),
    );
    conflict(stale);
    let current = retaken.unwrap().ticket;
    let copy = current.clone();
    let (saved, stale) = race_for_writer(
        &store,
        &peer,
        || store.save_edit(&current, changed(), claim),
        || peer.discard_edit(&copy, claim),
    );
    assert_eq!(saved.unwrap(), revision + 1);
    conflict(stale);
    conflict(peer.save_edit(&copy, changed(), claim));
    conflict(peer.take_over_edit(cmd(4), claim));
    let after = manual_record(&peer, &live, revision + 1, 4);
    assert!(
        matches!(after.draft, Some(Delivery::Pass { note: Some(note), .. }) if note == "edited")
    );
}

#[test]
fn takeover_revokes_approval_and_fences_a_queued_revocation() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let claim = || Some(live.clone());
    let old = approve(&store, &live, revision);
    let (view, late) = race_for_writer(
        &store,
        &peer,
        || take_plain(&store, &live, revision, 0),
        || peer.revoke_defect_confirmation(&old, claim),
    );
    conflict(late);
    conflict(peer.revoke_defect_confirmation(&old, claim));
    conflict(peer.review_defects(&task, revision, claim));
    let submit_old = || {
        peer.submit(
            approved(&task, &old),
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
    };
    conflict(submit_old());
    assert_eq!(store.discard_edit(&view.ticket, claim).unwrap(), 2);
    let fresh = peer.review_defects(&task, revision, claim).unwrap();
    assert_eq!(fresh.ticket.generation(), old.generation() + 1);
    assert!(!fresh.ticket.is_confirmed());
    assert!(matches!(
        submit_old(),
        Err(StoreError::ConfirmationRequired | StoreError::Conflict)
    ));
    let renewed = peer.confirm_defects(&fresh.ticket, claim).unwrap();
    assert_eq!(renewed.generation(), old.generation() + 2);
    assert!(!has_operation(&store));
}

#[test]
fn unconfirmed_preview_never_revives_after_same_revision_discard() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let claim = || Some(live.clone());
    let mut preview = peer.review_defects(&task, revision, claim).unwrap();
    assert!(!record(&store, &task).manual_only);
    // On the second pass even manual_only is unchanged. Only the edit generation
    // distinguishes the stale preview from the one issued after discard.
    for generation in [0, 2] {
        let old = &preview.ticket;
        assert!(!old.is_confirmed());
        assert_eq!(preview.record.edit_generation, generation);
        assert_eq!(preview.record.manual_only, generation != 0);
        let (_, late) = race_for_writer(
            &store,
            &peer,
            || {
                let view = take_plain(&store, &live, revision, generation);
                conflict(store.confirm_defects(old, claim));
                assert_eq!(
                    store.discard_edit(&view.ticket, claim).unwrap(),
                    generation + 2
                );
            },
            || peer.confirm_defects(old, claim),
        );
        conflict(late);
        conflict(peer.confirm_defects(old, claim));
        let fresh = peer.review_defects(&task, revision, claim).unwrap();
        assert_eq!(fresh.ticket.generation(), old.generation());
        assert_eq!(fresh.ticket.revision(), old.revision());
        assert_eq!(fresh.record.draft, preview.record.draft);
        assert_eq!(fresh.record.edit_generation, generation + 2);
        assert!(fresh.record.manual_only && !fresh.record.is_editing());
        preview = fresh;
    }
    assert!(
        peer.confirm_defects(&preview.ticket, claim)
            .unwrap()
            .is_confirmed()
    );
    assert!(!has_operation(&store));
}

#[test]
fn failed_commits_preserve_the_approval_then_the_same_edit_ticket() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let claim = || Some(live.clone());
    let old = approve(&store, &live, revision);
    // The peer makes successful transitions. Veto only real deliveries updates on store.
    let veto = veto_next_commit(&store, false);
    let armed = Arc::clone(&veto);
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action, _: &str, table: &str, _: i64| {
            if action == Action::SQLITE_UPDATE && table == "deliveries" {
                armed.store(true, Ordering::SeqCst);
            }
        }));
    assert!(matches!(
        store.take_over_edit(edit_cmd(&task, revision, 0), claim),
        Err(StoreError::Sqlite(_))
    ));
    let before = peer.review_defects(&task, revision, claim).unwrap();
    assert_eq!(before.ticket, old);
    assert!(!before.record.manual_only);
    let view = take_plain(&peer, &live, revision, 0);
    for save in [false, true] {
        let result = if save {
            store.save_edit(&view.ticket, changed(), claim)
        } else {
            store.discard_edit(&view.ticket, claim)
        };
        assert!(matches!(result, Err(StoreError::Sqlite(_))), "{result:?}");
        assert!(!veto.load(Ordering::SeqCst));
        let held = record(&peer, &task);
        assert_eq!((held.revision, held.edit_generation), (revision, 1));
        assert!(held.is_editing() && held.manual_only);
        assert_eq!(held.draft, before.record.draft);
        assert_eq!(held.submission, None);
    }
    assert_eq!(
        peer.save_edit(&view.ticket, changed(), claim).unwrap(),
        revision + 1
    );
    manual_record(&peer, &live, revision + 1, 2);
}

#[test]
fn takeover_and_retake_must_reserve_room_for_an_exit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let claim = || Some(live.clone());
    let first = take_plain(&store, &live, revision, 0);
    assert_eq!(store.discard_edit(&first.ticket, claim).unwrap(), 2);
    // Keep the real manual proof and even parity; advance only this single draft's counter.
    let max = i64::MAX as u64;
    assert_eq!(
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE deliveries SET edit_generation=?1 WHERE edit_generation=2",
                [max - 5],
            )
            .unwrap(),
        1
    );
    take_plain(&store, &live, revision, max - 5);
    let last = store
        .retake_edit(edit_cmd(&task, revision, max - 4), claim)
        .unwrap();
    assert_eq!(last.ticket.generation(), max - 2);
    conflict(store.retake_edit(edit_cmd(&task, revision, max - 2), claim));
    assert_eq!(store.discard_edit(&last.ticket, claim).unwrap(), max - 1);
    conflict(store.take_over_edit(edit_cmd(&task, revision, max - 1), claim));
    manual_record(&store, &live, revision, max - 1);
}

#[test]
fn exhausted_confirmation_counter_prevents_partial_takeover() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PAIR);
    let claim = || Some(live.clone());
    approve(&store, &live, revision);
    assert_eq!(
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE deliveries SET confirmation_generation=?1 WHERE defects_confirmed=1",
                [i64::MAX],
            )
            .unwrap(),
        1
    );
    conflict(store.take_over_edit(edit_cmd(&task, revision, 0), claim));
    let original = store.review_defects(&task, revision, claim).unwrap();
    assert!(original.ticket.is_confirmed());
    assert_eq!(original.ticket.generation(), i64::MAX as u64);
    assert_eq!(original.record.edit_generation, 0);
    assert!(!original.record.manual_only);
}
