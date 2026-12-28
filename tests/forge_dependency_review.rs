//! Dependency suggestions are authoring data, not authority to bind a worker.
use camino::Utf8PathBuf;
use gold_band::app::forge_service::{
    ForgeCompileOutcome, ForgeCompileSaved, ForgeSourceItem, StaleForgeTrial,
};
use gold_band::app::{
    AcpTurnOutcome, App, CreateConversationTaskCommand, forge_service::ForgeTurnSettlement,
};
use gold_band::config::{ConversationDirectConfig, ConversationRunMode, RuntimeConfig};
use gold_band::forge::{ForgeError, ForgeSpec};
use gold_band::storage::{GoldBandPaths, StoragePathConfig};
use gold_band::workflow_dependency::{
    DependencyAction, DependencyCandidate, DependencyDecision, DependencyUsage, resources,
};
use serde_json::{Value, json};

fn app_at(root: &std::path::Path) -> App {
    let root = Utf8PathBuf::from_path_buf(root.to_owned()).unwrap();
    let config = StoragePathConfig {
        app_key: "forge-dependency-review",
        config_dir_name: ".gold-band",
        home_env_var: "GOLD_BAND_FORGE_DEPENDENCY_REVIEW_FIXTURE_HOME",
    };
    assert!(
        GoldBandPaths::new_with_path_config(root.clone(), config)
            .user_gold_band_root
            .starts_with(&root)
    );
    App::with_config_and_path_config(root, RuntimeConfig::default(), config)
}

fn input() -> CreateConversationTaskCommand {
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
    input
}

fn source_interview(app: &App) -> (String, String) {
    let mut input = input();
    input.forge_source_task_id = Some(app.prepare_conversation_task(&input).unwrap().accept().0);
    let id = app.prepare_conversation_task(&input).unwrap().accept().0;
    let uuid = app.task_show(&id).unwrap().uuid.unwrap();
    (id, uuid)
}

fn turn(app: &App, id: &str, prompt: &str, delta: Value) -> ForgeTurnSettlement {
    let dir = app
        .paths
        .attempt_dir(id, "run-1", "round-1", "node-1", prompt);
    std::fs::create_dir_all(&dir).unwrap();
    let user = json!({"item":{"id":"u1","seq":1,"kind":"userTextDelta","timestamp":"1","content":"Continue","raw":{"source":"goldBandPrompt","promptId":prompt}}});
    let reply = json!({"item":{"id":"a2","seq":2,"kind":"textDelta","timestamp":"2","content":format!("```json\n{delta}\n```")}});
    std::fs::write(dir.join("acp.timeline.jsonl"), format!("{user}\n{reply}\n")).unwrap();
    app.forge_settle_turn(
        id,
        "run-1",
        "round-1",
        "node-1",
        prompt,
        Some(prompt),
        AcpTurnOutcome::Completed,
    )
    .unwrap()
    .unwrap()
}

fn clarify() -> Value {
    json!({"name":"Release", "intent":"Review before delivery", "consensus":"Review then test.", "openQuestions":[]})
}

fn stage(id: &str) -> Value {
    json!({"id":id,"role":"dev","goal":"<输入>需求\n<产出>代码\n<边界>不做部署\n<验收>测试通过","outputKind":"none","onFailure":"retry"})
}

#[test]
fn approval_reserves_space_for_revocation_even_without_files() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    let (id, uuid) = source_interview(&app);
    for revision in 2..=6 {
        assert!(turn(&app, &id, &format!("step-{revision}"), clarify()).spec_updated);
    }
    // Calibrate against the authoring payload, not the UI preview. Each ASCII 'x'
    // takes one JSON byte, so removing the reported excess fills revision 7 exactly.
    const BUDGET: usize = 96 * 1024;
    let mut plan = clarify();
    plan["consensus"] = json!("x".repeat(BUDGET));
    let probe = turn(&app, &id, "measure-baseline", plan.clone());
    assert!(!probe.spec_updated);
    let Some(ForgeError::BaselineTooLarge { bytes, budget, .. }) = probe.error else {
        panic!("expected the oversized baseline to report its byte count");
    };
    assert_eq!(budget, BUDGET);
    assert_eq!(app.forge_spec(&id).unwrap().unwrap().revision, 6);
    plan["consensus"] = json!("x".repeat(BUDGET - (bytes - budget)));
    assert!(turn(&app, &id, "at-limit", plan).spec_updated);
    let revision = app.forge_spec(&id).unwrap().unwrap().revision;
    assert_eq!(revision, 7);
    let result = app.forge_confirm_generation(&id, &uuid, revision, "reserved");
    assert!(
        matches!(
            result.unwrap_err().downcast_ref::<ForgeError>(),
            Some(ForgeError::BaselineTooLarge { bytes, budget, .. }) if *budget == BUDGET && *bytes == BUDGET + 1
        ),
        "must reserve the extra revision digit at revision 10 for cancellation"
    );
    assert_eq!(app.forge_spec(&id).unwrap().unwrap().revision, revision);
    assert!(turn(&app, &id, "shorter", clarify()).spec_updated);
    app.forge_confirm_generation(&id, &uuid, revision + 1, "short-approved")
        .unwrap();
}

