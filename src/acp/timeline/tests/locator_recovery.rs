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
fn review_corrupt_row_preserves_verified_page() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    append_revisions(&path, [(1, event("good", 1, "hello"))]);
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    store.force_checkpoint().unwrap();
    let before = std::fs::read(timeline_index_path(&path)).unwrap();
    let offset = std::fs::metadata(&path).unwrap().len();
    append_bytes(&path, b"{\"unexpected\":\"not a timeline event\"}\n");
    let bytes = std::fs::read(&path).unwrap();
    let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    assert_eq!(page.events[0].id, "good");
    assert_eq!(page.total_semantic_blocks, 1);
    assert_eq!(
        serde_json::to_value(page.diagnostic.unwrap()).unwrap(),
        json!({
            "code": "acp.timeline-record-corrupt", "offset": offset, "count": 1,
        })
    );
    assert_eq!(std::fs::read(timeline_index_path(&path)).unwrap(), before);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    append_revisions(&path, [(3, event("after", 3, "after the damaged row"))]);
    append_bytes(&path, b"\xff\n");
    let bytes = std::fs::read(&path).unwrap();
    for cold in [false, true] {
        if cold {
            std::fs::remove_file(timeline_index_path(&path)).unwrap();
        }
        let page = read_indexed_timeline_page(&path, None, None, None, 2).unwrap();
        assert_eq!(
            page.events
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["good", "after"]
        );
        assert_eq!((page.covered_revision, page.newest_revision), (1, Some(3)));
        let diagnostic = page.diagnostic.unwrap();
        assert_eq!((diagnostic.offset, diagnostic.count), (offset, 2));
        assert!(!super::super::timeline_has_agent_launches(&path).unwrap());
        assert_eq!(
            read_indexed_timeline_projection(&path)
                .unwrap()
                .execution_event_count,
            2
        );
        assert_eq!(
            store
                .upsert(4, &event("new", 4, "new"))
                .unwrap_err()
                .to_string(),
            "acp.timeline-record-corrupt"
        );
        store.policy.max_size_bytes = 0;
        assert_eq!(
            store.compact_if_needed().unwrap_err().to_string(),
            "acp.timeline-record-corrupt"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        if cold {
            assert!(!timeline_index_path(&path).exists());
        } else {
            assert_eq!(std::fs::read(timeline_index_path(&path)).unwrap(), before);
        }
    }
}

#[test]
fn corrupt_history_does_not_project_actions_past_the_gap() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut permission = event("permission", 1, "");
    permission.kind = "permissionRequest".into();
    permission.raw = Some(json!({"requestId":"request"}));
    permission.status = Some("selected".into());
    append_revisions(&path, [(100, permission.clone())]);
    let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    store.force_checkpoint().unwrap();
    let offset = std::fs::metadata(&path).unwrap().len();
    append_bytes(&path, b"{\"unexpected\":true}\n");

    permission.ended_seq = Some(102);
    permission.status = Some("pending".into());
    let mut elicitation = event("elicitation", 103, "");
    elicitation.kind = "elicitationRequest".into();
    elicitation.status = Some("pending".into());
    let mut commands = event("commands", 104, "");
    commands.raw = Some(json!({
        "sessionUpdate":"available_commands_update", "availableCommands":[{"name":"after-gap"}]
    }));
    let mut launch = event("launch", 105, "");
    launch.kind = "toolCall".into();
    launch.tool_call_id = Some("agent".into());
    launch.raw = Some(json!({
        "_meta":{"goldBandConversation":{
            "branchId":"root", "launchedAgentExecutionId":"run", "toolName":"Agent"
        }},
        "rawInput":{"description":"agent"}
    }));
    append_revisions(
        &path,
        [
            (102, permission),
            (103, elicitation),
            (104, commands),
            (105, launch),
            (106, event("after-gap", 106, "readable text")),
        ],
    );

    for cold in [false, true] {
        if cold {
            std::fs::remove_file(timeline_index_path(&path)).unwrap();
        }
        let page = read_indexed_timeline_page(&path, None, None, None, 10).unwrap();
        assert_eq!(page.covered_revision, 100);
        assert_eq!(page.diagnostic.unwrap().offset, offset);
        assert!(page.events.iter().any(|item| item.id == "after-gap"));
        assert_eq!(
            (
                page.pending_permissions.len(),
                page.pending_elicitations.len(),
                page.available_commands.unwrap_or_default().len(),
                super::super::timeline_has_agent_launches(&path).unwrap(),
                read_indexed_timeline_projection(&path)
                    .unwrap()
                    .agent_launches
                    .len(),
            ),
            (0, 0, 0, false, 0),
            "permissions, elicitations, commands and agent launches crossed the gap (cold={cold})"
        );
        assert!(
            super::super::read_indexed_pending_permission(&path, "request")
                .unwrap()
                .is_none()
        );
        assert!(
            super::super::read_indexed_pending_elicitation(&path, "elicitation")
                .unwrap()
                .is_none()
        );
        let trusted = read_indexed_permission_request_by_request_id(&path, "request")
            .unwrap()
            .unwrap();
        assert_eq!(
            (trusted.revision, trusted.event.status.as_deref()),
            (100, Some("selected"))
        );
    }
}

