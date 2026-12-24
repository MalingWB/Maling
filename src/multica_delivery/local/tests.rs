use std::fs;
use std::io::Read;
use std::sync::Arc;

use super::*;
use crate::config::{DesktopLanguage, RemoteTranscriptOrigin};
use crate::multica_delivery::{BlockCategory, FieldValue};
use source::DirectFixture;

mod cleanup;
mod missing;
mod submission;

pub(super) const PASS: &[u8] = br#"{"conclusion":"pass"}"#;
pub(super) const REPORT_SCHEMA: &[u8] = br#"[{"key":"report","type":"file","required":true}]"#;

pub(super) fn setup() -> (tempfile::TempDir, GoldBandPaths, DeliveryTask) {
    let temp = tempfile::tempdir().unwrap();
    let mut paths = GoldBandPaths::new(temp.path().to_str().unwrap());
    paths.user_gold_band_root = temp.path().join("home").try_into().unwrap();
    paths.runtime_root = paths
        .user_gold_band_root
        .join("projects")
        .join(&paths.project_id);
    let task = DeliveryTask {
        owner: RemoteRetryOwner {
            origin: RemoteTranscriptOrigin {
                server: "https://cloud.test".into(),
                account: "me@test".into(),
            },
            workspace_id: "workspace-1".into(),
            runtime_id: "runtime-1".into(),
            agent_id: "agent-1".into(),
            issue_id: Some("issue-1".into()),
            project_id: paths.project_id.clone(),
            task_uuid: "59c66833-4ebf-46b0-8baf-2566a0649b15".into(),
            run_uuid: "f23cedf2-45a1-4d48-bc8f-4fd48aef461c".into(),
        },
        remote_task_id: "remote-1".into(),
        flow_run_id: "flow-1".into(),
        flow_node_id: "dev".into(),
        flow_round: 1,
    };
    (temp, paths, task)
}

pub(super) fn write_result(turn: &DeliveryTurn, result: &[u8]) {
    fs::write(turn.path().join("result.json"), result).unwrap();
}

pub(super) fn record(store: &DeliveryStore, task: &DeliveryTask) -> DeliveryRecord {
    store
        .load(&task.owner, &task.remote_task_id)
        .unwrap()
        .unwrap()
}

pub(super) fn authority(
    task: &DeliveryTask,
    f: &DirectFixture,
    schema: Option<&[u8]>,
) -> SubmissionAuthority {
    SubmissionAuthority {
        task: task.clone(),
        source: f.source.clone(),
        output_schema: schema.map(<[u8]>::to_vec),
        start_confirmed: true,
    }
}

pub(super) fn scope(task: &DeliveryTask) -> PendingScope {
    PendingScope {
        origin: task.owner.origin.clone(),
        workspace_id: task.owner.workspace_id.clone(),
        runtime_id: task.owner.runtime_id.clone(),
    }
}

fn material_turn(store: &DeliveryStore, task: &DeliveryTask, names: &[&str]) -> MaterialTurn {
    let turn = store.begin_materials(task).unwrap();
    let path = turn.output.path();
    fs::write(
        path.join("materials.json"),
        serde_json::json!({"files": names}).to_string(),
    )
    .unwrap();
    for name in names {
        fs::write(path.join("files").join(name), b"ignored").unwrap();
    }
    turn
}

fn offer(store: &DeliveryStore, task: &DeliveryTask) -> Arc<FrozenMaterials> {
    let turn = material_turn(store, task, &["report.html", "unused.txt"]);
    let path = turn.output.path().to_owned();
    fs::write(path.join("files/report.html"), b"producer bytes").unwrap();
    let set = store.freeze_materials(turn).unwrap();
    assert!(!path.exists());
    Arc::new(set)
}