#[test]
fn clarification_cannot_invent_a_candidate_from_history() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    let (id, _) = source_interview(&app);
    let before = app.forge_spec(&id).unwrap().unwrap().revision;
    let mut proposal = clarify();
    proposal["dependencyPlan"] = json!([{"candidateId":"history-only","stageId":"check","action":"external","usage":"required","purpose":"Verify"}]);
    let settlement = turn(&app, &id, "suggest", proposal);
    assert!(
        !settlement.spec_updated,
        "unverified candidate advanced the draft: {settlement:?}"
    );
    assert_eq!(app.forge_spec(&id).unwrap().unwrap().revision, before);
}

#[test]
fn confirmed_turn_cannot_introduce_an_unreviewed_worker_dependency() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    let (id, uuid) = source_interview(&app);
    assert!(turn(&app, &id, "clarify", clarify()).spec_updated);
    let plan = app.forge_spec(&id).unwrap().unwrap();
    let approved = app
        .forge_confirm_generation(&id, &uuid, plan.revision, "generate")
        .unwrap();
    let mut worker = stage("check");
    worker["dependencies"] = json!([{"id":"history-only","kind":"cli","name":"lint","purpose":"Verify","usage":"required"}]);
    let settlement = turn(&app, &id, "generate", json!({"stages":[worker]}));
    assert!(
        !settlement.spec_updated,
        "unreviewed dependency was silently accepted: {settlement:?}"
    );
    assert_eq!(
        app.forge_spec(&id).unwrap().unwrap().revision,
        approved.spec.revision + 1,
        "revoking a consumed approval is a durable change, not a successful merge"
    );
}

#[test]
fn pending_decisions_summary_returns_only_current_revision_and_count() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    let (id, uuid) = source_interview(&app);
    let mut plan = clarify();
    plan["openQuestions"] = json!(["business question one", "business question two"]);
    assert!(turn(&app, &id, "pending", plan).spec_updated);
    let count = || {
        json!(
            app.forge_spec_summary_for_instance(&id, &uuid)
                .unwrap()
                .unwrap()
        )
    };
    let first = app.forge_spec(&id).unwrap().unwrap();
    assert_eq!(
        count(),
        json!({"revision": first.revision, "openQuestionCount": 2})
    );
    assert!(
        app.forge_spec_summary_for_instance(&id, "different-instance")
            .is_err()
    );
    assert!(turn(&app, &id, "resolved", clarify()).spec_updated);
    assert_eq!(
        count(),
        json!({"revision": first.revision+1, "openQuestionCount": 0})
    );
}

