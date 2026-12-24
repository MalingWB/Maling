use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const MIXED_SCHEMA: &[u8] =
    br#"[{"key":"report","type":"file","required":true},{"key":"previous","type":"file"}]"#;
const BLOCKING: &str = "8d3f2b1c-5e6a-4f7b-8c9d-0e1f2a3b4c5d";
const UPLOAD: &str = "2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e";

fn fail_draft(fields: serde_json::Value, bug_ids: &[&str]) -> Vec<u8> {
    serde_json::json!({
        "conclusion": "fail",
        "reason": "mismatch",
        "note": "compare",
        "fields": fields,
        "bug_ids": bug_ids,
    })
    .to_string()
    .into_bytes()
}

#[test]
fn existing_attachment_and_defect_refs_are_verified_before_upload_and_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(MIXED_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), b"local bytes").unwrap();
    let result = fail_draft(
        serde_json::json!({"report":{"file":"report.bin"}, "previous": EXISTING}),
        &[FIXED],
    );
    write_result(&turn, &result);
    let revision = store.promote(turn, &f.finish()).unwrap();
    let auth = authority(&task, &f, Some(MIXED_SCHEMA));
    let calls = AtomicUsize::new(0);
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |request| {
                calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(request.task, &task);
                assert_eq!(request.revision, revision);
                let expected: BTreeSet<_> = [
                    ResourceRef::Attachment(Uuid::parse_str(EXISTING).unwrap()),
                    ResourceRef::Defect(Uuid::parse_str(FIXED).unwrap()),
                ]
                .into_iter()
                .collect();
                assert_eq!(request.references, &expected);
                allow_all("issue-1")(request)
            },
            |request| {
                assert_eq!(request.field, "report");
                assert_eq!(request.name, "report.bin");
                assert_eq!(request.bytes, b"local bytes".len() as u64);
                receive_upload(request, Uuid::parse_str(UPLOAD).unwrap())
            },
            |_| panic!("create must not run without proposals"),
            |request| {
                match request.delivery {
                    Delivery::Fail {
                        fields,
                        reason,
                        note,
                        defects,
                        bug_ids,
                    } => {
                        assert_eq!(fields["report"], FieldValue::Text(UPLOAD.into()));
                        assert_eq!(fields["previous"], FieldValue::Text(EXISTING.into()));
                        assert_eq!(reason, "mismatch");
                        assert_eq!(note.as_deref(), Some("compare"));
                        assert!(defects.is_empty());
                        assert_eq!(bug_ids.as_slice(), [Uuid::parse_str(FIXED).unwrap()]);
                    }
                    other => panic!("unexpected delivery {other:?}"),
                }
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let saved = record(&store, &task);
    assert!(
        matches!(&saved.created.0[..], [CreatedFact::Upload { field, attachment_id, .. }] if field == "report" && attachment_id == UPLOAD)
    );
}

#[test]
fn blocked_issue_reference_is_verified_and_blocks_self_is_rejected_before_claim() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let result = serde_json::json!({
        "conclusion": "blocked",
        "category": "issue",
        "block_issue_id": BLOCKING,
        "reason": "waiting",
    });
    let revision = publish(&store, &task, &f, None, 0, result.to_string().as_bytes());
    let auth = authority(&task, &f, None);
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |request| {
                assert_eq!(
                    request.references.iter().copied().collect::<Vec<_>>(),
                    vec![ResourceRef::BlockingIssue(
                        Uuid::parse_str(BLOCKING).unwrap()
                    )]
                );
                allow_all("issue-1")(request)
            },
            |_| panic!("upload must not run"),
            |_| panic!("create must not run"),
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);

    let (_tmp, paths, mut task) = setup();
    task.owner.issue_id = Some(FIXED.into());
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let result = serde_json::json!({
        "conclusion": "blocked",
        "category": "issue",
        "block_issue_id": FIXED,
        "reason": "waiting",
    });
    let revision = publish(&store, &task, &f, None, 0, result.to_string().as_bytes());
    let auth = authority(&task, &f, None);
    let outcome = store.submit(
        &task,
        revision,
        || Some(auth.clone()),
        |_| panic!("verify must not run"),
        |_| panic!("upload must not run"),
        |_| panic!("create must not run"),
        |_| panic!("send must not run"),
    );
    assert!(matches!(
        outcome,
        Err(StoreError::Verification(VerificationError::Unverified))
    ));
    assert_eq!(
        record(&store, &task).submission.state,
        SubmissionState::None
    );
}

