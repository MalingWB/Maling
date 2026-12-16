use super::*;
use crate::acp::{
    events::{AcpAttemptPaths, AcpPromptSubmission, admit_session_turn_for_execution},
    evidence::collect,
    permission, prompt_queue,
    timeline::maintenance::MaintenanceError,
};
use std::{fs, time::Duration};

use fixtures::incident::{WHEN, record_mutation, seed};
const OBSERVER: &str = "acp_maintenance_incident_reopen_observer";

#[test]
fn acp_maintenance_incident_real_file_change_blocks_execution_after_restart() {
    let dir = tempdir().unwrap();
    let root = prepared_root(&dir);
    let paths = AcpAttemptPaths::from_attempt_dir(root.to_owned());
    let log = &paths.timeline;
    let (prompt, seq) = seed(root);
    write_raw_sample(&paths.raw, 1_876_592, 46_630);
    let original = fs::read(log).unwrap();
    let raw = fs::read(&paths.raw).unwrap();
    let before = timeline_digests(log);
    let index: Value = crate::storage::read_json(&timeline_index_path(log)).unwrap();
    assert_eq!(index["coveredOffset"], 712_349);
    assert_eq!(index["eventCount"], 271);
    assert_eq!(index["coveredRevision"], 5_331);
    // A pending signal survived but its Timeline entry did not. Verify the
    // same pending request cannot be answered after both logs are repaired.
    permission::write_pending_permission(
        root,
        "pending",
        "turn",
        &prompt.id,
        json!({}),
        WHEN.into(),
    )
    .unwrap();

    // A matched usage transaction alone must not make the test pass by
    // denying all repairs. Only the subsequent mutation invalidates this token.
    let inspect_timeline = |expected_seq| {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        inspect(
            &target(&lease, LogKind::Timeline),
            |cancel| {
                let current = collect(&lease, LogKind::Timeline, cancel)?;
                assert_eq!(current.side_effect_seq, expected_seq);
                assert!(!current.history_only);
                Ok(current)
            },
            &AtomicBool::new(false),
        )
        .unwrap()
    };
    let safe = inspect_timeline(seq);
    assert!(safe.can_repair && !safe.history_only);
    let store = record_mutation(root, &prompt);
    let effects = || {
        (
            digest(&paths.prompt_usage),
            digest(&store.mutation_journal_path()),
        )
    };
    let saved = effects();
    {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let error = repair(
            &target(&lease, LogKind::Timeline),
            &safe.token.unwrap(),
            |cancel| collect(&lease, LogKind::Timeline, cancel),
        )
        .unwrap_err();
        assert_eq!(
            error.downcast_ref(),
            Some(&MaintenanceError::RecheckRequired)
        );
    }
    let checked = inspect_timeline(11_318);
    assert!(checked.can_repair && checked.history_only);
    assert_eq!(
        (checked.retained_records, checked.latest_seq),
        (510, 11_317)
    );
    assert_eq!(
        (checked.damage_offset, checked.damage_bytes),
        (2_300_802, 48_501)
    );
    assert_eq!(timeline_digests(log), before);
    let token = checked.token.unwrap();
    for expected in [RepairState::Repaired, RepairState::AlreadyCompleted] {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let result = repair(&target(&lease, LogKind::Timeline), &token, |cancel| {
            collect(&lease, LogKind::Timeline, cancel)
        })
        .unwrap();
        assert_eq!(result.state, expected);
        assert!(result.history_only);
        assert_eq!(result.generation, Some(2));
    }
    assert!(fs::read(log).unwrap() == original[..2_300_802]);
    let index: Value = crate::storage::read_json(&timeline_index_path(log)).unwrap();
    assert_eq!(index["eventCount"], 271 + 239);
    assert_eq!(index["coveredRevision"], 11_317);
    assert_eq!(index["generation"], 2);
    assert!(fs::read(&paths.raw).unwrap() == raw);
    let published = timeline_digests(log);
    {
        let lease = AttemptLease::try_maintenance(root).unwrap();
        let selected = target(&lease, LogKind::Raw);
        let read = |cancel: &AtomicBool| collect(&lease, LogKind::Raw, cancel);
        let view = inspect(&selected, read, &AtomicBool::new(false)).unwrap();
        assert_eq!(view.retained_records, 5_878);
        assert!(
            !repair(&selected, &view.token.unwrap(), read)
                .unwrap()
                .history_only
        );
    }
    assert!(fs::read(&paths.raw).unwrap() == raw[..1_829_962]);
    let mut child = crate::process::background_command(std::env::current_exe().unwrap())
        .args(["--ignored", OBSERVER, "--nocapture"])
        .env("GOLD_BAND_HOME", root)
        .env("GOLD_BAND_TEST_INCIDENT", root)
        .current_dir(root)
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(exit) = child.try_wait().unwrap() {
            assert!(exit.success() && root.join(OBSERVER).exists());
            break;
        }
        if start.elapsed() >= Duration::from_secs(15) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("reopen observer stalled");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(timeline_digests(log), published);
    assert_eq!(effects(), saved);
    for content in [b"old".as_slice(), b"changed"] {
        let hash = blake3::hash(content);
        assert_eq!(digest(&store.blob_path(hash.to_hex().as_str())), hash);
    }
}

#[test]
#[ignore = "fresh process for the incident-scale repair test"]
fn acp_maintenance_incident_reopen_observer() {
    let Ok(dir) = std::env::var("GOLD_BAND_TEST_INCIDENT") else {
        return;
    };
    let root = Utf8Path::new(&dir);
    assert_eq!(
        fs::canonicalize(root).unwrap(),
        fs::canonicalize(".").unwrap()
    );
    assert_eq!(std::env::var("GOLD_BAND_HOME").unwrap(), dir);
    let paths = AcpAttemptPaths::from_attempt_dir(root.to_owned());
    let view = status(root, ROOT_BRANCH_ID, LogKind::Timeline).unwrap();
    assert!(view.history_only && view.repaired && !view.pending);
    let page = read_indexed_timeline_page(&paths.timeline, None, None, None, 1).unwrap();
    assert!(page.diagnostic.is_none());
    assert_eq!(page.covered_revision, 11_317);
    check_write(root, LogKind::Raw).unwrap();
    let denied = |err: anyhow::Error| {
        assert_eq!(
            err.downcast_ref(),
            Some(&MaintenanceError::HistoryOnly),
            "{err:?}"
        );
    };
    denied(
        TimelineStore::open(paths.timeline, Default::default())
            .err()
            .unwrap(),
    );
    assert!(matches!(
        prompt_queue::enqueue_prompt(root, "new".to_owned(), vec![]),
        Err(prompt_queue::PromptQueueError::Storage)
    ));
    assert!(!prompt_queue::queue_path(root).exists());
    denied(
        permission::write_permission_response_if_pending(
            root,
            "pending",
            Some("allow".into()),
            false,
            WHEN.into(),
        )
        .unwrap_err(),
    );
    assert!(!permission::permission_response_file(root, "pending").exists());
    let submission = AcpPromptSubmission {
        turn_id: "new".into(),
        operation_id: "operation".into(),
        adapter_id: "codex-acp".into(),
        adapter_display_name: "Fixture".into(),
        cwd: root.to_string(),
        input: "new".to_owned().into(),
        attachment_paths: vec![],
        admitted_at: WHEN.into(),
    };
    denied(admit_session_turn_for_execution(&paths.snapshot, &submission).unwrap_err());
    assert!(!paths.snapshot.exists());
    fs::write(root.join(OBSERVER), b"verified").unwrap();
}