#[test]
fn approved_json_draft_diagnostics_follow_edits_without_publication() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    let (id, uuid) = source_interview(&app);
    let preview = || json!(app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap());
    let library = app.paths.workflow_templates_file();
    let before = std::fs::read(&library).ok();
    assert!(turn(&app, &id, "review", clarify()).spec_updated);
    let plan = preview();
    assert!(plan["diagnostics"].is_null());
    app.forge_confirm_generation(&id, &uuid, plan["revision"].as_u64().unwrap(), "generate")
        .unwrap();
    let checks = |complete: bool| {
        ["quantity", "date"].map(|id| {
            let mut s = stage(id);
            s["outputKind"] = json!("json");
            s["schemaHint"] = json!({"checked":"boolean"});
            if complete {
                s["successCondition"] = json!("$.checked == true");
            }
            s
        })
    };
    let mut report = stage("report");
    report["outputKind"] = json!("markdown");
    let [q, d] = checks(false);
    assert!(turn(&app, &id, "generate", json!({"stages":[q,d,report]})).spec_updated);
    let errors = ["quantity", "date"]
        .map(|stage| json!({"code":"forge/missing-success-condition","context":{"stage":stage}}));
    let incomplete = preview();
    assert_eq!(incomplete["diagnostics"], json!(errors));
    report["artifact"] = json!("summary");
    assert!(turn(&app, &id, "report-only", json!({"stages":[report]})).spec_updated);
    let edited = preview();
    assert!(edited["revision"].as_u64() > incomplete["revision"].as_u64());
    assert_eq!(edited["diagnostics"], json!(errors));
    assert!(turn(&app, &id, "repair", json!({"stages":checks(true)})).spec_updated);
    assert_eq!(preview()["diagnostics"], json!([]));
    assert_eq!(std::fs::read(&library).ok(), before);
}

/// Drive an approved first JSON generation up to, but not including, the preview
/// read. Task creation here initializes the template library (`last_created_workflow`
/// bookkeeping), which is fixture initialization, not a draft publication.
fn approved_first_json_draft(app: &App, conditions: [&str; 2]) -> (String, String) {
    let (id, uuid) = source_interview(app);
    let mut plan = clarify();
    plan["consensus"] =
        json!("1. Check quantities.\n2. Check dates.\n3. Deliver the summary report.");
    assert!(turn(app, &id, "plan", plan).spec_updated);
    let revision = app.forge_spec(&id).unwrap().unwrap().revision;
    let approved = app
        .forge_confirm_generation(&id, &uuid, revision, "generate")
        .unwrap();
    let mut stages = Vec::new();
    for (id, condition) in ["quantity", "date"].into_iter().zip(conditions) {
        let mut s = stage(id);
        s["outputKind"] = json!("json");
        s["artifact"] = json!(id);
        s["schemaHint"] = json!({"checked":"boolean"});
        s["successCondition"] = json!(condition);
        stages.push(s);
    }
    let mut report = stage("report");
    report["outputKind"] = json!("markdown");
    stages.push(report);
    assert!(
        turn(
            app,
            &id,
            "generate",
            json!({"stages":stages,"openQuestions":[]})
        )
        .spec_updated
    );
    assert_eq!(
        app.forge_spec(&id).unwrap().unwrap().revision,
        approved.spec.revision + 1
    );
    (id, uuid)
}

fn approved_first_json_preview(app: &App, conditions: [&str; 2]) -> (String, String, Value) {
    let (id, uuid) = approved_first_json_draft(app, conditions);
    let preview = json!(app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap());
    (id, uuid, preview)
}

#[test]
fn approved_complete_json_first_generation_saves_on_first_attempt() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    let (id, uuid, preview) = approved_first_json_preview(&app, ["$.checked == true"; 2]);
    assert_eq!(preview["diagnostics"], json!([]));
    assert!(preview["draftRepairPrompt"].is_null());
    let draft = app.forge_spec(&id).unwrap().unwrap();
    assert_eq!(draft.revision, preview["revision"].as_u64().unwrap());
    let saved = saved(app.forge_compile_for_instance(&draft, &id, &uuid, 1, None));
    assert_eq!((saved.created_count, saved.updated_count), (1, 0));
    assert_eq!(saved.template_ids.len(), 1);
    assert!(saved.trial.is_some());
}

#[test]
fn approved_invalid_json_first_generation_reports_each_stage_without_publishing() {
    let temp = tempfile::tempdir().unwrap();
    let app = app_at(temp.path());
    // Baseline after the fixture's own library initialization, before the first
    // diagnostics read: the zero-write window covers the entire preview flow.
    let (id, uuid) = approved_first_json_draft(&app, ["$.checked =~ true", "$.missing == true"]);
    let library = app.paths.workflow_templates_file();
    let before = std::fs::read(&library).ok();
    let preview = json!(app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap());
    assert_eq!(
        preview["diagnostics"],
        json!([
            {"code":"forge/invalid-success-expression","context":{"stage":"quantity"}},
            {"code":"forge/unknown-success-path","context":{"stage":"date"}}
        ])
    );
    assert!(preview["draftRepairPrompt"].is_string());
    assert_eq!(
        preview,
        json!(app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap())
    );
    assert_eq!(std::fs::read(&library).ok(), before);
}

