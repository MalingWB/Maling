//! Shared fixture of the structured-delivery runtime tests: a real `App` whose
//! only agent is the stdio fixture process scripted by `GOLD_BAND_DOCTOR_FIXTURE`.
use super::*;
use crate::acp::connection::AdapterConnectionManager;
use crate::config::{
    AcpAdapterConfig, ManagedAgentConfig, RemoteRetryOwner, RemoteTranscriptOrigin,
};
use crate::multica_delivery::local::DeliveryTask;
use crate::storage::GoldBandPaths;

// A non-catalog ID prevents catalog launch defaults from replacing the test binary.
pub(super) const AGENT: &str = "direct-delivery-fixture";

/// Title of the hidden prompt block that carries the delivery section.
pub(super) const SECTION: &str = "Gold Band remote task delivery";

/// The fixture process runs with the repository as its working directory, so the
/// user-level delivery store lands under the fixture home inside the temp dir.
pub(super) fn fixture_app(temp: &tempfile::TempDir, fixture: &str, remote: bool) -> App {
    let mut paths = GoldBandPaths::new(temp.path().to_str().unwrap());
    paths.user_gold_band_root = paths.repo_root.join("fixture-home");
    // One project per temp dir. Leave headroom for nested AUTO handoff files on
    // Windows without changing the project ID or any runtime-assigned locator.
    paths.runtime_root = paths.user_gold_band_root.join("rt");
    let adapter = AcpAdapterConfig {
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: [
            "--ignored",
            "--exact",
            "acp::client::tests::doctor_adapter_fixture",
            "--nocapture",
        ]
        .map(str::to_string)
        .to_vec(),
        display_name: AGENT.into(),
        env: BTreeMap::from([("GOLD_BAND_DOCTOR_FIXTURE".into(), fixture.into())]),
    };
    let agent_id = AGENT.parse().unwrap();
    let agent = ManagedAgentConfig::new(adapter, ".fixture", vec![]);
    let fingerprint = agent.diagnostic_fingerprint(&agent_id).unwrap();
    let mut config = RuntimeConfig {
        desktop_language: crate::config::DesktopLanguage::En,
        use_local_claude: false,
        agents: BTreeMap::from([(agent_id, agent)]),
        ..RuntimeConfig::default()
    };
    config.provider_diagnostics.insert(
        AGENT.into(),
        ProviderDiagnosticSnapshot {
            config_fingerprint: Some(fingerprint),
            available: true,
            error: None,
            checked_at: now_rfc3339_like(),
            capabilities: Some(serde_json::json!({})),
        },
    );
    let app = App::with_config_and_paths(paths, config)
        .with_credential_store(crate::app::credentials::test_in_memory_store());
    if remote {
        app.with_remote_execution()
    } else {
        app
    }
}

/// Make the fixture repository a real git repository with a commit on HEAD: an
/// AUTO run requires one and creates its worktree from it. Runtime storage and
/// the fixture's own markers stay out of the working tree status through the
/// local exclude, which never touches tracked files.
pub(super) fn git_repository(temp: &tempfile::TempDir) {
    init_repository(temp, || crate::process::background_command("git"));
}

fn init_repository(temp: &tempfile::TempDir, command: impl Fn() -> std::process::Command) {
    let repo = temp.path();
    // Git hooks can export an absolute index, work tree or repository path.
    // Changing cwd alone does not keep writes inside this temporary repository.
    let vars = command()
        .current_dir(repo)
        .args(["rev-parse", "--local-env-vars"])
        .output()
        .unwrap();
    assert!(vars.status.success());
    let vars = String::from_utf8(vars.stdout).unwrap();
    let git = |args: &[&str]| {
        let mut cmd = command();
        for key in vars.lines() {
            cmd.env_remove(key);
        }
        let status = cmd.args(args).current_dir(repo).status().unwrap();
        assert!(status.success(), "git {args:?} ran with {status}");
    };
    git(&["init"]);
    std::fs::write(
        repo.join(".git/info/exclude"),
        ".gold-band/\nfixture-home/\nwire-*\nfixture-address\n",
    )
    .unwrap();
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&["add", "README.md"]);
    git(&[
        "-c",
        "user.email=test@example.com",
        "-c",
        "user.name=Test User",
        "commit",
        "-m",
        "init",
    ]);
}

#[test]
fn git_fixture_does_not_use_an_external_index() {
    let parent = tempfile::tempdir().unwrap();
    let index = parent.path().join("foreign.index");
    let temp = tempfile::tempdir().unwrap();
    init_repository(&temp, || {
        let mut cmd = crate::process::background_command("git");
        cmd.env("GIT_INDEX_FILE", &index);
        cmd
    });
    assert!(!index.try_exists().unwrap());
    assert!(temp.path().join(".git/index").is_file());
}

pub(super) fn delivery_claim(paths: &GoldBandPaths, run: &RunState) -> DeliveryTask {
    DeliveryTask {
        owner: RemoteRetryOwner {
            origin: RemoteTranscriptOrigin {
                server: "https://cloud.test".into(),
                account: "me@test".into(),
            },
            workspace_id: "workspace-1".into(),
            runtime_id: "runtime-1".into(),
            agent_id: "agent-1".into(),
            issue_id: Some("issue-1".into()),
            project_id: paths.project_id.clone(),
            task_uuid: run.task_uuid.clone().unwrap(),
            run_uuid: run.uuid.clone().unwrap(),
        },
        remote_task_id: "remote-1".into(),
        flow_run_id: "flow-1".into(),
        flow_node_id: "dev".into(),
        flow_round: 1,
    }
}

/// Supply the existing session of the `direct-delivery-follow-up` adapter when
/// the test stops the dispatch before the first provider call can persist it.
pub(super) fn prepare_paused_worker(app: &App, run: &RunState) {
    let cursor = run.current_execution_locator().unwrap();
    write_json(
        &app.paths.worker_ref_file(
            &run.task_id,
            &run.id,
            &cursor.round_id,
            &cursor.node_id,
            &cursor.attempt_id,
        ),
        &WorkerRefState {
            version: VERSION.into(),
            provider: AGENT.into(),
            mode: SessionMode::New,
            supports_open_session: false,
            supports_continue_session: true,
            continue_ref: Some(serde_json::json!({"acpSessionId": "doctor-fixture-session"})),
            open_command: None,
        },
    )
    .unwrap();
}

/// Always attempt both closes, but let the caller check the Run before failing
/// on a secondary transport error. The child may have panicked before EOF.
pub(super) fn close_fixture(paths: &GoldBandPaths, task_id: &str) -> anyhow::Result<()> {
    let direct = crate::acp::client::close_direct_conversation(&paths.project_id, task_id);
    let workspace = AdapterConnectionManager::shared()
        .close_workspace_connections_bounded(&paths.repo_root, Duration::from_secs(2));
    let panic = std::fs::read_to_string(paths.repo_root.join("wire-panic.txt")).ok();
    anyhow::ensure!(
        panic.is_none() && direct.is_ok() && workspace.is_ok(),
        "fixture child panic: {}; cleanup: direct={direct:?}, workspace={workspace:?}",
        panic.as_deref().unwrap_or("none"),
    );
    Ok(())
}
