// Each observer is another OS process with an empty runtime registry. The tests
// exercise the common engine used by CLI and desktop. No provider is launched.
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::acp::events::{
    AcpLatestTurnStatus, AcpLiveTurnActivity, AcpPromptSubmission, AcpTurnAdmission,
    AcpTurnExecutionClaim, admit_session_turn_for_execution, append_raw_frame, begin_session_turn,
    claim_session_turn_for_execution, inspect_session_turn, load_session_metadata_value,
    patch_session_runtime_control, read_lifecycle_header, read_lifecycle_header_snapshot,
    read_session_metadata_value, reconcile_orphaned_session_turn, release_session_admission,
    release_session_execution, request_session_stop_outcome,
};
use gold_band::process::background_command;
use gold_band::provider::ConversationPromptInput;
use serde_json::json;
use std::fs;
use std::time::{Duration, Instant};

const MODE: &str = "GOLD_BAND_ACP_OWNERSHIP_FIXTURE";
const SNAPSHOT: &str = "acp.snapshot.json";
const LOCK: &str = "acp.maintenance.lock";
const TURN: &str = "follow-up";
const OPERATION: &str = "operation";
const ADMITTED: &str = "2026-08-19T10:00:00Z";

fn prompt(dir: &Utf8Path) -> AcpPromptSubmission {
    AcpPromptSubmission {
        turn_id: TURN.into(),
        operation_id: OPERATION.into(),
        adapter_id: "codex-acp".into(),
        adapter_display_name: "Fixture".into(),
        cwd: dir.to_string(),
        input: ConversationPromptInput {
            context_connections: vec![],
            display_text: "synthetic".into(),
            quotes: vec![],
            role: None,
            workspace_files: vec![],
        },
        attachment_paths: vec![],
        admitted_at: ADMITTED.into(),
    }
}

fn run_observer(dir: &Utf8Path, mode: &str) {
    let mut observer = background_command(std::env::current_exe().unwrap())
        .args(["--ignored", "ownership_observer_fixture", "--nocapture"])
        .env(MODE, mode)
        .env("GOLD_BAND_HOME", dir)
        .current_dir(dir)
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = observer.try_wait().unwrap() {
            assert!(status.success(), "observer failed in {mode}");
            assert!(dir.join(mode).exists(), "fixture was not selected");
            break;
        }
        if start.elapsed() >= Duration::from_secs(10) {
            // The original, unreaped test child is the only cleanup target.
            observer.kill().unwrap();
            observer.wait().unwrap();
            panic!("observer blocked in {mode}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore]
fn ownership_observer_fixture() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    let dir = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(
        fs::canonicalize(&dir).unwrap(),
        fs::canonicalize(std::env::var_os("GOLD_BAND_HOME").unwrap()).unwrap()
    );
    let path = dir.join(SNAPSHOT);
    let submission = prompt(&dir);
    match mode.as_str() {
        "admitted" | "executing" => {
            let before = fs::read(&path).unwrap();
            let current = read_lifecycle_header_snapshot(&path).unwrap().unwrap();
            assert_eq!(
                current.live_turn_activity,
                if mode == "admitted" {
                    AcpLiveTurnActivity::Starting
                } else {
                    AcpLiveTurnActivity::Accepted
                }
            );
            read_session_metadata_value(&path, None).unwrap();
            let settlement = reconcile_orphaned_session_turn(&path);
            assert!(
                fs::read(&path).unwrap() == before,
                "settled an active foreign turn"
            );
            assert!(!matches!(settlement, Ok(Some(_))));
            assert!(!matches!(
                inspect_session_turn(&path, &submission),
                Ok(Some(AcpTurnAdmission::ExistingTerminal(_)))
            ));
            let _header = read_lifecycle_header(&path);
            let _metadata = load_session_metadata_value(&path, None);
            assert!(
                fs::read(&path).unwrap() == before,
                "a read path rewrote an active turn"
            );
            let claim = claim_session_turn_for_execution(&path, TURN, current.revision, OPERATION);
            assert!(!matches!(claim, Ok(AcpTurnExecutionClaim::Claimed(_))));
            let start = Instant::now();
            let stop = request_session_stop_outcome(&path, "foreign-stop", ADMITTED);
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "foreign Stop waited for the owner"
            );
            assert!(!matches!(stop, Ok(outcome) if outcome.owner.is_some()));
            assert!(
                fs::read(&path).unwrap() == before,
                "a foreign caller seized control"
            );
        }
        "maintenance" => {
            let other = dir.join("other");
            fs::create_dir(&other).unwrap();
            let other_path = other.join(SNAPSHOT);
            let AcpTurnExecutionClaim::Claimed(owner) =
                admit_session_turn_for_execution(&other_path, &prompt(&other)).unwrap()
            else {
                panic!("unrelated attempt blocked")
            };
            release_session_execution(&other_path, &owner);
            let start = Instant::now();
            let admission = begin_session_turn(&path, &submission);
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "admission waited for maintenance"
            );
            assert!(
                admission.is_err() && !path.exists(),
                "wrote before admission"
            );
            assert!(patch_session_runtime_control(&path, None, true).is_err());
            let raw = dir.join("acp.raw.jsonl");
            let _result = append_raw_frame(&raw, "in", json!({"id": 1}), 4096, 1024);
            assert!(!path.exists() && !raw.exists(), "maintenance was bypassed");
        }
        "leave-executing" => {
            assert!(matches!(
                admit_session_turn_for_execution(&path, &submission).unwrap(),
                AcpTurnExecutionClaim::Claimed(_)
            ));
            // Deliberately leave the process-local registry populated. Only the
            // OS can release this owner's lifetime lock when the process exits.
        }
        _ => panic!("unexpected fixture mode"),
    }
    fs::File::create_new(dir.join(mode)).unwrap();
}

