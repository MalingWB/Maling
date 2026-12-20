use camino::Utf8Path;
use camino::Utf8PathBuf;
use gold_band::app::App;
use gold_band::dsl::WorkflowDsl;
use gold_band::{
    config::ProviderDiagnosticSnapshot,
    dsl::{NodeDsl, WorkerNode},
    workflow_dependency::{
        DependencyError, DependencyKind, DependencyUsage, WorkflowDependency, resources,
        runner::{self, DependencyGrant, DependencyTarget},
    },
    workflow_model_binding::{WorkerModelBinding, WorkflowModelBindings, validate_and_inject},
};
use serde_json::json;
use std::{collections::BTreeMap, fs, sync::Arc};

#[path = "support/mcp_fixture.rs"]
mod mcp_fixture;
use mcp_fixture::CallReply;

fn app() -> (tempfile::TempDir, App) {
    let temp = tempfile::tempdir().unwrap();
    let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap())
        .with_provider_diagnostics_source(Arc::new(|| {
            Ok(BTreeMap::from([(
                "claude-acp".into(),
                ProviderDiagnosticSnapshot {
                    config_fingerprint: None,
                    available: true,
                    error: None,
                    checked_at: "2026-08-14T00:00:00Z".into(),
                    capabilities: None,
                },
            )]))
        }));
    (temp, app)
}

fn external(kind: DependencyKind) -> WorkflowDependency {
    WorkflowDependency {
        id: "lint".into(),
        name: "lint".into(),
        purpose: "validate".into(),
        kind,
        usage: DependencyUsage::Required,
        digest: None,
    }
}

fn save(app: &App, dep: WorkflowDependency) -> (DependencyTarget, WorkflowDsl) {
    save_named(app, dep, "Runner")
}

fn save_named(
    app: &App,
    mut dep: WorkflowDependency,
    name: &str,
) -> (DependencyTarget, WorkflowDsl) {
    let mut workflow = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|template| template.id == "default")
        .unwrap()
        .workflow;
    dep.usage = DependencyUsage::Required;
    let mut bindings = WorkflowModelBindings::default();
    let mut worker_id = None;
    for node in &mut workflow.nodes {
        let NodeDsl::Worker(worker) = node else {
            continue;
        };
        if worker_id.is_none() {
            worker.dependencies = vec![dep.clone()];
            worker_id = Some(worker.id.clone());
        }
        bindings.bindings.push(WorkerModelBinding {
            execution_slot_id: worker.execution_slot_id.clone().unwrap(),
            agent_id: "claude-acp".into(),
            model_id: None,
            permission_mode_id: None,
            auto_accept: true,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
        });
    }
    let store = app
        .save_workflow_template_with_bindings(name.into(), workflow, bindings)
        .unwrap();
    let saved = store
        .templates
        .iter()
        .find(|t| Some(&t.id) == store.last_used_template_id.as_ref())
        .unwrap();
    let target = DependencyTarget {
        template_id: saved.id.clone(),
        updated_at: saved.updated_at.clone(),
        worker_id: worker_id.unwrap(),
        dependency_id: dep.id,
    };
    let exec = validate_and_inject(
        &saved.workflow,
        &saved.model_bindings,
        &app.config.agents,
        &app.provider_diagnostics(),
    )
    .unwrap();
    (target, exec)
}

fn worker(workflow: &WorkflowDsl) -> (&WorkerNode, &WorkflowDependency) {
    workflow
        .nodes
        .iter()
        .find_map(|n| match n {
            NodeDsl::Worker(w) if !w.dependencies.is_empty() => Some((w, &w.dependencies[0])),
            _ => None,
        })
        .unwrap()
}

fn invoke(app: &App, workflow: &WorkflowDsl) -> anyhow::Result<String> {
    let (w, d) = worker(workflow);
    let id = runner::fingerprint(app, workflow, w, d)?;
    let (used, output) = runner::invoke(app, workflow, w, d, &app.paths.repo_root, &id, &|| false)?;
    assert_eq!(used, id);
    Ok(output)
}

fn error<T>(result: anyhow::Result<T>, expected: DependencyError) {
    let err = result.err().expect("expected rejection");
    assert_eq!(
        err.downcast_ref::<DependencyError>().unwrap().code(),
        expected.code()
    );
}

