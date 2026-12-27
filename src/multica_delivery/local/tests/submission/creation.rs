use std::sync::Mutex;

use super::*;
use crate::multica_delivery::{DefectSeverity, FoundStage, NewDefect};

fn proposal(title: &str) -> NewDefect {
    NewDefect {
        title: title.into(),
        severity: DefectSeverity::Minor,
        found_stage: FoundStage::Regression,
        description: None,
    }
}

fn draft_with(defects: &[&str], bug_ids: &[Uuid]) -> Vec<u8> {
    let defects: Vec<_> = defects.iter().map(|title| proposal(title)).collect();
    serde_json::to_vec(&serde_json::json!({
        "conclusion": "fail",
        "reason": "mismatch",
        "defects": defects,
        "bug_ids": bug_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
    }))
    .unwrap()
}

fn defect_id(store: &DeliveryStore, task: &DeliveryTask) -> Vec<Uuid> {
    record(store, task)
        .created
        .0
        .iter()
        .filter_map(|fact| match fact {
            CreatedFact::Defect { defect_id, .. } => Some(Uuid::parse_str(defect_id).unwrap()),
            CreatedFact::Upload { .. } => None,
        })
        .collect()
}

#[test]
fn defect_proposals_create_in_order_and_conclude_with_created_ids() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let existing = Uuid::parse_str(FIXED).unwrap();
    let revision = publish(
        &store,
        &task,
        &f,
        None,
        0,
        &draft_with(&["one", "two"], &[existing]),
    );
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let first = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let second = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let order = std::cell::RefCell::new(Vec::new());
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            // The draft references an existing defect, so ownership is verified first.
            allow_all("issue-1"),
            |_| unreachable!(),
            |request| {
                order.borrow_mut().push(request.ordinal);
                assert_eq!(request.task, &task);
                assert_eq!(request.revision, revision);
                assert!(!request.operation_id.is_nil());
                match request.ordinal {
                    0 => {
                        assert_eq!(request.defect, &proposal("one"));
                        confirmed_defect(&request, first)
                    }
                    1 => {
                        assert_eq!(request.defect, &proposal("two"));
                        confirmed_defect(&request, second)
                    }
                    other => panic!("unexpected ordinal {other}"),
                }
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids == &[existing, first, second])
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    assert_eq!(*order.borrow(), [0, 1]);
    let saved = record(&store, &task);
    assert_eq!(defect_id(&store, &task), [first, second]);
    assert!(matches!(
        &saved.created.0[..],
        [
            CreatedFact::Defect { ordinal: 0, title, defect_id: a, .. },
            CreatedFact::Defect { ordinal: 1, title: b, defect_id: c, .. },
        ] if title == "one" && a == &first.to_string() && b == "two" && c == &second.to_string()
    ));
    assert!(
        matches!(&saved.draft, Some(Delivery::Fail { defects, .. }) if defects.len() == 2),
        "the stored draft keeps the proposals"
    );
}

#[test]
fn retry_reuses_created_defects_by_ordinal_and_title() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(
        &store,
        &task,
        &f,
        None,
        0,
        &draft_with(&["one", "two"], &[]),
    );
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let first = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let second = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| match request.ordinal {
                0 => confirmed_defect(&request, first),
                1 => confirmed_defect(&request, second),
                other => panic!("unexpected ordinal {other}"),
            },
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);
    assert_eq!(unknown.step, Some(SubmissionStep::Conclusion));
    assert_eq!(unknown.detail, Some(Stop::SendUnknown));
    assert_eq!(defect_id(&store, &task), [first, second]);

    let accepted = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| panic!("created defects must be reused"),
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids == &[first, second])
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(defect_id(&store, &task), [first, second]);
}

