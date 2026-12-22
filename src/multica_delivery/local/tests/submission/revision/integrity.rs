use super::*;

#[test]
fn only_the_reviewed_operation_in_its_original_root_with_a_current_claim_can_be_saved() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let refused = bare(&store, &task, 1);
    let claim = || Some(refused.live.clone());
    for command in [
        RevisionCommand {
            operation_id: Uuid::new_v4(),
            ..edit(&task, &refused.op)
        },
        RevisionCommand {
            expected_revision: refused.op.revision - 1,
            ..edit(&task, &refused.op)
        },
    ] {
        assert!(matches!(
            store.review_revision(command, claim),
            Err(StoreError::Conflict)
        ));
    }
    let ticket = refused.review(&store).ticket;
    let mut wrong_task = refused.live.clone();
    wrong_task.task.flow_round += 1;
    let other_source = DirectFixture::new(&task.owner, "prompt-1", 1);
    let mut wrong_schema = refused.live.clone();
    wrong_schema.output_schema = Some(b"[]".to_vec());
    for authority in [
        None,
        Some(wrong_task),
        Some(authority(&task, &other_source, None)),
        Some(wrong_schema),
    ] {
        assert!(matches!(
            store.review_revision(edit(&task, &refused.op), || authority.clone()),
            Err(StoreError::InvalidClaim)
        ));
        assert!(matches!(
            store.save_revision(&ticket, correction("changed"), || authority.clone()),
            Err(StoreError::InvalidClaim)
        ));
    }
    drop(store);
    // Move the closed database so *everything* except the canonical root is identical,
    // including the server IDs, operation UUID and confirmation generation.
    let mut other = paths.clone();
    other.user_gold_band_root = paths.user_gold_band_root.with_file_name("other-home");
    fs::rename(&paths.user_gold_band_root, &other.user_gold_band_root).unwrap();
    let peer = DeliveryStore::open(&other).unwrap();
    let local = refused.review(&peer);
    assert_eq!(local.operation, refused.op);
    let result = peer.save_revision(&ticket, correction("foreign"), claim);
    assert!(
        matches!(
            result,
            Err(StoreError::InvalidSource | StoreError::Conflict)
        ),
        "{result:?}"
    );
    assert_eq!(
        observe(&peer, &refused.live, unedited(refused.op.revision)),
        refused.op
    );
    refused.save(&peer, &local.ticket, correction("local"));
}

#[test]
fn ready_intent_unknown_and_accepted_are_not_revision_sources() {
    for reply in [SubmissionReply::Unknown, SubmissionReply::Accepted] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, ready, ids) = creation::ready::pause(&store, &task, None, 2);
        let claim = || Some(live.clone());
        let denied = |op: &Submission| {
            assert!(matches!(
                peer.review_revision(edit(&task, op), claim),
                Err(StoreError::Conflict)
            ));
            assert_eq!(record(&peer, &task).submission.as_ref(), Some(op));
        };
        denied(&ready);
        let terminal = store
            .resume_ready(
                resume(&task, &ready),
                claim,
                |_| {
                    Ok(evidence(
                        &task,
                        ready.revision,
                        &ids.map(ResourceRef::Defect),
                    ))
                },
                never_upload,
                never_create,
                |_| {
                    let intent = record(&peer, &task).submission.unwrap();
                    assert_eq!(intent.state, SubmissionState::Intent);
                    denied(&intent);
                    reply
                },
            )
            .unwrap();
        assert_eq!(
            terminal.state,
            if reply == SubmissionReply::Accepted {
                Accepted
            } else {
                SubmissionState::Unknown
            }
        );
        denied(&terminal);
    }
}

// Each fault targets one receipt in a single-task database.
const MISSING_UPLOAD: &str = "DELETE FROM delivery_uploads WHERE field='report'";
const MISSING_CREATION: &str = "DELETE FROM delivery_defects WHERE ordinal=0";
const OTHER_UPLOAD: &str = "UPDATE delivery_uploads SET attachment_id='72442c29-31a0-4c86-8952-7a3a9ae73070' WHERE field='report'";
const OTHER_CREATION: &str =
    "UPDATE delivery_defects SET defect_id='72442c29-31a0-4c86-8952-7a3a9ae73070' WHERE ordinal=0";
