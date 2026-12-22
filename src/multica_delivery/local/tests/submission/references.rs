use super::*;
use crate::multica_delivery::MAX_DELIVERY_BYTES;
use ResourceRef::{Attachment, BlockingIssue, Defect};
use VerificationError::{Unavailable, Unverified};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Instant;
use uuid::Uuid;

// The fixture, not the verifier's input, supplies the expected task, version and bindings.
pub(super) fn evidence(
    task: &DeliveryTask,
    revision: u64,
    references: &[ResourceRef],
) -> VerificationEvidence {
    let issue_id = task.owner.issue_id.as_ref().unwrap();
    VerificationEvidence {
        task: task.clone(),
        revision,
        bindings: references
            .iter()
            .map(|&reference| ResourceBinding {
                reference,
                issue_id: issue_id.clone(),
            })
            .collect(),
    }
}

#[track_caller]
fn assert_verification_error(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    revision: u64,
    reply: Result<VerificationEvidence, VerificationError>,
    expected: VerificationError,
) {
    let mut called = false;
    let result = store.submit(
        command(&live.task, unedited(revision), Automatic),
        || Some(live.clone()),
        |request| {
            called = true;
            assert_eq!(request.task, &live.task);
            assert_eq!(request.revision, revision);
            reply
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(called);
    assert!(
        matches!(&result, Err(StoreError::Verification(error)) if error == &expected),
        "{result:?}"
    );
    assert!(!has_operation(store));
}

#[test]
fn every_conclusion_requires_exact_issue_evidence_before_sending_the_original_draft() {
    let id = Uuid::parse_str(ID).unwrap();
    let mixed = br#"[{"key":"report","type":"file"},{"key":"copy","type":"file"},
        {"key":"url","type":"file"},{"key":"text","type":"text"}]"#;
    for (schema, result, expected) in [
        (
            Some(REPORT_SCHEMA),
            json!({"conclusion":"pass", "fields":{"report":ID}}),
            vec![Attachment(id)],
        ),
        (
            Some(REPORT_SCHEMA),
            json!({"conclusion":"fail", "reason":"mismatch", "fields":{"report":ID}}),
            vec![Attachment(id)],
        ),
        (
            None,
            json!({"conclusion":"fail", "reason":"mismatch", "bug_ids":[ID]}),
            vec![Defect(id)],
        ),
        (
            Some(REPORT_SCHEMA),
            json!({"conclusion":"blocked", "category":"issue", "reason":"waiting",
            "block_issue_id":ID}),
            vec![BlockingIssue(id)],
        ),
        // Two spellings of one attachment, a defect with the same UUID, and two plain values.
        (
            Some(mixed.as_slice()),
            json!({"conclusion":"fail", "reason":"mismatch", "note":"compare",
            "fields":{"report":ID, "copy":ID.to_ascii_uppercase(), "url":"https://example.test/log",
                "text":"c07200b9-83bb-414e-aedf-36b7f97af591"}, "bug_ids":[ID]}),
            vec![Defect(id), Attachment(id)],
        ),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, schema, result.to_string().as_bytes());
        let draft = record(&store, &task).draft.unwrap();
        assert_verification_error(
            &store,
            &live,
            revision,
            Ok(evidence(&task, revision, &[])),
            Unverified,
        );
        for index in 0..expected.len() {
            let mut wrong_issue = evidence(&task, revision, &expected);
            wrong_issue.bindings[index].issue_id = "issue-2".into();
            assert_verification_error(&store, &live, revision, Ok(wrong_issue), Unverified);
        }
        let unchanged = record(&store, &task);
        assert_eq!(unchanged.revision, revision);
        assert_eq!(unchanged.draft.as_ref(), Some(&draft));

        let batch = expected.iter().copied().collect::<BTreeSet<_>>();
        let verified = Cell::new(false);
        let mut sent = None;
        let accepted = store
            .submit(
                command(&task, unedited(revision), Automatic),
                || Some(live.clone()),
                |request| {
                    assert_eq!(request.task, &task);
                    assert_eq!(request.revision, revision);
                    assert_eq!(request.references, &batch);
                    verified.set(true);
                    Ok(evidence(&task, revision, &expected))
                },
                never_upload,
                never_create,
                |request| {
                    assert!(verified.get());
                    assert_eq!(request.task, &task);
                    assert_eq!(request.revision, revision);
                    assert_eq!(request.delivery, &draft);
                    sent = Some(request.operation_id);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!(sent, Some(accepted.operation_id));
        assert_eq!(accepted.revision, revision);
        assert_eq!(accepted.state, SubmissionState::Accepted);
        drop(store);
        // Explicit replay uses never_verify and never_send, even after reopening.
        assert_accepted_after_reopen(&paths, &live, &draft, &accepted);
    }
}

#[test]
fn verification_rejects_wrong_task_version_or_non_bijective_bindings_without_an_intent() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let result =
        json!({"conclusion":"fail", "reason":"mismatch", "fields":{"report":ID}, "bug_ids":[ID]});
    let (live, revision) = publish(
        &store,
        &task,
        Some(REPORT_SCHEMA),
        result.to_string().as_bytes(),
    );
    let id = Uuid::parse_str(ID).unwrap();
    let change: [fn(&mut VerificationEvidence); 9] = [
        |e| e.task.owner.origin.account.push('2'),
        |e| e.task.remote_task_id.push('2'),
        |e| e.task.flow_round += 1,
        |e| e.revision += 1,
        |e| {
            e.bindings.pop();
        },
        |e| e.bindings[1].reference = e.bindings[0].reference,
        |e| e.bindings[0].reference = Attachment(Uuid::new_v4()),
        |e| e.bindings[0].reference = BlockingIssue(Uuid::parse_str(ID).unwrap()),
        |e| {
            e.bindings.push(ResourceBinding {
                reference: Defect(Uuid::new_v4()),
                issue_id: e.task.owner.issue_id.clone().unwrap(),
            })
        },
    ];
    for corrupt in change {
        let mut reply = evidence(&task, revision, &[Attachment(id), Defect(id)]);
        corrupt(&mut reply);
        assert_verification_error(&store, &live, revision, Ok(reply), Unverified);
    }
    assert_verification_error(&store, &live, revision, Err(Unverified), Unverified);
    assert_verification_error(&store, &live, revision, Err(Unavailable), Unavailable);
}

#[test]
fn invalid_claim_or_schema_fails_before_verifying_even_a_valid_bug_id() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut result =
        json!({"conclusion":"fail", "reason":"mismatch", "fields":{"report":ID}, "bug_ids":[ID]});
    let (live, revision) = publish(
        &store,
        &task,
        Some(REPORT_SCHEMA),
        result.to_string().as_bytes(),
    );
    let mut unconfirmed = live.clone();
    unconfirmed.start_confirmed = false;
    let mut wrong_source = live.clone();
    wrong_source.source = DirectFixture::new(&task.owner, "prompt-1", 1).source;
    let mut wrong_schema = live.clone();
    wrong_schema.output_schema = None;
    for invalid in [
        None,
        Some(&unconfirmed),
        Some(&wrong_source),
        Some(&wrong_schema),
    ] {
        assert!(matches!(
            assert_denied(&store, &task, unedited(revision), invalid),
            StoreError::InvalidClaim
        ));
    }
    assert!(matches!(
        assert_denied(&store, &task, unedited(revision - 1), Some(&live)),
        StoreError::Conflict
    ));
    // Fault injection after promotion: a real defect ID must not trigger a lookup on bad fields.
    result["fields"]["report"] = json!(42);
    let changed = store
        .connection()
        .unwrap()
        .execute(
            "UPDATE deliveries SET result=?1",
            [serde_json::to_vec(&result).unwrap()],
        )
        .unwrap();
    assert_eq!(changed, 1);
    assert!(
        matches!(assert_denied(&store, &task, unedited(revision), Some(&live)),
        StoreError::File(FileError::Schema(SchemaError::InvalidField { key })) if key == "report")
    );
}