const RULE: &str = "Require a signed receipt before release.";

fn document_interview(
    temp: &tempfile::TempDir,
    body: &str,
) -> (App, String, String, DependencyCandidate) {
    use gold_band::config::SkillSource;
    use gold_band::skill::claude_plugin::{select_workbuddy_directory, workbuddy_source};
    use std::fs;
    let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    let plugin = root.join("checks");
    fs::create_dir(root.join("repo")).unwrap();
    let app = app_at(root.join("repo").as_std_path());
    for (path, text) in [
        (
            ".codebuddy-plugin/plugin.json",
            r#"{"name":"checks","version":"1.0.0"}"#,
        ),
        ("commands/check.md", "Read [rules](../docs/rules.md)."),
        ("docs/rules.md", body),
    ] {
        let file = plugin.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    select_workbuddy_directory(&app.paths, SkillSource::Project, &plugin).unwrap();
    let source = workbuddy_source(&app.paths, SkillSource::Project).unwrap();
    let mut command = input();
    command.forge_source_items = Some(vec![ForgeSourceItem::Plugin {
        source: source.source,
        asset_id: source
            .assets
            .iter()
            .find(|a| a.name == "check")
            .unwrap()
            .asset_id
            .clone(),
    }]);
    let (id, uuid, _) = app.prepare_conversation_task(&command).unwrap().accept();
    let uuid = uuid.unwrap();
    let preview = app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap();
    assert_eq!(preview.dependency_candidates.len(), 1);
    let candidate = preview.dependency_candidates[0].clone();
    assert_eq!(
        candidate.digest,
        Some(blake3::hash(body.as_bytes()).to_hex().to_string())
    );
    fs::remove_dir_all(plugin).unwrap(); // all subsequent operations must use the frozen version
    (app, id, uuid, candidate)
}

fn retain(candidate: &DependencyCandidate, stage: &str) -> DependencyDecision {
    DependencyDecision {
        candidate_id: candidate.id.clone(),
        action: DependencyAction::Retain,
        stage_id: Some(stage.into()),
        purpose: "Verify receipt".into(),
        usage: DependencyUsage::Required,
    }
}

fn generated(app: &App, id: &str, uuid: &str, candidate: &DependencyCandidate) -> ForgeSpec {
    assert!(turn(app, id, "plan", clarify()).spec_updated);
    let draft = app.forge_spec(id).unwrap().unwrap();
    app.forge_confirm_generation_with_dependencies(
        id,
        uuid,
        draft.revision,
        "create",
        vec![retain(candidate, "check")],
    )
    .unwrap();
    let result = turn(
        app,
        id,
        "create",
        json!({"stages":[stage("check"),stage("report")]}),
    );
    assert!(result.spec_updated, "{result:?}");
    app.forge_spec(id).unwrap().unwrap()
}

fn saved(result: anyhow::Result<ForgeCompileOutcome>) -> ForgeCompileSaved {
    match result.unwrap() {
        ForgeCompileOutcome::Saved(saved) => saved,
        other => panic!("expected save, got {other:?}"),
    }
}

#[cfg(windows)]
#[test]
fn failed_approval_checkpoint_does_not_publish_a_resolvable_resource() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, RULE);
    assert!(turn(&app, &id, "clarify", clarify()).spec_updated);
    let revision = app.forge_spec(&id).unwrap().unwrap().revision;
    let decision = retain(&candidate, "check");
    let dep = decision.binding(&candidate).unwrap().unwrap();
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&id));
    // Permit snapshot reads but deny the atomic checkpoint replacement at commit.
    let guard = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .unwrap();
    let confirm = || {
        app.forge_confirm_generation_with_dependencies(
            &id,
            &uuid,
            revision,
            "approve",
            vec![decision.clone()],
        )
    };
    let failed = confirm();
    drop(guard);
    assert!(failed.is_err());
    assert_eq!(app.forge_spec(&id).unwrap().unwrap().revision, revision);
    assert!(
        resources::resolve(&app.paths, &dep).is_err(),
        "uncommitted approval published readable bytes"
    );
    confirm().unwrap();
    assert_eq!(
        resources::read_verified(&app.paths, &dep).unwrap(),
        RULE.as_bytes()
    );
}

