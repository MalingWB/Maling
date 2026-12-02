use super::{apply_fixture_delta, expect_saved, fixture, spec, task, template_of};
use gold_band::app::App;
use gold_band::dsl::NodeDsl;
use gold_band::forge::{ForgeError, ForgeSpec};
use serde_json::json;

// A published template with a legacy, system-generated ID and a user-selected model.
fn published(app: &App, task: &str) -> (String, ForgeSpec, String) {
    let mut source = spec();
    let mut keep = source.workflows[0].stages[0].clone();
    keep.id = Some("keep".into());
    source.workflows[0].stages[0].id = Some("dev-1".into());
    source.workflows[0].stages.push(keep);
    let saved = expect_saved(app.forge_compile(&source, Some(task), 1));
    let id = saved.template_ids[0].clone();
    let mut template = template_of(app, &id);
    let NodeDsl::Worker(old) = &template.workflow.nodes[0] else {
        panic!("expected worker")
    };
    let slot = old.execution_slot_id.clone().unwrap();
    let binding = template
        .model_bindings
        .bindings
        .iter_mut()
        .find(|b| b.execution_slot_id == slot)
        .unwrap();
    binding.model_id = Some("original-model".into());
    binding.permission_mode_id = Some("original-mode".into());
    binding.auto_accept = true;
    app.update_workflow_template_with_bindings(&id, template.workflow, template.model_bindings)
        .unwrap();
    (id, saved.spec.unwrap(), slot)
}

#[derive(PartialEq, Eq)]
enum Replacement {
    Delta,
    SeparateTurns,
    FullSave,
}

fn check_replacement(mode: Replacement) {
    let (app, _temp) = fixture();
    let task = task(&app);
    let (template_id, mut draft, old_slot) = published(&app, &task);
    let mut fresh = draft.workflows[0].stages[0].clone();
    fresh.id = None;
    fresh.goal = serde_json::from_value(json!({"input":"New", "output":"Fresh worker", "boundary":"Read only", "acceptance":"Checked"})).unwrap();
    match mode {
        Replacement::FullSave => {
            draft.workflows[0].stages.remove(0);
            draft.workflows[0].stages.push(fresh);
            app.save_forge_spec(&task, &draft).unwrap();
        }
        Replacement::Delta | Replacement::SeparateTurns => {
            let mut change = json!({"stages":[fresh]});
            let removed = json!(["dev-1"]);
            if mode == Replacement::SeparateTurns {
                assert!(apply_fixture_delta(
                    &app,
                    &task,
                    "delete",
                    json!({"removedStageIds":removed})
                ));
            } else {
                change["removedStageIds"] = removed;
            }
            assert!(apply_fixture_delta(&app, &task, "replace", change.clone()));
            let once = app.forge_spec(&task).unwrap().unwrap();
            assert!(apply_fixture_delta(&app, &task, "replace", change));
            assert_eq!(json!(app.forge_spec(&task).unwrap().unwrap()), json!(once));
        }
    }
    let now = app.forge_spec(&task).unwrap().unwrap();
    let workers = &now.workflows[0].stages;
    assert_eq!(workers[0].id.as_deref(), Some("keep"));
    let new_id = workers[1].id.as_deref().unwrap();
    assert_ne!(
        new_id, "dev-1",
        "a new anonymous worker cannot take the deleted worker's ID"
    );
    let saved = expect_saved(app.forge_compile(&now, Some(&task), 1));
    assert_eq!(saved.template_ids, [template_id.clone()]);
    let template = template_of(&app, &template_id);
    let new = template
        .workflow
        .nodes
        .iter()
        .find_map(|n| match n {
            NodeDsl::Worker(w) if w.id == new_id => Some(w),
            _ => None,
        })
        .unwrap();
    let new_slot = new.execution_slot_id.as_deref().unwrap();
    assert_ne!(new_slot, old_slot);
    let binding = template
        .model_bindings
        .bindings
        .iter()
        .find(|b| b.execution_slot_id == new_slot)
        .unwrap();
    assert_ne!(binding.permission_mode_id.as_deref(), Some("original-mode"));
    assert!(!binding.auto_accept);
    assert!(!template.model_bindings.bindings.iter().any(
        |b| b.execution_slot_id == old_slot || b.model_id.as_deref() == Some("original-model")
    ));
}

#[test]
fn anonymous_replacement_in_one_turn_gets_its_own_execution_binding() {
    check_replacement(Replacement::Delta);
}
#[test]
fn anonymous_replacement_in_a_later_turn_gets_its_own_execution_binding() {
    check_replacement(Replacement::SeparateTurns);
}
#[test]
fn anonymous_full_save_replacement_gets_its_own_execution_binding() {
    check_replacement(Replacement::FullSave);
}

#[test]
fn unbound_draft_does_not_reissue_an_id_after_an_intervening_delete() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let mut initial = spec();
    initial.workflows[0].stages[0].id = None;
    app.save_forge_spec(&task, &initial).unwrap();
    let old = app.forge_spec(&task).unwrap().unwrap().workflows[0].stages[0]
        .id
        .clone()
        .unwrap();
    assert!(apply_fixture_delta(
        &app,
        &task,
        "delete",
        json!({"removedStageIds":[old]})
    ));
    assert!(apply_fixture_delta(
        &app,
        &task,
        "new",
        json!({"stages":initial.workflows[0].stages})
    ));
    let next = app.forge_spec(&task).unwrap().unwrap();
    assert_ne!(
        next.workflows[0].stages[0].id.as_deref(),
        Some(old.as_str())
    );
}

