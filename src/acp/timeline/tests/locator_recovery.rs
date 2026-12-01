use super::*;

fn checkpoint(path: &camino::Utf8Path) -> Value {
    crate::storage::read_json(&timeline_index_path(path)).unwrap()
}

fn store_with_prompt_revisions(path: &camino::Utf8Path) -> TimelineStore {
    let mut store = TimelineStore::open(path.to_owned(), Default::default()).unwrap();
    store.upsert(1, &event("seed", 1, "seed")).unwrap();
    store.policy.max_size_bytes = 0;
    assert!(store.compact_if_needed().unwrap());
    store.policy = Default::default();
    let mut prompt = metric_follow_up_event("prompt", 2, "turn");
    store.upsert(100, &prompt).unwrap();
    prompt.content = Some("latest".into());
    store.upsert(200, &prompt).unwrap();
    store.force_checkpoint().unwrap();
    store
}

fn append_bytes(path: &camino::Utf8Path, bytes: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn append_revisions(path: &camino::Utf8Path, records: impl IntoIterator<Item = (u64, AcpUiEvent)>) {
    for (revision, item) in records {
        crate::storage::append_jsonl(
            path,
            &AcpTimelinePatch {
                patch_type: "timelinePatch".into(),
                item_id: item.id.clone(),
                op: "upsert".into(),
                revision,
                item,
            },
        )
        .unwrap();
    }
}

#[test]
fn refreshing_a_replaced_checkpoint_preserves_journal_and_revisions() {
    for missing in [true, false] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let mut store = store_with_prompt_revisions(&path);
        let generation = store.generation();
        let bytes = std::fs::read(&path).unwrap();
        if missing {
            std::fs::remove_file(timeline_index_path(&path)).unwrap();
        } else {
            std::fs::write(timeline_index_path(&path), b"{}").unwrap();
        }

        store.force_checkpoint().unwrap();
        assert!(
            std::fs::read(&path).unwrap() == bytes,
            "checkpoint rewrote history"
        );
        assert_eq!(
            store.durable_watermark_for_item_id("prompt"),
            Some((generation, 200))
        );
        assert_eq!(checkpoint(&path)["coveredRevision"], 200);
    }
}

#[test]
fn cold_index_reconstruction_preserves_every_persisted_revision() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    drop(store_with_prompt_revisions(&path));
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(timeline_index_path(&path)).unwrap();

    let item = read_indexed_timeline_item(&path, "prompt")
        .unwrap()
        .unwrap();
    assert_eq!(item.revision, 200);
    assert_eq!(item.event.content.as_deref(), Some("latest"));
    assert!(std::fs::read(&path).unwrap() == bytes);
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap().restore_mode,
        TimelineRestoreMode::IndexHit
    );
}

#[test]
fn recovered_replay_keeps_the_original_local_payload_at_the_latest_revision() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut local = event("shared", 1, "local");
    local.raw = None;
    append_revisions(
        &path,
        [
            (100, local.clone()),
            (200, event("shared", 2, "echo")),
            (300, event("shared", 3, "later echo")),
        ],
    );
    let bytes = std::fs::read(&path).unwrap();
    let item = read_indexed_timeline_item(&path, "shared")
        .unwrap()
        .unwrap();
    assert_eq!(item.revision, 300);
    assert_eq!(
        serde_json::to_value(item.event).unwrap(),
        serde_json::to_value(&local).unwrap()
    );
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    assert_eq!(
        store.read_item("shared").unwrap().unwrap().content,
        local.content
    );
    assert!(std::fs::read(&path).unwrap() == bytes);
    store.policy.max_size_bytes = 0;
    assert!(store.compact_if_needed().unwrap());
    assert_eq!(
        serde_json::to_value(load_timeline_items(&path).unwrap()).unwrap(),
        json!([local])
    );
}

