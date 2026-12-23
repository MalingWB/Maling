use gold_band::control::{ControlDecision, decide_next_step};
use gold_band::domain::{ResolvedConfig, RunOutcome, VERSION};
use gold_band::dsl::validate_workflow;
use gold_band::runtime::{NodeState, RoundState, RunState};
use serde_json::json;
#[path = "support/mcp_fixture.rs"]
mod mcp_fixture;
mod support;
use camino::Utf8PathBuf;
use gold_band::app::{App, CreateTaskInput};
use gold_band::domain::{NodeOutcome, RunStatus};
use gold_band::dsl::WorkflowDsl;
use gold_band::provider::{
    DoctorResult, ProviderAdapter, ProviderCapabilities, ProviderInfo, ProviderRunResult,
    ProviderRunStatus, WorkerInvocation, render_prompt_bundle,
};
use gold_band::storage::{read_json, write_json};
use gold_band::workflow_dependency::{
    DependencyError, DependencyKind, DependencyUsage, WorkflowDependency,
    execution::RECEIPT_DIR,
    resources,
    runner::{DependencyGrant, DependencyTarget},
};
use gold_band::workflow_model_binding::{WorkflowModelBindings, migrate_authoring_workflow};
use std::fs;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Provider {
    calls: Arc<Mutex<Vec<String>>>,
    /// The last invocation, so tests can assert on the resolved MCP list itself.
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
    retry_once: bool,
    fail_once: bool,
    interrupt_once: bool,
    pause_once: bool,
    before_retry: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>,
    dynamic_child: Arc<Mutex<Option<String>>>,
}

