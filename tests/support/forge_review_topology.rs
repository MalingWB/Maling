use super::{expect_saved, fixture, source_task, template_of};
use gold_band::dsl::{END_NODE, EdgeOutcome, NodeDsl, WorkflowDsl};
use gold_band::workflow_model_binding::TaskAuthoringWorkflow;
use serde_json::{json, to_value};

fn json_source(app: &gold_band::app::App, condition: serde_json::Value) -> String {
    let graph = serde_json::from_value(json!({"version":"0.1","id":"editor","entry":"check",
        "control":{},"nodes":[{"id":"check","type":"worker","profile":"pf-builtin-dev",
        "output":{"kind":"json","artifact":"report","schema":{"items":[{"status":"string"}]}},
        "success_condition":condition}],"edges":[{"from":"check","on":"success","to":"$end"}]}))
    .unwrap();
    app.save_workflow_template("Editor JSON".into(), graph)
        .unwrap()
        .templates
        .into_iter()
        .find(|t| t.name == "Editor JSON")
        .unwrap()
        .id
}

fn rename_json_source(condition: serde_json::Value) {
    let (app, _temp) = fixture();
    let id = json_source(&app, condition);
    let before = template_of(&app, &id);
    let (task, mut draft) = source_task(&app, &id);
    draft.name = Some("Renamed JSON".into());
    let saved = expect_saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(saved.template_ids, [id.clone()]);
    let after = template_of(&app, &id);
    assert_eq!(after.name, "Renamed JSON");
    assert_eq!(
        to_value(&after.workflow).unwrap(),
        to_value(&before.workflow).unwrap()
    );
    let draft = saved.spec.unwrap();
    let copy = expect_saved(app.forge_compile_as_copy(
        &draft,
        &task,
        &draft.workflows[0].id,
        "JSON copy",
        1,
    ));
    assert_eq!(
        to_value(template_of(&app, &copy.template_ids[0]).workflow.nodes).unwrap(),
        to_value(before.workflow.nodes).unwrap()
    );
}

#[test]
fn trusted_json_path_comparison_survives_rename() {
    // Both the unrooted path and the operator in the string are legal for typed comparison;
    // parsing the rendered display text as an expression does not preserve its semantics.
    rename_json_source(json!({"path":"items[0].status","equals":"a >= b"}));
}

#[test]
fn trusted_json_typed_comparator_is_checked_against_the_revised_schema() {
    let (app, _temp) = fixture();
    let predicate = json!({"path":"items[0].status","equals":"a >= b"});
    let id = json_source(&app, predicate.clone());
    let (task, mut draft) = source_task(&app, &id);
    let uuid = app.task_show(&task).unwrap().uuid.unwrap();
    let preview = || json!(app.forge_spec_for_instance(&task, &uuid).unwrap().unwrap());
    assert_eq!(
        preview()["diagnostics"],
        json!([]),
        "typed comparisons are not display expressions"
    );
    draft.workflows[0].stages[0].schema_hint = Some(json!({"other":"string"}));
    assert!(super::apply_fixture_delta(
        &app,
        &task,
        "revise-schema",
        json!({"stages":[draft.workflows[0].stages[0]]})
    ));
    draft = app.forge_spec(&task).unwrap().unwrap();
    assert_eq!(
        preview()["diagnostics"],
        json!([{"code":"forge/unknown-success-path","context":{"stage":"check"}}])
    );
    let gold_band::app::forge_service::ForgeCompileOutcome::Repairable { errors, .. } =
        app.forge_compile(&draft, Some(&task), 1).unwrap()
    else {
        panic!("old path cannot resolve in new schema")
    };
    assert!(errors.iter().any(|e| {
        e.code == "forge/compile-failed"
            && e.context["detail"]
                .as_str()
                .unwrap()
                .contains("not declared in output schema")
    }));
    let revised = json!({"items":[{"status":"string"}],"version":"number"});
    draft.workflows[0].stages[0].schema_hint = Some(revised.clone());
    let saved = expect_saved(app.forge_compile(&draft, Some(&task), 1));
    let worker = to_value(&template_of(&app, &id).workflow.nodes[0]).unwrap();
    assert_eq!(worker["success_condition"], predicate);
    assert_eq!(worker["output"]["schema"], revised);
    let mut draft = saved.spec.unwrap();
    draft.workflows[0].stages[0].success_condition = Some("$.version >= 2".into());
    expect_saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(
        to_value(&template_of(&app, &id).workflow.nodes[0]).unwrap()["success_condition"],
        json!({"expression":"$.version >= 2"})
    );
}

