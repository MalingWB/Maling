use super::{fixture, paired_roles, saved, source_task, task, template};
use gold_band::app::{App, ProfileInput};
use gold_band::forge::{ForgeError, StageRole};
use serde_json::json;

#[test]
fn invalid_multi_stage_charters_return_the_complete_repairable_error_set() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let mut shared = paired_roles();
    shared.workflows[0].stages[1].role = shared.workflows[0].stages[0].role.clone();
    shared.workflows[0].stages[1].role_definition =
        shared.workflows[0].stages[0].role_definition.clone();
    saved(app.forge_compile(&shared, Some(&task), 1));
    let mut taken = super::spec();
    taken.name = Some("Taken".into());
    saved(app.forge_compile(&taken, None, 1));
    let mut draft = app.forge_spec(&task).unwrap().unwrap();
    let before = json!(draft);
    draft.name = Some("Taken".into());
    draft.workflows[0].stages[0].role_definition = Some("First proposal".into());
    draft.workflows[0].stages[1].role_definition = Some("Different proposal".into());
    let outcome = app
        .forge_compile(&draft, Some(&task), 1)
        .expect("invalid charters must be repairable, not a library revision conflict");
    let gold_band::app::forge_service::ForgeCompileOutcome::Repairable { errors, .. } = outcome
    else {
        panic!("invalid proposals must not save")
    };
    let codes: std::collections::BTreeSet<_> = errors.iter().map(|e| e.code.as_str()).collect();
    assert_eq!(
        codes,
        [
            "forge/role-definition-conflict",
            "forge/duplicate-workflow-name"
        ]
        .into()
    );
    assert_eq!(json!(app.forge_spec(&task).unwrap().unwrap()), before);
}

#[test]
fn live_rename_cannot_checkpoint_two_role_ids_under_one_persona() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let id = saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let draft = app.forge_spec(&task).unwrap().unwrap();
    let alpha = draft.workflows[0].stages[0].profile_id.as_ref().unwrap();
    edit_live(&app, alpha, "First · Beta", "Alpha charter");
    let before = json!(template(&app, &id));
    let outcome = app.forge_compile(&draft, Some(&task), 1);
    assert_eq!(
        json!(app.forge_spec(&task).unwrap().unwrap()),
        json!(draft),
        "must not archive ambiguous role identities"
    );
    assert_eq!(json!(template(&app, &id)), before);
    assert!(matches!(
        outcome.unwrap_err().downcast_ref::<ForgeError>(),
        Some(ForgeError::RoleRevisionConflict { .. })
    ));
}

#[test]
fn copying_does_not_coalesce_distinct_generated_roles_that_would_lose_their_ids() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let id = saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let before = app.forge_spec(&task).unwrap().unwrap();
    let alpha = before.workflows[0].stages[0].profile_id.as_ref().unwrap();
    edit_live(&app, alpha, "First · Beta", "Alpha charter");
    let (source, projected) = source_task(&app, &id);
    assert_eq!(
        projected.workflows[0].stages[0].custom_role_name(),
        projected.workflows[0].stages[1].custom_role_name()
    );
    let templates = json!(app.workflow_templates().unwrap());
    let roles = json!(app.profiles().unwrap().profiles);
    let outcome = app
        .forge_compile_as_copy(
            &projected,
            &source,
            &projected.workflows[0].id,
            "Independent",
            1,
        )
        .unwrap();
    assert!(
        matches!(outcome, gold_band::app::forge_service::ForgeCompileOutcome::Repairable { errors, .. } if errors.iter().any(|e| e.code == "forge/role-id-conflict"))
    );
    assert_eq!(
        json!(app.forge_spec(&source).unwrap().unwrap()),
        json!(projected)
    );
    assert_eq!(json!(app.workflow_templates().unwrap()), templates);
    assert_eq!(json!(app.profiles().unwrap().profiles), roles);
}

