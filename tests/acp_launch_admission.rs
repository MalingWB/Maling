//! Desktop selection and a real ACP turn can overlap the initial identity check.
//! The adapter is a child copy of this executable. Its first request can remain
//! outstanding while another attempt acquires a session on the same connection.
use anyhow::Result;
use camino::Utf8Path;
use gold_band::{
    acp::{
        branches::initialize_standalone_agent_timeline_storage,
        client,
        events::{
            self, AcpLatestTurnStatus, AcpLifecycleHeader, AcpLiveTurnActivity,
            AcpPromptSubmission, AcpTurnExecutionClaim,
        },
    },
    app::App,
    config::{
        AcpAdapterConfig, AgentLaunchProbe, DesktopLanguage, ManagedAgentConfig, ManagedAgentId,
        RuntimeConfig, activate_agent_launch, agent_launch_projection,
        invalidate_changed_agent_launch, register_desktop_launches,
    },
    domain::{SessionMode, TurnControlMode},
    provider::{PromptBundle, PromptVisibility, RuntimeControlIntent},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const TARGET: &str = "GOLD_BAND_LAUNCH_ADMISSION_FIXTURE";
const WATCHDOG: Duration = Duration::from_secs(10);
const NATIVE_MODEL: &str = r#"["native","shared"]"#;
const OTHER_MODEL: &str = r#"["other","shared"]"#;

fn model_menu(current: &Value) -> Value {
    json!([{"category":"model","id":"model","type":"select","currentValue":current,
    "options":[
        {"group":"native","options":[{"value":NATIVE_MODEL,"name":"shared"}]},
        {"group":"other","options":[{"value":OTHER_MODEL,"name":"shared"}]}
    ]}])
}

fn wait_until(ready: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + WATCHDOG;
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

fn reply(id: &Value, result: Value) {
    println!("{}", json!({"jsonrpc":"2.0","id":id,"result":result}));
    std::io::stdout().flush().unwrap();
}

#[test]
#[ignore = "synthetic ACP process launched by this test only"]
fn launch_adapter() {
    let Ok(target) = std::env::var(TARGET) else {
        return;
    };
    println!();
    let pid = std::process::id();
    fs::write(format!("started-{target}-{pid}"), []).unwrap();
    let mut sessions = 0;
    for line in std::io::stdin().lock().lines() {
        let frame: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let Some(id) = frame.get("id") else { continue };
        let result = match frame["method"].as_str().unwrap() {
            "initialize" if target == "selection" => {
                json!({"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"close":{},"resume":{}}}})
            }
            "initialize" => {
                json!({"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"close":{}}}})
            }
            "session/new" => {
                sessions += 1;
                let mut session = json!({"sessionId":format!("s-{pid}-{sessions}")});
                if target == "selection" && !Utf8Path::new("no-menu").exists() {
                    session["configOptions"] = model_menu(&json!(NATIVE_MODEL));
                }
                session
            }
            "session/resume" if target == "selection" => {
                assert_eq!(frame["params"]["sessionId"], "saved");
                sessions += 1;
                fs::File::create_new("active-saved").unwrap();
                json!({"configOptions":model_menu(&json!(NATIVE_MODEL))})
            }
            "session/set_config_option" if target == "selection" => {
                let value = &frame["params"]["value"];
                fs::write("requested-model", value.as_str().unwrap()).unwrap();
                if Utf8Path::new("no-confirmation").exists() {
                    json!({})
                } else {
                    json!({"configOptions":model_menu(value)})
                }
            }
            "session/close" if target == "selection" => {
                let session = frame["params"]["sessionId"].as_str().unwrap();
                if session == "saved" {
                    fs::remove_file("active-saved").unwrap();
                }
                fs::File::create_new(format!("closed-{session}-{sessions}")).unwrap();
                json!({})
            }
            "session/prompt" => {
                fs::File::create_new(format!("prompt-{target}-{pid}-{sessions}")).unwrap();
                let result = json!({"stopReason":"end_turn"});
                if Utf8Path::new("hold").exists() && fs::File::create_new("waiting").is_ok() {
                    let id = id.clone();
                    // Continue reading so the second session can share this adapter.
                    thread::spawn(move || {
                        if wait_until(|| !Utf8Path::new("hold").exists()) {
                            reply(&id, result);
                        } else {
                            // A thread panic alone would leave the adapter reading stdin.
                            println!(
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"error":{
                                    "code":-32000, "message":"fixture barrier timed out"
                                }})
                            );
                            std::io::stdout().flush().unwrap();
                        }
                    });
                    continue;
                }
                result
            }
            _ => json!({}),
        };
        reply(id, result);
    }
}

struct Fixture {
    root: tempfile::TempDir,
    id: ManagedAgentId,
}

impl Fixture {
    fn new(provider: &str) -> Self {
        let fixture = Self::before_probe(provider);
        // The desktop probe has reserved a generation and is resolving PATH.
        AgentLaunchProbe::begin(&fixture.id).unwrap();
        fixture
    }

    fn before_probe(provider: &str) -> Self {
        let fixture = Self {
            root: tempfile::tempdir().unwrap(),
            id: provider.parse().unwrap(),
        };
        // Register only this test's configured ID. Creating a new App snapshot
        // must never register a deleted ID or grant rights to a setup candidate.
        register_desktop_launches([&fixture.id]).unwrap();
        fixture
    }

    fn cwd(&self) -> &Utf8Path {
        Utf8Path::from_path(self.root.path()).unwrap()
    }

    fn app(&self, target: &str) -> App {
        let adapter = AcpAdapterConfig {
            command: std::env::current_exe().unwrap().to_str().unwrap().into(),
            args: ["--ignored", "--exact", "launch_adapter", "--nocapture"]
                .map(str::to_owned)
                .into(),
            display_name: "Fixture".into(),
            env: [(TARGET.into(), target.into())].into(),
        };
        let mut runtime = RuntimeConfig::default();
        runtime.agents.insert(
            self.id.clone(),
            ManagedAgentConfig::new(adapter, ".fixture", vec![]),
        );
        App::with_config(self.cwd().to_owned(), runtime)
            .with_agent_selection(Arc::new(|_, _, _| {}))
    }

    fn activate(&self, app: &App) -> String {
        let probe = AgentLaunchProbe::begin(&self.id).unwrap();
        let (id, config) = app.managed_agent(self.id.as_str()).unwrap();
        let launch = config.resolve_launch(&id, false, false).unwrap();
        assert!(probe.is_current(Some(&launch.fingerprint)));
        assert_ne!(activate_agent_launch(&id, Some(&launch.fingerprint)), 0);
        launch.fingerprint
    }

    fn count(&self, prefix: &str) -> usize {
        fs::read_dir(self.cwd())
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(prefix)
            })
            .count()
    }

    fn submit(
        &self,
        app: &App,
        attempt: &str,
        admitted: impl FnOnce(),
    ) -> Result<AcpLifecycleHeader> {
        self.submit_model(app, attempt, None, None, admitted)
    }

    fn submit_model(
        &self,
        app: &App,
        attempt: &str,
        model: Option<&str>,
        resume: Option<&str>,
        admitted: impl FnOnce(),
    ) -> Result<AcpLifecycleHeader> {
        let launch = app.resolve_agent_launch(self.id.as_str())?;
        let dir = self.cwd().join(attempt);
        initialize_standalone_agent_timeline_storage(&dir).unwrap();
        let snapshot = dir.join("acp.snapshot.json");
        let submission = AcpPromptSubmission {
            turn_id: attempt.into(),
            operation_id: format!("op-{attempt}"),
            adapter_id: self.id.as_str().into(),
            adapter_display_name: "Fixture".into(),
            cwd: self.cwd().to_string(),
            input: "test".to_owned().into(),
            attachment_paths: vec![],
            admitted_at: events::current_timestamp(),
        };
        let AcpTurnExecutionClaim::Claimed(owner) =
            events::admit_session_turn_for_execution(&snapshot, &submission).unwrap()
        else {
            panic!("missing owner")
        };
        // Release the exact owner even if the admission hook panics or
        // policy validation fails before client::run_prompt installs its guard.
        struct Claim<'a>(&'a Utf8Path, &'a events::AcpLifecycleOwner);
        impl Drop for Claim<'_> {
            fn drop(&mut self) {
                events::release_session_execution(self.0, self.1);
            }
        }
        let _claim = Claim(&snapshot, &owner);
        admitted();
        let runtime_policy = app.acp_prompt_policy(self.id.as_str(), &launch)?;
        let prompt = PromptBundle {
            commit_origin_prompt: None,
            system_prompt: String::new(),
            user_prompt: submission.input.display_text,
            display_text: None,
            display_audit: String::new(),
            quotes: vec![],
            role: None,
            prompt_id: Some(attempt.into()),
            visibility: PromptVisibility::Visible,
            hidden_reason: None,
            turn_control_mode: TurnControlMode::NonRuntimeControlled,
            runtime_control_intent: RuntimeControlIntent::Unchanged,
            runtime_control_transition_id: None,
            runtime_control_source_transition_id: None,
            runtime_control_transition_cause: None,
            attachment_metas: vec![],
            content_blocks: vec![],
            scheduled_trigger: None,
            workspace_files: vec![],
            language: DesktopLanguage::En,
        };
        let result = client::run_prompt(
            self.id.as_str(),
            &launch.adapter,
            self.cwd().to_owned(),
            self.cwd().to_owned(),
            dir,
            &prompt,
            if resume.is_some() {
                SessionMode::Continue
            } else {
                SessionMode::New
            },
            None,
            false,
            model.map(str::to_owned),
            Default::default(),
            resume.map(|id| json!({"acpSessionId":id})),
            false,
            false,
            false,
            1_000_000,
            500_000,
            runtime_policy,
            owner.clone(),
            None,
            &[],
            None,
            None,
            None,
        );
        let header = events::read_lifecycle_header_snapshot(&snapshot)
            .unwrap()
            .unwrap();
        eprintln!(
            "{attempt} {:?} {:?} {:?}",
            header.live_turn_activity, header.latest_turn_status, header.stop_reason
        );
        result?;
        Ok(header)
    }

    fn overlap(
        &self,
        app: &App,
        next: &App,
        while_active: impl FnOnce(),
    ) -> Result<AcpLifecycleHeader> {
        let (first, second) = thread::scope(|scope| {
            // Drop this marker before the scoped join even on panic.
            let hold = tempfile::Builder::new()
                .prefix("hold")
                .rand_bytes(0)
                .tempfile_in(self.cwd())
                .unwrap();
            let first = scope.spawn(|| self.submit(app, "first", || {}));
            let waiting = self.cwd().join("waiting");
            assert!(wait_until(|| waiting.exists() || first.is_finished()));
            assert!(waiting.exists(), "first prompt did not reach the adapter");
            while_active();
            let second = self.submit(next, "second", || {});
            drop(hold);
            (first.join().unwrap(), second)
        });
        eprintln!(
            "children={} requests={}",
            self.count("started-"),
            self.count("prompt-")
        );
        completed(first.unwrap());
        second
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let result = client::close_provider_connections_bounded(self.id.as_str());
        activate_agent_launch(&self.id, None);
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn completed(header: AcpLifecycleHeader) {
    // The call itself may return Ok for an interrupted turn.
    assert_eq!(header.live_turn_activity, AcpLiveTurnActivity::Idle);
    assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Completed);
    assert_eq!(header.stop_reason.as_deref(), Some("end_turn"));
}

#[test]
fn dsh_prompts_only_after_confirming_the_full_acp_model_value() {
    let fixture = Fixture::new("deepseek-harness");
    let mut app = fixture.app("selection");
    // Exercise standard argv without requiring an installed DSH.
    let exe = std::env::current_exe().unwrap();
    let command = format!(
        r#""{}" --ignored --exact launch_adapter --nocapture"#,
        exe.display()
    );
    #[cfg(windows)]
    let cli = {
        let path = fixture.cwd().join("dsh.cmd");
        fs::write(&path, format!("@echo off\r\n{command}\r\n")).unwrap();
        path
    };
    #[cfg(unix)]
    let cli = {
        use std::os::unix::fs::PermissionsExt;
        let path = fixture.cwd().join("dsh");
        fs::write(&path, format!("#!/bin/sh\nexec {command}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    app.config
        .agents
        .get_mut(&fixture.id)
        .unwrap()
        .executable_path = Some(cli.into_string());
    fixture.activate(&app);
    completed(fixture.submit(&app, "default", || {}).unwrap());
    completed(
        fixture
            .submit_model(&app, "selected", Some(OTHER_MODEL), None, || {})
            .unwrap(),
    );
    assert_eq!(
        fs::read_to_string(fixture.cwd().join("requested-model")).unwrap(),
        OTHER_MODEL
    );
    assert_eq!(fixture.count("prompt-"), 2);
    let closed = fixture.count("closed-");
    let removed = Some(r#"["desktop-old","shared"]"#);
    let stale = fixture.submit_model(&app, "stale", removed, None, || {});
    let resumed = fixture.submit_model(&app, "resume", removed, Some("saved"), || {});
    fs::write(fixture.cwd().join("no-confirmation"), []).unwrap();
    let unconfirmed = fixture.submit_model(&app, "unconfirmed", Some(OTHER_MODEL), None, || {});
    fs::write(fixture.cwd().join("no-menu"), []).unwrap();
    let no_menu = fixture.submit_model(&app, "missing", Some(OTHER_MODEL), None, || {});
    assert_eq!(
        fixture.count("prompt-"),
        2,
        "no prompt for stale or unconfirmed models"
    );
    for result in [stale, resumed, unconfirmed, no_menu] {
        assert_eq!(
            client::doctor_diagnostic_error(&result.unwrap_err()).code,
            "acp.session-config-value-unavailable"
        );
    }
    assert_eq!(
        fixture.count("closed-") - closed,
        4,
        "release rejected sessions"
    );
    fs::remove_file(fixture.cwd().join("no-confirmation")).unwrap();
    fs::remove_file(fixture.cwd().join("no-menu")).unwrap();
    completed(
        fixture
            .submit_model(&app, "retry", Some(NATIVE_MODEL), Some("saved"), || {})
            .unwrap(),
    );
    assert_eq!(fixture.count("prompt-"), 3);
    assert_eq!(fixture.count("started-"), 1);
    // An explicitly configured command and argv retain generic ACP semantics.
    let fixture = Fixture::new("custom-selection");
    let custom = fixture.app("selection");
    fixture.activate(&custom);
    completed(
        fixture
            .submit_model(&custom, "custom", Some("removed"), None, || {})
            .unwrap(),
    );
    assert_eq!(fixture.count("prompt-"), 1);
}

#[test]
fn active_generation_shares_one_process_for_two_prompts() {
    let fixture = Fixture::new("launch-control");
    let app = fixture.app("original");
    fixture.activate(&app);
    completed(fixture.overlap(&app, &app, || {}).unwrap());
    assert_eq!(fixture.count("started-"), 1);
    assert_eq!(fixture.count("prompt-"), 2);
}

#[test]
fn first_activation_preserves_admitted_prompt() {
    let fixture = Fixture::new("launch-admitted");
    let app = fixture.app("original");
    completed(
        fixture
            .submit(&app, "first", || {
                fixture.activate(&app);
            })
            .unwrap(),
    );
    assert_eq!(fixture.count("started-"), 1);
    assert_eq!(fixture.count("prompt-"), 1);
}

#[test]
fn first_activation_preserves_active_shared_connection() {
    let fixture = Fixture::new("launch-active");
    let app = fixture.app("original");
    completed(
        fixture
            .overlap(&app, &app, || {
                fixture.activate(&app);
            })
            .unwrap(),
    );
    assert_eq!(fixture.count("started-"), 1);
    assert_eq!(fixture.count("prompt-"), 2);
}

#[test]
fn deletion_rejects_old_app_before_spawning() {
    let fixture = Fixture::new("launch-deleted");
    let app = fixture.app("original");
    fixture.activate(&app);
    activate_agent_launch(&fixture.id, None);
    let result = fixture.submit(&app, "first", || {});
    let counts = (fixture.count("started-"), fixture.count("prompt-"));
    assert_eq!(counts, (0, 0));
    assert!(result.is_err());
}

#[test]
fn desktop_launch_before_probe_survives_first_observation_reset() {
    let fixture = Fixture::before_probe("launch-before-probe");
    let app = fixture.app("original");
    let id = &fixture.id;
    let launch = app.resolve_agent_launch(id.as_str()).unwrap();
    let fingerprint = Some(launch.fingerprint.as_str());
    let (generation, observed) = agent_launch_projection(id, fingerprint);
    assert_ne!(generation, 0);
    assert!(!observed);
    completed(fixture.submit(&app, "before-probe", || {}).unwrap());

    // The first check discards stale observations from a previous process.
    // That must not invalidate this process's unobserved admission or connection.
    completed(
        fixture
            .submit(&app, "during-probe", || {
                let probe = AgentLaunchProbe::begin(id).unwrap();
                assert!(probe.is_current(fingerprint));
                invalidate_changed_agent_launch(id, fingerprint).unwrap();
                assert_eq!(
                    agent_launch_projection(id, fingerprint),
                    (generation, false)
                );
                assert_eq!(activate_agent_launch(id, fingerprint), generation);
            })
            .unwrap(),
    );
    assert_eq!(agent_launch_projection(id, fingerprint), (generation, true));
    assert_eq!(fixture.count("started-"), 1);
    assert_eq!(fixture.count("prompt-"), 2);
}

#[test]
fn selection_launch_failure_before_activation_fences_old_and_in_flight_requests() {
    let fixture = Fixture::before_probe("launch-before-first-failure");
    let app = fixture.app("original");
    let id = &fixture.id;
    let late = app.resolve_agent_launch(id.as_str()).unwrap();
    let fingerprint = Some(late.fingerprint.as_str());
    let (initial, observed) = agent_launch_projection(id, fingerprint);
    assert!(!observed);
    let admitted = fixture.submit(&app, "in-flight", || {
        invalidate_changed_agent_launch(id, None).unwrap();
    });
    assert_eq!(fixture.count("started-"), 0, "revoked launch was executed");
    assert!(admitted.is_err());
    assert!(!late.is_current_request(&app.config.agents[id], false, false));
    assert!(agent_launch_projection(id, fingerprint).0 > initial);
    assert!(fixture.submit(&app, "pending", || {}).is_err());
    assert_eq!(fixture.activate(&app), late.fingerprint);
    completed(fixture.submit(&app, "recovered", || {}).unwrap());
    assert_eq!(fixture.count("prompt-"), 1);
}

#[test]
fn pending_setup_probe_does_not_readmit_deleted_app() {
    let fixture = Fixture::new("launch-pending-setup");
    let old = fixture.app("original");
    let id = &fixture.id;
    let fingerprint = fixture.activate(&old);
    let old_generation = agent_launch_projection(id, Some(&fingerprint)).0;
    activate_agent_launch(id, None);

    // Setup may prepare an unconfigured candidate with the same ID and target.
    // It cannot enable the old App while registration is still outstanding.
    let probe = AgentLaunchProbe::begin(id).unwrap();
    assert!(probe.is_current(Some(&fingerprint)));
    let (generation, observed) = agent_launch_projection(id, Some(&fingerprint));
    assert!(generation > old_generation);
    assert!(!observed);
    assert!(fixture.submit(&old, "pending", || {}).is_err());
    assert_eq!(fixture.count("started-"), 0);
    assert_eq!(fixture.count("prompt-"), 0);

    let registered = fixture.app("original");
    assert_eq!(activate_agent_launch(id, Some(&fingerprint)), generation);
    completed(fixture.submit(&registered, "registered", || {}).unwrap());
    assert_eq!(fixture.count("started-"), 1);
    assert_eq!(fixture.count("prompt-"), 1);
}

#[test]
fn changed_launch_invalidation_fences_existing_and_new_admissions() {
    let fixture = Fixture::new("launch-invalidated");
    let old = fixture.app("original");
    let next = fixture.app("changed");
    let id = &fixture.id;
    let original = fixture.activate(&old);
    let launch = next.resolve_agent_launch(id.as_str()).unwrap();
    assert_ne!(original, launch.fingerprint);
    let fingerprint = Some(launch.fingerprint.as_str());

    let admitted = fixture.submit(&old, "admitted", || {
        invalidate_changed_agent_launch(id, fingerprint).unwrap();
    });
    assert!(admitted.is_err());
    assert!(fixture.submit(&old, "pending", || {}).is_err());
    assert!(!agent_launch_projection(id, Some(&original)).1);
    assert!(!agent_launch_projection(id, fingerprint).1);
    assert_eq!(fixture.count("started-"), 0);
    assert_eq!(fixture.count("prompt-"), 0);

    assert_eq!(fixture.activate(&next), launch.fingerprint);
    assert!(fixture.submit(&old, "superseded", || {}).is_err());
    completed(fixture.submit(&next, "activated", || {}).unwrap());
    assert_eq!(fixture.count("started-"), 1);
    assert_eq!(fixture.count("prompt-changed-"), 1);
}

#[test]
fn late_selection_cannot_replace_first_activation_after_path_change() {
    let fixture = Fixture::before_probe("launch-path-first");
    let id = &fixture.id;
    let preferred = fixture.cwd().join("preferred");
    let fallback = fixture.cwd().join("fallback");
    fs::create_dir(&preferred).unwrap();
    fs::create_dir(&fallback).unwrap();
    let name = "acp-launch-first.exe";
    // Only resolve these files. Never execute them or change the process PATH.
    fs::write(fallback.join(name), b"fallback").unwrap();
    let path = std::env::join_paths([preferred.as_std_path(), fallback.as_std_path()]).unwrap();
    let adapter = AcpAdapterConfig {
        command: name.into(),
        env: [("PATH".into(), path.into_string().unwrap())].into(),
        ..Default::default()
    };
    let config = ManagedAgentConfig::new(adapter, ".fixture", vec![]);
    let resolve = || config.resolve_launch(id, false, false).unwrap();
    let probe = AgentLaunchProbe::begin(id).unwrap();
    let delayed = resolve();
    fs::write(preferred.join(name), b"preferred").unwrap();
    let startup = resolve();
    assert_ne!(startup.fingerprint, delayed.fingerprint);
    assert_ne!(activate_agent_launch(id, Some(&startup.fingerprint)), 0);
    assert!(startup.is_current_request(&config, false, false));
    assert!(!probe.is_current(Some(&delayed.fingerprint)));
    // A selection already resolved before startup must meet the same fence
    // as a regular probe, even though it skips AgentLaunchProbe::begin.
    assert!(!delayed.is_current_request(&config, false, false));

    // A fresh selection can still detect and publish a subsequent PATH change.
    fs::remove_file(preferred.join(name)).unwrap();
    let fresh = resolve();
    assert_eq!(fresh.fingerprint, delayed.fingerprint);
    assert!(fresh.is_current_request(&config, false, false));

    // Within one active generation, a newer healthy lookup of the original
    // executable supersedes the intermediate PATH change, even on success.
    let intermediate_probe = AgentLaunchProbe::begin(id).unwrap();
    fs::write(preferred.join(name), b"preferred").unwrap();
    let healthy = resolve();
    assert_eq!(healthy.fingerprint, startup.fingerprint);
    healthy.confirm_health().unwrap();
    assert!(!fresh.is_current_request(&config, false, false));
    assert!(!intermediate_probe.is_current(Some(&fresh.fingerprint)));
    assert!(intermediate_probe.is_current(Some(&healthy.fingerprint)));
    assert!(startup.is_current_request(&config, false, false));
    fs::remove_file(preferred.join(name)).unwrap();
    assert!(resolve().is_current_request(&config, false, false));
}

#[test]
fn changed_target_never_interrupts_an_active_user() {
    let fixture = Fixture::new("launch-different");
    let app = fixture.app("original");
    let next = fixture.app("changed");
    let original = fixture.activate(&app);
    let second = fixture.overlap(&app, &next, || {
        assert_ne!(original, fixture.activate(&next));
    });
    // Either decline the new acquisition or use a separate process.
    // A changed target must never run in the original adapter.
    assert_eq!(fixture.count("prompt-original-"), 1);
    match second {
        Ok(header) => completed(header),
        Err(error) => {
            eprintln!("active target change declined: {error:#}");
            assert_eq!(fixture.count("prompt-changed-"), 0);
            // The guard must release when the original turn ends. Submit an
            // independent third attempt with its own operation and prompt ID.
            completed(fixture.submit(&next, "after-idle", || {}).unwrap());
        }
    }
    assert_eq!(fixture.count("started-changed-"), 1);
    assert_eq!(fixture.count("prompt-changed-"), 1);
}