#[test]
fn trusted_json_object_comparison_follows_the_same_equality_as_its_receipt() {
    let (app, _temp) = fixture();
    let id = json_source(
        &app,
        json!({"path":"items[0]","equals":{"status":"ok","reason":"a >= b"}}),
    );
    let (task, draft) = source_task(&app, &id);
    let mut graph = template_of(&app, &id).workflow;
    let NodeDsl::Worker(w) = &mut graph.nodes[0] else {
        panic!()
    };
    let reordered = json!({"path":"items[0]","equals":{"reason":"a >= b","status":"ok"}});
    w.success_condition = Some(serde_json::from_value(reordered.clone()).unwrap());
    app.update_workflow_template(&id, graph).unwrap();
    expect_saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(
        to_value(&template_of(&app, &id).workflow.nodes[0]).unwrap()["success_condition"],
        reordered
    );
}

#[test]
fn trusted_json_schema_only_survives_rename() {
    rename_json_source(serde_json::Value::Null);
}

fn assert_missing_condition(
    outcome: anyhow::Result<gold_band::app::forge_service::ForgeCompileOutcome>,
    stage_id: &str,
) {
    let gold_band::app::forge_service::ForgeCompileOutcome::Repairable { errors, .. } =
        outcome.unwrap()
    else {
        panic!("JSON authoring requires a condition")
    };
    assert!(
        errors
            .iter()
            .any(|e| e.code == "forge/missing-success-condition" && e.context["stage"] == stage_id),
        "{errors:?}"
    );
}

#[test]
fn trusted_json_worker_without_effective_schema_still_requires_a_predicate() {
    let (app, _temp) = fixture();
    let id = json_source(&app, serde_json::Value::Null);
    for (schema, constrains_output) in [
        (None, false),
        (Some(json!(true)), false),
        (Some(json!(42)), false),
        (Some(json!("unknown type")), false),
        (Some(json!(" BoOl ")), true),
        (Some(json!("null")), true),
        (Some(json!({})), true),
        (Some(json!([])), true),
    ] {
        let mut graph = template_of(&app, &id).workflow;
        let NodeDsl::Worker(worker) = &mut graph.nodes[0] else {
            panic!()
        };
        worker.output.as_mut().unwrap().schema = schema;
        app.update_workflow_template(&id, graph).unwrap();
        let (task, mut draft) = source_task(&app, &id);
        draft.name = Some("No implicit acceptance".into());
        let result = app.forge_compile(&draft, Some(&task), 1);
        if constrains_output {
            expect_saved(result);
        } else {
            assert_missing_condition(result, "check");
        }
    }
}

#[test]
fn trusted_json_exception_requires_the_same_worker_and_unchanged_contract() {
    let (app, _temp) = fixture();
    let id = json_source(&app, serde_json::Value::Null);
    let (task, draft) = source_task(&app, &id);
    let mut edit = draft.clone();
    edit.workflows[0].stages[0].schema_hint = Some(json!({"changed":"boolean"}));
    assert_missing_condition(app.forge_compile(&edit, Some(&task), 1), "check");
    let mut wire = to_value(&draft).unwrap();
    wire["name"] = json!("Detached JSON");
    wire["targets"] = json!({draft.workflows[0].id.clone():{"templateId":id}});
    wire["workflows"][0]["stages"][0]["goal"] = json!(super::spec().workflows[0].stages[0].goal);
    wire["workflows"][0]["stages"][0]["source"] = json!({"templateId":id,"stageId":"check"});
    let detached = serde_json::from_value(wire.clone()).unwrap();
    assert_missing_condition(app.forge_compile(&detached, None, 1), "check");
    let mut fresh = wire["workflows"][0]["stages"][0].clone();
    fresh["id"] = json!("new-check");
    fresh.as_object_mut().unwrap().remove("source");
    assert!(super::apply_fixture_delta(
        &app,
        &task,
        "add",
        json!({"stages":[fresh]})
    ));
    let now = app.forge_spec(&task).unwrap().unwrap();
    let uuid = app.task_show(&task).unwrap().uuid.unwrap();
    let preview = json!(app.forge_spec_for_instance(&task, &uuid).unwrap().unwrap());
    assert_eq!(
        preview["diagnostics"],
        json!([{"code":"forge/missing-success-condition", "context":{"stage":"new-check"}}])
    );
    assert_missing_condition(app.forge_compile(&now, Some(&task), 1), "new-check");
    assert_eq!(template_of(&app, &id).workflow.nodes.len(), 1);
}