#[test]
fn corrupt_history_preserves_actions_and_lifecycle_from_the_verified_prefix() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut permission = event("permission", 1, "");
    permission.kind = "permissionRequest".into();
    permission.raw = Some(json!({"requestId":"request"}));
    permission.status = Some("pending".into());
    let mut question = event("question", 2, "");
    question.kind = "elicitationRequest".into();
    question.status = Some("pending".into());
    let mut commands = event("commands", 3, "");
    commands.raw = Some(json!({
        "sessionUpdate":"available_commands_update", "availableCommands":[{"name":"prefix"}]
    }));
    let mut launch = event("launch", 4, "");
    launch.kind = "toolCall".into();
    launch.tool_call_id = Some("agent".into());
    launch.status = Some("pending".into());
    launch.raw = Some(json!({"_meta":{"goldBandConversation":{"launchedAgentExecutionId":"run"}}}));
    let mut prompt = metric_follow_up_event("prompt", 5, "turn");
    prompt.status = Some("processing".into());
    let mut state = event("state", 6, "");
    state.kind = "agentState".into();
    state.status = Some("running".into());
    append_revisions(
        &path,
        [
            (1, permission.clone()),
            (2, question),
            (3, commands.clone()),
            (4, launch.clone()),
            (5, prompt.clone()),
            (6, state.clone()),
        ],
    );
    TimelineStore::open(path.clone(), Default::default())
        .unwrap()
        .force_checkpoint()
        .unwrap();
    append_bytes(&path, b"bad\n");
    permission.status = Some("selected".into());
    permission.ended_seq = Some(7);
    let mut answer = event("question-response", 8, "");
    answer.kind = "elicitationResponse".into();
    answer.raw = Some(json!({"elicitationId":"question"}));
    commands.raw.as_mut().unwrap()["availableCommands"] = json!([]);
    // This late replay also falls below the verified revision watermark.
    commands.ended_seq = Some(5);
    launch.status = Some("failed".into());
    launch.ended_seq = Some(10);
    prompt.status = Some("completed".into());
    prompt.ended_seq = Some(11);
    state.status = Some("completed".into());
    state.ended_seq = Some(12);
    let mut result = event("result", 13, "done");
    result.raw = Some(json!({"source":"agentBranchResult"}));
    let stop = crate::acp::events::background_cancel_marker_event(14, Some("session-1".into()));
    append_revisions(
        &path,
        [
            (7, permission),
            (8, answer),
            (5, commands),
            (10, launch),
            (11, prompt),
            (12, state),
            (13, result),
            (14, stop),
        ],
    );

    for cold in [false, true] {
        if cold {
            std::fs::remove_file(timeline_index_path(&path)).unwrap();
        }
        let page = read_indexed_timeline_page(&path, None, None, None, 10).unwrap();
        assert_eq!(page.covered_revision, 6);
        assert_eq!(page.pending_permissions.len(), 1);
        assert_eq!(page.pending_permissions[0].id, "permission");
        assert_eq!(page.pending_elicitations.len(), 1);
        assert_eq!(page.pending_elicitations[0].id, "question");
        assert_eq!(
            page.available_commands,
            Some(vec![json!({"name":"prefix"})])
        );
        let pending = super::super::read_indexed_pending_permission(&path, "request")
            .unwrap()
            .unwrap();
        assert_eq!(
            (pending.revision, pending.event.status.as_deref()),
            (1, Some("pending"))
        );
        let pending = super::super::read_indexed_pending_elicitation(&path, "question")
            .unwrap()
            .unwrap();
        assert_eq!(
            (pending.revision, pending.event.status.as_deref()),
            (2, Some("pending"))
        );
        let projection = read_indexed_timeline_projection(&path).unwrap();
        assert!(projection.has_pending_interaction);
        assert!(super::super::timeline_has_agent_launches(&path).unwrap());
        assert_eq!(projection.agent_launches.len(), 1);
        assert_eq!(
            projection.agent_launches[0].status.as_deref(),
            Some("pending")
        );
        let state = projection.latest_agent_state.unwrap();
        assert_eq!((state.seq, state.status.as_str()), (6, "running"));
        assert_eq!(projection.prompt_turns.len(), 1);
        assert_eq!(projection.prompt_turns[0].terminal_seq, None);
        assert!(!projection.has_completion_evidence);
        assert_eq!(projection.latest_background_cancel, None);
    }
}

