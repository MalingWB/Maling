use super::*;

// Lose the live claim in the selected transport, never by counting live() invocations.
// done == 0 is the upload checkpoint immediately before the first creation.
pub(in super::super) fn pause(
    store: &DeliveryStore,
    task: &DeliveryTask,
    report: Option<Uuid>,
    done: usize,
) -> (SubmissionAuthority, Submission, [Uuid; 2]) {
    let (live, revision) = if report.is_some() {
        publish_mixed(store, task, 0, 0)
    } else {
        publish(store, task, None, PAIR)
    };
    let ticket = approve(store, &live, revision);
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let valid = Cell::new(true);
    let mut count = 0;
    let ready = store
        .submit(
            approved(task, &ticket),
            || valid.get().then(|| live.clone()),
            |_| {
                assert!(report.is_some());
                Ok(evidence(task, revision, &mixed_refs(None, &[])))
            },
            |request| {
                valid.set(done != 0);
                upload_report(request, report.unwrap())
            },
            |request| {
                assert_eq!(request.ordinal, count);
                assert!(count < done);
                let id = ids[count];
                count += 1;
                valid.set(count < done);
                created(request, id)
            },
            never_send,
        )
        .unwrap();
    assert_eq!(count, done);
    assert_eq!(
        (ready.state, ready.mode, ready.revision),
        (Ready, Explicit, revision)
    );
    let expected = if done == 0 {
        SubmissionStep::Upload {
            field: "report".into(),
        }
    } else {
        CreateDefect { ordinal: done - 1 }
    };
    assert_eq!(ready.step, expected);
    assert_receipts(store, task, revision, &ids[..done]);
    (live, ready, ids)
}

