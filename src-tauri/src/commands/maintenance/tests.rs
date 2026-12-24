use super::*;
use crate::view_models_conversation::tests::{
    write_conversation_assets_fixture, write_dynamic_lifecycle_fixture,
    write_sidebar_conversation_metadata_fixture,
};
use gold_band::acp::events::{self, AcpLifecycleOwner, AcpPromptSubmission};
use gold_band::acp::prompt_queue;
use gold_band::storage::{read_json, write_json};
use serde_json::{Value, json};
use std::{fs, io::Write};

fn project() -> (tempfile::TempDir, App, Value, Utf8PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(Utf8PathBuf::from_path_buf(tmp.path().join("repo")).unwrap());
    fs::create_dir_all(&app.paths.repo_root).unwrap();
    app.paths.provision_project_manifest().unwrap();
    write_conversation_assets_fixture(&app);
    write_sidebar_conversation_metadata_fixture(&app, "task-046", "direct", "2026-08-07T00:00:00Z");
    let target = json!({
        "projectId": app.paths.project_id, "taskId": "task-046", "taskUuid": "task-046-fixture-uuid",
        "runId": "run-060", "roundId": "round-001", "nodeId": "测试", "attemptId": "attempt-002",
        "branchId": "root",
    });
    let run = app.paths.run_file("task-046", "run-060");
    let mut state: Value = read_json(&run).unwrap();
    state["task_uuid"] = target["taskUuid"].clone();
    write_json(&run, &state).unwrap();
    let dir = app
        .paths
        .attempt_dir("task-046", "run-060", "round-001", "测试", "attempt-002");
    (tmp, app, target, dir)
}

fn entered(app: &App, input: Value) -> CommandResult<ReentryResult> {
    reenter_inner(app, &serde_json::from_value(input).unwrap())
}

fn admit(dir: &camino::Utf8Path) -> AcpLifecycleOwner {
    admit_with_id(dir, "follow-up")
}

fn admit_with_id(dir: &camino::Utf8Path, id: &str) -> AcpLifecycleOwner {
    let submission = AcpPromptSubmission {
        turn_id: id.into(),
        operation_id: format!("submit-{id}"),
        adapter_id: "fixture".into(),
        adapter_display_name: "test".into(),
        cwd: dir.to_string(),
        input: "fixture".to_owned().into(),
        attachment_paths: vec![],
        admitted_at: "2026-08-07T00:01:00Z".into(),
    };
    let header = events::begin_session_turn(&dir.join("acp.snapshot.json"), &submission)
        .unwrap()
        .into_header();
    AcpLifecycleOwner {
        turn_id: submission.turn_id,
        operation_id: submission.operation_id,
        revision: header.revision,
    }
}

#[test]
fn manual_check_maintenance_error_survives_desktop_and_im_bridges() {
    for cause in [
        MaintenanceError::HistoryOnly,
        MaintenanceError::MaintenancePending,
        MaintenanceError::IoFailed,
    ] {
        let shared = InterventionError::from_command_error(cause.code(), Value::Null);
        let desktop = intervention_command_error(shared);
        assert_eq!(desktop.code, cause.code());
        let im = InterventionError::from_command_error(desktop.code, desktop.params);
        assert_eq!(im.details["commandCode"], cause.code());
    }
}

#[test]
fn reentry_recovers_only_abandoned_edits_without_resending() {
    let (_tmp, app, target, dir) = project();
    let item = prompt_queue::enqueue_prompt(&dir, "draft".to_owned(), vec![]).unwrap();
    let (_, active) = prompt_queue::read_queued_prompt(&dir, &item.id).unwrap();
    assert!(!entered(&app, target.clone()).unwrap().changed);
    assert_eq!(
        prompt_queue::read_prompt_queue_snapshot(&dir).unwrap(),
        active
    );
    prompt_queue::release_queued_prompt_edit(&dir, &item.id, active.revision).unwrap();
    let mut abandoned = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    abandoned.items[0].state = prompt_queue::QueuedPromptState::Editing;
    abandoned.revision += 1;
    write_json(&prompt_queue::queue_path(&dir), &abandoned).unwrap();
    let result = entered(&app, target.clone()).unwrap();
    assert!(
        result.changed,
        "idle reentry must reconcile a stranded edit"
    );
    let response = serde_json::to_value(result.lifecycle.unwrap()).unwrap();
    assert_eq!(response["promptQueue"]["items"][0]["state"], "queued");
    let restored = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    assert_eq!(restored.items, vec![item]);
    assert_eq!(restored.revision, abandoned.revision + 1);
    assert!(restored.auto_dispatch_suspended);
    assert!(!entered(&app, target).unwrap().changed);
}

#[tokio::test(start_paused = true)]
async fn reentry_expires_an_edit_even_if_its_runtime_is_gone() {
    let (_tmp, app, target, dir) = project();
    let item = prompt_queue::enqueue_prompt(&dir, "handoff".to_owned(), vec![]).unwrap();
    // The synchronous library caller has no running Tokio timer.
    std::thread::scope(|scope| {
        scope.spawn(|| prompt_queue::read_queued_prompt(&dir, &item.id).unwrap());
    });
    assert!(!entered(&app, target.clone()).unwrap().changed);
    tokio::time::advance(std::time::Duration::from_secs(121)).await;
    assert!(entered(&app, target).unwrap().changed);
    let restored = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    assert_eq!(restored.items, vec![item]);
    assert!(restored.auto_dispatch_suspended);
}

