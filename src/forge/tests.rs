//! forge 模块集成测试：编译器表驱动用例 + 产物强制过 DSL 校验（§9.1）。

use crate::dsl::{END_NODE, ENTRY_NODE, EdgeOutcome, NEW_ROUND_NODE, NodeDsl};
use crate::forge::compiler::{compile, precheck};
use crate::forge::spec::{
    ForgeQuestion, ForgeSpec, ForgeStage, ForgeWorkflow, MAX_STAGES_PER_WORKFLOW, OnFailure,
    SPEC_VERSION, StageOutputKind, StageRole,
};

fn base_goal() -> String {
    "<输入>需求与上一阶段产物\n<产出>通过测试的代码\n<边界>不做数据库迁移\n<验收>全部测试通过"
        .to_string()
}

fn stage(role: StageRole) -> ForgeStage {
    ForgeStage {
        dependencies: Vec::new(),
        id: None,
        role,
        role_definition: None,
        profile_id: None,
        goal: base_goal().into(),
        artifact: Some("test-result".to_string()),
        output_kind: StageOutputKind::Json,
        schema_hint: Some(serde_json::json!({ "passed": "boolean" })),
        success_condition: Some("$.passed == true".to_string()),
        on_failure: OnFailure::Retry,
        manual_check: false,
    }
}

fn spec_with_stages(stages: Vec<ForgeStage>) -> ForgeSpec {
    ForgeSpec {
        revision: 0,
        spec_version: SPEC_VERSION.to_string(),
        name: Some("开发测试流程".to_string()),
        intent: "从需求到验收".to_string(),
        source_skills: vec![],
        workflows: vec![ForgeWorkflow {
            id: String::new(),
            parallel_groups: vec![],
            name: "开发测试流程".to_string(),
            stages,
        }],
        open_questions: vec![],
    }
}

#[test]
fn compiles_three_stage_linear_workflow() {
    let spec = spec_with_stages(vec![
        stage(StageRole::Dev),
        stage(StageRole::Test),
        stage(StageRole::Accept),
    ]);
    let results = compile(&spec).unwrap();
    assert_eq!(results.len(), 1);
    let dsl = &results[0].workflow;
    assert_eq!(dsl.nodes.len(), 3);
    assert_eq!(dsl.entry, dsl.nodes[0].id());
    // profile 选型：DSL 引用内置 profile 完整 id
    assert_eq!(dsl.nodes[0].profile(), Some("pf-builtin-dev"));
    assert_eq!(dsl.nodes[1].profile(), Some("pf-builtin-test"));
    assert_eq!(dsl.nodes[2].profile(), Some("pf-builtin-accept"));
    // 两条线性 success 边 + 末节点 $end
    let success_edges: Vec<_> = dsl
        .edges
        .iter()
        .filter(|e| e.on == EdgeOutcome::Success)
        .collect();
    assert_eq!(success_edges.len(), 3);
    assert!(success_edges.iter().any(|e| e.to == END_NODE));
    // control 默认值
    assert_eq!(dsl.control.max_attempts, Some(3));
    assert_eq!(dsl.control.max_rounds, Some(2));
    // 作者态 provider/model 为空（走模型绑定解耦）
    assert!(
        matches!(&dsl.nodes[0], NodeDsl::Worker(w) if w.provider.is_none() && w.model.is_none())
    );
}

#[test]
fn every_output_passes_authoring_validation() {
    // 全用例产物统一断言过 ValidatedWorkflow（authoring 模式）
    let specs = vec![
        spec_with_stages(vec![stage(StageRole::Dev)]),
        spec_with_stages(
            (0..MAX_STAGES_PER_WORKFLOW)
                .map(|_| stage(StageRole::Test))
                .collect(),
        ),
    ];
    for spec in specs {
        for result in compile(&spec).unwrap() {
            crate::dsl::validate_authoring_workflow(result.workflow).unwrap();
        }
    }
}

#[test]
fn on_failure_new_round_edge() {
    let spec = spec_with_stages(vec![stage(StageRole::Test)]);
    let dsl = &compile(&spec).unwrap()[0].workflow;
    let failure_edges: Vec<_> = dsl
        .edges
        .iter()
        .filter(|e| e.on == EdgeOutcome::Failure)
        .collect();
    // Retry 是自环失败边：运行时只对“失败边跳到真实节点”的跳转计次与重试，
    // 没有失败边等价于失败即结束（不会重试）。
    assert_eq!(failure_edges.len(), 1);
    assert_eq!(
        (failure_edges[0].from.as_str(), failure_edges[0].to.as_str()),
        ("stage-1", "stage-1")
    );
    assert!(failure_edges[0].session.is_none());

    let mut s = stage(StageRole::Test);
    s.on_failure = OnFailure::NewRound;
    let dsl = &compile(&spec_with_stages(vec![s])).unwrap()[0].workflow;
    let failure: Vec<_> = dsl
        .edges
        .iter()
        .filter(|e| e.on == EdgeOutcome::Failure)
        .collect();
    assert_eq!(failure.len(), 1);
    assert_eq!(failure[0].to, NEW_ROUND_NODE);
    assert_eq!(failure[0].new_round_entry.as_deref(), Some(ENTRY_NODE));
}

