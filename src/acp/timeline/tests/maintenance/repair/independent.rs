use super::*;
use crate::acp::branches::branch_timeline_path;
use crate::acp::evidence::collect;
use crate::acp::timeline::maintenance::resume as resume_verified;

const ANOTHER_BRANCH: &str = "agent-abcdef0123456789abcdef0123456789";

fn repair_root(root: &Utf8Path, conflict: bool) -> u64 {
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let check = |cancel: &AtomicBool| {
        if conflict {
            evidence(cancel)
        } else {
            collect(&lease, LogKind::Timeline, cancel)
        }
    };
    let view = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
    assert_eq!(view.history_only, conflict);
    let done = repair(&selected, &view.token.unwrap(), check).unwrap();
    assert_eq!(done.history_only, conflict);
    done.generation.unwrap()
}

#[test]
fn acp_maintenance_lost_or_reverted_publication_never_grants_write_or_rolls_back_generation() {
    for fault in [
        "lost-primary",
        "lost-receipt",
        "reverted-primary",
        "lost-digest",
        "corrupt-digest",
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        single_record(&path);
        let primary = root.join("acp.timeline.maintenance.json");
        let receipt = root.join("acp.timeline.maintenance.receipts/root.json");
        let latest = root.join("acp.timeline.maintenance.receipts/latest.blake3");
        let mut generation = repair_root(root, fault == "lost-primary");
        let old = std::fs::read(&primary).unwrap();
        assert_eq!(old, std::fs::read(&receipt).unwrap());
        match fault {
            "lost-digest" => std::fs::remove_file(&latest).unwrap(),
            "corrupt-digest" => std::fs::write(&latest, [0; blake3::OUT_LEN]).unwrap(),
            "lost-primary" => std::fs::remove_file(&primary).unwrap(),
            "lost-receipt" => std::fs::remove_file(&receipt).unwrap(),
            "reverted-primary" => {
                append(&path, &[0; 42]);
                generation = repair_root(root, true);
                assert_ne!(old, std::fs::read(&receipt).unwrap());
                std::fs::write(&primary, old).unwrap();
            }
            _ => unreachable!(),
        }
        let sidecar = timeline_index_path(&path);
        std::fs::remove_file(&sidecar).unwrap();
        assert!(
            status(root, ROOT_BRANCH_ID, LogKind::Timeline)
                .unwrap()
                .history_only,
            "{fault}"
        );
        assert!(check_write(root, LogKind::Timeline).is_err(), "{fault}");
        assert!(check_write(root, LogKind::Raw).is_ok(), "{fault}");
        assert_eq!(
            read_indexed_runtime_restore(&path).unwrap().latest_seq,
            11317
        );
        let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
        assert_eq!(page.generation, generation, "{fault}");
        assert!(
            TimelineStore::open(path.clone(), Default::default()).is_err(),
            "{fault}"
        );
        assert!(!sidecar.exists(), "{fault}");
    }
}

#[test]
fn acp_maintenance_older_primary_cannot_undo_a_different_branch_restriction() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    extra_branch(root, false);
    single_record(&root.join("acp.timeline.jsonl"));
    let primary = root.join("acp.timeline.maintenance.json");
    repair_root(root, false);
    let old = std::fs::read(&primary).unwrap();
    assert!(check_write(root, LogKind::Timeline).is_ok());
    append(&branch_timeline_path(root, ANOTHER_BRANCH), &[0; 321]);
    {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = LogTarget {
            branch_id: ANOTHER_BRANCH,
            ..target(&lease, LogKind::Timeline)
        };
        let checked = inspect(&selected, evidence, &AtomicBool::new(false)).unwrap();
        assert!(
            repair(&selected, &checked.token.unwrap(), evidence)
                .unwrap()
                .history_only
        );
    }
    assert!(check_write(root, LogKind::Timeline).is_err());
    // The restored record and the untouched root receipt still agree.
    std::fs::write(&primary, old).unwrap();
    assert!(check_write(root, LogKind::Timeline).is_err());
    for id in [ROOT_BRANCH_ID, ANOTHER_BRANCH] {
        assert!(status(root, id, LogKind::Timeline).unwrap().history_only);
    }
}