#[test]
fn materials_use_per_call_directories_and_never_reserve_or_revoke_a_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let turn = store.begin_materials(&task).unwrap();
    let retry = store.begin_materials(&task).unwrap();
    assert_ne!(turn.output.path(), retry.output.path());
    let en = turn.system_section(DesktopLanguage::En).unwrap();
    let zh = turn.system_section(DesktopLanguage::ZhCn).unwrap();
    assert_eq!(
        en.content,
        turn.system_section(DesktopLanguage::JaJp).unwrap().content
    );
    assert_ne!(en.content, zh.content);
    for section in [en, zh] {
        assert_eq!(section.title, "Gold Band remote task materials");
        for marker in [
            turn.output.path().to_str().unwrap(),
            "materials.json",
            "files/",
            r#"{"files":["report.html"]}"#,
            "64 KiB",
            " 10 ",
            "100 MiB",
        ] {
            assert!(section.content.contains(marker), "missing {marker}");
        }
        for excluded in ["result.json", "material_id", &task.remote_task_id] {
            assert!(!section.content.contains(excluded));
        }
    }
    assert!(store.freeze_materials(turn).is_err());
    drop(retry);
    let set = offer(&store, &task);
    assert!(
        store
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .is_none()
    );
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let author = store.begin(&task, None, f.source.clone(), 0).unwrap();
    assert!(
        !author
            .system_section(DesktopLanguage::En)
            .unwrap()
            .content
            .contains("material_id")
    );
    write_result(&author, PASS);
    let revision = store.promote(author, &f.finish()).unwrap();
    let next = offer(&store, &task);
    assert_ne!(
        set.files.attachments[0].field,
        next.files.attachments[0].field
    );
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision);
    assert!(saved.draft.is_some());
    drop((set, next));
    assert!(
        fs::read_dir(&store.root).unwrap().all(|entry| !entry
            .unwrap()
            .file_type()
            .unwrap()
            .is_dir())
    );
}

#[test]
fn materials_expose_only_public_summaries_and_commit_selected_bytes_as_normal_attachments() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let set = offer(&store, &task);
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let schema =
        br#"[{"key":"report","type":"file","required":true},{"key":"other","type":"file"}]"#;
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), 0)
        .unwrap()
        .with_materials(set.clone())
        .unwrap();
    let id = &set.files.attachments[0].field;
    assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 4);
    let summaries = serde_json::json!([
        {"id":id, "name":"report.html", "type":"text/html"},
        {"id":set.files.attachments[1].field, "name":"unused.txt", "type":"text/plain"}
    ]);
    for lang in [DesktopLanguage::ZhCn, DesktopLanguage::En] {
        let section = turn.system_section(lang).unwrap();
        assert!(
            section
                .content
                .lines()
                .any(|line| line == summaries.to_string())
        );
        assert!(section.content.contains("material_id"));
        for excluded in [
            set.files.id().unwrap(),
            "producer bytes",
            "materials.json",
            &task.remote_task_id,
        ] {
            assert!(!section.content.contains(excluded));
        }
    }
    let result = serde_json::json!({"conclusion":"pass", "fields":{
        "report":{"material_id":id}, "other":{"file":"report.html"}
    }});
    write_result(&turn, result.to_string().as_bytes());
    fs::write(turn.path().join("files/report.html"), b"author").unwrap();
    drop(set);
    let revision = store.promote(turn, &f.finish()).unwrap();
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let open = |field| store.open_attachment(&task.owner, &task.remote_task_id, revision, field);
    for (field, expected) in [("report", "producer bytes"), ("other", "author")] {
        let mut bytes = String::new();
        open(field).unwrap().read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
    assert!(open("unused.txt").is_err());
    let used: u64 = store
        .connection()
        .unwrap()
        .query_row("SELECT used FROM quota", [], |row| row.get(0))
        .unwrap();
    assert_eq!(used, (b"producer bytes".len() + b"author".len()) as u64);
}

