use super::delivery_support::{
    AGENT, SECTION, close_fixture, delivery_claim, fixture_app as start_fixture,
};
use super::*;
use crate::acp::client;
use crate::acp::events::{
    AcpAttemptPaths, AcpPromptSubmission, AcpRawFrame, AcpTurnExecutionClaim,
    admit_session_turn_for_execution, read_lifecycle_header_snapshot, with_prompt_snapshot,
};
use crate::acp::permission::write_pending_permission;
use crate::acp::prompt_queue::{QueuedPromptState, enqueue_prompt, load_prompt_queue};
use crate::acp::timeline::read_indexed_timeline_item;
use crate::app::{
    AcpPromptLifecycleEvent, AcpTurnBatchProgress, AcpTurnOutcome, CONVERSATION_SOURCE_DESKTOP,
    CreateConversationTaskCommand, INITIAL_DIRECT_TURN_ID,
};
use crate::config::{ConversationDirectConfig, ConversationRunMode};
use crate::multica_delivery::{
    Delivery,
    local::{DeliveryStore, DeliveryTask, StoreError, SubmissionState},
};

const REQUEST: &str = "direct fixture request";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Pass,
    UnboundRemote,
    MissingResult,
    Queued,
    PendingInteraction,
    LostClaim,
    AutoRetry,
    FollowUp,
}

