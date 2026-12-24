use super::delivery_support::{
    AGENT, SECTION, close_fixture, delivery_claim, fixture_app as start_fixture,
};
use super::*;
use crate::acp::client;
use crate::acp::events::{
    AcpAttemptPaths, AcpPromptSubmission, AcpRawFrame, AcpTurnExecutionClaim,
    admit_session_turn_for_execution, claim_session_auto_retry, failed_auto_retry_owner,
    read_lifecycle_header_snapshot, with_prompt_snapshot,
};
use crate::acp::interaction::AcpInteractionSettlement;
use crate::acp::permission::{permission_request_settlement, write_pending_permission};
use crate::acp::prompt_queue::{QueuedPromptState, enqueue_prompt, load_prompt_queue};
use crate::acp::timeline::read_indexed_timeline_item;
use crate::app::{
    AcpPromptLifecycleEvent, AcpTurnBatchProgress, AcpTurnOutcome, CONVERSATION_SOURCE_DESKTOP,
    CreateConversationTaskCommand, INITIAL_DIRECT_TURN_ID,
};
use crate::config::{ConversationDirectConfig, ConversationRunMode};
use crate::multica_delivery::{
    Delivery,
    local::{
        DeliveryStore, DeliveryTask, DraftInput, PendingCategory, PendingScope, Stop, StoreError,
        Submission, SubmissionAuthority, SubmissionReply, SubmissionState, SubmissionStep,
    },
};

const REQUEST: &str = "direct fixture request";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Pass,
    Local,
    UnboundRemote,
    MissingResult,
    Continues,
    Queued,
    PendingInteraction,
    LostClaim,
    WrongFinishFirst,
    AutoRetry,
    FollowUp,
    FollowUpClaimLostBeforeBegin,
}

fn fixture_app(temp: &tempfile::TempDir, case: Case) -> App {
    match case {
        Case::Local => start_fixture(temp, "role-command", false),
        Case::UnboundRemote | Case::MissingResult => start_fixture(temp, "role-command", true),
        Case::AutoRetry => start_fixture(temp, "direct-delivery-retry", true),
        Case::FollowUp | Case::FollowUpClaimLostBeforeBegin => {
            start_fixture(temp, "direct-delivery-follow-up", true)
        }
        _ => start_fixture(temp, "direct-delivery", true),
    }
}

pub(super) fn direct_command() -> CreateConversationTaskCommand {
    let mut command = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        REQUEST.into(),
        ConversationRunMode::Direct,
    );
    command.direct_config = Some(ConversationDirectConfig {
        agent_type: AGENT.into(),
        model_id: None,
        permission_mode: None,
        auto_accept: false,
        config_options: Default::default(),
        model_bound_overrides: Default::default(),
    });
    command
}

fn wire_delivery(wire: &str) -> (&str, &str) {
    let hidden = format!("\n\n<hidden data-gold-band-hidden=\"true\" title=\"{SECTION}\">");
    let (public, section) = wire.split_once(&hidden).expect("hidden delivery block");
    assert!(public.contains(REQUEST));
    let directory = section.split('`').nth(1).unwrap();
    let turn = Utf8Path::new(directory).file_name().unwrap();
    assert!(turn.starts_with("turn-"));
    assert!(section.contains("block_issue_id"));
    (public, turn)
}

fn assert_wire_only_delivery(wire: &str, attempt: &AcpAttemptPaths, event_id: &str) {
    let (public, turn) = wire_delivery(wire);
    let shown = read_indexed_timeline_item(&attempt.timeline, event_id)
        .unwrap()
        .expect("the actual user prompt must be present in the timeline")
        .event;
    assert_eq!(shown.kind, "userTextDelta");
    assert_eq!(shown.content.as_deref().map(str::trim), Some(REQUEST));
    let raw = std::fs::read_to_string(&attempt.raw).unwrap();
    let mut outbound = raw
        .lines()
        .map(|line| serde_json::from_str::<AcpRawFrame>(line).unwrap())
        .filter(|row| row.direction == "outbound" && row.frame["method"] == "session/prompt");
    let sent = outbound.next().expect("journaled outbound session/prompt");
    assert!(outbound.next().is_none());
    assert_eq!(sent.frame["params"]["prompt"][0]["text"], public);
    // Check the unique path component as JSON serialization escapes Windows separators.
    for retained in [
        serde_json::to_string(&shown).unwrap(),
        sent.frame.to_string(),
    ] {
        for marker in [turn, SECTION, "result.json", "block_issue_id"] {
            assert!(!retained.contains(marker), "delivery leaked: {marker}");
        }
    }
}