fn cli() -> DependencyGrant {
    DependencyGrant::Cli {
        args: vec![
            "--exact".into(),
            "harmless_cli_fixture".into(),
            "--nocapture".into(),
        ],
    }
}
fn executable() -> Utf8PathBuf {
    Utf8PathBuf::from_path_buf(std::env::current_exe().unwrap()).unwrap()
}

#[test]
fn harmless_cli_fixture() {
    println!("actual local result");
}

#[test]
#[ignore = "only spawned by the process supervisor test"]
fn cancellable_fixture() {
    if std::path::Path::new("start-sentinel").is_file() {
        fs::write("invocation-started", b"1").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
}

#[test]
fn cancellation_observed_after_spawn_cannot_return_a_successful_receipt() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Cli));
    fs::write(app.paths.repo_root.join("start-sentinel"), b"1").unwrap();
    let args = ["--ignored", "--exact", "cancellable_fixture"]
        .into_iter()
        .map(String::from)
        .collect();
    app.grant_dependency(&target, DependencyGrant::Cli { args }, Some(&executable()))
        .unwrap();
    let (w, d) = worker(&wf);
    let id = runner::fingerprint(&app, &wf, w, d).unwrap();
    let marker = app.paths.repo_root.join("invocation-started");
    let started = std::time::Instant::now();
    error(
        runner::invoke(&app, &wf, w, d, &app.paths.repo_root, &id, &|| {
            marker.exists()
        }),
        DependencyError::UnknownResult,
    );
    assert!(marker.exists());
    assert!(started.elapsed() < std::time::Duration::from_secs(8));
}

#[test]
fn grant_is_local_scoped_revocable_and_bound_to_the_actual_executable() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Cli));
    let (w, d) = worker(&wf);
    assert!(w.auto_accept);
    error(app.check_dependency(&target), DependencyError::Unauthorized);
    error(
        runner::check(&app, &wf, w, d),
        DependencyError::Unauthorized,
    );
    error(
        app.grant_dependency(&target, cli(), None),
        DependencyError::Unauthorized,
    );
    error(
        app.grant_dependency(&target, cli(), Some(Utf8Path::new("lint"))),
        DependencyError::Invalid,
    );
    error(
        app.grant_dependency(&target, cli(), Some(&interpreter())),
        DependencyError::Unsupported,
    );
    error(
        app.grant_dependency(
            &target,
            DependencyGrant::Cli {
                args: vec!["a".into(); 65],
            },
            Some(&executable()),
        ),
        DependencyError::Limit,
    );
    let program = app.paths.repo_root.join(if cfg!(windows) {
        "fixture.exe"
    } else {
        "fixture"
    });
    fs::copy(executable(), &program).unwrap();
    let pending = app
        .prepare_dependency_grant(&target, cli(), Some(&program))
        .unwrap();
    assert!(pending.description().contains("harmless_cli_fixture"));
    app.revoke_dependency(&target).unwrap();
    error(
        app.confirm_dependency_grant(pending),
        DependencyError::Changed,
    );
    app.grant_dependency(&target, cli(), Some(&program))
        .unwrap();
    app.check_dependency(&target).unwrap();
    assert!(invoke(&app, &wf).unwrap().contains("actual local result"));
    let id = runner::fingerprint(&app, &wf, w, d).unwrap();
    let mut copied = wf.clone();
    copied.id.push_str("-copy");
    assert!(runner::check(&app, &copied, w, d).is_err());
    let other = tempfile::tempdir().unwrap();
    let other = Utf8Path::from_path(other.path()).unwrap();
    error(
        runner::invoke(&app, &wf, w, d, other, &id, &|| false),
        DependencyError::Unauthorized,
    );
    let mut cross = app.clone_for_background();
    cross.paths.project_id.push_str("-other");
    assert!(runner::check(&cross, &wf, w, d).is_err());
    let mut swapped = w.clone();
    swapped.provider = Some("other-agent".into());
    assert!(runner::check(&app, &wf, &swapped, d).is_err());
    let mut changed = d.clone();
    changed.purpose.push('!');
    assert!(runner::check(&app, &wf, w, &changed).is_err());
    app.grant_dependency(&target, cli(), Some(&program))
        .unwrap();
    error(
        runner::invoke(&app, &wf, w, d, &app.paths.repo_root, &id, &|| false),
        DependencyError::Changed,
    );
    let latest = runner::fingerprint(&app, &wf, w, d).unwrap();
    error(
        runner::invoke(&app, &wf, w, d, &app.paths.repo_root, &latest, &|| true),
        DependencyError::UnknownResult,
    );
    fs::write(&program, b"not a program").unwrap();
    error(app.check_dependency(&target), DependencyError::Changed);
    app.revoke_dependency(&target).unwrap();
    app.revoke_dependency(&target).unwrap();
    error(app.check_dependency(&target), DependencyError::Unauthorized);
}