#[test]
fn acp_maintenance_replay_keeps_physical_event_seq_distinct_from_placement_and_revision() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    let mut writer = TimelineStore::open(path.clone(), Default::default()).unwrap();
    writer.upsert(900, &event("same", 4, "same")).unwrap();
    writer.force_checkpoint().unwrap();
    drop(writer);
    let repeated = AcpTimelinePatch {
        patch_type: "timelinePatch".into(),
        op: "upsert".into(),
        item_id: "same".into(),
        revision: 901,
        item: event("same", 21, "same"),
    };
    crate::storage::append_jsonl(&path, &repeated).unwrap();
    let restore = read_indexed_runtime_restore(&path).unwrap();
    assert_eq!((restore.latest_seq, restore.covered_revision), (21, 901));
    let mut writer = TimelineStore::open(
        path.clone(),
        TimelineCompactionPolicy {
            max_size_bytes: 1,
            patch_ratio: 1,
        },
    )
    .unwrap();
    assert_eq!(writer.read_item("same").unwrap().unwrap().seq, 4);
    writer.compact_if_needed().unwrap();
    drop(writer);
    let row: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(row["compactedSeq"], 21);
    assert_eq!(row["item"]["seq"], 4);
    assert_eq!(read_indexed_runtime_restore(&path).unwrap().latest_seq, 21);
    std::fs::remove_file(timeline_index_path(&path)).unwrap();
    assert_eq!(read_indexed_runtime_restore(&path).unwrap().latest_seq, 21);
    let mut writer = TimelineStore::open(
        path.clone(),
        TimelineCompactionPolicy {
            max_size_bytes: 1,
            patch_ratio: 1,
        },
    )
    .unwrap();
    let prior = writer.generation();
    writer
        .upsert(910, &event("later", 22, "different"))
        .unwrap();
    assert!(writer.generation() > prior);
    assert_eq!(read_indexed_runtime_restore(&path).unwrap().latest_seq, 22);
}

#[test]
fn acp_maintenance_rejects_invalid_compaction_metadata() {
    for (kind, value) in [
        ("patch", json!(22)),
        ("late", json!(22)),
        ("zero", json!(0)),
        ("earlier", json!(3)),
        ("overflow", json!(u64::MAX)),
        ("string", json!("22")),
        ("null", Value::Null),
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        if kind == "late" {
            crate::storage::append_jsonl(&path, &json!({"item":event("first", 1, "first")}))
                .unwrap();
        }
        let mut row = json!({"item":event("same", 4, "data"), "compactedSeq":value});
        if kind == "patch" {
            row["patchType"] = json!("timelinePatch");
            row["op"] = json!("upsert");
            row["revision"] = json!(900);
            row["itemId"] = json!("same");
        }
        crate::storage::append_jsonl(&path, &row).unwrap();
        assert!(read_indexed_runtime_restore(&path).is_err(), "{kind}");
        append(&path, &[0; 512]);
        let before = digest(&path);
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Timeline);
        assert!(
            inspect(&selected, evidence, &AtomicBool::new(false)).is_err(),
            "{kind}"
        );
        assert_eq!(digest(&path), before);
    }
}

fn single_record(path: &Utf8Path) {
    let mut store = TimelineStore::open(path.to_owned(), Default::default()).unwrap();
    store
        .upsert(11317, &event("first", 11317, "confirmed"))
        .unwrap();
    store.force_checkpoint().unwrap();
    drop(store);
    append(path, &[0; 4096]);
}

fn assert_watermark_refuses_admission(root: &Utf8Path) {
    use crate::acp::events::{AcpPromptSubmission, admit_session_turn_for_execution};
    let request = AcpPromptSubmission {
        turn_id: "after-rollback".into(),
        operation_id: "operation".into(),
        adapter_id: "test".into(),
        adapter_display_name: "Test".into(),
        cwd: root.to_string(),
        input: crate::provider::ConversationPromptInput {
            context_connections: vec![],
            display_text: "follow up".into(),
            quotes: vec![],
            role: None,
            workspace_files: vec![],
        },
        attachment_paths: vec![],
        admitted_at: "2026-09-17T00:00:00Z".into(),
    };
    let snapshot = root.join("acp.snapshot.json");
    let error = admit_session_turn_for_execution(&snapshot, &request)
        .err()
        .expect("a previous event disappeared but the turn was admitted");
    assert_eq!(error.to_string(), "acp.log-history-only");
    assert!(!snapshot.exists());
}

