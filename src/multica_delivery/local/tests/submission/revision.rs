use super::*;
use crate::multica_delivery::{DefectSeverity, FoundStage, MAX_DELIVERY_BYTES, NewDefect};
use SubmissionState::{Accepted, NotSent, Ready, Rejected};
use SubmissionStep::{Conclusion, CreateDefect};
use creation::{
    PAIR, REPORT, approve, approved, assert_receipts, created, existing, mixed_conclusion,
    mixed_refs, publish_mixed, resume, upload_report,
};
use references::evidence;
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

pub(super) mod atomic;
mod integrity;
mod streaming;

fn edit<'a>(task: &'a DeliveryTask, op: &Submission) -> RevisionCommand<'a> {
    RevisionCommand {
        task,
        expected_revision: op.revision,
        operation_id: op.operation_id,
    }
}

fn correction(reason: &str) -> RevisionChanges {
    RevisionChanges {
        reason: Some(reason.into()),
        ..Default::default()
    }
}

struct Refusal {
    live: SubmissionAuthority,
    approval: DefectReviewTicket,
    op: Submission,
    report: Option<Uuid>,
    ids: Vec<Uuid>,
}

impl Refusal {
    fn review(&self, store: &DeliveryStore) -> RevisionReview {
        store
            .review_revision(edit(&self.live.task, &self.op), || Some(self.live.clone()))
            .unwrap()
    }

    fn save(
        &self,
        store: &DeliveryStore,
        ticket: &RevisionTicket,
        changes: RevisionChanges,
    ) -> u64 {
        let next = store
            .save_revision(ticket, changes, || Some(self.live.clone()))
            .unwrap();
        assert_eq!(next, self.op.revision + 1);
        let latest = record(store, &self.live.task);
        assert_eq!(latest.revision, next);
        assert_eq!(latest.source, self.live.source);
        assert_eq!(latest.output_schema, self.live.output_schema);
        assert!(latest.manual_only);
        assert_eq!(latest.submission, None);
        assert_receipts(store, &self.live.task, self.op.revision, &self.ids);
        assert_receipts(store, &self.live.task, next, &[]);
        next
    }
}

fn mixed(store: &DeliveryStore, task: &DeliveryTask, done: usize) -> Refusal {
    reject(
        store,
        publish_mixed(store, task, 0, 0),
        Some(Uuid::new_v4()),
        done,
    )
}

fn bare(store: &DeliveryStore, task: &DeliveryTask, done: usize) -> Refusal {
    reject(store, publish(store, task, None, PAIR), None, done)
}

// Reject the first unconfirmed position, or the report itself after both creations.
fn reject(
    store: &DeliveryStore,
    (live, revision): (SubmissionAuthority, u64),
    report: Option<Uuid>,
    done: usize,
) -> Refusal {
    let task = &live.task;
    let approval = approve(store, &live, revision);
    let ids: Vec<_> = (0..done).map(|_| Uuid::new_v4()).collect();
    let op = store
        .submit(
            approved(task, &approval),
            || Some(live.clone()),
            |_| {
                assert!(report.is_some());
                Ok(evidence(task, revision, &mixed_refs(None, &[])))
            },
            |request| upload_report(request, report.unwrap()),
            |request| match ids.get(request.ordinal) {
                Some(&id) => created(request, id),
                None => CreateDefectReply::Rejected,
            },
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!(op.state, Rejected);
    assert_eq!(
        op.step,
        if done == 2 {
            Conclusion
        } else {
            CreateDefect { ordinal: done }
        }
    );
    assert_receipts(store, task, revision, &ids);
    Refusal {
        live,
        approval,
        op,
        report,
        ids,
    }
}

fn snapshot(store: &DeliveryStore, task: &DeliveryTask) -> PathBuf {
    let key = store::key(&task.owner, &task.remote_task_id).unwrap();
    let id: String = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT snapshot_id FROM deliveries WHERE task_key=?1",
            [key],
            |r| r.get(0),
        )
        .unwrap();
    store.root.join(files::managed_name(&id, false).unwrap())
}

fn verify_mixed(
    request: VerificationRequest<'_>,
    task: &DeliveryTask,
    revision: u64,
    report: Uuid,
    ids: &[Uuid],
) -> Result<VerificationEvidence, VerificationError> {
    let refs = mixed_refs(Some(report), ids);
    assert_eq!((request.task, request.revision), (task, revision));
    assert_eq!(
        request.references,
        &BTreeSet::from_iter(refs.iter().copied())
    );
    Ok(evidence(task, revision, &refs))
}