#[test]
fn stale_locator_recovers_when_the_checkpoint_has_disappeared() {
    for cached in [false, true] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let generation = store_with_prompt_revisions(&path).generation();
        let bytes = std::fs::read(&path).unwrap();
        let mut damaged = checkpoint(&path);
        damaged["itemLocators"]["prompt"]["offset"] = json!(1);
        crate::storage::write_json(&timeline_index_path(&path), &damaged).unwrap();
        let mut resident = TimelineStore::open(path.clone(), Default::default()).unwrap();
        read_indexed_timeline_item(&path, "seed").unwrap().unwrap();
        std::fs::remove_file(timeline_index_path(&path)).unwrap();

        let prompt = if cached {
            read_indexed_timeline_item(&path, "prompt")
                .unwrap()
                .unwrap()
                .event
        } else {
            resident.read_item("prompt").unwrap().unwrap()
        };
        assert_eq!(prompt.content.as_deref(), Some("latest"));
        let repaired = checkpoint(&path);
        assert_eq!(repaired["generation"], generation);
        assert_eq!(repaired["itemLocators"]["prompt"]["revision"], 200);
        assert!(std::fs::read(&path).unwrap() == bytes);
    }
}

#[test]
fn recovered_repeated_payload_uses_the_original_timing() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut first = event("same", 1, "same");
    first.timing =
        Some(serde_json::from_value(json!({"sessionElapsedSeconds": 9, "paused": false})).unwrap());
    append_revisions(
        &path,
        [
            (100, first.clone()),
            (200, event("same", 2, "same")),
            (300, event("same", 3, "same")),
        ],
    );
    let item = read_indexed_timeline_item(&path, "same").unwrap().unwrap();
    assert_eq!(item.revision, 300);
    assert_eq!(
        serde_json::to_value(item.event).unwrap(),
        serde_json::to_value(first).unwrap()
    );
}

#[test]
fn recovery_reads_complete_records_up_to_an_interrupted_append() {
    for tail in [
        b"{\"unfinished\":".as_slice(),
        b"{\"s\":\"\xe4\xb8".as_slice(),
    ] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let mut store = store_with_prompt_revisions(&path);
        let mut damaged = checkpoint(&path);
        damaged["itemLocators"]["prompt"]["revision"] = json!(201);
        crate::storage::write_json(&timeline_index_path(&path), &damaged).unwrap();
        crate::storage::append_jsonl(&path, &json!({"item": event("extra", 201, "extra")}))
            .unwrap();
        let complete = std::fs::read(&path).unwrap();
        append_bytes(&path, tail);
        let interrupted = std::fs::read(&path).unwrap();

        let anchors = read_indexed_prompt_anchor_events(&path).unwrap();
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].content.as_deref(), Some("latest"));
        store.force_checkpoint().unwrap();
        let repaired = checkpoint(&path);
        assert_eq!(repaired["coveredOffset"], complete.len());
        assert_eq!(repaired["observedLength"], interrupted.len());
        assert_eq!(repaired["itemLocators"]["extra"]["revision"], 201);
        assert!(std::fs::read(&path).unwrap() == interrupted);

        store.upsert(202, &event("next", 202, "next")).unwrap();
        store.force_checkpoint().unwrap();
        let next = read_indexed_timeline_item(&path, "next").unwrap().unwrap();
        assert_eq!(next.revision, 202);
        assert_eq!(
            checkpoint(&path)["itemLocators"]["next"]["offset"],
            complete.len()
        );
        assert!(std::fs::read(&path).unwrap().starts_with(&complete));
    }
}

#[test]
fn completing_a_partial_record_is_visible_to_checkpoint_and_cached_readers() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut store = store_with_prompt_revisions(&path);
    let mut record = serde_json::to_vec(&json!({"item": event("late", 201, "late")})).unwrap();
    record.push(b'\n');
    let split = record.len() / 2;
    append_bytes(&path, &record[..split]);
    assert!(read_indexed_timeline_item(&path, "late").unwrap().is_none());
    store.force_checkpoint().unwrap();
    append_bytes(&path, &record[split..]);

    assert_eq!(
        read_indexed_timeline_item(&path, "late")
            .unwrap()
            .unwrap()
            .revision,
        201
    );
    assert_eq!(
        TimelineStore::open(path, Default::default())
            .unwrap()
            .read_item("late")
            .unwrap()
            .unwrap()
            .seq,
        201
    );
}