#[test]
fn a_background_app_cannot_use_a_grant_after_its_agent_is_removed() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Cli));
    app.grant_dependency(&target, cli(), Some(&executable()))
        .unwrap();
    let background = app.clone_for_background();
    app.remove_managed_agent(&"claude-acp".parse().unwrap())
        .unwrap();
    let (w, d) = worker(&wf);
    error(
        background.check_dependency(&target),
        DependencyError::Unavailable,
    );
    error(
        runner::check(&background, &wf, w, d),
        DependencyError::Unavailable,
    );
    error(invoke(&background, &wf), DependencyError::Unavailable);
}

#[test]
fn required_skill_agent_and_command_are_only_verifiable_as_pinned_material() {
    for kind in [
        DependencyKind::Skill,
        DependencyKind::Agent,
        DependencyKind::Command,
    ] {
        let (_temp, app) = app();
        let path = app.paths.repo_root.join("material.md");
        fs::write(&path, "inert material").unwrap();
        let dep = resources::import_file(&app.paths, &path, kind).unwrap();
        let (target, wf) = save(&app, dep);
        app.check_dependency(&target).unwrap();
        let (w, d) = worker(&wf);
        runner::check(&app, &wf, w, d).unwrap();
        error(
            runner::check(&app, &wf, w, &external(kind)),
            DependencyError::Unsupported,
        );
        error(
            app.grant_dependency(&target, cli(), Some(&executable())),
            DependencyError::Unsupported,
        );
        error(invoke(&app, &wf), DependencyError::Unsupported);
    }
}

#[test]
fn grant_limit_reclaims_only_obsolete_templates() {
    // GRANTS is process-wide. Exercise the actual limit without consuming any
    // slots belonging to other tests, even when libtest runs in parallel.
    const CHILD: &str = "GB_GRANT_LIMIT_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = gold_band::process::background_command(executable())
            .args(["--exact", "grant_limit_reclaims_only_obsolete_templates"])
            .env(CHILD, "1")
            .env(
                gold_band::storage::active_storage_path_config().home_env_var,
                home.path(),
            )
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let (_temp, app) = app();
    let (live, _) = save(&app, external(DependencyKind::Cli));
    let (old, _) = save_named(&app, external(DependencyKind::Cli), "Old");
    #[cfg(windows)]
    let program = interpreter().with_file_name("whoami.exe");
    #[cfg(unix)]
    let program = Utf8PathBuf::from("/bin/true");
    for target in [&live, &old] {
        app.grant_dependency(target, cli(), Some(&program)).unwrap();
    }
    // Pending confirmations in other projects must survive the sweep too.
    let mut pending = Vec::new();
    let mut other = app.clone_for_background();
    for i in 2..256 {
        let root = app.paths.repo_root.join(i.to_string());
        fs::create_dir(&root).unwrap();
        other.paths = gold_band::storage::GoldBandPaths::new(root);
        pending.push(
            other
                .prepare_dependency_grant(&live, cli(), Some(&program))
                .unwrap(),
        );
    }
    let (new, _) = save_named(&app, external(DependencyKind::Cli), "New");
    error(
        app.prepare_dependency_grant(&new, cli(), Some(&program)),
        DependencyError::Limit,
    );
    app.delete_workflow_template(&old.template_id).unwrap();
    app.grant_dependency(&new, cli(), Some(&program)).unwrap();
    app.check_dependency(&live).unwrap();
    other
        .confirm_dependency_grant(pending.pop().unwrap())
        .unwrap();
    other.check_dependency(&live).unwrap();
    error(
        other.prepare_dependency_grant(&new, cli(), Some(&program)),
        DependencyError::Limit,
    );
}

