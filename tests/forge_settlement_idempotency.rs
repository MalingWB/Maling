//! First-batch turn-settlement durable idempotency regressions.
//!
//! Settlement is a durable side effect (merge delta + checkpoint); its operation
//! identity is the full turn locator (run/round/node/attempt + promptId). A
//! redelivered terminal for the same turn (retry, concurrent double delivery,
//! replay after reopening the session) must merge exactly once and late
//! arrivals get the same settlement as the first. Same attempt names in
//! different rounds are different turns; never dedupe by name. The receipt
//! lives in the same `<task_dir>/forge/spec.json` as the Spec (one atomic
//! checkpoint), not a second settlement file.

use camino::Utf8PathBuf;
use gold_band::app::forge_service::{CreateForgeTaskInput, ForgeTurnSettlement};
use gold_band::app::{AcpTurnOutcome, App};
use gold_band::config::RuntimeConfig;
use gold_band::forge::{ForgeSpec, OnFailure};
use gold_band::storage::{GoldBandPaths, StoragePathConfig};
use serde_json::json;
use tempfile::TempDir;

fn path_config() -> StoragePathConfig {
    StoragePathConfig {
        app_key: "forge-settlement",
        config_dir_name: ".gold-band",
        home_env_var: "GOLD_BAND_FORGE_SETTLEMENT_FIXTURE_HOME",
    }
}

fn app_over(root: &Utf8PathBuf) -> App {
    let paths = GoldBandPaths::new_with_path_config(root.clone(), path_config());
    assert!(paths.user_gold_band_root.starts_with(root));
    App::with_config_and_path_config(root.clone(), RuntimeConfig::default(), path_config())
}

fn fixture() -> (App, TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    (app_over(&root), temp)
}

fn task(app: &App) -> String {
    app.create_forge_task(CreateForgeTaskInput {
        title: Some("settlement".into()),
        requirement_content: "source summary".into(),
        agent_type: "claude-acp".into(),
        workflow: None,
        initial_spec: None,
    })
    .unwrap()
    .task
    .id
}