#[test]
fn corrupt_history_freezes_pending_visibility_when_a_replayed_turn_is_reclassified() {
    for (prefix, suffix, pending_before_gap) in [("other", "same", true), ("same", "other", false)]
    {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let mut local = metric_follow_up_event("prompt", 1, "turn");
        local.content = Some(prefix.into());
        let mut echo = event("echo", 2, "same");
        echo.kind = "userTextDelta".into();
        echo.raw = Some(
            json!({"source":"providerHistory","historyProvider":"provider","historyTurnIndex":0}),
        );
        let mut permission = event("permission", 3, "");
        permission.kind = "permissionRequest".into();
        permission.status = Some("pending".into());
        permission.raw = echo.raw.clone();
        append_revisions(&path, [(1, local.clone()), (2, echo), (3, permission)]);
        let before = read_indexed_timeline_page(&path, None, None, None, 5).unwrap();
        assert_eq!(
            before.pending_permissions.len(),
            usize::from(pending_before_gap)
        );
        append_bytes(&path, b"bad\n");
        local.content = Some(suffix.into());
        append_revisions(&path, [(4, local)]);
        for cold in [false, true] {
            if cold {
                std::fs::remove_file(timeline_index_path(&path)).unwrap();
            }
            let page = read_indexed_timeline_page(&path, None, None, None, 5).unwrap();
            assert_eq!(page.covered_revision, 3);
            assert_eq!(
                page.events.iter().any(|event| event.id == "echo"),
                !pending_before_gap
            );
            assert_eq!(
                page.pending_permissions.len(),
                usize::from(pending_before_gap)
            );
            let pending = super::super::read_indexed_pending_permission(&path, "permission")
                .unwrap()
                .is_some();
            let attention = read_indexed_timeline_projection(&path)
                .unwrap()
                .has_pending_interaction;
            assert_eq!(
                (pending, attention),
                (pending_before_gap, pending_before_gap)
            );
            if pending_before_gap {
                assert_eq!(page.pending_permissions[0].id, "permission");
            }
        }
    }
}

#[test]
fn review_equal_start_replay_preserves_local_body_and_latest_revision() {
    for warm in [true, false] {
        let dir = tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
        let mut local = event("shared", 1, "local");
        local.raw = None;
        append_revisions(&path, [(100, local.clone())]);
        if warm {
            assert_eq!(
                read_indexed_timeline_item(&path, "shared")
                    .unwrap()
                    .unwrap()
                    .revision,
                100
            );
        }
        append_revisions(&path, [(200, event("shared", 1, "provider replay"))]);
        assert_eq!(
            load_timeline_items(&path).unwrap()[0].content,
            local.content
        );
        let indexed = read_indexed_timeline_item(&path, "shared")
            .unwrap()
            .unwrap();
        assert_eq!(indexed.revision, 200);
        assert_eq!(indexed.event.content, local.content);
        let page = read_indexed_timeline_page(&path, None, None, Some(100), 1).unwrap();
        assert_eq!(page.newest_revision, Some(200));
        assert_eq!(page.events[0].content, local.content);
        let mut store = TimelineStore::open(path.clone(), Default::default()).unwrap();
        store.policy.max_size_bytes = 0;
        assert!(store.compact_if_needed().unwrap());
        assert_eq!(
            load_timeline_items(&path).unwrap()[0].content,
            local.content
        );
    }
}