fn verify_foreign_turn(claim: bool) {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let started = begin_session_turn(&path, &prompt(dir))
        .unwrap()
        .into_header();
    let owner = if claim {
        let AcpTurnExecutionClaim::Claimed(owner) =
            claim_session_turn_for_execution(&path, TURN, started.revision, OPERATION).unwrap()
        else {
            panic!("failed to claim admitted turn")
        };
        owner
    } else {
        gold_band::acp::events::AcpLifecycleOwner {
            turn_id: TURN.into(),
            operation_id: OPERATION.into(),
            revision: started.revision,
        }
    };
    let before = fs::read(&path).unwrap();
    run_observer(dir, if claim { "executing" } else { "admitted" });
    assert!(fs::read(&path).unwrap() == before);
    release_session_execution(&path, &owner);
}

#[test]
fn another_process_cannot_settle_or_steal_an_unclaimed_admission() {
    verify_foreign_turn(false);
}

#[test]
fn another_process_cannot_settle_or_steal_a_claimed_turn() {
    verify_foreign_turn(true);
}

#[test]
fn maintenance_fences_foreign_writers_before_admission_only_for_that_attempt() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let lock = fs::File::create_new(dir.join(LOCK)).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    run_observer(dir, "maintenance");
    drop(lock);
    run_observer(dir, "leave-executing");
}

#[test]
fn departed_executor_is_reconciled_once_without_reading_damaged_logs() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    run_observer(dir, "leave-executing");
    let log = dir.join("acp.timeline.jsonl");
    fs::write(&log, [0; 64]).unwrap();
    let before = read_lifecycle_header_snapshot(&path).unwrap().unwrap();
    assert_eq!(before.live_turn_activity, AcpLiveTurnActivity::Accepted);
    let terminal = reconcile_orphaned_session_turn(&path).unwrap().unwrap();
    assert_eq!(terminal.revision, before.revision + 1);
    assert_eq!(terminal.live_turn_activity, AcpLiveTurnActivity::Idle);
    assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Failed);
    assert_eq!(terminal.stop_reason.as_deref(), Some("process-interrupted"));
    let bytes = fs::read(&path).unwrap();
    assert!(reconcile_orphaned_session_turn(&path).unwrap().is_none());
    assert!(fs::read(path).unwrap() == bytes);
    assert_eq!(fs::read(log).unwrap(), [0; 64]);
}

#[test]
fn a_free_lock_is_not_proof_that_a_legacy_executor_honors_the_protocol() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let legacy = json!({
        "acpRevision": 2, "turnId": TURN, "lifecycleOperationId": OPERATION,
        "availability": "established", "sessionId": "session",
        "liveTurnActivity": "accepted", "latestTurnStatus": "none",
        "promptSubmission": prompt(dir)
    });
    let bytes = serde_json::to_vec(&legacy).unwrap();
    fs::write(&path, &bytes).unwrap();
    fs::write(dir.join(LOCK), []).unwrap();
    assert_eq!(
        read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap()
            .live_turn_activity,
        AcpLiveTurnActivity::Accepted
    );
    let outcome = reconcile_orphaned_session_turn(&path);
    assert!(
        fs::read(&path).unwrap() == bytes,
        "legacy turn was settled without writer proof"
    );
    assert!(outcome.is_err(), "owner uncertainty must be reported");
}

