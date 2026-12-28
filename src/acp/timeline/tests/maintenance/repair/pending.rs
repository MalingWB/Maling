use super::*;
use crate::acp::ownership::scope_digest;
use crate::acp::timeline::maintenance::check_write_under_lease;
use crate::storage::{GoldBandPaths, write_json};
use std::time::Duration;

const TASK: &str = "task-A";
const TASK_UUID: &str = "task-A-original";
const RUN: &str = "run-A";
const ROUND: &str = "round-A";
const NODE: &str = "worker-A";
const ATTEMPT: &str = "attempt-A";

fn interrupted_project(
    temp: &tempfile::TempDir,
    kind: LogKind,
) -> (GoldBandPaths, camino::Utf8PathBuf) {
    let root = Utf8Path::from_path(temp.path()).unwrap();
    let paths = GoldBandPaths::new(root);
    paths.provision_project_manifest().unwrap();
    let dir = paths.attempt_dir(TASK, RUN, ROUND, NODE, ATTEMPT);
    let version = crate::domain::VERSION;
    let timestamp = "2026-08-07T00:00:00Z";
    write_json(
        &paths.task_file(TASK),
        &json!({
            "version": version, "id": TASK, "uuid": TASK_UUID, "title":"pending"
        }),
    )
    .unwrap();
    write_json(&paths.run_file(TASK, RUN), &json!({
        "version": version, "id": RUN, "task_id": TASK, "task_uuid": TASK_UUID,
        "status": "completed", "outcome":"success",
        "started_at":timestamp,"updated_at":timestamp,"workflow_snapshot":"workflow.snapshot.json",
        "current_round":ROUND,"current_node":NODE,"current_attempt":ATTEMPT,
        "new_rounds_opened":0
    })).unwrap();
    write_json(
        &paths.round_file(TASK, RUN, ROUND),
        &json!({
            "version":version,"id":ROUND,"run_id":RUN,"index":1,"status":"completed",
            "outcome":"success","trigger":"initial","started_at":timestamp,
            "trace":[{"sequence":1,"node_id":NODE,"attempt_id":ATTEMPT,"entered_at":timestamp}]
        }),
    )
    .unwrap();
    write_json(
        &paths.node_file(TASK, RUN, ROUND, NODE, ATTEMPT),
        &json!({
            "version":version, "node_id":NODE, "node_type":"worker",
            "run_id":RUN,"round_id":ROUND,"attempt_id":ATTEMPT,
            "status":"completed","outcome":"success","started_at":timestamp,
            "finished_at":timestamp,"resolved_config":{},
            "acp_storage_schema_version":crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION
        }),
    )
    .unwrap();
    write_json(
        &dir.join("acp.snapshot.json"),
        &json!({
            "acpRevision":17,"liveTurnActivity":"idle","latestTurnStatus":"failed"
        }),
    )
    .unwrap();
    match kind {
        LogKind::Timeline => {
            use crate::acp::turn_files::{TurnFileCaptureConfig, TurnFileStore};
            let store = TurnFileStore::new(dir.clone(), TurnFileCaptureConfig::default());
            let count = store
                .capture_event_diffs(
                    "turn",
                    "prompt",
                    ROOT_BRANCH_ID,
                    "tool",
                    11_318,
                    timestamp,
                    &json!({"sessionUpdate":"tool_call_update","content":[
                        {"type":"diff","path":"demo.txt","oldText":"a","newText":"b"}
                    ]}),
                )
                .unwrap();
            assert_eq!(count, 1);
            damaged_timeline(&dir.join("acp.timeline.jsonl"), 64, 1024);
        }
        LogKind::Raw => write_raw_sample(&dir.join("acp.raw.jsonl"), 1_876_592, 46_630),
    }
    let lease = AttemptLease::try_maintenance(&dir).unwrap();
    let digest = scope_digest(&paths.project_id, Some(TASK_UUID), &dir, ROOT_BRANCH_ID).unwrap();
    let selected = LogTarget {
        scope_digest: &digest,
        ..target(&lease, kind)
    };
    let collect = |cancelled: &AtomicBool| crate::acp::evidence::collect(&lease, kind, cancelled);
    let inspected = inspect(&selected, collect, &AtomicBool::new(false)).unwrap();
    assert_eq!(inspected.history_only, kind == LogKind::Timeline);
    let token = inspected.token.unwrap();
    inject_failure(Fault::AfterLogReplace);
    assert!(repair(&selected, &token, collect).is_err());
    assert!(status(&dir, ROOT_BRANCH_ID, kind).unwrap().pending);
    (paths, dir)
}

fn revise_owner(paths: &GoldBandPaths, mode: &str) {
    let path = paths.run_file(TASK, RUN);
    let mut run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let seal = |id: &str| json!({"operationId":"handoff","successorRunId":id,"sealedAt":"2026-08-07T00:01:00Z"});
    let mut source = run.clone();
    source["id"] = json!("prior");
    source["uuid"] = json!("prior-uuid");
    source["rerun"] = json!({"sealedBy":seal(if mode == "stale" { "other" } else { RUN })});
    write_json(&paths.run_file(TASK, "prior"), &source).unwrap();
    if mode == "sealed" {
        run["rerun"] = json!({"sealedBy":seal("next")});
    } else {
        run["rerun"] = json!({"origin":{
            "operationId":"handoff","sourceRunId":"prior","sourceRunUuid":"prior-uuid",
            "sourceRoundId":ROUND,"sourceRoundIndex":1,"sourceNodeId":"prior-node",
            "sourceAttemptId":"prior-attempt","inheritedTraceSequence":1,"sourceAuthoringRevision":1
        }});
        let round = paths.round_file(TASK, RUN, ROUND);
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&round).unwrap()).unwrap();
        if mode != "inherited" {
            state["trace"][0]["sequence"] = json!(2);
            write_json(&round, &state).unwrap();
        }
    }
    write_json(&path, &run).unwrap();
}

