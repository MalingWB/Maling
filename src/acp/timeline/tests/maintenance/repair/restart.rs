use super::*;
use crate::acp::timeline::maintenance::{MaintenanceError, inject_crash};
use std::time::Duration;

const FAULT_VAR: &str = "GOLD_BAND_TEST_ACP_MAINTENANCE_CRASH";
const CHILD_EXIT: i32 = 73;
const CHILD_NAME: &str = "acp_maintenance_isolated_crash_fixture";

#[test]
#[ignore = "private worker for acp_maintenance_process_exit_restarts_at_last_durable_boundary"]
fn acp_maintenance_isolated_crash_fixture() {
    let Ok(name) = std::env::var(FAULT_VAR) else {
        return;
    };
    let root = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    let point = match name.as_str() {
        "PendingWrite" => Fault::PendingWrite,
        "BeforeLogReplace" => Fault::BeforeLogReplace,
        "AfterLogReplace" => Fault::AfterLogReplace,
        "AfterIndexReplace" => Fault::AfterIndexReplace,
        "BeforeComplete" => Fault::BeforeComplete,
        "AfterReceipt" => Fault::AfterReceipt,
        "AfterDecisionDigest" => Fault::AfterDecisionDigest,
        _ => panic!("unrecognized fault"),
    };
    assert_eq!(
        root.canonicalize_utf8().unwrap(),
        Utf8Path::new(&std::env::var("GOLD_BAND_HOME").unwrap())
            .canonicalize_utf8()
            .unwrap()
    );
    let lease = AttemptLease::try_maintenance(&root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let token = inspected_token(&selected);
    inject_crash(point, CHILD_EXIT);
    let outcome = repair(&selected, &token, evidence);
    panic!("child failed to reach {point:?}: {outcome:?}");
}

#[test]
fn acp_maintenance_process_exit_restarts_at_last_durable_boundary() {
    for (point, expected) in [
        (Fault::PendingWrite, RepairState::NoPending),
        (Fault::BeforeLogReplace, RepairState::Unpublished),
        (Fault::AfterLogReplace, RepairState::Repaired),
        (Fault::AfterIndexReplace, RepairState::Repaired),
        (Fault::BeforeComplete, RepairState::Repaired),
        (Fault::AfterReceipt, RepairState::Repaired),
        (Fault::AfterDecisionDigest, RepairState::Repaired),
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        let prefix = damaged_timeline(&path, 64, 4096);
        let before = timeline_digests(&path);
        let mut worker = crate::process::background_command(std::env::current_exe().unwrap())
            .args(["--ignored", CHILD_NAME, "--nocapture"])
            .env(FAULT_VAR, format!("{point:?}"))
            .env("GOLD_BAND_HOME", root)
            .current_dir(root)
            .spawn()
            .unwrap();
        let started = Instant::now();
        loop {
            if let Some(exit) = worker.try_wait().unwrap() {
                assert_eq!(exit.code(), Some(CHILD_EXIT), "{point:?}");
                break;
            }
            if started.elapsed() >= Duration::from_secs(15) {
                worker.kill().unwrap();
                worker.wait().unwrap();
                panic!("isolated worker stalled at {point:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Timeline);
        let prior = digest(&path);
        let recovered = resume(&selected).unwrap();
        assert_eq!(recovered.state, expected);
        assert_eq!(prior, digest(&path), "resume rewrote log after {point:?}");
        assert_eq!(resume(&selected).unwrap().state, RepairState::NoPending);
        if expected == RepairState::Repaired {
            assert!(recovered.history_only);
            assert_eq!(recovered.generation, Some(2));
            assert_eq!(std::fs::read(&path).unwrap(), prefix);
        } else {
            assert_eq!(timeline_digests(&path), before);
            let new_token = inspected_token(&selected);
            assert_eq!(
                repair(&selected, &new_token, evidence).unwrap().state,
                RepairState::Repaired
            );
        }
    }
}

#[test]
fn acp_maintenance_checks_backup_integrity_and_rejects_conflicting_indices_before_resume() {
    for fault in [
        "missing-index",
        "foreign-index",
        "backup",
        "backup-index",
        "record",
        "candidate",
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        let index = timeline_index_path(&path);
        damaged_timeline(&path, 64, 1024);
        let original = timeline_digests(&path);
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Timeline);
        let token = inspected_token(&selected);
        inject_failure(Fault::AfterLogReplace);
        assert!(repair(&selected, &token, evidence).is_err());
        let backups = root
            .join(".acp-maintenance/timeline/root")
            .join(original.0.to_hex().as_str());
        let backup = backups.join("original.jsonl");
        let backup_index = backups.join(format!("{}.original.json", original.1.to_hex()));
        assert_eq!((digest(&backup), digest(&backup_index)), original);
        match fault {
            "backup" => append(&backup, b"x"),
            "backup-index" => append(&backup_index, b"x"),
            "record" => append(&root.join("acp.timeline.maintenance.json"), b"x"),
            "candidate" => append(&backups.join(format!("{token}.candidate.json")), b"x"),
            "foreign-index" => append(&index, b" "),
            "missing-index" => std::fs::remove_file(&index).unwrap(),
            _ => unreachable!(),
        }
        let published = digest(&path);
        if fault == "missing-index" {
            assert_eq!(resume(&selected).unwrap().generation, Some(2));
            assert_eq!(
                read_indexed_runtime_restore(&path).unwrap().latest_seq,
                11317
            );
        } else {
            let current = digest(&index);
            assert!(resume(&selected).is_err(), "{fault}");
            assert_eq!(current, digest(&index));
            assert!(check_write(root, LogKind::Timeline).is_err());
        }
        assert_eq!(published, digest(&path));
    }
}

#[test]
fn acp_maintenance_missing_generation_cannot_be_invented_and_clean_logs_never_issue_tokens() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    damaged_timeline(&path, 64, 0);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let clean = inspect(&selected, evidence, &AtomicBool::new(false)).unwrap();
    assert_eq!(clean.damage_bytes, 0);
    assert!(clean.token.is_none() && !clean.can_repair);
    append(&path, &[0; 70000]);
    std::fs::remove_file(timeline_index_path(&path)).unwrap();
    let before = digest(&path);
    let missing = inspect(&selected, evidence, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        (missing.retained_records, missing.damage_bytes),
        (510, 70000)
    );
    assert!(!missing.can_repair && missing.token.is_none());
    assert_eq!(digest(&path), before);
    assert!(!timeline_index_path(&path).exists());
}

#[test]
fn acp_maintenance_rechecks_effects_immediately_before_first_publication() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    damaged_timeline(&path, 64, 4096);
    let before = timeline_digests(&path);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let token = inspected_token(&selected);
    let calls = std::cell::Cell::new(0);
    let err = repair(&selected, &token, |cancelled| {
        let mut snapshot = evidence(cancelled)?;
        snapshot.revision += calls.get();
        calls.set(calls.get() + 1);
        Ok(snapshot)
    })
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<MaintenanceError>(),
        Some(&MaintenanceError::RecheckRequired)
    );
    assert_eq!(timeline_digests(&path), before);
    assert_eq!(resume(&selected).unwrap().state, RepairState::Unpublished);
    assert_eq!(timeline_digests(&path), before);
}
