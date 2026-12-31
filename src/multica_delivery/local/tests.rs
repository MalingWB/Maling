use std::fs;
use std::io::Read;
use std::sync::Arc;

use super::*;
use crate::config::{DesktopLanguage, RemoteTranscriptOrigin};
use crate::multica_delivery::{BlockCategory, FieldValue, SchemaError};
use source::DirectFixture;

mod cleanup;
mod inputs;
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

/// A node that requires a written result: the only kind without field definitions
/// that accepts a `note`.
pub(super) fn written(rules: NodeRules) -> NodeRules {
    NodeRules {
        require_output: true,
        ..rules
    }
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

#[test]
fn workflow_workspace_is_private_to_the_binding_and_opens_no_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let shared = store.workflow_files(&task).unwrap();
    let directory = shared.output.files_path();
    assert!(directory.is_dir());
    assert!(directory.starts_with(&store.root));
    fs::write(directory.join("private.txt"), "one").unwrap();
    let rebound = store.workflow_files(&task).unwrap();
    assert_ne!(directory, rebound.output.files_path());
    assert!(!rebound.output.files_path().join("private.txt").exists());
    let en = shared.system_section(DesktopLanguage::En, None).unwrap();
    let zh = shared.system_section(DesktopLanguage::ZhCn, None).unwrap();
    assert_eq!(
        en.content,
        shared
            .system_section(DesktopLanguage::JaJp, None)
            .unwrap()
            .content
    );
    assert_ne!(en.content, zh.content);
    for section in [en, zh] {
        assert_eq!(section.title, "Gold Band remote task shared files");
        for marker in [
            directory.to_str().unwrap(),
            "result.json",
            " 10 ",
            "100 MiB",
        ] {
            assert!(section.content.contains(marker), "missing {marker}");
        }
        for excluded in [
            "private.txt",
            "material_id",
            "materials.json",
            &task.remote_task_id,
        ] {
            assert!(!section.content.contains(excluded));
        }
    }
    assert!(
        store
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .is_none()
    );
    drop(shared);
    assert!(!directory.exists());
    assert!(rebound.output.files_path().is_dir());
}

#[test]
fn direct_turn_cannot_use_workflow_files_even_for_the_same_claim() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let shared = store.workflow_files(&task).unwrap();
    let directory = shared.output.files_path();
    fs::write(directory.join("report.html"), b"workflow").unwrap();
    let f = DirectFixture::new(&task.owner, "direct", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap();
    assert!(
        !turn
            .system_section(DesktopLanguage::En, None)
            .unwrap()
            .content
            .contains(directory.to_str().unwrap())
    );
    assert!(matches!(
        turn.with_shared_files(Arc::clone(&shared)),
        Err(StoreError::InvalidSource)
    ));
    let retry = DirectFixture::new(&task.owner, "direct", 1);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), retry.source.clone(), 1)
        .unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
    );
    assert!(matches!(
        store.promote(turn, &retry.finish()),
        Err(StoreError::File(FileError::Io(
            std::io::ErrorKind::NotFound
        )))
    ));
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
    let section = turn.system_section(DesktopLanguage::ZhCn, None).unwrap();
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
        .unwrap()
        .with_rules(written(NodeRules::default()));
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
    let retained = record(&peer, &task);
    assert_eq!(retained.source, retry.source);
    assert!(
        matches!(retained.draft, Some(Delivery::Pass { note: Some(note), .. }) if note == "current")
    );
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
    let initial = DirectFixture::new(&task.owner, "initial", 0);
    let turn = report_turn(&store, &task, &initial, 0, b"original");
    let published = store.promote(turn, &initial.finish()).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let old = report_turn(&store, &task, &first, published, b"old");
    let revision = old.revision();
    let original = old.path().to_owned();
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
    assert_eq!(read_report(&store, &task, revision), "original");
    let frozen_id = frozen.files.as_ref().unwrap().id().unwrap();
    let old_snapshot = store
        .root
        .join(files::managed_name(frozen_id, files::Managed::Snapshot).unwrap());

    let peer = DeliveryStore::open(&paths).unwrap();
    let retry = DirectFixture::new(&task.owner, "prompt-1", 1);
    let new = report_turn(&peer, &task, &retry, revision, b"new");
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

const REPORT_RESULT: &[u8] = br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#;