#[test]
fn reentry_recovers_an_idle_orphan_dispatch_without_resending() {
    let (_tmp, app, target, dir) = project();
    let item = prompt_queue::enqueue_prompt(&dir, "not admitted".to_string(), vec![]).unwrap();
    let path = prompt_queue::queue_path(&dir);
    // Crash just after the claim was published, before turn admission.
    let mut claimed = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    claimed.items[0].state = prompt_queue::QueuedPromptState::Dispatching;
    claimed.revision += 1;
    write_json(&path, &claimed).unwrap();
    let before = fs::read(&path).unwrap();
    let run = app.paths.run_file("task-046", "run-060");
    let run_bytes = fs::read(&run).unwrap();
    assert_eq!(
        prompt_queue::read_prompt_queue_snapshot(&dir).unwrap(),
        claimed
    );
    let writer = AttemptLease::try_write(&dir).unwrap();
    assert!(!entered(&app, target.clone()).unwrap().changed);
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(writer);

    let result = entered(&app, target.clone()).unwrap();
    assert!(
        result.changed,
        "idle reentry must reconcile a stranded dispatch"
    );
    let response = serde_json::to_value(result.lifecycle.unwrap()).unwrap();
    assert_eq!(response["promptQueue"]["items"][0]["state"], "queued");
    assert_eq!(response["promptQueue"]["autoDispatchSuspended"], true);
    let restored = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    assert_eq!(restored.items, vec![item]);
    assert!(restored.auto_dispatch_suspended);
    assert_eq!(restored.revision, claimed.revision + 1);
    assert_eq!(
        prompt_queue::claim_next_for_auto_dispatch(&dir, restored.revision).unwrap(),
        prompt_queue::AutoClaimResult::Suspended,
    );
    assert!(!entered(&app, target).unwrap().changed);
    assert_eq!(
        prompt_queue::read_prompt_queue_snapshot(&dir).unwrap(),
        restored
    );
    assert_eq!(fs::read(&run).unwrap(), run_bytes);
}

#[test]
fn reentry_skips_live_claims_and_unsettled_turns_and_preserves_manual_mode() {
    let (_tmp, app, target, dir) = project();
    let item = prompt_queue::enqueue_prompt(&dir, "manual".to_string(), vec![]).unwrap();
    let claim = prompt_queue::claim_queued_prompt(&dir, &item.id).unwrap();
    let path = prompt_queue::queue_path(&dir);
    let active = fs::read(&path).unwrap();
    assert!(!entered(&app, target.clone()).unwrap().changed);
    assert_eq!(fs::read(&path).unwrap(), active);
    assert!(claim.settle(&dir).unwrap());

    let owner = admit(&dir);
    events::release_session_execution(&dir.join("acp.snapshot.json"), &owner);
    let mut queue = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    queue.items[0].state = prompt_queue::QueuedPromptState::Dispatching;
    queue.dispatch_mode = prompt_queue::DispatchMode::Manual;
    queue.revision += 1;
    write_json(&path, &queue).unwrap();
    assert!(!entered(&app, target.clone()).unwrap().changed);
    assert_eq!(
        prompt_queue::read_prompt_queue_snapshot(&dir).unwrap(),
        queue
    );
    let mut expected = target;
    expected["expected"] = json!(owner);
    assert!(entered(&app, expected).unwrap().changed);
    let restored = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    assert_eq!(restored.items, vec![item]);
    assert_eq!(restored.dispatch_mode, prompt_queue::DispatchMode::Manual);
    assert!(!restored.auto_dispatch_suspended);
}

#[test]
fn reentry_checks_the_prompt_receipt_and_keeps_unverifiable_dispatches() {
    enum Journal {
        Healthy,
        ZeroTail,
        Truncated,
        EarlierPrefix,
    }
    for journal in [
        Journal::Healthy,
        Journal::ZeroTail,
        Journal::Truncated,
        Journal::EarlierPrefix,
    ] {
        let (_tmp, app, target, dir) = project();
        let sent = prompt_queue::enqueue_prompt(&dir, "sent".to_string(), vec![]).unwrap();
        let waiting = prompt_queue::enqueue_prompt(&dir, "waiting".to_string(), vec![]).unwrap();
        let queue_path = prompt_queue::queue_path(&dir);
        let mut queue = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
        queue.items[0].state = prompt_queue::QueuedPromptState::Dispatching;
        queue.revision += 1;
        write_json(&queue_path, &queue).unwrap();
        let log = dir.join("acp.timeline.jsonl");
        let prior = events::user_prompt_event(
            1,
            "session-001".into(),
            "prior".into(),
            Some("prior-prompt".into()),
            false,
            vec![],
        );
        events::append_timeline_patch(&log, prior.id.clone(), prior.seq, &prior).unwrap();
        let prefix = fs::read(&log).unwrap();
        let event = events::user_prompt_event(
            2,
            "session-001".into(),
            sent.content,
            Some(sent.prompt_id.clone()),
            false,
            vec![],
        );
        events::append_timeline_patch(&log, event.id.clone(), event.seq, &event).unwrap();
        assert!(
            gold_band::acp::timeline::read_indexed_accepted_prompt_ids(&log)
                .unwrap()
                .contains(&sent.prompt_id)
        );
        let index = log.with_extension("index.json");
        let checkpoint = fs::read(&index).unwrap();
        match journal {
            Journal::Healthy => {}
            Journal::Truncated => fs::write(&log, []).unwrap(),
            Journal::EarlierPrefix => fs::write(&log, prefix).unwrap(),
            Journal::ZeroTail => fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .unwrap()
                .write_all(&[0; 32])
                .unwrap(),
        }
        let original = fs::read(&log).unwrap();
        let result = entered(&app, target.clone()).unwrap();
        let after = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
        if !matches!(journal, Journal::Healthy) {
            assert!(result.warning.is_some());
            if matches!(journal, Journal::Truncated | Journal::EarlierPrefix) {
                assert_eq!(
                    result.warning.as_deref(),
                    Some(MaintenanceError::InvalidEvidence.code())
                );
                // Browsing a shorter history and a later queue write must both
                // preserve the evidence that this prompt may have been accepted.
                let history = gold_band::acp::timeline::read_indexed_timeline_page(
                    &log, None, None, None, 10,
                )
                .unwrap();
                assert_eq!(
                    history.events.len(),
                    usize::from(matches!(journal, Journal::EarlierPrefix))
                );
                let preserved = fs::read(&index).unwrap() == checkpoint;
                let write = prompt_queue::enqueue_prompt(&dir, "another".to_string(), vec![]);
                assert_eq!(
                    prompt_queue::read_prompt_queue_snapshot(&dir).unwrap(),
                    queue,
                    "enqueue after unverified reentry changed the dispatch: {write:?}, history preserved evidence: {preserved}"
                );
                assert!(preserved, "history replaced the longer checkpoint");
                assert!(write.is_err());
            }
            assert!(!result.changed);
            assert_eq!(after, queue);
            assert_eq!(fs::read(&index).unwrap(), checkpoint);
        } else {
            assert!(result.changed);
            assert_eq!(after.items, vec![waiting]);
            assert!(after.auto_dispatch_suspended);
            assert!(!entered(&app, target).unwrap().changed);
        }
        assert_eq!(fs::read(&log).unwrap(), original);
    }
}