#[test]
fn approval_is_consumed_on_every_unsuccessful_terminal() {
    for (label, outcome, text) in [
        ("cancel", AcpTurnOutcome::Cancelled, "ignored"),
        ("failure", AcpTurnOutcome::Failed, "ignored"),
        ("plain", AcpTurnOutcome::Completed, "no proposal"),
        ("invalid", AcpTurnOutcome::Completed, "```json\n{bad}\n```"),
        (
            "mismatch",
            AcpTurnOutcome::Completed,
            "```json\n{\"stages\":[]}\n```",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (app, id, uuid, candidate) = document_interview(&temp, RULE);
        assert!(turn(&app, &id, "clarify", clarify()).spec_updated);
        let revision = app.forge_spec(&id).unwrap().unwrap().revision;
        let decision = retain(&candidate, "check");
        let approved = app
            .forge_confirm_generation_with_dependencies(
                &id,
                &uuid,
                revision,
                label,
                vec![decision.clone()],
            )
            .unwrap();
        let dir = app
            .paths
            .attempt_dir(&id, "run-1", "round-1", "node-1", "first");
        std::fs::create_dir_all(&dir).unwrap();
        let user = json!({"item":{"id":"u1","seq":1,"kind":"userTextDelta","timestamp":"1","content":"Generate","raw":{"source":"goldBandPrompt","promptId":label}}});
        let reply =
            json!({"item":{"id":"a2","seq":2,"kind":"textDelta","timestamp":"2","content":text}});
        std::fs::write(dir.join("acp.timeline.jsonl"), format!("{user}\n{reply}\n")).unwrap();
        let terminal = app
            .forge_settle_turn(
                &id,
                "run-1",
                "round-1",
                "node-1",
                "first",
                Some(label),
                outcome,
            )
            .unwrap()
            .unwrap();
        assert!(!terminal.spec_updated);
        let reopened = app_at(&temp.path().join("repo"));
        let stale = turn(&reopened, &id, label, json!({"stages":[stage("check")]}));
        assert!(
            !stale.spec_updated,
            "{label} left a replayable approval: {stale:?}"
        );
        let next = reopened.forge_spec(&id).unwrap().unwrap();
        assert!(next.workflows.is_empty());
        assert!(next.revision > approved.spec.revision);
        assert!(
            reopened
                .forge_confirm_generation_with_dependencies(
                    &id,
                    &uuid,
                    next.revision,
                    label,
                    vec![decision]
                )
                .is_err()
        );
    }
}

#[test]
fn suggestion_is_not_approval_and_the_approved_mapping_survives_reopening() {
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, RULE);
    let suggestion = retain(&candidate, "suggested");
    let mut proposal = clarify();
    proposal["dependencyPlan"] = json!([suggestion]);
    assert!(turn(&app, &id, "propose", proposal).spec_updated);
    let proposed = app.forge_spec(&id).unwrap().unwrap();
    assert!(turn(&app, &id, "clarify", clarify()).spec_updated);
    let plan = app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap();
    assert_eq!(plan.dependency_plan, vec![suggestion.clone()]);
    let dep = suggestion.binding(&candidate).unwrap().unwrap();
    assert!(resources::resolve(&app.paths, &dep).is_err());
    let decision = retain(&candidate, "check");
    let confirm = |revision, decisions| {
        app.forge_confirm_generation_with_dependencies(&id, &uuid, revision, "generate", decisions)
    };
    assert!(confirm(proposed.revision, vec![decision.clone()]).is_err());
    assert!(
        app.forge_confirm_generation(&id, &uuid, plan.spec.revision, "generate")
            .is_err()
    );
    assert!(confirm(plan.spec.revision, vec![decision.clone(), decision.clone()]).is_err());
    assert!(resources::resolve(&app.paths, &dep).is_err());
    let mut second = retain(&candidate, "report");
    second.purpose = "Quote the policy".into();
    second.usage = DependencyUsage::Optional;
    let approved = confirm(plan.spec.revision, vec![decision.clone(), second.clone()]).unwrap();
    assert!(confirm(plan.spec.revision, vec![decision.clone()]).is_err());
    let reopened = app_at(&temp.path().join("repo"));
    assert_eq!(
        resources::read_verified(&reopened.paths, &dep).unwrap(),
        RULE.as_bytes()
    );
    let mut approved_revision = approved.spec.revision;
    for (current, next, stages) in [
        ("generate", "second", json!([stage("suggested")])),
        (
            "second",
            "third",
            json!([stage("check"), stage("report"), stage("check")]),
        ),
    ] {
        let bad = turn(&reopened, &id, current, json!({"stages":stages}));
        assert_eq!(bad.error, Some(ForgeError::DependencyReviewRequired));
        let revoked = reopened.forge_spec(&id).unwrap().unwrap();
        assert_eq!(revoked.revision, approved_revision + 1);
        approved_revision = reopened
            .forge_confirm_generation_with_dependencies(
                &id,
                &uuid,
                revoked.revision,
                next,
                vec![decision.clone(), second.clone()],
            )
            .unwrap()
            .spec
            .revision;
    }
    let stages = json!([stage("report"), stage("other"), stage("check")]);
    assert!(!turn(&reopened, &id, "unrelated", json!({"stages":stages})).spec_updated);
    assert!(!turn(&reopened, &id, "generate", json!({"stages":stages})).spec_updated);
    assert!(turn(&reopened, &id, "third", json!({"stages":stages})).spec_updated);
    assert!(!turn(&reopened, &id, "second", json!({"stages":[stage("late")]})).spec_updated);
    let result = reopened
        .forge_spec_for_instance(&id, &uuid)
        .unwrap()
        .unwrap();
    assert_eq!(result.dependency_plan, vec![decision, second.clone()]);
    let stages = &result.spec.workflows[0].stages;
    assert_eq!(
        stages[0].dependencies,
        vec![second.binding(&candidate).unwrap().unwrap()]
    );
    assert!(stages[1].dependencies.is_empty());
    assert_eq!(stages[2].dependencies, vec![dep]);
}

