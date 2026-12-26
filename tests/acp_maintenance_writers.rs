//! Every journal contributing to a repair decision must share the same
//! exclusion boundary. Use an independent file descriptor like another host.
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::acp::{
    prompt_queue,
    turn_files::{TurnFileCaptureConfig, TurnFileStore},
    usage,
};
use std::fs;

fn verify_fence(write: impl Fn(&Utf8Path) -> bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let target = root.join("attempt-1");
    let other = root.join("attempt-2");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&other).unwrap();
    let owner = fs::File::create(target.join("acp.maintenance.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&owner).unwrap();
    assert!(write(&other), "a different attempt must remain writable");
    assert!(!write(&target), "writer ran during exclusive maintenance");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    drop(owner);
    assert!(write(&target), "released attempt must be writable again");
}

#[test]
fn queue_write_cannot_bypass_maintenance() {
    verify_fence(|dir| prompt_queue::enqueue_prompt(dir, "next".to_string(), vec![]).is_ok());
}

#[test]
fn usage_write_cannot_bypass_maintenance() {
    verify_fence(|dir| {
        usage::append_prompt_started(
            &dir.join("acp.prompt-usage.jsonl"),
            "transaction",
            1,
            "2026-08-26T00:00:00Z",
            None,
            None,
        )
        .is_ok()
    });
}

#[test]
fn mutation_and_blobs_cannot_bypass_maintenance() {
    let update = serde_json::json!({"sessionUpdate":"tool_call_update","content":[
        {"type":"diff","path":"demo.txt","oldText":"old","newText":"changed"}
    ]});
    verify_fence(|dir| {
        TurnFileStore::new(dir.to_owned(), TurnFileCaptureConfig::default())
            .capture_event_diffs(
                "turn",
                "prompt",
                "root",
                "edit",
                2,
                "2026-08-26T00:00:00Z",
                &update,
            )
            .is_ok_and(|count| count == 1)
    });
}

#[test]
fn repair_rejects_an_effect_attributed_to_the_wrong_prompt_even_with_a_matching_tool() {
    use gold_band::acp::{
        events, evidence,
        ownership::AttemptLease,
        timeline::maintenance::{self, LogKind, LogTarget},
    };
    use std::{io::Write, sync::atomic::AtomicBool};
    for mismatch in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
        gold_band::storage::write_json(
            &dir.join("node.json"),
            &serde_json::json!({
                "acp_storage_schema_version":gold_band::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION
            }),
        )
        .unwrap();
        let log = dir.join("acp.timeline.jsonl");
        let prompt = |seq, id: &str| {
            let mut item = events::user_prompt_event(
                seq,
                "session".into(),
                "test".into(),
                Some(id.into()),
                false,
                vec![],
            );
            item.status = Some("completed".into());
            item
        };
        let earlier = prompt(1, "earlier");
        let current = prompt(5, "current");
        let mut tool = prompt(7, "tool-item");
        tool.kind = "toolCall".into();
        tool.tool_call_id = Some("edit".into());
        tool.raw = None;
        for item in [&earlier, &current, &tool] {
            events::append_timeline_patch(&log, item.id.clone(), item.seq, item).unwrap();
        }
        fs::File::options()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(&[0; 8])
            .unwrap();
        let (turn, owner) = if mismatch {
            ("earlier", earlier)
        } else {
            ("current", current)
        };
        let store = TurnFileStore::new(dir.clone(), TurnFileCaptureConfig::default());
        let count = store.capture_event_diffs(turn,&owner.id,"root","edit",7,"2026-08-26T00:00:00Z",
            &serde_json::json!({"sessionUpdate":"tool_call_update","content":[{"type":"diff","path":"demo.txt","oldText":"old","newText":"changed"}]})).unwrap();
        assert_eq!(count, 1);
        let lease = AttemptLease::try_maintenance(&dir).unwrap();
        let target = LogTarget {
            lease: &lease,
            scope_digest: &"e".repeat(64),
            branch_id: "root",
            kind: LogKind::Timeline,
        };
        let view = maintenance::inspect(
            &target,
            |cancel| evidence::collect(&lease, LogKind::Timeline, cancel),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            view.history_only, mismatch,
            "different prompt owns the mutation: {mismatch}"
        );
    }
}