#[test]
fn review_legacy_provider_turn_uses_no_page_slots() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut local = metric_follow_up_event("prompt", 1, "turn");
    local.content = Some("hello".into());
    let mut replay = event("echo", 2, "hello");
    replay.kind = "userTextDelta".into();
    replay.raw =
        Some(json!({"source":"providerHistory","historyProvider":"provider","historyTurnIndex":0}));
    let mut answer = event("answer", 3, "replayed answer");
    answer.raw = replay.raw.clone();
    append_revisions(&path, [(1, local), (2, replay), (3, answer)]);
    let full = load_timeline_items(&path).unwrap();
    assert_eq!(
        full.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["prompt"]
    );
    let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    let original_generation = page.generation;
    assert_eq!(original_generation, 1);
    assert_eq!(
        read_indexed_timeline_item(&path, "prompt")
            .unwrap()
            .unwrap()
            .generation,
        original_generation
    );
    assert_eq!(page.total_semantic_blocks, 1);
    assert_eq!(page.events[0].id, full[0].id);
    assert!(!page.has_older);
    assert!(
        read_indexed_timeline_page(&path, None, None, Some(1), 1)
            .unwrap()
            .events
            .is_empty()
    );

    // A new local prompt revision can unmatch the historical turn; its original
    // rows must still exist. Placed and other-session prompts remain independent.
    let mut edited = full[0].clone();
    edited.content = Some("different".into());
    append_revisions(&path, [(4, edited.clone())]);
    let delta = read_indexed_timeline_page(&path, None, None, Some(3), 5).unwrap();
    assert_eq!(
        delta.generation,
        original_generation + 1,
        "an old cursor misses the newly visible rows"
    );
    assert_eq!(
        read_indexed_timeline_item(&path, "prompt")
            .unwrap()
            .unwrap()
            .generation,
        delta.generation
    );
    assert_eq!(
        read_indexed_timeline_page(&path, None, None, None, 1)
            .unwrap()
            .total_semantic_blocks,
        3
    );
    edited.content = Some("hello".into());
    let mut external = event("placed", 5, "hello");
    external.kind = "userTextDelta".into();
    external.raw = Some(
        json!({"source":"providerHistory","historyProvider":"provider","historyTurnIndex":1,"historyPlacement":{"version":1}}),
    );
    let mut other = external.clone();
    other.id = "different-session".into();
    other.seq = 6;
    other.started_seq = Some(6);
    other.ended_seq = Some(6);
    other.session_id = Some("another session".into());
    other
        .raw
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("historyPlacement");
    append_revisions(&path, [(5, edited.clone()), (6, external), (7, other)]);
    let page = read_indexed_timeline_page(&path, None, None, None, 5).unwrap();
    assert_eq!(
        page.generation,
        delta.generation + 1,
        "old windows must drop the hidden rows"
    );
    assert_eq!(
        read_indexed_timeline_page(&path, None, None, Some(7), 1)
            .unwrap()
            .generation,
        page.generation
    );
    assert_eq!(page.total_semantic_blocks, 3);
    assert_eq!(
        page.events.iter().map(|e| &e.id).collect::<Vec<_>>(),
        load_timeline_items(&path)
            .unwrap()
            .iter()
            .map(|e| &e.id)
            .collect::<Vec<_>>()
    );

    // A bounded-tail fallback must compare with the already published window.
    edited.content = Some("different".into());
    append_revisions(&path, [(8, edited.clone())]);
    append_revisions(
        &path,
        (9..9 + super::super::DEFAULT_TIMELINE_TAIL_REPLAY_LIMIT as u64)
            .map(|n| (n, event(&format!("note-{n}"), n, "note"))),
    );
    let rebuilt = read_indexed_timeline_page(&path, None, None, Some(7), 1).unwrap();
    assert_eq!(rebuilt.generation, page.generation + 1);

    // An existing writer must observe a reader's checkpoint and publish the
    // same generation. An unrelated write must never invalidate the window.
    let good_offset = checkpoint(&path)["itemLocators"]["note-9"]["offset"].clone();
    let mut damaged = checkpoint(&path);
    damaged["itemLocators"]["note-9"]["offset"] = json!(1);
    crate::storage::write_json(&timeline_index_path(&path), &damaged).unwrap();
    let mut writer = TimelineStore::open(path.clone(), Default::default()).unwrap();
    read_indexed_timeline_page(&path, Some(10), None, None, 1).unwrap();
    assert_eq!(
        checkpoint(&path)["itemLocators"]["note-9"]["offset"],
        good_offset
    );
    edited.content = Some("hello".into());
    writer.upsert(400, &edited).unwrap();
    assert_eq!(
        checkpoint(&path)["itemLocators"]["note-9"]["offset"],
        good_offset,
        "an early visibility checkpoint must retain the reader's locator repair"
    );
    let hidden = read_indexed_timeline_page(&path, None, None, Some(300), 1).unwrap();
    assert_eq!(hidden.generation, rebuilt.generation + 1);
    assert_eq!(writer.generation(), hidden.generation);
    writer
        .upsert(401, &event("answer-401", 401, "normal"))
        .unwrap();
    writer.force_checkpoint().unwrap();
    assert_eq!(writer.generation(), hidden.generation);
    assert_eq!(
        read_indexed_timeline_page(&path, None, None, None, 1)
            .unwrap()
            .generation,
        hidden.generation
    );
    edited.content = Some("different".into());
    writer.upsert(402, &edited).unwrap();
    writer.force_checkpoint().unwrap();
    assert_eq!(writer.generation(), hidden.generation + 1);
}