#[test]
fn unavailable_lock_does_not_grant_recovery_rights() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    run_observer(dir, "leave-executing");
    let bytes = fs::read(&path).unwrap();
    let lock = dir.join(LOCK);
    if lock.exists() {
        fs::rename(&lock, dir.join("saved-lock")).unwrap();
    }
    fs::create_dir(&lock).unwrap();
    let outcome = reconcile_orphaned_session_turn(&path);
    assert!(
        fs::read(&path).unwrap() == bytes,
        "lock failure was interpreted as orphanhood"
    );
    assert!(outcome.is_err(), "lock failure must be reported");
}

#[test]
fn a_stolen_lock_file_or_mismatched_owner_never_authorizes_reconciliation() {
    for fault in [
        "replaced-lock",
        "turn",
        "operation",
        "missing",
        "version-overflow",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(temp.path()).unwrap();
        let path = dir.join(SNAPSHOT);
        let AcpTurnExecutionClaim::Claimed(owner) =
            admit_session_turn_for_execution(&path, &prompt(dir)).unwrap()
        else {
            panic!("admission");
        };
        release_session_execution(&path, &owner);
        let mut state: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match fault {
            "replaced-lock" => {
                if dir.join(LOCK).exists() {
                    fs::rename(dir.join(LOCK), dir.join("original-lock")).unwrap();
                }
                fs::File::create_new(dir.join(LOCK)).unwrap();
            }
            "turn" => state["promptSubmission"]["turnId"] = json!("foreign"),
            "operation" => state["promptSubmission"]["operationId"] = json!("foreign"),
            "missing" => {
                state.as_object_mut().unwrap().remove("promptSubmission");
            }
            _ => state["acpRevision"] = json!(u64::MAX),
        }
        let before = serde_json::to_vec(&state).unwrap();
        fs::write(&path, &before).unwrap();
        let result = reconcile_orphaned_session_turn(&path);
        assert!(
            fs::read(&path).unwrap() == before,
            "unverified writer in case {fault}"
        );
        assert!(result.is_err(), "missing uncertainty in case {fault}");
    }
}

#[test]
fn damaged_timeline_blocks_prompt_admission_before_any_snapshot_is_published() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let log = dir.join("acp.timeline.jsonl");
    fs::write(&log, [0; 128]).unwrap();
    let result = admit_session_turn_for_execution(&path, &prompt(dir));
    assert!(
        result.is_err() && !path.exists(),
        "admitted with a damaged timeline"
    );
    assert_eq!(fs::read(log).unwrap(), [0; 128]);
}

#[test]
fn stopped_turn_is_settled_by_explicit_reconciliation_only() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let AcpTurnExecutionClaim::Claimed(owner) =
        admit_session_turn_for_execution(&path, &prompt(dir)).unwrap()
    else {
        panic!("admission")
    };
    let stop = request_session_stop_outcome(&path, "stop-current", ADMITTED).unwrap();
    assert!(stop.owner.is_some());
    release_session_execution(&path, &owner);
    let before = fs::read(&path).unwrap();
    let current = read_lifecycle_header(&path).unwrap().unwrap();
    assert_eq!(
        current.live_turn_activity,
        AcpLiveTurnActivity::CancelRequested
    );
    let _ = load_session_metadata_value(&path, None).unwrap();
    assert!(
        fs::read(&path).unwrap() == before,
        "query settled an orphan"
    );
    let terminal = reconcile_orphaned_session_turn(&path).unwrap().unwrap();
    assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Cancelled);
    assert_eq!(terminal.stop_reason.as_deref(), Some("cancelled"));
    assert!(reconcile_orphaned_session_turn(&path).unwrap().is_none());
}
#[test]
fn maintenance_checks_the_entire_current_owner_and_scope_before_settlement() {
    use gold_band::acp::{
        events::reconcile_orphaned_session_turn_under_lease, ownership::AttemptLease,
    };
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    let AcpTurnExecutionClaim::Claimed(owner) =
        admit_session_turn_for_execution(&path, &prompt(dir)).unwrap()
    else {
        panic!("admission")
    };
    let before = fs::read(&path).unwrap();
    let delayed = AttemptLease::try_write(dir).unwrap();
    release_session_execution(&path, &owner);
    assert!(AttemptLease::try_maintenance(dir).is_err());
    assert!(reconcile_orphaned_session_turn_under_lease(&delayed, &path, &owner).is_err());
    drop(delayed);
    let foreign = AttemptLease::try_maintenance(&other).unwrap();
    assert!(reconcile_orphaned_session_turn_under_lease(&foreign, &path, &owner).is_err());
    let lease = AttemptLease::try_maintenance(dir).unwrap();
    assert!(AttemptLease::try_write(dir).is_err());
    assert!(AttemptLease::try_maintenance(dir).is_err());
    assert!(patch_session_runtime_control(&path, None, true).is_err());
    for field in 0..3 {
        let mut old = owner.clone();
        match field {
            0 => old.turn_id.push('x'),
            1 => old.operation_id.push('x'),
            _ => old.revision -= 1,
        }
        assert!(
            reconcile_orphaned_session_turn_under_lease(&lease, &path, &old)
                .unwrap()
                .is_none()
        );
    }
    assert!(fs::read(&path).unwrap() == before);
    let settled = reconcile_orphaned_session_turn_under_lease(&lease, &path, &owner)
        .unwrap()
        .unwrap();
    assert_eq!(settled.revision, owner.revision + 1);
    assert!(
        reconcile_orphaned_session_turn_under_lease(&lease, &path, &owner)
            .unwrap()
            .is_none()
    );
}

