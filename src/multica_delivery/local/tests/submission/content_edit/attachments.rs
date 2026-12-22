use super::*;
use creation::{mixed_refs, publish_mixed};

#[test]
fn remote_file_and_ordinary_bug_replacements_verify_only_the_new_typed_references() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema = br#"[{"key":"report","type":"file","required":true},{"key":"copy","type":"file"},
        {"key":"old","type":"file"},{"key":"extra","type":"file"}]"#;
    let body = json!({"conclusion":"fail", "reason":"mismatch", "bug_ids":[ID], "fields":{
        "report":"https://old.test/report", "copy":ID, "old":"http://old.test/log"
    }});
    let (live, revision) = publish(&store, &task, Some(schema), body.to_string().as_bytes());
    let [shared, old] = existing();
    let other = Uuid::new_v4();
    let claim = || Some(live.clone());
    let view = take(&store, &live, unedited(revision));
    assert!(view.locked_bug_ids.is_empty());
    let save = |changes| store.save_edit(&view.ticket, changes, claim);
    let text = |s: &str| Some(FieldValue::Text(s.into()));
    for value in [
        None,
        text("file:///private"),
        text("report.bin"),
        text("https:report"),
        Some(FieldValue::File("report.bin".into())),
        Some(FieldValue::Material(ID.into())),
    ] {
        invalid(save(RevisionChanges {
            fields: [("report".into(), value)].into(),
            ..Default::default()
        }));
    }
    for ids in [vec![old], vec![Uuid::nil()], vec![shared, shared]] {
        invalid(save(RevisionChanges {
            bug_ids: Some(ids),
            ..Default::default()
        }));
    }
    let http = "http://example.test:80/a%2Fb";
    let https = "https://EXAMPLE.test/log?view=1#top";
    let next = save(RevisionChanges {
        fields: [
            ("report".into(), text(&shared.to_string())),
            ("copy".into(), text(http)),
            ("old".into(), None),
            ("extra".into(), text(https)),
        ]
        .into(),
        bug_ids: Some(vec![other, shared]),
        ..Default::default()
    })
    .unwrap();
    let saved = record(&store, &task);
    let verified = Cell::new(false);
    let op = store
        .submit(
            command(&task, saved.version(), Explicit),
            claim,
            |request| {
                verified.set(true);
                Ok(verify(
                    request,
                    &task,
                    next,
                    &[Attachment(shared), Defect(shared), Defect(other)],
                ))
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                assert_eq!(
                    request.delivery,
                    &Delivery::Fail {
                        fields: [
                            ("report".into(), FieldValue::Text(shared.to_string())),
                            ("copy".into(), FieldValue::Text(http.into())),
                            ("extra".into(), FieldValue::Text(https.into())),
                        ]
                        .into(),
                        reason: "mismatch".into(),
                        note: None,
                        defects: vec![],
                        bug_ids: vec![other, shared],
                    }
                );
                SubmissionReply::Rejected
            },
        )
        .unwrap();
    let view = review(&store, &live, &op).unwrap();
    assert_eq!(view.bug_ids, [other, shared]);
    assert!(view.locked_bug_ids.is_empty());
    let last = store
        .save_revision(
            &view.ticket,
            RevisionChanges {
                fields: [
                    ("report".into(), text(https)),
                    ("copy".into(), None),
                    ("extra".into(), None),
                ]
                .into(),
                bug_ids: Some(vec![]),
                ..Default::default()
            },
            claim,
        )
        .unwrap();
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let saved = record(&store, &task);
    assert_eq!(saved.revision, last);
    let accepted = store
        .submit(
            command(&task, saved.version(), Explicit),
            claim,
            never_verify,
            never_upload,
            never_create,
            |request| {
                let Delivery::Fail {
                    fields, bug_ids, ..
                } = request.delivery
                else {
                    panic!("not Fail")
                };
                assert!(bug_ids.is_empty());
                assert_eq!(fields.len(), 1);
                assert_eq!(fields["report"], FieldValue::Text(https.into()));
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(accepted.state, Accepted);
}

#[test]
fn even_a_definitive_refusal_or_unsent_intent_at_upload_is_not_a_content_revision() {
    for state in [Rejected, NotSent] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let peer = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish_mixed(&store, &task, 0, 0);
        let approval = approve(&store, &live, revision);
        let op = store
            .submit(
                approved(&task, &approval),
                || (state == Rejected || !has_operation(&peer)).then(|| live.clone()),
                |request| Ok(verify(request, &task, revision, &mixed_refs(None, &[]))),
                |_| {
                    assert_eq!(state, Rejected);
                    UploadReply::Rejected
                },
                never_create,
                never_send,
            )
            .unwrap();
        assert_eq!(op.state, state);
        assert_eq!(
            op.step,
            SubmissionStep::Upload {
                field: "report".into()
            }
        );
        assert!(matches!(
            review(&peer, &live, &op),
            Err(StoreError::Conflict)
        ));
        assert_eq!(record(&peer, &task).submission, Some(op));
    }
}