#[test]
fn reentry_only_settles_the_matching_orphan_and_never_dispatches_the_queue() {
    for damaged in [false, true] {
        for stopping in [false, true] {
            let (_tmp, app, mut target, dir) = project();
            let run = app.paths.run_file("task-046", "run-060");
            let run_bytes = fs::read(&run).unwrap();
            let snapshot = dir.join("acp.snapshot.json");
            let log = dir.join("acp.timeline.jsonl");
            let item = prompt_queue::enqueue_prompt(&dir, "pending".to_string(), vec![]).unwrap();
            let admission = admit(&dir);
            let owner = if stopping {
                events::request_session_stop_outcome(&snapshot, "stop", "2026-08-07T00:02:00Z")
                    .unwrap()
                    .owner
                    .unwrap()
            } else {
                admission.clone()
            };
            if damaged {
                fs::write(&log, [0; 200]).unwrap();
            }
            let original = fs::read(&snapshot).unwrap();
            target["expected"] = json!(owner);
            let _ = entered(&app, target.clone());
            assert_eq!(fs::read(&snapshot).unwrap(), original, "live owner");
            events::release_session_execution(&snapshot, &admission);
            target["expected"]["revision"] = json!(owner.revision + 1);
            assert!(!entered(&app, target.clone()).unwrap().changed);
            assert_eq!(fs::read(&snapshot).unwrap(), original, "stale observer");
            target["expected"] = json!(owner);
            let result = entered(&app, target.clone()).unwrap();
            assert!(result.changed);
            let current = events::read_lifecycle_header_snapshot(&snapshot)
                .unwrap()
                .unwrap();
            assert_eq!(current.revision, owner.revision + 1);
            assert_eq!(
                current.live_turn_activity,
                events::AcpLiveTurnActivity::Idle
            );
            assert_eq!(
                current.stop_reason.as_deref(),
                Some(if stopping {
                    "cancelled"
                } else {
                    "process-interrupted"
                })
            );
            let terminal = fs::read(&snapshot).unwrap();
            assert!(!entered(&app, target).unwrap().changed);
            assert_eq!(fs::read(&snapshot).unwrap(), terminal);
            assert_eq!(fs::read(&run).unwrap(), run_bytes);
            let queue: prompt_queue::PromptQueue =
                read_json(&prompt_queue::queue_path(&dir)).unwrap();
            assert!(queue.auto_dispatch_suspended);
            assert_eq!(queue.items, vec![item]);
            if damaged {
                assert_eq!(fs::read(&log).unwrap(), [0; 200]);
            }
        }
    }
}

#[test]
fn reentry_validates_the_complete_locator_before_claiming_maintenance() {
    let (_tmp, app, target, dir) = project();
    for (key, value) in [
        ("projectId", "different"),
        ("taskUuid", "different"),
        ("taskId", ".."),
        ("runId", "../run-060"),
        ("roundId", "round-001."),
        ("nodeId", "测试\\..\\测试"),
        ("attemptId", "attempt-002:stream"),
        ("outerNodeId", "partial"),
        ("outerAttemptId", "partial"),
        ("branchId", "agent-0123456789abcdef0123456789abcdef"),
    ] {
        let mut bad = target.clone();
        bad[key] = json!(value);
        assert_eq!(
            entered(&app, bad).err().unwrap().code,
            "acp.log-invalid-scope",
            "{key}"
        );
    }
    for key in ["path", "offset", "length", "truncateTo"] {
        let mut bad = target.clone();
        bad[key] = json!("a");
        assert!(serde_json::from_value::<ReentryInput>(bad).is_err());
    }
    assert!(!dir.join("acp.maintenance.lock").exists());
    let node = app
        .paths
        .node_file("task-046", "run-060", "round-001", "测试", "attempt-002");
    let mut data: Value = read_json(&node).unwrap();
    data["node_id"] = json!("different");
    write_json(&node, &data).unwrap();
    assert_eq!(
        entered(&app, target).err().unwrap().code,
        "acp.log-invalid-scope"
    );
}

#[test]
fn startup_reentry_requires_the_current_first_execution() {
    let (_tmp, app, _, _) = project();
    write_dynamic_lifecycle_fixture(
        &app,
        "running",
        Value::Null,
        "running",
        vec!["good-morning"],
    );
    let target = json!({"projectId":app.paths.project_id,"taskId":"task-dyn","taskUuid":"task-dynamic-uuid",
        "runId":"run-dyn","roundId":"round-001","outerNodeId":"ai-dynamic","outerAttemptId":"attempt-001",
        "nodeId":"good-morning","attemptId":"attempt-001","branchId":"root"});
    let dir = app.paths.dynamic_node_attempt_dir(
        "task-dyn",
        "run-dyn",
        "round-001",
        "ai-dynamic",
        "attempt-001",
        "good-morning",
        "attempt-001",
    );
    assert!(!dir.exists());
    let result = entered(&app, target.clone()).unwrap();
    assert_eq!(json!(result)["notReady"], true);
    assert!(!dir.exists());
    for (key, value) in [
        ("attemptId", "attempt-002"),
        ("nodeId", "wrong"),
        ("taskUuid", "wrong"),
        ("branchId", "child"),
    ] {
        let mut bad = target.clone();
        bad[key] = json!(value);
        assert_eq!(
            entered(&app, bad).unwrap_err().code,
            "acp.log-invalid-scope"
        );
    }
    let path = app.paths.dynamic_graph_file(
        "task-dyn",
        "run-dyn",
        "round-001",
        "ai-dynamic",
        "attempt-001",
    );
    let initial: Value = read_json(&path).unwrap();
    for (field, value) in [
        ("runtimeLifecycleRevision", json!(3)),
        ("runtimeExecutionPhase", json!("running-node")),
        ("runtimeExecutionId", Value::Null),
    ] {
        let mut changed = initial.clone();
        changed["nodes"][0][field] = value;
        write_json(&path, &changed).unwrap();
        assert_eq!(
            entered(&app, target.clone()).unwrap_err().code,
            "acp.log-invalid-scope"
        );
    }
    write_json(&path, &initial).unwrap();
    let mut expected = target.clone();
    expected["expected"] = json!({"turnId":"previous","operationId":"previous","revision":1});
    assert_eq!(
        entered(&app, expected).unwrap_err().code,
        "acp.log-invalid-scope"
    );
    #[cfg(any(unix, windows))]
    {
        let outside = _tmp.path().join("unrelated");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        // Use the project's junction fallback on unprivileged Windows hosts.
        gold_band::skill::symlink::create_link(&outside, dir.as_std_path());
        assert_eq!(
            fs::canonicalize(&dir).unwrap(),
            fs::canonicalize(&outside).unwrap()
        );
        assert_eq!(
            entered(&app, target.clone()).unwrap_err().code,
            "acp.log-invalid-scope"
        );
        gold_band::skill::symlink::remove_link_if_points_to(dir.as_std_path(), &outside);
        assert!(!dir.exists());
    }
    write_dynamic_lifecycle_fixture(&app, "completed", Value::Null, "completed", vec![]);
    assert_eq!(
        entered(&app, target.clone()).unwrap_err().code,
        "acp.log-invalid-scope"
    );
    fs::create_dir_all(&dir).unwrap();
    assert_ne!(json!(entered(&app, target).unwrap())["notReady"], true);
}