fn report_turn(
    store: &DeliveryStore,
    task: &DeliveryTask,
    f: &DirectFixture,
    expected: u64,
    body: &[u8],
) -> DeliveryTurn {
    let turn = store
        .begin(task, Some(REPORT_SCHEMA), f.source.clone(), expected)
        .unwrap();
    fs::write(turn.path().join("files/report.html"), body).unwrap();
    write_result(&turn, REPORT_RESULT);
    turn
}

fn used_quota(store: &DeliveryStore) -> u64 {
    store
        .connection()
        .unwrap()
        .query_row("SELECT used FROM quota", [], |row| row.get(0))
        .unwrap()
}

fn read_report(store: &DeliveryStore, task: &DeliveryTask, revision: u64) -> String {
    let file = store
        .open_attachment(&task.owner, &task.remote_task_id, revision, "report")
        .unwrap();
    std::io::read_to_string(file).unwrap()
}

#[test]
fn missing_or_invalid_replacement_preserves_the_draft_files_and_quota() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let first = report_turn(&store, &task, &f, 0, b"1234567");
    store.promote(first, &f.finish()).unwrap();
    let mut retained = record(&store, &task);
    for (retry, result) in [None, Some(b"{".as_slice()), Some(REPORT_RESULT)]
        .into_iter()
        .enumerate()
    {
        let next = DirectFixture::new(&task.owner, "prompt-1", retry as u32 + 1);
        let turn = store
            .begin(
                &task,
                Some(REPORT_SCHEMA),
                next.source.clone(),
                retained.revision,
            )
            .unwrap();
        retained.revision += 1;
        assert_eq!(record(&store, &task), retained);
        assert_eq!(used_quota(&store), 7);
        assert_eq!(read_report(&store, &task, retained.revision), "1234567");
        if let Some(result) = result {
            write_result(&turn, result);
            assert!(matches!(
                store.promote(turn, &next.finish()),
                Err(StoreError::File(_))
            ));
        } else {
            assert_eq!(
                store.promote(turn, &next.finish()).unwrap(),
                retained.revision
            );
        }
        let peer = DeliveryStore::open(&paths).unwrap();
        assert_eq!(record(&peer, &task), retained);
        assert_eq!(read_report(&peer, &task, retained.revision), "1234567");
        assert_eq!(used_quota(&peer), 7);
    }
}

#[test]
fn changes_survive_bad_results_and_questions_until_valid_replacement() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = report_turn(&store, &task, &first, 0, b"original");
    let mut revision = store.promote(turn, &first.finish()).unwrap();
    for (index, result) in [Some(b"{".as_slice()), None, None].into_iter().enumerate() {
        let next = DirectFixture::new(&task.owner, &format!("follow-{index}"), 0);
        let turn = store
            .begin(&task, Some(REPORT_SCHEMA), next.source.clone(), revision)
            .unwrap();
        revision = turn.revision();
        if index != 2 {
            fs::write(turn.path().join("changes-pending"), b"").unwrap();
        }
        if let Some(result) = result {
            write_result(&turn, result);
            assert!(matches!(
                store.promote(turn, &next.finish()),
                Err(StoreError::File(_))
            ));
        } else {
            assert_eq!(store.promote(turn, &next.finish()).unwrap(), revision);
        }
        let peer = DeliveryStore::open(&paths).unwrap();
        let current = || Some(scope(&task));
        let saved = record(&peer, &task);
        assert_eq!(saved.source, first.source);
        assert!(saved.stale_after_change && saved.replaceable());
        assert!(!saved.submission.resubmittable(false));
        assert_eq!(read_report(&peer, &task, revision), "original");
        let run = peer
            .pending_run_state(current, &task.remote_task_id)
            .unwrap()
            .unwrap();
        assert!(run.stale_after_change && !run.resubmittable);
        let page = peer
            .pending_submissions(current, PendingCategory::Draft, None)
            .unwrap();
        assert!(page.items[0].stale_after_change && !page.items[0].resubmittable);
        assert!(matches!(
            peer.acknowledge(&task, revision),
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            peer.submit(
                &task,
                revision,
                || Some(authority(&task, &first, Some(REPORT_SCHEMA))),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!()
            ),
            Err(StoreError::NotResubmittable)
        ));
    }
    let fresh = DirectFixture::new(&task.owner, "replacement", 0);
    let turn = report_turn(&store, &task, &fresh, revision, b"new");
    fs::write(turn.path().join("changes-pending"), b"").unwrap();
    let revision = store.promote(turn, &fresh.finish()).unwrap();
    let saved = record(&store, &task);
    assert!(!saved.stale_after_change);
    assert!(saved.submission.resubmittable(false));
    assert_eq!(read_report(&store, &task, revision), "new");
}

