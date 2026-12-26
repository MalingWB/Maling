use super::*;
use crate::acp::branches::ROOT_BRANCH_ID;
use crate::acp::ownership::AttemptLease;
use crate::acp::timeline::maintenance::{
    Fault, LogKind, LogTarget, RepairEvidence, RepairState, check_write, inject_failure, inspect,
    repair, resume_with_evidence, status,
};
use std::sync::atomic::AtomicBool;

mod incident;
mod independent;
mod pending;
mod restart;

fn resume(
    target: &LogTarget<'_>,
) -> anyhow::Result<crate::acp::timeline::maintenance::RepairResult> {
    resume_with_evidence(target, evidence)
}

fn prepared_root(dir: &tempfile::TempDir) -> &Utf8Path {
    let root = Utf8Path::from_path(dir.path()).unwrap();
    crate::acp::branches::initialize_standalone_agent_timeline_storage(root).unwrap();
    root
}

fn evidence(_: &AtomicBool) -> anyhow::Result<RepairEvidence> {
    Ok(RepairEvidence {
        revision: 17,
        digest: blake3::hash(b"verified-effects").to_hex().to_string(),
        side_effect_seq: 11_318,
        history_only: false,
        facts: Default::default(),
    })
}

fn target(lease: &AttemptLease, kind: LogKind) -> LogTarget<'_> {
    LogTarget {
        lease,
        kind,
        branch_id: ROOT_BRANCH_ID,
        scope_digest: "8798db48f2d1749f945a887c20219a537b7d6d93fd25b5a49549cc5863223cad",
    }
}

fn inspected_token(target: &LogTarget<'_>) -> String {
    let result = inspect(target, evidence, &AtomicBool::new(false)).unwrap();
    assert!(result.can_repair);
    result.token.unwrap()
}

#[test]
#[ignore = "production library measurement of inspection, maintenance lease and confirmed publication"]
fn acp_maintenance_release_publication_benchmark() {
    for (kind, total, good) in [
        (LogKind::Raw, 1_876_592, 1_829_962),
        (LogKind::Timeline, 2_349_303, 2_300_802),
        (LogKind::Timeline, 8 << 20, 2_300_802),
        (LogKind::Timeline, 8 << 20, (8 << 20) - 48_501),
        (LogKind::Timeline, 64 << 20, 2_300_802),
        (LogKind::Timeline, 64 << 20, (64 << 20) - 48_501),
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = match kind {
            LogKind::Timeline => root.join("acp.timeline.jsonl"),
            LogKind::Raw => root.join("acp.raw.jsonl"),
        };
        match kind {
            LogKind::Timeline => write_timeline_sample(&path, total, total - good),
            LogKind::Raw => write_raw_sample(&path, total, total - good),
        }
        let original = digest(&path);
        let mut inspections = Vec::new();
        let mut lock_us = Vec::new();
        let mut token = String::new();
        for _ in 0..20 {
            let acquire = Instant::now();
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let start = Instant::now();
            let checked =
                inspect(&target(&lease, kind), evidence, &AtomicBool::new(false)).unwrap();
            inspections.push(start.elapsed().as_micros());
            drop(lease);
            lock_us.push(acquire.elapsed().as_micros());
            assert_eq!(checked.damage_offset, good);
            token = checked.token.unwrap();
        }
        inspections.sort_unstable();
        lock_us.sort_unstable();
        assert_eq!(digest(&path), original);
        let start = Instant::now();
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let done = repair(&target(&lease, kind), &token, evidence).unwrap();
        drop(lease);
        let repair_us = start.elapsed().as_micros();
        assert_eq!(done.state, RepairState::Repaired);
        assert_eq!(path.metadata().unwrap().len(), good);
        eprintln!(
            "kind={kind:?} total={total} valid={good} inspect_p95_us={} lease_p95_us={} repair_us={repair_us}",
            inspections[18], lock_us[18]
        );
    }
}