#[test]
fn unconfirmed_new_defects_stop_mixed_drafts_before_any_resource_lookup_or_upload() {
    for kind in ["file", "material_id", "existing"] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let mut turn = store
            .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), unedited(0))
            .unwrap();
        let mut result = json!({"conclusion":"fail", "reason":"mismatch", "fields":{"report":ID}, "bug_ids":[ID]});
        match kind {
            "file" => {
                fs::write(turn.path().join("files/report.html"), b"published report").unwrap();
                result["fields"]["report"] = json!({"file":"report.html"});
            }
            "material_id" => {
                let set = offer(&store, &task);
                result["fields"]["report"] = json!({"material_id":set.files.attachments[0].field});
                turn = turn.with_materials(set).unwrap();
            }
            "existing" => {}
            _ => unreachable!(),
        }
        result["defects"] =
            json!([{"title":"wrong total", "severity":"major", "found_stage":"test"}]);
        write_result(&turn, result.to_string().as_bytes());
        let revision = store.promote(turn, &f.finish()).unwrap();
        let before = record(&store, &task);
        assert_confirmation_required(&store, &authority(&task, &f, Some(REPORT_SCHEMA)), revision);
        assert_eq!(record(&store, &task).draft, before.draft);
    }
}

#[test]
fn a_near_limit_bug_list_is_verified_in_one_batch_and_sent_in_original_order() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let base = Uuid::parse_str(ID).unwrap().as_u128();
    let ids: Vec<_> = (0..6_720)
        .rev()
        .map(|i| Uuid::from_u128(base + i))
        .collect();
    let strings: Vec<_> = ids.iter().map(Uuid::to_string).collect();
    let body =
        serde_json::to_vec(&json!({"conclusion":"fail", "reason":"x", "bug_ids":strings})).unwrap();
    // Another quoted, hyphenated UUID and its comma would exceed the wire limit.
    assert!((MAX_DELIVERY_BYTES - 38..=MAX_DELIVERY_BYTES).contains(&body.len()));
    let (live, revision) = publish(&store, &task, None, &body);
    let references: Vec<_> = ids.iter().copied().map(Defect).collect();
    let expected: BTreeSet<_> = references.iter().copied().collect();
    let reply = evidence(&task, revision, &references);
    let (mut batches, mut requested) = (0, 0);
    let start = Instant::now();
    let accepted = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            |request| {
                batches += 1;
                requested = request.references.len();
                assert!(request.references == &expected);
                Ok(reply)
            },
            never_upload,
            never_create,
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { bug_ids, .. } if bug_ids == &ids)
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    eprintln!(
        "reference submit: debug_assertions={} bytes={} batches={batches} references={requested} elapsed={:?}",
        cfg!(debug_assertions),
        body.len(),
        start.elapsed()
    );
    assert_eq!((batches, requested), (1, ids.len()));
    assert_eq!(accepted.state, SubmissionState::Accepted);
}