#[test]
fn aborted_turn_blocks_only_its_own_reserved_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "first", 0);
    let turn = store.begin(&task, None, first.source.clone(), 0).unwrap();
    write_result(&turn, PASS);
    let revision = store.promote(turn, &first.finish()).unwrap();
    let late = DirectFixture::new(&task.owner, "late", 0);
    let old = store.begin(&task, None, late.source, revision).unwrap();
    fs::write(old.path().join("changes-pending"), b"").unwrap();
    let next = DirectFixture::new(&task.owner, "next", 0);
    let current = store
        .begin(&task, None, next.source, old.revision())
        .unwrap();
    store.observe_changes(&old).unwrap();
    assert!(!record(&store, &task).stale_after_change);
    fs::write(current.path().join("changes-pending"), b"").unwrap();
    store.observe_changes(&current).unwrap();
    drop(current);
    assert!(record(&store, &task).stale_after_change);
}

#[test]
fn explicit_previous_slots_refreeze_only_selected_blobs_and_reject_ambiguous_sources() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "first", 0);
    let rules = NodeRules {
        attachment_list: true,
        ..NodeRules::default()
    };
    let turn = report_turn(&store, &task, &first, 0, b"original").with_rules(rules);
    assert!(turn.previous_attachments().is_empty());
    fs::write(turn.path().join("files/log.txt"), b"log").unwrap();
    write_result(&turn, br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}},"files":[{"file":"log.txt"}]}"#);
    let revision = store.promote(turn, &first.finish()).unwrap();
    let original = record(&store, &task);
    let next = DirectFixture::new(&task.owner, "next", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), next.source.clone(), revision)
        .unwrap()
        .with_rules(rules);
    assert_eq!(turn.previous_attachments(), original.attachments.as_slice());
    fs::write(turn.path().join("files/report.html"), b"not selected").unwrap();
    fs::write(turn.path().join("files/new.txt"), b"new").unwrap();
    write_result(&turn, br#"{"conclusion":"pass","fields":{"report":{"previous":"report"}},"files":[{"previous":"log.txt"},{"previous":"report"},{"file":"new.txt"}]}"#);
    let mut revision = store.promote(turn, &next.finish()).unwrap();
    drop(store);
    let store = DeliveryStore::open(&paths).unwrap();
    let retained = record(&store, &task);
    assert_ne!(retained.snapshot_id, original.snapshot_id);
    assert_eq!(retained.files, ["log.txt", "report.html", "new.txt"]);
    assert_eq!(retained.attachments.len(), 3);
    assert_eq!(read_report(&store, &task, revision), "original");
    assert_eq!(
        std::io::read_to_string(
            store
                .open_attachment(&task.owner, &task.remote_task_id, revision, "log.txt")
                .unwrap()
        )
        .unwrap(),
        "log"
    );
    assert_eq!(used_quota(&store), 14);
    for (index, bad) in [
        r#"{"conclusion":"pass","fields":{"report":{"previous":"report.html"}}}"#,
        r#"{"conclusion":"pass","fields":{"report":{"previous":"report","file":"report.html"}}}"#,
        r#"{"conclusion":"pass","fields":{"report":{"previous":"report"}},"files":[{"file":"report.html"}]}"#,
        r#"{"conclusion":"pass","fields":{"report":{"previous":"report","previous":"log.txt"}}}"#,
    ].into_iter().enumerate() {
        let bad_turn = DirectFixture::new(&task.owner, &format!("bad-{index}"), 0);
        let turn = store.begin(&task, Some(REPORT_SCHEMA), bad_turn.source.clone(), revision).unwrap().with_rules(rules);
        revision = turn.revision();
        fs::write(turn.path().join("files/report.html"), b"local").unwrap();
        write_result(&turn, bad.as_bytes());
        assert!(matches!(store.promote(turn, &bad_turn.finish()), Err(StoreError::File(_))));
        assert_eq!(read_report(&store, &task, revision), "original");
    }
    let mut other = task.clone();
    other.remote_task_id = "another-remote-task".into();
    let turn = store
        .begin(&other, Some(REPORT_SCHEMA), first.source.clone(), 0)
        .unwrap();
    assert!(turn.previous_attachments().is_empty());
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"previous":"report"}}}"#,
    );
    assert!(matches!(
        store.promote(turn, &first.finish()),
        Err(StoreError::File(_))
    ));
    let last = DirectFixture::new(&task.owner, "last", 0);
    let turn = report_turn(&store, &task, &last, revision, b"replaced");
    let revision = store.promote(turn, &last.finish()).unwrap();
    let older = DirectFixture::new(&task.owner, "older", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), older.source.clone(), revision)
        .unwrap();
    assert_eq!(turn.previous_attachments().len(), 1);
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"previous":"log.txt"}}}"#,
    );
    assert!(matches!(
        store.promote(turn, &older.finish()),
        Err(StoreError::File(FileError::InvalidSnapshot))
    ));
}