#[test]
fn same_named_materials_resolve_to_each_offered_snapshot_and_not_the_author_file() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let branch = |contents: &str| {
        let producer = material_turn(&store, &task, &["report.html"]);
        fs::write(producer.output.path().join("files/report.html"), contents).unwrap();
        Arc::new(store.freeze_materials(producer).unwrap())
    };
    let left = branch("left");
    let right = branch("right");
    let left_id = &left.files.attachments[0].field;
    let right_id = &right.files.attachments[0].field;
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let schema = br#"[{"key":"first","type":"file"},{"key":"second","type":"file"},{"key":"own","type":"file"}]"#;
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), 0)
        .unwrap()
        .with_materials(left.clone())
        .unwrap()
        .with_materials(right.clone())
        .unwrap();
    let summaries = serde_json::json!([
        {"id":left_id, "name":"report.html", "type":"text/html"},
        {"id":right_id, "name":"report.html", "type":"text/html"}
    ])
    .to_string();
    let section = turn.system_section(DesktopLanguage::En).unwrap();
    assert!(section.content.lines().any(|line| line == summaries));
    for set in [&left, &right] {
        assert!(!section.content.contains(set.files.id().unwrap()));
    }
    fs::write(turn.path().join("files/report.html"), b"author").unwrap();
    let result = serde_json::json!({"conclusion":"pass", "fields":{
        "first":{"material_id":right_id}, "second":{"material_id":left_id}, "own":{"file":"report.html"}
    }});
    write_result(&turn, result.to_string().as_bytes());
    drop((left, right));
    let revision = store.promote(turn, &f.finish()).unwrap();
    for (field, expected) in [("first", "right"), ("second", "left"), ("own", "author")] {
        let file = store
            .open_attachment(&task.owner, &task.remote_task_id, revision, field)
            .unwrap();
        assert_eq!(std::io::read_to_string(file).unwrap(), expected);
    }
}

#[test]
fn combined_material_bytes_are_checked_against_live_snapshots_before_copy() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let retained = offer(&store, &task);
    let turn = material_turn(&store, &task, &["big"]);
    fs::File::create(turn.output.path().join("files/big"))
        .unwrap()
        .set_len(files::MAX_ATTACHMENT_BYTES)
        .unwrap();
    assert!(matches!(
        store.freeze_materials(turn),
        Err(StoreError::File(FileError::MaterialCapacity))
    ));
    drop(retained);
    store
        .freeze_materials(material_turn(&store, &task, &["small"]))
        .unwrap();
}

#[test]
fn materials_bind_the_full_claim_root_and_exact_offered_set() {
    let (_tmp, paths, task) = setup();
    let (_other, other_paths, _) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&other_paths).unwrap();
    assert!(matches!(
        peer.freeze_materials(store.begin_materials(&task).unwrap()),
        Err(StoreError::InvalidSource)
    ));
    let mut different = task.clone();
    different.flow_round += 1;
    let set = offer(&store, &task);
    let mut collision = offer(&store, &task);
    Arc::get_mut(&mut collision).unwrap().files.attachments[1].field =
        set.files.attachments[0].field.clone();
    let mut revision = 0;
    for (retry, foreign) in [
        offer(&store, &different),
        offer(&peer, &task),
        set.clone(),
        collision,
    ]
    .into_iter()
    .enumerate()
    {
        let f = DirectFixture::new(&task.owner, &format!("prompt-{retry}"), 0);
        let author = store
            .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), revision)
            .unwrap();
        revision = author.revision();
        assert!(matches!(
            author
                .with_materials(set.clone())
                .unwrap()
                .with_materials(foreign),
            Err(StoreError::InvalidSource)
        ));
    }
    let stale = offer(&store, &task);
    let f = DirectFixture::new(&task.owner, "prompt-current", 0);
    let author = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), revision)
        .unwrap()
        .with_materials(set)
        .unwrap()
        .with_materials(offer(&store, &task))
        .unwrap();
    let result = serde_json::json!({"conclusion":"pass", "fields":{"report":{"material_id":stale.files.attachments[0].field}}});
    write_result(&author, result.to_string().as_bytes());
    assert!(matches!(
        store.promote(author, &f.finish()),
        Err(StoreError::File(FileError::UnregisteredMaterial { .. }))
    ));
    let saved = record(&store, &task);
    assert!(saved.draft.is_none());
    assert!(!saved.has_missing_result());
}

