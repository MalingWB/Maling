use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const BODY: &[u8] = b"frozen report bytes";
const UPLOAD: &str = "2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e";
/// The stable path the server returns for that attachment.
const LINK: &str = "/api/attachments/2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e/download";

fn snapshot_dir(store: &DeliveryStore, saved: &DeliveryRecord) -> std::path::PathBuf {
    store.root.join(
        files::managed_name(
            saved.snapshot_id.as_deref().unwrap(),
            files::Managed::Snapshot,
        )
        .unwrap(),
    )
}

fn publish_report(store: &DeliveryStore, task: &DeliveryTask) -> (DirectFixture, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), BODY).unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.bin"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    (f, revision)
}

fn confirmed_with(
    request: &UploadRequest<'_>,
    id: Uuid,
    edit: impl FnOnce(&mut UploadConfirmation),
) -> UploadReply {
    let mut confirmation = UploadConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        field: request.field.to_owned(),
        attachment_id: id,
        markdown_url: None,
    };
    edit(&mut confirmation);
    UploadReply::Confirmed(confirmation)
}

#[test]
fn whrd_free_output_keeps_note_and_submits_report_without_fields() {
    assert_standalone_report(
        true,
        r#"{"conclusion":"pass","note":"测试执行完成，9 个用例全部通过。","fields":{"pass_rate":100,"total_cases":9,"test_report":{"file":"test-report.md"}}}"#,
        Some("测试执行完成，9 个用例全部通过。"),
    );
}

#[test]
fn node_without_output_drops_note_and_fields_but_submits_files() {
    assert_standalone_report(
        false,
        r#"{"conclusion":"pass","note":"done","fields":{"total_cases":9},"files":[{"file":"test-report.md"}]}"#,
        None,
    );
}

#[test]
fn standalone_file_without_schema_survives_reopen_and_is_submitted_once() {
    assert_standalone_report(
        false,
        r#"{"conclusion":"pass","files":[{"file":"test-report.md"}]}"#,
        None,
    );
}

