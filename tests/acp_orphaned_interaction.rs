//! A pending request can reach disk before the corresponding Timeline item.
//! Exercise the desktop/IM command boundary with a real lost execution lease.
use camino::Utf8PathBuf;
use gold_band::{
    acp::{
        branches::initialize_standalone_agent_timeline_storage,
        elicitation::{self, ElicitationAction},
        events::{self, AcpPromptSubmission, AcpTurnExecutionClaim},
        interaction::{AcpPromptInteractionIdentity, AcpPromptInteractionKind},
        permission, prompt_queue,
    },
    app::{
        App,
        intervention::{
            InterventionAction, InterventionCommand, InterventionCommandService,
            InterventionCommandStatus, InterventionLocator, InterventionRequestIdentity,
            InterventionSettlement,
        },
    },
    domain::VERSION,
    process::background_command,
    storage::{read_json, write_json},
};
use serde_json::json;
use std::fs;

const LOST: i32 = 72;
const STEP: &str = "GB_TEST_INTERACTION_STEP";
const WHEN: &str = "2026-08-01T00:00:00Z";

#[test]
fn permission_signal_before_timeline_dies_with_orphaned_turn() {
    check("permission", false, "reopen");
}

#[test]
fn elicitation_signal_before_timeline_dies_with_orphaned_turn() {
    check("elicitation", false, "reopen");
}

#[test]
fn permission_after_host_exit_cannot_win_before_reconciliation() {
    check("permission", false, "before");
}

#[test]
fn elicitation_after_host_exit_cannot_win_before_reconciliation() {
    check("elicitation", false, "before");
}

#[test]
fn legacy_follow_up_without_execution_proof_cannot_accept_permission() {
    check("permission", false, "legacy");
}

#[test]
fn legacy_follow_up_without_execution_proof_cannot_accept_elicitation() {
    check("elicitation", false, "legacy");
}

#[test]
fn missing_submission_cannot_reopen_permission() {
    check("permission", false, "missing");
}

#[test]
fn missing_submission_cannot_reopen_elicitation() {
    check("elicitation", true, "missing");
}

#[test]
fn permission_already_in_history_dies_with_orphaned_turn() {
    check("permission", true, "reopen");
}

#[test]
fn elicitation_already_in_history_dies_with_orphaned_turn() {
    check("elicitation", true, "reopen");
}

#[test]
fn running_worker_with_claimed_submission_can_accept_responses() {
    for kind in ["permission", "elicitation"] {
        run_hosts(kind, true, &["worker"]);
    }
}

#[test]
fn local_turn_cannot_accept_responses_with_inconsistent_execution_proof() {
    for request in ["permission", "elicitation"] {
        run_hosts(request, false, &["mismatch"]);
    }
}

fn check(request: &str, recorded: bool, reopen: &str) {
    run_hosts(request, recorded, &["live"]);
    run_hosts(request, recorded, &["interrupt", reopen]);
}

fn run_hosts(request: &str, recorded: bool, steps: &[&str]) {
    let root = tempfile::tempdir().unwrap();
    for &step in steps {
        let child = background_command(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "signal_host", "--nocapture"])
            .env(STEP, step)
            .env("GB_TEST_SIGNAL_KIND", request)
            .env("GB_TEST_RECORD_REQUEST", recorded.to_string())
            .env("GOLD_BAND_HOME", root.path())
            .current_dir(root.path())
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(if step == "interrupt" { LOST } else { 0 }),
            "{child:?}"
        );
    }
    assert!(root.path().join("verified").exists());
}