#[test]
fn acp_maintenance_rechecks_source_seal_and_attempt_ownership_before_resuming() {
    use crate::execution_plan::{lock_key, try_acquire_plan_write};
    for mode in ["sealed", "inherited", "stale", "current"] {
        let temp = tempdir().unwrap();
        let kind = LogKind::Timeline;
        let (paths, dir) = interrupted_project(&temp, kind);
        revise_owner(&paths, mode);
        let evidence = || {
            [
                paths.run_file(TASK, RUN),
                paths.run_file(TASK, "prior"),
                paths.round_file(TASK, RUN, ROUND),
                dir.join("acp.timeline.jsonl"),
            ]
            .map(|p| digest(&p))
        };
        let before = evidence();
        let admit =
            || crate::app::try_begin_attempt_maintenance(&paths, TASK, RUN, ROUND, NODE, ATTEMPT);
        if mode == "current" {
            let current = lock_key(&paths, TASK, RUN);
            let prior = lock_key(&paths, TASK, "prior");
            for key in [&current, &prior] {
                let publishing = try_acquire_plan_write(key).unwrap();
                assert!(admit().is_err());
                drop(publishing);
            }
            let guard = admit().unwrap();
            assert!(try_acquire_plan_write(&current).is_err());
            assert!(try_acquire_plan_write(&prior).is_err());
            drop(guard);
        } else {
            assert!(admit().is_err(), "{mode}");
        }
        let writer = AttemptLease::try_write(&dir).unwrap();
        assert!(check_write_under_lease(&writer, kind).is_err());
        drop(writer);
        wait_until_released(&dir);
        let state = status(&dir, ROOT_BRANCH_ID, kind).unwrap();
        assert_eq!(state.pending, mode != "current", "{mode}");
        assert_eq!(state.repaired, mode == "current", "{mode}");
        assert_eq!(evidence(), before);
    }
}

fn wait_until_released(dir: &Utf8Path) {
    let key = dir.canonicalize_utf8().unwrap();
    let start = Instant::now();
    while crate::acp::ownership::pending::running(&key) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "worker did not release its lease"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(AttemptLease::try_maintenance(dir).is_ok());
}

#[test]
fn acp_maintenance_rejected_write_never_crosses_task_generation_or_live_owner() {
    for change_identity in [true, false] {
        let temp = tempdir().unwrap();
        let kind = LogKind::Timeline;
        let (paths, dir) = interrupted_project(&temp, kind);
        let task = paths.task_file(TASK);
        let snapshot = dir.join("acp.snapshot.json");
        let log = dir.join("acp.timeline.jsonl");
        let evidence = if change_identity { &task } else { &snapshot };
        let mut current: serde_json::Value =
            serde_json::from_slice(&std::fs::read(evidence).unwrap()).unwrap();
        if change_identity {
            current["uuid"] = json!("replacement-task");
        } else {
            current["liveTurnActivity"] = json!("running");
        }
        write_json(evidence, &current).unwrap();
        let before = (digest(&log), digest(evidence));
        let writer = AttemptLease::try_write(&dir).unwrap();
        assert!(check_write_under_lease(&writer, kind).is_err());
        drop(writer);
        wait_until_released(&dir);
        assert!(status(&dir, ROOT_BRANCH_ID, kind).unwrap().pending);
        assert_eq!((digest(&log), digest(evidence)), before);
    }
}

#[test]
fn acp_maintenance_only_the_last_rejected_writer_requests_confirmed_recovery() {
    for kind in [LogKind::Timeline, LogKind::Raw] {
        let temp = tempdir().unwrap();
        let (paths, dir) = interrupted_project(&temp, kind);
        let run = paths.run_file(TASK, RUN);
        let log = dir.join(if kind == LogKind::Timeline {
            "acp.timeline.jsonl"
        } else {
            "acp.raw.jsonl"
        });
        let before = (digest(&run), digest(&log));
        assert!(check_write(&dir, kind).is_err());
        assert!(!crate::acp::ownership::pending::running(
            &dir.canonicalize_utf8().unwrap()
        ));
        assert!(status(&dir, ROOT_BRANCH_ID, kind).unwrap().pending);
        let first = AttemptLease::try_write(&dir).unwrap();
        let second = AttemptLease::try_write(&dir).unwrap();
        assert!(check_write_under_lease(&first, kind).is_err());
        assert!(check_write_under_lease(&second, kind).is_err());
        drop(first);
        assert!(status(&dir, ROOT_BRANCH_ID, kind).unwrap().pending);
        assert!(AttemptLease::try_maintenance(&dir).is_err());
        drop(second);
        let start = Instant::now();
        while status(&dir, ROOT_BRANCH_ID, kind).unwrap().pending {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "rejected writer never resumed {kind:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        wait_until_released(&dir);
        assert_eq!((digest(&run), digest(&log)), before);
        let state = status(&dir, ROOT_BRANCH_ID, kind).unwrap();
        assert!(state.repaired);
        assert_eq!(state.history_only, kind == LogKind::Timeline);
    }
}