#[test]
fn trusted_json_save_as_does_not_borrow_from_a_changed_or_unverified_source() {
    for legacy in [false, true] {
        let (app, _temp) = fixture();
        let id = json_source(&app, serde_json::Value::Null);
        let (task, draft) = source_task(&app, &id);
        if legacy {
            let file = app.paths.task_dir(&task).join("forge/spec.json");
            let mut archive: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            archive["targets"][&draft.workflows[0].id]
                .as_object_mut()
                .unwrap()
                .remove("authoringEtag");
            std::fs::write(file, serde_json::to_vec(&archive).unwrap()).unwrap();
        } else {
            let mut changed = template_of(&app, &id).workflow;
            let NodeDsl::Worker(w) = &mut changed.nodes[0] else {
                panic!()
            };
            w.goal = Some("Editor advanced".into());
            app.update_workflow_template(&id, changed).unwrap();
        }
        let before = app.workflow_templates().unwrap().templates.len();
        let error = app.forge_compile(&draft, Some(&task), 1).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<gold_band::forge::ForgeError>(),
            Some(gold_band::forge::ForgeError::TargetUnavailable { .. })
        ));
        assert_missing_condition(
            app.forge_compile_as_copy(&draft, &task, &draft.workflows[0].id, "Recovery", 1),
            "check",
        );
        assert_eq!(app.workflow_templates().unwrap().templates.len(), before);
    }
}

fn group_definition() -> WorkflowDsl {
    let mut nodes = vec![json!({"type":"parallel-group","id":"fork","maxParallel":1,
        "branches":[{"id":"backend","stages":["api","test"]},{"id":"front","stages":["ui"]}]})];
    // Deliberately not branch order: only the structural references determine execution.
    nodes.extend(["report", "ui", "test", "api"].map(|id| {
        json!({"type":"worker","id":id,
        "executionSlotId":format!("slot-{id}"),"profile":"pf-builtin-dev"})
    }));
    serde_json::from_value(json!({"id":"fixture","version":"0.1","entry":"fork",
        "control":{"max_rounds":4,"max_attempts":7},"nodes":nodes,"edges":[
            {"from":"fork","on":"success","to":"report"}, {"from":"fork","on":"failure","to":"$end"},
            {"from":"test","on":"failure","to":"api"}, {"from":"report","on":"success","to":"$end"}]})).unwrap()
}

#[test]
fn unrelated_edit_keeps_the_original_implicit_terminal_success() {
    let (app, _temp) = fixture();
    let mut graph = group_definition();
    graph
        .edges
        .retain(|e| !(e.from == "report" && e.on == EdgeOutcome::Success));
    let store = app
        .save_workflow_template("Implicit success".into(), graph)
        .unwrap();
    let base = store
        .templates
        .iter()
        .find(|t| t.name == "Implicit success")
        .unwrap();
    let (task_id, draft) = source_task(&app, &base.id);
    expect_saved(app.forge_compile(&draft, Some(&task_id), 1));
    assert!(
        !template_of(&app, &base.id)
            .workflow
            .edges
            .iter()
            .any(|e| e.from == "report" && e.on == EdgeOutcome::Success)
    );
}