const FAULTS: [&str; 4] = [
    MISSING_UPLOAD,
    MISSING_CREATION,
    OTHER_UPLOAD,
    OTHER_CREATION,
];

// The same higher retry must work with the proven prefix and fail if its only
// receipt disappears. Exercise the control first so fixture errors cannot pass.
#[track_caller]
fn assert_retry_requires_upload(
    fault: &str,
    prepare: impl Fn(&DeliveryStore, &DeliveryTask) -> (SubmissionAuthority, Submission),
) {
    for missing in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, op) = prepare(&store, &task);
        assert_eq!(op.state, Rejected);
        assert_receipts(&store, &task, op.revision, &[]);
        let before = record(&store, &task);
        assert_eq!(before.submission.as_ref(), Some(&op));
        let old = snapshot(&store, &task);
        if missing {
            inject_fault(&store, fault);
        }
        // An upload refusal is not itself a revision source.
        if !matches!(op.step, SubmissionStep::Upload { .. }) {
            let review = store.review_revision(edit(&task, &op), || Some(live.clone()));
            if missing {
                assert!(matches!(review, Err(StoreError::Corrupt)), "{review:?}");
            } else {
                assert_eq!(review.unwrap().operation, op);
            }
        }
        let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
        let turn = store.begin(
            &task,
            live.output_schema.as_deref(),
            retry.source.clone(),
            unedited(op.revision),
        );
        if missing {
            let Err(error) = turn else {
                panic!(
                    "begin replaced {:?} despite the missing upload receipt",
                    op.step
                )
            };
            assert!(
                matches!(error, StoreError::Corrupt | StoreError::Conflict),
                "{error:?}"
            );
            let after = record(&store, &task);
            assert_eq!(after.revision, before.revision);
            assert_eq!(after.source, before.source);
            assert_eq!(after.draft, before.draft);
            assert_eq!(after.submission, Some(op));
            assert_eq!(snapshot(&store, &task), old);
            assert!(old.is_dir());
        } else {
            let turn = turn.unwrap();
            write_result(
                &turn,
                br#"{"conclusion":"blocked","category":"upstream","reason":"retry"}"#,
            );
            let next = store.promote(turn, &retry.finish()).unwrap();
            let after = record(&store, &task);
            assert_eq!(after.revision, next);
            assert_eq!(after.source, retry.source);
            assert_eq!(after.submission, None);
            assert!(matches!(after.draft, Some(Delivery::Blocked { .. })));
        }
    }
}

#[test]
fn revision_boundary_first_creation_rejection_requires_upload_receipt_for_retry() {
    assert_retry_requires_upload(MISSING_UPLOAD, |store, task| {
        let refused = mixed(store, task, 0);
        (refused.live, refused.op)
    });
}

#[test]
fn revision_boundary_begin_rechecks_upload_receipt_after_turn_registration_before_replacement() {
    use rusqlite::hooks::Action;

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let refused = mixed(&store, &task, 0);
    let original = record(&store, &task);
    let old = snapshot(&store, &task);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);

    // The registry and replacement share this connection. Only arm in the INSERT
    // hook; pause preparation of the next BEGIN, after the turn writer committed.
    let armed = Arc::new(AtomicBool::new(false));
    let (paused, release) = atomic::gate_next_begin(&store, Arc::clone(&armed));
    store
        .connection()
        .unwrap()
        .update_hook(Some(move |action, _: &str, table: &str, _: i64| {
            if action == Action::SQLITE_INSERT && table == "delivery_resources" {
                armed.store(true, Ordering::SeqCst);
            }
        }));
    let error = std::thread::scope(|scope| {
        let pending = scope.spawn(|| {
            store
                .begin(
                    &task,
                    original.output_schema.as_deref(),
                    retry.source,
                    original.version(),
                )
                .err()
        });
        paused
            .recv_timeout(WATCHDOG)
            .expect("retry missed the post-registration BEGIN");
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
        assert_eq!(refused.review(&peer).operation, refused.op);
        inject_fault(&peer, MISSING_UPLOAD);
        release.send(()).expect("replacement gate expired");
        pending.join().unwrap()
    });
    assert!(
        matches!(error, Some(StoreError::Corrupt | StoreError::Conflict)),
        "begin after receipt deletion: {error:?}"
    );
    let after = record(&peer, &task);
    assert_eq!(after.revision, original.revision);
    assert_eq!(after.task, original.task);
    assert_eq!(after.output_schema, original.output_schema);
    assert_eq!(after.source, original.source);
    assert_eq!(after.manual_only, original.manual_only);
    assert_eq!(after.draft, original.draft);
    assert_eq!(after.submission, Some(refused.op));
    assert_eq!(snapshot(&peer, &task), old);
    let mut report = peer
        .open_attachment(
            &task.owner,
            &task.remote_task_id,
            original.revision,
            "report",
        )
        .unwrap();
    let mut bytes = [0; REPORT.len()];
    report.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes.as_slice(), REPORT);
}

