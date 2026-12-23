use super::*;
use rusqlite::hooks::Action;

mod attachments;
mod lifecycle;
mod scalars;

fn edit_cmd(task: &DeliveryTask, revision: u64, generation: u64) -> EditCommand<'_> {
    EditCommand {
        task,
        expected_revision: revision,
        expected_edit_generation: generation,
    }
}

#[track_caller]
fn conflict<T>(result: Result<T, StoreError>) {
    let error = result.err();
    assert!(matches!(error, Some(StoreError::Conflict)), "{error:?}");
}

#[track_caller]
fn take_plain(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    revision: u64,
    generation: u64,
) -> EditReview {
    let before = record(store, &live.task);
    assert!(!before.is_editing());
    assert_eq!(before.edit_generation, generation);
    let view = store
        .take_over_edit(edit_cmd(&live.task, revision, generation), || {
            Some(live.clone())
        })
        .unwrap();
    assert!(view.attachments.is_empty());
    assert_eq!(view.ticket.revision(), revision);
    assert_eq!(view.ticket.generation(), generation + 1);
    assert_eq!(view.record.revision, revision);
    assert_eq!(view.record.edit_generation, view.ticket.generation());
    assert!(view.record.is_editing() && view.record.manual_only);
    assert_eq!(view.record.task, live.task);
    assert_eq!(view.record.source, live.source);
    assert_eq!(view.record.output_schema, live.output_schema);
    assert_eq!(view.record.draft, before.draft);
    assert_eq!(view.record.submission, None);
    view
}

#[track_caller]
fn manual_record(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    revision: u64,
    generation: u64,
) -> DeliveryRecord {
    let current = record(store, &live.task);
    assert_eq!(current.task, live.task);
    assert_eq!(current.source, live.source);
    assert_eq!(current.output_schema, live.output_schema);
    assert_eq!(current.revision, revision);
    assert_eq!(current.edit_generation, generation);
    assert!(current.manual_only && !current.is_editing());
    assert_eq!(current.submission, None);
    let denied = assert_denied(store, &live.task, current.version(), Some(live));
    assert!(
        matches!(denied, StoreError::ManualSubmissionRequired),
        "{denied:?}"
    );
    current
}

#[test]
fn takeover_during_reference_preflight_fences_the_late_intent_even_after_discard() {
    use references::evidence;
    use uuid::Uuid;

    // On the last path even the manual flag is identical before and after verification.
    for (mode, generation, discard) in [
        (Automatic, 0, false),
        (Automatic, 0, true),
        (Explicit, 2, true),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let body = serde_json::json!({"conclusion":"fail", "reason":"pending", "bug_ids":[ID]});
        let (live, revision) = publish(&store, &task, None, body.to_string().as_bytes());
        let claim = || Some(live.clone());
        if generation == 2 {
            let view = take_plain(&peer, &live, revision, 0);
            assert_eq!(peer.discard_edit(&view.ticket, claim).unwrap(), 2);
        }
        let reference = ResourceRef::Defect(Uuid::parse_str(ID).unwrap());
        let mut taken = None;
        let late = store.submit(
            command(
                &task,
                DeliveryVersion {
                    revision,
                    edit_generation: generation,
                },
                mode,
            ),
            claim,
            |request| {
                assert_eq!((request.task, request.revision), (&task, revision));
                assert_eq!(
                    request.references,
                    &std::collections::BTreeSet::from([reference])
                );
                assert!(!has_operation(&peer));
                let view = take_plain(&peer, &live, revision, generation);
                if discard {
                    assert_eq!(
                        peer.discard_edit(&view.ticket, claim).unwrap(),
                        generation + 2
                    );
                }
                taken = Some(view.ticket);
                Ok(evidence(&task, revision, &[reference]))
            },
            never_upload,
            never_create,
            never_send,
        );
        let ticket = taken.expect("verification never reached the takeover");
        conflict(late);
        assert!(!has_operation(&store));
        if !discard {
            assert!(record(&store, &task).is_editing());
            assert_eq!(store.discard_edit(&ticket, claim).unwrap(), generation + 2);
        }
        manual_record(&store, &live, revision, generation + 2);
    }
}