#[test]
fn degraded_page_recovers_a_bad_checkpoint_locator_without_publishing_over_damage() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    append_revisions(&path, [(1, event("good", 1, "good"))]);
    TimelineStore::open(path.clone(), Default::default()).unwrap();
    let mut index = checkpoint(&path);
    index["itemLocators"]["good"]["offset"] = json!(1);
    crate::storage::write_json(&timeline_index_path(&path), &index).unwrap();
    let before = std::fs::read(timeline_index_path(&path)).unwrap();
    append_bytes(&path, b"wrong\n");
    let page = read_indexed_timeline_page(&path, None, None, None, 5).unwrap();
    assert_eq!(page.events[0].id, "good");
    assert_eq!(page.diagnostic.unwrap().count, 1);
    assert_eq!(std::fs::read(timeline_index_path(&path)).unwrap(), before);
}

#[test]
fn review_invalid_patch_revision_cannot_reopen_a_permission() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut permission = event("perm", 1, "");
    permission.kind = "permissionRequest".into();
    permission.raw = Some(json!({"requestId":"request"}));
    permission.status = Some("selected".into());
    append_revisions(&path, [(100, permission.clone())]);
    permission.status = Some("pending".into());
    permission.ended_seq = Some(201);
    crate::storage::append_jsonl(&path, &json!({
        "patchType":"timelinePatch", "itemId":"perm", "op":"upsert", "revision":null, "item":permission
    })).unwrap();
    let pending = super::super::read_indexed_pending_permission(&path, "request").unwrap();
    assert!(
        pending.is_none(),
        "invalid revision reopened the settled request: {pending:?}"
    );
    let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    assert_eq!(page.covered_revision, 100);
    assert!(page.pending_permissions.is_empty());
    assert_eq!(page.diagnostic.unwrap().count, 1);
    let selected = read_indexed_permission_request_by_request_id(&path, "request")
        .unwrap()
        .unwrap();
    assert_eq!(
        (selected.revision, selected.event.status.as_deref()),
        (100, Some("selected"))
    );
    assert_eq!(crate::acp::events::latest_timeline_source_seq(&path), 100);
    assert_eq!(
        load_timeline_items(&path).unwrap()[0].status.as_deref(),
        Some("selected")
    );
}

#[test]
fn v13_checkpoint_with_the_wrong_body_is_rebuilt_before_use() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut local = event("shared", 1, "local");
    local.raw = None;
    append_revisions(
        &path,
        [(100, local), (200, event("shared", 1, "provider replay"))],
    );
    let store = TimelineStore::open(path.clone(), Default::default()).unwrap();
    let mut old = checkpoint(&path);
    old["formatVersion"] = json!(13);
    old["itemLocators"]["shared"]
        .as_object_mut()
        .unwrap()
        .remove("replayPlacement");
    crate::storage::write_json(&timeline_index_path(&path), &old).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let page = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    assert_eq!(page.generation, store.generation() + 1);
    assert_eq!(page.newest_revision, Some(200));
    assert_eq!(page.events[0].content.as_deref(), Some("local"));
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap().restore_mode,
        TimelineRestoreMode::IndexHit
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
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