#[test]
fn repeated_template_edits_do_not_reactivate_an_old_grant() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Cli));
    app.grant_dependency(&target, cli(), Some(&executable()))
        .unwrap();
    let template = app
        .read_workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|t| t.id == target.template_id)
        .unwrap();
    let mut edited = template.workflow.clone();
    for n in &mut edited.nodes {
        if let NodeDsl::Worker(w) = n {
            w.dependencies.clear();
        }
    }
    app.update_workflow_template_with_bindings(
        &target.template_id,
        edited,
        template.model_bindings.clone(),
    )
    .unwrap();
    app.update_workflow_template_with_bindings(
        &target.template_id,
        template.workflow,
        template.model_bindings,
    )
    .unwrap();
    assert!(
        app.grant_dependency(&target, cli(), Some(&executable()))
            .is_err()
    );
    assert!(invoke(&app, &wf).is_err());
}

#[cfg(windows)]
fn interpreter() -> Utf8PathBuf {
    Utf8PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/cscript.exe")
}
#[cfg(unix)]
fn interpreter() -> Utf8PathBuf {
    "/bin/sh".into()
}

#[test]
fn retained_script_runs_verified_bytes_with_literal_arguments_only() {
    let (_temp, app) = app();
    #[cfg(windows)]
    let (file, content) = (
        "print.js",
        "WScript.Echo(WScript.ScriptFullName); WScript.Echo(WScript.Arguments(0));",
    );
    #[cfg(unix)]
    let (file, content) = ("print.sh", "printf '%s' \"$1\"");
    let path = app.paths.repo_root.join(file);
    fs::write(&path, content).unwrap();
    let script = resources::import_file(&app.paths, &path, DependencyKind::Script).unwrap();
    let (target, wf) = save(&app, script);
    fs::remove_file(path).unwrap();
    let arg = "alpha beta & $(text);";
    app.grant_dependency(
        &target,
        DependencyGrant::Script {
            args: vec![arg.into()],
        },
        Some(&interpreter()),
    )
    .unwrap();
    let output = invoke(&app, &wf).unwrap();
    assert!(output.contains(arg));
    #[cfg(windows)]
    {
        let entry = resources::resolve(&app.paths, worker(&wf).1).unwrap();
        assert_eq!(
            std::fs::canonicalize(output.lines().next().unwrap()).ok(),
            Some(std::fs::canonicalize(entry).unwrap()),
            "interpreter must receive the pinned resource, not a temporary pathname"
        );
    }
}

#[cfg(unix)]
#[test]
fn final_boundary_standalone_script_change_before_permit_prevents_launch() {
    let (_temp, app) = app();
    let path = app.paths.repo_root.join("check.sh");
    fs::write(&path, "printf 'called' > called.txt").unwrap();
    let script = resources::import_file(&app.paths, &path, DependencyKind::Script).unwrap();
    let (target, wf) = save(&app, script);
    app.grant_dependency(
        &target,
        DependencyGrant::Script { args: vec![] },
        Some(&interpreter()),
    )
    .unwrap();
    let (w, d) = worker(&wf);
    let retained = resources::resolve(&app.paths, d).unwrap();
    let id = runner::fingerprint(&app, &wf, w, d).unwrap();
    let polls = std::cell::Cell::new(0);
    let result = runner::invoke(&app, &wf, w, d, &app.paths.repo_root, &id, &|| {
        polls.set(polls.get() + 1);
        if polls.get() == 2 {
            fs::write(&retained, "changed").unwrap();
        }
        false
    });
    assert!(polls.get() >= 2);
    assert!(result.is_err());
    assert!(!app.paths.repo_root.join("called.txt").exists());
}

fn mcp() -> DependencyGrant {
    DependencyGrant::Mcp {
        server_id: "fixture".into(),
        tool: "lookup".into(),
        arguments: serde_json::from_value(json!({"key":"fixed"})).unwrap(),
    }
}

fn mcp_with(arguments: serde_json::Value) -> DependencyGrant {
    DependencyGrant::Mcp {
        server_id: "fixture".into(),
        tool: "lookup".into(),
        arguments: serde_json::from_value(arguments).unwrap(),
    }
}

