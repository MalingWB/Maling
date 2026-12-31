use std::io::Read;
use std::sync::mpsc;

use uuid::Uuid;

use super::*;

pub(super) const EXISTING: &str = "153154f9-aa5f-49ea-b808-bb495d4614d7";
pub(super) const FIXED: &str = "6b8f1d3e-4a25-4c7b-9d0e-2f3a4b5c6d7e";
const GENERIC_REJECTION: Stop = Stop::SendRejected {
    http: None,
    server_code: None,
};

mod creation;
mod pending;
mod references;
mod settlement;
mod uploads;

pub(super) fn allow_all(
    issue: &str,
) -> impl FnOnce(VerificationRequest<'_>) -> Result<VerificationEvidence, VerificationError> + use<>
{
    let issue = issue.to_owned();
    move |request| {
        Ok(VerificationEvidence {
            task: request.task.clone(),
            revision: request.revision,
            bindings: request
                .references
                .iter()
                .map(|reference| ResourceBinding {
                    reference: *reference,
                    issue_id: issue.clone(),
                })
                .collect(),
        })
    }
}

pub(super) fn receive_upload(request: UploadRequest<'_>, id: Uuid) -> UploadReply {
    receive_upload_at(request, id, None)
}

/// Drain the request and confirm it, with the link the server would return.
pub(super) fn receive_upload_at(
    request: UploadRequest<'_>,
    id: Uuid,
    markdown_url: Option<&str>,
) -> UploadReply {
    let mut bytes = Vec::new();
    request
        .reader
        .read_to_end(&mut bytes)
        .expect("upload reader");
    UploadReply::Confirmed(UploadConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        field: request.field.to_owned(),
        attachment_id: id,
        markdown_url: markdown_url.map(str::to_owned),
    })
}

pub(super) fn confirmed_defect(request: &CreateDefectRequest<'_>, id: Uuid) -> CreateDefectReply {
    CreateDefectReply::Confirmed(DefectConfirmation {
        task: request.task.clone(),
        revision: request.revision,
        operation_id: request.operation_id,
        ordinal: request.ordinal,
        defect_id: id,
    })
}

pub(super) fn publish(
    store: &DeliveryStore,
    task: &DeliveryTask,
    f: &DirectFixture,
    schema: Option<&[u8]>,
    expected: u64,
    result: &[u8],
) -> u64 {
    let turn = store
        .begin(task, schema, f.source.clone(), expected)
        .unwrap();
    write_result(&turn, result);
    store.promote(turn, &f.finish()).unwrap()
}

#[test]
fn pass_submission_without_references_reaches_accepted_without_transport() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let submission = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| panic!("verify must not run without references"),
            |_| panic!("upload must not run without attachments"),
            |_| panic!("create must not run without proposals"),
            |request| {
                assert_eq!(request.task, &task);
                assert_eq!(request.revision, revision);
                assert!(matches!(
                    request.delivery,
                    Delivery::Pass { fields, note } if fields.is_empty() && note.is_none()
                ));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(submission.state, SubmissionState::Accepted);
    assert_eq!(submission.step, None);
    assert_eq!(submission.detail, None);
    let saved = record(&store, &task);
    assert_eq!(saved.submission, submission);
    assert!(saved.submission.manually_checked_at.is_none());
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Accepted,
        ),
        Err(StoreError::Conflict)
    ));
}

#[test]
fn submit_requires_authority_and_matches_full_binding() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, Some(b"[]"), 0, PASS);
    let good = authority(&task, &f, Some(b"[]"));
    let mut wrong_schema = good.clone();
    wrong_schema.output_schema = None;
    let mut unconfirmed = good.clone();
    unconfirmed.start_confirmed = false;
    let other = DirectFixture::new(&task.owner, "prompt-2", 0);
    let wrong_source = authority(&task, &other, Some(b"[]"));
    for bad in [
        None,
        Some(unconfirmed),
        Some(wrong_schema),
        Some(wrong_source),
    ] {
        let result = store.submit(
            &task,
            revision,
            move || bad.clone(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(StoreError::InvalidClaim)));
        assert_eq!(
            record(&store, &task).submission.state,
            SubmissionState::None
        );
    }
    let mut other_task = task.clone();
    other_task.flow_round += 1;
    assert!(matches!(
        store.submit(
            &other_task,
            revision,
            move || Some(good.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
        ),
        Err(StoreError::InvalidClaim)
    ));
}