#[test]
fn dynamic_scope_requires_the_real_parent_graph_and_attempt() {
    let (_tmp, app, _, _) = project();
    write_dynamic_lifecycle_fixture(&app, "completed", Value::Null, "completed", vec![]);
    let graph = app.paths.dynamic_graph_file(
        "task-dyn",
        "run-dyn",
        "round-001",
        "ai-dynamic",
        "attempt-001",
    );
    let mut legacy: Value = read_json(&graph).unwrap();
    legacy["version"] = json!("0.3");
    let leaf = legacy["nodes"][0].as_object_mut().unwrap();
    for (old, current) in [
        ("runtimeExecutionRevision", "runtimeLifecycleRevision"),
        ("runtimeExecutionUpdatedAt", "runtimeLifecycleUpdatedAt"),
    ] {
        let value = leaf.remove(current).unwrap();
        leaf.insert(old.into(), value);
    }
    write_json(&graph, &legacy).unwrap();
    let graph_bytes = fs::read(&graph).unwrap();
    let run = app.paths.run_file("task-dyn", "run-dyn");
    let run_bytes = fs::read(&run).unwrap();
    let dir = app.paths.dynamic_node_attempt_dir(
        "task-dyn",
        "run-dyn",
        "round-001",
        "ai-dynamic",
        "attempt-001",
        "good-morning",
        "attempt-001",
    );
    fs::create_dir_all(&dir).unwrap();
    let mut target = json!({"projectId":app.paths.project_id,"taskId":"task-dyn","taskUuid":"task-dynamic-uuid",
        "runId":"run-dyn","roundId":"round-001","outerNodeId":"ai-dynamic","outerAttemptId":"attempt-001",
        "nodeId":"good-morning","attemptId":"attempt-001","branchId":"root"});
    let owner = admit(&dir);
    events::release_session_execution(&dir.join("acp.snapshot.json"), &owner);
    target["expected"] = json!(owner);
    let mut bad = target.clone();
    bad["outerAttemptId"] = json!("attempt-002");
    assert_eq!(
        entered(&app, bad).err().unwrap().code,
        "acp.log-invalid-scope"
    );
    assert!(entered(&app, target).unwrap().changed);
    assert_eq!(fs::read(&run).unwrap(), run_bytes);
    assert_eq!(fs::read(&graph).unwrap(), graph_bytes);
}

#[test]
fn stop_or_failed_snapshot_read_before_claim_releases_only_the_admission() {
    for stop in [true, false] {
        let (_tmp, app, target, dir) = project();
        let locator = serde_json::from_value::<ReentryInput>(target)
            .unwrap()
            .locator;
        let admission = admit(&dir);
        let path = acp_lifecycle_path(&dir);
        if stop {
            events::request_session_stop_outcome(&path, "stop", "2026-08-07T00:02:00Z").unwrap();
            assert!(matches!(
                claim_admitted_prompt(&app, &locator, &admission),
                Ok((_, AcpTurnExecutionClaim::Stale))
            ));
        } else {
            let bytes = fs::read(&path).unwrap();
            fs::write(&path, b"{").unwrap();
            assert!(claim_admitted_prompt(&app, &locator, &admission).is_err());
            fs::write(&path, bytes).unwrap();
        }
        let lease =
            AttemptLease::try_maintenance(&dir).expect("failed handoff must not pin ownership");
        drop(lease);
        events::reconcile_orphaned_session_turn(&path)
            .unwrap()
            .unwrap();
        let current = events::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(current.live_turn_activity, AcpLiveTurnActivity::Idle);
        if stop {
            assert_eq!(current.stop_reason.as_deref(), Some("cancelled"));
        }
    }
}

#[test]
fn stale_duplicate_admission_cannot_release_a_claimed_execution() {
    let (_tmp, app, target, dir) = project();
    let locator = serde_json::from_value::<ReentryInput>(target)
        .unwrap()
        .locator;
    let admission = admit(&dir);
    let (_, AcpTurnExecutionClaim::Claimed(owner)) =
        claim_admitted_prompt(&app, &locator, &admission).unwrap()
    else {
        panic!("initial handoff failed");
    };
    assert!(matches!(
        claim_admitted_prompt(&app, &locator, &admission),
        Ok((_, AcpTurnExecutionClaim::Stale))
    ));
    assert!(AttemptLease::try_maintenance(&dir).is_err());
    events::release_session_execution(&acp_lifecycle_path(&dir), &owner);
    assert!(AttemptLease::try_maintenance(&dir).is_ok());
}

