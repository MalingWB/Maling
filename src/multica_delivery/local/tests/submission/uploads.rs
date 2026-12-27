use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const BODY: &[u8] = b"frozen report bytes";
const UPLOAD: &str = "2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e";
/// The stable path the server returns for that attachment.
const LINK: &str = "/api/attachments/2a4c6e8f-1b3d-4f5a-9c7e-8d0b2f4a6c8e/download";

fn snapshot_dir(store: &DeliveryStore, saved: &DeliveryRecord) -> std::path::PathBuf {
    store
        .root
        .join(files::managed_name(saved.snapshot_id.as_deref().unwrap(), false).unwrap())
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

#[test]
fn upload_rejected_unknown_and_bad_receipts_stop_with_the_right_code() {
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
            |_| UploadReply::Rejected,
            |_| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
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

    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| UploadReply::Unknown,
            |_| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);
    assert_eq!(
        unknown.detail,
        Some(Stop::UploadUnknown {
            field: "report".into()
        })
    );
    assert!(record(&store, &task).created.0.is_empty());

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
        Box::new(|request| confirmed_with(&request, Uuid::parse_str(UPLOAD).unwrap(), |_| {})),
    ];
    for (index, receipt) in cases.into_iter().enumerate() {
        // The last case confirms without draining the reader.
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
    }
}

#[test]
fn uploaded_facts_skip_reupload_when_send_is_retried() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let auth = authority(&task, &f, Some(REPORT_SCHEMA));
    let id = Uuid::parse_str(UPLOAD).unwrap();
    let rejected = store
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
    assert_eq!(rejected.state, SubmissionState::Failed);
    assert_eq!(record(&store, &task).created.0.len(), 1);
    let calls = AtomicUsize::new(0);
    let accepted = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |request| {
                calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(
                    request.references.iter().copied().collect::<Vec<_>>(),
                    vec![ResourceRef::Attachment(id)]
                );
                allow_all("issue-1")(request)
            },
            |_| panic!("upload must not run again"),
            |_| panic!("create must not run"),
            |request| {
                assert!(matches!(request.delivery, Delivery::Pass { fields, .. }
                        if fields["report"] == FieldValue::Text(UPLOAD.into())));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(record(&store, &task).created.0.len(), 1);
}

#[test]
fn tampered_snapshot_fails_before_the_submission_slot_is_claimed() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (f, revision) = publish_report(&store, &task);
    let snapshot = record(&store, &task).snapshot_id.unwrap();
    let blob = store
        .root
        .join(files::managed_name(&snapshot, false).unwrap())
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
    assert_eq!(used_quota(&reopened), 0);
    assert!(matches!(
        reopened.open_attachment(&task.owner, &task.remote_task_id, revision, "report"),
        Err(StoreError::NotFound)
    ));
}

/// Nothing but acceptance moves the files: a refused or an unknown conclusion leaves
/// the snapshot, its quota and the local preview as they were for the retry.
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
        // The upload itself is a fact the retry reuses.
        assert!(after.created.upload("report").is_some());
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