#[test]
fn oversized_live_charter_is_rejected_before_any_role_template_or_draft_write() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let id = saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let mut edit = app.forge_spec(&task).unwrap().unwrap();
    let baseline = json!(edit);
    let a = edit.workflows[0].stages[0].profile_id.clone().unwrap();
    let b = edit.workflows[0].stages[1].profile_id.clone().unwrap();
    let before = json!(template(&app, &id));
    let role_before = json!(app.profile_show(&a).unwrap());
    edit.workflows[0].stages[0].role_definition = Some("Must not publish".into());
    edit_live(&app, &b, "First · Beta", &"X".repeat(100 * 1024));
    let outcome = app.forge_compile(&edit, Some(&task), 1);
    assert_eq!(json!(app.profile_show(&a).unwrap()), role_before);
    assert_eq!(json!(template(&app, &id)), before);
    assert_eq!(json!(app.forge_spec(&task).unwrap().unwrap()), baseline);
    assert!(matches!(
        outcome.unwrap_err().downcast_ref::<ForgeError>(),
        Some(ForgeError::BaselineTooLarge { .. })
    ));
}

fn edit_live(app: &App, id: &str, name: &str, content: &str) {
    app.update_profile(
        id,
        ProfileInput {
            name: name.into(),
            content: content.into(),
            summary: "Editor-owned summary".into(),
            dynamic_template: true,
        },
    )
    .unwrap();
}

#[test]
fn node_only_save_adopts_live_role_without_rewriting_it() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let template_id = saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let (source_task, mut draft) = source_task(&app, &template_id);
    let id = draft.workflows[0].stages[0].profile_id.clone().unwrap();
    edit_live(&app, &id, "Editor persona", "Editor charter");
    let live = app.profile_show(&id).unwrap();
    let before = std::fs::read(&live.path).unwrap();
    draft.workflows[0].stages[0].manual_check = true;
    saved(app.forge_compile(&draft, Some(&source_task), 1));
    assert_eq!(json!(app.profile_show(&id).unwrap()), json!(live));
    assert_eq!(std::fs::read(&live.path).unwrap(), before);
    let latest = app.forge_spec(&source_task).unwrap().unwrap();
    let stage = &latest.workflows[0].stages[0];
    assert_eq!(stage.custom_role_name(), Some("Editor persona"));
    assert_eq!(stage.role_definition.as_deref(), Some("Editor charter"));
    assert!(stage.manual_check);
}

#[test]
fn divergent_role_in_last_workflow_blocks_all_writes_and_allows_independent_copy() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let mut multi = paired_roles();
    let mut second = multi.workflows[0].clone();
    second.name = "Second".into();
    multi.workflows.push(second);
    let initial = super::expect_saved(app.forge_compile(&multi, Some(&task), 1));
    let mut draft = initial.spec.unwrap();
    let a = draft.workflows[0].stages[0].profile_id.clone().unwrap();
    let b = draft.workflows[1].stages[1].profile_id.clone().unwrap();
    let before_a = json!(app.profile_show(&a).unwrap());
    draft.workflows[0].stages[0].role_definition = Some("First pending change".into());
    draft.workflows[1].stages[1].role_definition = Some("Second pending change".into());
    let draft = app.save_forge_spec(&task, &draft).unwrap();
    let before_templates = json!(app.workflow_templates().unwrap().templates);
    edit_live(&app, &b, "Second · Beta", "Different live charter");
    let before_b = json!(app.profile_show(&b).unwrap());
    let outcome = app.forge_compile(&draft, Some(&task), 1);
    assert_eq!(
        json!(app.profile_show(&a).unwrap()),
        before_a,
        "first member was partially written"
    );
    assert_eq!(json!(app.profile_show(&b).unwrap()), before_b);
    assert_eq!(
        json!(app.workflow_templates().unwrap().templates),
        before_templates
    );
    assert_eq!(json!(app.forge_spec(&task).unwrap().unwrap()), json!(draft));
    assert!(
        matches!(outcome.unwrap_err().downcast_ref::<ForgeError>(), Some(ForgeError::RoleRevisionConflict { workflow, role }) if workflow == &draft.workflows[1].id && role == "Beta")
    );
    let copy =
        saved(app.forge_compile_as_copy(&draft, &task, &draft.workflows[1].id, "Independent", 1));
    let copy_template = template(&app, &copy);
    let copy_role = copy_template.workflow.nodes[1].profile().unwrap();
    assert_ne!(copy_role, b);
    assert_eq!(
        app.profile_show(copy_role).unwrap().content,
        "Second pending change"
    );
    assert_eq!(json!(app.profile_show(&b).unwrap()), before_b);
}