#[cfg(windows)]
#[test]
fn handoff_failure_after_stop_releases_only_the_starter() {
    use std::os::windows::fs::OpenOptionsExt;

    let (_tmp, app, target, dir) = project();
    let locator = serde_json::from_value::<ReentryInput>(target)
        .unwrap()
        .locator;
    let owner = admit(&dir);
    let path = acp_lifecycle_path(&dir);
    let stop = events::request_session_stop(&path, "stop", "2026-08-07T00:02:00Z").unwrap();
    assert!(AttemptLease::try_maintenance(&dir).is_err());
    let published = Arc::new(AtomicBool::new(false));
    let prompt = published.clone();
    let turn = published.clone();
    let app = app
        .with_prompt_turn_lifecycle(Arc::new(move |_, _| {
            prompt.store(true, Ordering::Release);
            Ok(())
        }))
        .with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(event, RuntimeLifecycleEvent::AcpTurnFinished { .. }) {
                turn.store(true, Ordering::Release);
            }
        }));
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert!(claim_admitted_prompt(&app, &locator, &owner).is_err());
    drop(held);
    assert!(!published.load(Ordering::Acquire), "Stop owns this turn");
    assert!(events::session_execution_error(&dir).is_none());
    assert_eq!(
        events::read_lifecycle_header_snapshot(&path).unwrap(),
        Some(stop)
    );
    let terminal = events::reconcile_orphaned_session_turn(&path)
        .unwrap()
        .unwrap();
    assert_eq!(
        terminal.latest_turn_status,
        events::AcpLatestTurnStatus::Cancelled
    );
}

#[cfg(windows)]
#[test]
fn handoff_failure_before_claim_publishes_the_original_admission_once() {
    assert_failed_admission_handoff(0);
}

#[cfg(windows)]
#[test]
fn handoff_failure_writing_the_claim_publishes_the_original_admission_once() {
    // Read access succeeds. The atomic replacement cannot remove the old file.
    assert_failed_admission_handoff(1);
}

#[cfg(windows)]
fn assert_failed_admission_handoff(share_mode: u32) {
    use std::os::windows::fs::OpenOptionsExt;

    let (_tmp, app, mut target, dir) = project();
    let locator = serde_json::from_value::<ReentryInput>(target.clone())
        .unwrap()
        .locator;
    let owner = admit(&dir);
    let path = acp_lifecycle_path(&dir);
    let before = fs::read(&path).unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let finished = Arc::new(Mutex::new(Vec::new()));
    let turns = Arc::new(Mutex::new(Vec::new()));
    let update_sink = updates.clone();
    let prompt_sink = finished.clone();
    let turn_sink = turns.clone();
    let attempt = dir.clone();
    let app = app
        .with_scheduled_occurrence_id(Some("scheduled-handoff".into()))
        .with_acp_session_update(Arc::new(move |context| {
            if let Some(failure) = events::session_execution_error(&attempt) {
                update_sink
                    .lock()
                    .unwrap()
                    .push((context.task_uuid, failure));
            }
            Ok(())
        }))
        .with_prompt_turn_lifecycle(Arc::new(move |_, event| {
            if let AcpPromptLifecycleEvent::Finished { prompt_id, outcome } = event {
                prompt_sink.lock().unwrap().push((prompt_id, outcome));
            }
            Ok(())
        }))
        .with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::AcpTurnFinished {
                scheduled_occurrence_id,
                turn_id,
                outcome,
                ..
            } = event
            {
                turn_sink
                    .lock()
                    .unwrap()
                    .push((scheduled_occurrence_id, turn_id, outcome));
            }
        }));
    let hold = |mode| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(mode)
            .open(&path)
            .unwrap()
    };
    let held = hold(share_mode);
    assert_eq!(fs::read(&path).is_ok(), share_mode != 0);
    let error = claim_admitted_prompt(&app, &locator, &owner).unwrap_err();
    // A delayed duplicate cannot publish a second error for the same starter.
    let _ = claim_admitted_prompt(&app, &locator, &owner);
    drop(held);
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(AttemptLease::try_maintenance(&dir).unwrap());
    let failure = events::session_execution_error(&dir)
        .expect("the failed handoff must remain visible before durable reentry");
    assert_eq!(failure.owner, owner);
    assert_eq!(failure.error.code_str(), error.code);
    assert_eq!(
        *updates.lock().unwrap(),
        [(Some("task-046-fixture-uuid".into()), failure.clone())]
    );
    target["expected"] = json!(owner);
    assert!(entered(&app, target.clone()).unwrap().changed);
    assert!(!entered(&app, target).unwrap().changed);
    let recovered = events::read_lifecycle_header_snapshot(&path)
        .unwrap()
        .unwrap();
    assert_eq!(recovered.revision, owner.revision + 1);
    assert_eq!(
        recovered.latest_turn_status,
        events::AcpLatestTurnStatus::Failed
    );
    assert_eq!(recovered.turn_error, Some(failure.error));
    assert!(events::session_execution_error(&dir).is_none());

    let successor = admit_with_id(&dir, "newer");
    let held = hold(0);
    assert!(claim_admitted_prompt(&app, &locator, &owner).is_err());
    drop(held);
    assert!(events::session_execution_error(&dir).is_none());
    assert!(AttemptLease::try_maintenance(&dir).is_err());
    let (_, AcpTurnExecutionClaim::Claimed(claimed)) =
        claim_admitted_prompt(&app, &locator, &successor).unwrap()
    else {
        panic!("the late failure consumed its successor");
    };
    events::release_session_execution(&path, &claimed);
    assert_eq!(updates.lock().unwrap().len(), 1);
    assert_eq!(
        *finished.lock().unwrap(),
        [(Some(owner.turn_id.clone()), AcpTurnOutcome::Failed)]
    );
    assert_eq!(
        *turns.lock().unwrap(),
        [(
            Some("scheduled-handoff".into()),
            owner.turn_id,
            AcpTurnOutcome::Failed
        )]
    );
}

fn log_command(kind: &str, target: &Value) -> Value {
    let mut value = target.clone();
    value["kind"] = json!(kind);
    value
}

fn inspect_damage(app: &App, mut input: Value) -> CommandResult<logs::Inspection> {
    input["requestId"] = json!("inspect");
    inspect_inner(
        app,
        &serde_json::from_value(input).unwrap(),
        &AtomicBool::new(false),
    )
}

fn confirm(app: &App, mut input: Value, token: &str) -> CommandResult<logs::RepairResult> {
    input["token"] = json!(token);
    repair_inner(app, &serde_json::from_value(input).unwrap())
}

fn indexed_project() -> (tempfile::TempDir, App, Value, Utf8PathBuf) {
    let (tmp, app, target, dir) = project();
    let file = dir.join("node.json");
    let mut node: Value = read_json(&file).unwrap();
    node["acp_storage_schema_version"] =
        json!(gold_band::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION);
    write_json(&file, &node).unwrap();
    (tmp, app, target, dir)
}