fn assert_manual(store: &DeliveryStore, live: &SubmissionAuthority, revision: u64) {
    assert!(record(store, &live.task).manual_only);
    let error = assert_denied(store, &live.task, unedited(revision), Some(live));
    assert!(
        matches!(error, StoreError::ManualSubmissionRequired),
        "{error:?}"
    );
}

#[test]
fn two_revisions_lock_same_title_creations_by_origin_and_require_fresh_manual_approval() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let refused = mixed(&store, &task, 1);
    let live = &refused.live;
    let claim = || Some(live.clone());
    let report = refused.report.unwrap();
    let ids = [refused.ids[0], Uuid::new_v4()];
    let before = snapshot(&store, &task);
    assert!(before.join(files::EXECUTION_LOCK).is_file());
    let mut view = refused.review(&store);
    assert_eq!(view.task, task);
    assert_eq!(view.revision, refused.op.revision);
    assert_eq!(view.operation, refused.op);
    assert_eq!(view.conclusion, RevisionConclusion::Fail);
    assert_eq!(view.reason.as_deref(), Some("mismatch"));
    assert_eq!(view.note.as_deref(), Some("compare"));
    assert_eq!(
        view.attachments,
        [ReviewAttachment {
            field: "report".into(),
            name: "report.bin".into(),
            bytes: REPORT.len() as u64
        }]
    );
    assert_eq!(view.bug_ids, existing());
    assert_eq!(view.locked_bug_ids, ids[..1]);
    assert_eq!(view.remaining.len(), 1);
    assert_eq!(view.remaining[0].ordinal, 1);
    assert_eq!(
        view.remaining[0].defect,
        NewDefect {
            title: "total".into(),
            severity: DefectSeverity::Blocker,
            found_stage: FoundStage::Dev,
        }
    );
    let debug = format!("{:?}", view.ticket);
    for private in [
        store.root.to_str().unwrap(),
        "report.bin",
        "mismatch",
        "total",
        "compare",
    ] {
        assert!(!debug.contains(private));
    }
    let revised = NewDefect {
        title: "total after rounding".into(),
        severity: DefectSeverity::Major,
        found_stage: FoundStage::Test,
    };
    for (ordinal, proposal) in [
        (0, None),
        (0, Some(revised.clone())),
        (2, Some(revised.clone())),
        (2, None),
        (usize::MAX, None),
    ] {
        let changes = RevisionChanges {
            proposals: [(ordinal, proposal)].into(),
            ..correction("otherwise valid")
        };
        assert!(matches!(
            store.save_revision(&view.ticket, changes, claim),
            Err(StoreError::InvalidRevision)
        ));
    }
    // Display data is not authority to change the locked IDs or attachment references.
    view.bug_ids.clear();
    view.locked_bug_ids.clear();
    view.fields.clear();
    let changes = RevisionChanges {
        proposals: [(1, Some(revised.clone()))].into(),
        ..Default::default()
    };
    let next = refused.save(&store, &view.ticket, changes);
    assert!(matches!(
        store.save_revision(&view.ticket, correction("late"), claim),
        Err(StoreError::Conflict)
    ));
    let fresh = snapshot(&store, &task);
    assert_ne!(fresh, before);
    assert!(!fresh.join(files::EXECUTION_LOCK).try_exists().unwrap());
    drop(store);

    let store = DeliveryStore::open(&paths).unwrap();
    assert_manual(&store, live, next);
    let review = store.review_defects(&task, next, claim).unwrap();
    assert_eq!(review.ticket.generation(), 0);
    assert!(!review.ticket.is_confirmed());
    assert_eq!(review.attachments, view.attachments);
    let Some(Delivery::Fail {
        defects, bug_ids, ..
    }) = review.record.draft
    else {
        panic!("not Fail")
    };
    assert_eq!(defects.as_slice(), std::slice::from_ref(&revised));
    assert_eq!(bug_ids, [existing().as_slice(), &ids[..1]].concat());
    assert!(matches!(
        store.submit(
            command(&task, unedited(next), Explicit),
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send
        ),
        Err(StoreError::ConfirmationRequired)
    ));
    let approved_again = store.confirm_defects(&review.ticket, claim).unwrap();
    assert_eq!(approved_again.generation(), refused.approval.generation());
    assert!(matches!(
        store.submit(
            SubmissionCommand {
                confirmation: Some(&refused.approval),
                ..command(&task, unedited(next), Explicit)
            },
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send
        ),
        Err(StoreError::ConfirmationRequired | StoreError::Conflict)
    ));
    assert_manual(&store, live, next);
    let mut calls = Vec::new();
    let verified = Cell::new(None);
    let second = store
        .submit(
            approved(&task, &approved_again),
            claim,
            |request| {
                verified.set(Some(request.revision));
                verify_mixed(request, &task, next, report, &ids[..1])
            },
            never_upload,
            |request| {
                assert_eq!(verified.get(), Some(next));
                calls.push((request.revision, request.ordinal, request.defect.clone()));
                created(request, ids[1])
            },
            |request| {
                assert_eq!(request.delivery, &mixed_conclusion(report, &ids));
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    assert_eq!(calls, [(next, 0, revised)]);
    assert_eq!((second.state, &second.step), (Rejected, &Conclusion));
    assert_ne!(second.operation_id, refused.op.operation_id);
    assert!(fresh.join(files::EXECUTION_LOCK).is_file());
    let last = store.review_revision(edit(&task, &second), claim).unwrap();
    assert!(last.remaining.is_empty());
    assert_eq!(last.bug_ids, existing());
    assert_eq!(last.locked_bug_ids, ids);
    // The newly locked prefix is a real change, even with an otherwise empty patch.
    let final_revision = store
        .save_revision(&last.ticket, RevisionChanges::default(), claim)
        .unwrap();
    assert_eq!(final_revision, next + 1);
    assert_receipts(&store, &task, refused.op.revision, &ids[..1]);
    assert_receipts(&store, &task, next, &ids[1..]);
    assert_manual(&store, live, final_revision);
    let draft = record(&store, &task).draft.unwrap();
    let accepted = store
        .submit(
            command(&task, unedited(final_revision), Explicit),
            claim,
            |request| {
                verified.set(Some(request.revision));
                verify_mixed(request, &task, final_revision, report, &ids)
            },
            never_upload,
            never_create,
            |request| {
                assert_eq!(verified.get(), Some(final_revision));
                assert_eq!(request.delivery, &mixed_conclusion(report, &ids));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, Accepted);
    let observed = store
        .submit(
            command(&task, unedited(final_revision), Automatic),
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
        .unwrap();
    assert_eq!(observed, accepted);
    assert_accepted_after_reopen(&paths, live, &draft, &accepted);
}

#[test]
fn scalar_patch_revalidates_the_schema_and_never_edits_file_typed_text() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema =
        br#"[{"key":"report","type":"file","required":true},{"key":"previous","type":"file"},
        {"key":"remote","type":"file"},{"key":"unused","type":"file"},{"key":"url","type":"link"},
        {"key":"remove_id","type":"file"},{"key":"remove_url","type":"file"},
        {"key":"summary","type":"text","required":true},{"key":"count","type":"number"},
        {"key":"grade","type":"enum","options":["A","B"]}]"#;
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), unedited(0))
        .unwrap();
    fs::write(turn.path().join("files/report.bin"), REPORT).unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(PAIR).unwrap();
    body["fields"] = json!({"report":{"file":"report.bin"},"previous":ID,"remote":"https://old.test/file",
        "remove_id":ID,"remove_url":"https://old.test/remove",
        "url":"https://old.test/page","summary":"old","count":3,"grade":"A"});
    body["bug_ids"] = json!(existing().map(|id| id.to_string()));
    write_result(&turn, body.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    let report = Uuid::new_v4();
    let refused = reject(
        &store,
        (authority(&task, &f, Some(schema)), revision),
        Some(report),
        2,
    );
    let view = refused.review(&store);
    assert!(view.remaining.is_empty());
    assert_eq!(view.bug_ids, existing());
    assert_eq!(view.locked_bug_ids, refused.ids);
    assert_eq!(view.fields["previous"], FieldValue::Text(ID.into()));
    assert_eq!(
        view.fields["remote"],
        FieldValue::Text("https://old.test/file".into())
    );
    let claim = || Some(refused.live.clone());
    let text = |s: &str| Some(FieldValue::Text(s.into()));
    // File fields now admit remote references, never local substitutions or malformed text.
    for (key, value) in [
        ("report", None),
        ("report", text(ID)),
        ("previous", Some(FieldValue::File("else.bin".into()))),
        ("previous", text(&Uuid::nil().to_string())),
        ("remote", text("file:///new.test/file")),
        ("remote", Some(FieldValue::Material(ID.into()))),
        ("unused", text("not a UUID")),
        ("unused", Some(FieldValue::File("else.bin".into()))),
        ("unused", Some(FieldValue::Material(ID.into()))),
        ("summary", Some(FieldValue::File("../else.bin".into()))),
        ("summary", None),
        ("summary", text(" ")),
        ("count", text("4")),
        ("unknown", text("added")),
        ("grade", text("C")),
        ("url", text("not a url")),
    ] {
        let changes = RevisionChanges {
            fields: [(key.into(), value)].into(),
            ..correction("valid")
        };
        let result = store.save_revision(&view.ticket, changes, claim);
        assert!(
            matches!(result, Err(StoreError::InvalidRevision)),
            "{key}: {result:?}"
        );
    }
    assert_eq!(
        observe(&store, &refused.live, unedited(revision)),
        refused.op
    );
    let changes = RevisionChanges {
        fields: [
            ("summary".into(), text("new")),
            ("grade".into(), None),
            ("count".into(), Some(FieldValue::Number(4.into()))),
            ("url".into(), text("https://new.test/page")),
            ("previous".into(), text(&report.to_string())),
            ("remote".into(), text("https://new.test/file")),
            ("unused".into(), text(ID)),
            ("remove_id".into(), None),
            ("remove_url".into(), None),
        ]
        .into(),
        note: RevisionNote::Clear,
        ..correction("corrected")
    };
    let next = refused.save(&store, &view.ticket, changes);
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    assert_manual(&store, &refused.live, next);
    let verified = Cell::new(false);
    let accepted = store
        .submit(
            command(&task, unedited(next), Explicit),
            claim,
            |request| {
                verified.set(true);
                verify_mixed(request, &task, next, report, &refused.ids)
            },
            never_upload,
            never_create,
            |request| {
                let Delivery::Fail {
                    fields,
                    reason,
                    note,
                    defects,
                    bug_ids,
                } = request.delivery
                else {
                    panic!("not Fail")
                };
                assert!(verified.get());
                assert_eq!(reason, "corrected");
                assert!(note.is_none() && defects.is_empty());
                assert_eq!(bug_ids, &[existing().as_slice(), &refused.ids].concat());
                assert_eq!(fields.len(), 7);
                assert_eq!(fields["report"], FieldValue::Text(report.to_string()));
                assert_eq!(fields["previous"], FieldValue::Text(report.to_string()));
                assert_eq!(fields["unused"], FieldValue::Text(ID.into()));
                assert!(!fields.contains_key("remove_id"));
                assert!(!fields.contains_key("remove_url"));
                assert_eq!(
                    fields["remote"],
                    FieldValue::Text("https://new.test/file".into())
                );
                assert_eq!(
                    fields["url"],
                    FieldValue::Text("https://new.test/page".into())
                );
                assert_eq!(fields["summary"], FieldValue::Text("new".into()));
                assert_eq!(fields["count"], FieldValue::Number(4.into()));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, Accepted);
}

#[test]
fn revision_boundary_reason_only_edit_preserves_7000_simple_bug_ids_in_order() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    // Reverse UUID order distinguishes the draft from the sorted verification set.
    let base = Uuid::parse_str(ID).unwrap().as_u128();
    let ids: Vec<_> = (0..7000_u128)
        .rev()
        .map(|i| Uuid::from_u128(base + i))
        .collect();
    let body = serde_json::to_vec(&json!({
        "conclusion":"fail", "reason":"x",
        "bug_ids": ids.iter().map(|id| id.simple().to_string()).collect::<Vec<_>>()
    }))
    .unwrap();
    assert!(body.len() <= MAX_DELIVERY_BYTES);
    assert!(body.len() + 4 * ids.len() > MAX_DELIVERY_BYTES);
    let (live, revision) = publish(&store, &task, None, &body);
    let claim = || Some(live.clone());
    let refs: Vec<_> = ids.iter().copied().map(ResourceRef::Defect).collect();
    let op = store
        .submit(
            command(&task, unedited(revision), Explicit),
            claim,
            |request| {
                assert_eq!(request.references.len(), ids.len());
                Ok(evidence(&task, revision, &refs))
            },
            never_upload,
            never_create,
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!((op.state, &op.step), (Rejected, &Conclusion));
    let view = store.review_revision(edit(&task, &op), claim).unwrap();
    assert_eq!(view.conclusion, RevisionConclusion::Fail);
    assert_eq!(view.reason.as_deref(), Some("x"));
    assert!(view.remaining.is_empty());
    assert_eq!(view.bug_ids, ids);
    assert!(view.locked_bug_ids.is_empty());

    let next = store
        .save_revision(&view.ticket, correction("y"), claim)
        .unwrap();
    assert_eq!(next, revision + 1);
    let saved = record(&store, &task);
    assert_eq!(saved.revision, next);
    assert!(saved.manual_only);
    assert_eq!(saved.submission, None);
    let Some(Delivery::Fail {
        reason,
        defects,
        bug_ids,
        ..
    }) = saved.draft
    else {
        panic!("expected the revised Fail")
    };
    assert_eq!(reason, "y");
    assert!(defects.is_empty());
    assert_eq!(bug_ids, ids);
}

#[test]
fn revision_boundary_reason_only_edit_preserves_the_reviewed_number_after_reopen() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema = br#"[{"key":"ratio","type":"number","required":true}]"#;
    // Feed the producer's exact decimal to the first parser, not a re-encoded float.
    let body = br#"{"conclusion":"fail","reason":"x","fields":{"ratio":0.100000000000000048}}"#;
    let (live, revision) = publish(&store, &task, Some(schema), body);
    let claim = || Some(live.clone());
    let op = store
        .submit(
            command(&task, unedited(revision), Explicit),
            claim,
            never_verify,
            never_upload,
            never_create,
            |_| SubmissionReply::Rejected,
        )
        .unwrap();
    assert_eq!((op.state, &op.step), (Rejected, &Conclusion));
    let review = store.review_revision(edit(&task, &op), claim).unwrap();
    assert_eq!(review.conclusion, RevisionConclusion::Fail);
    assert_eq!(review.reason.as_deref(), Some("x"));
    assert!(review.remaining.is_empty());
    assert!(matches!(
        review.fields.get("ratio"),
        Some(FieldValue::Number(_))
    ));
    let next = store
        .save_revision(&review.ticket, correction("y"), claim)
        .unwrap();
    assert_eq!(next, revision + 1);
    drop(store);

    let reopened = DeliveryStore::open(&paths).unwrap();
    let saved = record(&reopened, &task);
    assert_eq!(saved.revision, next);
    let Some(Delivery::Fail { fields, reason, .. }) = saved.draft else {
        panic!("expected the revised Fail")
    };
    assert_eq!(reason, "y");
    assert_eq!(fields, review.fields);
}