fn repaired_three_events(path: &Utf8Path) -> Vec<u8> {
    let mut writer = TimelineStore::open(path.to_owned(), Default::default()).unwrap();
    writer.upsert(501, &event("first", 501, "one")).unwrap();
    let first = std::fs::read(path).unwrap();
    writer.upsert(502, &event("middle", 502, "two")).unwrap();
    writer.upsert(503, &event("last", 503, "three")).unwrap();
    writer.force_checkpoint().unwrap();
    drop(writer);
    append(path, &[0; 32]);
    repair_root(path.parent().unwrap(), false);
    first
}

#[test]
fn repaired_terminal_queue_claim_verifies_missing_index_in_one_pass() {
    use crate::acp::prompt_queue::{claim_queued_prompt, enqueue_prompt};
    use crate::acp::timeline::journal::FULL_READS;
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    repaired_three_events(&path);
    let item = enqueue_prompt(root, "retry".to_owned(), vec![]).unwrap();
    std::fs::write(
        root.join("acp.session.json"),
        serde_json::json!({
            "turnId": item.prompt_id,
            "latestTurnStatus": "failed",
            "liveTurnActivity": "idle"
        })
        .to_string(),
    )
    .unwrap();
    let index = path.with_extension("index.json");
    std::fs::remove_file(&index).unwrap();
    FULL_READS.set(0);
    let claim = claim_queued_prompt(root, &item.id).unwrap();
    assert_ne!(claim.prompt_id, item.prompt_id);
    assert_eq!(FULL_READS.get(), 1);
    assert!(!index.exists());
    assert!(claim.settle(root).unwrap());
}

#[test]
fn acp_watermark_queue_rejects_repaired_journal_rollback() {
    use crate::acp::prompt_queue::{PromptQueueError, enqueue_prompt, queue_path};
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    let first = repaired_three_events(&path);
    std::fs::write(&path, first).unwrap();
    assert!(matches!(
        enqueue_prompt(root, "next".to_owned(), vec![]),
        Err(PromptQueueError::Storage)
    ));
    assert!(!queue_path(root).exists());
}

#[test]
fn acp_watermark_older_repaired_branch_loss_blocks_queue_and_execution() {
    use crate::acp::prompt_queue::{PromptQueueError, enqueue_prompt, queue_path};
    for missing in [false, true] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
        store.upsert(503, &event("last", 503, "three")).unwrap();
        store.force_checkpoint().unwrap();
        drop(store);
        extra_branch(root, false);
        let sibling = branch_timeline_path(root, ANOTHER_BRANCH);
        for (id, log) in [(ANOTHER_BRANCH, &sibling), (ROOT_BRANCH_ID, &path)] {
            append(log, &[0; 128]);
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let selected = LogTarget {
                branch_id: id,
                ..target(&lease, LogKind::Timeline)
            };
            let check = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
            let view = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
            assert!(
                !repair(&selected, &view.token.unwrap(), check)
                    .unwrap()
                    .history_only
            );
        }
        crate::acp::timeline::maintenance::verify_execution(
            &AttemptLease::try_write(root).unwrap(),
        )
        .unwrap();
        if missing {
            std::fs::remove_dir_all(sibling.parent().unwrap()).unwrap();
        } else {
            std::fs::write(&sibling, []).unwrap();
        }
        let queued = enqueue_prompt(root, "next".to_owned(), vec![]);
        assert_watermark_refuses_admission(root);
        assert!(matches!(queued, Err(PromptQueueError::Storage)));
        assert!(!queue_path(root).exists());
        if missing {
            assert!(!sibling.parent().unwrap().exists());
        }
    }
}