#[test]
fn verification_evidence_must_match_task_revision_count_and_owner() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let result = serde_json::json!({
        "conclusion": "pass", "fields": {"report": EXISTING}
    });
    let revision = publish(
        &store,
        &task,
        &f,
        Some(REPORT_SCHEMA),
        0,
        result.to_string().as_bytes(),
    );
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let reference = ResourceRef::Attachment(Uuid::parse_str(EXISTING).unwrap());
    let mut wrong_task = task.clone();
    wrong_task.flow_run_id = "other".into();
    let binding = |reference| ResourceBinding {
        reference,
        issue_id: "issue-1".into(),
    };
    let extra = ResourceBinding {
        reference: ResourceRef::Attachment(Uuid::new_v4()),
        issue_id: "issue-1".into(),
    };
    let cases: Vec<
        Box<dyn FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError>>,
    > = vec![
        Box::new({
            let wrong_task = wrong_task.clone();
            move |request| {
                Ok(VerificationEvidence {
                    task: wrong_task.clone(),
                    revision: request.revision,
                    bindings: vec![binding(reference)],
                })
            }
        }),
        Box::new(move |request| {
            Ok(VerificationEvidence {
                task: request.task.clone(),
                revision: request.revision + 1,
                bindings: vec![binding(reference)],
            })
        }),
        Box::new(|request| {
            Ok(VerificationEvidence {
                task: request.task.clone(),
                revision: request.revision,
                bindings: Vec::new(),
            })
        }),
        Box::new(move |request| {
            Ok(VerificationEvidence {
                task: request.task.clone(),
                revision: request.revision,
                bindings: vec![binding(reference), extra],
            })
        }),
        Box::new(move |request| {
            Ok(VerificationEvidence {
                task: request.task.clone(),
                revision: request.revision,
                bindings: vec![ResourceBinding {
                    reference,
                    issue_id: "other-issue".into(),
                }],
            })
        }),
    ];
    for (index, verify) in cases.into_iter().enumerate() {
        let outcome = store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            verify,
            |_| panic!("upload must not run"),
            |_| panic!("create must not run"),
            |_| panic!("send must not run"),
        );
        assert!(
            matches!(
                outcome,
                Err(StoreError::Verification(VerificationError::Unverified))
            ),
            "case {index}: {outcome:?}"
        );
        let saved = record(&store, &task);
        assert_eq!(saved.submission.state, SubmissionState::Failed);
        assert_eq!(saved.submission.step, Some(SubmissionStep::Verify));
        assert_eq!(saved.submission.detail, Some(Stop::VerificationUnverified));
    }
}

#[test]
fn reused_upload_facts_are_verified_before_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), b"report bytes").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.bin"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let upload_id = Uuid::parse_str(UPLOAD).unwrap();
    let first = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| receive_upload(request, upload_id),
            |_| unreachable!(),
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(first.state, SubmissionState::Failed);
    let calls = AtomicUsize::new(0);
    let second = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |request| {
                calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(
                    request.references.iter().copied().collect::<Vec<_>>(),
                    vec![ResourceRef::Attachment(upload_id)]
                );
                allow_all("issue-1")(request)
            },
            |_| panic!("upload must not run again"),
            |_| panic!("create must not run"),
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Pass { fields, .. } if fields["report"] == FieldValue::Text(UPLOAD.into()))
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(second.state, SubmissionState::Accepted);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