#[test]
fn submit_requires_a_published_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    let revision = turn.revision();
    let auth = authority(&task, &f, None);
    let result = store.submit(
        &task,
        revision,
        || Some(auth.clone()),
        |_| unreachable!(),
        |_| unreachable!(),
        |_| unreachable!(),
        |_| unreachable!(),
    );
    assert!(matches!(result, Err(StoreError::NotFound)));
    assert_eq!(
        record(&store, &task).submission.state,
        SubmissionState::None
    );
}

/// A definite refusal with nothing written may be sent again. A lost answer may not:
/// the row is closed against the remote instead of being replayed.
#[test]
fn conclusion_rejection_allows_a_resubmission_but_a_lost_answer_does_not() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let mut sends = 0;
    let mut submit = |reply: fn() -> SubmissionReply| {
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| {
                sends += 1;
                reply()
            },
        )
    };
    let rejected = submit(|| SubmissionReply::Rejected).unwrap();
    assert_eq!(rejected.state, SubmissionState::Failed);
    assert_eq!(rejected.step, Some(SubmissionStep::Conclusion));
    assert_eq!(rejected.detail, Some(GENERIC_REJECTION));
    let accepted = submit(|| SubmissionReply::Accepted).unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(accepted.step, None);
    assert_eq!(record(&store, &task).submission, accepted);
    assert_eq!(sends, 2);

    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let unknown = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| SubmissionReply::Unknown,
        )
        .unwrap();
    assert_eq!(unknown.state, SubmissionState::Unknown);
    assert_eq!(unknown.step, Some(SubmissionStep::Conclusion));
    assert_eq!(unknown.detail, Some(Stop::SendUnknown));
    assert!(matches!(
        store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!("a lost answer is never sent again"),
        ),
        Err(StoreError::NotResubmittable)
    ));
    assert_eq!(record(&store, &task).submission, unknown);
}

#[test]
fn verification_failure_stops_before_any_transport_and_records_failed() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let result = serde_json::json!({
        "conclusion":"pass", "fields":{"report": EXISTING}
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
    let outcome = store.submit(
        &task,
        revision,
        || Some(auth.clone()),
        |request| {
            assert_eq!(
                request.references.iter().copied().collect::<Vec<_>>(),
                vec![ResourceRef::Attachment(Uuid::parse_str(EXISTING).unwrap())]
            );
            Err(VerificationError::Unavailable)
        },
        |_| panic!("upload must not run"),
        |_| panic!("create must not run"),
        |_| panic!("send must not run"),
    );
    assert!(matches!(
        outcome,
        Err(StoreError::Verification(VerificationError::Unavailable))
    ));
    let failed = record(&store, &task);
    assert_eq!(failed.submission.state, SubmissionState::Failed);
    assert_eq!(failed.submission.step, Some(SubmissionStep::Verify));
    assert_eq!(
        failed.submission.detail,
        Some(Stop::VerificationUnavailable)
    );
    let wrong_owner = store.submit(
        &task,
        revision,
        || Some(auth.clone()),
        allow_all("other-issue"),
        |_| panic!("upload must not run"),
        |_| panic!("create must not run"),
        |_| panic!("send must not run"),
    );
    assert!(matches!(
        wrong_owner,
        Err(StoreError::Verification(VerificationError::Unverified))
    ));
    assert_eq!(
        record(&store, &task).submission.detail,
        Some(Stop::VerificationUnverified)
    );
    let accepted = store
        .submit(
            &task,
            revision,
            || Some(auth.clone()),
            allow_all("issue-1"),
            |_| panic!("upload must not run"),
            |_| panic!("create must not run"),
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(accepted.state, SubmissionState::Accepted);
}

#[test]
fn restart_recovery_marks_sending_as_interrupted_unknown() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    publish(&store, &task, &f, None, 0, PASS);
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE submissions SET state='sending', step='conclusion'",
            [],
        )
        .unwrap();
    let root = store.root.clone();
    drop(store);
    crate::multica_delivery::local::cleanup::reset(&root);
    let reopened = DeliveryStore::open(&paths).unwrap();
    let saved = record(&reopened, &task);
    assert_eq!(saved.submission.state, SubmissionState::Unknown);
    assert_eq!(saved.submission.step, Some(SubmissionStep::Conclusion));
    assert_eq!(saved.submission.detail, Some(Stop::Interrupted));
    assert!(saved.submission.manually_checked_at.is_none());
}