#[test]
fn managed_mcp_is_not_a_user_authorizable_server() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Mcp));
    app.add_mcp_server(&json!({"fixture":{"command":executable(),"args":["--list"]}}).to_string())
        .unwrap();
    app.grant_dependency(&target, mcp(), None).unwrap();
    let mut settings = app.load_settings().unwrap();
    settings
        .context_servers
        .as_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s.id == "fixture")
        .unwrap()
        .managed = true;
    app.save_settings(&settings).unwrap();
    error(app.check_dependency(&target), DependencyError::Unsupported);
    error(invoke(&app, &wf), DependencyError::Unsupported);
    error(
        app.grant_dependency(&target, mcp(), None),
        DependencyError::Unsupported,
    );
}

#[test]
fn only_backend_created_trial_can_use_the_exact_first_stage_projection() {
    use gold_band::app::forge_service::StaleForgeTrial;
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Cli));
    assert!(wf.nodes.len() > 1);
    assert_eq!(wf.entry, target.worker_id);
    app.grant_dependency(&target, cli(), Some(&executable()))
        .unwrap();
    let stale = app
        .forge_trial(&target.template_id, "stale", "test")
        .unwrap_err()
        .downcast::<StaleForgeTrial>()
        .unwrap();
    let created = app
        .forge_trial(&target.template_id, &stale.current.revision, "test")
        .unwrap();
    let actual = app.executable_task_workflow(&created.task.id).unwrap();
    assert_eq!(actual.nodes.len(), 1);
    let (w, d) = worker(&actual);
    assert!(
        runner::check(&app, &actual, w, d).is_err(),
        "an unscoped cropped graph is not authority"
    );
    let prepared = app.prepare_run(&created.task.id, None).unwrap();
    drop(prepared);
    // Neither a copied origin label nor a replayed authentic record from a
    // different task UUID is proof for this new task.
    let other = app
        .create_task_from_requirement(gold_band::app::CreateTaskInput {
            title: None,
            description: None,
            requirement_file_name: None,
            requirement_content: "copy".into(),
            workflow: actual.clone(),
            workflow_template_id: Some(target.template_id.clone()),
            origin: Some(gold_band::runtime::TaskOrigin::ForgeTrial),
        })
        .unwrap();
    assert!(app.prepare_run(&other.task.id, None).is_err());
    let file = "dependency-projection.json";
    fs::copy(
        app.paths.task_dir(&created.task.id).join(file),
        app.paths.task_dir(&other.task.id).join(file),
    )
    .unwrap();
    assert!(app.prepare_run(&other.task.id, None).is_err());
    let mut changed = actual.clone();
    if let NodeDsl::Worker(w) = &mut changed.nodes[0] {
        w.goal = Some("altered".into());
    }
    app.save_task_workflow(&created.task.id, changed).unwrap();
    assert!(app.prepare_run(&created.task.id, None).is_err());
}

#[test]
fn configured_mcp_requires_available_tool_and_correlated_successful_call() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Mcp));
    error(
        app.grant_dependency(&target, mcp(), None),
        DependencyError::Unavailable,
    );
    app.add_mcp_server(r#"{"fixture":{"url":"https://example.invalid"}}"#)
        .unwrap();
    error(
        app.grant_dependency(&target, mcp(), None),
        DependencyError::Unsupported,
    );
    #[cfg(windows)]
    let (file, args, content) = (
        "fixture.js",
        vec!["//NoLogo"],
        r#"
var fs = new ActiveXObject('Scripting.FileSystemObject');
var sibling = fs.BuildPath(fs.GetParentFolderName(WScript.ScriptFullName), 'handler.txt');
if (fs.OpenTextFile(sibling,1).ReadAll() !== 'relative-import') WScript.Quit(3);
while (!WScript.StdIn.AtEndOfStream) {
  var line=WScript.StdIn.ReadLine(); var match=/"id":"([a-z0-9-]+)"/.exec(line);
  if (!match) continue;
  var result;
  if(line.indexOf('"method":"initialize"')>=0) result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}';
  else if(line.indexOf('tools/list')>=0) result='{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}';
  else if(line.indexOf('tools/call')>=0 && line.indexOf('"name":"lookup"')>=0 && line.indexOf('"key":"fixed"')>=0) result='{"content":[{"type":"text","text":"tool-reply"}],"isError":false}';
  else WScript.Quit(2);
  WScript.StdOut.WriteLine('{"jsonrpc":"2.0","id":"'+match[1]+'","result":'+result+'}');
}
"#,
    );
    #[cfg(unix)]
    let (file, args, content) = (
        "fixture.sh",
        Vec::<&str>::new(),
        r#"
IFS= read -r sibling < "${0%/*}/handler.txt" || [ "$sibling" = relative-import ] || exit 3
[ "$sibling" = relative-import ] || exit 3
while IFS= read -r line; do
  id=${line#*'"id":"'}; id=${id%%'"'*}
  case "$line" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}';;
    *'tools/list'*) result='{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}';;
    *'tools/call'*) case "$line" in *'"key":"fixed"'*'"name":"lookup"'*|*'"name":"lookup"'*'"key":"fixed"'*) result='{"content":[{"type":"text","text":"tool-reply"}],"isError":false}';; *) exit 2;; esac;;
    *) continue;;
  esac
  printf '{"jsonrpc":"2.0","id":"%s","result":%s}\n' "$id" "$result"