fn write_turn(app: &App, task_id: &str, round: &str, attempt: &str, prompt_id: &str, reply: &str) {
    let dir = app
        .paths
        .attempt_dir(task_id, "run-1", round, "node-1", attempt);
    std::fs::create_dir_all(dir.as_std_path()).unwrap();
    let rows = [
        json!({"item":{"id":"u1","seq":1,"kind":"userTextDelta","timestamp":"1","content":"Continue","raw":{"source":"goldBandPrompt","promptId":prompt_id}}}),
        json!({"item":{"id":"a2","seq":2,"kind":"textDelta","timestamp":"2","content":reply}}),
    ];
    std::fs::write(
        dir.join("acp.timeline.jsonl").as_std_path(),
        rows.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
}

fn settle(
    app: &App,
    task_id: &str,
    round: &str,
    attempt: &str,
    prompt_id: &str,
) -> ForgeTurnSettlement {
    app.forge_settle_turn(
        task_id,
        "run-1",
        round,
        "node-1",
        attempt,
        Some(prompt_id),
        AcpTurnOutcome::Completed,
    )
    .unwrap()
    .unwrap()
}

fn stage_count(spec: &ForgeSpec) -> usize {
    spec.workflows[0].stages.len()
}

const DEV_STAGE: &str = r#"{"role":"dev","goal":"<输入>需求\n<产出>代码\n<边界>不做部署\n<验收>测试通过","outputKind":"none","onFailure":"retry","manualCheck":false}"#;

fn delta_json(intent: &str) -> String {
    format!("```json\n{{\"intent\":\"{intent}\",\"stages\":[{DEV_STAGE}]}}\n```")
}

#[test]
fn source_interview_requires_approval_of_this_revision_for_this_prompt_only() {
    use gold_band::app::CreateConversationTaskCommand;
    use gold_band::config::{ConversationDirectConfig, ConversationRunMode};
    let (app, temp) = fixture();
    let mut input = CreateConversationTaskCommand::new(
        "fixture",
        "Discuss the release process".into(),
        ConversationRunMode::Direct,
    );
    input.direct_config = Some(ConversationDirectConfig {
        agent_type: "claude-acp".into(),
        model_id: None,
        permission_mode: None,
        auto_accept: false,
        config_options: Default::default(),
        model_bound_overrides: Default::default(),
    });
    let source = app.prepare_conversation_task(&input).unwrap().accept().0;
    input.forge_source_task_id = Some(source);
    let id = app.prepare_conversation_task(&input).unwrap().accept().0;
    let uuid = app.task_show(&id).unwrap().uuid.unwrap();
    let turn = |prompt: &str, reply: &str| {
        write_turn(&app, &id, "round-1", prompt, prompt, reply);
        settle(&app, &id, "round-1", prompt, prompt)
    };
    let current = || app.forge_spec(&id).unwrap().unwrap();
    let review = |questions: serde_json::Value| {
        format!(
            "```json\n{}\n```",
            json!({
                "name":"Delivery", "intent":"Check before delivery", "consensus":"Review, then test.\nStop on failure.",
                "openQuestions": questions
            })
        )
    };
    assert!(!turn("early", &delta_json("unapproved")).spec_updated);
    assert!(
        turn(
            "clarify",
            &review(json!([{"question":"Retry?", "recommendation":"No"}]))
        )
        .spec_updated
    );
    let pending = current();
    assert!(pending.workflows.is_empty());
    assert!(
        app.forge_confirm_generation(&id, &uuid, pending.revision, "not-ready")
            .is_err()
    );
    assert!(turn("answer", &review(json!([]))).spec_updated);
    let plan = current();
    assert!(
        app.forge_compile_for_instance(&plan, &id, &uuid, 1, None)
            .is_err()
    );
    assert!(app.save_forge_spec_for_instance(&id, &uuid, &plan).is_err());
    assert!(
        app.forge_confirm_generation(&id, "recycled", plan.revision, "invalid")
            .is_err()
    );
    assert!(
        app.forge_confirm_generation(&id, &uuid, pending.revision, "stale")
            .is_err()
    );
    app.forge_confirm_generation(&id, &uuid, plan.revision, "first")
        .unwrap();
    assert!(!turn("unrelated", &delta_json("spoof")).spec_updated);
    assert!(turn("change", &review(json!([]))).spec_updated);
    assert!(!turn("first", &delta_json("stale")).spec_updated);
    assert!(current().workflows.is_empty());
    let revision = current().revision;
    app.forge_confirm_generation(&id, &uuid, revision, "commit")
        .unwrap();
    assert!(
        app.forge_confirm_generation(&id, &uuid, revision, "double")
            .is_err()
    );
    let reopened = app_over(&Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
    write_turn(
        &reopened,
        &id,
        "round-1",
        "generation",
        "commit",
        &delta_json("accepted"),
    );
    assert!(settle(&reopened, &id, "round-1", "generation", "commit").spec_updated);
    let generated = current();
    assert_eq!(stage_count(&generated), 1);
    assert!(settle(&reopened, &id, "round-1", "generation", "commit").spec_updated);
    assert_eq!(current().revision, generated.revision);
    assert!(turn("revise", &delta_json("later edit")).spec_updated);
    assert_eq!(stage_count(&current()), 2);
}

#[test]
fn redelivered_terminal_settles_the_same_turn_exactly_once() {
    let (app, _temp) = fixture();
    let task_id = task(&app);

    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    let first = settle(&app, &task_id, "round-1", "attempt-1", "p1");
    assert!(first.spec_updated);
    let after_first = app.forge_spec(&task_id).unwrap().unwrap();
    let expected_stages = stage_count(&after_first);
    let expected_revision = after_first.revision;
    let expected_intent = after_first.intent.clone();

    // Redelivery of the same terminal event: identical outcome, no second merge.
    for round in 1..=2 {
        let repeat = settle(&app, &task_id, "round-1", "attempt-1", "p1");
        assert_eq!(
            repeat,
            ForgeTurnSettlement {
                spec_updated: true,
                error: None
            },
            "redelivery {round} must replay the first settlement"
        );
        let spec = app.forge_spec(&task_id).unwrap().unwrap();
        assert_eq!(
            stage_count(&spec),
            expected_stages,
            "stages must not be appended twice"
        );
        assert_eq!(
            spec.revision, expected_revision,
            "checkpoint must not advance again"
        );
        assert_eq!(spec.intent, expected_intent);
    }
}

#[test]
fn a_reopened_session_does_not_reapply_a_settled_turn() {
    let (app, temp) = fixture();
    let task_id = task(&app);
    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    let first = settle(&app, &task_id, "round-1", "attempt-1", "p1");
    assert!(first.spec_updated);
    let expected = app.forge_spec(&task_id).unwrap().unwrap();
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task_id));
    let on_disk = gold_band::storage::read_json::<serde_json::Value>(&path).unwrap();

    // A new App instance over the same root is a reopened session.
    let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    let reopened = app_over(&root);
    let replay = settle(&reopened, &task_id, "round-1", "attempt-1", "p1");
    assert_eq!(
        replay,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        },
        "replay must report the same settlement as the first delivery"
    );
    let spec = reopened.forge_spec(&task_id).unwrap().unwrap();
    assert_eq!(stage_count(&spec), stage_count(&expected));
    assert_eq!(spec.revision, expected.revision);
    assert_eq!(spec.intent, expected.intent);
    assert_eq!(
        gold_band::storage::read_json::<serde_json::Value>(&path).unwrap(),
        on_disk,
        "replay must not rewrite the archive"
    );
}

