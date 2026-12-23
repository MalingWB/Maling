//! Public DSL and Forge projection tests. No runtime authority is portable.
use gold_band::dsl::{WorkflowDsl, validate_authoring_workflow};
use gold_band::forge::{ForgeSpec, compiler, project};
use gold_band::workflow_model_binding::definition_revision;
use serde_json::{Value, json};

fn requirement() -> Value {
    json!({"id":"lint","kind":"cli","name":"lint","purpose":"Verify sources","usage":"required"})
}

fn workflow(deps: Value) -> WorkflowDsl {
    serde_json::from_value(json!({
        "version":"0.1","id":"wf","entry":"check",
        "nodes":[{"type":"worker","id":"check","dependencies":deps}],
        "edges":[{"from":"check","to":"$end","on":"success"}]
    }))
    .unwrap()
}

#[test]
fn dependency_is_part_of_definition_and_survives_authoring() {
    let w = workflow(json!([requirement()]));
    assert_ne!(
        definition_revision(&w),
        definition_revision(&workflow(json!([])))
    );
    let validated = validate_authoring_workflow(w).unwrap();
    assert_eq!(
        json!(validated.raw)["nodes"][0]["dependencies"][0],
        requirement()
    );
}

#[test]
fn rejects_duplicate_dependencies_and_non_worker_claims() {
    assert!(validate_authoring_workflow(workflow(json!([requirement(), requirement()]))).is_err());
    let mut raw = json!(workflow(json!([requirement()])));
    raw["nodes"][0]["type"] = json!("ai-dynamic");
    raw["nodes"][0]["provider"] = json!("fixture");
    assert!(serde_json::from_value::<WorkflowDsl>(raw).is_err());
}

#[test]
fn compiler_and_reprojection_preserve_reviewed_binding() {
    let stage = json!({"id":"check","role":"test","dependencies":[requirement()],
        "goal":{"input":"sources","output":"report","boundary":"local only","acceptance":"checks pass"},
        "outputKind":"none","onFailure":"end","manualCheck":false});
    let spec: ForgeSpec = serde_json::from_value(
        json!({"specVersion":"0.1","name":"Checks","intent":"Verify",
        "workflows":[{"name":"Checks","stages":[stage]}]}),
    )
    .unwrap();
    let compiled = compiler::compile(&spec).unwrap().remove(0);
    assert_eq!(
        json!(compiled.workflow)["nodes"][0]["dependencies"][0],
        requirement()
    );
    let root = tempfile::tempdir().unwrap();
    let paths = gold_band::storage::GoldBandPaths::new(
        camino::Utf8PathBuf::from_path_buf(root.path().into()).unwrap(),
    );
    let reopened = project::from_dsl(
        &paths,
        gold_band::config::RuntimeConfig::default().desktop_language,
        &compiled.workflow,
        "Checks",
        "Verify",
    )
    .unwrap();
    assert_eq!(
        json!(reopened)["workflows"][0]["stages"][0]["dependencies"][0],
        requirement()
    );
    let written = project::write_back(
        &compiled.workflow,
        &compiler::compile(&reopened).unwrap().remove(0),
    )
    .unwrap();
    assert_eq!(json!(written)["nodes"][0]["dependencies"][0], requirement());
}