fn store_with_corrupt_superseded_record(path: &camino::Utf8Path) -> (TimelineStore, Vec<u8>, u64) {
    let mut store = store_with_prompt_revisions(path);
    store
        .upsert(201, &event("other", 201, &"x".repeat(8192)))
        .unwrap();
    store.force_checkpoint().unwrap();
    let index = checkpoint(path);
    let mut bytes = std::fs::read(path).unwrap();
    let corrupt_offset = bytes.iter().position(|&byte| byte == b'\n').unwrap() + 1;
    bytes[corrupt_offset] = b'?';
    std::fs::write(path, &bytes).unwrap();
    let covered_offset = index["coveredOffset"].as_u64().unwrap();
    assert_eq!(covered_offset, bytes.len() as u64);
    assert_eq!(
        super::super::timeline_prefix_fingerprint(path, covered_offset).unwrap(),
        index["coveredPrefixFingerprint"].as_u64().unwrap()
    );
    store.policy.max_size_bytes = 0;
    (store, bytes, corrupt_offset as u64)
}

#[test]
fn compaction_preserves_a_corrupt_superseded_record_and_its_checkpoint() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let (mut store, bytes, corrupt_offset) = store_with_corrupt_superseded_record(&path);
    let index_path = timeline_index_path(&path);
    let index_bytes = std::fs::read(&index_path).unwrap();
    let error = store.compact_if_needed().unwrap_err();
    let diagnostic = error
        .downcast_ref::<super::super::TimelineRecordCorruption>()
        .unwrap();
    assert_eq!((diagnostic.offset, diagnostic.count), (corrupt_offset, 1));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::read(index_path).unwrap(), index_bytes);
}

#[test]
fn compaction_preserves_the_append_outcome_when_journal_validation_refuses_to_rewrite() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let (mut store, original, _) = store_with_corrupt_superseded_record(&path);
    let generation = store.generation();
    let index_path = timeline_index_path(&path);
    let index_bytes = std::fs::read(&index_path).unwrap();

    let next = event("next", 202, "next");
    assert_eq!(
        store.upsert(202, &next).unwrap(),
        TimelineUpsertOutcome::Appended
    );
    assert_eq!(
        store.durable_watermark_for_item_id("next"),
        Some((generation, 202))
    );
    assert!(store.take_last_compaction_elapsed().is_none());
    let bytes = std::fs::read(&path).unwrap();
    let appended: AcpTimelinePatch =
        serde_json::from_slice(bytes.strip_prefix(&original[..]).unwrap()).unwrap();
    assert_eq!(
        (appended.item_id.as_str(), appended.revision),
        (next.id.as_str(), 202)
    );
    assert_eq!(std::fs::read(index_path).unwrap(), index_bytes);
}

#[test]
fn compaction_preserves_an_interrupted_tail_but_accepts_a_complete_unterminated_row() {
    let dir = tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.timeline.jsonl")).unwrap();
    let mut store = store_with_prompt_revisions(&path);
    let row = serde_json::to_vec(&json!({"item": event("last", 201, "tail")})).unwrap();
    let split = row.len() / 2;
    append_bytes(&path, &row[..split]);
    let interrupted = std::fs::read(&path).unwrap();
    let index_path = timeline_index_path(&path);
    let index_bytes = std::fs::read(&index_path).unwrap();
    store.policy.max_size_bytes = 0;

    assert!(!store.compact_if_needed().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), interrupted);
    assert_eq!(std::fs::read(index_path).unwrap(), index_bytes);

    append_bytes(&path, &row[split..]);
    assert!(store.compact_if_needed().unwrap());
    assert_eq!(
        store.read_item("last").unwrap().unwrap().content.as_deref(),
        Some("tail")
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
    let upgraded = before["formatVersion"] != TIMELINE_INDEX_FORMAT_VERSION;
    assert_eq!(
        after["generation"],
        before["generation"].as_u64().unwrap() + u64::from(upgraded)
    );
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