fn publish_file_fail(
    store: &DeliveryStore,
    task: &DeliveryTask,
    schema: &[u8],
    fields: &[&str],
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, Some(schema), f.source.clone(), unedited(0))
        .unwrap();
    let mut body = json!({"conclusion":"fail", "reason":"x", "fields":{}});
    for &field in fields {
        let name = format!("{field}.bin");
        fs::write(turn.path().join("files").join(&name), REPORT).unwrap();
        body["fields"][field] = json!({"file":name});
    }
    write_result(&turn, &serde_json::to_vec(&body).unwrap());
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, Some(schema)), revision)
}

#[test]
fn revision_boundary_conclusion_rejection_without_creations_requires_upload_receipt_for_retry() {
    assert_retry_requires_upload(MISSING_UPLOAD, |store, task| {
        let (live, revision) = publish_file_fail(store, task, REPORT_SCHEMA, &["report"]);
        let op = store
            .submit(
                command(task, unedited(revision), Explicit),
                || Some(live.clone()),
                never_verify,
                |request| upload_report(request, Uuid::new_v4()),
                never_create,
                |_| SubmissionReply::Rejected,
            )
            .unwrap();
        assert_eq!(op.step, Conclusion);
        (live, op)
    });
}

#[test]
fn revision_boundary_second_upload_rejection_requires_only_the_confirmed_prefix_for_retry() {
    let schema = br#"[{"key":"z","type":"file"},{"key":"a","type":"file"}]"#;
    assert_retry_requires_upload(
        "DELETE FROM delivery_uploads WHERE field='a'",
        |store, task| {
            let (live, revision) = publish_file_fail(store, task, schema, &["z", "a"]);
            let mut attempts = Vec::new();
            let op = store
                .submit(
                    command(task, unedited(revision), Explicit),
                    || Some(live.clone()),
                    never_verify,
                    |request| {
                        attempts.push(request.field.to_owned());
                        if request.field == "z" {
                            return UploadReply::Rejected;
                        }
                        assert_eq!(request.field, "a");
                        let mut bytes = [0; REPORT.len()];
                        request.reader.read_exact(&mut bytes).unwrap();
                        assert_eq!(bytes.as_slice(), REPORT);
                        UploadReply::Confirmed(UploadConfirmation {
                            task: task.clone(),
                            revision,
                            operation_id: request.operation_id,
                            field: request.field.into(),
                            attachment_id: Uuid::new_v4(),
                        })
                    },
                    never_create,
                    never_send,
                )
                .unwrap();
            assert_eq!(attempts, ["a", "z"]);
            assert_eq!(op.step, SubmissionStep::Upload { field: "z".into() });
            let confirmed = store
                .connection()
                .unwrap()
                .prepare("SELECT field FROM delivery_uploads")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(confirmed, ["a"]);
            (live, op)
        },
    );
}

