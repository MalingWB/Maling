//! Parallel-group retry scope matrix on the real scheduler: real Git worktrees,
//! real child runs, real barrier join. Only model I/O is synthetic.
//!
//! Four call-count/product proofs (plan §验收原则):
//! 1. count branch fails once, retries locally: (count, date, report) = (2, 1, 1);
//! 2. report routes its own failure and retries itself: (1, 1, 2);
//! 3. report jumps back into the group, the group re-enters, second pass
//!    succeeds: (2, 2, 2);
//! 4. count exhausts its branch budget: the sibling branch gains no extra
//!    execution and the successful report runs zero times.
//!
//! The report must consume the barrier product of the group attempt that feeds
//! it (latest child-run terminals), never a stale one. Assertions use call
//! multisets and "latest call" facts only; branch completion order is forced
//! both ways deterministically (a held branch waits for its sibling's provider
//! return) and no assertion depends on launch order.

use super::{RecordingProvider, app_with_provider, fixture_git};
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::app::CreateTaskInput;
use gold_band::app::forge_service::ForgeCompileOutcome;
use gold_band::domain::{RunOutcome, RunStatus};
use gold_band::dsl::{NodeDsl, ParallelBranchDsl};
use gold_band::forge::spec::ForgeParallelGroup;
use gold_band::forge::{
    ForgeSpec, ForgeStage, ForgeWorkflow, OnFailure, SPEC_VERSION, StageOutputKind, StageRole,
};
use gold_band::provider::{
    DoctorResult, OutputArtifactPayload, ProviderAdapter, ProviderInfo, ProviderResultPayload,
    ProviderRunResult, ProviderRunStatus, SessionRef, WorkerInvocation,
};
use gold_band::workflow_model_binding::{WorkerModelBinding, migrate_authoring_workflow};
use std::sync::{Arc, Condvar, Mutex};
use tempfile::tempdir;

/// Completion-order control without wall-clock sleeps: `hold` blocks inside
/// `run_worker` until the sibling branch has finished its provider call.
/// Both orderings stay deterministic, and admission still overlaps.
#[derive(Clone, Default)]
struct FinishGate {
    finished: Arc<(Mutex<Vec<String>>, Condvar)>,
}

impl FinishGate {
    fn wait_for_sibling(&self, sibling: &str) -> anyhow::Result<()> {
        let (lock, cv) = self.finished.as_ref();
        let (done, _) = cv
            .wait_timeout_while(
                lock.lock().unwrap(),
                std::time::Duration::from_secs(15),
                |finished| !finished.iter().any(|id| id == sibling),
            )
            .unwrap();
        anyhow::ensure!(
            done.iter().any(|id| id == sibling),
            "timed out waiting for branch {sibling}"
        );
        Ok(())
    }

    fn mark_finished(&self, node: &str) {
        let (lock, cv) = self.finished.as_ref();
        lock.lock().unwrap().push(node.to_string());
        cv.notify_all();
    }
}

#[derive(Clone)]
struct ParallelRetryProbe {
    /// (node_id, run_id, attempt_id) in real invocation order.
    calls: Arc<Mutex<Vec<(String, String, String)>>>,
    /// Branch childRunIds each report invocation read from its barrier.
    report_barriers: Arc<Mutex<Vec<Vec<String>>>>,
    /// In-provider validation failures, asserted on the test side so scheduler
    /// panics are not swallowed into runtime-abnormal pauses.
    violations: Arc<Mutex<Vec<String>>>,
    fail_node: &'static str,
    /// The first N calls of that node fail; u32::MAX never passes (exhaustion).
    fail_calls: u32,
    /// This branch waits for the other branch's provider return, proving the
    /// same assertions hold under both completion orders.
    hold: Option<&'static str>,
    gate: FinishGate,
}

