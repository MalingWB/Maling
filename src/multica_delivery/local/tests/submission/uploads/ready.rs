use super::*;
use SubmissionState::{Accepted, Intent, NotSent, Ready, Rejected, Unknown};
use std::collections::BTreeSet;

mod contention;
mod integrity;

fn resume<'a>(task: &'a DeliveryTask, op: &'a Submission) -> ResumeReadyCommand<'a> {
    assert!(matches!(op.step, SubmissionStep::Upload { .. }));
    ResumeReadyCommand {
        task,
        expected_revision: op.revision,
        operation_id: op.operation_id,
        expected_step: &op.step,
    }
}

fn accepted(op: &Submission) -> Submission {
    Submission {
        step: SubmissionStep::Conclusion,
        state: Accepted,
        ..*op
    }
}

// The two original references are independent of the IDs assigned by the uploader.
fn required(confirmed: &[Uuid]) -> Vec<ResourceRef> {
    let id = Uuid::parse_str(ID).unwrap();
    let mut refs = vec![ResourceRef::Attachment(id), ResourceRef::Defect(id)];
    refs.extend(confirmed.iter().copied().map(ResourceRef::Attachment));
    refs
}

fn pause_pair(
    store: &DeliveryStore,
    task: &DeliveryTask,
    mode: SubmissionMode,
    after: &str,
) -> (SubmissionAuthority, Submission, [Uuid; 2]) {
    let (live, revision) = publish_pair(store, task, true);
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let valid = Cell::new(true);
    let mut uploaded = 0;
    let mut operation = None;
    let op = store
        .submit(
            command(task, unedited(revision), mode),
            || valid.get().then(|| live.clone()),
            |_| Ok(evidence(task, revision, &required(&[]))),
            |request| {
                let (field, bytes) = [
                    ("a", b"producer bytes".as_slice()),
                    ("z", b"last\0file".as_slice()),
                ][uploaded];
                assert_eq!(request.field, field);
                assert_eq!(
                    *operation.get_or_insert(request.operation_id),
                    request.operation_id
                );
                let reply = consume(request, bytes, ids[uploaded]);
                uploaded += 1;
                valid.set(field != after);
                reply
            },
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(operation, Some(op.operation_id));
    assert_eq!((op.state, op.revision, op.mode), (Ready, revision, mode));
    assert_eq!(op.step, upload_step(after));
    assert_eq!(record(store, task).submission.as_ref(), Some(&op));
    (live, op, ids)
}

#[track_caller]
fn denied(
    store: &DeliveryStore,
    cmd: ResumeReadyCommand<'_>,
    live: Option<&SubmissionAuthority>,
) -> StoreError {
    store
        .resume_ready(
            cmd,
            || live.cloned(),
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .expect_err("unexpected continuation")
}

#[test]
fn reopening_after_first_or_last_confirmation_only_sends_the_missing_steps() {
    for (mode, after, done) in [(Automatic, "a", 1), (Explicit, "z", 2)] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, ready, ids) = pause_pair(&store, &task, mode, after);
        let original = record(&store, &task).draft.unwrap();
        drop(store);
        let store = DeliveryStore::open(&paths).unwrap();
        assert_eq!(record(&store, &task).submission.as_ref(), Some(&ready));
        assert_eq!(receipts(&store), done);
        assert_eq!(observe(&store, &live, unedited(ready.revision)), ready);
        let observed = store
            .submit(
                command(&task, unedited(ready.revision), Automatic),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                never_send,
            )
            .unwrap();
        assert_eq!(observed, ready);

        let refs = required(&ids[..done]);
        let mut expected = original.clone();
        let Delivery::Fail { fields, .. } = &mut expected else {
            unreachable!()
        };
        for (field, id) in ["a", "z"].into_iter().zip(ids) {
            *fields.get_mut(field).unwrap() = FieldValue::Text(id.to_string());
        }
        let verified = Cell::new(false);
        let mut uploaded = 0;
        let mut sent = None;
        let completed = store
            .resume_ready(
                resume(&task, &ready),
                || Some(live.clone()),
                |request| {
                    assert_eq!((request.task, request.revision), (&task, ready.revision));
                    assert_eq!(
                        request.references,
                        &BTreeSet::from_iter(refs.iter().copied())
                    );
                    verified.set(true);
                    Ok(evidence(&task, ready.revision, &refs))
                },
                |request| {
                    assert!(verified.get());
                    assert_eq!((done, uploaded), (1, 0));
                    assert_eq!((request.task, request.revision), (&task, ready.revision));
                    assert_eq!(
                        (request.operation_id, request.field),
                        (ready.operation_id, "z")
                    );
                    uploaded += 1;
                    consume(request, b"last\0file", ids[1])
                },
                never_create,
                |request| {
                    assert!(verified.get());
                    assert_eq!((request.task, request.revision), (&task, ready.revision));
                    assert_eq!(request.delivery, &expected);
                    sent = Some(request.operation_id);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!((uploaded, sent), (2 - done, Some(ready.operation_id)));
        assert_eq!(receipts(&store), 2);
        assert_eq!(completed, accepted(&ready));
        assert!(matches!(
            denied(&store, resume(&task, &ready), Some(&live)),
            StoreError::Conflict
        ));
        drop(store);
        assert_accepted_after_reopen(&paths, &live, &original, &completed);
    }
}

#[test]
fn continuation_requires_the_exact_checkpoint_and_a_current_claim() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, ready, ids) = pause_pair(&store, &task, Automatic, "a");
    let wrong_field = upload_step("z");
    for cmd in [
        ResumeReadyCommand {
            expected_revision: ready.revision - 1,
            ..resume(&task, &ready)
        },
        ResumeReadyCommand {
            operation_id: Uuid::new_v4(),
            ..resume(&task, &ready)
        },
        ResumeReadyCommand {
            expected_step: &wrong_field,
            ..resume(&task, &ready)
        },
    ] {
        assert!(matches!(
            denied(&store, cmd, Some(&live)),
            StoreError::Conflict
        ));
    }
    let mut later = live.clone();
    later.task.flow_round += 1;
    assert!(matches!(
        denied(&store, resume(&later.task, &ready), Some(&later)),
        StoreError::InvalidClaim
    ));
    for stale in [
        None,
        Some(later),
        Some(SubmissionAuthority {
            start_confirmed: false,
            ..live.clone()
        }),
        Some(SubmissionAuthority {
            source: DirectFixture::new(&task.owner, "prompt-1", 1).source,
            ..live.clone()
        }),
        Some(SubmissionAuthority {
            output_schema: Some(REPORT_SCHEMA.to_vec()),
            ..live.clone()
        }),
    ] {
        assert!(matches!(
            denied(&store, resume(&task, &ready), stale.as_ref()),
            StoreError::InvalidClaim
        ));
    }
    let refs = required(&ids[..1]);
    for fault in [
        "unavailable",
        "missing confirmed",
        "missing originals",
        "other issue",
        "revoked",
    ] {
        let valid = Cell::new(true);
        let result = store.resume_ready(
            resume(&task, &ready),
            || valid.get().then(|| live.clone()),
            |_| {
                let mut proof = evidence(&task, ready.revision, &refs);
                match fault {
                    "unavailable" => return Err(VerificationError::Unavailable),
                    "missing confirmed" => proof.bindings.truncate(2),
                    "missing originals" => proof.bindings = proof.bindings.split_off(2),
                    "other issue" => proof.bindings[2].issue_id = "other".into(),
                    "revoked" => valid.set(false),
                    _ => unreachable!(),
                }
                Ok(proof)
            },
            never_upload,
            never_create,
            never_send,
        );
        let error = result.unwrap_err();
        assert!(
            match fault {
                "unavailable" => matches!(
                    error,
                    StoreError::Verification(VerificationError::Unavailable)
                ),
                "revoked" => matches!(error, StoreError::InvalidClaim),
                _ => matches!(
                    error,
                    StoreError::Verification(VerificationError::Unverified)
                ),
            },
            "{fault}: {error:?}"
        );
        assert_eq!(record(&store, &task).submission.as_ref(), Some(&ready));
        assert_eq!(receipts(&store), 1);
    }
}