#[test]
fn convergent_role_edits_preserve_editor_fields_then_allow_the_next_edit() {
    let (app, _temp) = fixture();
    let task = task(&app);
    saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let mut draft = app.forge_spec(&task).unwrap().unwrap();
    let id = draft.workflows[0].stages[0].profile_id.clone().unwrap();
    edit_live(&app, &id, "First · Alpha", "Convergent charter");
    let before = json!(app.profile_show(&id).unwrap());
    draft.workflows[0].stages[0].role_definition = Some("Convergent charter".into());
    saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(json!(app.profile_show(&id).unwrap()), before);
    let mut next = app.forge_spec(&task).unwrap().unwrap();
    next.workflows[0].stages[0].role_definition = Some("Next charter".into());
    saved(app.forge_compile(&next, Some(&task), 1));
    let actual = app.profile_show(&id).unwrap();
    assert_eq!(actual.content, "Next charter");
    assert_eq!(actual.summary, "Editor-owned summary");
    assert!(actual.dynamic_template);
}

#[test]
fn two_conversations_cannot_both_replace_the_same_role_version() {
    let (app, _temp) = fixture();
    let id = saved(app.forge_compile(&paired_roles(), None, 1));
    let (first, mut left) = source_task(&app, &id);
    let (second, mut right) = source_task(&app, &id);
    let role_id = left.workflows[0].stages[0].profile_id.clone().unwrap();
    left.workflows[0].stages[0].role_definition = Some("Left".into());
    right.workflows[0].stages[0].role_definition = Some("Right".into());
    let gate = std::sync::Barrier::new(2);
    let (l, r) = std::thread::scope(|scope| {
        let left_write = scope.spawn(|| {
            gate.wait();
            app.forge_compile(&left, Some(&first), 1)
        });
        gate.wait();
        let right_write = app.forge_compile(&right, Some(&second), 1);
        (left_write.join().unwrap(), right_write)
    });
    let (winner, rejected) = match (l, r) {
        (Ok(gold_band::app::forge_service::ForgeCompileOutcome::Saved(_)), Err(error)) => {
            ("Left", error)
        }
        (Err(error), Ok(gold_band::app::forge_service::ForgeCompileOutcome::Saved(_))) => {
            ("Right", error)
        }
        other => panic!("expected exactly one committed role version: {other:?}"),
    };
    assert!(
        matches!(
            rejected.downcast_ref::<ForgeError>(),
            Some(ForgeError::RoleRevisionConflict { .. })
        ),
        "{rejected:#}"
    );
    assert_eq!(app.profile_show(&role_id).unwrap().content, winner);
}