fn assert_standalone_report(require_output: bool, result: &str, expected_note: Option<&str>) {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "standalone", 0);
    let turn = store
        .begin(&task, None, f.source.clone(), 0)
        .unwrap()
        .with_rules(NodeRules {
            require_output,
            attachment_list: true,
            ..Default::default()
        });
    fs::write(turn.path().join("files/test-report.md"), BODY).unwrap();
    write_result(&turn, result.as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let saved = record(&store, &task);
    let expected = Delivery::Pass {
        fields: Default::default(),
        note: expected_note.map(str::to_owned),
    };
    assert_eq!(saved.draft.as_ref(), Some(&expected));
    assert_eq!(saved.files, ["test-report.md"]);
    let mut uploads = 0;
    let result = store
        .submit(
            &task,
            revision,
            || Some(authority(&task, &f, None)),
            |_| unreachable!(),
            |request| {
                uploads += 1;
                assert_eq!(request.name, "test-report.md");
                receive_upload_at(request, Uuid::parse_str(UPLOAD).unwrap(), Some(LINK))
            },
            |_| unreachable!(),
            |request| {
                assert_eq!(request.delivery, &expected);
                assert_eq!(request.attachment_ids, [UPLOAD]);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(uploads, 1);
    assert_eq!(result.state, SubmissionState::Accepted);
}

#[test]
fn same_file_in_multiple_fields_and_manifest_is_uploaded_once() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema: &[u8] = br#"[{"key":"summary","type":"file"},{"key":"report","type":"file"}]"#;
    let f = DirectFixture::new(&task.owner, "both-fields", 0);
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), 0)
        .unwrap()
        .with_rules(crate::multica_delivery::NodeRules {
            attachment_list: true,
            ..Default::default()
        });
    fs::write(turn.path().join("files/report.bin"), BODY).unwrap();
    write_result(&turn, br#"{"conclusion":"pass","fields":{"summary":{"file":"report.bin"},"report":{"file":"report.bin"}},"files":[{"file":"report.bin"}]}"#);
    let revision = store.promote(turn, &f.finish()).unwrap();
    assert_eq!(record(&store, &task).attachments.len(), 1);
    let mut calls = 0;
    let receipt = store
        .submit(
            &task,
            revision,
            || Some(authority(&task, &f, Some(schema))),
            |_| unreachable!(),
            |request| {
                calls += 1;
                receive_upload_at(request, Uuid::parse_str(UPLOAD).unwrap(), Some(LINK))
            },
            |_| unreachable!(),
            |request| {
                assert_eq!(request.attachment_ids, [UPLOAD]);
                let fields = request.delivery.fields().unwrap();
                assert_eq!(fields["report"], FieldValue::Text(UPLOAD.into()));
                assert_eq!(fields["summary"], fields["report"]);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(receipt.state, SubmissionState::Accepted);
    assert_eq!(calls, 1);
}

#[test]
fn local_attachment_is_streamed_once_and_replaced_by_its_uploaded_id() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let id = Uuid::parse_str(UPLOAD).unwrap();
    let calls = AtomicUsize::new(0);
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| {
                calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(request.task, &task);
                assert_eq!(request.revision, revision);
                assert_eq!(request.field, "report");
                assert_eq!(request.name, "report.bin");
                assert_eq!(request.bytes, BODY.len() as u64);
                receive_upload_at(request, id, Some(LINK))
            },
            |_| unreachable!(),
            |request| {
                assert!(matches!(request.delivery, Delivery::Pass { fields, .. }
                        if fields["report"] == FieldValue::Text(UPLOAD.into())));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let saved = record(&store, &task);
    assert_eq!(
        saved.created.0,
        [CreatedFact::Upload {
            field: "report".into(),
            attachment_id: UPLOAD.into(),
            url: Some(LINK.into()),
        }]
    );
    // A receipt without a link is still a confirmed upload; its fact simply has none.
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| receive_upload(request, id),
            |_| unreachable!(),
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(
        record(&store, &task).created.0,
        [CreatedFact::Upload {
            field: "report".into(),
            attachment_id: UPLOAD.into(),
            url: None,
        }]
    );
}

/// A refused upload fails the submission, so the row may be sent again. A reply
/// that does not confirm the upload makes it unknown: the row is then closed for
/// good and the file is never uploaded a second time. Each case has its own row.
#[test]
fn upload_rejected_unknown_and_bad_receipts_stop_with_the_right_code() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let refused = |reply: fn() -> UploadReply| {
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| reply(),
            |_| unreachable!(),
            |_| unreachable!(),
        )
    };
    for _ in 0..2 {
        let rejected = refused(|| UploadReply::Rejected).unwrap();
        assert_eq!(rejected.state, SubmissionState::Failed);
        assert_eq!(
            rejected.step,
            Some(SubmissionStep::Upload {
                field: "report".into()
            })
        );
        assert_eq!(
            rejected.detail,
            Some(Stop::UploadRejected {
                field: "report".into()
            })
        );
        assert!(record(&store, &task).created.0.is_empty());
    }
    let unknown = refused(|| UploadReply::Unknown).unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);
    assert_eq!(
        unknown.detail,
        Some(Stop::UploadUnknown {
            field: "report".into()
        })
    );
    assert!(record(&store, &task).created.0.is_empty());
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!("an unconfirmed upload is never sent again"),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::NotResubmittable)
    ));

    fn drain(request: &mut UploadRequest<'_>) {
        let mut bytes = Vec::new();
        request
            .reader
            .read_to_end(&mut bytes)
            .expect("upload reader");
    }
    type Receipt = Box<dyn Fn(UploadRequest<'_>) -> UploadReply>;
    let cases: Vec<Receipt> = vec![
        Box::new(|mut request| {
            drain(&mut request);
            confirmed_with(&request, Uuid::parse_str(UPLOAD).unwrap(), |c| {
                c.field = "other".into();
            })
        }),
        Box::new(|mut request| {
            drain(&mut request);
            confirmed_with(&request, Uuid::parse_str(UPLOAD).unwrap(), |c| {
                c.revision += 1;
            })
        }),
        Box::new(|mut request| {
            drain(&mut request);
            confirmed_with(&request, Uuid::parse_str(UPLOAD).unwrap(), |c| {
                c.operation_id = Uuid::new_v4();
            })
        }),
        Box::new(|mut request| {
            drain(&mut request);
            confirmed_with(&request, Uuid::nil(), |_| {})
        }),
        // The last case confirms without draining the reader.
        Box::new(|request| confirmed_with(&request, Uuid::parse_str(UPLOAD).unwrap(), |_| {})),
    ];
    for (index, receipt) in cases.into_iter().enumerate() {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (f, revision) = publish_report(&store, &task);
        let auth = authority(&task, &f, Some(REPORT_SCHEMA));
        let outcome = store
            .submit(
                &task,
                revision,
                || Some(auth.clone()),
                |_| unreachable!(),
                |request| receipt(request),
                |_| unreachable!(),
                |_| unreachable!(),
            )
            .unwrap();
        assert_eq!(outcome.state, SubmissionState::Unknown, "case {index}");
        assert_eq!(
            outcome.step,
            Some(SubmissionStep::Upload {
                field: "report".into()
            }),
            "case {index}"
        );
        assert_eq!(
            outcome.detail,
            Some(Stop::UploadUnknown {
                field: "report".into()
            }),
            "case {index}"
        );
        assert!(record(&store, &task).created.0.is_empty(), "case {index}");
        assert!(matches!(
            store.submit(
                &task,
                revision,
                || Some(auth.clone()),
                |_| unreachable!(),
                |_| unreachable!("case {index}: an unconfirmed upload is never sent again"),
                |_| unreachable!(),
                |_| unreachable!(),
            ),
            Err(StoreError::NotResubmittable)
        ));
    }
}