#[test]
fn oversized_internalization_is_rejected_before_confirmation_and_can_be_revised() {
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, &"X".repeat(96 * 1024));
    assert!(turn(&app, &id, "clarify", clarify()).spec_updated);
    let revision = app.forge_spec(&id).unwrap().unwrap().revision;
    let mut decision = DependencyDecision {
        action: DependencyAction::Internalize,
        stage_id: None,
        usage: DependencyUsage::Optional,
        ..retain(&candidate, "check")
    };
    let confirm = |d| {
        app.forge_confirm_generation_with_dependencies(&id, &uuid, revision, "approved", vec![d])
    };
    let error = confirm(decision.clone()).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<ForgeError>(),
            Some(ForgeError::BaselineTooLarge { .. })
        ),
        "{error:?}"
    );
    assert!(!turn(&app, &id, "approved", json!({"stages":[stage("check")]})).spec_updated);
    decision.action = DependencyAction::Omit;
    confirm(decision).unwrap();
    assert!(turn(&app, &id, "approved", json!({"stages":[stage("check")]})).spec_updated);
    assert!(
        app.forge_spec(&id).unwrap().unwrap().workflows[0].stages[0]
            .dependencies
            .is_empty()
    );
}

#[test]
fn only_explicit_review_can_move_remove_or_change_a_binding() {
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, RULE);
    let original = generated(&app, &id, &uuid, &candidate);
    let initial = &original.workflows[0].stages[0].dependencies;
    let mut edited = stage("check");
    edited["onFailure"] = json!("end");
    assert!(turn(&app, &id, "revise", json!({"stages":[edited]})).spec_updated);
    let revised = app.forge_spec(&id).unwrap().unwrap();
    assert_eq!(&revised.workflows[0].stages[0].dependencies, initial);
    let revised = app
        .save_forge_spec_for_instance(&id, &uuid, &revised)
        .unwrap();
    let workflow_id = &revised.workflows[0].id;
    let forged = |stage_id: &str, deps: Value| {
        let mut worker = stage(stage_id);
        worker["dependencies"] = deps;
        json!({"stages":[worker]})
    };
    for (label, delta) in [
        ("clear", forged("check", json!([]))),
        ("null", forged("check", json!(null))),
        ("replace-inventory", json!({"dependencyCandidates":[]})),
        ("take", forged("report", json!(initial))),
        ("remove", json!({"removedStageIds":["check"]})),
        (
            "new-plan",
            json!({"dependencyPlan":[retain(&candidate,"report")]}),
        ),
    ] {
        let result = turn(&app, &id, label, delta);
        assert_eq!(
            result.error,
            Some(ForgeError::DependencyReviewRequired),
            "{label}"
        );
        assert!(!result.spec_updated);
    }
    for change in ["purpose", "usage", "digest", "clear", "move", "duplicate"] {
        let mut forged = revised.clone();
        let stages = &mut forged.workflows[0].stages;
        match change {
            "purpose" => stages[0].dependencies[0].purpose = "Changed purpose".into(),
            "usage" => stages[0].dependencies[0].usage = DependencyUsage::Optional,
            "digest" => stages[0].dependencies[0].digest = Some("a".repeat(64)),
            "clear" => stages[0].dependencies.clear(),
            "move" => stages[1].dependencies = std::mem::take(&mut stages[0].dependencies),
            _ => stages.push(stages[0].clone()),
        }
        let err = app
            .save_forge_spec_for_instance(&id, &uuid, &forged)
            .unwrap_err();
        assert_eq!(
            err.downcast_ref::<ForgeError>(),
            Some(&ForgeError::DependencyReviewRequired),
            "{change}"
        );
        for copy in [None, Some((workflow_id.as_str(), "Not approved"))] {
            let err = app
                .forge_compile_for_instance(&forged, &id, &uuid, 2, copy)
                .unwrap_err();
            assert_eq!(
                err.downcast_ref::<ForgeError>(),
                Some(&ForgeError::DependencyReviewRequired),
                "{change}"
            );
        }
    }
    assert_eq!(
        app.forge_spec(&id).unwrap().unwrap().revision,
        revised.revision
    );
    assert!(
        turn(
            &app,
            &id,
            "split",
            json!({"workflowName":"Second", "stages":[stage("extra")]})
        )
        .spec_updated
    );
    let split = app.forge_spec(&id).unwrap().unwrap();
    let removal = json!({"removedWorkflowIds":[workflow_id]});
    assert_eq!(
        turn(&app, &id, "withdraw", removal.clone()).error,
        Some(ForgeError::DependencyReviewRequired)
    );
    let review = |revision, stage| {
        app.forge_review_dependencies(&id, &uuid, revision, vec![retain(&candidate, stage)])
    };
    assert!(review(revised.revision, "extra").is_err());
    assert!(review(split.revision, "missing").is_err());
    let updated = review(split.revision, "extra").unwrap();
    assert!(updated.spec.workflows[0].stages[0].dependencies.is_empty());
    assert_eq!(&updated.spec.workflows[1].stages[0].dependencies, initial);
    assert!(turn(&app, &id, "withdraw-approved", removal).spec_updated);
    assert!(turn(&app, &id, "new-stage", json!({"stages":[stage("check")]})).spec_updated);
    let current = app.forge_spec(&id).unwrap().unwrap();
    assert!(
        current.workflows[0].stages[1].dependencies.is_empty(),
        "a reused ID inherited a former mapping"
    );
}