#[test]
fn previous_slot_digest_is_checked_before_a_copied_blob_can_be_published() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let first = DirectFixture::new(&task.owner, "first", 0);
    let turn = report_turn(&store, &task, &first, 0, b"old");
    let revision = store.promote(turn, &first.finish()).unwrap();
    let previous = record(&store, &task);
    let next = DirectFixture::new(&task.owner, "next", 0);
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), next.source.clone(), revision)
        .unwrap();
    let snapshot = files::managed_name(
        previous.snapshot_id.as_deref().unwrap(),
        files::Managed::Snapshot,
    )
    .unwrap();
    let blob = fs::read_dir(store.root.join(snapshot))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(blob, b"bad").unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"pass","fields":{"report":{"previous":"report"}}}"#,
    );
    assert!(matches!(
        store.promote(turn, &next.finish()),
        Err(StoreError::File(FileError::InvalidSnapshot))
    ));
    assert_eq!(record(&store, &task).snapshot_id, previous.snapshot_id);
    assert_eq!(used_quota(&store), 3);
}

#[test]
fn replacement_charges_only_the_delta_and_retires_the_snapshot_after_commit() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "prompt-1", 0);
    let first = report_turn(&store, &task, &f, 0, b"old");
    let revision = store.promote(first, &f.finish()).unwrap();
    let previous = record(&store, &task);
    let old_dir = store.root.join(
        files::managed_name(
            previous.snapshot_id.as_deref().unwrap(),
            files::Managed::Snapshot,
        )
        .unwrap(),
    );
    store
        .connection()
        .unwrap()
        .execute("UPDATE quota SET used=?1", [MAX_COMMITTED_BYTES])
        .unwrap();

    let too_large = DirectFixture::new(&task.owner, "prompt-2", 0);
    let turn = report_turn(&store, &task, &too_large, revision, b"larger");
    let reserved = turn.revision();
    assert!(matches!(
        store.promote(turn, &too_large.finish()),
        Err(StoreError::Capacity)
    ));
    assert_eq!(used_quota(&store), MAX_COMMITTED_BYTES);
    assert_eq!(read_report(&store, &task, reserved), "old");
    assert_eq!(record(&store, &task).source, previous.source);
    assert!(old_dir.exists());

    let next = DirectFixture::new(&task.owner, "prompt-3", 0);
    let turn = report_turn(&store, &task, &next, reserved, b"ok");
    let finish = next.finish();
    let candidate = store
        .freeze(
            turn,
            &finish.current,
            finish.lifecycle,
            finish.pending_interaction,
        )
        .unwrap();
    assert!(old_dir.exists());
    assert_eq!(used_quota(&store), MAX_COMMITTED_BYTES);
    let latest = store.publish(candidate, &finish, None).unwrap();
    assert!(!old_dir.exists());
    assert_eq!(used_quota(&store), MAX_COMMITTED_BYTES - 1);
    assert_eq!(read_report(&store, &task, latest), "ok");
    assert_eq!(record(&store, &task).source, next.source);
    assert!(
        store
            .open_attachment(&task.owner, &task.remote_task_id, reserved, "report")
            .is_err()
    );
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
    let retained = reopened.promote(next, &retry.finish()).unwrap();
    assert_eq!(retained, revision + 1);
    let saved = record(&reopened, &task);
    assert_eq!(saved.revision, retained);
    assert_eq!(saved.source, f.source);
    assert!(!saved.has_missing_result());
    assert!(
        matches!(saved.draft, Some(Delivery::Fail { defects, .. }) if defects[0].title == "wrong total")
    );
    assert!(open(&task.owner, revision, "report").is_err());
    assert_eq!(read_report(&reopened, &task, retained), "frozen");
}