#[test]
fn same_attempt_name_in_a_different_round_is_a_different_turn() {
    let (app, _temp) = fixture();
    let task_id = task(&app);

    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    assert!(settle(&app, &task_id, "round-1", "attempt-1", "p1").spec_updated);

    // Same run/node/attempt/prompt name, a later round: a distinct turn that
    // must settle on its own, not be swallowed by the round-1 receipt.
    write_turn(
        &app,
        &task_id,
        "round-2",
        "attempt-1",
        "p1",
        &delta_json("second"),
    );
    let later = settle(&app, &task_id, "round-2", "attempt-1", "p1");
    assert_eq!(
        later,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        }
    );
    let spec = app.forge_spec(&task_id).unwrap().unwrap();
    assert_eq!(spec.intent, "second");
    assert_eq!(
        stage_count(&spec),
        2,
        "both turns each append their unnamed stage"
    );
}

#[cfg(windows)]
#[test]
fn committed_turn_reports_pending_title_and_replay_repairs_it() {
    use gold_band::runtime::ForgeNaming;
    use std::os::windows::fs::OpenOptionsExt;
    let (app, _temp) = fixture();
    let id = task(&app);
    let path = app.paths.task_file(&id);
    let mut metadata = app.task_show(&id).unwrap();
    metadata.forge_naming = Some(ForgeNaming::Automatic {
        fallback: metadata.title.clone(),
    });
    gold_band::storage::write_json(&path, &metadata).unwrap();
    write_turn(
        &app,
        &id,
        "round-1",
        "attempt-1",
        "p1",
        "```json\n{\"name\":\"Updated\"}\n```",
    );
    let guard = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let first = settle(&app, &id, "round-1", "attempt-1", "p1");
    let draft = app.forge_spec(&id).unwrap().unwrap();
    assert_eq!(draft.name.as_deref(), Some("Updated"));
    assert!(
        first.spec_updated,
        "a derived title failure must not undo the committed outcome"
    );
    assert_eq!(
        first.error.as_ref().map(|e| e.code()),
        Some("forge/title-sync-pending")
    );
    drop(guard);
    let replay = settle(&app, &id, "round-1", "attempt-1", "p1");
    assert!(replay.spec_updated && replay.error.is_none());
    assert_eq!(
        app.task_show(&id).unwrap().title.as_deref(),
        Some("Updated")
    );
    assert_eq!(
        app.forge_spec(&id).unwrap().unwrap().revision,
        draft.revision
    );
}