fn publish_attachment(store: &DeliveryStore, task: &DeliveryTask) -> (SubmissionAuthority, u64) {
    let result = json!({"conclusion":"pass", "fields":{"report":ID}});
    publish(
        store,
        task,
        Some(REPORT_SCHEMA),
        result.to_string().as_bytes(),
    )
}

fn attachment_evidence(task: &DeliveryTask, revision: u64) -> VerificationEvidence {
    evidence(task, revision, &[Attachment(Uuid::parse_str(ID).unwrap())])
}

#[test]
fn verification_releases_the_connection_and_writer_and_cannot_submit_a_superseded_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_attachment(&store, &task);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let result = std::thread::scope(|scope| {
        let store = &store;
        let task = &task;
        store.submit(
            command(task, unedited(revision), Automatic),
            || Some(live.clone()),
            |_| {
                // Use the same connection with a bounded wait, then replace using another writer.
                let (tx, rx) = mpsc::channel();
                scope.spawn(move || {
                    let _ = tx.send(record(store, task).submission);
                });
                assert_eq!(
                    rx.recv_timeout(WATCHDOG)
                        .expect("verification held the connection"),
                    None
                );
                let turn = peer
                    .begin(
                        task,
                        Some(REPORT_SCHEMA),
                        retry.source.clone(),
                        unedited(revision),
                    )
                    .unwrap();
                write_result(
                    &turn,
                    br#"{"conclusion":"pass","fields":{"report":"https://example.test/new"}}"#,
                );
                peer.promote(turn, &retry.finish()).unwrap();
                Ok(attachment_evidence(task, revision))
            },
            never_upload,
            never_create,
            never_send,
        )
    });
    assert!(matches!(result, Err(StoreError::Conflict)), "{result:?}");
    let current = record(&peer, &task);
    assert_eq!(current.source, retry.source);
    assert!(current.revision > revision);
    assert!(!has_operation(&peer));
}