impl ParallelRetryProbe {
    fn nth_call(&self, node: &str) -> u32 {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _, _)| id == node)
            .count() as u32
            + 1
    }

    /// The report must consume the barrier of the group attempt that feeds it:
    /// exactly the two known branches, each output artifact pointing at that
    /// branch's latest (terminal) call in this group attempt.
    fn check_report_inputs(&self, req: &WorkerInvocation) {
        let record = |message: String| self.violations.lock().unwrap().push(message);
        let calls = self.calls.lock().unwrap().clone();
        let Some((group, artifact)) = req
            .predecessors
            .iter()
            .rev()
            .find(|p| p.node_id == "checks")
            .and_then(|p| p.output_artifact.as_ref().map(|a| (p, a)))
        else {
            record("report invocation has no group barrier predecessor".into());
            return;
        };
        let barrier_suffix = Utf8PathBuf::from(format!(
            "nodes/checks/{}/artifacts/parallel-group-result.json",
            group.attempt_id
        ));
        if !artifact.path.ends_with(&barrier_suffix) {
            record(format!(
                "barrier path {} is not the feeding group attempt {}",
                artifact.path, group.attempt_id
            ));
        }
        let Ok(manifest) = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&artifact.path).unwrap_or_default(),
        ) else {
            record(format!("barrier artifact unreadable: {}", artifact.path));
            return;
        };
        let mut branches = Vec::new();
        let mut stages = Vec::new();
        for branch in manifest["branches"].as_array().cloned().unwrap_or_default() {
            branches.push(
                branch["childRunId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            );
            let stage = branch["terminalStage"].as_str().unwrap_or_default();
            stages.push(stage.to_string());
            let Some((_, run_id, terminal_attempt)) =
                calls.iter().rev().find(|(id, _, _)| id == stage).cloned()
            else {
                record(format!("no executed terminal for branch stage {stage}"));
                continue;
            };
            let expected_suffix = Utf8PathBuf::from(format!(
                "runs/{run_id}/rounds/round-001/nodes/{stage}/{terminal_attempt}/artifacts/{stage}-result.json"
            ));
            let actual = branch["outputArtifact"].as_str().unwrap_or_default();
            if stage == "count" {
                let receipt = std::fs::read(actual)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if !receipt.is_some_and(|r| r["complete"] == true && r["matchesOrder"] == false) {
                    record("report did not receive a complete quantity discrepancy receipt".into());
                }
            }
            if !Utf8Path::new(actual).ends_with(&expected_suffix) {
                record(format!(
                    "branch {stage} artifact {actual} is not the terminal attempt {terminal_attempt}"
                ));
            }
        }
        let mut sorted = stages.clone();
        sorted.sort();
        if sorted != ["count", "date"] {
            record(format!(
                "barrier must list exactly the two branch terminals, found {sorted:?}"
            ));
        }
        if branches.iter().any(|run_id| run_id.is_empty()) {
            record("barrier branch without childRunId".into());
        }
        self.report_barriers.lock().unwrap().push(branches);
    }
}

impl ProviderAdapter for ParallelRetryProbe {
    fn describe_provider(&self) -> ProviderInfo {
        RecordingProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        RecordingProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let node_id = req.runtime_context.node_id.clone();
        let run_id = req.runtime_context.run_id.clone();
        let attempt_id = req.runtime_context.attempt_id.clone();
        let nth = self.nth_call(&node_id);
        self.calls
            .lock()
            .unwrap()
            .push((node_id.clone(), run_id, attempt_id.clone()));
        let session_mode = req.session_mode;
        // Branch members run in real linked worktrees; the report runs in the
        // shared checkout.
        match node_id.as_str() {
            "count" | "date" => {
                assert!(
                    req.workspace_dir.join(".git").is_file(),
                    "linked worktree required"
                );
                assert_ne!(
                    req.workspace_dir, req.runtime_context.project_root,
                    "branch worker must not run in the shared checkout"
                );
                std::fs::write(
                    req.workspace_dir
                        .join(format!("{node_id}-{attempt_id}.txt")),
                    &attempt_id,
                )?;
                if self.hold == Some(node_id.as_str()) {
                    let sibling = if node_id == "count" { "date" } else { "count" };
                    self.gate.wait_for_sibling(sibling)?;
                }
                self.gate.mark_finished(&node_id);
            }
            "report" => {
                assert_eq!(
                    req.workspace_dir, req.runtime_context.project_root,
                    "report must run in the shared checkout"
                );
                self.check_report_inputs(&req);
            }
            other => panic!("unexpected worker {other}"),
        }
        let pass = self.fail_node != node_id || nth > self.fail_calls;
        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: format!("{node_id}-result"),
                    content: serde_json::json!({
                        "complete": pass, "matchesOrder": node_id != "count", "node": node_id, "attempt": attempt_id
                    }).to_string(),
                }),
            }),
            worker_ref_seed: Some(SessionRef {
                provider: "claude-acp".to_string(),
                mode: session_mode,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(serde_json::json!({
                    "sessionId": format!("{node_id}-{attempt_id}")
                })),
                open_command: Some(format!("claude -c {node_id}-{attempt_id}")),
            }),
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(&self, worker_ref: &SessionRef) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

fn parallel_retry_stage(id: &str, role: StageRole, on_failure: OnFailure) -> ForgeStage {
    ForgeStage {
        dependencies: Vec::new(),
        id: Some(id.to_string()),
        role,
        goal: "<输入>上游产物\n<产出>结构化结论\n<边界>只读\n<验收>结论通过".into(),
        role_definition: None,
        profile_id: None,
        artifact: Some(format!("{id}-result")),
        output_kind: StageOutputKind::Json,
        schema_hint: Some(serde_json::json!({"complete": "boolean", "matchesOrder": "boolean"})),
        success_condition: Some("$.complete == true".to_string()),
        on_failure,
        manual_check: false,
    }
}