#[test]
fn old_receipt_projects_latest_draft_but_preserves_manual_titles() {
    use gold_band::runtime::ForgeNaming;
    let (app, _temp) = fixture();
    let id = task(&app);
    let path = app.paths.task_file(&id);
    let mut task = app.task_show(&id).unwrap();
    task.forge_naming = Some(ForgeNaming::Automatic { fallback: None });
    gold_band::storage::write_json(&path, &task).unwrap();
    for (attempt, name) in [("a", "First"), ("b", "Latest")] {
        write_turn(
            &app,
            &id,
            "r",
            attempt,
            attempt,
            &format!("```json\n{{\"name\":\"{name}\"}}\n```"),
        );
        assert!(settle(&app, &id, "r", attempt, attempt).spec_updated);
    }
    let revision = app.forge_spec(&id).unwrap().unwrap().revision;
    for (naming, expected) in [
        (ForgeNaming::Automatic { fallback: None }, "Latest"),
        (ForgeNaming::Manual, "Personal"),
    ] {
        let mut task = app.task_show(&id).unwrap();
        task.title = Some("Personal".into());
        task.forge_naming = Some(naming);
        gold_band::storage::write_json(&path, &task).unwrap();
        assert!(settle(&app, &id, "r", "a", "a").error.is_none());
        assert_eq!(app.task_show(&id).unwrap().title.as_deref(), Some(expected));
        assert_eq!(app.forge_spec(&id).unwrap().unwrap().revision, revision);
    }
}

#[test]
fn baseline_budget_rejects_large_turn_before_its_receipt_and_revision() {
    let (app, _temp) = fixture();
    let id = task(&app);
    write_turn(
        &app,
        &id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    assert!(settle(&app, &id, "round-1", "attempt-1", "p1").spec_updated);
    let before = app.forge_spec(&id).unwrap().unwrap();
    let large = "x".repeat(100 * 1024);
    write_turn(&app, &id, "round-1", "attempt-2", "p2", &delta_json(&large));
    let oversized = settle(&app, &id, "round-1", "attempt-2", "p2");
    assert_eq!(
        oversized.error.as_ref().map(|e| e.code()),
        Some("forge/baseline-too-large")
    );
    assert!(!oversized.spec_updated);
    assert_eq!(
        serde_json::to_value(app.forge_spec(&id).unwrap().unwrap()).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    write_turn(
        &app,
        &id,
        "round-1",
        "attempt-2",
        "p2",
        &delta_json("short"),
    );
    assert!(settle(&app, &id, "round-1", "attempt-2", "p2").spec_updated);
    assert_eq!(
        app.forge_spec(&id).unwrap().unwrap().revision,
        before.revision + 1
    );
}

#[test]
fn concurrent_duplicate_settlements_commit_once_and_agree() {
    let (app, _temp) = fixture();
    let task_id = task(&app);
    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );

    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        let settle_at_barrier = |label: usize| {
            barrier.wait();
            (label, settle(&app, &task_id, "round-1", "attempt-1", "p1"))
        };
        let one = scope.spawn(move || settle_at_barrier(1));
        let two = scope.spawn(move || settle_at_barrier(2));
        barrier.wait();
        let (one, two) = (one.join().unwrap(), two.join().unwrap());
        assert_eq!(one.0, 1);
        assert_eq!(two.0, 2);
        assert_eq!(one.1, two.1, "both callers observe the same settlement");
        assert!(one.1.spec_updated);
    });

    let spec = app.forge_spec(&task_id).unwrap().unwrap();
    assert_eq!(
        stage_count(&spec),
        1,
        "the unnamed stage is appended exactly once"
    );
    assert_eq!(spec.intent, "first");
}

