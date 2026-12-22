use super::*;
use serde_json::json;

fn publish_material(
    store: &DeliveryStore,
    task: &DeliveryTask,
    mut body: serde_json::Value,
) -> (SubmissionAuthority, u64) {
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let set = offer(store, task);
    body["fields"] = json!({"report":{"material_id":set.files.attachments[0].field}});
    let turn = store
        .begin(
            task,
            Some(REPORT_SCHEMA),
            f.source.clone(),
            DeliveryVersion::unedited(0),
        )
        .unwrap()
        .with_materials(set)
        .unwrap();
    write_result(&turn, body.to_string().as_bytes());
    let revision = store.promote(turn, &f.finish()).unwrap();
    (authority(task, &f, Some(REPORT_SCHEMA)), revision)
}

const CONTENTS: &[u8] = b"producer bytes";

fn report() -> ReviewAttachment {
    ReviewAttachment {
        field: "report".into(),
        name: "report.html".into(),
        bytes: CONTENTS.len() as u64,
    }
}

#[test]
fn draft_preview_pass_uses_only_frozen_metadata_and_preserves_automatic_submission() {
    let (tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_material(&store, &task, json!({"conclusion":"pass"}));
    let before = record(&store, &task);
    let id: String = store
        .connection()
        .unwrap()
        .query_row("SELECT snapshot_id FROM deliveries", [], |row| row.get(0))
        .unwrap();
    let dir = store.root.join(files::managed_name(&id, false).unwrap());
    let offline = tmp.path().join("offline");
    fs::rename(&dir, &offline).unwrap();
    let view = store
        .review_draft(&task, revision, || Some(live.clone()))
        .unwrap();
    fs::rename(offline, dir).unwrap();

    assert_eq!(view.attachments, [report()]);
    assert_eq!(view.record.draft, before.draft);
    assert_eq!(view.record.version(), before.version());
    assert!(!view.record.manual_only && !view.record.is_editing());
    assert!(!has_operation(&store));
    uploads::assert_report_uploaded(&store, &live, revision, CONTENTS);
}

#[test]
fn draft_preview_fail_without_proposals_remains_readable_during_edit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_material(
        &store,
        &task,
        json!({"conclusion":"fail","reason":"mismatch"}),
    );
    let claim = || Some(live.clone());
    let view = store.review_draft(&task, revision, claim).unwrap();
    assert_eq!(view.attachments, [report()]);
    assert!(
        matches!(&view.record.draft, Some(Delivery::Fail { defects, reason, .. }) if defects.is_empty() && reason == "mismatch")
    );
    let cmd = EditCommand {
        task: &task,
        expected_revision: revision,
        expected_edit_generation: 0,
    };
    let edit = store.take_over_edit(cmd, claim).unwrap();
    let during = store.review_draft(&task, revision, claim).unwrap();
    assert_eq!(during.attachments, view.attachments);
    assert_eq!(during.record.draft, view.record.draft);
    assert_eq!(during.record.version(), edit.record.version());
    assert!(during.record.is_editing() && during.record.manual_only);
    store.discard_edit(&edit.ticket, claim).unwrap();
}

#[test]
fn draft_preview_rejects_stale_revision_and_wrong_or_revoked_authority() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish(&store, &task, None, PASS);
    assert!(matches!(
        store.review_draft(&task, revision - 1, || Some(live.clone())),
        Err(StoreError::Conflict)
    ));
    let mut other = live.clone();
    other.task.flow_round += 1;
    assert!(matches!(
        store.review_draft(&other.task, revision, || Some(other.clone())),
        Err(StoreError::InvalidClaim)
    ));
    let mut once = Some(live);
    assert!(matches!(
        store.review_draft(&task, revision, || once.take()),
        Err(StoreError::InvalidClaim)
    ));
}

#[test]
fn draft_preview_rejects_a_manifest_with_inconsistent_size() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let (live, revision) = publish_material(&store, &task, json!({"conclusion":"pass"}));
    inject_fault(&store, "UPDATE deliveries SET attachment_bytes=0");
    assert!(matches!(
        store.review_draft(&task, revision, || Some(live.clone())),
        Err(StoreError::Corrupt)
    ));
}