fn parallel_retry_spec(report_on_failure: OnFailure, group_on_failure: OnFailure) -> ForgeSpec {
    ForgeSpec {
        revision: 0,
        spec_version: SPEC_VERSION.to_string(),
        name: Some("并行重试矩阵".into()),
        intent: "两支并行检查后汇总".into(),
        source_skills: vec![],
        workflows: vec![ForgeWorkflow {
            id: String::new(),
            parallel_groups: vec![ForgeParallelGroup {
                id: "checks".to_string(),
                branches: vec![
                    ParallelBranchDsl {
                        id: "api".to_string(),
                        stages: vec!["count".to_string()],
                    },
                    ParallelBranchDsl {
                        id: "ui".to_string(),
                        stages: vec!["date".to_string()],
                    },
                ],
                max_parallel: 2,
                on_failure: group_on_failure,
            }],
            name: "并行重试矩阵".into(),
            stages: vec![
                parallel_retry_stage("count", StageRole::Test, OnFailure::Retry),
                parallel_retry_stage("date", StageRole::Dev, OnFailure::End),
                parallel_retry_stage("report", StageRole::Accept, report_on_failure),
            ],
        }],
        open_questions: vec![],
    }
}

/// Spec compiled through the public entry, template control.max_attempts
/// converged to 1 (budget = one failed re-dispatch), then a task created from
/// that template and really started (same chain as launching from the editor).
fn run_parallel_retry_case(
    probe: &ParallelRetryProbe,
    spec: &ForgeSpec,
) -> (
    gold_band::app::App,
    gold_band::runtime::RunState,
    tempfile::TempDir,
) {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    // A real parallel group needs a committed Git source. The isolated test
    // home nests under this temporary repo; exclude it only when it does.
    fixture_git(&repo_root, &["init", "-q"]);
    fixture_git(
        &repo_root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=NUL",
            "commit",
            "--allow-empty",
            "-qm",
            "synthetic baseline",
        ],
    );
    let paths = gold_band::storage::GoldBandPaths::new(repo_root.clone());
    if let Ok(relative_home) = paths.user_gold_band_root.strip_prefix(&repo_root) {
        gold_band::git::GitRepositoryService::default()
            .ensure_local_exclude(
                &repo_root,
                &format!("/{}/", relative_home.as_str().replace('\\', "/")),
            )
            .unwrap();
    }
    let app = app_with_provider(repo_root, Box::new(probe.clone()));
    let saved = match app.forge_compile(spec, None, 1).unwrap() {
        ForgeCompileOutcome::Saved(saved) => saved,
        ForgeCompileOutcome::Repairable {
            errors,
            repair_prompt,
        } => {
            panic!("expected saved outcome, got repairable: {errors:?} / {repair_prompt}")
        }
    };
    let group_info = saved.trial.as_ref().and_then(|info| info.group.as_ref());
    assert_eq!(
        group_info.map(|group| (group.branches, group.cap)),
        Some((2, 2)),
        "compiled template must expose the real parallel group"
    );
    let template_id = saved.template_ids[0].clone();
    let template = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|template| template.id == template_id)
        .expect("compiled template exists");
    let mut workflow = template.workflow.clone();
    let mut bindings = template.model_bindings.clone();
    migrate_authoring_workflow(&mut workflow, &mut bindings, None).unwrap();
    workflow.control.max_attempts = Some(1);
    workflow.control.max_rounds = Some(1);
    app.update_workflow_template_with_bindings(&template_id, workflow.clone(), bindings.clone())
        .unwrap();
    let default_agent = app
        .config
        .agents
        .keys()
        .next()
        .map(|id| id.as_str().to_string())
        .expect("managed agent");
    for node in &workflow.nodes {
        let NodeDsl::Worker(worker) = node else {
            continue;
        };
        let Some(slot) = worker.execution_slot_id.clone() else {
            continue;
        };
        if bindings
            .bindings
            .iter()
            .any(|binding| binding.execution_slot_id == slot)
        {
            continue;
        }
        bindings.bindings.push(WorkerModelBinding {
            execution_slot_id: slot,
            agent_id: default_agent.clone(),
            model_id: None,
            permission_mode_id: None,
            auto_accept: false,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
        });
    }
    let task = app
        .create_task_from_requirement_with_bindings(
            CreateTaskInput {
                title: Some("并行重试矩阵".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "Exercise parallel retry scopes".to_string(),
                workflow: workflow.clone(),
                workflow_template_id: Some(template_id.clone()),
                origin: None,
            },
            workflow,
            bindings,
        )
        .unwrap();
    let run = app.run_start(&task.task.id, None).unwrap();
    (app, run, temp)
}