#[test]
fn verification_cannot_outlive_revocation_or_be_reused_after_reopening() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_attachment(&store, &task);
    let valid = Cell::new(true);
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || valid.get().then(|| live.clone()),
        |_| {
            valid.set(false);
            Ok(attachment_evidence(&task, revision))
        },
        never_upload,
        never_create,
        never_send,
    );
    assert!(!valid.get());
    assert!(
        matches!(result, Err(StoreError::InvalidClaim)),
        "{result:?}"
    );
    assert!(!has_operation(&store));
    assert_verification_error(&store, &live, revision, Err(Unavailable), Unavailable);
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_verification_error(&reopened, &live, revision, Err(Unavailable), Unavailable);
}

#[test]
fn two_read_only_preflights_share_the_winners_operation_and_never_replay() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_attachment(&store, &task);
    let mut sent = None;
    let observed = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || Some(live.clone()),
            |_| {
                let winner = peer
                    .submit(
                        command(&task, unedited(revision), Explicit),
                        || Some(live.clone()),
                        |_| Ok(attachment_evidence(&task, revision)),
                        never_upload,
                        never_create,
                        |request| {
                            sent = Some(request.operation_id);
                            SubmissionReply::Unknown
                        },
                    )
                    .unwrap();
                assert_eq!(winner.state, SubmissionState::Unknown);
                Ok(attachment_evidence(&task, revision))
            },
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(sent, Some(observed.operation_id));
    assert_eq!(observed.mode, Explicit);
    assert_eq!(observed.state, SubmissionState::Unknown);
    assert_eq!(observe(&peer, &live, unedited(revision)), observed);
}

#[test]
fn losing_an_observed_operation_under_the_writer_never_bypasses_verification() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_attachment(&store, &task);
    let op = store
        .submit(
            command(&task, unedited(revision), Automatic),
            || (!has_operation(&peer)).then(|| live.clone()),
            |_| Ok(attachment_evidence(&task, revision)),
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(op.state, SubmissionState::NotSent);
    assert_eq!(observe(&peer, &live, unedited(revision)), op);
    // Fault injection: the initial read saw an occupied revision, but the writer no longer does.
    let (_, result) = race_for_writer(
        &peer,
        &store,
        || inject_fault(&peer, "DELETE FROM delivery_operations"),
        || {
            store.submit(
                command(&task, unedited(revision), Explicit),
                || Some(live.clone()),
                never_verify,
                never_upload,
                never_create,
                never_send,
            )
        },
    );
    assert!(
        matches!(result, Err(StoreError::Corrupt | StoreError::Conflict)),
        "{result:?}"
    );
    assert!(!has_operation(&store));
}

enum LateObserver {
    Current,
    Revoked,
    Superseded,
}

#[track_caller]
fn assert_late_verification(
    observer: LateObserver,
    failure: VerificationError,
    reply: SubmissionReply,
    expected: SubmissionState,
) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_attachment(&store, &task);
    let valid = Cell::new(true);
    let mut winner = None;
    let mut outer_send = None;
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || valid.get().then(|| live.clone()),
        |request| {
            assert_eq!(request.revision, revision);
            assert!(!has_operation(&peer));
            // Accepted and Unknown seal a draft. Replace before the peer submits, never after.
            let (claim, version) = if matches!(observer, LateObserver::Superseded) {
                let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
                let turn = peer
                    .begin(
                        &task,
                        Some(REPORT_SCHEMA),
                        retry.source.clone(),
                        unedited(revision),
                    )
                    .unwrap();
                let body = json!({"conclusion":"pass", "note":"new", "fields":{"report":ID}});
                write_result(&turn, body.to_string().as_bytes());
                let version = peer.promote(turn, &retry.finish()).unwrap();
                assert!(version > revision);
                (authority(&task, &retry, Some(REPORT_SCHEMA)), version)
            } else {
                (live.clone(), revision)
            };
            let mut sent = None;
            let op = peer
                .submit(
                    command(&task, unedited(version), Explicit),
                    || Some(claim.clone()),
                    |_| Ok(attachment_evidence(&task, version)),
                    never_upload,
                    never_create,
                    |request| {
                        sent = Some(request.operation_id);
                        reply
                    },
                )
                .unwrap();
            assert_eq!(sent, Some(op.operation_id));
            assert_eq!(
                (op.mode, op.revision, op.state),
                (Explicit, version, expected)
            );
            assert_eq!(record(&peer, &task).submission.as_ref(), Some(&op));
            winner = Some(op);
            if matches!(observer, LateObserver::Revoked) {
                valid.set(false);
            }
            match failure {
                Unavailable => Err(Unavailable),
                Unverified => Ok(evidence(&task, revision, &[])),
            }
        },
        never_upload,
        never_create,
        |request| {
            outer_send = Some(request.operation_id);
            SubmissionReply::Accepted
        },
    );
    let winner = winner.expect("the peer must finish before the outer verification fails");
    assert_eq!(outer_send, None, "outer={result:?}, winner={winner:?}");
    assert_eq!(record(&peer, &task).submission.as_ref(), Some(&winner));
    // For a stale observer, either the original failure or the fence is safe; never the receipt.
    let original_error =
        matches!(&result, Err(StoreError::Verification(error)) if error == &failure);
    let correct = match observer {
        LateObserver::Current => matches!(&result, Ok(op) if op == &winner),
        LateObserver::Revoked => original_error || matches!(&result, Err(StoreError::InvalidClaim)),
        LateObserver::Superseded => original_error || matches!(&result, Err(StoreError::Conflict)),
    };
    assert!(correct, "outer={result:?}, winner={winner:?}");
}