#[test]
fn settled_receipts_survive_full_spec_saves_and_stage_edits() {
    let (app, _temp) = fixture();
    let task_id = task(&app);
    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    assert!(settle(&app, &task_id, "round-1", "attempt-1", "p1").spec_updated);

    // Authoritative full saves and preview edits rewrite the draft through the
    // same checkpoint; the settled-turn receipt must survive them.
    let mut saved = app.forge_spec(&task_id).unwrap().unwrap();
    saved.intent = "edited".into();
    app.save_forge_spec(&task_id, &saved).unwrap();
    let stage_id = saved.workflows[0].stages[0].id.as_deref().unwrap();
    app.forge_update_stage_failure(&task_id, stage_id, OnFailure::End)
        .unwrap();

    let replay = settle(&app, &task_id, "round-1", "attempt-1", "p1");
    assert_eq!(
        replay,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        }
    );
    let spec = app.forge_spec(&task_id).unwrap().unwrap();
    assert_eq!(spec.intent, "edited");
    assert_eq!(
        spec.workflows[0].stages[0].on_failure,
        OnFailure::End,
        "the edit survives the replay"
    );
}

#[test]
fn a_replayed_settled_prompt_stays_confirmed_after_its_reply_becomes_unreadable() {
    let (app, _temp) = fixture();
    let task_id = task(&app);
    let attempt_dir = app
        .paths
        .attempt_dir(&task_id, "run-1", "round-1", "node-1", "attempt-1");
    let timeline = attempt_dir.join("acp.timeline.jsonl");

    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    assert!(settle(&app, &task_id, "round-1", "attempt-1", "p1").spec_updated);
    let expected = app.forge_spec(&task_id).unwrap().unwrap();
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task_id));
    let on_disk = gold_band::storage::read_json::<serde_json::Value>(&path).unwrap();

    // A newer prompt now owns the same attempt's timeline: the settled reply is
    // no longer the current exchange and cannot be re-read.
    write_turn(&app, &task_id, "round-1", "attempt-1", "p2", "no fence");
    let late = settle(&app, &task_id, "round-1", "attempt-1", "p1");
    assert_eq!(
        late,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        },
        "the receipt, not the timeline, proves the settled turn"
    );
    assert_eq!(
        gold_band::storage::read_json::<serde_json::Value>(&path).unwrap(),
        on_disk,
        "replay must not rewrite the archive"
    );
    assert_eq!(
        app.forge_spec(&task_id).unwrap().unwrap().revision,
        expected.revision
    );

    // Log rotation removes the attempt transcript entirely.
    std::fs::remove_file(timeline.as_std_path()).unwrap();
    let rotated = settle(&app, &task_id, "round-1", "attempt-1", "p1");
    assert_eq!(
        rotated,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        }
    );
    assert_eq!(
        gold_band::storage::read_json::<serde_json::Value>(&path).unwrap(),
        on_disk
    );
}

#[test]
fn a_later_turn_remains_settleable_after_an_earlier_replay() {
    let (app, _temp) = fixture();
    let task_id = task(&app);
    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    assert!(settle(&app, &task_id, "round-1", "attempt-1", "p1").spec_updated);

    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-2",
        "p2",
        &delta_json("second"),
    );
    assert!(settle(&app, &task_id, "round-1", "attempt-2", "p2").spec_updated);
    let before = app.forge_spec(&task_id).unwrap().unwrap();

    // A late replay of round-1 must not disturb the newer turn, and a genuinely
    // new attempt after the replay still settles.
    let replay = settle(&app, &task_id, "round-1", "attempt-1", "p1");
    assert_eq!(
        replay,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        }
    );
    let unchanged = app.forge_spec(&task_id).unwrap().unwrap();
    assert_eq!(unchanged.revision, before.revision);

    write_turn(
        &app,
        &task_id,
        "round-1",
        "attempt-3",
        "p3",
        &delta_json("third"),
    );
    let third = settle(&app, &task_id, "round-1", "attempt-3", "p3");
    assert_eq!(
        third,
        ForgeTurnSettlement {
            spec_updated: true,
            error: None
        }
    );
    let spec = app.forge_spec(&task_id).unwrap().unwrap();
    assert_eq!(spec.intent, "third");
    assert_eq!(spec.revision, before.revision + 1);
}