#[test]
fn direct_first_turn_rejects_substituted_remote_owner_on_the_same_run() {
    let temp = tempdir().unwrap();
    let app = fixture_app(&temp, Case::Pass);
    let (_task, prepared) = app.prepare_conversation_run(&direct_command()).unwrap();
    let run = prepared.run();
    let claim = delivery_claim(&app.paths, run);
    let bind = |candidate| {
        // The authoritative claim is independent of the task submitted for binding.
        let current = claim.clone();
        app.clone_for_background()
            .with_delivery(run, candidate, None, 0, move |live| {
                (live.task_uuid.as_ref() == Some(&current.owner.task_uuid)
                    && live.uuid.as_ref() == Some(&current.owner.run_uuid))
                .then(|| current.clone())
            })
    };
    drop(bind(claim.clone()).expect("the actual owner can bind this prepared run"));
    let mut accepted = Vec::new();
    for field in ["workspace", "runtime", "agent", "issue"] {
        let mut candidate = claim.clone();
        match field {
            "workspace" => candidate.owner.workspace_id = "workspace-2".into(),
            "runtime" => candidate.owner.runtime_id = "runtime-2".into(),
            "agent" => candidate.owner.agent_id = "agent-2".into(),
            "issue" => candidate.owner.issue_id = Some("issue-2".into()),
            _ => unreachable!(),
        }
        if bind(candidate).is_ok() {
            accepted.push(field);
        }
    }
    assert!(
        accepted.is_empty(),
        "bound substituted fields: {accepted:?}"
    );
}

#[test]
fn direct_first_turn_wrong_attempt_finish_does_not_consume_the_frozen_draft() {
    run_direct_first_turn(Case::WrongFinishFirst);
}

#[test]
fn direct_first_turn_auto_retry_publishes_only_the_current_delivery() {
    run_direct_first_turn(Case::AutoRetry);
}

#[test]
fn direct_first_turn_stdio_publishes_only_an_owned_final_delivery() {
    for case in [
        Case::Pass,
        Case::Local,
        Case::UnboundRemote,
        Case::MissingResult,
        Case::Continues,
        Case::Queued,
        Case::PendingInteraction,
        Case::LostClaim,
    ] {
        run_direct_first_turn(case);
    }
}

#[test]
fn direct_stdio_only_the_explicitly_claimed_follow_up_replaces_the_draft() {
    run_direct_first_turn(Case::FollowUp);
}

#[test]
fn direct_follow_up_losing_claim_before_writer_admission_preserves_the_draft() {
    run_direct_first_turn(Case::FollowUpClaimLostBeforeBegin);
}