#[test]
#[ignore = "invoked with a private home by the interaction tests"]
fn signal_host() {
    let Ok(step) = std::env::var(STEP) else {
        return;
    };
    let repo = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(std::env::var("GOLD_BAND_HOME").unwrap(), repo.as_str());
    let app = App::new(repo.clone());
    assert!(app.paths.runtime_root.starts_with(&repo));
    let dir = app
        .paths
        .attempt_dir("task-001", "run-001", "round-001", "worker", "attempt-001");
    let run = app.paths.run_file("task-001", "run-001");
    let path = dir.join("acp.snapshot.json");
    let log = dir.join("acp.timeline.jsonl");
    let handoff = repo.join("offered.json");
    let service = InterventionCommandService::new(&app);
    let permission = std::env::var("GB_TEST_SIGNAL_KIND").unwrap() == "permission";
    let response = if permission {
        permission::permission_response_file(&dir, "request")
    } else {
        elicitation::elicitation_response_file(&dir, "request")
    };
    if matches!(step.as_str(), "reopen" | "before" | "legacy" | "missing") {
        let command: InterventionCommand = read_json(&handoff).unwrap();
        let run_before = fs::read(&run).unwrap();
        let history = fs::read(&log).unwrap();
        if step == "reopen" {
            let settled = events::reconcile_orphaned_session_turn(&path)
                .unwrap()
                .unwrap();
            assert_eq!(settled.stop_reason.as_deref(), Some("process-interrupted"));
        } else if matches!(step.as_str(), "legacy" | "missing") {
            // A managed turn cannot become an unowned worker request when
            // the execution proof or the whole submission disappears.
            let mut snapshot: serde_json::Value = read_json(&path).unwrap();
            assert_eq!(snapshot["lifecycleOperationId"], "op");
            if step == "missing" {
                assert!(
                    snapshot
                        .as_object_mut()
                        .unwrap()
                        .remove("promptSubmission")
                        .is_some()
                );
            } else {
                let submission = snapshot["promptSubmission"].as_object_mut().unwrap();
                assert!(submission.remove("executionLock").is_some());
            }
            write_json(&path, &snapshot).unwrap();
            assert!(events::reconcile_orphaned_session_turn(&path).is_err());
        }
        let lifecycle = fs::read(&path).unwrap();
        let state = service.settlement(&command.locator, &command.request);
        let offered = service.inspect_for_command(&command).is_ok();
        let result = service.execute(command);
        assert_eq!(fs::read(&path).unwrap(), lifecycle);
        assert_eq!(fs::read(&run).unwrap(), run_before);
        assert!(!prompt_queue::queue_path(&dir).exists());
        assert!(
            (if step != "reopen" {
                state.is_err()
            } else {
                matches!(state, Ok(InterventionSettlement::Cancelled))
            }) && !offered
                && result.is_err()
                && !response.exists(),
            "state={state:?} offered={offered} result={result:?} response={}",
            response.exists()
        );
        // Bypassing the inspection step still cannot reserve a response.
        let reserved = if permission {
            permission::write_permission_response_if_pending(
                &dir,
                "request",
                Some("allow".into()),
                false,
                WHEN.into(),
            )
        } else {
            elicitation::write_elicitation_response_if_pending(
                &dir,
                "request",
                ElicitationAction::Decline,
                None,
                WHEN.into(),
            )
        };
        assert!(!matches!(reserved, Ok(true)) && !response.exists());
        assert_eq!(fs::read(&log).unwrap(), history);
        // A background Direct interaction belongs only to the session.
        // Its waiter remains eligible after an unrelated follow-up ends.
        let session = |kind| {
            AcpPromptInteractionIdentity::for_session("background".into(), kind, "session".into())
        };
        if permission {
            permission::write_pending_permission_with_identity(
                &dir,
                session(AcpPromptInteractionKind::Permission),
                json!({}),
                WHEN.into(),
            )
            .unwrap();
            assert!(
                permission::write_permission_response_if_pending(
                    &dir,
                    "background",
                    Some("allow".into()),
                    false,
                    WHEN.into(),
                )
                .unwrap()
            );
        } else {
            let mut pending: elicitation::PendingElicitationState =
                read_json(&elicitation::pending_elicitation_file(&dir, "request")).unwrap();
            pending.identity = session(AcpPromptInteractionKind::Elicitation);
            elicitation::write_pending_elicitation(&dir, &pending).unwrap();
            assert!(
                elicitation::write_elicitation_response_if_pending(
                    &dir,
                    "background",
                    ElicitationAction::Decline,
                    None,
                    WHEN.into(),
                )
                .unwrap()
            );
        }
        fs::write(repo.join("verified"), b"reopened").unwrap();
        return;
    }
    app.paths.provision_project_manifest().unwrap();
    let worker = step == "worker";
    write_json(
        &run,
        &json!({
            "version":VERSION, "id":"run-001", "task_id":"task-001",
            "status": if worker { "running" } else { "completed" },
            "outcome": (!worker).then_some("success"), "started_at":WHEN, "updated_at":WHEN,
            "workflow_snapshot":"workflow.snapshot.json", "current_round":"round-001",
            "current_node":"worker", "current_attempt":"attempt-001", "new_rounds_opened":0
        }),
    )
    .unwrap();
    fs::create_dir_all(&dir).unwrap();
    initialize_standalone_agent_timeline_storage(&dir).unwrap();
    let turn = AcpPromptSubmission {
        turn_id: if worker { "worker-prompt" } else { "follow-up" }.into(),
        operation_id: if worker { "prompt:worker" } else { "op" }.into(),
        adapter_id: "fixture".into(),
        adapter_display_name: "fixture".into(),
        cwd: repo.to_string(),
        input: "hi".to_owned().into(),
        attachment_paths: vec![],
        admitted_at: WHEN.into(),
    };
    let AcpTurnExecutionClaim::Claimed(owner) =
        events::admit_session_turn_for_execution(&path, &turn).unwrap()
    else {
        panic!("execution not claimed")
    };
    let item = events::user_prompt_event(
        1,
        "session".into(),
        "hi".into(),
        Some(turn.turn_id.clone()),
        false,
        vec![],
    );
    events::append_timeline_patch(&log, item.id.clone(), item.seq, &item).unwrap();
    let recorded = std::env::var("GB_TEST_RECORD_REQUEST").unwrap() == "true";
    let (request, action) = if permission {
        let payload =
            json!({"options":[{"kind":"allow_once", "optionId":"allow", "name":"Allow"}]});
        permission::write_pending_permission(
            &dir,
            "request",
            &turn.turn_id,
            &item.id,
            payload.clone(),
            WHEN.into(),
        )
        .unwrap();
        if recorded {
            let event = events::permission_request_event(2, "request".into(), payload);
            events::append_timeline_patch(
                &log,
                events::permission_timeline_item_id(&event),
                2,
                &event,
            )
            .unwrap();
        }
        (
            InterventionRequestIdentity::Permission {
                request_id: "request".into(),
            },
            InterventionAction::PermissionOption {
                option_id: "allow".into(),
            },
        )
    } else {
        let request = serde_json::from_value(json!({
            "mode":"form", "sessionId":"session", "toolCallId":"tool",
            "message":"Pick one", "requestedSchema":{"type":"object","properties":{}}
        }))
        .unwrap();
        let pending = elicitation::pending_elicitation_state(
            "request",
            &turn.turn_id,
            &item.id,
            json!(7),
            request,
            WHEN.into(),
        );
        elicitation::write_pending_elicitation(&dir, &pending).unwrap();
        if recorded {
            let event =
                events::elicitation_request_event(2, "request".into(), &pending.payload.request);
            events::append_timeline_patch(&log, event.id.clone(), 2, &event).unwrap();
        }
        (
            InterventionRequestIdentity::Elicitation {
                elicitation_id: "request".into(),
            },
            InterventionAction::Elicitation {
                action: ElicitationAction::Decline,
                content: None,
            },
        )
    };
    let locator = InterventionLocator {
        project_id: app.paths.project_id.clone(),
        task_id: "task-001".into(),
        run_id: "run-001".into(),
        round_id: "round-001".into(),
        node_id: "worker".into(),
        attempt_id: "attempt-001".into(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let offer = service.inspect(locator.clone(), request.clone()).unwrap();
    let command = InterventionCommand {
        locator,
        request,
        expected_state: offer.expected_state,
        action,
        expires_at_ms: None,
    };
    if step == "interrupt" {
        write_json(&handoff, &command).unwrap();
        std::process::exit(LOST);
    }
    if step == "mismatch" {
        let snapshot: serde_json::Value = read_json(&path).unwrap();
        for key in ["executionLock", "turnId", "operationId"] {
            let mut changed = snapshot.clone();
            changed["promptSubmission"][key] = json!("different");
            write_json(&path, &changed).unwrap();
            assert!(service.inspect_for_command(&command).is_err(), "{key}");
            assert!(service.execute(command.clone()).is_err(), "{key}");
            assert!(!response.exists());
        }
        // The same command remains valid for its actual executor.
        write_json(&path, &snapshot).unwrap();
    }
    assert_eq!(
        service.execute(command).unwrap().status,
        InterventionCommandStatus::Accepted
    );
    assert!(response.exists());
    events::release_session_execution(&path, &owner);
    fs::write(repo.join("verified"), b"live").unwrap();
}