/// A submission refused at its conclusion after the file was uploaded wrote
/// remotely: the row is closed, the upload is a fact, and nothing is repeated.
#[test]
fn a_refused_conclusion_after_an_upload_cannot_be_resubmitted() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let rejected = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| receive_upload(request, Uuid::parse_str(UPLOAD).unwrap()),
            |_| unreachable!(),
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(rejected.state, SubmissionState::Failed);
    assert_eq!(rejected.detail, Some(GENERIC_REJECTION));
    let saved = record(&store, &task);
    assert_eq!(
        saved.created.0,
        [CreatedFact::Upload {
            field: "report".into(),
            attachment_id: UPLOAD.into(),
            url: None,
        }]
    );
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!("nothing of it is verified again"),
            |_| unreachable!("the file is not uploaded again"),
            |_| unreachable!(),
            |_| unreachable!("the conclusion is not sent again"),
        ),
        Err(StoreError::NotResubmittable)
    ));
    assert_eq!(record(&store, &task), saved);
    // The local copy stays: nothing was bound to the file.
    assert!(saved.snapshot_id.is_some());
}

#[test]
fn tampered_snapshot_fails_before_the_submission_slot_is_claimed() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let snapshot = record(&store, &task).snapshot_id.unwrap();
    let blob = store
        .root
        .join(files::managed_name(&snapshot, files::Managed::Snapshot).unwrap())
        .join(blake3::hash(b"report").to_hex().to_string());
    let mut tampered = BODY.to_vec();
    tampered[0] ^= 1;
    assert_eq!(tampered.len(), BODY.len());
    fs::write(&blob, &tampered).unwrap();
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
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
        Err(StoreError::File(FileError::InvalidSnapshot))
    ));
    assert_eq!(
        record(&store, &task).submission.state,
        SubmissionState::None
    );
}