impl ProviderAdapter for Provider {
    fn describe_provider(&self) -> ProviderInfo {
        ProviderInfo {
            provider_id: "fake".into(),
            display_name: "Fake".into(),
            is_default: false,
            capabilities: ProviderCapabilities {
                supports_open_session: false,
                supports_continue_session: false,
                supports_system_prompt: true,
                supports_raw_stream: false,
            },
        }
    }
    fn doctor(&self) -> DoctorResult {
        DoctorResult {
            available: true,
            error: None,
            capabilities: None,
        }
    }
    fn run_worker(&self, invocation: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(render_prompt_bundle(&invocation)?.user_prompt);
        self.invocations.lock().unwrap().push(invocation.clone());
        if self.pause_once && calls.len() == 1 {
            use gold_band::runtime_error::{
                RuntimeErrorDomain, manual_runtime_error_info, runtime_error,
            };
            return Err(runtime_error(manual_runtime_error_info(
                RuntimeErrorDomain::Provider,
                "provider.busy",
                "busy",
                json!({}),
            )));
        }
        if self.interrupt_once && calls.len() == 1 {
            return Ok(ProviderRunResult {
                status: ProviderRunStatus::Interrupted,
                exit_code: None,
                result_payload: None,
                worker_ref_seed: Some(gold_band::provider::SessionRef {
                    provider: "claude-acp".into(),
                    mode: gold_band::domain::SessionMode::New,
                    supports_open_session: false,
                    supports_continue_session: true,
                    continue_ref: Some(json!({"sessionId":"resume"})),
                    open_command: None,
                }),
                stream_path: None,
                runtime_error: None,
                runtime_control_output: None,
            });
        }
        if self.retry_once && calls.len() == 1 {
            if let Some(action) = self.before_retry.lock().unwrap().take() {
                action();
            }
            use gold_band::runtime_error::{
                RuntimeErrorDomain, auto_runtime_error_info, runtime_error,
            };
            let mut info = auto_runtime_error_info(
                RuntimeErrorDomain::Provider,
                "provider.busy",
                "busy",
                json!({}),
            );
            info.retry_policy.as_mut().unwrap().backoff_ms = vec![1];
            return Err(runtime_error(info));
        }
        let result_payload = if invocation.runtime_context.node_id == "bootstrap" {
            let handoff = invocation.runtime_context.attachments_dir.join("handoff");
            fs::create_dir_all(&handoff)?;
            fs::write(handoff.join("summary.md"), "Select approved child")?;
            fs::write(handoff.join("task.md"), "Run dynamically assigned task")?;
            Some(gold_band::provider::ProviderResultPayload {
                output_artifact: Some(gold_band::provider::OutputArtifactPayload {
                    name:"dynamic-node-completion".into(),
                    content:json!({"version":VERSION,"kind":"dynamic-node-completion","status":"success",
                        "summaryPath":"handoff/summary.md","next":{"type":"single","node":{
                            "id":"invoke-child","kind":"workflow-invocation","title":"Invoke child",
                            "taskPath":"handoff/task.md","dependsOn":["bootstrap"],
                            "workflowId":self.dynamic_child.lock().unwrap().clone().unwrap()
                        }}}).to_string(),
                })
            })
        } else {
            None
        };
        Ok(ProviderRunResult {
            status: if self.fail_once && calls.len() == 1 {
                ProviderRunStatus::Failure
            } else {
                ProviderRunStatus::Success
            },
            exit_code: Some(0),
            result_payload,
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }
    fn open_session(&self, _: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }
    fn build_continue_command(
        &self,
        _: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

fn fixture(retry_once: bool) -> (tempfile::TempDir, App, Provider) {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap();
    let provider = Provider {
        retry_once,
        ..Default::default()
    };
    let app = support::app_with_available_claude_provider(root, Box::new(provider.clone()));
    (dir, app, provider)
}

fn workflow(app: &App, deps: Vec<WorkflowDependency>, manual: bool) -> WorkflowDsl {
    let profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .next()
        .unwrap()
        .id;
    serde_json::from_value(json!({
        "version":VERSION, "id":"checked", "entry":"verify", "control":{"max_attempts":2},
        "nodes":[{"id":"verify", "type":"worker", "provider":"claude-acp", "profile":profile,
            "goal":"Check data", "auto_accept":true, "manual_check":manual, "dependencies":deps}],
        "edges":[{"from":"verify", "to":"$end", "on":"success"}]
    }))
    .unwrap()
}

fn save(app: &App, mut workflow: WorkflowDsl) -> (String, DependencyTarget) {
    let mut bindings = WorkflowModelBindings::default();
    migrate_authoring_workflow(&mut workflow, &mut bindings, None).unwrap();
    let store = app
        .save_workflow_template_with_bindings("Checked".into(), workflow, bindings)
        .unwrap();
    let saved = store
        .templates
        .iter()
        .find(|t| Some(&t.id) == store.last_used_template_id.as_ref())
        .unwrap();
    let task = app
        .create_task_from_requirement_with_bindings(
            CreateTaskInput {
                title: None,
                description: None,
                requirement_file_name: None,
                requirement_content: "check".into(),
                workflow: saved.workflow.clone(),
                workflow_template_id: Some(saved.id.clone()),
                origin: None,
            },
            saved.workflow.clone(),
            saved.model_bindings.clone(),
        )
        .unwrap();
    (
        task.task.id,
        DependencyTarget {
            template_id: saved.id.clone(),
            updated_at: saved.updated_at.clone(),
            worker_id: "verify".into(),
            dependency_id: "lint".into(),
        },
    )
}

fn cli() -> WorkflowDependency {
    WorkflowDependency {
        id: "lint".into(),
        kind: DependencyKind::Cli,
        name: "lint".into(),
        purpose: "Validate sources".into(),
        usage: DependencyUsage::Required,
        digest: None,
    }
}

fn mcp_dep() -> WorkflowDependency {
    WorkflowDependency {
        id: "lint".into(),
        kind: DependencyKind::Mcp,
        name: "lint".into(),
        purpose: "Validate sources".into(),
        usage: DependencyUsage::Required,
        digest: None,
    }
}

fn document(app: &App) -> WorkflowDependency {
    let path = app.paths.repo_root.join("reference.md");
    fs::write(&path, "PRIVATE_BODY_DO_NOT_INLINE").unwrap();
    let mut dep = resources::import_file(&app.paths, &path, DependencyKind::Document).unwrap();
    dep.usage = DependencyUsage::Required;
    fs::remove_file(path).unwrap();
    dep
}

fn grant(app: &App, target: &DependencyTarget) {
    let binary = Utf8PathBuf::from_path_buf(std::env::current_exe().unwrap()).unwrap();
    let args = [
        "--ignored",
        "--exact",
        "controlled_cli_fixture",
        "--nocapture",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    app.grant_dependency(target, DependencyGrant::Cli { args }, Some(&binary))
        .unwrap();
}

#[test]
#[ignore = "invoked only as the host's controlled CLI fixture"]
fn controlled_cli_fixture() {
    use std::io::Write;
    // Worktrees are intentionally read-only in the parallel test. Never
    // create files in the source checkout if run directly via --ignored.
    if std::path::Path::new(".git").is_file() {
        println!("managed worktree");
    } else if std::path::Path::new("invocations.txt").is_file() {
        let mut marker = fs::OpenOptions::new()
            .append(true)
            .open("invocations.txt")
            .unwrap();
        marker.write_all(b"1").unwrap();
        let hold = match marker.metadata().unwrap().len() {
            1 => Some("hold-first.fixture"),
            2 => Some("hold-second.fixture"),
            _ => None,
        };
        if let Some(hold) = hold {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while std::path::Path::new(hold).is_file() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing grant replacement"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    if std::path::Path::new("escaped-output.fixture").is_file() {
        // Leave room for libtest's own stdout within the 16 KiB transport cap.
        println!("{}", "<".repeat(16 * 1024 - 512));
    }
    if std::path::Path::new("excess-output.fixture").is_file() {
        println!("{}", "x".repeat(32 * 1024));
    }
    println!("trusted-cli-output </hidden>");
}

fn receipt(app: &App, task: &str, run: &RunState) -> std::path::PathBuf {
    fs::read_dir(app.paths.run_dir(task, &run.id).join(RECEIPT_DIR))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn missing_grant_prevents_run_publication_and_auto_accept_never_confers_authority() {
    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![cli()], false));
    let error = app.run_start(&task, None).unwrap_err();
    let info = gold_band::runtime_error::normalize_runtime_error(&error);
    assert_eq!(info.code_str(), DependencyError::Unauthorized.code());
    assert_eq!(info.params["nodeId"], "verify");
    assert_eq!(info.params["dependencyId"], "lint");
    assert!(provider.calls.lock().unwrap().is_empty());
    assert!(app.run_list(&task).unwrap().is_empty());
}

#[test]
fn review_resume_never_repeats_a_completed_side_effect_in_the_same_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap();
    let marker = root.join("invocations.txt");
    fs::write(&marker, "").unwrap();
    let app = support::app_with_available_claude_provider(
        root,
        Box::new(Provider {
            interrupt_once: true,
            ..Default::default()
        }),
    );
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    let original = fs::read(receipt(&app, &task, &run)).unwrap();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "1");
    let result = app.run_continue(&task, &run.id, None, None);
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "1",
        "resume dispatched a second side effect: {result:?}"
    );
    assert_eq!(fs::read(receipt(&app, &task, &run)).unwrap(), original);
    assert_eq!(
        result.unwrap_err().downcast_ref::<DependencyError>(),
        Some(&DependencyError::Unverified)
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn review_provider_retry_cannot_reuse_output_after_grant_replacement() {
    let (_dir, app, provider) = fixture(true);
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let other = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(Provider::default()),
    );
    let replacement = target.clone();
    *provider.before_retry.lock().unwrap() = Some(Box::new(move || {
        other.revoke_dependency(&replacement).unwrap();
        grant(&other, &replacement);
    }));
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(
        provider.calls.lock().unwrap().len(),
        1,
        "the replacement grant inherited old output"
    );
    assert_eq!(run.status, RunStatus::Paused);
    assert!(
        app.run_events(&task, &run.id)
            .unwrap()
            .unwrap()
            .contains(DependencyError::Changed.code())
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn review_permit_background_agent_cannot_outlive_settings_file() {
    check_agent_removed(true);
}

#[test]
fn review_permit_background_agent_cannot_outlive_agents_key() {
    check_agent_removed(false);
}

fn check_agent_removed(remove_file: bool) {
    let (_dir, mut app, _) = fixture(false);
    let agent = app
        .config
        .agents
        .get_mut(&"claude-acp".parse().unwrap())
        .unwrap();
    agent.adapter.env.insert("FIXTURE".into(), "custom".into());
    let mut settings = app.load_settings().unwrap();
    settings.agents = Some(app.config.agents.clone());
    app.save_settings(&settings).unwrap();
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let background = app.clone_for_background();
    background.check_dependency(&target).unwrap();
    let flow = background.executable_task_workflow(&task).unwrap();
    if remove_file {
        fs::remove_file(app.paths.user_settings_file()).unwrap();
    } else {
        let mut settings = app.load_settings().unwrap();
        settings.agents = None;
        app.save_settings(&settings).unwrap();
    }
    let check = background.check_dependency(&target);
    let snapshot = background.check_workflow_dependencies(&flow);
    app.revoke_dependency(&target).unwrap();
    for result in [check, snapshot] {
        assert_eq!(
            result.unwrap_err().downcast_ref::<DependencyError>(),
            Some(&DependencyError::Unavailable)
        );
    }
}

#[test]
fn review_permit_rechecks_cancellation_after_the_final_authorization() {
    use gold_band::workflow_dependency::runner;
    let (_dir, app, _) = fixture(false);
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let flow = app.executable_task_workflow(&task).unwrap();
    let gold_band::dsl::NodeDsl::Worker(worker) = &flow.nodes[0] else {
        unreachable!()
    };
    let dep = &worker.dependencies[0];
    let pin = runner::fingerprint(&app, &flow, worker, dep).unwrap();
    let cwd = app.paths.runtime_root.join("worktrees/permit-cancel");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(cwd.join(".git"), "fixture").unwrap();
    let polls = std::cell::Cell::new(0);
    let result = runner::invoke(&app, &flow, worker, dep, &cwd, &pin, &|| {
        polls.set(polls.get() + 1);
        if polls.get() == 2 {
            // The last pre-authorization poll is stale. Remove our temporary
            // cwd as a spawn tripwire: attempting to launch now would fail.
            fs::remove_dir_all(&cwd).unwrap();
        }
        polls.get() > 2
    });
    app.revoke_dependency(&target).unwrap();
    assert_eq!(
        result.unwrap_err().downcast_ref::<DependencyError>(),
        Some(&DependencyError::UnknownResult)
    );
    assert!(polls.get() >= 3);
}

#[test]
fn review_batch_replacement_stops_the_next_call_even_if_its_own_grant_is_current() {
    check_sibling_change(DependencyKind::Cli, grant, |control, last, _| {
        grant(control, last)
    });
}

#[test]
fn review_batch_live_mcp_disabled_during_first_cli_stops_second_cli() {
    check_sibling_change(
        DependencyKind::Mcp,
        |app, last| {
            let exe = std::env::current_exe().unwrap();
            app.add_mcp_server(&json!({"fixture":{"command":exe,"args":["--list"]}}).to_string())
                .unwrap();
            app.grant_dependency(
                last,
                DependencyGrant::Mcp {
                    server_id: "fixture".into(),
                    tool: "lookup".into(),
                    arguments: Default::default(),
                },
                None,
            )
            .unwrap();
        },
        |control, _, _| {
            control.toggle_mcp_server("fixture", false).unwrap();
        },
    );
}

#[test]
fn review_batch_live_program_modified_during_first_cli_stops_second_cli() {
    check_sibling_change(
        DependencyKind::Cli,
        |app, last| {
            let path = app.paths.repo_root.join("third.exe");
            fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
            app.grant_dependency(
                last,
                DependencyGrant::Cli {
                    args: vec!["--list".into()],
                },
                Some(&path),
            )
            .unwrap();
        },
        |control, last, _| change_program(control, last, control.paths.repo_root.join("third.exe")),
    );
}

#[test]
fn review_permit_retained_script_change_stops_earlier_sibling() {
    check_sibling_change(
        DependencyKind::Script,
        |app, last| {
            #[cfg(windows)]
            let interpreter = Utf8PathBuf::from(std::env::var("SystemRoot").unwrap())
                .join("System32/cscript.exe");
            #[cfg(unix)]
            let interpreter = Utf8PathBuf::from("/bin/sh");
            app.grant_dependency(
                last,
                DependencyGrant::Script { args: vec![] },
                Some(&interpreter),
            )
            .unwrap();
        },
        |control, last, dep| {
            change_program(
                control,
                last,
                resources::resolve(&control.paths, dep).unwrap(),
            )
        },
    );
}

fn change_program(control: &App, last: &DependencyTarget, path: Utf8PathBuf) {
    let result = fs::write(path, b"changed");
    #[cfg(windows)]
    if let Err(error) = result {
        // A pinned Windows handle prevents the write altogether. Revoke
        // explicitly so the test still verifies the following boundary.
        assert_eq!(error.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
        control.revoke_dependency(last).unwrap();
        return;
    }
    #[cfg(not(windows))]
    let _ = (control, last);
    result.unwrap();
}

fn check_sibling_change(
    kind: DependencyKind,
    setup: impl FnOnce(&App, &DependencyTarget),
    change: impl FnOnce(&App, &DependencyTarget, &WorkflowDependency),
) {
    let (_dir, app, provider) = fixture(false);
    let mut deps = ["lint", "check", "publish"].map(|id| WorkflowDependency {
        id: id.into(),
        ..cli()
    });
    if kind == DependencyKind::Script {
        #[cfg(windows)]
        let (name, content) = ("third.js", "WScript.Echo('ok');");
        #[cfg(unix)]
        let (name, content) = ("third.sh", "printf 'ok'");
        let src = app.paths.repo_root.join(name);
        fs::write(&src, content).unwrap();
        deps[2] = resources::import_file(&app.paths, &src, kind).unwrap();
        deps[2].usage = DependencyUsage::Required;
        fs::remove_file(src).unwrap();
    } else {
        deps[2].kind = kind;
    }
    let third = deps[2].clone();
    let (task, first) = save(&app, workflow(&app, deps.into(), false));
    let second = DependencyTarget {
        dependency_id: "check".into(),
        ..first.clone()
    };
    let last = DependencyTarget {
        dependency_id: third.id.clone(),
        ..first.clone()
    };
    grant(&app, &first);
    grant(&app, &second);
    setup(&app, &last);
    let marker = app.paths.repo_root.join("invocations.txt");
    let hold = app.paths.repo_root.join("hold-first.fixture");
    fs::write(&marker, "").unwrap();
    fs::write(&hold, "").unwrap();
    let control = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(Provider::default()),
    );
    let run = std::thread::scope(|scope| {
        let drive = scope.spawn(|| app.run_start(&task, None).unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while fs::metadata(&marker).unwrap().len() == 0 {
            assert!(
                !drive.is_finished() && std::time::Instant::now() < deadline,
                "first CLI not started"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        change(&control, &last, &third);
        fs::remove_file(&hold).unwrap();
        drive.join().unwrap()
    });
    for target in [&first, &second, &last] {
        app.revoke_dependency(target).unwrap();
    }
    assert_eq!(run.status, RunStatus::Paused);
    assert!(provider.calls.lock().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "1",
        "stale batch ran CLI B"
    );
    let events = app.run_events(&task, &run.id).unwrap().unwrap();
    let expected = if kind == DependencyKind::Mcp {
        DependencyError::Unavailable
    } else {
        DependencyError::Changed
    };
    assert!(events.contains(expected.code()), "{events}");
    assert!(
        events.contains(&format!(r#""dependencyId":"{}""#, third.id)),
        "{events}"
    );
}

#[test]
fn review_batch_escaped_payload_limit_stops_before_the_next_call() {
    let (_dir, app, provider) = fixture(false);
    // Together with the fixture output this fills 96 KiB after hidden escaping,
    // even before the rest of the JSON and the test harness's stdout.
    let dep = WorkflowDependency {
        id: "check".into(),
        purpose: "<".repeat(512),
        ..cli()
    };
    let (task, first) = save(&app, workflow(&app, vec![cli(), dep], false));
    let second = DependencyTarget {
        dependency_id: "check".into(),
        ..first.clone()
    };
    grant(&app, &first);
    grant(&app, &second);
    let marker = app.paths.repo_root.join("invocations.txt");
    fs::write(&marker, "").unwrap();
    fs::write(app.paths.repo_root.join("escaped-output.fixture"), "").unwrap();
    let run = app.run_start(&task, None).unwrap();
    app.revoke_dependency(&first).unwrap();
    app.revoke_dependency(&second).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert!(provider.calls.lock().unwrap().is_empty());
    assert!(
        app.run_events(&task, &run.id)
            .unwrap()
            .unwrap()
            .contains(DependencyError::Limit.code())
    );
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "1",
        "over-budget batch ran CLI B"
    );
    let proof: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt(&app, &task, &run)).unwrap()).unwrap();
    assert_eq!(proof["receipts"].as_array().unwrap().len(), 1);
    assert!(proof["receipts"][0]["outcome"]["invoked"].is_object());
}

#[test]
fn review_batch_reserves_the_empty_result_field_before_launch() {
    let (_dir, app, provider) = fixture(false);
    let mut deps = vec![cli()];
    deps.extend((0..16).map(|index| WorkflowDependency {
        id: format!("optional-{index}"),
        purpose: if index == 15 {
            "x".into()
        } else {
            "<".repeat(1024)
        },
        usage: DependencyUsage::Optional,
        ..cli()
    }));
    // Fit the declarations exactly. Even a successful, silent CLI cannot fit
    // the additional `,"result":""` required by the host delivery protocol.
    let mut declarations = serde_json::to_value(&deps).unwrap();
    for item in declarations.as_array_mut().unwrap() {
        item["status"] = if item["usage"] == "required" {
            json!("available")
        } else {
            json!("external")
        };
    }
    let room = 96 * 1024 - declarations.to_string().replace('<', "\\u003c").len();
    let padding = &mut deps.last_mut().unwrap().purpose;
    padding.push_str(&"<".repeat(room / 6));
    padding.push_str(&"x".repeat(room % 6));
    let (task, first) = save(&app, workflow(&app, deps, false));
    grant(&app, &first);
    let marker = app.paths.repo_root.join("invocations.txt");
    fs::write(&marker, "").unwrap();
    let run = app.run_start(&task, None).unwrap();
    app.revoke_dependency(&first).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert!(provider.calls.lock().unwrap().is_empty());
    assert!(
        app.run_events(&task, &run.id)
            .unwrap()
            .unwrap()
            .contains(DependencyError::Limit.code())
    );
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "",
        "no room for a result field"
    );
}

#[test]
fn review_final_delivery_rechecks_earlier_grants_after_the_last_call() {
    let (_dir, app, provider) = fixture(false);
    let mut second = cli();
    second.id = "check".into();
    let (task, first) = save(&app, workflow(&app, vec![cli(), second], false));
    let last = DependencyTarget {
        dependency_id: "check".into(),
        ..first.clone()
    };
    grant(&app, &first);
    grant(&app, &last);
    let marker = app.paths.repo_root.join("invocations.txt");
    let hold = app.paths.repo_root.join("hold-second.fixture");
    fs::write(&marker, "").unwrap();
    fs::write(&hold, "").unwrap();
    let control = support::app_with_available_claude_provider(
        app.paths.repo_root.clone(),
        Box::new(Provider::default()),
    );
    let run = std::thread::scope(|scope| {
        let drive = scope.spawn(|| app.run_start(&task, None).unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while fs::metadata(&marker).unwrap().len() < 2 {
            assert!(
                !drive.is_finished() && std::time::Instant::now() < deadline,
                "second CLI not started"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        control.revoke_dependency(&first).unwrap();
        grant(&control, &first);
        fs::remove_file(&hold).unwrap();
        drive.join().unwrap()
    });
    assert_eq!(fs::read_to_string(marker).unwrap(), "11");
    assert!(
        provider.calls.lock().unwrap().is_empty(),
        "stale output was sent to the provider"
    );
    assert_eq!(run.status, RunStatus::Paused);
    assert!(
        app.run_events(&task, &run.id)
            .unwrap()
            .unwrap()
            .contains(DependencyError::Changed.code())
    );
    app.revoke_dependency(&first).unwrap();
    app.revoke_dependency(&last).unwrap();
}

#[test]
fn review_retry_reprojects_optional_material_without_stale_paths() {
    let (_dir, app, provider) = fixture(true);
    let mut dep = document(&app);
    dep.usage = DependencyUsage::Optional;
    let path = resources::resolve(&app.paths, &dep).unwrap();
    let filename = path.file_name().unwrap().to_owned();
    *provider.before_retry.lock().unwrap() = Some(Box::new(move || fs::remove_file(path).unwrap()));
    let (task, _) = save(&app, workflow(&app, vec![dep], false));
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains(&filename));
    assert!(!calls[1].contains(&filename));
    assert!(calls[1].contains(r#""status":"unavailable""#));
}

#[test]
fn review_desktop_resume_rejection_preserves_explicit_attempt_retry() {
    use gold_band::app::intervention::InterventionLocator;
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let app = support::app_with_available_claude_provider(
        root,
        Box::new(Provider {
            pause_once: true,
            ..Default::default()
        }),
    )
    .with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if matches!(
            event,
            gold_band::app::RuntimeLifecycleEvent::RunCompleted { .. }
        ) {
            let _ = done_tx.send(());
        }
    }));
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    write_json(&app.paths.task_dir(&task).join("authoring/conversation.json"),&json!({
        "version":VERSION,"source":"desktop","runMode":"workflow","titleAutoGenerated":false,"createdAt":"0Z"
    })).unwrap();
    grant(&app, &target);
    let paused = app.run_start(&task, None).unwrap();
    assert_eq!(
        paused.pause_reason,
        Some(gold_band::domain::PauseReason::RuntimeAbnormal)
    );
    let offer = app
        .inspect_runtime_resume(InterventionLocator {
            project_id: app.paths.project_id.clone(),
            task_id: task.clone(),
            run_id: paused.id.clone(),
            round_id: "round-001".into(),
            node_id: "verify".into(),
            attempt_id: "attempt-001".into(),
            outer_node_id: None,
            outer_attempt_id: None,
        })
        .unwrap()
        .offer;
    let result = app.execute_runtime_resume(offer, Default::default());
    let after = app.run_status(&task, &paused.id).unwrap();
    assert_eq!(
        after.execution.revision, paused.execution.revision,
        "resume was committed before gate validation"
    );
    assert_eq!(after.pause_reason, paused.pause_reason);
    let error = result.err().expect("resume must reject before commit");
    assert_eq!(
        error.details.get("causeCode").map(String::as_str),
        Some(DependencyError::Unverified.code())
    );
    let accepted = app
        .retry_current_node(&task, &paused.id, "round-001", "verify", "attempt-001")
        .unwrap();
    assert_eq!(accepted.run.current_attempt.as_deref(), Some("attempt-002"));
    done_rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .unwrap();
    assert_eq!(
        app.run_status(&task, &paused.id).unwrap().outcome,
        Some(RunOutcome::Success)
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn review_composer_check_is_metadata_only_but_snapshot_checks_bytes() {
    let (_dir, app, provider) = fixture(false);
    let dep = document(&app);
    let path = resources::resolve(&app.paths, &dep).unwrap();
    let (task, _) = save(&app, workflow(&app, vec![dep], false));
    let exec = app.executable_task_workflow(&task).unwrap();
    let size = fs::metadata(&path).unwrap().len() as usize;
    fs::write(path, vec![b'X'; size]).unwrap();
    assert!(
        app.check_workflow_dependencies(&exec).is_ok(),
        "composer hashed file content"
    );
    assert!(app.run_start(&task, None).is_err());
    assert!(provider.calls.lock().unwrap().is_empty());
}

#[test]
fn review_snapshot_limits_unique_approved_bytes_before_dispatch() {
    let (_dir, app, provider) = fixture(false);
    let mut deps = Vec::new();
    for i in 0..3 {
        // Different versions of one file share its ID; this case needs three distinct assets.
        let file = app.paths.repo_root.join(format!("large-{i}.md"));
        fs::write(&file, vec![b'a' + i; 3 * 1024 * 1024]).unwrap();
        let mut dep = resources::import_file(&app.paths, &file, DependencyKind::Document).unwrap();
        dep.usage = DependencyUsage::Required;
        deps.push(dep);
    }
    let (task, _) = save(&app, workflow(&app, deps, false));
    let result = app.run_start(&task, None);
    assert!(
        provider.calls.lock().unwrap().is_empty(),
        "over-budget snapshot reached provider"
    );
    assert_eq!(
        result.unwrap_err().downcast_ref::<DependencyError>(),
        Some(&DependencyError::Limit)
    );
}

#[test]
fn review_shared_material_counts_once_and_unique_asset_count_is_bounded() {
    let (_dir, app, _) = fixture(false);
    let mut reference = document(&app);
    reference.usage = DependencyUsage::Optional;
    let mut flow = workflow(&app, vec![reference.clone()], false);
    let seed = flow.nodes[0].clone();
    for i in 1..5 {
        let mut node = seed.clone();
        let gold_band::dsl::NodeDsl::Worker(worker) = &mut node else {
            panic!()
        };
        worker.id = format!("part-{i}");
        flow.nodes.push(node);
    }
    for (i, node) in flow.nodes.iter_mut().enumerate() {
        let gold_band::dsl::NodeDsl::Worker(worker) = node else {
            panic!()
        };
        worker.dependencies = (0..64)
            .map(|j| {
                let mut dep = reference.clone();
                dep.id = format!("resource-{}", i.min(3) * 64 + j);
                dep
            })
            .collect();
    }
    // 320 references, but only 256 distinct optional assets. Missing optional
    // resources are harmless and should not consume a second identity slot.
    app.check_workflow_dependencies(&flow).unwrap();
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut flow.nodes[4] else {
        panic!()
    };
    worker.dependencies[0] = reference;
    let error = app.check_workflow_dependencies(&flow).unwrap_err();
    assert_eq!(
        error.downcast_ref::<DependencyError>(),
        Some(&DependencyError::Limit)
    );
}

#[test]
fn provider_retries_do_not_repeat_calls_and_each_new_run_gets_fresh_evidence() {
    let (_dir, app, provider) = fixture(true);
    fs::write(app.paths.repo_root.join("invocations.txt"), "").unwrap();
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    let marker = app.paths.repo_root.join("invocations.txt");
    assert_eq!(fs::read_to_string(&marker).unwrap(), "1");
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|prompt| prompt.contains("trusted-cli-output")
                && !prompt.contains("trusted-cli-output </hidden>"))
    );
    drop(calls);
    let evidence = fs::read_to_string(receipt(&app, &task, &run)).unwrap();
    assert!(!evidence.contains("trusted-cli-output"));
    let second = app.run_start(&task, None).unwrap();
    assert_eq!(second.outcome, Some(RunOutcome::Success));
    assert_eq!(fs::read_to_string(marker).unwrap(), "11");
    assert_ne!(
        evidence,
        fs::read_to_string(receipt(&app, &task, &second)).unwrap()
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn failure_edge_creates_a_new_attempt_and_calls_again_instead_of_reusing_a_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap();
    let marker = root.join("invocations.txt");
    fs::write(&marker, "").unwrap();
    let app = support::app_with_available_claude_provider(
        root,
        Box::new(Provider {
            fail_once: true,
            ..Default::default()
        }),
    );
    let mut flow = workflow(&app, vec![cli()], false);
    flow.edges.push(
        serde_json::from_value(json!({"from":"verify","to":"verify","on":"failure"})).unwrap(),
    );
    let (task, target) = save(&app, flow);
    grant(&app, &target);
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    assert_eq!(run.current_attempt.as_deref(), Some("attempt-002"));
    assert_eq!(fs::read_to_string(marker).unwrap(), "11");
    assert_eq!(
        fs::read_dir(app.paths.run_dir(&task, &run.id).join(RECEIPT_DIR))
            .unwrap()
            .count(),
        2
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn manual_success_rejects_forged_missing_and_cross_run_receipts_without_consuming_review() {
    let (_dir, app, _provider) = fixture(false);
    let (task, target) = save(&app, workflow(&app, vec![cli()], true));
    grant(&app, &target);
    let first = app.run_start(&task, None).unwrap();
    let submit = |run: &RunState| {
        app.submit_manual_check(
            &task,
            &run.id,
            "round-001",
            "verify",
            "attempt-001",
            NodeOutcome::Success,
        )
    };
    assert_eq!(first.status, RunStatus::Paused);
    assert_eq!(submit(&first).unwrap().outcome, Some(RunOutcome::Success));
    let second = app.run_start(&task, None).unwrap();
    let file = receipt(&app, &task, &second);
    let original = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();
    assert!(submit(&second).is_err());
    fs::copy(receipt(&app, &task, &first), &file).unwrap();
    assert!(submit(&second).is_err());
    let mut forged: serde_json::Value = serde_json::from_slice(&original).unwrap();
    forged["receipts"][0]["callId"] = json!(uuid::Uuid::new_v4().to_string());
    fs::write(&file, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert!(submit(&second).is_err());
    fs::write(&file, original).unwrap();
    let node_path = app
        .paths
        .node_file(&task, &second.id, "round-001", "verify", "attempt-001");
    let mut node: NodeState = read_json(&node_path).unwrap();
    let generation = node.runtime_execution_id.replace("stale".into());
    write_json(&node_path, &node).unwrap();
    assert!(submit(&second).is_err());
    node.runtime_execution_id = generation;
    write_json(&node_path, &node).unwrap();
    assert_eq!(submit(&second).unwrap().outcome, Some(RunOutcome::Success));
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn material_is_resolved_only_for_its_worker_and_optional_cli_is_never_run() {
    let (_dir, app, provider) = fixture(false);
    let dep = document(&app);
    let location = resources::resolve(&app.paths, &dep).unwrap();
    let mut optional = cli();
    optional.usage = DependencyUsage::Optional;
    let script_path = app.paths.repo_root.join("reference.py");
    fs::write(&script_path, "print('NOT_DELIVERED')").unwrap();
    let script = resources::import_file(&app.paths, &script_path, DependencyKind::Script).unwrap();
    fs::remove_file(script_path).unwrap();
    let script_location = resources::resolve(&app.paths, &script).unwrap();
    let mut flow = workflow(&app, vec![dep.clone(), optional, script], false);
    let mut after = flow.nodes[0].clone();
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut after else {
        unreachable!()
    };
    worker.id = "after".into();
    worker.goal = Some("Continue".into());
    worker.dependencies.clear();
    flow.nodes.push(after);
    flow.edges[0].to = "after".into();
    flow.edges
        .push(serde_json::from_value(json!({"from":"after","to":"$end","on":"success"})).unwrap());
    let (task, _) = save(&app, flow);
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains(location.file_name().unwrap()));
    assert!(calls[0].contains("Validate sources"));
    assert!(calls[0].contains(r#""status":"external""#));
    assert!(calls[0].contains(r#""status":"unsupported""#));
    assert!(!calls[0].contains(script_location.file_name().unwrap()));
    assert!(!calls[0].contains("NOT_DELIVERED"));
    assert!(!calls[0].contains("PRIVATE_BODY_DO_NOT_INLINE"));
    assert!(!calls[1].contains(location.file_name().unwrap()));
    drop(calls);
    fs::write(location, "changed").unwrap();
    assert!(app.run_start(&task, None).is_err());
    assert_eq!(provider.calls.lock().unwrap().len(), 2);
}

#[test]
fn hot_edit_cannot_remove_the_active_gate_or_publish_unavailable_requirements() {
    use gold_band::execution_plan::{
        ExecutionPlanSaveCommand, ExecutionPlanTarget, WorkflowAuthoringDraft,
        error::CURRENT_NODE_IDENTITY_CHANGED,
    };
    let (_dir, app, _provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![document(&app)], true));
    let run = app.run_start(&task, None).unwrap();
    let view = app
        .get_conversation_execution_plan(
            &app.paths.project_id,
            &task,
            run.task_uuid.as_deref().unwrap(),
            &run.id,
        )
        .unwrap();
    let mut flow = view.next_workflow.unwrap();
    let gold_band::dsl::NodeDsl::Worker(worker) = &mut flow.nodes[0] else {
        panic!()
    };
    worker.dependencies.clear();
    let mut command = ExecutionPlanSaveCommand {
        project_id: view.project_id,
        task_id: view.task_id,
        task_uuid: view.task_uuid,
        run_id: view.run_id,
        operation_id: None,
        target: ExecutionPlanTarget::Current,
        expected_plan_revision: view.plan_revision,
        expected_authoring_revision: view.authoring_revision,
        expected_run_status: view.run_status,
        expected_current_round: view.current_round,
        expected_current_node: view.current_node,
        expected_current_attempt: view.current_attempt,
        workflow: Some(WorkflowAuthoringDraft {
            workflow: flow,
            model_bindings: view.next_model_bindings,
        }),
        auto_config: None,
    };
    assert_eq!(
        app.save_conversation_execution_plan(&command)
            .unwrap_err()
            .code(),
        CURRENT_NODE_IDENTITY_CHANGED
    );
    let gold_band::dsl::NodeDsl::Worker(worker) =
        &mut command.workflow.as_mut().unwrap().workflow.nodes[0]
    else {
        panic!()
    };
    worker.dependencies.push(cli());
    let preflight = app
        .preflight_conversation_execution_plan_save(&command)
        .unwrap();
    assert!(
        preflight
            .blocking
            .iter()
            .any(|err| err.code() == DependencyError::Unauthorized.code())
    );
}

#[test]
fn unknown_result_blocks_automatic_and_explicit_replay() {
    let (_dir, app, provider) = fixture(false);
    let marker = app.paths.repo_root.join("invocations.txt");
    fs::write(&marker, "").unwrap();
    fs::write(app.paths.repo_root.join("excess-output.fixture"), "").unwrap();
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(
        run.pause_reason,
        Some(gold_band::domain::PauseReason::ErrorBlocked)
    );
    let evidence: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt(&app, &task, &run)).unwrap()).unwrap();
    assert_eq!(evidence["receipts"][0]["outcome"], "unknown");
    let error = app.run_continue(&task, &run.id, None, None).unwrap_err();
    assert_eq!(
        error.downcast_ref::<DependencyError>(),
        Some(&DependencyError::UnknownResult)
    );
    assert!(
        app.retry_current_node(&task, &run.id, "round-001", "verify", "attempt-001")
            .is_err()
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "1");
    assert!(provider.calls.lock().unwrap().is_empty());
    app.revoke_dependency(&target).unwrap();
}

#[path = "support/forge_dependency_resume.rs"]
mod forge_dependency_resume;

#[test]
fn forge_dependency_resume_missing_manifest_after_review_does_not_upgrade_the_dispatch_lock() {
    use gold_band::app::RuntimeLifecycleEvent;
    use std::{sync::mpsc, time::Duration};

    let (_dir, app, provider) = fixture(false);
    let (task, _) = save(&app, workflow(&app, vec![document(&app)], true));
    let review = app.run_start(&task, None).unwrap();
    let manifest = app.paths.execution_plan_manifest_file(&task, &review.id);
    let run_file = app.paths.run_file(&task, &review.id);
    let (removed, observed) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let path = manifest.clone();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if matches!(event, RuntimeLifecycleEvent::NodeCompleted { .. }) {
            fs::rename(&path, path.with_extension("saved")).unwrap();
            removed.send(()).unwrap();
        }
    }));
    let handle = std::thread::spawn(move || {
        let outcome = app.submit_manual_check(
            &task,
            &review.id,
            "round-001",
            "verify",
            "attempt-001",
            NodeOutcome::Success,
        );
        done.send(outcome).unwrap();
    });
    let timeout = Duration::from_secs(10);
    observed.recv_timeout(timeout).unwrap();
    let outcome = result.recv_timeout(timeout);
    let run: RunState = read_json(&run_file).unwrap();
    assert_eq!(
        run.status,
        RunStatus::Paused,
        "dispatch after removal: {outcome:?}"
    );
    let error = outcome.unwrap().unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<gold_band::execution_plan::ExecutionPlanError>()
            .unwrap()
            .code,
        gold_band::execution_plan::error::NOT_FOUND,
    );
    assert!(!manifest.exists());
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
    handle.join().unwrap();
}

#[test]
fn recovering_a_committed_worker_advances_without_running_the_cli_twice() {
    let (_dir, app, provider) = fixture(false);
    let marker = app.paths.repo_root.join("invocations.txt");
    fs::write(&marker, "").unwrap();
    let (task, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let reopen = || {
        support::app_with_available_claude_provider(
            marker.parent().unwrap().to_owned(),
            Box::new(provider.clone()),
        )
    };
    let stop = reopen();
    let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
        if let gold_band::app::RuntimeLifecycleEvent::NodeCompleted {
            task_id, run_id, ..
        } = event
        {
            stop.run_pause(
                &task_id,
                &run_id,
                gold_band::domain::PauseReason::ProcessInterrupted,
            )
            .unwrap();
        }
    }));
    let _ = app.run_start(&task, None);
    let resumed = reopen();
    assert_eq!(
        resumed.run_status(&task, "run-001").unwrap().status,
        RunStatus::Paused
    );
    let done = resumed.run_continue(&task, "run-001", None, None).unwrap();
    assert_eq!(done.outcome, Some(RunOutcome::Success));
    assert_eq!(fs::read_to_string(marker).unwrap(), "1");
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
    app.revoke_dependency(&target).unwrap();
}

fn init_git(app: &App) {
    let repo = &app.paths.repo_root;
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=NUL",
            "commit",
            "--allow-empty",
            "-qm",
            "baseline",
        ],
    ] {
        let result = gold_band::git::GitCommandRunner::default()
            .run(repo, &args)
            .unwrap();
        assert!(result.success, "{}", result.stderr);
    }
    let home = app.paths.user_gold_band_root.strip_prefix(repo).unwrap();
    gold_band::git::GitRepositoryService::default()
        .ensure_local_exclude(repo, &format!("/{}/", home.as_str().replace('\\', "/")))
        .unwrap();
}

#[test]
fn dynamic_goal_is_projected_without_losing_or_exporting_the_grant() {
    let (_dir, app, provider) = fixture(false);
    init_git(&app);
    let (child, target) = save(&app, workflow(&app, vec![cli()], false));
    grant(&app, &target);
    let workflow_id = app.executable_task_workflow(&child).unwrap().id;
    *provider.dynamic_child.lock().unwrap() = Some(workflow_id.clone());
    let flow = serde_json::from_value(json!({
        "version":VERSION,"id":"dynamic-flow","entry":"router","control":{"max_attempts":1,"max_rounds":1},
        "nodes":[{"id":"router","type":"ai-dynamic","agentStrategy":{"mode":"fixed","provider":"claude-acp","model":"deepseek"},
            "control":{"maxDynamicNodes":10,"maxFanout":2,"maxDepth":4,"maxParallel":2,"maxGroupDepth":2,"maxWorkflowInvocations":2,"allowNestedDynamic":false},
            "allowedWorkflows":[{"workflowId":workflow_id}]}],
        "edges":[{"from":"router","to":"$end","on":"success"}]
    })).unwrap();
    let task = app
        .create_task_from_requirement(CreateTaskInput {
            title: None,
            description: None,
            requirement_file_name: None,
            requirement_content: "route".into(),
            workflow: flow,
            workflow_template_id: None,
            origin: None,
        })
        .unwrap()
        .task
        .id;
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{run:?}");
    let prompts = provider.calls.lock().unwrap();
    assert_eq!(
        prompts
            .iter()
            .filter(
                |p| p.contains("trusted-cli-output") && p.contains("Run dynamically assigned task")
            )
            .count(),
        1
    );
    drop(prompts);
    let projected =
        gold_band::execution_plan::load_workflow_projection(&app.paths, &task, "run-002").unwrap();
    assert!(
        app.check_workflow_dependencies(&projected).is_err(),
        "a copied child workflow must not inherit the run-scoped grant"
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn parallel_branch_uses_parent_authority_and_siblings_do_not_share_delivery() {
    let (_dir, app, provider) = fixture(false);
    init_git(&app);
    let dep = document(&app);
    let path = resources::resolve(&app.paths, &dep).unwrap();
    let profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .next()
        .unwrap()
        .id;
    let flow = serde_json::from_value(json!({
        "id":"parallel","entry":"group","version":VERSION,"control":{"max_attempts":1},
        "nodes":[
            {"type":"parallel-group","id":"group","maxParallel":2,"branches":[{"id":"left","stages":["verify"]},{"id":"right","stages":["read"]}]},
            {"type":"worker","id":"verify","profile":profile,"provider":"claude-acp","dependencies":[cli()]},
            {"type":"worker","id":"read","profile":profile,"provider":"claude-acp","dependencies":[dep]},
            {"type":"worker","id":"report","profile":profile,"provider":"claude-acp"}],
        "edges":[{"from":"group","to":"report","on":"success"},{"from":"report","to":"$end","on":"success"}]
    })).unwrap();
    let (task, target) = save(&app, flow);
    grant(&app, &target);
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{run:?}");
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls
            .iter()
            .filter(|s| s.contains("trusted-cli-output") && s.contains("managed worktree"))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|s| s.contains(path.file_name().unwrap()))
            .count(),
        1
    );
    assert!(
        calls
            .iter()
            .all(|s| !s.contains("trusted-cli-output") || !s.contains(path.file_name().unwrap()))
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn required_cli_cannot_advance_on_success_without_a_host_receipt() {
    let workflow = validate_workflow(
        serde_json::from_value(json!({
            "version":VERSION, "id":"checked", "entry":"verify", "control":{"max_attempts":1},
            "nodes":[{"id":"verify", "type":"worker", "provider":"claude-acp",
                "dependencies":[{"id":"lint", "kind":"cli", "name":"lint",
                    "usage":"required", "purpose":"Check sources"}]}],
            "edges":[{"from":"verify", "to":"$end", "on":"success"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let run: RunState = serde_json::from_value(json!({
        "version":VERSION, "id":"run-001", "task_id":"task-001", "status":"running",
        "started_at":"0Z", "updated_at":"0Z", "workflow_snapshot":"workflow.snapshot.json",
        "current_round":"round-001", "current_node":"verify", "current_attempt":"attempt-001"
    }))
    .unwrap();
    let round: RoundState = serde_json::from_value(json!({
        "version":VERSION, "id":"round-001", "run_id":run.id, "index":1,
        "status":"running", "trigger":"initial", "started_at":"0Z"
    }))
    .unwrap();
    let node: NodeState = serde_json::from_value(json!({
        "version":VERSION, "node_id":"verify", "node_type":"worker", "run_id":run.id,
        "round_id":round.id, "attempt_id":"attempt-001", "status":"completed",
        "outcome":"success", "started_at":"0Z", "finished_at":"1Z",
        "resolved_config":ResolvedConfig::default()
    }))
    .unwrap();
    let decision = decide_next_step(&workflow, &run, &round, &node);
    assert!(
        matches!(decision, ControlDecision::CompleteRun(RunOutcome::Failure)),
        "missing trusted invocation should fail closed, got {decision:?}"
    );
}

#[test]
fn required_document_removed_during_first_cli_stops_second() {
    check_required_document(true);
}

#[test]
fn required_document_changed_during_first_cli_stops_second() {
    check_required_document(false);
}

fn check_required_document(remove: bool) {
    let (_dir, app, provider) = fixture(false);
    assert!(
        app.paths
            .user_gold_band_root
            .starts_with(&app.paths.repo_root),
        "fixture must use its own temporary home"
    );
    let doc = document(&app);
    let path = resources::resolve(&app.paths, &doc).unwrap();
    let size = fs::metadata(&path).unwrap().len() as usize;
    let second = WorkflowDependency {
        id: "check".into(),
        ..cli()
    };
    let (task, first) = save(
        &app,
        workflow(&app, vec![doc.clone(), cli(), second], false),
    );
    let last = DependencyTarget {
        dependency_id: "check".into(),
        ..first.clone()
    };
    grant(&app, &first);
    grant(&app, &last);
    let marker = app.paths.repo_root.join("invocations.txt");
    let hold = app.paths.repo_root.join("hold-first.fixture");
    fs::write(&marker, "").unwrap();
    fs::write(&hold, "").unwrap();
    let (mutation, run) = std::thread::scope(|scope| {
        let drive = scope.spawn(|| app.run_start(&task, None).unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while fs::metadata(&marker).unwrap().len() == 0 {
            assert!(
                !drive.is_finished() && std::time::Instant::now() < deadline,
                "first CLI not started"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mutation = if remove {
            fs::remove_file(&path)
        } else {
            fs::write(&path, vec![b'X'; size])
        };
        fs::remove_file(&hold).unwrap();
        (mutation, drive.join().unwrap())
    });
    app.revoke_dependency(&first).unwrap();
    app.revoke_dependency(&last).unwrap();
    #[cfg(windows)]
    if let Err(error) = &mutation {
        assert_eq!(
            error.raw_os_error(),
            Some(32),
            "expected a live sharing pin"
        );
        resources::resolve(&app.paths, &doc).unwrap();
        assert_eq!(fs::read_to_string(marker).unwrap(), "11");
        assert_eq!(run.outcome, Some(RunOutcome::Success));
        return;
    }
    mutation.expect("document mutation did not occur; not evidence of stale dispatch");
    let expected = if remove {
        DependencyError::Unavailable
    } else {
        DependencyError::Changed
    };
    assert_eq!(
        resources::resolve(&app.paths, &doc)
            .unwrap_err()
            .downcast_ref::<DependencyError>(),
        Some(&expected)
    );
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "1",
        "CLI B ran after a required document became invalid (remove={remove}, status={:?})",
        run.status
    );
    assert_eq!(run.status, RunStatus::Paused);
    assert!(provider.calls.lock().unwrap().is_empty());
    let events = app.run_events(&task, &run.id).unwrap().unwrap();
    assert!(events.contains(expected.code()), "{events}");
    assert!(
        events.contains(&format!(r#""dependencyId":"{}""#, doc.id)),
        "{events}"
    );
}

/// A worker whose required MCP is executed by the host must not drop the user's
/// other enabled servers. Only the server the host actually took over is withheld.
#[test]
fn host_managed_mcp_keeps_the_other_enabled_servers_available_to_the_agent() {
    let (_dir, app, provider) = fixture(false);
    let (task, target) = save(&app, workflow(&app, vec![mcp_dep()], false));
    let marker = mcp_fixture::install(&app, mcp_fixture::CallReply::Empty, "empty");
    // Give the host-executed server a display name that differs from its stable id. The
    // agent's ACP list carries that display name, so withholding must match on `id`.
    let mut settings = app.load_settings().unwrap();
    settings
        .context_servers
        .as_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s.id == "fixture")
        .unwrap()
        .name = "Friendly Fixture".to_string();
    app.save_settings(&settings).unwrap();
    app.add_mcp_server(
        &json!({"other-tool":{"command":"other-binary","args":["--serve"]}}).to_string(),
    )
    .unwrap();
    let servers = gold_band::mcp::McpManager::new(app.paths.user_settings_file())
        .enabled_servers()
        .unwrap();
    let other_id = servers
        .iter()
        .find(|s| s.name == "other-tool" || s.id == "other-tool")
        .map(|s| s.id.clone())
        .expect("the unrelated server is enabled");
    app.grant_dependency(&target, mcp_grant("empty"), None)
        .unwrap();
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{run:?}");
    assert_eq!(
        mcp_fixture::calls(&marker),
        1,
        "the host did not invoke its own server"
    );
    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 1);
    // Resolve the ACP `name` the same way the manager projects a managed/non-managed server.
    // Copy the names so the lock guard is released before the run is torn down.
    let names: Vec<String> = invocations[0]
        .mcp_servers
        .iter()
        .filter_map(|server| server["name"].as_str().map(str::to_owned))
        .collect();
    drop(invocations);
    assert!(
        !names
            .iter()
            .any(|name| name == "fixture" || name == "Friendly Fixture"),
        "the host-managed server leaked into the agent's MCP list: {names:?}"
    );
    assert!(
        names
            .iter()
            .any(|name| name == &other_id || name == "other-tool"),
        "an unrelated enabled server was dropped from the agent's MCP list: {names:?}"
    );
    app.revoke_dependency(&target).unwrap();
}

fn mcp_grant(key: &str) -> DependencyGrant {
    DependencyGrant::Mcp {
        server_id: "fixture".into(),
        tool: "lookup".into(),
        arguments: serde_json::from_value(json!({ "key": key })).unwrap(),
    }
}

/// An explicit, legal `content: []` MCP success settles like any other call:
/// one tools/call, the run advances, and the settled empty receipt carries the
/// digest. A frame with no payload field at all must stay unknown.
#[test]
fn legal_empty_mcp_result_settles_a_run_and_allows_resume() {
    let (_dir, app, provider) = fixture(false);
    let (task, target) = save(&app, workflow(&app, vec![mcp_dep()], false));
    let marker = mcp_fixture::install(&app, mcp_fixture::CallReply::Empty, "empty");
    app.grant_dependency(&target, mcp_grant("empty"), None)
        .unwrap();
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success), "{run:?}");
    // Exactly one tools/call: the transport settled the receipt in one call.
    assert_eq!(
        mcp_fixture::calls(&marker),
        1,
        "empty receipt did not settle with exactly one call"
    );
    // Exactly one provider dispatch received the settled empty receipt. The
    // delivery embeds the receipt as a JSON string, so the array appears escaped.
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].contains(r#"\"content\":[]"#),
        "prompt missing the settled empty receipt: {}",
        calls[0]
    );
    drop(calls);
    let proof: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt(&app, &task, &run)).unwrap()).unwrap();
    assert!(
        proof["receipts"][0]["outcome"]["invoked"]["result_digest"]
            .as_str()
            .is_some_and(|digest| digest.len() == 64),
        "settled empty receipt: {}",
        proof
    );
    app.revoke_dependency(&target).unwrap();
}

#[test]
fn legal_empty_mcp_receipt_survives_resume_without_a_second_call() {
    let (_dir, app, provider) = fixture(false);
    let (task, target) = save(&app, workflow(&app, vec![mcp_dep()], true));
    let app = forge_dependency_resume::pause_at_completion(app, &provider);
    let marker = mcp_fixture::install(&app, mcp_fixture::CallReply::Empty, "empty");
    app.grant_dependency(&target, mcp_grant("empty"), None)
        .unwrap();
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(mcp_fixture::calls(&marker), 1);
    // Recover a committed node outcome, not transient output from an interrupted provider.
    app.submit_manual_check(
        &task,
        &run.id,
        "round-001",
        "verify",
        "attempt-001",
        NodeOutcome::Success,
    )
    .unwrap();
    let paused = app.run_status(&task, &run.id).unwrap();
    assert_eq!(
        paused.pause_reason,
        Some(gold_band::domain::PauseReason::ProcessInterrupted)
    );
    let proof = fs::read(receipt(&app, &task, &paused)).unwrap();
    let resumed = app.run_continue(&task, &run.id, None, None).unwrap();
    assert_eq!(fs::read(receipt(&app, &task, &resumed)).unwrap(), proof);
    assert_eq!(resumed.outcome, Some(RunOutcome::Success));
    assert_eq!(
        mcp_fixture::calls(&marker),
        1,
        "resume repeated the settled empty-receipt call"
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
    app.revoke_dependency(&target).unwrap();
}

/// A reply that parses but carries no payload field must keep the outcome
/// unknown so neither automatic nor explicit replay inherits it.
#[test]
fn missing_mcp_payload_stays_unknown_and_blocks_replay() {
    let (_dir, app, provider) = fixture(false);
    let (task, target) = save(&app, workflow(&app, vec![mcp_dep()], false));
    let marker = mcp_fixture::install(&app, mcp_fixture::CallReply::Missing, "missing");
    app.grant_dependency(&target, mcp_grant("missing"), None)
        .unwrap();
    let run = app.run_start(&task, None).unwrap();
    assert_eq!(
        run.pause_reason,
        Some(gold_band::domain::PauseReason::ErrorBlocked)
    );
    assert_eq!(mcp_fixture::calls(&marker), 1);
    let evidence: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt(&app, &task, &run)).unwrap()).unwrap();
    assert_eq!(evidence["receipts"][0]["outcome"], "unknown");
    let error = app.run_continue(&task, &run.id, None, None).unwrap_err();
    assert_eq!(
        error.downcast_ref::<DependencyError>(),
        Some(&DependencyError::UnknownResult)
    );
    assert!(
        app.retry_current_node(&task, &run.id, "round-001", "verify", "attempt-001")
            .is_err()
    );
    assert_eq!(
        mcp_fixture::calls(&marker),
        1,
        "unknown outcome replayed the side effect"
    );
    assert!(provider.calls.lock().unwrap().is_empty());
    app.revoke_dependency(&target).unwrap();
}
