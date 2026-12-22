use super::*;
use crate::multica_delivery::{DefectSeverity, FoundStage, NewDefect};
use creation::{PAIR, approve, approved, created, existing};
use references::evidence;
use serde_json::json;
use uuid::Uuid;

fn reason(text: &str) -> RevisionChanges {
    RevisionChanges {
        reason: Some(text.into()),
        ..Default::default()
    }
}

#[track_caller]
fn invalid(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    ticket: &EditTicket,
    changes: RevisionChanges,
) {
    let result = store.save_edit(ticket, changes, || Some(live.clone()));
    assert!(
        matches!(result, Err(StoreError::InvalidRevision)),
        "{result:?}"
    );
}

#[test]
fn pass_revalidates_scalars_and_ignores_mutations_of_the_display_record() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema =
        br#"[{"key":"summary","type":"text","required":true},{"key":"count","type":"number"},
        {"key":"grade","type":"enum","options":["A","B"]},{"key":"url","type":"link"},
        {"key":"previous","type":"file"}]"#;
    let body = json!({"conclusion":"pass", "note":"original", "fields":{
        "summary":"old", "count":1, "grade":"A", "url":"https://kept.test", "previous":ID}});
    let (live, revision) = publish(&store, &task, Some(schema), body.to_string().as_bytes());
    let mut view = take_plain(&store, &live, revision, 0);
    let text = |s: &str| Some(FieldValue::Text(s.into()));
    let patch = || RevisionChanges {
        note: RevisionNote::Set("reviewed".into()),
        ..Default::default()
    };
    for changes in [
        RevisionChanges::default(),
        RevisionChanges {
            fields: [("summary".into(), text("old"))].into(),
            note: RevisionNote::Set("original".into()),
            ..Default::default()
        },
        RevisionChanges {
            reason: Some("not allowed".into()),
            ..patch()
        },
        RevisionChanges {
            proposals: [(0, None)].into(),
            ..patch()
        },
    ] {
        invalid(&store, &live, &view.ticket, changes);
    }
    for (key, value) in [
        ("summary", None),
        ("summary", text("  ")),
        ("count", text("2")),
        ("grade", text("C")),
        ("url", text("not a link")),
        ("extra", text("x")),
        ("previous", None),
        ("previous", text("https://other.test")),
        ("summary", Some(FieldValue::File("new.txt".into()))),
        ("summary", Some(FieldValue::Material(ID.into()))),
    ] {
        invalid(
            &store,
            &live,
            &view.ticket,
            RevisionChanges {
                fields: [(key.into(), value)].into(),
                ..patch()
            },
        );
    }
    let held = record(&store, &task);
    assert!(held.is_editing());
    assert_eq!(held.draft, view.record.draft);
    view.record.task.flow_round += 1;
    view.record.revision += 1;
    view.record.edit_generation = 0;
    view.record.source = DirectFixture::new(&task.owner, "prompt-1", 1).source;
    view.record.output_schema = None;
    view.record.draft = None;
    let changes = RevisionChanges {
        fields: [
            ("summary".into(), text("new")),
            ("count".into(), Some(FieldValue::Number(2.into()))),
            ("grade".into(), None),
        ]
        .into(),
        ..patch()
    };
    let next = store
        .save_edit(&view.ticket, changes, || Some(live.clone()))
        .unwrap();
    assert_eq!(next, revision + 1);
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let saved = manual_record(&store, &live, next, 2);
    assert_eq!(
        saved.draft,
        Some(Delivery::Pass {
            fields: [
                ("summary".into(), FieldValue::Text("new".into())),
                ("count".into(), FieldValue::Number(2.into())),
                ("url".into(), FieldValue::Text("https://kept.test".into())),
                ("previous".into(), FieldValue::Text(ID.into())),
            ]
            .into(),
            note: Some("reviewed".into()),
        })
    );
}

#[test]
fn blocked_only_changes_reason_and_preserves_the_blocking_issue() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema = br#"[{"key":"summary","type":"text","required":true}]"#;
    let body = json!({"conclusion":"blocked", "category":"issue", "block_issue_id":ID, "reason":"waiting"});
    let (live, revision) = publish(&store, &task, Some(schema), body.to_string().as_bytes());
    let view = take_plain(&store, &live, revision, 0);
    let update = || reason("still waiting");
    for changes in [
        reason("waiting"),
        reason(" \t"),
        RevisionChanges {
            fields: [("summary".into(), Some(FieldValue::Text("done".into())))].into(),
            ..update()
        },
        RevisionChanges {
            note: RevisionNote::Set("done".into()),
            ..update()
        },
        RevisionChanges {
            note: RevisionNote::Clear,
            ..update()
        },
        RevisionChanges {
            proposals: [(0, None)].into(),
            ..update()
        },
    ] {
        invalid(&store, &live, &view.ticket, changes);
    }
    let next = store
        .save_edit(&view.ticket, update(), || Some(live.clone()))
        .unwrap();
    assert_eq!(next, revision + 1);
    let issue = Uuid::parse_str(ID).unwrap();
    assert_eq!(
        manual_record(&store, &live, next, 2).draft,
        Some(Delivery::Blocked {
            category: BlockCategory::Issue(issue),
            reason: "still waiting".into(),
        })
    );
}