#[test]
fn review_requires_all_uploads_and_an_exact_contiguous_creation_prefix() {
    for (done, fault) in [
        (1, MISSING_UPLOAD),
        (1, MISSING_CREATION),
        (2, MISSING_CREATION),
        (1, "UPDATE delivery_defects SET ordinal=1 WHERE ordinal=0"),
        (
            1,
            "UPDATE delivery_defects SET origin_revision=origin_revision-1",
        ),
        (
            1,
            "UPDATE delivery_defects SET defect_id='153154f9-aa5f-49ea-b808-bb495d4614d7'",
        ),
        (
            1,
            "UPDATE delivery_uploads SET digest=zeroblob(32) WHERE field='report'",
        ),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let refused = mixed(&store, &task, done);
        inject_fault(&store, fault);
        let result = store.review_revision(edit(&task, &refused.op), || Some(refused.live.clone()));
        assert!(matches!(result, Err(StoreError::Corrupt)), "{fault}");
        assert_eq!(record(&store, &task).submission, Some(refused.op));
    }
}

#[test]
fn receipt_changes_after_review_cannot_become_the_new_baseline() {
    for fault in FAULTS {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let refused = mixed(&store, &task, 1);
        let view = refused.review(&store);
        let before = record(&store, &task);
        let dir = snapshot(&store, &task);
        inject_fault(&store, fault);
        let result = store.save_revision(&view.ticket, correction("edit"), || {
            Some(refused.live.clone())
        });
        assert!(
            matches!(result, Err(StoreError::Corrupt | StoreError::Conflict)),
            "{fault}: {result:?}"
        );
        let after = record(&store, &task);
        assert_eq!(after.draft, before.draft);
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.submission, before.submission);
        assert!(!after.manual_only);
        assert_eq!(snapshot(&store, &task), dir);
    }
}

fn remove_remaining(store: &DeliveryStore, refused: &Refusal, ordinary: &[Uuid]) -> u64 {
    let view = refused.review(store);
    assert_eq!(view.bug_ids, ordinary);
    assert_eq!(view.locked_bug_ids, refused.ids);
    let changes = RevisionChanges {
        proposals: [(1, None)].into(),
        ..Default::default()
    };
    let next = refused.save(store, &view.ticket, changes);
    let Some(Delivery::Fail {
        defects, bug_ids, ..
    }) = record(store, &refused.live.task).draft
    else {
        panic!("not Fail")
    };
    assert!(defects.is_empty());
    assert_eq!(bug_ids, [ordinary, &refused.ids].concat());
    next
}

#[test]
fn a_manual_report_without_proposals_rechecks_both_receipts_before_and_after_verification() {
    for fault in FAULTS
        .into_iter()
        .chain(["UPDATE delivery_uploads SET revision=revision-1 WHERE field='report'"])
    {
        for during_verification in [false, true] {
            let (_tmp, paths, task) = setup();
            let store = DeliveryStore::open(&paths).unwrap();
            let refused = mixed(&store, &task, 1);
            let next = remove_remaining(&store, &refused, &existing());
            let original = record(&store, &task);
            let peer = DeliveryStore::open(&paths).unwrap();
            if !during_verification {
                inject_fault(&peer, fault);
            }
            let mut verified = false;
            let result = store.submit(
                command(&task, unedited(next), Explicit),
                || Some(refused.live.clone()),
                |request| {
                    verified = true;
                    if during_verification {
                        inject_fault(&peer, fault);
                    }
                    verify_mixed(request, &task, next, refused.report.unwrap(), &refused.ids)
                },
                never_upload,
                never_create,
                never_send,
            );
            assert_eq!(verified, during_verification, "{fault}");
            assert!(
                matches!(result, Err(StoreError::Corrupt)),
                "{fault}: {result:?}"
            );
            assert!(!has_operation(&store));
            if fault == MISSING_CREATION {
                // Deleting the only historical creation is not proof that none was made.
                let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
                assert!(matches!(
                    peer.begin(
                        &task,
                        original.output_schema.as_deref(),
                        retry.source,
                        unedited(next)
                    ),
                    Err(StoreError::Corrupt | StoreError::Conflict)
                ));
                let preserved = record(&peer, &task);
                assert_eq!(preserved.revision, next);
                assert_eq!(preserved.draft, original.draft);
                assert_eq!(preserved.source, original.source);
                assert!(preserved.manual_only);
            }
        }
    }
}