#[test]
fn an_automatic_intent_and_its_outcome_exclude_takeover() {
    for reply in [
        SubmissionReply::Accepted,
        SubmissionReply::Rejected,
        SubmissionReply::Unknown,
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PASS);
        let claim = || Some(live.clone());
        let denied = || conflict(peer.take_over_edit(edit_cmd(&task, revision, 0), claim));
        let mut sent = None;
        let op = store
            .submit(
                command(&task, unedited(revision), Automatic),
                claim,
                never_verify,
                never_upload,
                never_create,
                |request| {
                    let intent = record(&peer, &task).submission.unwrap();
                    assert_eq!(intent.state, SubmissionState::Intent);
                    assert_eq!(intent.operation_id, request.operation_id);
                    denied();
                    assert_eq!(record(&peer, &task).submission, Some(intent));
                    sent = Some(request.operation_id);
                    reply
                },
            )
            .unwrap();
        assert_eq!(sent, Some(op.operation_id));
        assert_eq!(
            op.state,
            match reply {
                SubmissionReply::Accepted => SubmissionState::Accepted,
                SubmissionReply::Rejected => SubmissionState::Rejected,
                SubmissionReply::Unknown => SubmissionState::Unknown,
            }
        );
        denied();
        let after = record(&peer, &task);
        assert_eq!(after.submission, Some(op));
        assert!(!after.manual_only && !after.is_editing());
        assert_eq!(after.edit_generation, 0);
    }
}

#[test]
fn ready_and_provably_unsent_are_not_unoccupied_drafts() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, ready, _) = creation::ready::pause(&store, &task, None, 1);
    conflict(peer.take_over_edit(edit_cmd(&task, ready.revision, 0), || Some(live.clone())));
    assert_eq!(record(&store, &task).submission, Some(ready));

    let (_tmp2, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || (!has_operation(&peer)).then(|| live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(op.state, SubmissionState::NotSent);
    conflict(peer.take_over_edit(edit_cmd(&task, revision, 0), || Some(live.clone())));
    assert_eq!(record(&store, &task).submission, Some(op));
}

#[test]
fn begin_after_turn_registration_cannot_cross_same_revision_takeover_and_discard() {
    for generation in [0, 2] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, None, PASS);
        let claim = || Some(live.clone());
        if generation == 2 {
            let view = take_plain(&peer, &live, revision, 0);
            assert_eq!(peer.discard_edit(&view.ticket, claim).unwrap(), 2);
        }
        let original = record(&store, &task);
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        // The INSERT only arms the gate. Wait at BEGIN preparation, after registration
        // committed and before the replacement transaction acquired the writer.
        let armed = Arc::new(AtomicBool::new(false));
        let (paused, release) = revision::atomic::gate_next_begin(&store, Arc::clone(&armed));
        store.connection().unwrap().update_hook(Some(
            move |action, _: &str, table: &str, _: i64| {
                if action == Action::SQLITE_INSERT && table == "delivery_resources" {
                    armed.store(true, Ordering::SeqCst);
                }
            },
        ));
        let (error, turn) = std::thread::scope(|scope| {
            let pending = scope.spawn(|| {
                store
                    .begin(&task, None, retry.source, original.version())
                    .err()
            });
            paused
                .recv_timeout(WATCHDOG)
                .expect("missing post-registration BEGIN");
            let id: String = peer
                .connection()
                .unwrap()
                .query_row(
                    "SELECT id FROM delivery_resources WHERE kind='turn'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let turn = peer.root.join(files::managed_name(&id, true).unwrap());
            assert!(turn.join("files").is_dir());
            let view = take_plain(&peer, &live, revision, generation);
            assert_eq!(
                peer.discard_edit(&view.ticket, claim).unwrap(),
                generation + 2
            );
            release.send(()).expect("replacement gate expired");
            (pending.join().unwrap(), turn)
        });
        assert!(
            matches!(error, Some(StoreError::Conflict)),
            "generation={generation}: {error:?}"
        );
        assert_eq!(
            manual_record(&peer, &live, revision, generation + 2).draft,
            original.draft
        );
        assert!(!turn.try_exists().unwrap());
    }
}