#[test]
fn local_writers_hold_one_cross_process_lock_until_the_last_handoff_exits() {
    use gold_band::acp::ownership::AttemptLease;
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let barrier = std::sync::Barrier::new(9);
    let acquired = std::sync::Barrier::new(9);
    let done = std::sync::Barrier::new(9);
    std::thread::scope(|scope| {
        let threads = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    let lease = AttemptLease::try_write(dir);
                    acquired.wait();
                    done.wait();
                    drop(lease.unwrap());
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        acquired.wait();
        let denied = AttemptLease::try_maintenance(dir).is_err();
        done.wait();
        assert!(denied);
        for t in threads {
            t.join().unwrap();
        }
    });
    drop(AttemptLease::try_maintenance(dir).unwrap());
    let original = dir.join("unrelated");
    fs::rename(dir.join(LOCK), &original).unwrap();
    fs::hard_link(&original, dir.join(LOCK)).unwrap();
    assert!(AttemptLease::try_write(dir).is_err());
    assert!(AttemptLease::try_maintenance(dir).is_err());
}

use gold_band::acp::{ownership::AttemptLease, prompt_queue as queue};

#[cfg(windows)]
#[test]
fn claim_io_failure_releases_an_exited_starter_without_fake_terminal_metadata() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let started = begin_session_turn(&path, &prompt(dir))
        .unwrap()
        .into_header();
    let before = fs::read(&path).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let claim = claim_session_turn_for_execution(&path, TURN, started.revision, OPERATION);
    assert!(claim.is_err());
    drop(held);
    assert!(fs::read(&path).unwrap() == before);
    drop(AttemptLease::try_maintenance(dir).expect("claim failed but retained the starter lease"));
    let settled = reconcile_orphaned_session_turn(&path).unwrap().unwrap();
    assert_eq!(settled.stop_reason.as_deref(), Some("process-interrupted"));
}

#[test]
fn stop_before_claim_releases_the_starter_and_preserves_user_intent() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let started = begin_session_turn(&path, &prompt(dir))
        .unwrap()
        .into_header();
    request_session_stop_outcome(&path, "stopped", ADMITTED).unwrap();
    assert!(matches!(
        claim_session_turn_for_execution(&path, TURN, started.revision, OPERATION).unwrap(),
        AcpTurnExecutionClaim::Stale
    ));
    drop(AttemptLease::try_maintenance(dir).expect("stopped starter retained the attempt lease"));
    let settled = reconcile_orphaned_session_turn(&path).unwrap().unwrap();
    assert_eq!(settled.latest_turn_status, AcpLatestTurnStatus::Cancelled);
}