#[test]
fn save_as_keeps_manual_role_a_readonly_reference() {
    let (app, _temp) = fixture();
    let manual = app
        .create_profile(ProfileInput {
            name: "Library role".into(),
            summary: "Library summary".into(),
            content: "Library charter".into(),
            dynamic_template: false,
        })
        .unwrap();
    let mut workflow = gold_band::forge::compiler::compile(&super::spec())
        .unwrap()
        .remove(0)
        .workflow;
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
        panic!("expected worker")
    };
    worker.profile = Some(manual.id.clone());
    let initial = app
        .save_workflow_template("Manual role source".into(), workflow)
        .unwrap();
    let id = &initial
        .templates
        .iter()
        .find(|t| t.name == "Manual role source")
        .unwrap()
        .id;
    let (task, draft) = source_task(&app, id);
    assert!(draft.workflows[0].stages[0].role_definition.is_none());
    let before = json!(app.profile_show(&manual.id).unwrap());
    let mut renamed = draft.clone();
    renamed.workflows[0].stages[0].role = StageRole::Custom {
        profile_name: "Untrusted rename".into(),
    };
    assert!(
        matches!(app.forge_compile(&renamed, Some(&task), 1).unwrap(), gold_band::app::forge_service::ForgeCompileOutcome::Repairable {errors, ..} if errors.iter().any(|e| e.code == "forge/readonly-role"))
    );
    let mut tampered = draft.clone();
    tampered.workflows[0].stages[0].role_definition = Some("Untrusted edit".into());
    assert!(
        matches!(app.forge_compile(&tampered, Some(&task), 1).unwrap(), gold_band::app::forge_service::ForgeCompileOutcome::Repairable {errors, ..} if errors.iter().any(|e| e.code == "forge/readonly-role"))
    );
    let copy = saved(app.forge_compile_as_copy(
        &tampered,
        &task,
        &draft.workflows[0].id,
        "Reference copy",
        1,
    ));
    assert_eq!(
        template(&app, &copy).workflow.nodes[0].profile(),
        Some(manual.id.as_str())
    );
    assert_eq!(json!(app.profile_show(&manual.id).unwrap()), before);
}

#[test]
fn legacy_matching_roles_may_be_referenced_but_do_not_acquire_write_authority() {
    let (app, _temp) = fixture();
    let task = task(&app);
    saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task));
    let mut old: serde_json::Value = gold_band::storage::read_json(&path).unwrap();
    for target in old["targets"].as_object_mut().unwrap().values_mut() {
        target.as_object_mut().unwrap().remove("editableRoles");
    }
    gold_band::storage::write_json(&path, &old).unwrap();
    let mut draft = app.forge_spec(&task).unwrap().unwrap();
    let id = draft.workflows[0].stages[0].profile_id.clone().unwrap();
    let live = json!(app.profile_show(&id).unwrap());
    draft.workflows[0].stages[0].manual_check = true;
    saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(json!(app.profile_show(&id).unwrap()), live);
    let mut next = app.forge_spec(&task).unwrap().unwrap();
    next.workflows[0].stages[0].role_definition = Some("No new authority".into());
    let err = app.forge_compile(&next, Some(&task), 1).unwrap_err();
    assert!(matches!(
        err.downcast_ref::<ForgeError>(),
        Some(ForgeError::RoleRevisionConflict { .. })
    ));
    assert_eq!(json!(app.profile_show(&id).unwrap()), live);
}

#[test]
fn missing_server_role_baseline_cannot_authorize_in_place_role_edit() {
    let (app, _temp) = fixture();
    let task = task(&app);
    saved(app.forge_compile(&paired_roles(), Some(&task), 1));
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task));
    let mut old: serde_json::Value = gold_band::storage::read_json(&path).unwrap();
    for (_, target) in old["targets"].as_object_mut().unwrap() {
        target.as_object_mut().unwrap().remove("editableRoles");
    }
    gold_band::storage::write_json(&path, &old).unwrap();
    let mut draft = app.forge_spec(&task).unwrap().unwrap();
    let stage = &mut draft.workflows[0].stages[0];
    let id = stage.profile_id.clone().unwrap();
    let before = json!(app.profile_show(&id).unwrap());
    stage.role = StageRole::Custom {
        profile_name: "Legacy overwrite".into(),
    };
    stage.role_definition = Some("No permission".into());
    let outcome = app.forge_compile(&draft, Some(&task), 1);
    assert_eq!(json!(app.profile_show(&id).unwrap()), before);
    assert!(outcome.is_err());
    assert_eq!(
        gold_band::storage::read_json::<serde_json::Value>(&path).unwrap(),
        old
    );
}