#[test]
fn development_pass_keeps_the_claim_bytes_and_actual_source() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let schema = br#"[ {"key":"pr", "type":"link", "required":true} ]"#;
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), 0)
        .unwrap();
    let section = turn.system_section(DesktopLanguage::ZhCn).unwrap();
    assert!(section.content.contains("result.json"));
    assert!(section.content.contains(turn.path().to_str().unwrap()));
    assert!(record(&store, &task).draft.is_none());
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"pr":"https://git.test/42"}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let saved = record(&store, &task);
    assert_eq!(saved.revision, revision);
    assert_eq!(saved.task, task);
    assert_eq!(saved.source, f.source);
    assert_eq!(saved.output_schema.as_deref(), Some(schema.as_slice()));
    assert!(
        matches!(saved.draft, Some(Delivery::Pass { fields, .. }) if fields["pr"] == FieldValue::Text("https://git.test/42".into()))
    );
}

#[test]
fn blocked_does_not_require_completion_fields() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"blocked","category":"upstream","reason":"awaiting review"}"#,
    );
    store.promote(turn, &f.finish()).unwrap();
    assert!(matches!(
        record(&store, &task).draft,
        Some(Delivery::Blocked {
            category: BlockCategory::Upstream,
            ..
        })
    ));
}

#[test]
fn retry_fences_late_writes_across_store_instances_and_binds_the_actual_finish() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let old = store.begin(&task, None, first.source.clone(), 0).unwrap();
    write_result(&old, PASS);
    assert!(matches!(
        peer.begin(&task, None, first.source.clone(), 0),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        peer.begin(&task, None, first.source.clone(), old.revision()),
        Err(StoreError::Conflict)
    ));
    let new = peer
        .begin(&task, None, retry.source.clone(), old.revision())
        .unwrap();
    assert_ne!(old.path(), new.path());
    write_result(&new, br#"{"conclusion":"pass","note":"current"}"#);
    let revision = peer.promote(new, &retry.finish()).unwrap();
    assert!(matches!(
        store.promote(old, &first.finish()),
        Err(StoreError::Conflict)
    ));
    assert!(
        matches!(record(&store, &task).draft, Some(Delivery::Pass { note: Some(note), .. }) if note == "current")
    );
    let later = DirectFixture::new(&task.owner, "prompt-2", 0);
    let turn = store
        .begin(&task, None, later.source.clone(), revision)
        .unwrap();
    write_result(&turn, PASS);
    assert!(matches!(
        store.promote(turn, &first.finish()),
        Err(StoreError::InvalidSource)
    ));
    assert!(record(&peer, &task).draft.is_none());
}

#[test]
fn stale_retry_cannot_revoke_a_newer_draft_even_with_the_latest_revision() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let old = store.begin(&task, None, first.source.clone(), 0).unwrap();
    let new = store
        .begin(&task, None, retry.source.clone(), old.revision())
        .unwrap();
    write_result(&new, PASS);
    let revision = store.promote(new, &retry.finish()).unwrap();
    let peer = DeliveryStore::open(&paths).unwrap();
    let saved = record(&peer, &task);
    assert_eq!(saved.revision, revision);
    assert!(saved.draft.is_some());
    let replay = peer.begin(&task, None, first.source.clone(), saved.revision);
    let current = record(&store, &task);
    assert!(
        matches!(replay, Err(StoreError::Conflict)),
        "retry replay returned {:?}; current record: {current:?}",
        replay.err()
    );
    assert_eq!(current.revision, saved.revision);
    assert_eq!(current.source, saved.source);
    assert_eq!(current.draft, saved.draft);
}