#[test]
fn on_failure_jump_and_restart_edges() {
    // 失败后跳回原节点（带失败现场）、从指定阶段重开一轮。
    let mut dev = stage(StageRole::Dev);
    dev.id = Some("dev".to_string());
    dev.on_failure = OnFailure::Retry;
    let mut test = stage(StageRole::Test);
    test.id = Some("test".to_string());
    test.on_failure = OnFailure::Jump {
        stage: "dev".to_string(),
        continue_session: true,
    };
    let mut accept = stage(StageRole::Accept);
    accept.id = Some("accept".to_string());
    accept.on_failure = OnFailure::NewRoundFrom("test".to_string());
    let dsl = &compile(&spec_with_stages(vec![
        dev.clone(),
        test.clone(),
        accept.clone(),
    ]))
    .unwrap()[0]
        .workflow;

    let edge = |from: &str, on: EdgeOutcome| {
        dsl.edges
            .iter()
            .find(|edge| edge.from == from && edge.on == on)
            .unwrap_or_else(|| panic!("no {on:?} edge from {from}"))
    };
    let back = edge("test", EdgeOutcome::Failure);
    assert_eq!((back.from.as_str(), back.to.as_str()), ("test", "dev"));
    assert_eq!(back.session, Some(crate::domain::SessionMode::Continue));
    let restart = edge("accept", EdgeOutcome::Failure);
    assert_eq!(restart.to, NEW_ROUND_NODE);
    assert_eq!(restart.new_round_entry.as_deref(), Some("test"));
    assert!(edge("dev", EdgeOutcome::Failure).session.is_none());
    // 目标阶段不存在时在校验层拦截，不产出悬空边。
    test.on_failure = OnFailure::Jump {
        stage: "missing".to_string(),
        continue_session: false,
    };
    let errors =
        crate::forge::compiler::compile_reporting_all(&spec_with_stages(vec![dev, test, accept]))
            .unwrap_err();
    assert_eq!(errors[0].code(), "forge/unknown-failure-target");
}

#[test]
fn on_failure_end_edge() {
    let mut s = stage(StageRole::Review);
    s.on_failure = OnFailure::End;
    let dsl = &compile(&spec_with_stages(vec![s])).unwrap()[0].workflow;
    let failure: Vec<_> = dsl
        .edges
        .iter()
        .filter(|e| e.on == EdgeOutcome::Failure && e.to == END_NODE)
        .collect();
    assert_eq!(failure.len(), 1);
}

#[test]
fn on_failure_manual_check_strips_output_contract() {
    // manual_check 与 output 验证互斥：编译器剥离 output/success_condition
    let mut s = stage(StageRole::Dev);
    s.on_failure = OnFailure::ManualCheck;
    let dsl = &compile(&spec_with_stages(vec![s])).unwrap()[0].workflow;
    match &dsl.nodes[0] {
        NodeDsl::Worker(w) => {
            assert!(w.manual_check.unwrap_or(false));
            assert!(w.output.is_none());
            assert!(w.success_condition.is_none());
        }
        other => panic!("expected worker node got {other:?}"),
    }
}

#[test]
fn manual_check_flag_also_strips_output() {
    let mut s = stage(StageRole::Dev);
    s.manual_check = true;
    let dsl = &compile(&spec_with_stages(vec![s])).unwrap()[0].workflow;
    match &dsl.nodes[0] {
        NodeDsl::Worker(w) => {
            assert!(w.manual_check.unwrap_or(false));
            assert!(w.output.is_none());
        }
        other => panic!("expected worker node got {other:?}"),
    }
}

#[test]
fn markdown_output_has_no_contract() {
    let mut s = stage(StageRole::Review);
    s.output_kind = StageOutputKind::Markdown;
    s.success_condition = None;
    let dsl = &compile(&spec_with_stages(vec![s])).unwrap()[0].workflow;
    match &dsl.nodes[0] {
        NodeDsl::Worker(w) => {
            assert!(w.output.is_none());
            assert!(w.success_condition.is_none());
        }
        other => panic!("expected worker node got {other:?}"),
    }
}