#[test]
fn replacement_rechecks_the_submission_slot_at_publication() {
    for state in ["sending", "accepted", "unknown"] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let first = DirectFixture::new(&task.owner, "prompt-1", 0);
        let original = report_turn(&store, &task, &first, 0, b"old");
        let revision = store.promote(original, &first.finish()).unwrap();
        let next = DirectFixture::new(&task.owner, "prompt-2", 0);
        let turn = report_turn(&store, &task, &next, revision, b"new");
        let reserved = turn.revision();
        let finish = next.finish();
        let candidate = store
            .freeze(
                turn,
                &finish.current,
                finish.lifecycle,
                finish.pending_interaction,
            )
            .unwrap();
        store
            .connection()
            .unwrap()
            .execute("UPDATE submissions SET state=?1", [state])
            .unwrap();
        let published = store.publish(candidate, &finish, None);
        if state == "unknown" {
            assert!(matches!(published, Err(StoreError::NotResubmittable)));
        } else {
            assert!(matches!(published, Err(StoreError::Conflict)));
        }
        let saved = record(&store, &task);
        assert_eq!(saved.submission.state.as_str(), state);
        assert_eq!(saved.source, first.source);
        assert_eq!(read_report(&store, &task, reserved), "old");
    }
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
fn structured_output_honors_output_note_and_still_checks_required_fields() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let schema = br#"[{"key":"count","type":"number","required":true}]"#;
    let rules = NodeRules {
        output_note: false,
        ..Default::default()
    };
    let f = DirectFixture::new(&task.owner, "structured", 0);
    let turn = store
        .begin(&task, Some(schema), f.source.clone(), 0)
        .unwrap()
        .with_rules(rules);
    write_result(
        &turn,
        br#"{"conclusion":"fail","reason":"failed","fields":{"count":0},"note":"omit"}"#,
    );
    let rev = store.promote(turn, &f.finish()).unwrap();
    assert!(matches!(record(&store, &task).draft,
        Some(Delivery::Fail { fields, note: None, reason, .. }) if reason == "failed" && fields["count"] == FieldValue::Number(0.into())
    ));
    let next = DirectFixture::new(&task.owner, "missing", 0);
    let turn = store
        .begin(&task, Some(schema), next.source.clone(), rev)
        .unwrap()
        .with_rules(rules);
    write_result(
        &turn,
        br#"{"conclusion":"pass","note":"cannot replace fields"}"#,
    );
    assert!(matches!(
        store.promote(turn, &next.finish()),
        Err(StoreError::File(FileError::Schema(
            SchemaError::MissingField { .. }
        )))
    ));
}