#[test]
fn only_an_unclaimed_starter_can_be_withdrawn_by_its_exact_owner() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let started = begin_session_turn(&path, &prompt(dir))
        .unwrap()
        .into_header();
    let mut owner = gold_band::acp::events::AcpLifecycleOwner {
        turn_id: TURN.into(),
        operation_id: OPERATION.into(),
        revision: started.revision + 1,
    };
    assert!(!release_session_admission(&path, &owner));
    assert!(AttemptLease::try_maintenance(dir).is_err());
    owner.revision = started.revision;
    assert!(release_session_admission(&path, &owner));
    assert!(!release_session_admission(&path, &owner));
    assert!(matches!(
        claim_session_turn_for_execution(&path, TURN, started.revision, OPERATION).unwrap(),
        AcpTurnExecutionClaim::Stale
    ));
    drop(AttemptLease::try_maintenance(dir).unwrap());
}

#[test]
fn failed_duplicate_claim_cannot_release_an_accepted_executor() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join(SNAPSHOT);
    let started = begin_session_turn(&path, &prompt(dir))
        .unwrap()
        .into_header();
    let AcpTurnExecutionClaim::Claimed(owner) =
        claim_session_turn_for_execution(&path, TURN, started.revision, OPERATION).unwrap()
    else {
        panic!("missing claim")
    };
    assert!(!release_session_admission(&path, &owner));
    for revision in [started.revision, owner.revision] {
        assert!(matches!(
            claim_session_turn_for_execution(&path, TURN, revision, OPERATION).unwrap(),
            AcpTurnExecutionClaim::Stale
        ));
        assert!(AttemptLease::try_maintenance(dir).is_err());
    }
    release_session_execution(&path, &owner);
    drop(AttemptLease::try_maintenance(dir).unwrap());
}

fn claim_one(dir: &Utf8Path) -> queue::ClaimedPrompt {
    let item = queue::enqueue_prompt(dir, prompt(dir).input, vec![]).unwrap();
    let claimed = queue::claim_queued_prompt(dir, &item.id).unwrap();
    assert_eq!(claimed.prompt_id, item.prompt_id);
    assert!(queue::has_dispatch_in_progress(dir).unwrap());
    assert!(AttemptLease::try_maintenance(dir).is_err());
    claimed
}

#[test]
fn queue_missing_history_allows_unaccepted_release_and_an_uninterrupted_execution_handoff() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let item = claim_one(dir);
    let path = dir.join(SNAPSHOT);
    let mut submission = prompt(dir);
    submission.turn_id = item.prompt_id.clone();
    assert!(inspect_session_turn(&path, &submission).unwrap().is_none());
    let AcpTurnExecutionClaim::Claimed(owner) =
        admit_session_turn_for_execution(&path, &submission).unwrap()
    else {
        panic!("missing claim")
    };
    assert!(queue::settle_dispatching_prompt(dir, &item.prompt_id).unwrap());
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    assert!(AttemptLease::try_maintenance(dir).is_err());
    release_session_execution(&path, &owner);
    reconcile_orphaned_session_turn(&path).unwrap().unwrap();
    let durable = queue::read_prompt_queue_snapshot(dir).unwrap();
    assert!(durable.auto_dispatch_suspended);
    assert_eq!(durable.items[0].state, queue::QueuedPromptState::Queued);
    assert!(matches!(
        queue::claim_next_for_auto_dispatch(dir, durable.revision).unwrap(),
        queue::AutoClaimResult::Suspended
    ));
}

#[test]
fn queue_unreadable_timeline_does_not_mean_the_prompt_was_not_delivered() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let item = claim_one(dir);
    let path = queue::queue_path(dir);
    let bytes = fs::read(&path).unwrap();
    fs::write(dir.join("acp.timeline.jsonl"), [0; 123]).unwrap();
    let settled = queue::settle_dispatching_prompt(dir, &item.prompt_id);
    assert!(
        settled.is_err(),
        "assumed failed delivery from unreadable history"
    );
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    drop(AttemptLease::try_maintenance(dir).unwrap());
    assert!(queue::load_prompt_queue(dir).is_err());
    assert!(fs::read(path).unwrap() == bytes);
}

#[test]
fn queue_terminal_recovery_cannot_assign_a_new_id_when_the_old_receipt_is_uncertain() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let item = claim_one(dir);
    let path = queue::queue_path(dir);
    let bytes = fs::read(&path).unwrap();
    fs::create_dir(dir.join("acp.timeline.jsonl")).unwrap();
    let recovery = queue::recover_terminal_dispatch(dir, &item);
    assert!(
        recovery.is_err(),
        "reclaimed a prompt with unverified receipt"
    );
    assert!(fs::read(path).unwrap() == bytes);
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    drop(AttemptLease::try_maintenance(dir).unwrap());
}