#[test]
fn never_seeded_forge_task_can_initialize_on_first_delta() {
    let (app, _temp) = fixture();
    let id = task(&app);
    assert!(app.forge_spec(&id).unwrap().is_none());
    write_turn(
        &app,
        &id,
        "round-1",
        "attempt-1",
        "p1",
        &delta_json("first"),
    );
    assert!(settle(&app, &id, "round-1", "attempt-1", "p1").spec_updated);
    assert_eq!(stage_count(&app.forge_spec(&id).unwrap().unwrap()), 1);
}

#[test]
fn lost_first_interview_must_not_authorize_a_source_workflow() {
    use gold_band::app::{AcpLiveEventContext, CreateConversationTaskCommand};
    use gold_band::config::{ConversationDirectConfig, ConversationRunMode};
    let (app, _temp) = fixture();
    let mut input = CreateConversationTaskCommand::new(
        "fixture",
        "Discuss the release process".into(),
        ConversationRunMode::Direct,
    );
    input.direct_config = Some(ConversationDirectConfig {
        agent_type: "claude-acp".into(),
        model_id: None,
        permission_mode: None,
        auto_accept: false,
        config_options: Default::default(),
        model_bound_overrides: Default::default(),
    });
    input.forge_source_task_id = Some(app.prepare_conversation_task(&input).unwrap().accept().0);
    for lose_archive in [false, true] {
        let id = app.prepare_conversation_task(&input).unwrap().accept().0;
        let uuid = app.task_show(&id).unwrap().uuid.unwrap();
        let seeded = app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap();
        assert!(seeded.consensus.is_some() && seeded.spec.workflows.is_empty());
        write_turn(
            &app,
            &id,
            "round-1",
            "attempt-1",
            "p1",
            &delta_json("first"),
        );
        let dir = app.paths.task_dir(&id);
        if lose_archive {
            std::fs::remove_file(gold_band::forge::archive::spec_archive_path(&dir)).unwrap();
            let error = app.forge_spec_for_instance(&id, &uuid).unwrap_err();
            assert_eq!(
                error.downcast_ref::<gold_band::forge::ForgeError>(),
                Some(&gold_band::forge::ForgeError::DraftMissing)
            );
        }
        let ctx = AcpLiveEventContext {
            task_id: id.clone(),
            task_uuid: Some(uuid),
            run_id: "run-1".into(),
            round_id: "round-1".into(),
            node_id: "node-1".into(),
            attempt_id: "attempt-1".into(),
            outer_node_id: None,
            outer_attempt_id: None,
        };
        let result =
            app.forge_settle_turn_for_instance(&ctx, Some("p1"), AcpTurnOutcome::Completed);
        let persisted = gold_band::forge::archive::load_spec_archive(&dir).unwrap();
        let stages = persisted
            .as_ref()
            .map(|s| s.workflows.iter().map(|w| w.stages.len()).sum::<usize>());
        assert!(
            persisted.as_ref().is_none_or(|s| s.workflows.is_empty()),
            "lose_archive={lose_archive}, settlement={result:?}, persisted stages={stages:?}"
        );
        assert!(
            result.is_err()
                || matches!(result, Ok(Some(ref s)) if !s.spec_updated && s.error.is_some()),
            "lose_archive={lose_archive}, expected rejection, got {result:?}"
        );
    }
}