#[test]
fn acp_watermark_repeat_repair_cannot_erase_another_branch_witness() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    let mut writer = TimelineStore::open(path.clone(), Default::default()).unwrap();
    writer.upsert(501, &event("first", 501, "one")).unwrap();
    writer.force_checkpoint().unwrap();
    let first = std::fs::read(&path).unwrap();
    let index = timeline_index_path(&path);
    let old_index = std::fs::read(&index).unwrap();
    writer.upsert(503, &event("last", 503, "three")).unwrap();
    writer.force_checkpoint().unwrap();
    drop(writer);
    extra_branch(root, false);
    let sibling = branch_timeline_path(root, ANOTHER_BRANCH);
    append(&sibling, &[0; 128]);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = LogTarget {
        branch_id: ANOTHER_BRANCH,
        ..target(&lease, LogKind::Timeline)
    };
    let check = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
    let view = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
    assert!(
        !repair(&selected, &view.token.unwrap(), check)
            .unwrap()
            .history_only
    );
    std::fs::write(&path, first).unwrap();
    std::fs::write(&index, old_index).unwrap();
    append(&sibling, &[0; 64]);
    let next = inspect(&selected, check, &AtomicBool::new(false));
    assert!(next.is_err(), "lost witnessed root event: {next:?}");
}

#[test]
fn acp_watermark_rejects_repaired_journal_rollback_before_admission() {
    for damage in ["boundary", "empty", "missing", "no-index"] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        let first = repaired_three_events(&path);
        match damage {
            "missing" => std::fs::remove_file(&path).unwrap(),
            "empty" => std::fs::write(&path, []).unwrap(),
            _ => std::fs::write(&path, first).unwrap(),
        }
        let index = timeline_index_path(&path);
        if damage == "no-index" {
            std::fs::remove_file(&index).unwrap();
        }
        let previous = std::fs::read(&index).ok();
        assert_watermark_refuses_admission(root);
        assert!(
            TimelineStore::open(path.clone(), Default::default()).is_err(),
            "{damage}"
        );
        if damage == "boundary" {
            assert_eq!(
                read_indexed_timeline_page(&path, None, None, None, 5)
                    .unwrap()
                    .covered_revision,
                501
            );
        }
        assert_eq!(previous, std::fs::read(&index).ok(), "{damage}");
    }
}

fn lower_sequence(path: &Utf8Path) {
    let index = timeline_index_path(path);
    let mut saved: Value = crate::storage::read_json(&index).unwrap();
    assert_eq!(saved["runtimeProjection"]["latestSeq"], 503);
    saved["runtimeProjection"]["latestSeq"] = json!(501);
    crate::storage::write_json(&index, &saved).unwrap();
}

#[test]
fn acp_watermark_reconstructs_same_generation_low_index_before_append() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    repaired_three_events(&path);
    lower_sequence(&path);
    let mut writer = TimelineStore::open(path.clone(), Default::default()).unwrap();
    let next = writer.runtime_restore().unwrap().latest_seq + 1;
    assert_eq!(next, 504);
    writer.upsert(next, &event("next", next, "four")).unwrap();
    writer.force_checkpoint().unwrap();
    drop(writer);
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap().latest_seq,
        next
    );
}

#[test]
fn acp_maintenance_restored_branch_uses_global_watermark_with_proven_effects() {
    restored_branch_with_proven_effects(false);
}

#[test]
fn acp_watermark_repairs_lagging_sibling_before_allocating_next_event() {
    restored_branch_with_proven_effects(true);
}

fn restored_branch_with_proven_effects(lagging: bool) {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let paths = crate::acp::events::AcpAttemptPaths::from_attempt_dir(root.to_owned());
    let prompt = crate::acp::events::user_prompt_event(
        2,
        "s".into(),
        "body".into(),
        Some("logical".into()),
        false,
        vec![],
    );
    let transaction = crate::acp::usage::prompt_usage_transaction_id(&prompt.id, 1, 502);
    crate::acp::usage::append_prompt_started(
        &paths.prompt_usage,
        &transaction,
        502,
        "10Z",
        None,
        None,
    )
    .unwrap();
    crate::acp::usage::append_prompt_completed(
        &paths.prompt_usage,
        &transaction,
        502,
        "11Z",
        None,
        &Default::default(),
        None,
        None,
    )
    .unwrap();
    let mut writer = TimelineStore::open(paths.timeline.clone(), Default::default()).unwrap();
    writer.upsert(2, &prompt).unwrap();
    writer.upsert(503, &event("done", 503, "tail")).unwrap();
    writer.force_checkpoint().unwrap();
    drop(writer);
    if lagging {
        lower_sequence(&paths.timeline);
    }
    extra_branch(root, false);
    let branch_path = branch_timeline_path(root, ANOTHER_BRANCH);
    append(&branch_path, &[0; 4096]);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = LogTarget {
        branch_id: ANOTHER_BRANCH,
        ..target(&lease, LogKind::Timeline)
    };
    let check = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
    let result = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
    assert!(
        !result.history_only,
        "matched transaction was already covered by root: {result:?}"
    );
    assert!(
        !repair(&selected, result.token.as_deref().unwrap(), check)
            .unwrap()
            .history_only
    );
    drop(lease);
    let mut restore = read_indexed_runtime_restore(&paths.timeline).unwrap();
    restore.merge(read_indexed_runtime_restore_for_branch(&branch_path, ANOTHER_BRANCH).unwrap());
    assert_eq!(restore.latest_seq, 503);
}