#[test]
fn free_output_summarizes_scalar_fields_when_note_is_blank() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "summary", 0);
    // Even a conflicting claim must not advertise or require structured fields.
    let turn = store
        .begin(&task, Some(REPORT_SCHEMA), f.source.clone(), 0)
        .unwrap()
        .with_rules(written(NodeRules {
            output_note: false,
            attachment_list: true,
            ..Default::default()
        }));
    for lang in [DesktopLanguage::ZhCn, DesktopLanguage::En] {
        let text = turn.system_section(lang, None).unwrap().content;
        assert!(!text.contains("`required`") && !text.contains(r#""key":"report""#));
    }
    write_result(
        &turn,
        br#"{"conclusion":"pass","note":" ","fields":{"pass_rate":100,"total_cases":9}}"#,
    );
    store.promote(turn, &f.finish()).unwrap();
    let Some(Delivery::Pass {
        fields,
        note: Some(note),
    }) = record(&store, &task).draft
    else {
        panic!("missing written result");
    };
    assert!(fields.is_empty());
    for part in ["pass_rate", "100", "total_cases", "9"] {
        assert!(note.contains(part), "{note}");
    }
}

/// A bare conclusion may retain its reason but never fields or a note.
#[test]
fn node_without_output_publishes_only_a_bare_conclusion() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let bare = DirectFixture::new(&task.owner, "prompt-1", 0);
    let turn = store.begin(&task, None, bare.source.clone(), 0).unwrap();
    write_result(&turn, br#"{"conclusion":"pass","fields":{}}"#);
    let revision = store.promote(turn, &bare.finish()).unwrap();
    assert_eq!(revision, 2);
    assert!(matches!(
        record(&store, &task).draft,
        Some(Delivery::Pass { fields, note }) if fields.is_empty() && note.is_none()
    ));

    let next = DirectFixture::new(&task.owner, "prompt-2", 0);
    let turn = store
        .begin(&task, None, next.source.clone(), revision)
        .unwrap();
    write_result(
        &turn,
        br#"{"conclusion":"fail","reason":"missed","note":"why","fields":{"count":0}}"#,
    );
    assert_eq!(store.promote(turn, &next.finish()).unwrap(), revision + 2);
    assert!(matches!(
        record(&store, &task).draft,
        Some(Delivery::Fail { fields, note: None, reason, .. }) if fields.is_empty() && reason == "missed"
    ));
}

#[test]
fn free_output_rejects_unusable_text_and_unsupported_attachments_without_replacing_draft() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let f = DirectFixture::new(&task.owner, "written", 0);
    let rules = written(NodeRules::default());
    let turn = store
        .begin(&task, None, f.source.clone(), 0)
        .unwrap()
        .with_rules(rules);
    write_result(&turn, br#"{"conclusion":"pass","note":"done"}"#);
    let mut current = store.promote(turn, &f.finish()).unwrap();
    for (retry, result, expected) in [
        (
            1,
            r#"{"conclusion":"fail","reason":"missed","fields":{"blank":" "}}"#,
            SchemaError::MissingNote,
        ),
        (
            2,
            r#"{"conclusion":"pass","note":"done","fields":{"report":{"file":"a"}}}"#,
            SchemaError::FilesNotAccepted,
        ),
    ] {
        let next = DirectFixture::new(&task.owner, "retry", retry);
        let turn = store
            .begin(&task, None, next.source.clone(), current)
            .unwrap()
            .with_rules(rules);
        current = turn.revision();
        write_result(&turn, result.as_bytes());
        assert!(
            matches!(store.promote(turn, &next.finish()), Err(StoreError::File(FileError::Schema(error))) if error == expected)
        );
        let saved = record(&store, &task);
        assert_eq!(saved.revision, current);
        assert_eq!(saved.source, f.source);
        assert!(!saved.has_missing_result());
    }
}

/// Attachment metadata outlives the local copy on an accepted row only. In any other
/// state, or with a snapshot but no manifest, the row is corrupt.
#[test]
fn attachment_metadata_without_a_snapshot_reads_only_after_acceptance() {
    let publish_report = |store: &DeliveryStore, task: &DeliveryTask| {
        let f = DirectFixture::new(&task.owner, "prompt-1", 0);
        let turn = store
            .begin(task, Some(REPORT_SCHEMA), f.source.clone(), 0)
            .unwrap();
        fs::write(turn.path().join("files/report.html"), b"bytes").unwrap();
        write_result(
            &turn,
            br#"{"conclusion":"pass","fields":{"report":{"file":"report.html"}}}"#,
        );
        store.promote(turn, &f.finish()).unwrap()
    };
    for (state, accepted) in [
        ("accepted", true),
        ("none", false),
        ("sending", false),
        ("failed", false),
        ("unknown", false),
    ] {
        let (_tmp, paths, task) = setup();
        let store = DeliveryStore::open(&paths).unwrap();
        let revision = publish_report(&store, &task);
        store
            .connection()
            .unwrap()
            .execute_batch(&format!(
                "UPDATE submissions SET state='{state}';
                 UPDATE deliveries SET snapshot_id=NULL,attachment_bytes=0;"
            ))
            .unwrap();
        let loaded = store.load(&task.owner, &task.remote_task_id);
        if accepted {
            let saved = loaded.unwrap().unwrap();
            assert_eq!(saved.submission.state, SubmissionState::Accepted);
            assert_eq!(saved.snapshot_id, None);
            assert_eq!(saved.attachments.len(), 1);
            assert_eq!(saved.attachments[0].name, "report.html");
            assert_eq!(saved.attachments[0].bytes, 5);
            // The metadata is display only: there is no payload left to open.
            assert!(matches!(
                store.open_attachment(&task.owner, &task.remote_task_id, revision, "report"),
                Err(StoreError::NotFound)
            ));
        } else {
            let readable = loaded.as_ref().is_ok_and(|row| row.is_some());
            assert!(
                matches!(loaded, Err(StoreError::Corrupt)),
                "{state}: readable={readable}"
            );
        }
    }

    // A snapshot without its manifest is corrupt in every state, acceptance included.
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    publish_report(&store, &task);
    store
        .connection()
        .unwrap()
        .execute_batch(
            "UPDATE submissions SET state='accepted'; UPDATE deliveries SET attachments=NULL;",
        )
        .unwrap();
    assert!(matches!(
        store.load(&task.owner, &task.remote_task_id),
        Err(StoreError::Corrupt)
    ));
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