#[test]
fn raw_historical_spec_cannot_supply_dependency_authority_even_with_a_valid_digest() {
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, RULE);
    let spec = generated(&app, &id, &uuid, &candidate);
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&id));
    gold_band::storage::write_json(&path, &spec).unwrap();
    let error = app.forge_spec_for_instance(&id, &uuid).unwrap_err();
    assert_eq!(
        error.downcast_ref::<ForgeError>(),
        Some(&ForgeError::DependencyReviewRequired)
    );
}

#[test]
fn publication_checks_the_exact_retained_version_before_writing_templates() {
    use gold_band::workflow_dependency::DependencyError;
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, RULE);
    let spec = generated(&app, &id, &uuid, &candidate);
    let dependency = &spec.workflows[0].stages[0].dependencies[0];
    let path = resources::resolve(&app.paths, dependency).unwrap();
    let templates = json!(app.workflow_templates().unwrap());
    std::fs::remove_file(&path).unwrap();
    for error in [DependencyError::Unavailable, DependencyError::Changed] {
        let rejected = app
            .forge_compile_for_instance(&spec, &id, &uuid, 1, None)
            .unwrap_err();
        assert_eq!(rejected.downcast_ref::<DependencyError>(), Some(&error));
        assert_eq!(
            app.forge_spec(&id).unwrap().unwrap().revision,
            spec.revision
        );
        assert_eq!(json!(app.workflow_templates().unwrap()), templates);
        std::fs::write(&path, b"changed").unwrap();
    }
}