#[test]
fn stale_turn_conflicts_before_reading_its_missing_result() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let old = store.begin(&task, None, first.source.clone(), 0).unwrap();
    let new = store
        .begin(&task, None, retry.source.clone(), old.revision())
        .unwrap();
    let result = store.promote(old, &first.finish());
    assert!(matches!(result, Err(StoreError::Conflict)), "{result:?}");
    let current = record(&store, &task);
    assert_eq!(current.revision, new.revision());
    assert_eq!(current.source, retry.source);
    assert!(current.draft.is_none());
    assert!(!current.has_missing_result());
}

#[test]
fn direct_can_freeze_before_run_completion_but_only_publish_after_success() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut expected = 0;
    for retry in 0..=1 {
        let f = DirectFixture::new(&task.owner, "prompt-1", retry);
        let mut running = f.run.clone();
        running.status = crate::domain::RunStatus::Running;
        running.outcome = None;
        running.execution.phase = crate::runtime::RuntimeExecutionPhase::RunningNode;
        let mut early = f.finish();
        early.current.run = &running;
        let turn = store
            .begin(&task, None, f.source.clone(), expected)
            .unwrap();
        expected = turn.revision();
        write_result(&turn, PASS);
        let frozen = store
            .freeze(
                turn,
                &early.current,
                early.lifecycle,
                early.pending_interaction,
            )
            .unwrap();
        assert!(frozen.files.as_ref().unwrap().id().is_none());
        assert!(record(&store, &task).draft.is_none());
        if retry == 0 {
            assert!(matches!(
                store.publish(frozen, &early, None),
                Err(StoreError::InvalidSource)
            ));
            assert!(record(&store, &task).draft.is_none());
        } else {
            store.publish(frozen, &f.finish(), None).unwrap();
            assert!(matches!(
                record(&store, &task).draft,
                Some(Delivery::Pass { .. })
            ));
        }
    }
}

#[test]
fn replacement_after_freeze_rejects_publication_and_discards_only_the_old_snapshot() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let old = store
        .begin(&task, Some(REPORT_SCHEMA), first.source.clone(), 0)
        .unwrap();
    let revision = old.revision();
    let original = old.path().to_owned();
    let report = br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#;
    write_result(&old, report);
    fs::write(original.join("files/report.html"), b"old").unwrap();
    let finish = first.finish();
    let frozen = store
        .freeze(
            old,
            &finish.current,
            finish.lifecycle,
            finish.pending_interaction,
        )
        .unwrap();
    assert!(!original.exists());
    assert!(record(&store, &task).draft.is_none());
    let old_snapshot = fs::read_dir(&store.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();

    let peer = DeliveryStore::open(&paths).unwrap();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let new = peer
        .begin(&task, Some(REPORT_SCHEMA), retry.source.clone(), revision)
        .unwrap();
    write_result(&new, report);
    fs::write(new.path().join("files/report.html"), b"new").unwrap();
    let latest = peer.promote(new, &retry.finish()).unwrap();
    assert!(matches!(
        store.publish(frozen, &finish, None),
        Err(StoreError::Conflict)
    ));
    assert!(!old_snapshot.exists());
    let saved = record(&store, &task);
    assert_eq!(saved.revision, latest);
    assert_eq!(saved.source, retry.source);
    assert!(saved.draft.is_some());
    let mut bytes = Vec::new();
    store
        .open_attachment(&task.owner, &task.remote_task_id, latest, "report")
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"new");
}