#[test]
fn acp_maintenance_branch_receipts_do_not_unlock_or_overwrite_each_other() {
    use crate::acp::branches::branch_timeline_path;
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let root_log = root.join("acp.timeline.jsonl");
    let branch_id = "agent-0123456789abcdef0123456789abcdef";
    let branch_log = branch_timeline_path(root, branch_id);
    let mut child = TimelineStore::open(branch_log.clone(), Default::default()).unwrap();
    let mut first = event("child", 8, "response");
    first.raw = Some(json!({"_meta":{"goldBandConversation":{"branchId":branch_id}}}));
    child.upsert(8, &first).unwrap();
    child.force_checkpoint().unwrap();
    drop(child);
    damaged_timeline(&root_log, 32, 321);
    let token = {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let root_target = target(&lease, LogKind::Timeline);
        let token = inspected_token(&root_target);
        let child_target = LogTarget {
            branch_id,
            ..target(&lease, LogKind::Timeline)
        };
        assert!(repair(&child_target, &token, evidence).is_err());
        assert!(repair(&root_target, &token, evidence).unwrap().history_only);
        token
    };
    let before = timeline_digests(&root_log);
    append(&branch_log, &[0; 321]);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = LogTarget {
        branch_id,
        ..target(&lease, LogKind::Timeline)
    };
    let checked = inspect(&selected, evidence, &AtomicBool::new(false)).unwrap();
    assert!(checked.can_repair && checked.history_only);
    assert!(
        repair(&selected, &checked.token.unwrap(), evidence)
            .unwrap()
            .history_only
    );
    assert_eq!(
        repair(&target(&lease, LogKind::Timeline), &token, evidence)
            .unwrap()
            .state,
        RepairState::AlreadyCompleted
    );
    assert_eq!(timeline_digests(&root_log), before);
    for id in [ROOT_BRANCH_ID, branch_id] {
        let state = status(root, id, LogKind::Timeline).unwrap();
        assert!(state.history_only && state.repaired && !state.pending);
    }
}

#[test]
fn acp_maintenance_refuses_untrusted_file_links_and_third_party_publications() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    damaged_timeline(&path, 64, 512);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    for linked in [&path, &timeline_index_path(&path)] {
        let alias = root.join("untrusted-alias");
        std::fs::hard_link(linked, &alias).unwrap();
        assert!(inspect(&selected, evidence, &AtomicBool::new(false)).is_err());
        std::fs::remove_file(alias).unwrap();
    }
    let token = inspected_token(&selected);
    inject_failure(Fault::AfterLogReplace);
    assert!(repair(&selected, &token, evidence).is_err());
    append(&path, b"\nforeign\n");
    let before = timeline_digests(&path);
    assert!(resume(&selected).is_err());
    assert_eq!(timeline_digests(&path), before);
    assert!(check_write(root, LogKind::Timeline).is_err());
}

#[test]
fn acp_maintenance_raw_publication_is_independent_and_restartable() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    let raw = root.join("acp.raw.jsonl");
    damaged_timeline(&path, 32, 0);
    let timeline = timeline_digests(&path);
    write_raw_sample(&raw, 1_876_592, 46_630);
    let original = std::fs::read(&raw).unwrap();
    let token = {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Raw);
        let checked = inspect(&selected, evidence, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            (
                checked.retained_records,
                checked.damage_offset,
                checked.damage_bytes
            ),
            (5_878, 1_829_962, 46_630)
        );
        assert!(checked.can_repair && !checked.history_only);
        assert_eq!(std::fs::read(&raw).unwrap(), original);
        let token = checked.token.unwrap();
        inject_failure(Fault::AfterLogReplace);
        assert!(repair(&selected, &token, evidence).is_err());
        token
    };
    assert!(check_write(root, LogKind::Raw).is_err());
    assert!(check_write(root, LogKind::Timeline).is_ok());
    assert_eq!(timeline_digests(&path), timeline);
    assert!(std::fs::read(&raw).unwrap() == original[..1_829_962]);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Raw);
    let recovered = resume(&selected).unwrap();
    assert!(!recovered.history_only);
    assert_eq!(recovered.generation, None);
    assert_eq!(recovered.state, RepairState::Repaired);
    assert_eq!(
        repair(&selected, &token, evidence).unwrap().state,
        RepairState::AlreadyCompleted
    );
    assert_eq!(timeline_digests(&path), timeline);
    assert!(check_write(root, LogKind::Raw).is_ok());
}