#[test]
fn queue_settlement_error_releases_only_the_finished_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let first = claim_one(dir);
    let second = claim_one(dir);
    let path = queue::queue_path(dir);
    let original = dir.join("original-queue");
    fs::rename(&path, &original).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(queue::settle_dispatching_prompt(dir, &first.prompt_id).is_err());
    assert!(queue::has_dispatch_in_progress(dir).unwrap());
    assert!(AttemptLease::try_maintenance(dir).is_err());
    fs::remove_dir(&path).unwrap();
    fs::rename(original, &path).unwrap();
    assert!(queue::settle_dispatching_prompt(dir, &second.prompt_id).unwrap());
    assert!(
        !queue::has_dispatch_in_progress(dir).unwrap(),
        "a failed settlement retained the process lease"
    );
    drop(AttemptLease::try_maintenance(dir).unwrap());
    let durable = queue::read_prompt_queue_snapshot(dir).unwrap();
    assert_eq!(
        durable.items[0].state,
        queue::QueuedPromptState::Dispatching
    );
    assert_eq!(durable.items[1].state, queue::QueuedPromptState::Queued);
}

fn queue_terminal_item(dir: &Utf8Path) -> queue::QueuedPrompt {
    let item = queue::enqueue_prompt(dir, prompt(dir).input, vec![]).unwrap();
    fs::write(
        dir.join(SNAPSHOT),
        json!({
            "turnId": item.prompt_id,
            "latestTurnStatus": "failed",
            "liveTurnActivity": "idle"
        })
        .to_string(),
    )
    .unwrap();
    item
}

#[test]
fn queue_manual_retry_checks_the_receipt_before_claiming_or_resuming() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let item = queue_terminal_item(dir);
    let stopped = queue::suspend_auto_dispatch(dir, queue::SuspensionReason::Stopped).unwrap();
    fs::write(dir.join("acp.timeline.index.json"), b"{").unwrap();
    let path = queue::queue_path(dir);
    let bytes = fs::read(&path).unwrap();
    assert!(queue::claim_queued_prompt(dir, &item.id).is_err());
    assert!(fs::read(&path).unwrap() == bytes);
    assert!(queue::auto_dispatch_is_suspended(dir));
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    drop(AttemptLease::try_maintenance(dir).unwrap());

    fs::remove_file(dir.join("acp.timeline.index.json")).unwrap();
    let retried = queue::claim_queued_prompt(dir, &item.id).unwrap();
    assert_eq!(retried.id, item.id);
    assert_ne!(retried.prompt_id, item.prompt_id);
    assert_eq!(queue::current_revision(dir).unwrap(), stopped + 1);
    assert!(!queue::auto_dispatch_is_suspended(dir));
    retried.settle(dir).unwrap();
}

#[test]
fn queue_auto_claim_cannot_bypass_an_unverifiable_terminal_item() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let item = queue_terminal_item(dir);
    let revision = queue::current_revision(dir).unwrap();
    fs::write(dir.join("acp.timeline.index.json"), b"{").unwrap();
    let path = queue::queue_path(dir);
    let bytes = fs::read(&path).unwrap();
    assert!(queue::claim_next_for_auto_dispatch(dir, revision).is_err());
    assert!(fs::read(&path).unwrap() == bytes);
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    drop(AttemptLease::try_maintenance(dir).unwrap());

    fs::remove_file(dir.join("acp.timeline.index.json")).unwrap();
    let queue::AutoClaimResult::Claimed(retried) =
        queue::claim_next_for_auto_dispatch(dir, revision).unwrap()
    else {
        panic!("expected the original FIFO slot to be retried");
    };
    assert_eq!(retried.id, item.id);
    assert_ne!(retried.prompt_id, item.prompt_id);
    assert_eq!(queue::current_revision(dir).unwrap(), revision + 1);
    retried.settle(dir).unwrap();
}

#[test]
fn queue_user_priority_cannot_clear_a_pause_with_an_unverifiable_terminal_item() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    queue_terminal_item(dir);
    queue::suspend_auto_dispatch(dir, queue::SuspensionReason::Stopped).unwrap();
    fs::write(dir.join("acp.timeline.index.json"), b"{").unwrap();
    let path = queue::queue_path(dir);
    let bytes = fs::read(&path).unwrap();
    assert!(queue::mark_user_priority(dir).is_err());
    assert!(fs::read(&path).unwrap() == bytes);
    assert!(queue::auto_dispatch_is_suspended(dir));
    drop(AttemptLease::try_maintenance(dir).unwrap());
    queue::clear_auto_dispatch_suspension(dir).unwrap();
}