fn fixture_app(temp: &tempfile::TempDir, case: Case) -> App {
    match case {
        Case::UnboundRemote | Case::MissingResult => start_fixture(temp, "role-command", true),
        Case::AutoRetry => start_fixture(temp, "direct-delivery-retry", true),
        Case::FollowUp => start_fixture(temp, "direct-delivery-follow-up", true),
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
fn direct_first_turn_auto_retry_publishes_only_the_current_delivery() {
    run_direct_first_turn(Case::AutoRetry);
}

#[test]
fn direct_first_turn_stdio_publishes_only_an_owned_final_delivery() {
    for case in [
        Case::Pass,
        Case::UnboundRemote,
        Case::MissingResult,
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
fn successful_workflow_final_worker_accepts_an_owned_single_agent_follow_up() {
    let temp = tempdir().unwrap();
    super::delivery_support::git_repository(&temp);
    let app = fixture_app(&temp, Case::FollowUp);
    let mut command = super::workflow_auto_delivery::single_worker_command(None);
    command.content = REQUEST.into();
    let (task, prepared) = app.prepare_conversation_run(&command).unwrap();
    let claim = delivery_claim(&app.paths, prepared.run());
    let live = claim.clone();
    let app = app
        .with_delivery(
            prepared.run(),
            claim.clone(),
            None,
            crate::multica_delivery::NodeRules {
                require_output: true,
                ..Default::default()
            },
            0,
            move |_| Some(live.clone()),
        )
        .unwrap();
    let (task_id, _, _) = task.accept();
    let result = run_prepared_run_foreground(&app, &task_id, prepared.accept())
        .and_then(|run| run_direct_follow_ups(&app, &run, &claim));
    let cleanup = close_fixture(&app.paths, &task_id);
    result.unwrap();
    cleanup.unwrap();
}

/// Every explicit follow-up of a successfully completed conversation: an unbound chat turn
/// leaves the draft alone; a bound business turn replaces it and publishes only
/// at its own finish; a claim lost before writer admission preserves it.
fn run_direct_follow_ups(app: &App, run: &RunState, claim: &DeliveryTask) -> Result<()> {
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
    assert_eq!(
        first.source.locator.node_id,
        *run.current_node.as_ref().unwrap()
    );
    assert!(first.draft.is_some());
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
    // Same request, session, Attempt and successful Run. The manual path has no
    // automatic scheduler: exercise its real admission and claim boundaries.
    for (operation, revision) in [
        ("chat", 2),
        ("no-result", 2),
        ("work", 3),
        ("lost-before-begin", 5),
    ] {
        let submission = AcpPromptSubmission {
            turn_id: operation.into(),
            operation_id: format!("op-{operation}"),
            adapter_id: AGENT.into(),
            adapter_display_name: AGENT.into(),
            cwd: dir.to_string(),
            input: REQUEST.to_owned().into(),
            attachment_paths: vec![],
            admitted_at: now_rfc3339_like(),
        };
        let AcpTurnExecutionClaim::Claimed(owner) =
            admit_session_turn_for_execution(&snapshot, &submission)?
        else {
            panic!("manual execution not admitted: {operation}");
        };
        let live = Arc::new(Mutex::new(Some(claim.clone())));
        let writer = Arc::new(Mutex::new(None::<rusqlite::Connection>));
        let bind = |owner, task| {
            let live = live.clone();
            let writer = writer.clone();
            app.clone_for_background()
                .as_turn()
                .with_remote_follow_up_delivery(
                    run,
                    owner,
                    task,
                    None,
                    crate::multica_delivery::NodeRules {
                        require_output: true,
                        ..Default::default()
                    },
                    revision,
                    move |_| {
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
                    },
                )
        };
        let before = load();
        let current = if operation == "chat" {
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
            Some(operation.into()),
            worker.continue_ref.clone(),
        )?;
        if operation == "lost-before-begin" {
            std::fs::remove_file(&wire_file)?;
            let db = paths
                .user_gold_band_dir()
                .join("multica-delivery/delivery.db");
            let conn = rusqlite::Connection::open(db.as_std_path())?;
            conn.busy_timeout(std::time::Duration::ZERO)?;
            conn.execute_batch("BEGIN IMMEDIATE")?;
            *writer.lock().unwrap() = Some(conn);
        }
        let skip_result = paths.repo_root.join("wire-skip-result");
        if operation == "no-result" {
            std::fs::write(&skip_result, b"")?;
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
                        turn_id: Some(operation.into()),
                    }),
                )
            });
        if operation == "no-result" {
            std::fs::remove_file(skip_result)?;
        }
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
            anyhow::ensure!(
                !wire_file.try_exists()? && record.revision == before.revision,
                "revoked before writer admission: revision={}, draft={}",
                record.revision,
                record.draft.is_some()
            );
            assert_eq!(record.source, before.source);
            assert_eq!(record.draft, before.draft);
            let error = sent.unwrap_err();
            assert!(
                matches!(
                    error.downcast_ref::<StoreError>(),
                    Some(StoreError::InvalidClaim)
                ),
                "{error:#}"
            );
            finish(operation, AcpTurnOutcome::Failed);
            continue;
        }
        let result = sent?;
        assert_eq!(
            result.turn_outcome,
            AcpTurnOutcome::Completed,
            "{operation}"
        );
        let wire: serde_json::Value = read_json(&wire_file)?;
        let text = wire[0]["text"].as_str().unwrap();
        assert!(text.contains(REQUEST));
        let (retry, header) = with_prompt_snapshot(&snapshot, |p, h| Ok((p, h)))?;
        assert_eq!(header.operation_id, Some(submission.operation_id));
        assert_eq!(header.turn_id.as_deref(), Some(operation));
        assert_eq!(retry.prompt_id, operation);
        assert_eq!(retry.retry_attempt, 0);
        if operation == "chat" {
            assert!(!text.contains(SECTION));
            finish(operation, result.turn_outcome);
            let record = load();
            assert_eq!(record.revision, before.revision);
            assert_eq!(record.source, before.source);
            assert_eq!(record.draft, before.draft);
            continue;
        }
        // A bound business turn gets a directory of its own.
        let (_, directory) = wire_delivery(text);
        assert_ne!(directory, first_dir);
        // The admitted reply already settled on its own clone. Neither a stale
        // first-turn event nor the desktop queue event may publish it again.
        let record = load();
        finish(INITIAL_DIRECT_TURN_ID, AcpTurnOutcome::Completed);
        finish(operation, result.turn_outcome);
        assert_eq!(load(), record);
        if operation == "no-result" {
            assert_eq!(record.revision, revision + 1);
            assert_eq!(record.source, before.source);
            assert_eq!(record.draft, before.draft);
            assert!(!record.has_missing_result());
            assert!(!record.stale_after_change);
            assert!(current.published_delivery(run).is_none());
            continue;
        }
        assert_eq!(record.revision, revision + 2);
        assert_eq!(record.source.prompt_id, operation);
        assert_eq!(record.source.locator, *l);
        assert_eq!(
            record.source.prompt_event_id,
            retry.prompt_event_id.unwrap()
        );
        assert!(
            matches!(record.draft, Some(Delivery::Pass { note: Some(note), .. }) if note == directory)
        );
    }
    Ok(())
}