fn damaged_project() -> (tempfile::TempDir, App, Value, Utf8PathBuf) {
    let (tmp, app, target, dir) = indexed_project();
    let log = dir.join("acp.timeline.jsonl");
    let mut prompt = events::user_prompt_event(
        11_317,
        "session".into(),
        "content".into(),
        Some("turn".into()),
        false,
        vec![],
    );
    prompt.status = Some("completed".into());
    events::append_timeline_patch(&log, prompt.id.clone(), prompt.seq, &prompt).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(&[0; 123])
        .unwrap();
    (tmp, app, target, dir)
}

#[test]
fn reentry_preserves_a_stranded_claim_after_a_repaired_timeline_rolls_back() {
    let (_tmp, app, target, dir) = damaged_project();
    let input = log_command("timeline", &target);
    let token = inspect_damage(&app, input.clone()).unwrap().token.unwrap();
    assert!(!confirm(&app, input, &token).unwrap().history_only);
    prompt_queue::enqueue_prompt(&dir, "unverified".to_string(), vec![]).unwrap();
    let path = prompt_queue::queue_path(&dir);
    let mut queue = prompt_queue::read_prompt_queue_snapshot(&dir).unwrap();
    queue.items[0].state = prompt_queue::QueuedPromptState::Dispatching;
    queue.revision += 1;
    write_json(&path, &queue).unwrap();
    let before = fs::read(&path).unwrap();
    fs::write(dir.join("acp.timeline.jsonl"), []).unwrap();
    let result = entered(&app, target).unwrap();
    assert!(!result.changed);
    assert!(result.warning.is_some());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn checked_tail_rechecks_external_effects_and_permanently_protects_a_newer_sequence() {
    use gold_band::acp::turn_files::{TurnFileCaptureConfig, TurnFileStore};
    let (_tmp, app, target, dir) = damaged_project();
    let input = log_command("timeline", &target);
    let log = dir.join("acp.timeline.jsonl");
    let before = fs::read(&log).unwrap();
    assert!(confirm(&app, input.clone(), "forged").is_err());
    let checked = inspect_damage(&app, input.clone()).unwrap();
    assert_eq!(fs::read(&log).unwrap(), before);
    assert!(!checked.history_only);
    assert_eq!(
        (
            checked.retained_records,
            checked.damage_bytes,
            checked.latest_seq
        ),
        (1, 123, 11_317)
    );
    let store = TurnFileStore::new(dir.clone(), TurnFileCaptureConfig::default());
    store.capture_event_diffs("turn","event","root","edit",11_318,"2026-08-01T00:00:00Z",
        &json!({"sessionUpdate":"tool_call_update","content":[{"type":"diff","path":"demo.txt","oldText":"old","newText":"changed"}]})).unwrap();
    let mutations = dir.join("acp.turn-file-mutations.jsonl");
    let original = fs::read(&mutations).unwrap();
    assert_eq!(
        confirm(&app, input.clone(), &checked.token.unwrap())
            .unwrap_err()
            .code,
        "acp.log-recheck-required"
    );
    assert_eq!(fs::read(&log).unwrap(), before);
    let checked = inspect_damage(&app, input.clone()).unwrap();
    assert!(checked.history_only);
    let token = checked.token.unwrap();
    let confirmed = confirm(&app, input.clone(), &token).unwrap();
    assert_eq!(confirmed.state, logs::RepairState::Repaired);
    assert!(confirmed.history_only);
    assert_eq!(fs::read(&log).unwrap(), before[..before.len() - 123]);
    let repeated = confirm(&app, input, &token).unwrap();
    assert_eq!(repeated.state, logs::RepairState::AlreadyCompleted);
    assert_eq!(confirmed.generation, repeated.generation);
    let projected = entered(&app, target.clone()).unwrap();
    assert!(projected.history_only && !projected.maintenance_pending);
    let full = crate::view_models::acp_session_vm(
        &app,
        "task-046",
        "run-060",
        "round-001",
        "测试",
        "attempt-002",
        None,
        None,
    )
    .unwrap()
    .unwrap();
    assert!(full.history_only && full.read_only && !full.maintenance_pending);
    assert!(prompt_queue::enqueue_prompt(&dir, "must reject".to_string(), vec![]).is_err());
    let l = serde_json::from_value::<ReentryInput>(target)
        .unwrap()
        .locator;
    assert_eq!(
        ensure_conversation_prompt_available(&app, &l)
            .unwrap_err()
            .code,
        "acp.log-history-only"
    );
    assert_eq!(fs::read(&mutations).unwrap(), original);
}

#[test]
fn safe_prefix_and_raw_have_independent_confirmation_and_admission() {
    let (_tmp, app, target, dir) = damaged_project();
    let timeline = log_command("timeline", &target);
    let raw = log_command("raw", &target);
    let raw_path = dir.join("acp.raw.jsonl");
    let mut bytes=br#"{"timestamp":"2026-12-01T01:00:00Z","direction":"inbound","frame":{"jsonrpc":"2.0","method":"session/update","params":{}}}"#.to_vec();
    bytes.extend_from_slice(b"\n\0\0\0");
    fs::write(&raw_path, &bytes).unwrap();
    let checked = inspect_damage(&app, timeline.clone()).unwrap();
    let token = checked.token.unwrap();
    assert!(confirm(&app, raw.clone(), &token).is_err());
    let result = confirm(&app, timeline, &token).unwrap();
    assert!(!result.history_only);
    let full = crate::view_models::acp_session_vm(
        &app,
        "task-046",
        "run-060",
        "round-001",
        "测试",
        "attempt-002",
        None,
        None,
    )
    .unwrap()
    .unwrap();
    assert!(!full.history_only && !full.read_only && !full.maintenance_pending);
    assert_eq!(fs::read(&raw_path).unwrap(), bytes);
    let raw_check = inspect_damage(&app, raw.clone()).unwrap();
    let confirmed = confirm(&app, raw, &raw_check.token.unwrap()).unwrap();
    assert_eq!(confirmed.generation, None);
    assert_eq!(fs::read(&raw_path).unwrap(), bytes[..bytes.len() - 3]);
    let path = dir.join("acp.timeline.jsonl");
    for expected in [11_318, 11_319] {
        let owner = admit_with_id(&dir, &format!("turn-{expected}"));
        let state = gold_band::acp::timeline::read_indexed_runtime_restore(&path).unwrap();
        assert_eq!(state.latest_seq + 1, expected);
        let next = events::user_prompt_event(
            expected,
            "session".into(),
            "test".into(),
            Some(owner.turn_id.clone()),
            false,
            vec![],
        );
        events::append_timeline_patch(&path, next.id.clone(), expected, &next).unwrap();
        events::release_session_execution(&acp_lifecycle_path(&dir), &owner);
        events::reconcile_orphaned_session_turn(&acp_lifecycle_path(&dir)).unwrap();
    }
}

#[test]
#[cfg(windows)]
fn idle_reentry_resumes_only_a_confirmed_replacement_and_preserves_the_generation() {
    use std::os::windows::fs::OpenOptionsExt;
    for indexed in [false, true] {
        let (_tmp, app, target, dir) = damaged_project();
        let log = dir.join("acp.timeline.jsonl");
        let index = dir.join("acp.timeline.index.json");
        let original = fs::read(&log).unwrap();
        let snapshot = dir.join("acp.snapshot.json");
        write_json(&snapshot,&json!({"acpRevision":23,"liveTurnActivity":"idle","latestTurnStatus":"failed","stopReason":"process-interrupted"})).unwrap();
        let stable = fs::read(&snapshot).unwrap();
        let before = fs::read(&index).unwrap();
        let original_generation = read_json::<Value>(&index).unwrap()["generation"]
            .as_u64()
            .unwrap();
        let input = log_command("timeline", &target);
        let checked = inspect_damage(&app, input.clone()).unwrap();
        let token = checked.token.unwrap();
        let occupied = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(if indexed { &index } else { &log })
            .unwrap();
        let denied = confirm(&app, input.clone(), &token).unwrap_err();
        assert_eq!(denied.code, "acp.log-publish-failed");
        assert!(
            logs::status(&dir, "root", LogKind::Timeline)
                .unwrap()
                .pending
        );
        let after = fs::read(&log).unwrap();
        assert_eq!(
            after,
            original[..if indexed {
                original.len() - 123
            } else {
                original.len()
            }]
        );
        assert_eq!(before, fs::read(&index).unwrap());
        drop(occupied);
        let result = entered(&app, target.clone()).unwrap();
        assert!(!result.maintenance_pending);
        assert!(result.warning.is_none(), "{:?}", result.warning);
        let committed = fs::read(&index).unwrap();
        let generation = read_json::<Value>(&index).unwrap()["generation"]
            .as_u64()
            .unwrap();
        assert_eq!(generation, original_generation + u64::from(indexed));
        if !indexed {
            assert_eq!(before, committed);
            assert!(confirm(&app, input.clone(), &token).is_err());
            let fresh = inspect_damage(&app, input).unwrap();
            assert_ne!(fresh.token.as_deref(), Some(token.as_str()));
        } else {
            assert_eq!(
                confirm(&app, input, &token).unwrap().state,
                logs::RepairState::AlreadyCompleted
            );
        }
        assert!(!entered(&app, target).unwrap().changed);
        assert_eq!(committed, fs::read(&index).unwrap());
        assert_eq!(after, fs::read(&log).unwrap());
        assert_eq!(fs::read(&snapshot).unwrap(), stable);
    }
}

#[test]
#[cfg(windows)]
fn foreground_submission_rejects_and_finishes_a_confirmed_pending_publication() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_tmp, app, target, dir) = damaged_project();
    let index = dir.join("acp.timeline.index.json");
    let generation = read_json::<Value>(&index).unwrap()["generation"]
        .as_u64()
        .unwrap();
    let input = log_command("timeline", &target);
    let token = inspect_damage(&app, input.clone()).unwrap().token.unwrap();
    let occupied = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&index)
        .unwrap();
    assert_eq!(
        confirm(&app, input, &token).unwrap_err().code,
        "acp.log-publish-failed"
    );
    drop(occupied);
    let locator = serde_json::from_value::<ReentryInput>(target)
        .unwrap()
        .locator;
    let pending = || {
        logs::status(&dir, "root", LogKind::Timeline)
            .unwrap()
            .pending
    };
    assert!(pending());
    assert_eq!(
        ensure_conversation_prompt_available(&app, &locator)
            .unwrap_err()
            .code,
        MaintenanceError::MaintenancePending.code()
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while pending() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !pending(),
        "rejected foreground writes must hand off confirmed maintenance"
    );
    assert_eq!(
        read_json::<Value>(&index).unwrap()["generation"]
            .as_u64()
            .unwrap(),
        generation + 1
    );
}