#[test]
fn queue_user_priority_leaves_missing_or_idle_storage_alone() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = queue::queue_path(dir);
    queue::request_auto_dispatch_suspension(dir).unwrap();
    assert_eq!(queue::mark_user_priority(dir).unwrap(), 0);
    assert!(!path.exists());
    assert!(!queue::auto_dispatch_is_suspended(dir));

    let revision = queue::suspend_auto_dispatch(dir, queue::SuspensionReason::Stopped).unwrap();
    assert_eq!(queue::mark_user_priority(dir).unwrap(), revision + 1);
    assert!(!queue::auto_dispatch_is_suspended(dir));
    let bytes = fs::read(&path).unwrap();
    assert_eq!(queue::mark_user_priority(dir).unwrap(), revision + 1);
    assert!(fs::read(path).unwrap() == bytes);
}

#[test]
fn queue_fresh_claims_do_not_require_receipts_from_an_unrelated_turn() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let first = queue::enqueue_prompt(dir, "first".to_owned(), vec![]).unwrap();
    let next = queue::enqueue_prompt(dir, "next".to_owned(), vec![]).unwrap();
    fs::write(
        dir.join(SNAPSHOT),
        json!({
            "turnId": TURN,
            "latestTurnStatus": "failed",
            "liveTurnActivity": "idle"
        })
        .to_string(),
    )
    .unwrap();
    fs::create_dir(dir.join("acp.timeline.jsonl")).unwrap();
    let revision = queue::mark_user_priority(dir).unwrap();
    let queue::AutoClaimResult::Claimed(auto) =
        queue::claim_next_for_auto_dispatch(dir, revision).unwrap()
    else {
        panic!("expected a fresh automatic claim");
    };
    let manual = queue::claim_queued_prompt(dir, &next.id).unwrap();
    assert_eq!(auto.prompt_id, first.prompt_id);
    assert_eq!(manual.prompt_id, next.prompt_id);
    fs::remove_dir(dir.join("acp.timeline.jsonl")).unwrap();
    auto.settle(dir).unwrap();
    manual.settle(dir).unwrap();
    drop(AttemptLease::try_maintenance(dir).unwrap());
}

#[test]
fn queue_reentry_never_bypasses_an_unverified_abandoned_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let abandoned = claim_one(dir);
    let next = queue::enqueue_prompt(dir, prompt(dir).input, vec![]).unwrap();
    let revision = queue::current_revision(dir).unwrap();
    let path = queue::queue_path(dir);
    let bytes = fs::read(&path).unwrap();
    fs::write(dir.join("acp.timeline.index.json"), b"{").unwrap();
    assert!(abandoned.settle(dir).is_err());
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    assert!(queue::claim_next_for_auto_dispatch(dir, revision).is_err());
    assert!(queue::claim_queued_prompt(dir, &next.id).is_err());
    assert!(queue::mark_user_priority(dir).is_err());
    assert!(queue::resume_auto_dispatch(dir).is_err());
    assert!(queue::set_dispatch_mode(dir, queue::DispatchMode::Auto).is_err());
    assert!(fs::read(path).unwrap() == bytes);
    assert!(!queue::has_dispatch_in_progress(dir).unwrap());
    drop(AttemptLease::try_maintenance(dir).unwrap());
}