#[test]
fn recovers_an_older_checkpoint_that_counted_a_partial_record_as_covered() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let generation = store_with_prompt_revisions(&path).generation();
    let complete_len = path.metadata().unwrap().len();
    append_bytes(&path, b"{\"partial\":");
    let len = path.metadata().unwrap().len();
    let mut legacy = checkpoint(&path);
    legacy["coveredOffset"] = json!(len);
    legacy["observedLength"] = json!(len);
    legacy["coveredPrefixFingerprint"] =
        json!(super::super::timeline_prefix_fingerprint(&path, len).unwrap());
    crate::storage::write_json(&timeline_index_path(&path), &legacy).unwrap();

    let item = read_indexed_timeline_item(&path, "prompt")
        .unwrap()
        .unwrap();
    assert_eq!((item.generation, item.revision), (generation, 200));
    assert_eq!(checkpoint(&path)["coveredOffset"], complete_len);
    assert_eq!(path.metadata().unwrap().len(), len);
}

#[test]
fn a_complete_unterminated_older_revision_remains_a_checkpoint_hit() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    drop(store_with_prompt_revisions(&path));
    let stale = AcpTimelinePatch {
        patch_type: "timelinePatch".into(),
        item_id: "prompt".into(),
        op: "upsert".into(),
        revision: 150,
        item: event("prompt", 2, "superseded"),
    };
    append_bytes(&path, &serde_json::to_vec(&stale).unwrap());
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap().restore_mode,
        TimelineRestoreMode::TailReplay
    );
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap().restore_mode,
        TimelineRestoreMode::IndexHit
    );
    assert_eq!(
        read_indexed_timeline_item(&path, "prompt")
            .unwrap()
            .unwrap()
            .revision,
        200
    );
}

#[test]
fn corrupt_committed_records_do_not_advance_the_checkpoint() {
    for bad in [
        b"bad\n".as_slice(),
        b"\xff\n",
        b"{}",
        b"{\"x\":truX",
        b"{\"s\":\"\xff",
    ] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        drop(store_with_prompt_revisions(&path));
        let before = std::fs::read(timeline_index_path(&path)).unwrap();
        append_bytes(&path, bad);
        let bytes = std::fs::read(&path).unwrap();
        let err = read_indexed_runtime_restore(&path).unwrap_err();
        assert_eq!(err.to_string(), "acp.timeline-record-corrupt");
        assert!(std::fs::read(timeline_index_path(&path)).unwrap() == before);
        assert!(std::fs::read(&path).unwrap() == bytes);
    }
}

#[test]
fn batch_locations_follow_the_repaired_tail() {
    let complete_tail = serde_json::to_vec(&json!({"item": event("tail", 2, "complete")})).unwrap();
    for tail in [b"{\"unfinished\":".as_slice(), complete_tail.as_slice()] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
        store.upsert(1, &event("seed", 1, "seed")).unwrap();
        store.force_checkpoint().unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(tail).unwrap();
        drop(file);

        store
            .upsert_batch(&[(2, event("a", 2, "first")), (3, event("b", 3, "second"))])
            .unwrap();
        store.force_checkpoint().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let index = checkpoint(&path);
        assert_eq!(
            index["itemLocators"].get("tail").is_some(),
            tail == complete_tail
        );
        for id in ["a", "b"] {
            let locator = &index["itemLocators"][id];
            let offset = locator["offset"].as_u64().unwrap() as usize;
            let length = locator["lineLength"].as_u64().unwrap() as usize;
            assert_eq!(
                bytes.get(offset.saturating_sub(1)),
                Some(&b'\n'),
                "locator starts inside a record"
            );
            let record: AcpTimelinePatch =
                serde_json::from_slice(&bytes[offset..offset + length]).unwrap();
            assert_eq!(record.item.id, id);
        }
    }
}