#[test]
fn acp_maintenance_rejects_cancelled_unowned_or_migrating_targets_and_bad_indexes() {
    for problem in [
        "cancelled",
        "writer",
        "schema",
        "bad-index",
        "generation",
        "offset",
        "prefix",
        "locator",
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        damaged_timeline(&path, 64, 512);
        let sidecar = timeline_index_path(&path);
        let mut index: Value = crate::storage::read_json(&sidecar).unwrap();
        match problem {
            "schema" => crate::storage::write_json(
                &root.join("node.json"),
                &json!({"acpStorageSchemaVersion":0}),
            )
            .unwrap(),
            "bad-index" => std::fs::write(&sidecar, b"{").unwrap(),
            "generation" => index["generation"] = json!(u64::MAX),
            "offset" => index["coveredOffset"] = json!(path.metadata().unwrap().len()),
            "prefix" => index["coveredPrefixFingerprint"] = json!(1),
            "locator" => index["itemLocators"]["record-5"]["offset"] = json!(2),
            _ => {}
        }
        if matches!(problem, "generation" | "offset" | "prefix" | "locator") {
            crate::storage::write_json(&sidecar, &index).unwrap();
        }
        let before = timeline_digests(&path);
        let lease = if problem == "writer" {
            AttemptLease::try_write(root).unwrap()
        } else {
            AttemptLease::try_maintenance(root).unwrap()
        };
        let selected = target(&lease, LogKind::Timeline);
        let result = inspect(
            &selected,
            evidence,
            &AtomicBool::new(problem == "cancelled"),
        );
        assert!(
            result.is_err() || result.is_ok_and(|view| !view.can_repair && view.token.is_none()),
            "{problem}"
        );
        assert_eq!(timeline_digests(&path), before);
    }
}

#[test]
fn acp_maintenance_unconflicted_prefix_can_advance_only_from_the_verified_watermark() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    damaged_timeline(&path, 32, 0);
    let mut old = TimelineStore::open(path.clone(), Default::default()).unwrap();
    let prior = old.generation();
    append(&path, &[0; 512]);
    let safe = |cancelled: &AtomicBool| {
        let mut current = evidence(cancelled)?;
        current.side_effect_seq = 11_317;
        Ok(current)
    };
    {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Timeline);
        let view = inspect(&selected, safe, &AtomicBool::new(false)).unwrap();
        assert!(view.can_repair && !view.history_only);
        let done = repair(&selected, &view.token.unwrap(), safe).unwrap();
        assert_eq!(done.generation, Some(prior + 1));
        assert!(!done.history_only);
    }
    check_write(root, LogKind::Timeline).unwrap();
    let recovered = read_indexed_runtime_restore(&path).unwrap();
    assert_eq!(recovered.latest_seq, 11_317);
    old.upsert(11_318, &event("new", 11_318, "user initiated"))
        .unwrap();
    old.force_checkpoint().unwrap();
    assert_eq!(old.generation(), prior + 1);
    assert_eq!(
        read_indexed_runtime_restore(&path).unwrap().latest_seq,
        11_318
    );
}

