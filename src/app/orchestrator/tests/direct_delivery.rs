use super::*;
use crate::acp::{
    connection::AdapterConnectionManager,
    events::{AcpAttemptPaths, AcpRawFrame, read_lifecycle_header_snapshot},
    interaction::AcpInteractionSettlement,
    permission::{permission_request_settlement, write_pending_permission},
    prompt_queue::{QueuedPromptState, enqueue_prompt, load_prompt_queue},
    timeline::read_indexed_timeline_item,
};
use crate::app::{
    AcpPromptLifecycleEvent, AcpTurnBatchProgress, AcpTurnOutcome, CONVERSATION_SOURCE_DESKTOP,
    CreateConversationTaskCommand, INITIAL_DIRECT_TURN_ID,
};
use crate::config::{
    AcpAdapterConfig, ConversationDirectConfig, ConversationRunMode, ManagedAgentConfig,
    RemoteRetryOwner, RemoteTranscriptOrigin,
};
use crate::multica_delivery::{
    Delivery,
    local::{DeliveryStore, DeliveryTask},
};
use crate::storage::GoldBandPaths;

// A non-catalog ID prevents catalog launch defaults from replacing the test binary.
const AGENT: &str = "direct-delivery-fixture";
const REQUEST: &str = "direct fixture request";
const SECTION: &str = "Gold Band remote task delivery";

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
}

fn fixture_app(temp: &tempfile::TempDir, case: Case) -> App {
    let mut paths = GoldBandPaths::new(temp.path().to_str().unwrap());
    paths.user_gold_band_root = paths.repo_root.join("fixture-home");
    paths.runtime_root = paths
        .user_gold_band_root
        .join("projects")
        .join(&paths.project_id);
    let fixture = match case {
        Case::Local | Case::UnboundRemote | Case::MissingResult => "role-command",
        Case::AutoRetry => "direct-delivery-retry",
        _ => "direct-delivery",
    };
    let adapter = AcpAdapterConfig {
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: [
            "--ignored",
            "--exact",
            "acp::client::tests::doctor_adapter_fixture",
            "--nocapture",
        ]
        .map(str::to_string)
        .to_vec(),
        display_name: AGENT.into(),
        env: BTreeMap::from([("GOLD_BAND_DOCTOR_FIXTURE".into(), fixture.into())]),
    };
    let mut config = RuntimeConfig::default();
    config.provider_diagnostics.insert(
        AGENT.into(),
        ProviderDiagnosticSnapshot {
            config_fingerprint: None,
            available: true,
            error: None,
            checked_at: now_rfc3339_like(),
            capabilities: Some(serde_json::json!({})),
        },
    );
    config.use_local_claude = false;
    config.agents.insert(
        AGENT.parse().unwrap(),
        ManagedAgentConfig::new(adapter, ".fixture", vec![]),
    );
    let app = App::with_config_and_paths(paths, config)
        .with_credential_store(crate::app::credentials::test_in_memory_store());
    if case == Case::Local {
        app
    } else {
        app.with_remote_execution()
    }
}

fn direct_command() -> CreateConversationTaskCommand {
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

fn delivery_claim(paths: &GoldBandPaths, run: &RunState) -> DeliveryTask {
    DeliveryTask {
        owner: RemoteRetryOwner {
            origin: RemoteTranscriptOrigin {
                server: "https://cloud.test".into(),
                account: "me@test".into(),
            },
            workspace_id: "workspace-1".into(),
            runtime_id: "runtime-1".into(),
            agent_id: "agent-1".into(),
            issue_id: Some("issue-1".into()),
            project_id: paths.project_id.clone(),
            task_uuid: run.task_uuid.clone().unwrap(),
            run_uuid: run.uuid.clone().unwrap(),
        },
        remote_task_id: "remote-1".into(),
        flow_run_id: "flow-1".into(),
        flow_node_id: "dev".into(),
        flow_round: 1,
    }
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
            .with_direct_delivery(run, candidate, None, 0, move |live| {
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
            .with_direct_delivery(prepared.run(), claim.clone(), None, 0, move |_| {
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
    crate::acp::client::close_direct_conversation(&paths.project_id, &task_id).unwrap();
    AdapterConnectionManager::shared()
        .close_workspace_connections_bounded(&paths.repo_root, Duration::from_secs(2))
        .unwrap();
    drop(app);
    let run = result.unwrap();
    assert_eq!(run.status, RunStatus::Completed, "{case:?}");
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{case:?}");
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
    let record = DeliveryStore::open(&paths)
        .unwrap()
        .load(&claim.owner, &claim.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(record.task, claim);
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
    } else {
        assert_eq!(record.revision, 1, "{case:?}");
        assert!(record.draft.is_none(), "{case:?}");
    }
}