#[test]
fn preview_edit_is_read_only_and_requires_an_available_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(
        &store,
        &task,
        None,
        br#"{"conclusion":"pass","note":"keep"}"#,
    );
    let before = record(&store, &task);
    let preview = store
        .preview_edit(edit_cmd(&task, revision, 0), || Some(live.clone()))
        .unwrap();
    assert_eq!(preview.record.revision, revision);
    assert_eq!(preview.record.edit_generation, 0);
    assert!(!preview.record.is_editing());
    assert!(!preview.record.manual_only);
    assert_eq!(preview.record.draft, before.draft);
    assert_eq!(preview.record.task, live.task);
    assert_eq!(preview.record.source, live.source);
    assert!(preview.attachments.is_empty());
    assert!(preview.locked_bug_ids.is_empty());
    let after = record(&store, &task);
    assert_eq!(after.edit_generation, 0);
    assert!(!after.manual_only);
    assert_eq!(after.draft, before.draft);

    conflict(store.preview_edit(edit_cmd(&task, revision, 2), || Some(live.clone())));
    let denied = store
        .preview_edit(edit_cmd(&task, revision, 0), || None)
        .unwrap_err();
    assert!(matches!(denied, StoreError::InvalidClaim), "{denied:?}");

    let taken = take_plain(&store, &live, revision, 0);
    conflict(store.preview_edit(edit_cmd(&task, revision, 1), || Some(live.clone())));
    assert_eq!(taken.record.edit_generation, 1);
}

#[test]
fn edit_and_save_validates_changes_before_occupying_and_commits_new_revision() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(
        &store,
        &task,
        None,
        br#"{"conclusion":"pass","note":"keep"}"#,
    );
    let before = record(&store, &task);
    let invalid = store
        .edit_and_save(
            edit_cmd(&task, revision, 0),
            RevisionChanges::default(),
            || Some(live.clone()),
        )
        .unwrap_err();
    assert!(matches!(invalid, StoreError::InvalidRevision), "{invalid:?}");
    let unchanged = record(&store, &task);
    assert_eq!(unchanged.edit_generation, 0);
    assert!(!unchanged.manual_only);
    assert_eq!(unchanged.draft, before.draft);

    let denied = store
        .edit_and_save(
            edit_cmd(&task, revision, 0),
            RevisionChanges {
                note: RevisionNote::Set("unused".into()),
                ..Default::default()
            },
            || None,
        )
        .unwrap_err();
    assert!(matches!(denied, StoreError::InvalidClaim), "{denied:?}");
    assert_eq!(record(&store, &task).edit_generation, 0);

    let next = store
        .edit_and_save(
            edit_cmd(&task, revision, 0),
            RevisionChanges {
                note: RevisionNote::Set("changed".into()),
                ..Default::default()
            },
            || Some(live.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    let saved = record(&store, &task);
    assert_eq!(saved.revision, next);
    assert!(saved.manual_only && !saved.is_editing());
    assert_eq!(saved.edit_generation, 2);
    assert!(saved.submission.is_none());
    let Some(Delivery::Pass { note, .. }) = saved.draft else {
        panic!("expected pass draft");
    };
    assert_eq!(note.as_deref(), Some("changed"));

    conflict(store.edit_and_save(
        edit_cmd(&task, next, 0),
        RevisionChanges {
            note: RevisionNote::Set("second".into()),
            ..Default::default()
        },
        || Some(live.clone()),
    ));
}

#[test]
fn edit_and_save_never_leaves_an_occupation_when_authority_disappears_after_its_write() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(
        &store,
        &task,
        None,
        br#"{"conclusion":"pass","note":"keep"}"#,
    );
    let before = record(&store, &task);
    assert_eq!(before.edit_generation, 0);
    // The claim turns unavailable as soon as this edit has written once, as a
    // lost claim or shared-state contention would between two writers.
    let written = Arc::new(AtomicBool::new(false));
    let hook = Arc::clone(&written);
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action: Action, _: &str, table: &str, _: i64| {
            if action == Action::SQLITE_UPDATE && table == "deliveries" {
                hook.store(true, Ordering::SeqCst);
            }
        }));
    let result = store.edit_and_save(
        edit_cmd(&task, revision, 0),
        RevisionChanges {
            note: RevisionNote::Set("changed".into()),
            ..Default::default()
        },
        || (!written.load(Ordering::SeqCst)).then(|| live.clone()),
    );
    store
        .connection()
        .unwrap()
        .update_hook(None::<fn(Action, &str, &str, i64)>);

    // Whatever the outcome, a returned edit never stays occupied.
    let after = record(&store, &task);
    assert_eq!(
        after.edit_generation % 2,
        0,
        "a returned edit must not keep the draft occupied: {:?} / {result:?}",
        after.edit_generation
    );
    // Both authority lookups precede the single writer, so a claim lost only
    // after our own commit cannot fail the save or strand an occupation.
    let next = result.expect("the single writer already authorized the save");
    assert_eq!((after.revision, after.edit_generation), (next, 2));
    assert!(after.manual_only);
    assert_eq!(after.draft.map(|draft| matches!(draft, Delivery::Pass { .. })), Some(true));

    // The draft stays usable with the same identity once the claim is back.
    written.store(false, Ordering::SeqCst);
    let current = record(&store, &task);
    let preview = store
        .preview_edit(
            edit_cmd(&task, current.revision, current.edit_generation),
            || Some(live.clone()),
        )
        .unwrap();
    assert_eq!(preview.record.revision, current.revision);
    let next = store
        .edit_and_save(
            edit_cmd(&task, current.revision, current.edit_generation),
            RevisionChanges {
                note: RevisionNote::Set("again".into()),
                ..Default::default()
            },
            || Some(live.clone()),
        )
        .unwrap();
    assert_eq!(record(&store, &task).edit_generation % 2, 0);
    assert!(next > current.revision);
}