#[test]
fn acp_maintenance_exact_prefix_is_published_once_and_watermark_conflict_survives_restart() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    let raw = root.join("acp.raw.jsonl");
    write_timeline_sample(&path, 2_349_303, 48_501);
    write_raw_sample(&raw, 1_876_592, 46_630);
    let raw_before = digest(&raw);
    let before = timeline_digests(&path);
    let original = std::fs::read(&path).unwrap();
    let inspection = {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        inspect(
            &target(&lease, LogKind::Timeline),
            evidence,
            &AtomicBool::new(false),
        )
        .unwrap()
    };
    assert!(inspection.can_repair && inspection.history_only);
    assert_eq!(
        (inspection.damage_offset, inspection.damage_bytes),
        (2_300_802, 48_501)
    );
    assert_eq!(
        (inspection.retained_records, inspection.latest_seq),
        (510, 11_317)
    );
    assert_eq!(timeline_digests(&path), before);
    let token = inspection.token.unwrap();
    for expected in [RepairState::Repaired, RepairState::AlreadyCompleted] {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let result = repair(&target(&lease, LogKind::Timeline), &token, evidence).unwrap();
        assert_eq!(result.state, expected);
        assert!(result.history_only);
        assert_eq!(result.generation, Some(2));
    }
    assert!(std::fs::read(&path).unwrap() == original[..2_300_802]);
    let index: Value = crate::storage::read_json(&timeline_index_path(&path)).unwrap();
    assert_eq!(index["generation"], 2);
    assert_eq!(index["coveredRevision"], 11_317);
    assert_eq!(index["eventCount"], 510);
    assert_eq!(index["itemLocators"].as_object().unwrap().len(), 48);
    assert_eq!(digest(&raw), raw_before);
    let state = status(
        root,
        "agent-0123456789abcdef0123456789abcdef",
        LogKind::Timeline,
    )
    .unwrap();
    assert!(state.history_only && !state.pending && !state.repaired);
    assert!(check_write(root, LogKind::Timeline).is_err());
    let first = read_indexed_timeline_page(&path, None, None, None, 1).unwrap();
    assert!(first.diagnostic.is_none());
    assert_eq!(first.covered_revision, 11_317);

    // Losing one piece of the publication cannot reset the attempt's
    // watermark. A different branch must not evade the restriction either.
    let authority = LogKind::Timeline.record_path(root);
    std::fs::remove_file(authority).unwrap();
    assert!(check_write(root, LogKind::Timeline).is_err());
    assert!(check_write(root, LogKind::Raw).is_ok());
    for branch in [ROOT_BRANCH_ID, "agent-0123456789abcdef0123456789abcdef"] {
        assert!(
            status(root, branch, LogKind::Timeline)
                .unwrap()
                .history_only
        );
    }
    assert_eq!(
        read_indexed_timeline_page(&path, None, None, None, 1)
            .unwrap()
            .covered_revision,
        11_317
    );
    assert_eq!(digest(&raw), raw_before);
}

#[test]
fn acp_maintenance_rejects_nonzero_damage_and_superseded_corruption_before_publishing() {
    for case in [
        "empty", "all-zero", "mixed", "interior", "old", "no-lf", "json", "utf8", "unknown",
        "branch",
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        let mut bytes = damaged_timeline(&path, 128, 0);
        match case {
            "empty" => bytes.clear(),
            "all-zero" => bytes.fill(0),
            "mixed" => bytes.extend_from_slice(b"\0\0A\0"),
            "interior" => bytes.extend_from_slice(b"\0\0\n"),
            "old" => {
                // The first row is superseded long before the last 4 KiB sampled by the index.
                bytes[1] = 0;
                bytes.extend_from_slice(b"\0\0");
            }
            "no-lf" => {
                assert_eq!(bytes.pop(), Some(b'\n'));
            }
            "json" => bytes.extend_from_slice(b"{\"item\":"),
            "utf8" => bytes.extend_from_slice(b"{\"item\":\"\xe4\xb8"),
            "unknown" => bytes.extend_from_slice(b"{\"unknown\":1}\n\0"),
            "branch" => {
                let mut patch = sample_patch(511, "foreign");
                patch.item.raw = Some(json!({"_meta":{"goldBandConversation":{
                    "branchId":"agent-0123456789abcdef0123456789abcdef"
                }}}));
                serde_json::to_writer(&mut bytes, &patch).unwrap();
                bytes.extend_from_slice(b"\n\0");
            }
            _ => unreachable!(),
        }
        std::fs::write(&path, bytes).unwrap();
        let before = timeline_digests(&path);
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Timeline);
        if let Ok(result) = inspect(&selected, evidence, &AtomicBool::new(false)) {
            assert!(!result.can_repair && result.token.is_none(), "{case}");
        }
        assert!(repair(&selected, "unissued", evidence).is_err(), "{case}");
        assert_eq!(timeline_digests(&path), before, "{case}");
    }
}