#[test]
fn unchanged_or_malformed_edits_do_not_consume_the_ticket() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let refused = bare(&store, &task, 0);
    let view = refused.review(&store);
    let unchanged = view.remaining[1].defect.clone();
    for changes in [
        RevisionChanges::default(),
        RevisionChanges {
            note: RevisionNote::Set("compare".into()),
            proposals: [(1, Some(unchanged.clone()))].into(),
            ..correction("mismatch")
        },
        correction(" \t"),
        correction(&"x".repeat(MAX_DELIVERY_BYTES)),
        RevisionChanges {
            proposals: [(
                1,
                Some(NewDefect {
                    title: " ".into(),
                    ..unchanged
                }),
            )]
            .into(),
            ..Default::default()
        },
    ] {
        let result = store.save_revision(&view.ticket, changes, || Some(refused.live.clone()));
        assert!(
            matches!(result, Err(StoreError::InvalidRevision)),
            "{result:?}"
        );
    }
    assert_eq!(
        observe(&store, &refused.live, unedited(refused.op.revision)),
        refused.op
    );
    let next = refused.save(
        &store,
        &view.ticket,
        RevisionChanges {
            note: RevisionNote::Set("reviewed".into()),
            ..Default::default()
        },
    );
    assert!(
        matches!(record(&store, &task).draft, Some(Delivery::Fail { note: Some(note), defects, .. }) if note == "reviewed" && defects.len() == 2)
    );
    assert_manual(&store, &refused.live, next);
    // This intact history really has no creations. A normal new turn is still legal.
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let turn = store
        .begin(&task, None, retry.source.clone(), unedited(next))
        .unwrap();
    write_result(&turn, PASS);
    let latest = store.promote(turn, &retry.finish()).unwrap();
    assert!(!record(&store, &task).manual_only);
    let accepted = store
        .submit(
            command(&task, unedited(latest), Automatic),
            || Some(authority(&task, &retry, None)),
            never_verify,
            never_upload,
            never_create,
            |_| SubmissionReply::Accepted,
        )
        .unwrap();
    assert_eq!(accepted.state, Accepted);
}