#[test]
fn fail_edits_uncreated_ordinals_and_requires_new_approval_before_explicit_creation() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema = br#"[{"key":"summary","type":"text","required":true}]"#;
    let mut body: serde_json::Value = serde_json::from_slice(PAIR).unwrap();
    body["fields"] = json!({"summary":"old"});
    body["bug_ids"] = json!(existing().map(|id| id.to_string()));
    let (live, revision) = publish(&store, &task, Some(schema), body.to_string().as_bytes());
    let claim = || Some(live.clone());
    let old = approve(&store, &live, revision);
    let view = take_plain(&store, &live, revision, 0);
    let Some(Delivery::Fail { defects, .. }) = view.record.draft else {
        panic!("not Fail")
    };
    assert_eq!(defects.len(), 2);
    assert_eq!(defects[0].title, defects[1].title);
    let revised = NewDefect {
        title: "rounded total".into(),
        severity: DefectSeverity::Major,
        found_stage: FoundStage::Test,
    };
    let proposal = |ordinal, defect| RevisionChanges {
        proposals: [(ordinal, defect)].into(),
        ..Default::default()
    };
    for changes in [
        reason(" "),
        proposal(1, Some(defects[1].clone())),
        proposal(2, Some(revised.clone())),
        proposal(usize::MAX, None),
        proposal(
            0,
            Some(NewDefect {
                title: " ".into(),
                ..revised.clone()
            }),
        ),
    ] {
        invalid(&store, &live, &view.ticket, changes);
    }
    let changes = RevisionChanges {
        fields: [("summary".into(), Some(FieldValue::Text("new".into())))].into(),
        note: RevisionNote::Clear,
        proposals: [(0, None), (1, Some(revised.clone()))].into(),
        ..reason("corrected")
    };
    let next = store.save_edit(&view.ticket, changes, claim).unwrap();
    assert_eq!(next, revision + 1);
    let saved = manual_record(&store, &live, next, 2);
    assert_eq!(
        saved.draft,
        Some(Delivery::Fail {
            fields: [("summary".into(), FieldValue::Text("new".into()))].into(),
            note: None,
            reason: "corrected".into(),
            defects: vec![revised.clone()],
            bug_ids: existing().to_vec(),
        })
    );
    let fresh = store.review_defects(&task, next, claim).unwrap().ticket;
    assert!(!fresh.is_confirmed());
    assert_eq!(fresh.generation(), 0);
    let attempt = |confirmation: Option<&DefectReviewTicket>| {
        store.submit(
            SubmissionCommand {
                confirmation,
                ..command(&task, saved.version(), Explicit)
            },
            claim,
            never_verify,
            never_upload,
            never_create,
            never_send,
        )
    };
    assert!(matches!(
        attempt(None),
        Err(StoreError::ConfirmationRequired)
    ));
    let confirmed = store.confirm_defects(&fresh, claim).unwrap();
    assert_eq!(old.generation(), confirmed.generation());
    assert!(matches!(
        attempt(Some(&old)),
        Err(StoreError::ConfirmationRequired | StoreError::Conflict)
    ));
    assert!(!has_operation(&store));
    let id = Uuid::new_v4();
    let mut creations = Vec::new();
    let accepted = store
        .submit(
            approved(&task, &confirmed),
            claim,
            |_| Ok(evidence(&task, next, &existing().map(ResourceRef::Defect))),
            never_upload,
            |request| {
                creations.push((request.revision, request.ordinal, request.defect.clone()));
                created(request, id)
            },
            |request| {
                let Delivery::Fail {
                    defects, bug_ids, ..
                } = request.delivery
                else {
                    panic!("not Fail")
                };
                assert!(defects.is_empty());
                assert_eq!(bug_ids, &[existing()[0], existing()[1], id]);
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(creations, [(next, 0, revised)]);
    assert_eq!(accepted.state, SubmissionState::Accepted);
}