fn denied(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    cmd: ResumeReadyCommand<'_>,
) -> StoreError {
    store
        .resume_ready(
            cmd,
            || Some(live.clone()),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .expect_err("unexpected continuation")
}

#[test]
fn reopening_after_upload_first_or_last_creation_verifies_every_reference_and_sends_only_the_suffix()
 {
    for done in 0..=2 {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let report = Uuid::new_v4();
        let (live, ready, ids) = pause(&store, &task, Some(report), done);
        let original = record(&store, &task).draft.unwrap();
        drop(store);
        let store = DeliveryStore::open(&paths).unwrap();
        let claim = || Some(live.clone());
        assert_eq!(observe(&store, &live, unedited(ready.revision)), ready);
        assert_receipts(&store, &task, ready.revision, &ids[..done]);
        let stale = CreateDefect {
            ordinal: if done == 1 { 1 } else { 0 },
        };
        let wrong_step = ResumeReadyCommand {
            expected_step: &stale,
            ..resume(&task, &ready)
        };
        assert!(matches!(
            denied(&store, &live, wrong_step),
            StoreError::Conflict
        ));
        let refs = mixed_refs(Some(report), &ids[..done]);
        let required = BTreeSet::from_iter(refs.iter().copied());
        let invalid = store.resume_ready(
            resume(&task, &ready),
            claim,
            |request| {
                assert_eq!(request.references, &required);
                // Misdirect only the most recently confirmed object, not an original reference.
                let mut proof = evidence(&task, ready.revision, &refs);
                proof.bindings.last_mut().unwrap().issue_id = "issue-2".into();
                Ok(proof)
            },
            never_upload,
            never_create,
            never_send,
        );
        assert!(matches!(
            invalid,
            Err(StoreError::Verification(VerificationError::Unverified))
        ));
        assert_eq!(record(&store, &task).submission.as_ref(), Some(&ready));

        let verified = Cell::new(false);
        let mut next = done;
        let mut sent = None;
        let op = store
            .resume_ready(
                resume(&task, &ready),
                claim,
                |request| {
                    assert_eq!((request.task, request.revision), (&task, ready.revision));
                    assert_eq!(request.references, &required);
                    verified.set(true);
                    Ok(evidence(&task, ready.revision, &refs))
                },
                never_upload,
                |request| {
                    assert!(verified.get());
                    assert_eq!((request.task, request.revision), (&task, ready.revision));
                    assert_eq!(
                        (request.operation_id, request.ordinal),
                        (ready.operation_id, next)
                    );
                    let id = ids[next];
                    next += 1;
                    created(request, id)
                },
                |request| {
                    assert!(verified.get());
                    assert_eq!((request.task, request.revision), (&task, ready.revision));
                    assert_eq!(request.delivery, &mixed_conclusion(report, &ids));
                    sent = Some(request.operation_id);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!((next, sent), (ids.len(), Some(ready.operation_id)));
        assert_eq!(
            op,
            Submission {
                state: Accepted,
                step: Conclusion,
                ..ready.clone()
            }
        );
        assert_receipts(&store, &task, ready.revision, &ids);
        assert!(matches!(
            denied(&store, &live, resume(&task, &ready)),
            StoreError::Conflict
        ));
        drop(store);
        assert_accepted_after_reopen(&paths, &live, &original, &op);
    }
}

#[test]
fn preflight_fence_resume_after_claim_loss() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let report = Uuid::new_v4();
    let (live, ready, ids) = pause(&store, &task, Some(report), 1);
    let refs = mixed_refs(Some(report), &ids[..1]);
    let valid = AtomicBool::new(true);
    let mut verifications = 0;
    let ((), result) = race_at_read(
        &store,
        PREFLIGHT_RECEIPT,
        || valid.store(false, Ordering::SeqCst),
        || {
            store.resume_ready(
                resume(&task, &ready),
                || valid.load(Ordering::SeqCst).then(|| live.clone()),
                |_| {
                    verifications += 1;
                    Ok(evidence(&task, ready.revision, &refs))
                },
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
    assert_eq!(record(&peer, &task).submission.as_ref(), Some(&ready));
    assert_receipts(&peer, &task, ready.revision, &ids[..1]);
    assert_eq!(verifications, 0, "resume verified after losing its claim");
}

#[test]
fn stale_resume_after_peer_conclusion_does_not_reverify() {
    assert_stale_resume_after_peer_conclusion(Some(Uuid::new_v4()));
}

#[test]
fn preflight_fence_snapshotless_stale_resume_is_conflict_not_corrupt() {
    assert_stale_resume_after_peer_conclusion(None);
}

#[track_caller]
fn assert_stale_resume_after_peer_conclusion(report: Option<Uuid>) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, ready, ids) = pause(&store, &task, report, 2);
    let (refs, expected) = match report {
        Some(id) => (mixed_refs(report, &ids), mixed_conclusion(id, &ids)),
        None => (
            ids.map(Defect).to_vec(),
            Delivery::Fail {
                fields: Default::default(),
                reason: "mismatch".into(),
                note: Some("compare".into()),
                defects: vec![],
                bug_ids: ids.to_vec(),
            },
        ),
    };
    let mut stale_verifications = 0;
    let mut peer_verifications = 0;
    let mut conclusions = 0;
    // The initial Ready projection omits attachments. Preparing the manifest is
    // after that read but before the snapshot lock; only the peer may run here.
    let manifest = AuthAction::Read {
        table_name: "deliveries",
        column_name: "attachments",
    };
    let (winner, stale) =
        race_at_read(
            &store,
            manifest,
            || {
                // Only the conclusion remains, so none of the receipts will change.
                let winner = peer
                    .resume_ready(
                        resume(&task, &ready),
                        || Some(live.clone()),
                        |request| {
                            peer_verifications += 1;
                            assert_eq!((request.task, request.revision), (&task, ready.revision));
                            assert_eq!(
                                request.references,
                                &BTreeSet::from_iter(refs.iter().copied())
                            );
                            Ok(evidence(&task, ready.revision, &refs))
                        },
                        never_upload,
                        never_create,
                        |request| {
                            assert_eq!((request.task, request.revision), (&task, ready.revision));
                            assert_eq!(request.operation_id, ready.operation_id);
                            assert_eq!(request.delivery, &expected);
                            conclusions += 1;
                            SubmissionReply::Accepted
                        },
                    )
                    .unwrap();
                if report.is_none() {
                    // The slot disappeared through normal completion, not a damaged Ready record.
                    let registered: bool = peer.connection().unwrap().query_row(
                "SELECT EXISTS(SELECT 1 FROM delivery_resources WHERE kind=?1 AND id=?2)",
                params![resources::EXECUTION, ready.operation_id.to_string()],
                |row| row.get(0),
            ).unwrap();
                    assert!(!registered, "the peer has not released its execution slot");
                }
                winner
            },
            || {
                store.resume_ready(
                    resume(&task, &ready),
                    || Some(live.clone()),
                    |_| {
                        stale_verifications += 1;
                        Ok(evidence(&task, ready.revision, &refs))
                    },
                    never_upload,
                    never_create,
                    never_send,
                )
            },
        );
    assert_eq!(peer_verifications, 1);
    assert_eq!(conclusions, 1);
    assert_eq!(
        winner,
        Submission {
            state: Accepted,
            step: Conclusion,
            ..ready
        }
    );
    assert_receipts(&store, &task, winner.revision, &ids);
    assert_eq!(record(&store, &task).submission, Some(winner));
    assert_eq!(
        stale_verifications, 0,
        "stale resume reverified an accepted operation"
    );
    assert!(matches!(stale, Err(StoreError::Conflict)), "{stale:?}");
}

#[test]
fn mixed_ready_proof_binds_the_confirmation_generation_and_exact_created_prefix() {
    for (done, damage) in [
        (
            0,
            "UPDATE deliveries SET confirmation_generation=confirmation_generation+2 WHERE defects_confirmed=1",
        ),
        (
            1,
            "UPDATE deliveries SET confirmation_generation=confirmation_generation+2 WHERE defects_confirmed=1",
        ),
        (2, "DELETE FROM delivery_defects WHERE ordinal=0"),
        (
            2,
            "UPDATE delivery_defects SET defect_id='624af397-0536-482f-912b-7b617ac97bc8' WHERE ordinal=0",
        ),
        (1, "DELETE FROM delivery_uploads WHERE field='report'"),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, ready, _) = pause(&store, &task, Some(Uuid::new_v4()), done);
        // One row in this isolated, genuinely confirmed batch only. Keep the original proof.
        inject_fault(&store, damage);
        drop(store);
        let store = DeliveryStore::open(&paths).unwrap();
        let error = denied(&store, &live, resume(&task, &ready));
        assert!(matches!(error, StoreError::Corrupt), "{damage}: {error:?}");
        assert_eq!(record(&store, &task).submission, Some(ready));
    }
}

#[test]
fn a_receipt_lost_during_verification_cannot_be_recreated_by_the_resume_writer() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, ready, ids) = pause(&store, &task, None, 1);
    let mut verified = false;
    let result = store.resume_ready(
        resume(&task, &ready),
        || Some(live.clone()),
        |request| {
            let refs = [Defect(ids[0])];
            assert_eq!(request.references, &BTreeSet::from(refs));
            // Delete only the already-verified prefix between preflight and writer admission.
            inject_fault(&peer, "DELETE FROM delivery_defects WHERE ordinal=0");
            verified = true;
            Ok(evidence(&task, ready.revision, &refs))
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(verified);
    assert!(
        matches!(result, Err(StoreError::Corrupt | StoreError::Conflict)),
        "{result:?}"
    );
    assert_eq!(record(&peer, &task).submission, Some(ready));
}

#[test]
fn a_snapshotless_resume_excludes_only_the_same_operation_during_verification() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, ready, ids) = pause(&store, &task, None, 1);
    let mut other = task.clone();
    other.remote_task_id.push_str("-other");
    let (second, last, other_ids) = pause(&peer, &other, None, 2);
    let compete = || {
        // The active verifier cannot hold the connection, the writer or a global lock.
        assert_eq!(record(&store, &task).submission.as_ref(), Some(&ready));
        let error = denied(&peer, &live, resume(&task, &ready));
        assert!(matches!(error, StoreError::Conflict), "{error:?}");
        let complete = peer
            .resume_ready(
                resume(&other, &last),
                || Some(second.clone()),
                |request| {
                    let refs = other_ids.map(Defect);
                    assert_eq!(request.references, &BTreeSet::from(refs));
                    Ok(evidence(&other, last.revision, &refs))
                },
                never_upload,
                never_create,
                |request| {
                    assert_eq!(
                        (request.task, request.operation_id),
                        (&other, last.operation_id)
                    );
                    assert!(
                        matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                    if defects.is_empty() && bug_ids.as_slice() == other_ids)
                    );
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!(
            complete,
            Submission {
                state: Accepted,
                step: Conclusion,
                ..last
            }
        );
    };
    let mut next = None;
    let winner = std::thread::scope(|scope| {
        store.resume_ready(
            resume(&task, &ready),
            || Some(live.clone()),
            |request| {
                let refs = [Defect(ids[0])];
                assert_eq!(request.references, &BTreeSet::from(refs));
                let (tx, rx) = mpsc::channel();
                scope.spawn(move || {
                    compete();
                    let _ = tx.send(());
                });
                rx.recv_timeout(WATCHDOG)
                    .expect("resume blocked another store");
                Ok(evidence(&task, ready.revision, &refs))
            },
            never_upload,
            |request| {
                assert_eq!(next.replace(request.ordinal), None);
                assert_eq!(request.operation_id, ready.operation_id);
                created(request, ids[1])
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                    if defects.is_empty() && bug_ids.as_slice() == ids)
                );
                SubmissionReply::Accepted
            },
        )
    })
    .unwrap();
    assert_eq!(next, Some(1));
    assert_eq!(
        winner,
        Submission {
            state: Accepted,
            step: Conclusion,
            ..ready
        }
    );
    assert_receipts(&store, &task, winner.revision, &ids);
}