#[test]
fn parallel_group_retry_matrix_proves_local_report_and_group_scopes() {
    struct Case {
        name: &'static str,
        report_on_failure: OnFailure,
        fail_node: &'static str,
        fail_calls: u32,
        hold: Option<&'static str>,
        expected: (usize, usize, usize),
        expected_outcome: RunOutcome,
    }
    let cases = [
        Case {
            name: "a complete discrepancy receipt reaches the report without retry",
            report_on_failure: OnFailure::End,
            fail_node: "count",
            fail_calls: 0,
            hold: None,
            expected: (1, 1, 1),
            expected_outcome: RunOutcome::Success,
        },
        Case {
            name: "count local retry, date finishes first",
            report_on_failure: OnFailure::End,
            fail_node: "count",
            fail_calls: 1,
            hold: Some("count"),
            expected: (2, 1, 1),
            expected_outcome: RunOutcome::Success,
        },
        Case {
            name: "count local retry, count finishes first",
            report_on_failure: OnFailure::End,
            fail_node: "count",
            fail_calls: 1,
            hold: Some("date"),
            expected: (2, 1, 1),
            expected_outcome: RunOutcome::Success,
        },
        Case {
            name: "report routed failure retries itself",
            report_on_failure: OnFailure::Retry,
            fail_node: "report",
            fail_calls: 1,
            hold: None,
            expected: (1, 1, 2),
            expected_outcome: RunOutcome::Success,
        },
        Case {
            name: "report jumps back into the group",
            report_on_failure: OnFailure::Jump {
                stage: "checks".to_string(),
                continue_session: false,
            },
            fail_node: "report",
            fail_calls: 1,
            hold: None,
            expected: (2, 2, 2),
            expected_outcome: RunOutcome::Success,
        },
        Case {
            name: "count exhausts its branch budget",
            report_on_failure: OnFailure::End,
            fail_node: "count",
            fail_calls: u32::MAX,
            hold: None,
            expected: (2, 1, 0),
            expected_outcome: RunOutcome::Failure,
        },
    ];
    for case in cases {
        let probe = ParallelRetryProbe {
            calls: Arc::new(Mutex::new(Vec::new())),
            report_barriers: Arc::new(Mutex::new(Vec::new())),
            violations: Arc::new(Mutex::new(Vec::new())),
            fail_node: case.fail_node,
            fail_calls: case.fail_calls,
            hold: case.hold,
            gate: FinishGate::default(),
        };
        let spec = parallel_retry_spec(case.report_on_failure.clone(), OnFailure::End);
        let (_app, run, _temp) = run_parallel_retry_case(&probe, &spec);
        let calls = probe.calls.lock().unwrap();
        let counts = |node: &str| calls.iter().filter(|(id, _, _)| id == node).count();
        let actual = (counts("count"), counts("date"), counts("report"));
        assert_eq!(
            actual,
            case.expected,
            "{}: calls={:?}, run={:?}",
            case.name,
            calls
                .iter()
                .map(|(id, run, attempt)| format!("{id}/{run}/{attempt}"))
                .collect::<Vec<_>>(),
            run
        );
        drop(calls);
        assert_eq!(
            run.outcome,
            Some(case.expected_outcome),
            "{}: {run:?}",
            case.name
        );
        assert_eq!(run.status, RunStatus::Completed, "{}: {run:?}", case.name);
        {
            let violations = probe.violations.lock().unwrap();
            assert!(
                violations.is_empty(),
                "{}: {}",
                case.name,
                violations.join("; ")
            );
        }
        let barriers = probe.report_barriers.lock().unwrap();
        if case.name == "report jumps back into the group" {
            assert_eq!(barriers.len(), 2, "{}: {barriers:?}", case.name);
            let disjoint = barriers[0]
                .iter()
                .all(|run_id| !barriers[1].contains(run_id));
            assert!(
                disjoint,
                "{}: second report consumed a stale group result: {barriers:?}",
                case.name
            );
        } else if case.expected.2 > 0 {
            assert_eq!(barriers.len(), case.expected.2, "{}", case.name);
        }
        println!(
            "parallel retry matrix [{}]: (count, date, report)={:?} outcome={:?} report_barrier_runs={:?}",
            case.name,
            case.expected,
            run.outcome,
            barriers.iter().map(|runs| runs.len()).collect::<Vec<_>>()
        );
    }
}