#[test]
fn inspections_coalesce_without_cross_cancelling_other_subscribers_or_replacements() {
    use tokio::sync::oneshot::channel;
    let mut checks = Inspections::default();
    checks.cancel("first".into());
    assert_eq!(
        checks
            .subscribe("key", "first".into(), channel().0)
            .unwrap_err()
            .code,
        "acp.log-cancelled"
    );
    let (tx, mut rx) = channel();
    let flag = checks.subscribe("key", "a".into(), tx).unwrap().unwrap();
    let (tx, mut pending) = channel();
    assert!(checks.subscribe("key", "b".into(), tx).unwrap().is_none());
    checks.cancel("a".into());
    assert_eq!(
        rx.try_recv().unwrap().unwrap_err().code,
        "acp.log-cancelled"
    );
    assert!(!flag.load(Ordering::Acquire));
    assert!(matches!(
        pending.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    checks.cancel("b".into());
    assert!(flag.load(Ordering::Acquire));
    assert_eq!(
        pending.try_recv().unwrap().unwrap_err().code,
        "acp.log-cancelled"
    );
    let next = checks
        .subscribe("key", "c".into(), channel().0)
        .unwrap()
        .unwrap();
    assert!(checks.take_replies("key", &flag).is_none());
    assert_eq!(checks.take_replies("key", &next).unwrap().replies.len(), 1);
    assert!(checks.active.is_empty());
}

#[test]
fn inspection_refuses_retargeting_and_does_not_mutate_runtime_or_history() {
    let (_tmp, app, target, dir) = damaged_project();
    let input = log_command("timeline", &target);
    let paths = [
        app.paths.run_file("task-046", "run-060"),
        dir.join("acp.timeline.jsonl"),
        dir.join("acp.timeline.index.json"),
        dir.join("node.json"),
    ];
    let saved = paths.each_ref().map(|p| fs::read(p).unwrap());
    let check = inspect_damage(&app, input.clone()).unwrap();
    let mut invalidated = input.clone();
    invalidated["taskUuid"] = json!("another-task");
    assert_eq!(
        inspect_damage(&app, invalidated.clone()).unwrap_err().code,
        "acp.log-invalid-scope"
    );
    assert_eq!(
        confirm(&app, invalidated, &check.token.unwrap())
            .unwrap_err()
            .code,
        "acp.log-invalid-scope"
    );
    let held = AttemptLease::try_write(&dir).unwrap();
    assert_eq!(
        inspect_damage(&app, input).unwrap_err().code,
        "acp.attempt-busy"
    );
    drop(held);
    assert_eq!(paths.each_ref().map(|p| fs::read(p).unwrap()), saved);
}

#[test]
fn reentry_rejects_incompatible_state_and_aliased_files_before_mutating() {
    let (_tmp, app, target, dir) = project();
    let paths = [
        app.paths.task_file("task-046"),
        app.paths.run_file("task-046", "run-060"),
        app.paths.round_file("task-046", "run-060", "round-001"),
        dir.join("node.json"),
    ];
    let mut accepted = Vec::new();
    for path in &paths {
        let bytes = fs::read(path).unwrap();
        let mut state: Value = serde_json::from_slice(&bytes).unwrap();
        state["version"] = json!("unsupported");
        write_json(path, &state).unwrap();
        if entered(&app, target.clone())
            .err()
            .is_none_or(|e| e.code != "acp.log-invalid-scope")
        {
            accepted.push(("schema", path.file_name().unwrap()));
        }
        fs::write(path, &bytes).unwrap();
        let alias = dir.join("evidence-alias");
        fs::hard_link(path, &alias).unwrap();
        if entered(&app, target.clone())
            .err()
            .is_none_or(|e| e.code != "acp.log-invalid-scope")
        {
            accepted.push(("alias", path.file_name().unwrap()));
        }
        fs::remove_file(alias).unwrap();
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert!(
        accepted.is_empty(),
        "untrusted state accepted: {accepted:?}"
    );
    assert!(!dir.join("acp.maintenance.lock").exists());
    assert!(!entered(&app, target).unwrap().changed);
}

#[test]
fn raw_maintenance_failure_does_not_mask_timeline_or_lifecycle_reentry() {
    let (_tmp, app, mut target, dir) = project();
    let owner = admit(&dir);
    events::release_session_execution(&acp_lifecycle_path(&dir), &owner);
    target["expected"] = json!(owner);
    fs::write(dir.join("acp.raw.maintenance.json"), b"{").unwrap();
    let result = entered(&app, target).unwrap();
    assert!(result.changed);
    assert!(!result.maintenance_pending && !result.history_only);
    assert!(
        result.warning.is_none(),
        "Raw masked Timeline: {:?}",
        result.warning
    );
    let dto = serde_json::to_value(result).unwrap();
    assert!(dto["rawWarning"].is_string());
    assert_eq!(dto["rawChanged"], false);
}

#[path = "../../../../tests/fixtures/acp_cli_recovery.rs"]
mod cli_recovery;

#[path = "../../../../tests/fixtures/acp_incident.rs"]
mod acp_incident;

#[test]
fn history_only_incident_preserves_completed_run_and_blocks_desktop_send() {
    crate::state::tests::with_isolated_home(|_| {
        let (_tmp, app, target, dir) = indexed_project();
        let run = app.paths.run_file("task-046", "run-060");
        let completed = fs::read(&run).unwrap();
        assert_eq!(read_json::<Value>(&run).unwrap()["status"], "completed");
        let (prompt, _) = acp_incident::seed(&dir);
        let input = log_command("timeline", &target);
        let first = inspect_damage(&app, input.clone()).unwrap();
        assert!(first.can_repair && !first.history_only);
        acp_incident::record_mutation(&dir, &prompt);
        let mutations = dir.join("acp.turn-file-mutations.jsonl");
        let journal = fs::read(&mutations).unwrap();
        let log = dir.join("acp.timeline.jsonl");
        let original = fs::read(&log).unwrap();
        assert_eq!(
            confirm(&app, input.clone(), &first.token.unwrap())
                .unwrap_err()
                .code,
            "acp.log-recheck-required"
        );
        let checked = inspect_damage(&app, input.clone()).unwrap();
        assert!(checked.history_only && checked.can_repair);
        assert_eq!(
            (checked.retained_records, checked.latest_seq),
            (510, 11_317)
        );
        assert_eq!(
            (checked.damage_offset, checked.damage_bytes),
            (2_300_802, 48_501)
        );
        assert!(fs::read(&log).unwrap() == original);
        let token = checked.token.unwrap();
        for state in [
            logs::RepairState::Repaired,
            logs::RepairState::AlreadyCompleted,
        ] {
            let result = confirm(&app, input.clone(), &token).unwrap();
            assert_eq!(result.state, state);
            assert!(result.history_only);
        }
        let reopened = App::new(app.paths.repo_root.clone());
        let projected = entered(&reopened, target.clone()).unwrap();
        assert!(projected.history_only && !projected.maintenance_pending);
        let full = crate::view_models::acp_session_vm(
            &reopened,
            "task-046",
            "run-060",
            "round-001",
            "测试",
            "attempt-002",
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(full.history_only && full.read_only && !full.maintenance_pending);
        let locator = serde_json::from_value::<ReentryInput>(target)
            .unwrap()
            .locator;
        assert_eq!(
            ensure_conversation_prompt_available(&reopened, &locator)
                .unwrap_err()
                .code,
            "acp.log-history-only"
        );
        assert!(fs::read(&log).unwrap() == original[..2_300_802]);
        assert_eq!(fs::read(&run).unwrap(), completed);
        assert_eq!(fs::read(&mutations).unwrap(), journal);
    });
}

#[test]
fn timeline_record_failure_still_returns_the_independent_raw_result() {
    let (_tmp, app, target, dir) = project();
    fs::write(dir.join("acp.timeline.maintenance.json"), b"{").unwrap();
    let result = entered(&app, target).unwrap();
    assert!(result.maintenance_pending && result.warning.is_some());
    assert!(!result.raw_changed && !result.raw_maintenance_pending && result.raw_warning.is_none());
}