#[test]
fn trial_rejects_changed_definition_and_binding_before_creating_any_task() {
    use gold_band::app::forge_service::StaleForgeTrial;
    let (app, _temp) = fixture();
    let saved = expect_saved(app.forge_compile(&super::spec(), None, 1));
    let first = saved.trial.unwrap();
    assert!(first.group.is_none());
    let id = first.template_id;
    let count = app.task_list().unwrap().len();
    let mut group = group_definition();
    group.id = template_of(&app, &id).workflow.id;
    app.update_workflow_template(&id, group).unwrap();
    let retry = |revision: &str| {
        let error = app.forge_trial(&id, revision, "local sample").unwrap_err();
        let current = error.downcast::<StaleForgeTrial>().unwrap().current;
        assert_eq!(current.template_id, id);
        assert_ne!(current.revision, revision);
        assert_eq!(app.task_list().unwrap().len(), count);
        current
    };
    let second = retry(&first.revision);
    let group = second.group.unwrap();
    assert_eq!((group.branches, group.cap), (2, 1));
    let mut template = template_of(&app, &id);
    template.model_bindings.bindings.push(
        serde_json::from_value(json!({
            "executionSlotId":"slot-api", "agentId":"claude-acp", "modelId":"fixture-model"
        }))
        .unwrap(),
    );
    app.update_workflow_template_with_bindings(&id, template.workflow, template.model_bindings)
        .unwrap();
    let third = retry(&second.revision);
    let trial = app
        .forge_trial(&id, &third.revision, "local sample")
        .unwrap();
    let frozen: TaskAuthoringWorkflow =
        gold_band::storage::read_json(&app.paths.workflow_file(&trial.task.id)).unwrap();
    assert_eq!(app.task_list().unwrap().len(), count + 1);
    assert_eq!(frozen.workflow.entry, "fork");
    assert!(frozen.model_bindings.bindings.iter().any(
        |b| b.execution_slot_id == "slot-api" && b.model_id.as_deref() == Some("fixture-model")
    ));
}

#[test]
fn forge_parallel_group_modify_and_trial_keep_the_frozen_first_group() {
    let (app, _temp) = fixture();
    let store = app
        .save_workflow_template("Group fixture".into(), group_definition())
        .unwrap();
    let before = store
        .templates
        .iter()
        .find(|t| t.name == "Group fixture")
        .unwrap();
    let (task_id, mut spec) = source_task(&app, &before.id);
    let w = &mut spec.workflows[0];
    assert_eq!(
        w.stages
            .iter()
            .map(|s| s.id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["api", "test", "ui", "report"]
    );
    assert_eq!(w.parallel_groups[0].max_parallel, 1);
    w.stages[3].goal = serde_json::from_value(json!({"input":"Reports","output":"Summary","boundary":"Read only","acceptance":"All checked"})).unwrap();
    let saved = expect_saved(app.forge_compile(&spec, Some(&task_id), 1));
    assert_eq!(saved.template_ids, [before.id.clone()]);
    let after = template_of(&app, &before.id);
    assert_eq!(after.workflow.entry, "fork");
    assert_eq!(
        to_value(&after.workflow.control).unwrap(),
        to_value(&before.workflow.control).unwrap()
    );
    let shape = |workflow: &WorkflowDsl| {
        let mut edges = workflow
            .edges
            .iter()
            .map(|e| serde_json::to_string(e).unwrap())
            .collect::<Vec<_>>();
        edges.sort();
        edges
    };
    assert_eq!(shape(&after.workflow), shape(&before.workflow));
    let structure = |graph: &WorkflowDsl| {
        to_value(graph.nodes.iter().find(|n| n.id() == "fork").unwrap()).unwrap()
    };
    assert_eq!(structure(&after.workflow), structure(&before.workflow));
    for n in &after.workflow.nodes {
        if let NodeDsl::Worker(w) = n {
            assert_eq!(w.execution_slot_id, Some(format!("slot-{}", w.id)));
            if w.id == "report" {
                assert!(w.goal.as_deref().unwrap().contains("Summary"));
            }
        }
    }
    let trial = app
        .forge_trial(
            &before.id,
            &saved.trial.unwrap().revision,
            "isolated group trial",
        )
        .unwrap();
    let frozen = gold_band::storage::read_json::<TaskAuthoringWorkflow>(
        &app.paths.workflow_file(&trial.task.id),
    )
    .unwrap()
    .workflow;
    assert_eq!(frozen.entry, "fork");
    assert_eq!(frozen.nodes.len(), 4);
    assert_eq!(frozen.control.max_rounds, Some(1));
    assert_eq!(frozen.control.max_attempts, Some(7));
    assert!(!frozen.nodes.iter().any(|n| n.id() == "report"));
    assert_eq!(structure(&frozen), structure(&before.workflow));
    assert!(
        frozen
            .edges
            .iter()
            .any(|e| e.from == "test" && e.to == "api" && e.on == EdgeOutcome::Failure)
    );
    assert!(
        frozen
            .edges
            .iter()
            .any(|e| e.from == "fork" && e.to == END_NODE && e.on == EdgeOutcome::Success)
    );
    assert_eq!(template_of(&app, &before.id).workflow.nodes.len(), 5);
}