#[test]
fn edit_and_save_refuses_an_occupied_draft_without_superseding_its_editor() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(
        &store,
        &task,
        None,
        br#"{"conclusion":"pass","note":"keep"}"#,
    );
    let taken = take_plain(&store, &live, revision, 0);
    let supersede = || {
        RevisionChanges {
            note: RevisionNote::Set("supersede".into()),
            ..Default::default()
        }
    };

    // Naming the current odd generation would be an implicit retake. Only the
    // explicit retake may supersede the editor; the save is a plain conflict.
    conflict(store.edit_and_save(
        edit_cmd(&task, revision, 1),
        supersede(),
        || Some(live.clone()),
    ));
    let after = record(&store, &task);
    assert_eq!((after.revision, after.edit_generation), (revision, 1));
    assert!(after.is_editing() && after.manual_only);

    // The editor's own ticket still publishes and leaves the draft unoccupied.
    let next = store
        .save_edit(&taken.ticket, supersede(), || Some(live.clone()))
        .unwrap();
    let saved = record(&store, &task);
    assert_eq!((saved.revision, saved.edit_generation), (next, 2));
    assert!(saved.manual_only && !saved.is_editing());
    conflict(store.edit_and_save(edit_cmd(&task, next, 1), supersede(), || {
        Some(live.clone())
    }));
    assert_eq!(record(&store, &task).edit_generation, 2);
}

#[test]
fn edit_and_save_conflicts_without_residue_when_a_peer_takes_over_after_the_preview() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(
        &store,
        &task,
        None,
        br#"{"conclusion":"pass","note":"keep"}"#,
    );
    let mut taken = None;
    let result = store.edit_and_save(
        edit_cmd(&task, revision, 0),
        RevisionChanges {
            note: RevisionNote::Set("late".into()),
            ..Default::default()
        },
        || {
            // Inside the first read: before this save holds any writer.
            if taken.is_none() {
                taken = Some(take_plain(&peer, &live, revision, 0));
            }
            Some(live.clone())
        },
    );
    conflict(result);
    let after = record(&store, &task);
    assert_eq!((after.revision, after.edit_generation), (revision, 1));
    assert!(after.is_editing() && after.manual_only);
    assert_eq!(after.draft.map(|draft| matches!(draft, Delivery::Pass { .. })), Some(true));

    // Only the peer's occupation remains and it ends through its own ticket.
    let taken = taken.expect("the peer took over");
    assert_eq!(
        peer.discard_edit(&taken.ticket, || Some(live.clone())).unwrap(),
        2
    );
    let released = record(&store, &task);
    assert_eq!((released.revision, released.edit_generation), (revision, 2));
    assert!(!released.is_editing());
}