#[test]
fn revision_boundary_begin_checks_issue_and_schema_before_diagnosing_a_missing_manual_proof() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let refused = bare(&store, &task, 0);
    let ticket = refused.review(&store).ticket;
    let next = refused.save(&store, &ticket, correction("manual"));
    let mut other = task.clone();
    other.owner.issue_id = Some("issue-2".into());
    assert_eq!(
        store::key(&other.owner, &other.remote_task_id).unwrap(),
        store::key(&task.owner, &task.remote_task_id).unwrap()
    );
    inject_fault(&store, "UPDATE deliveries SET revision_proof=NULL");

    let begin = |requested: &DeliveryTask, schema: Option<&[u8]>| {
        let retry = DirectFixture::new(&requested.owner, "prompt-1", 1);
        store
            .begin(requested, schema, retry.source, unedited(next))
            .err()
    };
    let wrong_issue = begin(&other, None);
    let wrong_schema = begin(&task, Some(br#"[{"key":"extra","type":"text"}]"#));
    let original = begin(&task, None);
    assert!(
        matches!(
            (&wrong_issue, &wrong_schema, &original),
            (
                Some(StoreError::Conflict),
                Some(StoreError::Conflict),
                Some(StoreError::Corrupt)
            )
        ),
        "issue={wrong_issue:?}, schema={wrong_schema:?}, original={original:?}"
    );
}

#[test]
fn revision_boundary_begin_with_max_revision_is_conflict_without_persisting_a_turn() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let error = store.begin(&task, None, f.source, unedited(u64::MAX)).err();
    assert!(
        store
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .is_none()
    );
    assert!(!has_operation(&store));
    let reserved: bool = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_resources)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!reserved);
    assert!(matches!(error, Some(StoreError::Conflict)), "{error:?}");
}

#[test]
fn manual_only_and_the_saved_proof_must_agree_even_without_local_files_or_proposals() {
    for manual in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = if manual {
            let refused = bare(&store, &task, 1);
            let revision = remove_remaining(&store, &refused, &[]);
            inject_fault(&store, "UPDATE deliveries SET revision_proof=NULL");
            (refused.live, revision)
        } else {
            let published = publish(
                &store,
                &task,
                None,
                br#"{"conclusion":"fail","reason":"incorrect"}"#,
            );
            inject_fault(&store, "UPDATE deliveries SET revision_proof=zeroblob(32)");
            published
        };
        let result = store.submit(
            command(&task, unedited(revision), Explicit),
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        );
        assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
        assert!(!has_operation(&store));
    }
}

#[test]
fn ready_continuation_rechecks_history_separately_from_the_current_creation() {
    for during_verification in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let refused = bare(&store, &task, 1);
        let next = refused.save(
            &store,
            &refused.review(&store).ticket,
            RevisionChanges::default(),
        );
        let ticket = approve(&store, &refused.live, next);
        let valid = Cell::new(true);
        let second = Uuid::new_v4();
        let ready = store
            .submit(
                approved(&task, &ticket),
                || valid.get().then(|| refused.live.clone()),
                |_| {
                    Ok(evidence(
                        &task,
                        next,
                        &[ResourceRef::Defect(refused.ids[0])],
                    ))
                },
                never_upload,
                |request| {
                    valid.set(false);
                    created(request, second)
                },
                never_send,
            )
            .unwrap();
        assert_eq!(ready.state, Ready);
        let lose_history = || {
            inject_fault(
                &peer,
                "DELETE FROM delivery_defects WHERE origin_revision < (SELECT revision FROM deliveries)",
            )
        };
        if !during_verification {
            lose_history();
        }
        let mut verified = false;
        let result = store.resume_ready(
            resume(&task, &ready),
            || Some(refused.live.clone()),
            |_| {
                verified = true;
                if during_verification {
                    lose_history();
                }
                Ok(evidence(
                    &task,
                    next,
                    &[refused.ids[0], second].map(ResourceRef::Defect),
                ))
            },
            never_upload,
            never_create,
            never_send,
        );
        assert_eq!(verified, during_verification);
        assert!(matches!(result, Err(StoreError::Corrupt)), "{result:?}");
        assert_eq!(record(&store, &task).submission, Some(ready));
        assert_receipts(&store, &task, next, &[second]);
    }
}