#[test]
fn custom_role_yields_pending_profile() {
    let mut s = stage(StageRole::Custom {
        profile_name: "安全审计".to_string(),
    });
    s.role_definition = Some("你是安全审计员,职责是……".to_string());
    let results = compile(&spec_with_stages(vec![s])).unwrap();
    assert_eq!(results[0].pending_profiles.len(), 1);
    let pending = &results[0].pending_profiles[0];
    assert_eq!(pending.name, "安全审计");
    // 角色职责正文与 goal 分离,优先使用 roleDefinition。
    assert_eq!(pending.definition, "你是安全审计员,职责是……");
    assert!(pending.profile_id.is_none());
}

#[test]
fn split_spec_compiles_multiple_workflows() {
    let spec = ForgeSpec {
        revision: 0,
        spec_version: SPEC_VERSION.to_string(),
        name: None, // 多工作流时顶层名可缺省
        intent: "两组独立流程".to_string(),
        source_skills: vec![],
        workflows: vec![
            ForgeWorkflow {
                id: String::new(),
                parallel_groups: vec![],
                name: "流程甲".to_string(),
                stages: vec![stage(StageRole::Dev)],
            },
            ForgeWorkflow {
                id: String::new(),
                parallel_groups: vec![],
                name: "流程乙".to_string(),
                stages: vec![stage(StageRole::Review)],
            },
        ],
        open_questions: vec![],
    };
    let results = compile(&spec).unwrap();
    assert_eq!(results.len(), 2);
    assert_ne!(results[0].workflow.id, results[1].workflow.id);
}

#[test]
fn node_ids_follow_stage_ids() {
    // 节点 id = stage id：工作流改名、stage 挪位后同一 stage 的节点 id 不变。
    let mut renamed = stage(StageRole::Dev);
    renamed.id = Some("review".to_string());
    let mut spec = spec_with_stages(vec![renamed]);
    spec.workflows[0].name = "发布流程".to_string();
    let inserted = ForgeStage {
        id: Some("step-1".to_string()),
        ..stage(StageRole::Plan)
    };
    spec.workflows[0].stages.insert(0, inserted);
    let dsl = &compile(&spec).unwrap()[0].workflow;
    let ids: Vec<&str> = dsl.nodes.iter().map(|node| node.id()).collect();
    assert_eq!(ids, ["step-1", "review"]);
    assert_eq!(dsl.entry, "step-1");

    // 没有 id / id 不可作节点 id 时按位置生成，产物仍合法。
    let mut unnamed = stage(StageRole::Dev);
    unnamed.id = Some("阶段/一".to_string());
    let dsl =
        &compile(&spec_with_stages(vec![unnamed, stage(StageRole::Test)])).unwrap()[0].workflow;
    assert_eq!(dsl.nodes[0].id(), "stage-1");
    assert_eq!(dsl.nodes[1].id(), "stage-2");
    let success = dsl
        .edges
        .iter()
        .find(|edge| edge.on == EdgeOutcome::Success)
        .expect("success edge");
    assert_eq!(
        (success.from.as_str(), success.to.as_str()),
        ("stage-1", "stage-2")
    );
}

#[test]
fn compile_reporting_all_lists_every_problem() {
    use crate::forge::compiler::compile_reporting_all;
    let mut first = stage(StageRole::Dev);
    first.id = Some("s1".to_string());
    first.goal = "<输入>a\n<产出>b\n<验收>c".into();
    let mut second = stage(StageRole::Test);
    second.id = Some("s2".to_string());
    second.success_condition = Some("$.not_declared == true".to_string());

    let errors = compile_reporting_all(&spec_with_stages(vec![first, second])).unwrap_err();

    let codes: Vec<&str> = errors.iter().map(|error| error.code()).collect();
    assert_eq!(
        codes,
        ["forge/missing-goal-element", "forge/compile-failed"]
    );
    assert!(
        errors[1]
            .to_string()
            .contains("not declared in output schema")
    );
    // compile 仍只回报首个错误。
    assert_eq!(
        compile(&spec_with_stages(vec![stage(StageRole::Dev), {
            let mut broken = stage(StageRole::Test);
            broken.success_condition = Some("$.not_declared == true".to_string());
            broken
        }]))
        .unwrap_err()
        .code(),
        "forge/compile-failed"
    );
}

#[test]
fn unresolved_questions_rejected_before_compile() {
    let mut spec = spec_with_stages(vec![stage(StageRole::Dev)]);
    spec.open_questions = vec![ForgeQuestion::ask("未定")];
    let error = compile(&spec).unwrap_err();
    assert_eq!(error.code(), "forge/unresolved-questions");
}

#[test]
fn invalid_success_condition_path_fails_compile() {
    // path 不在 schema 中 → DSL 校验拦截 → forge/compile-failed
    let mut s = stage(StageRole::Test);
    s.success_condition = Some("$.not_declared == true".to_string());
    let error = compile(&spec_with_stages(vec![s])).unwrap_err();
    assert_eq!(error.code(), "forge/compile-failed");
    assert!(error.to_string().contains("not declared in output schema"));
}