#[test]
fn acp_maintenance_reopened_store_does_not_publish_a_pre_repair_generation() {
    for missing in [true, false] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        single_record(&path);
        let sidecar = timeline_index_path(&path);
        let checkpoint = std::fs::read(&sidecar).unwrap();
        {
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let selected = target(&lease, LogKind::Timeline);
            let check = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
            let view = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
            assert_eq!(
                repair(&selected, &view.token.unwrap(), check)
                    .unwrap()
                    .generation,
                Some(2)
            );
        }
        if missing {
            std::fs::remove_file(&sidecar).unwrap();
        } else {
            std::fs::write(&sidecar, checkpoint).unwrap();
        }
        let mut writer = TimelineStore::open(path.clone(), Default::default()).unwrap();
        writer.force_checkpoint().unwrap();
        assert_eq!(writer.generation(), 2, "missing={missing}");
        assert_eq!(
            crate::storage::read_json::<Value>(&sidecar).unwrap()["generation"],
            2
        );
    }
}

#[test]
fn acp_maintenance_rejects_rolled_back_generation_after_completed_repair() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    single_record(&path);
    let sidecar = timeline_index_path(&path);
    let checkpoint = std::fs::read(&sidecar).unwrap();
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let check = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
    let view = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
    let first = repair(&selected, &view.token.unwrap(), check).unwrap();
    assert_eq!(first.generation, Some(2));
    std::fs::write(&sidecar, checkpoint).unwrap();
    append(&path, &[0; 4096]);
    let before = timeline_digests(&path);
    let result = inspect(&selected, check, &AtomicBool::new(false));
    assert_eq!(before, timeline_digests(&path));
    assert!(
        result.is_err(),
        "old checkpoint would reuse generation: {result:?}"
    );
}

#[test]
fn acp_maintenance_rejects_checkpoint_claiming_ahead_of_replay() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    single_record(&path);
    let sidecar = timeline_index_path(&path);
    let mut index: Value = crate::storage::read_json(&sidecar).unwrap();
    assert_eq!(index["runtimeProjection"]["latestSeq"], 11317);
    index["runtimeProjection"]["latestSeq"] = json!(11318);
    crate::storage::write_json(&sidecar, &index).unwrap();
    let before = timeline_digests(&path);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let result = inspect(
        &selected,
        |cancel| collect(&lease, LogKind::Timeline, cancel),
        &AtomicBool::new(false),
    );
    assert_eq!(before, timeline_digests(&path));
    assert!(
        result.is_err(),
        "checkpoint claimed unavailable seq: {result:?}"
    );
}

#[test]
fn acp_maintenance_usage_logical_id_is_not_the_event_identity() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let paths = crate::acp::events::AcpAttemptPaths::from_attempt_dir(root.to_owned());
    let item = crate::acp::events::user_prompt_event(
        2,
        "s".into(),
        "body".into(),
        Some("unseen-id".into()),
        false,
        vec![],
    );
    assert_ne!(item.id, "unseen-id");
    let transaction = crate::acp::usage::prompt_usage_transaction_id("unseen-id", 1, 8);
    crate::acp::usage::append_prompt_started(
        &paths.prompt_usage,
        &transaction,
        8,
        "10Z",
        None,
        None,
    )
    .unwrap();
    crate::acp::usage::append_prompt_completed(
        &paths.prompt_usage,
        &transaction,
        8,
        "11Z",
        None,
        &Default::default(),
        None,
        None,
    )
    .unwrap();
    let mut writer = TimelineStore::open(paths.timeline.clone(), Default::default()).unwrap();
    writer.upsert(2, &item).unwrap();
    writer.upsert(9, &event("later", 9, "tail")).unwrap();
    writer.force_checkpoint().unwrap();
    drop(writer);
    append(&paths.timeline, &[0; 4096]);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let result = inspect(
        &selected,
        |cancel| collect(&lease, LogKind::Timeline, cancel),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(result.history_only, "unsafe logical join {result:?}");
}