done
"#,
    );
    let service = app.paths.repo_root.join("fixture-server").join("entry");
    fs::create_dir_all(&service).unwrap();
    fs::write(service.join("handler.txt"), "relative-import").unwrap();
    let path = service.join(file);
    let mut args = args;
    args.push(path.as_str());
    fs::write(&path, content).unwrap();
    app.add_mcp_server(&json!({"fixture":{"command":interpreter(),"args":args}}).to_string())
        .unwrap();
    app.grant_dependency(&target, mcp(), None).unwrap();
    assert!(invoke(&app, &wf).unwrap().contains("tool-reply"));
    #[cfg(windows)]
    {
        // The mock reads its sibling relative to the real entry script. Neither
        // the entry nor an ancestor may be swapped between verify and spawn.
        let (worker, dep) = worker(&wf);
        let grant = runner::fingerprint(&app, &wf, worker, dep).unwrap();
        let polls = std::cell::Cell::new(0usize);
        let cancel = || {
            polls.set(polls.get() + 1);
            if polls.get() == 2 {
                assert!(fs::write(&path, b"WScript.Quit(2);").is_err());
                assert!(fs::rename(&path, service.join("other.js")).is_err());
                assert!(fs::rename(&service, service.with_file_name("other")).is_err());
                let parent = service.parent().unwrap();
                assert!(fs::rename(parent, parent.with_file_name("other")).is_err());
            }
            false
        };
        let (_, result) = runner::invoke(
            &app,
            &wf,
            worker,
            dep,
            &app.paths.repo_root,
            &grant,
            &cancel,
        )
        .unwrap();
        assert!(polls.get() >= 2 && result.contains("tool-reply"));
        fs::rename(&service, service.with_file_name("moved")).unwrap();
        fs::rename(service.with_file_name("moved"), &service).unwrap();
    }
    #[cfg(unix)]
    {
        // Swap the fixture only after verification, at the pre-spawn cancel
        // checkpoint. Both bodies are inert mock servers; only v1 is authorized.
        let (worker, dep) = worker(&wf);
        let grant = runner::fingerprint(&app, &wf, worker, dep).unwrap();
        let polls = std::cell::Cell::new(0usize);
        let cancel = || {
            polls.set(polls.get() + 1);
            if polls.get() == 2 {
                fs::write(&path, content.replace("tool-reply", "unapproved-reply")).unwrap();
            }
            false
        };
        // A changed entry after fingerprinting invalidates the entire batch.
        error(
            runner::invoke(
                &app,
                &wf,
                worker,
                dep,
                &app.paths.repo_root,
                &grant,
                &cancel,
            ),
            DependencyError::Changed,
        );
        fs::write(&path, content).unwrap();
    }
    let mut missing = mcp();
    if let DependencyGrant::Mcp { tool, .. } = &mut missing {
        *tool = "missing".into();
    }
    app.grant_dependency(&target, missing, None).unwrap();
    error(invoke(&app, &wf), DependencyError::Unavailable);
    fs::write(
        &path,
        content.replace("\"isError\":false", "\"isError\":true"),
    )
    .unwrap();
    error(app.check_dependency(&target), DependencyError::Changed);
    app.grant_dependency(&target, mcp(), None).unwrap();
    error(invoke(&app, &wf), DependencyError::ExecutionFailed);
    // A server's late or unrelated response must not be mistaken for our
    // tools/call, even if its content otherwise reports success.
    #[cfg(windows)]
    let unrelated = content.replace(
        "WScript.StdOut.WriteLine(",
        "if (line.indexOf('tools/call')>=0) match[1]='other'; WScript.StdOut.WriteLine(",
    );
    #[cfg(unix)]
    let unrelated = content.replace(
        "printf '",
        "case \"$line\" in *'tools/call'*) id=other;; esac\n  printf '",
    );
    fs::write(&path, unrelated).unwrap();
    app.grant_dependency(&target, mcp(), None).unwrap();
    error(invoke(&app, &wf), DependencyError::UnknownResult);
    app.toggle_mcp_server("fixture", false).unwrap();
    error(app.check_dependency(&target), DependencyError::Unavailable);
}