#[test]
fn queue_verified_terminal_receipt_is_retired_before_manual_or_automatic_dispatch() {
    use gold_band::acp::events::{append_timeline_patch, user_prompt_event};
    for manual in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(temp.path()).unwrap();
        let item = queue_terminal_item(dir);
        let next = queue::enqueue_prompt(dir, "next".to_owned(), vec![]).unwrap();
        let event = user_prompt_event(
            1,
            "session".into(),
            item.content,
            Some(item.prompt_id),
            false,
            vec![],
        );
        append_timeline_patch(
            &dir.join("acp.timeline.jsonl"),
            event.id.clone(),
            event.seq,
            &event,
        )
        .unwrap();
        if manual {
            let stopped =
                queue::suspend_auto_dispatch(dir, queue::SuspensionReason::Stopped).unwrap();
            assert_eq!(
                queue::claim_queued_prompt(dir, &item.id),
                Err(queue::PromptQueueError::NotFound)
            );
            let remaining = queue::read_prompt_queue_snapshot(dir).unwrap();
            assert_eq!(remaining.revision, stopped + 1);
            assert_eq!(remaining.items, [next]);
            assert_eq!(
                remaining.suspension_reason,
                Some(queue::SuspensionReason::Stopped)
            );
            assert!(queue::auto_dispatch_is_suspended(dir));
            queue::clear_auto_dispatch_suspension(dir).unwrap();
        } else {
            let revision = queue::current_revision(dir).unwrap();
            let queue::AutoClaimResult::Claimed(claimed) =
                queue::claim_next_for_auto_dispatch(dir, revision).unwrap()
            else {
                panic!("expected the next queued item");
            };
            assert_eq!(claimed.id, next.id);
            assert_eq!(queue::current_revision(dir).unwrap(), revision + 1);
            claimed.settle(dir).unwrap();
        }
        assert!(!queue::has_dispatch_in_progress(dir).unwrap());
        drop(AttemptLease::try_maintenance(dir).unwrap());
    }
}

// Deliberately hold both logs without sharing. This tests the lifecycle API's
// independence of unreadable storage, not the cost of repairing the logs.
#[cfg(windows)]
#[test]
#[ignore = "run alone with --release --ignored --exact --nocapture for process-wide I/O counters"]
fn measure_lifecycle_reentry() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS,
    };
    fn bytes() -> u64 {
        // SAFETY: the pseudo-handle is always valid, output is an initialized IO_COUNTERS.
        unsafe {
            let mut counters: IO_COUNTERS = std::mem::zeroed();
            assert_ne!(GetProcessIoCounters(GetCurrentProcess(), &mut counters), 0);
            counters.ReadTransferCount
        }
    }
    fn measure<T>(f: impl FnOnce() -> T) -> (T, (u128, u64)) {
        let initial = bytes();
        let start = Instant::now();
        let output = f();
        (output, (start.elapsed().as_micros(), bytes() - initial))
    }
    fn report(label: &str, mut samples: Vec<(u128, u64)>) {
        let first = samples.remove(0);
        let bytes: u64 = samples.iter().map(|s| s.1).sum();
        samples.sort_unstable();
        eprintln!(
            "{label} first_us={} first_read_bytes={} n={} p50_us={} p95_us={} total_read_bytes={bytes}",
            first.0,
            first.1,
            samples.len(),
            samples[19].0,
            samples[37].0
        );
    }
    for size in [2_349_303_u64, 8 << 20, 64 << 20] {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(temp.path()).unwrap();
        let path = dir.join(SNAPSHOT);
        run_observer(dir, "leave-executing");
        let exclusive = |name: &str| {
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(0)
                .open(dir.join(name))
                .unwrap();
            file.set_len(size).unwrap();
            file
        };
        let _timeline = exclusive("acp.timeline.jsonl");
        let _raw = exclusive("acp.raw.jsonl");
        let (current, first) = measure(|| read_lifecycle_header_snapshot(&path).unwrap().unwrap());
        let snapshot = fs::read(&path).unwrap();
        let expected = gold_band::acp::events::AcpLifecycleOwner {
            turn_id: current.turn_id.unwrap(),
            operation_id: current.operation_id.unwrap(),
            revision: current.revision,
        };
        let mut reads = vec![first];
        let mut checks = Vec::new();
        for i in 0..=40 {
            if i > 0 {
                fs::write(&path, &snapshot).unwrap();
                let (fresh, sample) =
                    measure(|| read_lifecycle_header_snapshot(&path).unwrap().unwrap());
                assert_eq!(fresh.revision, expected.revision);
                reads.push(sample);
            }
            let (settled, sample) = measure(|| {
                let lease = gold_band::acp::ownership::AttemptLease::try_maintenance(dir).unwrap();
                gold_band::acp::events::reconcile_orphaned_session_turn_under_lease(
                    &lease, &path, &expected,
                )
                .unwrap()
                .unwrap()
            });
            assert_eq!(settled.revision, expected.revision + 1);
            assert_eq!(settled.stop_reason.as_deref(), Some("process-interrupted"));
            checks.push(sample);
        }
        eprintln!("per_log_bytes={size} snapshot_bytes={}", snapshot.len());
        report("snapshot", reads);
        report("reconcile", checks);
    }
}