/// Every explicit follow-up of a bound Direct conversation: an unbound chat turn
/// leaves the draft alone, a bound business turn replaces it, a stale binding or
/// a revoked claim cannot publish, a missing result is confirmed, and a retry gets
/// its own turn. A refused conclusion is then revised with `save` and resubmitted.
fn run_direct_follow_ups(
    app: &App,
    run: &RunState,
    claim: &DeliveryTask,
    case: Case,
) -> Result<()> {
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    let paths = &app.paths;
    let store = DeliveryStore::open(paths)?;
    let load = || {
        store
            .load(&claim.owner, &claim.remote_task_id)
            .unwrap()
            .unwrap()
    };
    let first = load();
    assert_eq!(first.revision, 2);
    assert_eq!(first.source.prompt_id, INITIAL_DIRECT_TURN_ID);
    assert!(first.draft.is_some());
    assert!(!first.has_missing_result());
    assert_eq!(first.submission.state, SubmissionState::None);
    let l = &first.source.locator;
    let (task, id, round, node, attempt) = (
        &l.task_id,
        &l.run_id,
        &l.round_id,
        &l.node_id,
        &l.attempt_id,
    );
    let dir = paths.attempt_dir(task, id, round, node, attempt);
    let snapshot = paths.acp_snapshot_file(task, id, round, node, attempt);
    let context = AcpLiveEventContext {
        task_id: task.clone(),
        task_uuid: l.task_uuid.clone(),
        run_id: id.clone(),
        round_id: round.clone(),
        node_id: node.clone(),
        attempt_id: attempt.clone(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let (agent_id, config) = app.managed_agent(AGENT)?;
    let adapter = config.executable_adapter(&agent_id)?;
    let wire_file = paths.repo_root.join("wire-prompt.json");
    let first_wire: serde_json::Value = read_json(&wire_file)?;
    let (_, first_dir) = wire_delivery(first_wire[0]["text"].as_str().unwrap());
    let mut previous_event = first.source.prompt_event_id.clone();
    // Same request, session, Attempt and successful Run. The manual path has no
    // automatic scheduler: explicitly exercise its real retry-claim boundary.
    let mut failed = None;
    let operations: &[(&str, u64)] = if case == Case::FollowUpClaimLostBeforeBegin {
        &[("lost-before-begin", 2)]
    } else {
        &[
            ("chat", 2),
            ("work", 2),
            ("stale", 2),
            ("revoked", 4),
            ("missing", 5),
            ("transient", 7),
            ("retry", 8),
        ]
    };
    for &(operation, revision) in operations {
        let turn = if operation == "retry" {
            "transient"
        } else {
            operation
        };
        let submission = AcpPromptSubmission {
            turn_id: turn.into(),
            operation_id: format!("op-{operation}"),
            adapter_id: AGENT.into(),
            adapter_display_name: AGENT.into(),
            cwd: dir.to_string(),
            input: REQUEST.to_owned().into(),
            attachment_paths: vec![],
            admitted_at: now_rfc3339_like(),
        };
        let admission = if operation == "retry" {
            let prior = failed
                .take()
                .expect("retry requires the actual failed generation");
            let claim = claim_session_auto_retry(&snapshot, &submission, &prior)?;
            assert!(matches!(
                claim_session_auto_retry(&snapshot, &submission, &prior)?,
                AcpTurnExecutionClaim::Stale
            ));
            claim
        } else {
            admit_session_turn_for_execution(&snapshot, &submission)?
        };
        let AcpTurnExecutionClaim::Claimed(owner) = admission else {
            panic!("manual execution not admitted: {operation}");
        };
        let live = Arc::new(Mutex::new(Some(claim.clone())));
        let writer = Arc::new(Mutex::new(None::<rusqlite::Connection>));
        let bind = |owner, task| {
            let live = live.clone();
            let writer = writer.clone();
            app.clone_for_background()
                .as_turn()
                .with_direct_follow_up_delivery(run, owner, task, None, revision, move |_| {
                    let mut live = live.lock().unwrap();
                    let observed = live.clone();
                    let mut writer = writer.lock().unwrap();
                    if let Some(conn) = writer.as_ref() {
                        if observed.is_some() {
                            // The initial read succeeds, but ownership expires before writer admission.
                            *live = None;
                            conn.execute_batch("ROLLBACK").unwrap();
                        } else {
                            // The recheck must already be inside the delivery write transaction.
                            let err = conn
                                .execute_batch("BEGIN IMMEDIATE")
                                .expect_err("claim rechecked before writer admission");
                            assert_eq!(
                                err.sqlite_error_code(),
                                Some(rusqlite::ErrorCode::DatabaseBusy)
                            );
                            *writer = None;
                        }
                    }
                    observed
                })
        };
        let mut wrong = owner.clone();
        wrong.operation_id.push_str("-other");
        if turn == "work" {
            assert!(bind(wrong.clone(), claim.clone()).is_err());
            let mut other = claim.clone();
            other.flow_node_id.push_str("-other");
            assert!(bind(owner.clone(), other).is_err());
        }
        let current = if turn == "chat" {
            app.clone_for_background().as_turn()
        } else {
            bind(owner.clone(), claim.clone())?
        };
        let worker: WorkerRefState =
            read_json(&paths.worker_ref_file(task, id, round, node, attempt))?;
        let prepared = current.prepare_acp_prompt_for_attempt(
            task,
            id,
            round,
            node,
            attempt,
            submission.input,
            Some(turn.into()),
            worker.continue_ref.clone(),
        )?;
        if turn == "work" {
            let err = current
                .run_admitted_acp_prompt(prepared.prompt.clone(), wrong, |_, _| {
                    panic!("stale operation sent")
                })
                .unwrap_err();
            assert!(matches!(
                err.downcast_ref::<StoreError>(),
                Some(StoreError::InvalidSource)
            ));
            assert_eq!(load().revision, revision);
        }
        if operation == "lost-before-begin" {
            std::fs::remove_file(&wire_file)?;
            let db = paths
                .user_gold_band_dir()
                .join("multica-delivery/delivery.db");
            let conn = rusqlite::Connection::open(db.as_std_path())?;
            conn.busy_timeout(std::time::Duration::ZERO)?;
            conn.execute_batch("BEGIN IMMEDIATE")?;
            *writer.lock().unwrap() = Some(conn);
        } else if operation == "missing" {
            std::fs::write(paths.repo_root.join("wire-skip-result"), "")?;
        } else if operation == "transient" {
            std::fs::remove_file(paths.repo_root.join("wire-skip-result"))?;
            std::fs::write(paths.repo_root.join("wire-503"), "")?;
        }
        current.register_acp_direct_session(&context, None);
        let sent =
            current.run_admitted_acp_prompt(prepared.prompt, owner.clone(), |prompt, owner| {
                client::run_prompt(
                    AGENT,
                    &adapter,
                    prepared.adapter_workspace_dir,
                    prepared.session_workspace_dir,
                    dir.clone(),
                    prompt,
                    SessionMode::Continue,
                    None,
                    false,
                    None,
                    BTreeMap::new(),
                    worker.continue_ref,
                    app.config.use_local_claude,
                    app.config.require_local_claude_executable,
                    app.config.acp_session_title_refresh_enabled,
                    app.config.acp_raw_max_size_bytes,
                    app.config.acp_raw_target_size_bytes,
                    client::AcpRuntimePolicy::from(&app.config)
                        .with_external_session_sync_enabled(config.external_session_sync_enabled)
                        .with_system_prompt_support(config.supports_system_prompt()),
                    owner,
                    None,
                    &prepared.mcp_servers,
                    None,
                    None,
                    Some(client::RuntimeStopProbe {
                        run_file: paths.run_file(task, id),
                        round_id: round.clone(),
                        node_id: node.clone(),
                        attempt_id: attempt.clone(),
                        attempt_state_file: Some(paths.node_file(task, id, round, node, attempt)),
                        runtime_generation_owned: false,
                        lifecycle_file: Some(snapshot.clone()),
                        turn_id: Some(turn.into()),
                    }),
                )
            });
        let finish = |turn_id: &str, outcome| {
            current.clone_for_background().emit_acp_turn_finished(
                context.clone(),
                turn_id,
                AGENT,
                outcome,
                AcpTurnBatchProgress::terminal(1),
                None,
            )
        };
        if operation == "lost-before-begin" {
            anyhow::ensure!(live.lock().unwrap().is_none(), "revocation did not fire");
            anyhow::ensure!(writer.lock().unwrap().is_none(), "writer probe did not run");
            let record = load();
            let wired = wire_file.try_exists()?;
            anyhow::ensure!(
                !wired && record.revision == first.revision,
                "revoked before writer admission: wire={wired}, revision={}, draft={}",
                record.revision,
                record.draft.is_some()
            );
            assert_eq!(record.source, first.source);
            assert_eq!(record.draft, first.draft);
            let error = sent.unwrap_err();
            assert!(
                matches!(
                    error.downcast_ref::<StoreError>(),
                    Some(StoreError::InvalidClaim)
                ),
                "{error:#}"
            );
            finish(turn, AcpTurnOutcome::Failed);
            continue;
        }
        if turn == "stale" {
            // The binding named a revision a newer business turn has replaced.
            let error = sent.unwrap_err();
            assert!(
                matches!(
                    error.downcast_ref::<StoreError>(),
                    Some(StoreError::Conflict)
                ),
                "{error:#}"
            );
            finish(turn, AcpTurnOutcome::Failed);
            let record = load();
            assert_eq!(record.revision, 4);
            assert_eq!(record.source.prompt_id, "work");
            assert!(record.draft.is_some());
            continue;
        }
        let result = sent?;
        if operation == "transient" {
            assert_eq!(result.turn_outcome, AcpTurnOutcome::Failed);
            let header = read_lifecycle_header_snapshot(&snapshot)?.unwrap();
            failed =
                failed_auto_retry_owner(&snapshot, &owner, header.turn_error.as_ref().unwrap())?;
            let record = load();
            assert_eq!(record.revision, revision + 1);
            assert!(record.draft.is_none());
            assert!(
                !record.has_missing_result(),
                "new begin must clear prior missing result"
            );
            assert_eq!(record.source.prompt_id, turn);
            assert_eq!(record.source.retry_attempt, 0);
            assert_eq!(
                Some(&record.source.prompt_event_id),
                header.prompt_event_id.as_ref()
            );
            previous_event = record.source.prompt_event_id;
            continue;
        }
        assert_eq!(result.turn_outcome, AcpTurnOutcome::Completed, "{turn}");
        let wire: serde_json::Value = read_json(&wire_file)?;
        let text = wire[0]["text"].as_str().unwrap();
        assert!(text.contains(REQUEST));
        let (retry, header) = with_prompt_snapshot(&snapshot, |p, h| Ok((p, h)))?;
        assert_eq!(header.operation_id, Some(submission.operation_id));
        assert_eq!(header.turn_id.as_deref(), Some(turn));
        assert_eq!(retry.prompt_id, turn);
        assert_eq!(retry.retry_attempt, u32::from(operation == "retry"));
        assert_eq!(retry.prompt_event_id, header.prompt_event_id);
        let event = retry.prompt_event_id.unwrap();
        assert_eq!(event == previous_event, operation == "retry");
        previous_event = event.clone();
        if turn == "chat" {
            assert!(!text.contains(SECTION));
            finish(turn, result.turn_outcome);
            let record = load();
            assert_eq!(record.revision, first.revision);
            assert_eq!(record.source, first.source);
            assert_eq!(record.draft, first.draft);
            continue;
        }
        let (_, directory) = wire_delivery(text);
        assert_ne!(directory, first_dir);
        finish(INITIAL_DIRECT_TURN_ID, AcpTurnOutcome::Completed);
        let pending = load();
        assert_eq!(pending.revision, revision + 1);
        assert_eq!(pending.source.locator, *l);
        assert_eq!(pending.source.run_uuid, first.source.run_uuid);
        assert_eq!(pending.source.prompt_id, turn);
        assert_eq!(pending.source.prompt_event_id, event);
        assert_eq!(pending.source.retry_attempt, retry.retry_attempt);
        if operation == "retry" {
            let stale: serde_json::Value =
                read_json(&paths.repo_root.join("wire-first-prompt.json"))?;
            assert_ne!(
                wire_delivery(stale[0]["text"].as_str().unwrap()).1,
                directory
            );
        }
        assert!(pending.draft.is_none());
        assert!(
            !pending.has_missing_result(),
            "initial finish settled {turn}"
        );
        if turn == "revoked" {
            *live.lock().unwrap() = None;
        }
        finish(turn, result.turn_outcome);
        let record = load();
        assert_eq!(record.source, pending.source);
        assert_eq!(
            record.has_missing_result(),
            operation == "missing",
            "{operation}"
        );
        match operation {
            "work" | "retry" => {
                assert_eq!(record.revision, pending.revision + 1);
                assert!(
                    matches!(record.draft, Some(Delivery::Pass { note: Some(note), .. }) if note == directory)
                );
            }
            "missing" => {
                assert_eq!(record.revision, pending.revision + 1);
                assert!(record.draft.is_none());
                assert_eq!(record.submission.state, SubmissionState::None);
            }
            "revoked" => {
                assert_eq!(record.revision, pending.revision);
                assert!(record.draft.is_none());
            }
            _ => panic!("unexpected finish: {operation}"),
        }
    }
    if case == Case::FollowUpClaimLostBeforeBegin {
        return Ok(());
    }
    revise_after_refusal(&store, paths, claim)
}

/// The published retry draft is refused. The failed submission is listed for
/// revision, `save` publishes the corrected draft and clears it, and the new
/// revision is submitted once and becomes terminal.
fn revise_after_refusal(
    store: &DeliveryStore,
    paths: &crate::storage::GoldBandPaths,
    claim: &DeliveryTask,
) -> Result<()> {
    let load = || {
        store
            .load(&claim.owner, &claim.remote_task_id)
            .unwrap()
            .unwrap()
    };
    let published = load();
    assert_eq!(published.revision, 10);
    let live = || {
        Some(SubmissionAuthority {
            task: claim.clone(),
            source: published.source.clone(),
            output_schema: None,
            start_confirmed: true,
        })
    };
    let failed = store.submit(
        claim,
        10,
        live,
        |_| unreachable!("this pass draft has no reference to verify, upload or create"),
        |_| unreachable!("this pass draft has no reference to verify, upload or create"),
        |_| unreachable!("this pass draft has no reference to verify, upload or create"),
        |request| {
            assert_eq!((request.task, request.revision), (claim, 10));
            assert_eq!(request.delivery, published.draft.as_ref().unwrap());
            SubmissionReply::Rejected
        },
    )?;
    assert_eq!(failed.state, SubmissionState::Failed);
    assert_eq!(failed.step, Some(SubmissionStep::Conclusion));
    assert_eq!(failed.detail, Some(Stop::SendRejected));
    // A refusal enters the revision list and leaves the draft as it was.
    let after = load();
    assert_eq!(after.draft, published.draft);
    assert_eq!(after.submission, failed);
    let scope = || {
        Some(PendingScope {
            origin: claim.owner.origin.clone(),
            workspace_id: claim.owner.workspace_id.clone(),
            runtime_id: claim.owner.runtime_id.clone(),
        })
    };
    let pending = |store: &DeliveryStore| {
        store
            .pending_submissions(scope, PendingCategory::Revise, None)
            .unwrap()
            .items
    };
    assert!(pending(store).iter().any(|item| {
        item.remote_task_id == claim.remote_task_id
            && item.submission.as_ref().ok() == Some(&failed)
    }));

    // The one save entry publishes the corrected draft and clears the submission.
    let revised = store.save(
        claim,
        10,
        DraftInput {
            note: Some("revised".into()),
            ..Default::default()
        },
        live,
    )?;
    assert_eq!(revised, 11);
    let revised = load();
    assert_eq!(
        revised.draft,
        Some(Delivery::Pass {
            fields: Default::default(),
            note: Some("revised".into())
        })
    );
    assert_eq!(
        revised.submission,
        Submission {
            state: SubmissionState::None,
            step: None,
            detail: None,
            updated_at: revised.submission.updated_at,
            manually_checked_at: None,
            note: None,
        }
    );
    assert!(
        pending(store)
            .iter()
            .all(|item| item.remote_task_id != claim.remote_task_id)
    );
    // The revision the user looked at is gone: a stale save or submit changes nothing.
    assert!(matches!(
        store.save(claim, 10, DraftInput::default(), live),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.submit(
            claim,
            10,
            live,
            |_| unreachable!("this pass draft has no reference to verify, upload or create"),
            |_| unreachable!("this pass draft has no reference to verify, upload or create"),
            |_| unreachable!("this pass draft has no reference to verify, upload or create"),
            |_| unreachable!("this pass draft has no reference to verify, upload or create")
        ),
        Err(StoreError::Conflict)
    ));
    assert_eq!(load().submission, revised.submission);

    let accepted = store.submit(
        claim,
        11,
        live,
        |_| unreachable!("this pass draft has no reference to verify, upload or create"),
        |_| unreachable!("this pass draft has no reference to verify, upload or create"),
        |_| unreachable!("this pass draft has no reference to verify, upload or create"),
        |request| {
            assert_eq!(request.revision, 11);
            assert_eq!(request.delivery, revised.draft.as_ref().unwrap());
            SubmissionReply::Accepted
        },
    )?;
    assert_eq!(accepted.state, SubmissionState::Accepted);
    assert_eq!(accepted.step, None);
    assert_eq!(accepted.detail, None);
    assert_eq!(load().submission, accepted);
    // Accepted is terminal: no later edit and no second submission.
    assert!(matches!(
        store.save(
            claim,
            11,
            DraftInput {
                note: Some("late".into()),
                ..Default::default()
            },
            live
        ),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.submit(
            claim,
            11,
            live,
            |_| unreachable!("this pass draft has no reference to verify, upload or create"),
            |_| unreachable!("this pass draft has no reference to verify, upload or create"),
            |_| unreachable!("this pass draft has no reference to verify, upload or create"),
            |_| unreachable!("this pass draft has no reference to verify, upload or create")
        ),
        Err(StoreError::Conflict)
    ));
    // The accepted row stays readable from a reopened store, without any claim.
    let view = DeliveryStore::open(paths)?
        .load_scoped(scope, &claim.remote_task_id)?
        .unwrap();
    assert_eq!(view.draft, revised.draft);
    assert_eq!(view.submission, accepted);
    Ok(())
}

fn run_direct_first_turn(case: Case) {
    const WRONG_ATTEMPT: &str = "attempt-other";
    const PERMISSION: &str = "direct-pending-permission";
    let temp = tempdir().unwrap();
    let mut app = fixture_app(&temp, case);
    let paths = app.paths.clone();
    let (task, prepared) = app.prepare_conversation_run(&direct_command()).unwrap();
    let initial = prepared.run().clone();
    assert_eq!(initial.execution.remote_managed, Some(case != Case::Local));
    let bound = !matches!(case, Case::Local | Case::UnboundRemote);
    let claim = delivery_claim(&paths, &initial);
    let current_claim = Arc::new(Mutex::new(Some(claim.clone())));
    if bound {
        let live = current_claim.clone();
        app = app
            .with_delivery(prepared.run(), claim.clone(), None, 0, move |_| {
                live.lock().unwrap().clone()
            })
            .unwrap();
    }
    let finished = Arc::new(Mutex::new(Vec::new()));
    let seen = finished.clone();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| match event {
        // RunCompleted precedes the Finished callback. A stale terminal batch hint
        // must not override a prompt or pending interaction arriving in between.
        RuntimeLifecycleEvent::RunCompleted {
            attempt_dir: Some(dir),
            ..
        } if case == Case::Queued => {
            enqueue_prompt(Utf8Path::new(&dir), "follow up".to_string(), vec![]).unwrap();
        }
        RuntimeLifecycleEvent::RunCompleted {
            attempt_dir: Some(dir),
            ..
        } if case == Case::PendingInteraction => {
            let attempt = AcpAttemptPaths::from_attempt_dir(dir.into());
            let header = read_lifecycle_header_snapshot(&attempt.snapshot).unwrap().unwrap();
            write_pending_permission(
                &attempt.attempt_dir,
                PERMISSION,
                header.turn_id.as_deref().unwrap(),
                header.prompt_event_id.as_deref().unwrap(),
                serde_json::json!({"options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]}),
                now_rfc3339_like(),
            ).unwrap();
        }
        RuntimeLifecycleEvent::AcpTurnFinished {
            turn_id,
            attempt_id,
            outcome,
            ..
        } => seen.lock().unwrap().push((turn_id, attempt_id, outcome)),
        _ => {}
    }));
    let completion = app.clone_for_background();
    let expected = claim.clone();
    let app = app.with_prompt_turn_lifecycle(Arc::new(move |context, event| {
        if let AcpPromptLifecycleEvent::Finished {
            prompt_id: Some(id),
            outcome,
        } = event
        {
            if case == Case::LostClaim {
                *current_claim.lock().unwrap() = None;
            }
            if case == Case::PendingInteraction {
                let attempt = completion.paths.attempt_dir(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    &context.node_id,
                    &context.attempt_id,
                );
                assert_eq!(
                    permission_request_settlement(&attempt, PERMISSION).unwrap(),
                    Some(AcpInteractionSettlement::Pending),
                );
            }
            let progress = AcpTurnBatchProgress {
                completed_reply_count: 1,
                continues: case == Case::Continues,
            };
            if case == Case::WrongFinishFirst {
                let mut wrong = context.clone();
                assert_ne!(wrong.attempt_id, WRONG_ATTEMPT);
                wrong.attempt_id = WRONG_ATTEMPT.into();
                completion.emit_acp_turn_finished(wrong, &id, AGENT, outcome, progress, None);
                let pending = DeliveryStore::open(&completion.paths)
                    .unwrap()
                    .load(&expected.owner, &expected.remote_task_id)
                    .unwrap()
                    .unwrap();
                assert_eq!(pending.revision, 1);
                assert!(pending.draft.is_none());
                assert!(!pending.has_missing_result());
            }
            completion.emit_acp_turn_finished(context, &id, AGENT, outcome, progress, None);
        }
        Ok(())
    }));
    let accepted = prepared.accept();
    let (task_id, task_uuid, _) = task.accept();
    let result = run_prepared_run_foreground(&app, &task_id, accepted);
    if case == Case::AutoRetry
        && !result.as_ref().is_ok_and(|run| {
            run.status == RunStatus::Completed && run.outcome == Some(RunOutcome::Success)
        })
    {
        // Capture admission failures before closing the session changes its lifecycle.
        let cursor = initial.current_execution_locator().unwrap();
        let snapshot = paths.acp_snapshot_file(
            &task_id,
            &initial.id,
            &cursor.round_id,
            &cursor.node_id,
            &cursor.attempt_id,
        );
        eprintln!(
            "retry (status, outcome, pause, phase)={:?}, lifecycle={:?}",
            result.as_ref().map(|run| (
                &run.status,
                &run.outcome,
                &run.pause_reason,
                &run.execution.phase
            )),
            read_lifecycle_header_snapshot(&snapshot),
        );
        if let Ok(events) = std::fs::read_to_string(paths.run_events_file(&task_id, &initial.id)) {
            for line in events.lines().rev().take(3) {
                eprintln!("retry run event: {line}");
            }
        }
    }
    if matches!(case, Case::FollowUp | Case::FollowUpClaimLostBeforeBegin) {
        let run = result.unwrap();
        let follow_ups = run_direct_follow_ups(&app, &run, &claim, case);
        let cleanup = close_fixture(&paths, &task_id);
        follow_ups.unwrap();
        cleanup.unwrap();
        return;
    }
    let cleanup = close_fixture(&paths, &task_id);
    drop(app);
    if let Err(error) = &cleanup {
        eprintln!("{error:#}");
    }
    let run = result.unwrap();
    assert_eq!(run.status, RunStatus::Completed, "{case:?}");
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{case:?}");
    cleanup.unwrap();
    let terminal = |attempt_id: &str| {
        (
            INITIAL_DIRECT_TURN_ID.to_string(),
            attempt_id.to_owned(),
            AcpTurnOutcome::Completed,
        )
    };
    let real = terminal(initial.current_attempt.as_deref().unwrap());
    if case == Case::WrongFinishFirst {
        assert_eq!(*finished.lock().unwrap(), [terminal(WRONG_ATTEMPT), real]);
    } else {
        assert_eq!(*finished.lock().unwrap(), [real], "{case:?}");
    }
    let blocks: serde_json::Value = read_json(&paths.repo_root.join("wire-prompt.json")).unwrap();
    assert_eq!(blocks.as_array().unwrap().len(), 1);
    let wire = blocks[0]["text"].as_str().unwrap();
    assert!(wire.contains(REQUEST));
    assert_eq!(
        wire.matches(SECTION).count(),
        usize::from(bound),
        "{case:?}"
    );
    assert_eq!(wire.contains("result.json"), bound, "{case:?}");
    if !bound {
        assert!(!paths.user_gold_band_dir().join("multica-delivery").exists());
        return;
    }
    let store = DeliveryStore::open(&paths).unwrap();
    let record = store
        .load(&claim.owner, &claim.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(record.task, claim);
    assert_eq!(
        record.has_missing_result(),
        case == Case::MissingResult,
        "{case:?}"
    );
    assert_eq!(record.source.run_uuid, initial.uuid.unwrap());
    let locator = &record.source.locator;
    assert_eq!(locator.project_id, paths.project_id);
    assert_eq!(locator.task_uuid, task_uuid);
    assert_eq!(locator.task_id, task_id);
    assert_eq!(locator.run_id, initial.id);
    assert_eq!(locator.round_id, initial.current_round.unwrap());
    assert_eq!(locator.node_id, initial.current_node.unwrap());
    assert_eq!(locator.attempt_id, initial.current_attempt.unwrap());
    let attempt = AcpAttemptPaths::from_attempt_dir(paths.attempt_dir(
        &task_id,
        &run.id,
        &locator.round_id,
        &locator.node_id,
        &locator.attempt_id,
    ));
    let header = read_lifecycle_header_snapshot(&attempt.snapshot)
        .unwrap()
        .unwrap();
    assert_eq!(record.source.prompt_id, header.turn_id.unwrap());
    assert_eq!(
        record.source.prompt_event_id,
        header.prompt_event_id.unwrap()
    );
    if case == Case::AutoRetry {
        let first: serde_json::Value =
            read_json(&paths.repo_root.join("wire-first-prompt.json")).unwrap();
        let (_, stale_dir) = wire_delivery(first[0]["text"].as_str().unwrap());
        let (_, current_dir) = wire_delivery(wire);
        assert_ne!(
            stale_dir, current_dir,
            "the automatic retry must get a fresh directory"
        );
        let retry =
            crate::acp::events::with_prompt_snapshot(&attempt.snapshot, |retry, _| Ok(retry))
                .unwrap();
        assert_eq!(retry.prompt_id, INITIAL_DIRECT_TURN_ID);
        assert_eq!(record.source.prompt_id, retry.prompt_id);
        assert_eq!(
            record.source.prompt_event_id,
            retry.prompt_event_id.unwrap()
        );
        assert_eq!(retry.retry_attempt, 1);
        assert_eq!(record.source.retry_attempt, retry.retry_attempt);
        assert_eq!(record.revision, 3, "two begins and only one publish");
        assert!(
            matches!(
                &record.draft,
                Some(Delivery::Pass { note: Some(note), .. }) if note == "current"
            ),
            "unexpected retry draft: {:?}",
            record.draft
        );

        // Only the fixture supplies start confirmation. The Run and ACP checks above
        // independently bound this source to the successful retry, not the first attempt.
        assert_eq!(record.output_schema, None);
        assert_eq!(record.submission.state, SubmissionState::None);
        let live = || {
            Some(SubmissionAuthority {
                task: claim.clone(),
                source: record.source.clone(),
                output_schema: None,
                start_confirmed: true,
            })
        };
        let mut sent = None;
        let accepted = store
            .submit(
                &claim,
                record.revision,
                live,
                |_| unreachable!("this pass draft has no reference to verify, upload or create"),
                |_| unreachable!("this pass draft has no reference to verify, upload or create"),
                |_| unreachable!("this pass draft has no reference to verify, upload or create"),
                |request| {
                    assert_eq!(request.task, &claim);
                    assert_eq!(request.revision, record.revision);
                    let Delivery::Pass { fields, note } = request.delivery else {
                        panic!("the successful retry did not submit its pass draft");
                    };
                    assert_eq!(note.as_deref(), Some("current"));
                    assert!(fields.is_empty());
                    // The operation ID relates this call's requests only.
                    sent = Some(request.operation_id);
                    SubmissionReply::Accepted
                },
            )
            .unwrap();
        assert_ne!(sent, Some(uuid::Uuid::nil()));
        assert_eq!(accepted.state, SubmissionState::Accepted);
        assert_eq!(accepted.step, None);
        assert_eq!(accepted.detail, None);
        drop(store);
        let reopened = DeliveryStore::open(&paths).unwrap();
        // The receipt and its exact draft are readable without a new authorization or submit.
        let detail = reopened
            .load(&claim.owner, &claim.remote_task_id)
            .unwrap()
            .unwrap();
        assert_eq!(detail.task, claim);
        assert_eq!(detail.revision, record.revision);
        assert_eq!(detail.source, record.source);
        assert_eq!(detail.draft, record.draft);
        assert_eq!(detail.submission, accepted);
        // Accepted is terminal: a second submission is refused before any transport.
        assert!(matches!(
            reopened.submit(
                &claim,
                record.revision,
                live,
                |_| unreachable!("this pass draft has no reference to verify, upload or create"),
                |_| unreachable!("this pass draft has no reference to verify, upload or create"),
                |_| unreachable!("this pass draft has no reference to verify, upload or create"),
                |_| unreachable!("this pass draft has no reference to verify, upload or create")
            ),
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            reopened
                .load(&claim.owner, &claim.remote_task_id)
                .unwrap()
                .unwrap()
                .submission,
            accepted
        );
        return;
    }
    assert_eq!(record.source.retry_attempt, 0);
    if case == Case::Queued {
        let queue = load_prompt_queue(&attempt.attempt_dir).unwrap();
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].state, QueuedPromptState::Queued);
        assert_eq!(queue.items[0].content, "follow up");
    }
    if matches!(case, Case::Pass | Case::WrongFinishFirst) {
        assert_eq!(record.revision, 2, "{case:?}");
        assert!(matches!(record.draft, Some(Delivery::Pass { .. })));
        assert_wire_only_delivery(wire, &attempt, &record.source.prompt_event_id);
    } else if case == Case::MissingResult {
        assert_eq!(record.revision, 2);
        assert!(record.draft.is_none());
        assert_eq!(record.submission.state, SubmissionState::None);
        assert_wire_only_delivery(wire, &attempt, &record.source.prompt_event_id);
    } else {
        assert_eq!(record.revision, 1, "{case:?}");
        assert!(record.draft.is_none(), "{case:?}");
    }
}