#[test]
fn legal_empty_mcp_result_settles_while_missing_payload_stays_unknown() {
    let (_temp, app) = app();
    let (target, wf) = save(&app, external(DependencyKind::Mcp));
    let (worker, dep) = worker(&wf);
    let invoke_with = |key: &str| mcp_with(json!({ "key": key }));
    // One correlated call settles a receipt for a legal explicit empty result.
    let marker = mcp_fixture::install(&app, CallReply::Empty, "empty");
    app.grant_dependency(&target, invoke_with("empty"), None)
        .unwrap();
    let id = runner::fingerprint(&app, &wf, worker, dep).unwrap();
    let (used, output) =
        runner::invoke(&app, &wf, worker, dep, &app.paths.repo_root, &id, &|| false).unwrap();
    assert_eq!(used, id);
    let receipt: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(receipt["content"].is_array(), "receipt payload: {output}");
    assert_eq!(mcp_fixture::calls(&marker), 1, "expected one tools/call");
    // A frame that parses but carries no payload field stays unknown.
    let marker = mcp_fixture::install(&app, CallReply::Missing, "missing");
    app.grant_dependency(&target, invoke_with("missing"), None)
        .unwrap();
    let missing = runner::fingerprint(&app, &wf, worker, dep).unwrap();
    error(
        runner::invoke(
            &app,
            &wf,
            worker,
            dep,
            &app.paths.repo_root,
            &missing,
            &|| false,
        ),
        DependencyError::UnknownResult,
    );
    assert_eq!(mcp_fixture::calls(&marker), 1);
    // An explicit error result is a failure, never unknown.
    let marker = mcp_fixture::install(&app, CallReply::Error, "error");
    app.grant_dependency(&target, invoke_with("error"), None)
        .unwrap();
    let failed = runner::fingerprint(&app, &wf, worker, dep).unwrap();
    error(
        runner::invoke(
            &app,
            &wf,
            worker,
            dep,
            &app.paths.repo_root,
            &failed,
            &|| false,
        ),
        DependencyError::ExecutionFailed,
    );
    assert_eq!(mcp_fixture::calls(&marker), 1);
}

#[test]
fn portable_auto_accept_worker_cannot_smuggle_an_execution_grant() {
    let temp = tempfile::tempdir().unwrap();
    let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
    let workflow = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|template| template.id == "default")
        .unwrap()
        .workflow;
    let mut payload = serde_json::to_value(workflow).unwrap();
    let worker = payload["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "worker")
        .unwrap();
    worker["dependencies"] = json!([{
        "id":"lint", "kind":"cli", "name":"lint", "usage":"required", "purpose":"validate"
    }]);
    assert!(serde_json::from_value::<WorkflowDsl>(payload.clone()).is_ok());
    let worker = payload["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "worker")
        .unwrap();
    worker["auto_accept"] = json!(true);
    worker["dependencies"][0]["grant"] =
        json!({"kind":"cli","args":["--version"],"program":"model-supplied"});
    assert!(
        serde_json::from_value::<WorkflowDsl>(payload).is_err(),
        "a portable dependency must reject embedded execution authority"
    );
}