#[test]
fn retry_creates_only_the_defect_with_a_changed_title_after_edit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(
        &store,
        &task,
        &f,
        None,
        0,
        &draft_with(&["one", "two"], &[]),
    );
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let first = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let second = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| match request.ordinal {
                0 => confirmed_defect(&request, first),
                1 => confirmed_defect(&request, second),
                other => panic!("unexpected ordinal {other}"),
            },
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);

    let next = store
        .save(
            &task,
            revision,
            DraftInput {
                conclusion: DraftConclusion::Fail,
                reason: Some("mismatch".into()),
                defects: vec![proposal("one changed"), proposal("two")],
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(next, revision + 1);
    assert_eq!(record(&store, &task).confirmed_revision, None);
    store
        .confirm_defects(&task, next, || Some(auth.clone()))
        .unwrap();
    let third = Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
    let accepted = store
        .submit(
            &task,
            next,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| {
                assert_eq!(request.ordinal, 0);
                assert_eq!(request.defect, &proposal("one changed"));
                confirmed_defect(&request, third)
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids == &[third, second])
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(defect_id(&store, &task), [first, second, third]);
}

#[test]
fn only_a_published_replacement_discards_the_previous_submission_and_created_facts() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, &draft_with(&["one"], &[]));
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let first = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| confirmed_defect(&request, first),
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);
    assert_eq!(defect_id(&store, &task), [first]);

    let retry = DirectFixture::new(&task.owner, "prompt-2", 0);
    let absent = store
        .begin(&task, None, retry.source.clone(), revision)
        .unwrap();
    let retained = store.promote(absent, &retry.finish()).unwrap();
    let saved = record(&store, &task);
    assert_eq!(saved.submission, unknown);
    assert_eq!(saved.source, f.source);
    assert_eq!(saved.confirmed_revision, None);
    assert_eq!(defect_id(&store, &task), [first]);
    // The old confirmation cannot authorize a new revision, or block reconfirming it.
    store
        .confirm_defects(&task, retained, || Some(auth.clone()))
        .unwrap();
    assert_eq!(record(&store, &task).confirmed_revision, Some(retained));

    // Editing the same draft keeps the fact; a new publication does not inherit it.
    let edited = store
        .save(
            &task,
            retained,
            DraftInput {
                conclusion: DraftConclusion::Fail,
                reason: Some("mismatch".into()),
                note: Some("edited".into()),
                // The note needs a node that takes a written result.
                node_rules: written(NodeRules::default()),
                defects: vec![proposal("one")],
                ..DraftInput::default()
            },
            || Some(auth.clone()),
        )
        .unwrap();
    assert_eq!(defect_id(&store, &task), [first]);
    let replacement = DirectFixture::new(&task.owner, "prompt-3", 0);
    let turn = store
        .begin(&task, None, replacement.source.clone(), edited)
        .unwrap();
    assert_eq!(defect_id(&store, &task), [first]);
    write_result(&turn, &draft_with(&["one"], &[]));
    store.promote(turn, &replacement.finish()).unwrap();
    let saved = record(&store, &task);
    assert_eq!(saved.source, replacement.source);
    assert_eq!(saved.confirmed_revision, None);
    assert_eq!(saved.submission.state, SubmissionState::None);
    assert!(saved.created.0.is_empty());
}