#[test]
fn acp_maintenance_does_not_replace_files_after_an_expired_check() {
    for case in [
        "scope",
        "turn",
        "effects",
        "source",
        "same-bytes-replacement",
        "index",
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        damaged_timeline(&path, 64, 513);
        let token = {
            let lease = AttemptLease::try_maintenance(root).unwrap();
            inspected_token(&target(&lease, LogKind::Timeline))
        };
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let mut selected = target(&lease, LogKind::Timeline);
        match case {
            "scope" => {
                selected.scope_digest =
                    "7798db48f2d1749f945a887c20219a537b7d6d93fd25b5a49549cc5863223cad"
            }
            "source" => append(&path, &[0]),
            "same-bytes-replacement" => {
                let bytes = std::fs::read(&path).unwrap();
                crate::storage::atomic_write_file(path.as_std_path(), |file| {
                    file.write_all(&bytes)
                })
                .unwrap();
            }
            "index" => append(&timeline_index_path(&path), b" "),
            "turn" | "effects" => {}
            _ => unreachable!(),
        }
        let before = timeline_digests(&path);
        let result = repair(&selected, &token, |cancelled| {
            let mut current = evidence(cancelled)?;
            if case == "turn" {
                current.revision += 1;
            }
            if case == "effects" {
                current.side_effect_seq += 1;
            }
            Ok(current)
        });
        assert!(result.is_err(), "{case}");
        assert_eq!(timeline_digests(&path), before);
    }
}

#[test]
fn acp_maintenance_before_publish_failures_preserve_original_files() {
    for point in [
        Fault::NoSpace,
        Fault::BackupWrite,
        Fault::BackupSync,
        Fault::CandidateSync,
        Fault::PendingWrite,
        Fault::BeforeLogReplace,
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        damaged_timeline(&path, 128, 1024);
        let before = timeline_digests(&path);
        let token = {
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let selected = target(&lease, LogKind::Timeline);
            let token = inspected_token(&selected);
            inject_failure(point);
            assert!(repair(&selected, &token, evidence).is_err(), "{point:?}");
            token
        };
        assert_eq!(timeline_digests(&path), before);
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Timeline);
        let result = resume(&selected).unwrap();
        if point == Fault::BeforeLogReplace {
            assert_eq!(result.state, RepairState::Unpublished);
            assert!(repair(&selected, &token, evidence).is_err());
        } else {
            assert_eq!(result.state, RepairState::NoPending);
        }
        assert_eq!(timeline_digests(&path), before);
    }
}

#[test]
fn acp_maintenance_reentry_only_finishes_confirmed_publications() {
    for point in [
        Fault::AfterLogReplace,
        Fault::AfterIndexReplace,
        Fault::BeforeComplete,
        Fault::AfterReceipt,
        Fault::AfterDecisionDigest,
    ] {
        let dir = tempdir().unwrap();
        let root = prepared_root(&dir);
        let path = root.join("acp.timeline.jsonl");
        let prefix = damaged_timeline(&path, 64, 4096);
        {
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let selected = target(&lease, LogKind::Timeline);
            let token = inspected_token(&selected);
            inject_failure(point);
            assert!(repair(&selected, &token, evidence).is_err(), "{point:?}");
        }
        assert_eq!(digest(&path), blake3::hash(&prefix));
        assert!(
            status(root, ROOT_BRANCH_ID, LogKind::Timeline)
                .unwrap()
                .pending
        );
        assert!(check_write(root, LogKind::Timeline).is_err());
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        {
            let lease = AttemptLease::try_maintenance(root).unwrap();
            let result = resume(&target(&lease, LogKind::Timeline)).unwrap();
            assert!(result.history_only);
            assert_eq!(result.generation, Some(2));
        }
        let after = timeline_digests(&path);
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let result = resume(&target(&lease, LogKind::Timeline)).unwrap();
        assert_eq!(result.state, RepairState::NoPending);
        assert_eq!(timeline_digests(&path), after);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        assert!(check_write(root, LogKind::Timeline).is_err());
        assert!(check_write(root, LogKind::Raw).is_ok());
    }
}

#[cfg(windows)]
#[test]
fn acp_maintenance_windows_share_conflict_never_deletes_the_source() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let path = root.join("acp.timeline.jsonl");
    damaged_timeline(&path, 128, 2048);
    let before = timeline_digests(&path);
    let lease = AttemptLease::try_maintenance(root).unwrap();
    let selected = target(&lease, LogKind::Timeline);
    let token = inspected_token(&selected);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(repair(&selected, &token, evidence).is_err());
    assert_eq!(timeline_digests(&path), before);
    drop(held);
    assert_eq!(resume(&selected).unwrap().state, RepairState::Unpublished);
    assert_eq!(timeline_digests(&path), before);
}