#[test]
fn concurrent_submit_allows_only_one_sending() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut sends = 0;
    let first = std::thread::scope(|scope| {
        let store = &store;
        let task = &task;
        let first_auth = auth.clone();
        let handle = scope.spawn(move || {
            store.submit(
                task,
                revision,
                || Some(first_auth.clone()),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    SubmissionReply::Accepted
                },
            )
        });
        entered_rx.recv().unwrap();
        sends += 1;
        let second = store.submit(
            &task,
            revision,
            || Some(auth.clone()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| {
                sends += 1;
                SubmissionReply::Accepted
            },
        );
        assert!(matches!(second, Err(StoreError::Conflict)));
        release_tx.send(()).unwrap();
        handle.join().unwrap()
    });
    assert_eq!(sends, 1);
    assert_eq!(first.unwrap().state, SubmissionState::Accepted);
}

#[test]
fn accepted_submission_survives_reopen_and_blocks_replacement() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let revision = publish(&store, &task, &f, None, 0, PASS);
    let auth = authority(&task, &f, None);
    let accepted = store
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
    drop(store);
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert_eq!(record(&reopened, &task).submission, accepted);
    let next = DirectFixture::new(&task.owner, "prompt-2", 0);
    assert!(matches!(
        reopened.begin(&task, None, next.source, revision),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        reopened.acknowledge(&task, revision),
        Err(StoreError::Conflict)
    ));
}

#[test]
fn stop_codes_serde_and_unknown_classification() {
    let cases = [
        (Stop::StaleAfterChange, "delivery.stale_after_change", false),
        (Stop::Interrupted, "delivery.interrupted", true),
        (
            Stop::VerificationUnavailable,
            "delivery.verification.unavailable",
            false,
        ),
        (
            Stop::VerificationUnverified,
            "delivery.verification.unverified",
            false,
        ),
        (
            Stop::UploadRejected {
                field: "report".into(),
            },
            "delivery.upload_rejected",
            false,
        ),
        (
            Stop::UploadUnknown {
                field: "report".into(),
            },
            "delivery.upload_unknown",
            true,
        ),
        (
            Stop::CreateDefectRejected { ordinal: 2 },
            "delivery.create_defect_rejected",
            false,
        ),
        (
            Stop::CreateDefectUnknown { ordinal: 2 },
            "delivery.create_defect_unknown",
            true,
        ),
        (GENERIC_REJECTION, "delivery.send_rejected", false),
        (Stop::SendUnknown, "delivery.send_unknown", true),
        (
            Stop::File {
                reason: "delivery.failed".into(),
            },
            "delivery_file",
            false,
        ),
        // A closed row is settled, not pending: its step is known not to be replayed.
        (Stop::Released, "delivery.released", false),
        (Stop::RemoteEnded, "delivery.remote_ended", false),
    ];
    for (stop, code, unknown) in cases {
        assert_eq!(stop.code(), code);
        assert_eq!(stop.is_unknown(), unknown);
        let value = serde_json::to_value(&stop).unwrap();
        assert_eq!(value["code"], code);
        let decoded: Stop = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, stop);
    }
    assert_eq!(
        serde_json::to_value(GENERIC_REJECTION).unwrap(),
        serde_json::json!({"code": "delivery.send_rejected"})
    );
    assert_eq!(
        serde_json::to_value(Stop::CreateDefectUnknown { ordinal: 2 }).unwrap(),
        serde_json::json!({"code": "delivery.create_defect_unknown", "ordinal": 2})
    );
    assert_eq!(
        serde_json::to_value(Stop::UploadRejected {
            field: "report".into()
        })
        .unwrap(),
        serde_json::json!({"code": "delivery.upload_rejected", "field": "report"})
    );
}

#[test]
fn a_draft_that_is_sending_or_accepted_cannot_be_replaced_by_a_new_turn() {
    for state in ["sending", "accepted"] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let revision = publish(&store, &task, &f, None, 0, PASS);
        store
            .connection()
            .unwrap()
            .execute("UPDATE submissions SET state=?1", [state])
            .unwrap();
        let retry = DirectFixture::new(&task.owner, "prompt-2", 0);
        assert!(
            matches!(
                store.begin(&task, None, retry.source, revision),
                Err(StoreError::Conflict)
            ),
            "{state}"
        );
        let saved = record(&store, &task);
        assert_eq!(
            (saved.revision, saved.submission.state.as_str()),
            (revision, state)
        );
    }
}

#[test]
fn a_running_turn_cannot_authorize_submitting_the_retained_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let published = publish(&store, &task, &f, None, 0, PASS);
    let next = DirectFixture::new(&task.owner, "prompt-2", 0);
    let auth = authority(&task, &next, None);
    let turn = store.begin(&task, None, next.source, published).unwrap();
    let revision = turn.revision();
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
        Err(StoreError::InvalidClaim)
    ));
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision);
    assert_eq!(saved.source, f.source);
    assert_eq!(saved.submission.state, SubmissionState::None);
}