#[test]
fn compaction_repairs_a_locator_before_replacing_the_history() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    store
        .upsert(1, &metric_follow_up_event("prompt", 1, "turn"))
        .unwrap();
    store.upsert(2, &event("other", 2, "other")).unwrap();
    store.force_checkpoint().unwrap();
    let mut damaged = checkpoint(&path);
    for key in ["offset", "lineLength"] {
        damaged["itemLocators"]["prompt"][key] = damaged["itemLocators"]["other"][key].clone();
    }
    crate::storage::write_json(&timeline_index_path(&path), &damaged).unwrap();
    store.policy.max_size_bytes = 0;
    assert!(store.compact_if_needed().unwrap());
    assert_eq!(
        store.generation(),
        damaged["generation"].as_u64().unwrap() + 1
    );
    let items = load_timeline_items(&path).unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["prompt", "other"]
    );
}

#[test]
fn invalid_canonical_record_leaves_the_history_and_checkpoint_intact() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    store
        .upsert(1, &metric_follow_up_event("prompt", 1, "turn"))
        .unwrap();
    store
        .upsert(2, &event("other", 2, &"x".repeat(8192)))
        .unwrap();
    store.force_checkpoint().unwrap();
    let checkpoint_bytes = std::fs::read(timeline_index_path(&path)).unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] = b'?';
    std::fs::write(&path, &bytes).unwrap();

    assert_eq!(
        read_indexed_prompt_anchor_events(&path)
            .unwrap_err()
            .to_string(),
        "acp.timeline-record-corrupt"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        std::fs::read(timeline_index_path(&path)).unwrap(),
        checkpoint_bytes
    );
}

#[test]
fn settlement_location_follows_the_repaired_tail() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    let mut prompt = metric_follow_up_event("prompt", 1, "turn");
    prompt.status = Some("processing".into());
    store.upsert(1, &prompt).unwrap();
    store.force_checkpoint().unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"partial")
        .unwrap();

    assert_eq!(
        settle_timeline_item_status(
            &path,
            "prompt",
            Some(1),
            "processing",
            "cancelled",
            "2Z".into()
        )
        .unwrap(),
        TimelineSettleOutcome::Applied
    );
    let index = checkpoint(&path);
    let offset = index["itemLocators"]["prompt"]["offset"].as_u64().unwrap() as usize;
    assert_eq!(std::fs::read(&path).unwrap()[offset - 1], b'\n');
    assert_eq!(
        read_indexed_timeline_item(&path, "prompt")
            .unwrap()
            .unwrap()
            .event
            .status
            .as_deref(),
        Some("cancelled")
    );
}

#[test]
fn prompt_read_repairs_a_matching_checkpoint_and_survives_a_resident_writer() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    store
        .upsert(1, &metric_follow_up_event("prompt", 1, "turn"))
        .unwrap();
    store.upsert(2, &event("tool-output", 2, "other")).unwrap();
    store.force_checkpoint().unwrap();
    let original = checkpoint(&path);
    let mut damaged = original.clone();
    damaged["itemLocators"]["prompt"]["offset"] = json!(1);
    crate::storage::write_json(&timeline_index_path(&path), &damaged).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let mut resident = TimelineStore::open(path.clone(), Default::default()).unwrap();
    read_indexed_timeline_item(&path, "tool-output").unwrap(); // Warm the read cache from the bad checkpoint.

    let anchors = read_indexed_prompt_anchor_events(&path).unwrap();
    assert_eq!(
        anchors.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["prompt"]
    );
    assert_eq!(
        read_indexed_timeline_item(&path, "prompt")
            .unwrap()
            .unwrap()
            .event
            .id,
        "prompt"
    );
    resident.force_checkpoint().unwrap();
    let repaired = checkpoint(&path);
    assert_eq!(
        repaired["itemLocators"]["prompt"],
        original["itemLocators"]["prompt"]
    );
    assert_eq!(repaired["generation"], original["generation"]);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(read_indexed_prompt_anchor_events(&path).unwrap().len(), 1);
}