fn extra_branch(root: &Utf8Path, active: bool) {
    let path = branch_timeline_path(root, ANOTHER_BRANCH);
    let mut store = TimelineStore::open(path, Default::default()).unwrap();
    let mut tool = event("in-other-branch", 401, "task");
    tool.kind = "toolCall".into();
    tool.tool_call_id = Some("tool-1".into());
    tool.status = Some(if active { "in_progress" } else { "completed" }.into());
    tool.raw = Some(json!({"_meta":{"goldBandConversation":{"branchId":ANOTHER_BRANCH}}}));
    store.upsert(401, &tool).unwrap();
    store.force_checkpoint().unwrap();
}

#[test]
fn acp_maintenance_checks_unresolved_tools_in_other_restored_branches() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    extra_branch(root, true);
    let path = root.join("acp.timeline.jsonl");
    single_record(&path);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let result = inspect(
        &selected,
        |cancel| collect(&lease, LogKind::Timeline, cancel),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(result.can_repair && result.history_only, "{result:?}");
}

#[cfg(windows)]
#[test]
fn acp_maintenance_reentry_rechecks_snapshot_mutations_and_branch_evidence() {
    use std::os::windows::fs::OpenOptionsExt;
    for fault in ["snapshot", "tool", "usage", "added-branch"] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        if fault != "added-branch" {
            extra_branch(root, false);
        }
        let paths = crate::acp::events::AcpAttemptPaths::from_attempt_dir(root.to_owned());
        let path = &paths.timeline;
        single_record(path);
        {
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let selected = target(&lease, LogKind::Timeline);
            let check = |cancel: &AtomicBool| collect(&lease, LogKind::Timeline, cancel);
            let view = inspect(&selected, check, &AtomicBool::new(false)).unwrap();
            assert!(view.can_repair && !view.history_only);
            let held = std::fs::File::options()
                .read(true)
                .share_mode(1)
                .open(timeline_index_path(path))
                .unwrap();
            assert!(repair(&selected, &view.token.unwrap(), check).is_err());
            drop(held);
            assert!(
                status(root, ROOT_BRANCH_ID, LogKind::Timeline)
                    .unwrap()
                    .pending
            );
        }
        match fault {
            "snapshot" => std::fs::write(
                &paths.snapshot,
                br#"{"acpRevision":18,"liveTurnActivity":"idle"}"#,
            )
            .unwrap(),
            "tool" => append(&branch_timeline_path(root, ANOTHER_BRANCH), b" \n"),
            "usage" => {
                let other = tempdir().unwrap();
                let journal = Utf8Path::from_path(other.path())
                    .unwrap()
                    .join("usage.jsonl");
                crate::acp::usage::append_prompt_started(
                    &journal, "unseen", 11318, "10Z", None, None,
                )
                .unwrap();
                std::fs::copy(&journal, &paths.prompt_usage).unwrap();
            }
            "added-branch" => {
                let other = tempdir().unwrap();
                let isolated = prepared_root(&other);
                extra_branch(isolated, true);
                let dest = branch_timeline_path(root, ANOTHER_BRANCH);
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::copy(branch_timeline_path(isolated, ANOTHER_BRANCH), dest).unwrap();
            }
            _ => unreachable!(),
        }
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let before = timeline_digests(path);
        let outcome = resume_verified(&target(&lease, LogKind::Timeline));
        assert!(
            outcome.is_err(),
            "unexpected resume for {fault}: {outcome:?}"
        );
        assert!(
            status(root, ROOT_BRANCH_ID, LogKind::Timeline)
                .unwrap()
                .pending
        );
        assert_eq!(before, timeline_digests(path));
    }
}