#[test]
fn keeping_id_changes_goal_but_removing_and_upserting_it_is_ambiguous() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let (template_id, draft, old_slot) = published(&app, &task);
    let mut edit = draft.workflows[0].stages[0].clone();
    edit.goal = serde_json::from_value(json!({"input":"Edited", "output":"Updated report", "boundary":"Local", "acceptance":"Done"})).unwrap();
    assert!(apply_fixture_delta(
        &app,
        &task,
        "edit",
        json!({"stages":[edit]})
    ));
    let saved = app.forge_spec(&task).unwrap().unwrap();
    assert_eq!(saved.workflows[0].stages[0].goal, edit.goal);
    expect_saved(app.forge_compile(&saved, Some(&task), 1));
    let template = template_of(&app, &template_id);
    let NodeDsl::Worker(kept) = &template.workflow.nodes[0] else {
        panic!("expected worker")
    };
    assert_eq!(kept.goal, edit.goal.worker_text());
    assert_eq!(kept.execution_slot_id.as_deref(), Some(old_slot.as_str()));
    let binding = template
        .model_bindings
        .bindings
        .iter()
        .find(|b| b.execution_slot_id == old_slot)
        .unwrap();
    assert_eq!(binding.model_id.as_deref(), Some("original-model"));
    assert_eq!(binding.permission_mode_id.as_deref(), Some("original-mode"));
    assert!(binding.auto_accept);
    let before = app.forge_spec(&task).unwrap().unwrap();
    assert!(
        !apply_fixture_delta(
            &app,
            &task,
            "ambiguous",
            json!({"removedStageIds":["dev-1"],"stages":[edit]})
        ),
        "a single delta cannot delete and edit the same ID"
    );
    assert_eq!(
        json!(app.forge_spec(&task).unwrap().unwrap()),
        json!(before)
    );
}

#[test]
fn stage_id_owned_by_another_workflow_cannot_be_claimed_by_an_earlier_member() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let mut source = spec();
    let mut second = source.workflows[0].clone();
    second.name = "Second".into();
    second.stages[0].id = Some("only-in-second".into());
    source.workflows.push(second);
    let saved = expect_saved(app.forge_compile(&source, Some(&task), 1));
    let before = saved.spec.unwrap();
    let second_template = &saved.template_ids[1];
    let untouched = json!(template_of(&app, second_template));
    let first = &before.workflows[0];
    let mut collision = first.stages[0].clone();
    collision.id.clone_from(&before.workflows[1].stages[0].id);

    let accepted = apply_fixture_delta(
        &app,
        &task,
        "claim",
        json!({"workflowId":first.id,"stages":[collision]}),
    );
    let current = app.forge_spec(&task).unwrap().unwrap();
    assert_eq!(
        current.workflows[1].stages[0].id, collision.id,
        "an edit to the first workflow renumbered the untouched second workflow"
    );
    assert!(!accepted);
    let mut submitted = before.clone();
    submitted.workflows[0].stages.push(collision);
    for err in [
        app.save_forge_spec(&task, &submitted).unwrap_err(),
        app.forge_compile(&submitted, Some(&task), 1).unwrap_err(),
    ] {
        assert_eq!(
            err.downcast_ref::<ForgeError>().unwrap().code(),
            "forge/invalid-spec"
        );
    }
    assert_eq!(
        json!(app.forge_spec(&task).unwrap().unwrap()),
        json!(before)
    );
    assert_eq!(json!(template_of(&app, second_template)), untouched);
}

#[test]
fn legacy_binding_reserves_removed_ids_from_the_exact_published_definition() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let (_, draft, _) = published(&app, &task);
    let old = &draft.workflows[0].stages[0];
    assert!(apply_fixture_delta(
        &app,
        &task,
        "delete",
        json!({"removedStageIds":["dev-1"]})
    ));
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task));
    let mut archive: serde_json::Value = gold_band::storage::read_json(&path).unwrap();
    let binding = &mut archive["targets"][&draft.workflows[0].id];
    assert!(
        binding
            .as_object_mut()
            .unwrap()
            .remove("boundStageIds")
            .is_some()
    );
    gold_band::storage::write_json(&path, &archive).unwrap();
    assert!(!apply_fixture_delta(
        &app,
        &task,
        "reclaim",
        json!({"stages":[old]})
    ));
    let current = app.forge_spec(&task).unwrap().unwrap();
    assert_eq!(current.workflows[0].stages.len(), 1);
    expect_saved(app.forge_compile(&current, Some(&task), 1));
}

#[test]
fn deleted_published_worker_cannot_be_reclaimed_by_a_later_explicit_id() {
    let (app, _temp) = fixture();
    let task = task(&app);
    let (_template_id, draft, _old_slot) = published(&app, &task);
    let old = &draft.workflows[0].stages[0];
    assert!(apply_fixture_delta(
        &app,
        &task,
        "delete",
        json!({"removedStageIds":["dev-1"]})
    ));
    let before = app.forge_spec(&task).unwrap().unwrap();
    let mut full = before.clone();
    full.workflows[0].stages.push(old.clone());
    for result in [
        app.save_forge_spec(&task, &full).map(|_| ()),
        app.forge_compile(&full, Some(&task), 1).map(|_| ()),
    ] {
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<ForgeError>()
                .unwrap()
                .code(),
            "forge/invalid-spec"
        );
    }
    assert!(!apply_fixture_delta(
        &app,
        &task,
        "reclaim",
        json!({"stages":[old]})
    ));
    assert_eq!(
        json!(app.forge_spec(&task).unwrap().unwrap()),
        json!(before)
    );
}