#[test]
fn rejected_and_invalid_defect_receipts_stop_with_the_right_code() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let existing = Uuid::parse_str(FIXED).unwrap();
    let revision = publish(
        &store,
        &task,
        &f,
        None,
        0,
        &draft_with(&["one"], &[existing]),
    );
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let rejected = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            allow_all("issue-1"),
            |_| unreachable!(),
            |_| CreateDefectReply::Rejected,
            |_| unreachable!(),
        )
        .unwrap();
    assert_eq!(rejected.state, SubmissionState::Failed);
    assert_eq!(
        rejected.step,
        Some(SubmissionStep::CreateDefect { ordinal: 0 })
    );
    assert_eq!(
        rejected.detail,
        Some(Stop::CreateDefectRejected { ordinal: 0 })
    );
    assert!(defect_id(&store, &task).is_empty());

    type Receipt = Box<dyn Fn(&CreateDefectRequest<'_>, &DeliveryTask) -> CreateDefectReply>;
    let mut wrong_task = task.clone();
    wrong_task.flow_run_id = "other".into();
    let cases: Vec<Receipt> = vec![
        Box::new(|request, _| {
            CreateDefectReply::Confirmed(DefectConfirmation {
                ordinal: 1,
                ..confirmed_fields(request)
            })
        }),
        Box::new(|request, _| confirmed_defect(request, Uuid::nil())),
        Box::new(move |request, _| confirmed_defect(request, existing)),
        Box::new(move |request, _| {
            CreateDefectReply::Confirmed(DefectConfirmation {
                task: wrong_task.clone(),
                ..confirmed_fields(request)
            })
        }),
        Box::new(|request, _| {
            CreateDefectReply::Confirmed(DefectConfirmation {
                operation_id: Uuid::new_v4(),
                ..confirmed_fields(request)
            })
        }),
        Box::new(|request, _| {
            CreateDefectReply::Confirmed(DefectConfirmation {
                revision: request.revision + 1,
                ..confirmed_fields(request)
            })
        }),
        Box::new(|_, _| CreateDefectReply::Unknown),
    ];
    for (index, receipt) in cases.into_iter().enumerate() {
        let outcome = store
            .submit(
                &task,
                revision,
                || Some(auth.clone()),
                allow_all("issue-1"),
                |_| unreachable!(),
                |request| receipt(&request, &task),
                |_| unreachable!(),
            )
            .unwrap();
        assert_eq!(outcome.state, SubmissionState::Unknown, "case {index}");
        assert_eq!(
            outcome.step,
            Some(SubmissionStep::CreateDefect { ordinal: 0 }),
            "case {index}"
        );
        assert_eq!(
            outcome.detail,
            Some(Stop::CreateDefectUnknown { ordinal: 0 }),
            "case {index}"
        );
        assert!(defect_id(&store, &task).is_empty(), "case {index}");
    }

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(
        &store,
        &task,
        &f,
        None,
        0,
        &draft_with(&["one", "two"], &[]),
    );
    let auth = authority(&task, &f, None);
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let first = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let partial = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| match request.ordinal {
                0 => confirmed_defect(&request, first),
                _ => CreateDefectReply::Unknown,
            },
            |_| unreachable!(),
        )
        .unwrap();
    assert_eq!(partial.state, SubmissionState::Unknown);
    assert_eq!(
        partial.step,
        Some(SubmissionStep::CreateDefect { ordinal: 1 })
    );
    assert_eq!(
        partial.detail,
        Some(Stop::CreateDefectUnknown { ordinal: 1 })
    );
    assert_eq!(defect_id(&store, &task), [first]);

    let second = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let accepted = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |request| {
                assert_eq!(request.ordinal, 1);
                confirmed_defect(&request, second)
            },
            |request| {
                assert!(
                    matches!(request.delivery, Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids == &[first, second])
                );
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(defect_id(&store, &task), [first, second]);
}