fn run_direct_first_turn(case: Case) {
    let temp = tempdir().unwrap();
    let mut app = fixture_app(&temp, case);
    let paths = app.paths.clone();
    let (task, prepared) = app.prepare_conversation_run(&direct_command()).unwrap();
    let initial = prepared.run().clone();
    assert_eq!(initial.execution.remote_managed, Some(true));
    let bound = case != Case::UnboundRemote;
    let claim = delivery_claim(&paths, &initial);
    let current_claim = Arc::new(Mutex::new(Some(claim.clone())));
    if bound {
        let live = current_claim.clone();
        app = app
            .with_delivery(
                prepared.run(),
                claim.clone(),
                None,
                // The retry and follow-up fixtures write a note; the others write the
                // bare conclusion that a node without definitions accepts.
                crate::multica_delivery::NodeRules {
                    require_output: matches!(case, Case::AutoRetry | Case::FollowUp),
                    ..Default::default()
                },
                0,
                move |_| live.lock().unwrap().clone(),
            )
            .unwrap();
    }
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        // RunCompleted precedes the Finished callback.
        if let RuntimeLifecycleEvent::RunCompleted {
            attempt_dir: Some(dir),
            ..
        } = event
        {
            // A prompt queued before the first turn settles keeps its draft unpublished.
            if case == Case::Queued {
                enqueue_prompt(Utf8Path::new(&dir), "follow up".to_string(), vec![]).unwrap();
            }
            // So does a request signal still waiting in the attempt.
            if case == Case::PendingInteraction {
                let attempt = AcpAttemptPaths::from_attempt_dir(dir.as_str().into());
                let header = read_lifecycle_header_snapshot(&attempt.snapshot)
                    .unwrap()
                    .unwrap();
                write_pending_permission(
                    &attempt.attempt_dir,
                    "direct-pending-permission",
                    header.turn_id.as_deref().unwrap(),
                    header.prompt_event_id.as_deref().unwrap(),
                    serde_json::json!({"options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]}),
                    now_rfc3339_like(),
                )
                .unwrap();
            }
        }
    }));
    let completion = app.clone_for_background();
    let app = app.with_prompt_turn_lifecycle(Arc::new(move |context, event| {
        if let AcpPromptLifecycleEvent::Finished {
            prompt_id: Some(id),
            outcome,
        } = event
        {
            if case == Case::LostClaim {
                *current_claim.lock().unwrap() = None;
            }
            completion.emit_acp_turn_finished(
                context,
                &id,
                AGENT,
                outcome,
                AcpTurnBatchProgress {
                    completed_reply_count: 1,
                    continues: false,
                },
                None,
            );
        }
        Ok(())
    }));
    let accepted = prepared.accept();
    let (task_id, task_uuid, _) = task.accept();
    let result = run_prepared_run_foreground(&app, &task_id, accepted);
    if case == Case::FollowUp {
        let run = result.unwrap();
        let first = DeliveryStore::open(&paths)
            .unwrap()
            .load(&claim.owner, &claim.remote_task_id)
            .unwrap()
            .unwrap();
        assert_eq!(first.source.prompt_id, INITIAL_DIRECT_TURN_ID);
        let follow_ups = run_direct_follow_ups(&app, &run, &claim);
        let cleanup = close_fixture(&paths, &task_id);
        follow_ups.unwrap();
        cleanup.unwrap();
        return;
    }
    let cleanup = close_fixture(&paths, &task_id);
    drop(app);
    let run = result.unwrap();
    assert_eq!(run.status, RunStatus::Completed, "{case:?}");
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{case:?}");
    cleanup.unwrap();
    let blocks: serde_json::Value = read_json(&paths.repo_root.join("wire-prompt.json")).unwrap();
    assert_eq!(blocks.as_array().unwrap().len(), 1);
    let wire = blocks[0]["text"].as_str().unwrap();
    assert!(wire.contains(REQUEST));
    assert_eq!(
        wire.matches(SECTION).count(),
        usize::from(bound),
        "{case:?}"
    );
    if !bound {
        assert!(!paths.user_gold_band_dir().join("multica-delivery").exists());
        return;
    }
    let record = DeliveryStore::open(&paths)
        .unwrap()
        .load(&claim.owner, &claim.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(record.task, claim);
    // The orchestration names the author: this Run, its cursor and its turn.
    let locator = &record.source.locator;
    assert_eq!(record.source.run_uuid, initial.uuid.unwrap());
    assert_eq!(locator.project_id, paths.project_id);
    assert_eq!(locator.task_uuid, task_uuid);
    assert_eq!(locator.task_id, task_id);
    assert_eq!(locator.run_id, run.id);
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
    if case == Case::AutoRetry {
        let retry = with_prompt_snapshot(&attempt.snapshot, |retry, _| Ok(retry)).unwrap();
        assert_eq!(retry.retry_attempt, 1);
        assert_eq!(record.source.retry_attempt, 1);
        assert_eq!(retry.prompt_id, INITIAL_DIRECT_TURN_ID);
        assert_eq!(record.source.prompt_id, retry.prompt_id);
        assert_eq!(
            record.source.prompt_event_id,
            retry.prompt_event_id.unwrap()
        );
        // The failed attempt's directory is retired; only the retry's draft is published.
        let first: serde_json::Value =
            read_json(&paths.repo_root.join("wire-first-prompt.json")).unwrap();
        let (_, stale_dir) = wire_delivery(first[0]["text"].as_str().unwrap());
        let (_, current_dir) = wire_delivery(wire);
        assert_ne!(
            stale_dir, current_dir,
            "the automatic retry must get a fresh directory"
        );
        assert_eq!(record.revision, 3, "two begins and only one publish");
        assert!(
            matches!(
                &record.draft,
                Some(Delivery::Pass { note: Some(note), .. }) if note == "current"
            ),
            "unexpected retry draft: {:?}",
            record.draft
        );
        assert_eq!(record.output_schema, None);
        assert_eq!(record.submission.state, SubmissionState::None);
        return;
    }
    let header = read_lifecycle_header_snapshot(&attempt.snapshot)
        .unwrap()
        .unwrap();
    assert_eq!(record.source.prompt_id, header.turn_id.unwrap());
    assert_eq!(
        record.source.prompt_event_id,
        header.prompt_event_id.unwrap()
    );
    assert_eq!(record.source.retry_attempt, 0);
    if case == Case::Queued {
        let queue = load_prompt_queue(&attempt.attempt_dir).unwrap();
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].state, QueuedPromptState::Queued);
        assert_eq!(queue.items[0].content, "follow up");
    }
    match case {
        Case::Pass => {
            assert_eq!(record.revision, 2);
            assert!(matches!(record.draft, Some(Delivery::Pass { .. })));
            assert_wire_only_delivery(wire, &attempt, &record.source.prompt_event_id);
        }
        Case::MissingResult => {
            assert_eq!(record.revision, 2);
            assert!(record.has_missing_result());
            assert!(record.draft.is_none());
            assert_eq!(record.submission.state, SubmissionState::None);
            assert_wire_only_delivery(wire, &attempt, &record.source.prompt_event_id);
        }
        // A continued batch, a pending interaction or a lost claim leaves the
        // begun turn neither published nor confirmed missing.
        _ => {
            assert_eq!(record.revision, 1, "{case:?}");
            assert!(!record.has_missing_result(), "{case:?}");
            assert!(record.draft.is_none(), "{case:?}");
        }
    }
}