#[test]
fn a_parseable_locator_must_match_both_identity_and_revision() {
    for wrong_item in [false, true] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
        store
            .upsert(1, &metric_follow_up_event("prompt", 1, "turn"))
            .unwrap();
        store.upsert(2, &event("unrelated", 2, "other")).unwrap();
        store.force_checkpoint().unwrap();
        let first = checkpoint(&path);
        let mut updated = metric_follow_up_event("prompt", 3, "turn");
        updated.content = Some("latest".into());
        store.upsert(3, &updated).unwrap();
        store.force_checkpoint().unwrap();
        let mut damaged = checkpoint(&path);
        let wrong = &first["itemLocators"][if wrong_item { "unrelated" } else { "prompt" }];
        for key in ["offset", "lineLength"] {
            damaged["itemLocators"]["prompt"][key] = wrong[key].clone();
        }
        crate::storage::write_json(&timeline_index_path(&path), &damaged).unwrap();

        let item = read_indexed_timeline_item(&path, "prompt")
            .unwrap()
            .unwrap();
        assert_eq!(item.event.id, "prompt");
        assert_eq!(item.event.content.as_deref(), Some("latest"));
        assert_eq!(item.revision, 3);
    }
}

#[test]
#[ignore = "set GOLD_BAND_TIMELINE_FIXTURE to a captured timeline with its matching index"]
fn captured_checkpoint_recovers_prompt_history_on_a_copy() {
    let source = Utf8PathBuf::from(std::env::var("GOLD_BAND_TIMELINE_FIXTURE").unwrap());
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    std::fs::copy(&source, &path).unwrap();
    std::fs::copy(timeline_index_path(&source), timeline_index_path(&path)).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let before = checkpoint(&path);
    let started = Instant::now();
    let anchors = read_indexed_prompt_anchor_events(&path).unwrap();
    let first_read = started.elapsed();
    let after = checkpoint(&path);
    assert_eq!(after["generation"], before["generation"]);
    assert_eq!(after["coveredRevision"], before["coveredRevision"]);
    let locators = after["itemLocators"].as_object().unwrap();
    assert_eq!(
        anchors.len(),
        locators
            .values()
            .filter(|l| l["goldBandPrompt"] == true)
            .count()
    );
    assert_eq!(
        locators.len(),
        before["itemLocators"].as_object().unwrap().len()
    );
    for (id, locator) in locators {
        let offset = locator["offset"].as_u64().unwrap() as usize;
        let length = locator["lineLength"].as_u64().unwrap() as usize;
        let line = std::str::from_utf8(&bytes[offset..offset + length]).unwrap();
        let (revision, item, _) = super::super::parse_timeline_record(line).unwrap();
        assert_eq!(item.id, *id);
        assert_eq!(revision, locator["revision"].as_u64().unwrap());
    }
    let reopened = read_indexed_runtime_restore(&path).unwrap();
    assert_eq!(reopened.restore_mode, TimelineRestoreMode::IndexHit);
    let page_size = crate::config::DEFAULT_ACP_CHAT_EVENT_PAGE_SIZE;
    let page = read_indexed_timeline_page(&path, None, None, None, page_size).unwrap();
    assert_eq!(page.processed_tail_records, 0);
    assert_eq!(
        page.loaded_semantic_blocks,
        page.total_semantic_blocks.min(page_size)
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    let seq = page.covered_revision + 1;
    let mut question = event("test-follow-up-question", seq, "Continue?");
    question.kind = "elicitationRequest".into();
    question.status = Some("pending".into());
    store.upsert(seq, &question).unwrap();
    let pending = super::super::read_indexed_pending_elicitation(&path, &question.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        super::super::append_elicitation_response_item(
            &path,
            &question.id,
            Some(pending.revision),
            &question.id,
            "accept",
            None,
            format!("{}Z", seq + 1)
        )
        .unwrap(),
        TimelineSettleOutcome::Applied
    );
    assert!(
        super::super::read_indexed_pending_elicitation(&path, &question.id)
            .unwrap()
            .is_none()
    );
    eprintln!(
        "{} prompt anchors, {} verified locators, first read {first_read:?}, reopened with {} locator reads",
        anchors.len(),
        locators.len(),
        reopened.locator_reads
    );
}