fn assert_frozen(save: impl Fn(RevisionChanges) -> Result<u64, StoreError>) {
    invalid(save(switch(Blocked(BlockCategory::Other), Some("waiting"))));
    for value in [
        None,
        Some(FieldValue::Text(ID.into())),
        Some(FieldValue::Text("https://example.test/new".into())),
        Some(FieldValue::File("new.bin".into())),
        Some(FieldValue::Material(ID.into())),
    ] {
        invalid(save(RevisionChanges {
            fields: [("report".into(), value)].into(),
            note: RevisionNote::Set("otherwise valid".into()),
            ..Default::default()
        }));
    }
}

#[test]
fn pending_and_uploaded_file_or_material_stays_in_place_across_both_completion_switches() {
    // Test each alone: either kind must independently prevent switching to Blocked.
    for material in [false, true] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let schema = br#"[{"key":"report","type":"file"}]"#;
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store
            .begin(&task, Some(schema), f.source.clone(), unedited(0))
            .unwrap();
        let (turn, field, bytes) = if material {
            let set = offer(&store, &task);
            let field = json!({"material_id":set.files.attachments[0].field});
            (
                turn.with_materials(set).unwrap(),
                field,
                b"producer bytes".as_slice(),
            )
        } else {
            fs::write(turn.path().join("files/report.bin"), creation::REPORT).unwrap();
            (turn, json!({"file":"report.bin"}), creation::REPORT)
        };
        let body = json!({"conclusion":"pass", "fields":{"report":field}});
        write_result(&turn, body.to_string().as_bytes());
        let revision = store.promote(turn, &f.finish()).unwrap();
        let live = authority(&task, &f, Some(schema));
        let claim = || Some(live.clone());
        let edit = take(&store, &live, unedited(revision));
        let save = |changes| store.save_edit(&edit.ticket, changes, claim);
        assert_frozen(save);
        let next = save(switch(Fail, Some("mismatch"))).unwrap();
        drop(store);

        let store = DeliveryStore::open(&paths).unwrap();
        let saved = record(&store, &task);
        assert_eq!(saved.revision, next);
        let report = Uuid::new_v4();
        let mut uploaded = None;
        let refused = store
            .submit(
                command(&task, saved.version(), Explicit),
                claim,
                never_verify,
                |request| {
                    assert_eq!(uploaded.replace(request.operation_id), None);
                    assert_eq!((request.field, request.revision), ("report", next));
                    let mut payload = Vec::new();
                    request.reader.read_to_end(&mut payload).unwrap();
                    assert_eq!(payload, bytes);
                    UploadReply::Confirmed(UploadConfirmation {
                        task: task.clone(),
                        revision: next,
                        operation_id: request.operation_id,
                        field: "report".into(),
                        attachment_id: report,
                    })
                },
                never_create,
                |request| {
                    assert!(matches!(request.delivery, Delivery::Fail { fields, .. }
                    if fields["report"] == FieldValue::Text(report.to_string())));
                    SubmissionReply::Rejected
                },
            )
            .unwrap();
        assert_eq!(uploaded, Some(refused.operation_id));
        let view = review(&store, &live, &refused).unwrap();
        assert_eq!(view.attachments, edit.attachments);
        let save = |changes| store.save_revision(&view.ticket, changes, claim);
        assert_frozen(save);
        let last = save(switch(Pass, None)).unwrap();
        drop(store);

        let store = DeliveryStore::open(&paths).unwrap();
        let saved = record(&store, &task);
        assert_eq!(saved.draft, edit.record.draft);
        let verified = Cell::new(false);
        let accepted = store
            .submit(
                command(&task, saved.version(), Explicit),
                claim,
                |request| {
                    verified.set(true);
                    Ok(verify(request, &task, last, &[Attachment(report)]))
                },
                never_upload,
                never_create,
                |request| {
                    assert!(verified.get());
                    assert!(matches!(request.delivery, Delivery::Pass { fields, .. }
                    if fields["report"] == FieldValue::Text(report.to_string())));
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_eq!(accepted.state, Accepted);
    }
}