#[test]
fn published_dependency_survives_copy_and_detached_source_but_revision_checks_reject_edits() {
    let temp = tempfile::tempdir().unwrap();
    let (app, id, uuid, candidate) = document_interview(&temp, RULE);
    let spec = generated(&app, &id, &uuid, &candidate);
    let original = saved(app.forge_compile_for_instance(&spec, &id, &uuid, 1, None));
    let trial = original.trial.unwrap();
    let ready = original.spec.unwrap();
    let dep = ready.workflows[0].stages[0].dependencies[0].clone();
    let mut command = input();
    command.forge_source_template_id = Some(trial.template_id.clone());
    let (other_id, other_uuid, _) = app.prepare_conversation_task(&command).unwrap().accept();
    let other_uuid = other_uuid.unwrap();
    let projection = app.forge_spec(&other_id).unwrap().unwrap();
    assert_eq!(
        projection.workflows[0].stages[0].dependencies,
        vec![dep.clone()]
    );
    assert!(
        app.forge_review_dependencies(&other_id, &other_uuid, projection.revision, vec![])
            .is_err()
    );
    let mut changed = retain(&candidate, "check");
    changed.purpose = "Use the audit form".into();
    let revised = app
        .forge_review_dependencies(&id, &uuid, ready.revision, vec![changed.clone()])
        .unwrap();
    let update = saved(app.forge_compile_for_instance(&revised.spec, &id, &uuid, 1, None));
    assert_eq!(update.updated_count, 1);
    assert_ne!(update.trial.unwrap().revision, trial.revision);
    let stale = app
        .forge_trial(&trial.template_id, &trial.revision, "Test")
        .err()
        .expect("stale trial must fail");
    assert!(stale.is::<StaleForgeTrial>());
    let stale = app
        .forge_compile_for_instance(&projection, &other_id, &other_uuid, 1, None)
        .unwrap_err();
    assert!(matches!(
        stale.downcast_ref::<ForgeError>(),
        Some(ForgeError::TargetUnavailable { .. })
    ));
    let copy = saved(app.forge_compile_for_instance(
        &projection,
        &other_id,
        &other_uuid,
        1,
        Some((&projection.workflows[0].id, "Saved independently")),
    ));
    // turn() supplies a synthetic attempt timeline. Complete that fixture so the real
    // deletion guard can verify its owner and terminal state before deleting it.
    let mut run: gold_band::runtime::RunState = serde_json::from_value(json!({
        "version": gold_band::domain::VERSION, "id":"run-1", "task_id":id, "task_uuid":uuid,
        "status":"completed", "outcome":"success", "workflow_snapshot":"workflow.snapshot.json",
        "started_at":"0Z", "updated_at":"1Z", "current_round":"round-1",
        "current_node":"node-1", "current_attempt":"create"
    }))
    .unwrap();
    run.reconcile_legacy_execution();
    gold_band::runtime::validate_run_state(&run).unwrap();
    gold_band::storage::write_json(&app.paths.run_file(&id, &run.id), &run).unwrap();
    app.with_task_deletion_guard(&id, &uuid, |dir| std::fs::remove_dir_all(dir))
        .unwrap()
        .unwrap();
    app.with_task_deletion_guard(&other_id, &other_uuid, |dir| std::fs::remove_dir_all(dir))
        .unwrap()
        .unwrap();
    let copied = app.forge_from_workflow(&copy.template_ids[0]).unwrap();
    let retained = &copied.workflows[0].stages[0].dependencies[0];
    assert_eq!(retained, &dep);
    assert_eq!(
        resources::read_verified(&app.paths, retained).unwrap(),
        RULE.as_bytes()
    );
    let updated = app.forge_from_workflow(&trial.template_id).unwrap();
    assert_eq!(
        updated.workflows[0].stages[0].dependencies[0].purpose,
        changed.purpose
    );
}