#[test]
fn replacing_a_draft_releases_its_quota_until_republished() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    fs::write(turn.path().join("files/report.html"), b"1234567").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    let revision = store.promote(turn, &f.finish()).unwrap();
    let used = |store: &DeliveryStore| -> u64 {
        store
            .connection()
            .unwrap()
            .query_row("SELECT used FROM quota", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(used(&store), 7);
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let next = store
        .begin(&task, Some(REPORT_SCHEMA), retry.source.clone(), revision)
        .unwrap();
    assert_eq!(used(&store), 0);
    assert!(record(&store, &task).attachments.is_empty());
    store.promote(next, &retry.finish()).unwrap();
    let saved = record(&store, &task);
    assert!(saved.has_missing_result());
    assert_eq!(used(&store), 0);
    assert!(matches!(
        store.open_attachment(&task.owner, &task.remote_task_id, revision, "report"),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn test_failure_recovers_defects_and_opens_only_the_frozen_report_at_its_version() {
    let (_tmp, paths, mut task) = setup();
    task.flow_node_id = "test".into();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    let original = turn.path().join("files/report.html");
    fs::write(&original, b"frozen").unwrap();
    write_result(&turn, br#"{"conclusion":"fail","reason":"mismatch","fields":{"report":{"file":"report.html"}},"defects":[{"title":"wrong total","severity":"major","found_stage":"test"}]}"#);
    let revision = store.promote(turn, &f.finish()).unwrap();
    drop(store);
    // Even a replacement at the exact same path is not a recovery source.
    fs::create_dir_all(original.parent().unwrap()).unwrap();
    fs::write(original, b"changed").unwrap();
    let reopened = DeliveryStore::open(&paths).unwrap();
    assert!(
        matches!(record(&reopened, &task).draft, Some(Delivery::Fail { defects, .. }) if defects.len() == 1 && defects[0].title == "wrong total")
    );
    let open = |owner: &RemoteRetryOwner, rev, field: &str| {
        reopened.open_attachment(owner, &task.remote_task_id, rev, field)
    };
    let mut bytes = Vec::new();
    open(&task.owner, revision, "report")
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"frozen");
    assert!(open(&task.owner, revision, "report.html").is_err());
    assert!(open(&task.owner, revision - 1, "report").is_err());
    let mut wrong = task.owner.clone();
    wrong.issue_id = Some("other".into());
    assert!(open(&wrong, revision, "report").is_err());
    assert!(
        reopened
            .load(&wrong, &task.remote_task_id)
            .unwrap()
            .is_none()
    );

    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let next = reopened
        .begin(&task, Some(REPORT_SCHEMA), retry.source.clone(), revision)
        .unwrap();
    assert!(open(&task.owner, revision, "report").is_err());
    let missing = reopened.promote(next, &retry.finish()).unwrap();
    assert_eq!(missing, revision + 2);
    let saved = record(&reopened, &task);
    assert_eq!(saved.revision, missing);
    assert!(saved.has_missing_result());
    assert!(saved.draft.is_none());
    assert!(open(&task.owner, revision, "report").is_err());
    assert!(open(&task.owner, missing, "report").is_err());
}

#[test]
fn exhausted_snapshot_budget_rolls_back_the_promotion_and_cleans_the_files() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    // Simulate a full store without writing 1,000 MiB of unrelated attachments.
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE quota SET used=?1",
            rusqlite::params![MAX_COMMITTED_BYTES],
        )
        .unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    let revision = turn.revision();
    fs::write(turn.path().join("files/report.html"), b"report").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    assert!(matches!(
        store.promote(turn, &f.finish()),
        Err(StoreError::Capacity)
    ));
    let current = record(&store, &task);
    assert_eq!(current.revision, revision);
    assert!(current.draft.is_none());
    assert!(
        fs::read_dir(&store.root).unwrap().all(|entry| !entry
            .unwrap()
            .file_type()
            .unwrap()
            .is_dir())
    );
}

#[test]
fn same_remote_id_is_isolated_by_every_scope_component_and_the_claim_cannot_drift() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    write_result(&turn, PASS);
    let revision = store.promote(turn, &f.finish()).unwrap();
    for i in 0..5 {
        let mut other = task.clone();
        match i {
            0 => other.owner.origin.server = "https://other.test".into(),
            1 => other.owner.origin.account.push('2'),
            2 => other.owner.workspace_id.push('2'),
            3 => other.owner.runtime_id.push('2'),
            _ => other.remote_task_id.push('2'),
        }
        assert!(
            store
                .load(&other.owner, &other.remote_task_id)
                .unwrap()
                .is_none()
        );
        store.begin(&other, None, f.source.clone(), 0).unwrap();
        assert!(record(&store, &other).draft.is_none());
    }
    let retry = DirectFixture::new(&task.owner, "prompt-2", 0);
    let mut changed = task.clone();
    changed.flow_round += 1;
    assert!(matches!(
        store.begin(&changed, None, retry.source.clone(), revision),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.begin(&task, Some(b"[]"), retry.source.clone(), revision),
        Err(StoreError::Conflict)
    ));
    assert!(record(&store, &task).draft.is_some());
}

#[test]
fn incomplete_claim_or_url_with_credentials_never_reserves_a_turn() {
    let (_tmp, paths, mut task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    for invalid in ["https://user@cloud.test", "https://cloud.test/?token=x"] {
        task.owner.origin.server = invalid.into();
        assert!(matches!(
            store.begin(&task, None, f.source.clone(), 0),
            Err(StoreError::InvalidClaim)
        ));
        assert!(
            store
                .load(&task.owner, &task.remote_task_id)
                .unwrap()
                .is_none()
        );
    }
    task.owner.origin.server = "https://cloud.test".into();
    task.owner.issue_id = None;
    assert!(matches!(
        store.begin(&task, None, f.source.clone(), 0),
        Err(StoreError::InvalidClaim)
    ));
}

#[test]
fn schema_is_strict_before_reservation_and_enforced_at_freeze() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let oversized = format!("[]{}", " ".repeat(MAX_SCHEMA_BYTES));
    for invalid in [
        b"null".as_slice(),
        br#"[{"key":"a","key":"b","type":"text"}]"#,
        oversized.as_bytes(),
    ] {
        assert!(matches!(
            store.begin(&task, Some(invalid), f.source.clone(), 0),
            Err(StoreError::InvalidSchema)
        ));
    }
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    write_result(&turn, PASS);
    assert!(matches!(
        store.promote(turn, &f.finish()),
        Err(StoreError::File(FileError::Schema(_)))
    ));
    let saved = record(&store, &task);
    assert_eq!(saved.revision, 1);
    assert!(saved.draft.is_none());
    assert!(!saved.has_missing_result());
}

#[test]
fn reserve_queued_rejects_in_flight_and_existing_rows_for_one_scope() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let scope = scope(&task);
    let first = store.reserve_queued(&scope, "remote-q").unwrap();
    assert!(matches!(
        store.reserve_queued(&scope, "remote-q"),
        Err(StoreError::Conflict)
    ));
    drop(first);
    let second = store.reserve_queued(&scope, "remote-q").unwrap();
    drop(second);
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, f.source.clone(), 0).unwrap();
    write_result(&turn, PASS);
    store.promote(turn, &f.finish()).unwrap();
    assert!(matches!(
        store.reserve_queued(&scope, &task.remote_task_id),
        Err(StoreError::Conflict)
    ));
    let mut bad = task.owner.clone();
    bad.origin.server = "ftp://cloud.test".into();
    assert!(matches!(
        store.reserve_queued(
            &PendingScope {
                origin: bad.origin,
                workspace_id: bad.workspace_id,
                runtime_id: bad.runtime_id,
            },
            "remote-new",
        ),
        Err(StoreError::InvalidClaim)
    ));
}

#[cfg(unix)]
#[test]
fn private_root_must_not_redirect_out_of_user_storage() {
    let (temp, paths, _) = setup();
    fs::create_dir_all(paths.user_gold_band_dir()).unwrap();
    std::os::unix::fs::symlink(
        temp.path(),
        paths.user_gold_band_dir().join("multica-delivery"),
    )
    .unwrap();
    assert!(matches!(
        DeliveryStore::open(&paths),
        Err(StoreError::UntrustedRoot)
    ));
}