#[test]
fn only_a_new_ready_checkpoint_can_continue_after_an_interrupted_successor() {
    for state in [Intent, Unknown, Rejected, NotSent, Ready] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, first, ids) = pause_pair(&store, &task, Automatic, "a");
        let veto = veto_next_commit(&store, false);
        let uploaded = Cell::new(false);
        let result = store.resume_ready(
            resume(&task, &first),
            || {
                let revoked = match state {
                    NotSent => record(&peer, &task)
                        .submission
                        .is_some_and(|op| op.state == Intent && op.step == upload_step("z")),
                    Ready => uploaded.get(),
                    _ => false,
                };
                (!revoked).then(|| live.clone())
            },
            |_| Ok(evidence(&task, first.revision, &required(&ids[..1]))),
            |request| {
                assert_eq!(
                    (request.field, request.operation_id),
                    ("z", first.operation_id)
                );
                assert!(!uploaded.replace(true));
                let confirmation = consume(request, b"last\0file", ids[1]);
                match state {
                    Intent => {
                        veto.store(true, Ordering::SeqCst);
                        confirmation
                    }
                    Unknown => UploadReply::Unknown,
                    Rejected => UploadReply::Rejected,
                    Ready => confirmation,
                    _ => unreachable!(),
                }
            },
            never_create,
            never_send,
        );
        let next = Submission {
            state,
            step: upload_step("z"),
            ..first.clone()
        };
        assert_eq!(uploaded.get(), state != NotSent);
        if state == Intent {
            assert!(matches!(result, Err(StoreError::Sqlite(_))), "{result:?}");
            assert!(!veto.load(Ordering::SeqCst));
        } else {
            assert_eq!(result.unwrap(), next);
        }
        drop((peer, store));
        let store = DeliveryStore::open(&paths).unwrap();
        assert_eq!(record(&store, &task).submission.as_ref(), Some(&next));
        assert_eq!(observe(&store, &live, unedited(first.revision)), next);
        assert!(matches!(
            denied(&store, resume(&task, &first), Some(&live)),
            StoreError::Conflict
        ));
        if state == Ready {
            let completed = store
                .resume_ready(
                    resume(&task, &next),
                    || Some(live.clone()),
                    |_| Ok(evidence(&task, first.revision, &required(&ids))),
                    never_upload,
                    never_create,
                    |_| SubmissionReply::Accepted,
                )
                .unwrap();
            assert_eq!(completed, accepted(&first));
            assert_eq!(receipts(&store), 2);
        } else {
            assert!(matches!(
                denied(&store, resume(&task, &next), Some(&live)),
                StoreError::Conflict
            ));
            assert_eq!(record(&store, &task).submission, Some(next));
            assert_eq!(receipts(&store), 1);
        }
    }
}