#[test]
fn json_schema_output_rejected_as_schema_hint() {
    // DSL 禁止 JSON Schema 形状（须用简化 output shape）
    let mut s = stage(StageRole::Test);
    s.schema_hint = Some(serde_json::json!({
        "type": "object",
        "properties": { "passed": { "type": "boolean" } }
    }));
    let error = compile(&spec_with_stages(vec![s])).unwrap_err();
    assert_eq!(error.code(), "forge/compile-failed");
}

#[test]
fn precheck_matches_compile_outcome() {
    let spec = spec_with_stages(vec![stage(StageRole::Dev)]);
    precheck(&spec).unwrap();
    let mut s = stage(StageRole::Test);
    s.success_condition = Some("$.not_declared == true".to_string());
    let bad = spec_with_stages(vec![s]);
    assert!(precheck(&bad).is_err());
}

#[test]
fn retry_stage_without_explicit_failure_edge_still_valid() {
    // 仅 Retry onFailure、无 failure 边的工作流仍满足 DSL 校验
    let spec = spec_with_stages(vec![stage(StageRole::Dev), stage(StageRole::Test)]);
    let dsl = &compile(&spec).unwrap()[0].workflow;
    crate::dsl::validate_authoring_workflow(dsl.clone()).unwrap();
}

#[test]
fn natural_prefix_goal_elements_pass_validation() {
    // 真机验收回归:模型常以「输入：…；产出：…」自然段落表达四要素
    // (无尖括号标记),语义等价不应被拒(2026-11-19 真机发现)。
    let spec = spec_with_stages(vec![ForgeStage {
        dependencies: Vec::new(),
        id: None,
        role: StageRole::Dev,
        role_definition: None,
        profile_id: None,
        goal: "输入：用户提供的文章原文；产出：中文 markdown 要点总结；边界：只提炼要点，不做事实真伪判断；验收：要点覆盖文章全部核心信息。".into(),
        artifact: Some("要点总结".to_string()),
        output_kind: StageOutputKind::Markdown,
        schema_hint: None,
        success_condition: None,
        on_failure: OnFailure::Retry,
        manual_check: false,
    }]);
    let result = crate::forge::compiler::compile(&spec);
    assert!(
        result.is_ok(),
        "natural-prefix goal must compile: {:?}",
        result.err().map(|e| e.to_string())
    );
}

#[test]
fn projection_uses_display_name_for_custom_role() {
    // 真机回归(2026-11-20):反投影的 role.custom.profileName 必须是 profile
    // 显示名而非 id——模型会照抄基线,混用会把 id 写进角色名。
    use crate::dsl::{END_NODE, EdgeDsl, EdgeOutcome, NodeDsl, WorkerNode, WorkflowDsl};
    let paths = crate::forge::project::tests::test_paths();
    let input = crate::app::profiles::ProfileInput {
        name: "代码审查员".to_string(),
        summary: "审查代码变更".to_string(),
        content: "你是代码审查员…".to_string(),
        dynamic_template: false,
    };
    let entry = crate::app::profiles::create_profile(&paths, input).unwrap();
    let workflow = WorkflowDsl {
        version: "0.1".to_string(),
        id: "wf".to_string(),
        entry: "s1".to_string(),
        control: Default::default(),
        nodes: vec![NodeDsl::Worker(WorkerNode {
            dependencies: Vec::new(),
            id: "s1".to_string(),
            execution_slot_id: None,
            provider: None,
            model: None,
            profile: Some(entry.id.clone()),
            goal: Some("<输入>diff\n<产出>报告\n<边界>不改代码\n<验收>覆盖全部文件".to_string()),
            output: None,
            success_condition: None,
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            manual_check: None,
            prompt_envelope: Default::default(),
        })],
        edges: vec![EdgeDsl {
            from: "s1".to_string(),
            to: END_NODE.to_string(),
            on: EdgeOutcome::Success,
            session: None,
            new_round_entry: None,
        }],
    };
    let spec = crate::forge::project::from_dsl(
        &paths,
        crate::config::DesktopLanguage::ZhCn,
        &workflow,
        "n",
        "i",
    )
    .unwrap();
    let stage = &spec.workflows[0].stages[0];
    assert_eq!(
        stage.role,
        StageRole::Custom {
            profile_name: "代码审查员".to_string()
        }
    );
    assert_eq!(stage.profile_id.as_deref(), Some(entry.id.as_str()));
    assert_eq!(
        stage.role_definition, None,
        "a library reference is not an editable role charter"
    );
}