/// Acceptance is the one fact that makes the remote the holder of the frozen files.
/// The snapshot and its quota go in the settling transaction, the metadata stays
/// readable, and the row still decodes after the store is reopened.
#[test]
fn accepted_submission_reclaims_the_local_copy_and_keeps_the_metadata() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let before = record(&store, &task);
    let snapshot = snapshot_dir(&store, &before);
    assert!(snapshot.is_dir());
    assert_eq!(used_quota(&store), BODY.len() as u64);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |request| receive_upload_at(request, Uuid::parse_str(UPLOAD).unwrap(), Some(LINK)),
            |_| unreachable!(),
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    let after = record(&store, &task);
    assert_eq!(after.revision, revision);
    assert_eq!(after.draft, before.draft);
    assert_eq!(after.attachments, before.attachments);
    assert_eq!(after.attachments[0].name, "report.bin");
    assert_eq!(after.attachments[0].bytes, BODY.len() as u64);
    assert_eq!(after.snapshot_id, None);
    assert_eq!(after.submission, submission);
    assert!(!snapshot.exists());
    assert_eq!(used_quota(&store), 0);
    assert!(matches!(
        store.open_attachment(&task.owner, &task.remote_task_id, revision, "report"),
        Err(StoreError::NotFound)
    ));
    // A directory a failed removal leaves behind is unreferenced: startup removes it
    // and the accepted row is still a valid one to reopen.
    fs::create_dir(&snapshot).unwrap();
    fs::write(snapshot.join("blob"), b"left behind").unwrap();
    let root = store.root.clone();
    drop(store);
    crate::multica_delivery::local::cleanup::reset(&root);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert!(!snapshot.exists());
    assert_eq!(record(&reopened, &task), after);
    // A late second click sees a closed submission, not a corrupt missing snapshot.
    assert!(matches!(
        reopened.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::Conflict)
    ));
    assert_eq!(used_quota(&reopened), 0);
    assert!(matches!(
        reopened.open_attachment(&task.owner, &task.remote_task_id, revision, "report"),
        Err(StoreError::NotFound)
    ));
}

/// Nothing but acceptance moves the files: a refused or an unknown conclusion leaves
/// the snapshot, its quota and the local preview as they were.
#[test]
fn failed_and_unknown_submissions_keep_the_local_copy() {
    for reply in [SubmissionReply::Rejected, SubmissionReply::Unknown] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (f, revision) = publish_report(&store, &task);
        let before = record(&store, &task);
        let snapshot = snapshot_dir(&store, &before);
        let auth = authority(&task, &f, Some(REPORT_SCHEMA));
        let submission = store
            .submit(
                &task,
                revision,
                || Some(auth.clone()),
                |_| unreachable!(),
                |request| receive_upload(request, Uuid::parse_str(UPLOAD).unwrap()),
                |_| unreachable!(),
                move |_| reply,
            )
            .unwrap();
        assert_ne!(submission.state, SubmissionState::Accepted);
        let after = record(&store, &task);
        assert_eq!(after.snapshot_id, before.snapshot_id);
        assert_eq!(after.attachments, before.attachments);
        assert_eq!(used_quota(&store), BODY.len() as u64);
        assert!(snapshot.is_dir());
        let mut bytes = Vec::new();
        store
            .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, BODY);
        // The upload is a remote write, so it is a fact that closes the row.
        assert!(matches!(
            &after.created.0[..],
            [CreatedFact::Upload { field, .. }] if field == "report"
        ));
        assert!(matches!(
            store.submit(
                &task,
                revision,
                || Some(auth.clone()),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
            ),
            Err(StoreError::NotResubmittable)
        ));
    }
}

/// A block carries no files. Its publication already retired the earlier draft's
/// snapshot, so accepting it reclaims nothing and leaves the quota where it is.
#[test]
fn accepted_block_reclaims_nothing() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (_, revision) = publish_report(&store, &task);
    assert_eq!(used_quota(&store), BODY.len() as u64);
    let next = DirectFixture::new(&task.owner, "prompt-2", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), next.source.clone(), revision)
        .unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"blocked","category":"upstream","reason":"waiting"}"#,
    );
    let revision = store.promote(turn, &next.finish()).unwrap();
    assert_eq!(used_quota(&store), 0);
    let auth = authority(&task, &next, Some(REPORT_SCHEMA));
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    let saved = record(&store, &task);
    assert_eq!(saved.snapshot_id, None);
    assert!(saved.attachments.is_empty());
    assert_eq!(used_quota(&store), 0);
}
