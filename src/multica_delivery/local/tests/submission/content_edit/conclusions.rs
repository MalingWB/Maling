use super::*;

const REQUIRED: &[u8] = br#"[{"key":"summary","type":"text","required":true}]"#;

#[test]
fn all_six_switches_keep_only_shared_content_and_require_the_new_conclusions_inputs() {
    let pass = json!({"conclusion":"pass", "note":"keep", "fields":{"summary":"done"}});
    let mut fail: serde_json::Value = serde_json::from_slice(PAIR).unwrap();
    fail["note"] = pass["note"].clone();
    fail["fields"] = pass["fields"].clone();
    fail["bug_ids"] = json!([ID]);
    let blocked =
        json!({"conclusion":"blocked", "category":"issue", "block_issue_id":ID, "reason":"old"});
    let block = Blocked(BlockCategory::Upstream);
    for (body, target) in [
        (&pass, Fail),
        (&pass, block),
        (&fail, Pass),
        (&fail, block),
        (&blocked, Pass),
        (&blocked, Fail),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let (live, revision) = publish(&store, &task, Some(REQUIRED), body.to_string().as_bytes());
        let view = take(&store, &live, unedited(revision));
        assert!(view.locked_bug_ids.is_empty());
        let save = |changes| store.save_edit(&view.ticket, changes, || Some(live.clone()));
        let from_blocked = body["conclusion"] == "blocked";
        let reason = match target {
            Pass => None,
            Fail => Some("new failure"),
            Blocked(_) => Some("new blocker"),
        };
        let change = || {
            let mut changes = switch(target, reason);
            if from_blocked {
                changes
                    .fields
                    .insert("summary".into(), Some(FieldValue::Text("done".into())));
            }
            changes
        };
        if from_blocked {
            invalid(save(switch(target, reason)));
        }
        if reason.is_some() {
            for missing in [None, Some("  ".into())] {
                invalid(save(RevisionChanges {
                    reason: missing,
                    ..change()
                }));
            }
        } else {
            invalid(save(RevisionChanges {
                reason: Some("stale".into()),
                ..change()
            }));
        }
        if target != Fail {
            invalid(save(RevisionChanges {
                bug_ids: Some(vec![existing()[0]]),
                ..change()
            }));
            invalid(save(RevisionChanges {
                append_proposals: vec![proposal()],
                ..change()
            }));
            invalid(save(RevisionChanges {
                proposals: [(0, None)].into(),
                ..change()
            }));
        }
        if matches!(target, Blocked(_)) {
            invalid(save(RevisionChanges {
                note: RevisionNote::Clear,
                ..change()
            }));
            invalid(save(RevisionChanges {
                fields: [("summary".into(), Some(FieldValue::Text("stale".into())))].into(),
                ..change()
            }));
        }
        assert_eq!(record(&store, &task).draft, view.record.draft);
        let next = save(change()).unwrap();
        assert_eq!(next, revision + 1);
        let fields = [("summary".into(), FieldValue::Text("done".into()))].into();
        let note = (!from_blocked).then(|| "keep".into());
        let expected = match target {
            Pass => Delivery::Pass { fields, note },
            Fail => Delivery::Fail {
                fields,
                note,
                reason: "new failure".into(),
                defects: vec![],
                bug_ids: vec![],
            },
            Blocked(_) => Delivery::Blocked {
                category: BlockCategory::Upstream,
                reason: "new blocker".into(),
            },
        };
        let saved = record(&store, &task);
        assert_eq!(saved.draft, Some(expected), "from {body}");
        assert_eq!((saved.revision, saved.edit_generation), (next, 2));
        assert!(saved.manual_only && saved.submission.is_none());
    }
}

#[test]
fn changing_just_the_blocker_checks_identity_at_save_and_verifies_the_new_issue_before_send() {
    let (_tmp, paths, mut task) = setup();
    let [owner, other] = existing();
    task.owner.issue_id = Some(owner.simple().to_string().to_ascii_uppercase());
    let store = DeliveryStore::open(&paths).unwrap();
    let body = br#"{"conclusion":"blocked","category":"other","reason":"waiting"}"#;
    let (live, revision) = publish(&store, &task, None, body);
    let claim = || Some(live.clone());
    let view = take(&store, &live, unedited(revision));
    let save = |category| store.save_edit(&view.ticket, switch(Blocked(category), None), claim);
    invalid(save(BlockCategory::Other));
    invalid(save(BlockCategory::Issue(owner)));
    invalid(save(BlockCategory::Issue(Uuid::nil())));
    let next = save(BlockCategory::Issue(other)).unwrap();
    let saved = record(&store, &task);
    assert_eq!(
        saved.draft,
        Some(Delivery::Blocked {
            category: BlockCategory::Issue(other),
            reason: "waiting".into(),
        })
    );
    let verified = Cell::new(false);
    let op = store
        .submit(
            command(&task, saved.version(), Explicit),
            claim,
            |request| {
                verified.set(true);
                Ok(verify(request, &task, next, &[BlockingIssue(other)]))
            },
            never_upload,
            never_create,
            |request| {
                assert!(verified.get());
                assert_eq!(Some(request.delivery), saved.draft.as_ref());
                SubmissionReply::Accepted
            },
        )
        .unwrap();
    assert_eq!(op.state, Accepted);
}