#[test]
fn late_verification_unavailable_observes_the_accepted_winner() {
    assert_late_verification(
        LateObserver::Current,
        Unavailable,
        SubmissionReply::Accepted,
        SubmissionState::Accepted,
    );
}

#[test]
fn late_verification_incomplete_evidence_observes_the_unknown_winner() {
    assert_late_verification(
        LateObserver::Current,
        Unverified,
        SubmissionReply::Unknown,
        SubmissionState::Unknown,
    );
}

#[test]
fn late_verification_cannot_disclose_the_winner_after_revocation() {
    assert_late_verification(
        LateObserver::Revoked,
        Unavailable,
        SubmissionReply::Accepted,
        SubmissionState::Accepted,
    );
}

#[test]
fn late_verification_cannot_disclose_the_winner_of_a_new_revision() {
    assert_late_verification(
        LateObserver::Superseded,
        Unverified,
        SubmissionReply::Unknown,
        SubmissionState::Unknown,
    );
}

#[track_caller]
fn assert_self_block_denied(issue: &str, blocker: &str) {
    let (_tmp, paths, mut task) = setup();
    task.owner.issue_id = Some(issue.to_owned());
    let id = Uuid::parse_str(issue).unwrap();
    assert_eq!(Uuid::parse_str(blocker).unwrap(), id);
    let store = DeliveryStore::open(&paths).unwrap();
    let body = json!({"conclusion":"blocked", "category":"issue", "reason":"waiting",
        "block_issue_id":blocker});
    let (live, revision) = publish(&store, &task, None, body.to_string().as_bytes());
    let mut sent = None;
    let result = store.submit(
        command(&task, unedited(revision), Automatic),
        || Some(live.clone()),
        |_| Ok(evidence(&task, revision, &[BlockingIssue(id)])),
        never_upload,
        never_create,
        |request| {
            sent = Some(request.operation_id);
            SubmissionReply::Accepted
        },
    );
    let persisted = has_operation(&store);
    assert!(
        matches!(result, Err(StoreError::Verification(Unverified))) && sent.is_none() && !persisted,
        "issue={issue}, blocker={blocker}, result={result:?}, sent={sent:?}, persisted={persisted}"
    );
}

#[test]
fn self_block_rejects_the_issue_itself_even_with_matching_evidence() {
    assert_self_block_denied(ID, ID);
}

#[test]
fn self_block_rejects_case_variants_of_the_same_issue() {
    assert_self_block_denied(&ID.to_ascii_uppercase(), ID);
    assert_self_block_denied(ID, &ID.to_ascii_uppercase());
}

#[test]
fn self_block_rejects_simple_and_hyphenated_forms_of_the_same_issue() {
    let simple = Uuid::parse_str(ID).unwrap().simple().to_string();
    assert_self_block_denied(&simple, ID);
    assert_self_block_denied(ID, &simple);
}