/// Every frozen file of the report is the evidence of each created defect, in the
/// order the manifest lists them, with the link of whichever submission uploaded it.
#[test]
fn created_defects_receive_the_report_files_as_evidence_in_manifest_order() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    // The manifest follows the field keys, not the order the result lists them in.
    let schema: &[u8] = br#"[{"key":"report","type":"file"},{"key":"logs","type":"file"}]"#;
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), b"report").unwrap();
    fs::write(turn.path().join("files/logs.txt"), b"logs").unwrap();
    write_result(
        &turn,
        &serde_json::to_vec(&serde_json::json!({
            "conclusion": "fail",
            "reason": "mismatch",
            "fields": {"report": {"file": "report.bin"}, "logs": {"file": "logs.txt"}},
            "defects": [proposal("wrong total"), proposal("wrong currency")],
        }))
        .unwrap(),
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let saved = record(&store, &task);
    let listed: Vec<&str> = saved
        .attachments
        .iter()
        .map(|attachment| attachment.field.as_str())
        .collect();
    assert_eq!(listed, ["logs", "report"]);
    let auth = authority(&task, &f, Some(schema));
    store
        .confirm_defects(&task, revision, || Some(auth.clone()))
        .unwrap();
    let report = "2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e";
    let logs = "7c1e2d3f-0a4b-4c5d-8e6f-9a0b1c2d3e4f";
    let report_link = format!("/api/attachments/{report}/download");
    let first = Uuid::parse_str(FIXED).unwrap();
    let second = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    type Evidence = Vec<(String, String, Option<String>)>;
    let evidence: Mutex<Vec<(usize, Evidence)>> = Mutex::new(Vec::new());
    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| {
                // The server returns a stable link for the report and none for the logs.
                match request.field {
                    "report" => receive_upload_at(
                        request,
                        Uuid::parse_str(report).unwrap(),
                        Some(report_link.as_str()),
                    ),
                    "logs" => receive_upload_at(request, Uuid::parse_str(logs).unwrap(), None),
                    other => panic!("unexpected upload {other}"),
                }
            },
            |request| {
                let title = if request.ordinal == 0 {
                    "wrong total"
                } else {
                    "wrong currency"
                };
                assert_eq!(request.defect, &proposal(title));
                evidence.lock().unwrap().push((
                    request.ordinal,
                    request
                        .evidence
                        .iter()
                        .map(|entry| {
                            (
                                entry.name.to_owned(),
                                entry.attachment_id.to_owned(),
                                entry.markdown_url.map(str::to_owned),
                            )
                        })
                        .collect(),
                ));
                if request.ordinal == 0 {
                    confirmed_defect(&request, first)
                } else {
                    CreateDefectReply::Unknown
                }
            },
            |_| unreachable!("the creation of the second defect stopped the submission"),
        )
        .unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);
    let expected: Evidence = vec![
        ("logs.txt".into(), logs.into(), None),
        (
            "report.bin".into(),
            report.into(),
            Some(report_link.clone()),
        ),
    ];
    // Both creations were attempted with the same evidence, in manifest order. The
    // second one's outcome is unknown, which stops the submission.
    assert_eq!(
        *evidence.lock().unwrap(),
        [(0, expected.clone()), (1, expected.clone())]
    );
    let saved = record(&store, &task);
    assert_eq!(
        saved
            .created
            .0
            .iter()
            .filter_map(|fact| match fact {
                CreatedFact::Upload { field, url, .. } => Some((field.as_str(), url.clone())),
                CreatedFact::Defect { .. } => None,
            })
            .collect::<Vec<_>>(),
        // Uploads follow the manifest, like the evidence does.
        [("logs", None), ("report", Some(report_link.clone()))]
    );

    // The retry uploads nothing. Both the reused files and the defect still to be
    // created come from the stored facts, evidence included.
    let accepted = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |request| {
                // Both reused uploads are verified, in reference order.
                assert_eq!(
                    request.references.iter().copied().collect::<Vec<_>>(),
                    vec![
                        ResourceRef::Attachment(Uuid::parse_str(report).unwrap()),
                        ResourceRef::Attachment(Uuid::parse_str(logs).unwrap()),
                    ]
                );
                allow_all("issue-1")(request)
            },
            |_| panic!("uploaded files are reused"),
            |request| {
                assert_eq!(request.ordinal, 1);
                evidence.lock().unwrap().push((
                    request.ordinal,
                    request
                        .evidence
                        .iter()
                        .map(|entry| {
                            (
                                entry.name.to_owned(),
                                entry.attachment_id.to_owned(),
                                entry.markdown_url.map(str::to_owned),
                            )
                        })
                        .collect(),
                ));
                confirmed_defect(&request, second)
            },
            |request| {
                assert!(matches!(
                    request.delivery,
                    Delivery::Fail { defects, bug_ids, .. }
                        if defects.is_empty() && bug_ids == &[first, second]
                ));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    // The retry attempts the second creation once more, with the same evidence.
    assert_eq!(
        *evidence.lock().unwrap(),
        [(0, expected.clone()), (1, expected.clone()), (1, expected)]
    );
    assert_eq!(defect_id(&store, &task), [first, second]);
}

fn confirmed_fields(request: &CreateDefectRequest<'_>) -> DefectConfirmation {
    DefectConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        ordinal: request.ordinal,
        defect_id: Uuid::new_v4(),
    }
}
