use super::*;
use crate::acp::{
    client::doctor_prepared_with_control,
    connection::{AdapterConnectionManager, AdapterConnectionOutcome},
};
use camino::Utf8Path;
use std::{fs, time::Duration};

const PROVIDER: &str = "zcode-acp";

// The bridge records its received environment. A real ACP fixture speaks the
// protocol. No local ZCode executable or user configuration is ever invoked.
fn bridge_config(root: &Utf8Path) -> ManagedAgentConfig {
    let bridge = root.join("bridge.cmd");
    fs::write(
        &bridge,
        concat!(
            "@echo off\r\n",
            ">backend.txt echo %ZCODE_BIN%\r\n",
            "node \"",
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/acp-demand.mjs\" messages.jsonl valid\r\n",
        ),
    )
    .unwrap();
    let mut config = ManagedAgentConfig::new(Default::default(), ".zcode", vec![]);
    config.executable_path = Some(bridge.into_string());
    config
        .adapter
        .env
        .insert("ZCODE_BIN".into(), "zcode".into());
    config
}

#[test]
fn windows_zcode_launch_rejects_new_cli_under_desktop_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let id = PROVIDER.parse().unwrap();
    let mut config = bridge_config(root);
    config.adapter.env.insert("PATH".into(), root.to_string());
    // Mask installed system CLIs with an unrecognized npm shim. Without
    // a supported CLI the bridge must retain its desktop discovery path.
    fs::write(root.join("zcode.cmd"), "@exit /b 93\r\n").unwrap();
    let resolve = || config.resolve_launch(&id, false, false).unwrap();
    let check = |launch: &ResolvedAgentLaunch, label: &str| {
        doctor_prepared_with_control(
            &id,
            &launch.adapter,
            root.to_owned(),
            root.join(label),
            Default::default(),
        )
    };
    let desktop = resolve();
    let observed = root.join("backend.txt");
    check(&desktop, "desktop").unwrap();
    assert_eq!(fs::read_to_string(&observed).unwrap().trim(), "zcode");
    fs::remove_file(&observed).unwrap();
    let cli = root.join("zcode.exe");
    fs::write(&cli, b"synthetic backend").unwrap();
    let fresh = resolve();
    assert_ne!(fresh.fingerprint, desktop.fingerprint);
    let stale = check(&desktop, "queued");
    assert!(
        stale.is_err() && !observed.exists(),
        "queued desktop probe launched a new backend: {:?}",
        fs::read_to_string(&observed)
    );
    let model = crate::acp::client::probe_prepared_model_with_control(
        &id,
        &desktop.adapter,
        root.to_owned(),
        root.join("queued-model"),
        "target",
        None,
    );
    for error in [stale.unwrap_err(), model.unwrap_err()] {
        assert_eq!(
            crate::acp::client::doctor_diagnostic_error(&error).code,
            "setup.configuration-conflict"
        );
    }
    assert!(!observed.exists());
    check(&fresh, "fresh").unwrap();
    assert_eq!(fs::read_to_string(&observed).unwrap().trim(), cli.as_str());
}

#[test]
fn windows_zcode_launch_scopes_relative_backend_to_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let mut config = bridge_config(root);
    config
        .adapter
        .env
        .insert("ZCODE_BIN".into(), "tools/zcode.exe".into());
    let resolve = |workspace: &str, installed: bool| {
        let cwd = root.join(workspace);
        fs::create_dir_all(cwd.join("tools")).unwrap();
        let expected = cwd.join("tools").join("zcode.exe");
        if installed {
            fs::write(&expected, b"synthetic").unwrap();
        }
        let mut runtime = crate::config::RuntimeConfig::default();
        runtime
            .agents
            .insert(PROVIDER.parse().unwrap(), config.clone());
        let app = crate::app::App::with_config(cwd.clone(), runtime);
        let launch = app.resolve_agent_launch(PROVIDER).unwrap();
        doctor_prepared_with_control(
            &PROVIDER.parse().unwrap(),
            &launch.adapter,
            cwd.clone(),
            cwd.join("probe"),
            Default::default(),
        )
        .unwrap();
        let observed = fs::read_to_string(cwd.join("backend.txt")).unwrap();
        assert_eq!(Path::new(observed.trim()), expected.as_std_path());
        launch
    };
    let first = resolve("first", true);
    let second = resolve("second", true);
    // The operation directory has no local backend. Its bridge must not
    // inherit a workspace executable or the health of either installation.
    let isolated = resolve("operations/synthetic", false);
    assert_ne!(first.fingerprint, isolated.fingerprint);
    assert_ne!(second.fingerprint, isolated.fingerprint);
    assert_ne!(first.fingerprint, second.fingerprint);
}

#[test]
fn windows_zcode_launch_pins_backend_through_doctor_cache_and_pool() {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let id = PROVIDER.parse().unwrap();
    let first = root.join("preferred");
    let second = root.join("fallback");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let mut config = bridge_config(root);
    config.adapter.env.insert(
        "PATH".into(),
        std::env::join_paths([&first, &second])
            .unwrap()
            .into_string()
            .unwrap(),
    );
    let a = first.join("zcode.exe");
    let b = second.join("zcode.exe");
    fs::write(&b, b"backend B").unwrap();
    let resolve = || config.resolve_launch(&id, false, false).unwrap();
    let check = |launch: &ResolvedAgentLaunch, label: &str| {
        doctor_prepared_with_control(
            &id,
            &launch.adapter,
            root.to_owned(),
            root.join(label),
            Default::default(),
        )
        .unwrap();
        fs::read_to_string(root.join("backend.txt"))
            .unwrap()
            .trim()
            .to_owned()
    };
    let mut fallback = resolve();
    let actual_b = check(&fallback, "fallback-probe");
    let before = activate_agent_launch(&id, Some(&fallback.fingerprint));
    fallback.bind_active_generation(before);
    let diagnostic = crate::config::ProviderDiagnosticSnapshot {
        config_fingerprint: Some(fallback.fingerprint.clone()),
        available: true,
        error: None,
        checked_at: "2026-01-01T00:00:00Z".into(),
        capabilities: None,
    };
    assert!(fallback.owns_diagnostic(&diagnostic));
    fs::write(&a, b"backend A").unwrap();
    let mut preferred = resolve();
    let actual_a = check(&preferred, "preferred-probe");
    assert_eq!(actual_b, b.as_str());
    assert_eq!(actual_a, a.as_str());
    assert_ne!(
        preferred.fingerprint, fallback.fingerprint,
        "bridge changed {actual_b} -> {actual_a}"
    );
    assert!(!preferred.owns_diagnostic(&diagnostic));
    // A prepared launch keeps the exact selection even when PATH would now
    // resolve to an executable which did not exist at preparation time.
    assert_eq!(check(&fallback, "already-prepared"), b.as_str());
    let manager = AdapterConnectionManager::default();
    let borrow = |launch: &ResolvedAgentLaunch| {
        manager.get_or_spawn_for_launch(
            PROVIDER,
            &launch.adapter,
            root.to_owned(),
            false,
            false,
            Some(launch.version()),
        )
    };
    let original = borrow(&fallback).unwrap().connection.generation();
    let after = activate_agent_launch(&id, Some(&preferred.fingerprint));
    preferred.bind_active_generation(after);
    let stale = borrow(&fallback);
    let replacement = borrow(&preferred);
    let again = borrow(&preferred);
    manager
        .close_all_connections_bounded(Duration::from_secs(2))
        .unwrap()
        .require_confirmation()
        .unwrap();
    assert!(after > before);
    assert!(stale.is_err());
    let replacement = replacement.unwrap();
    assert_eq!(replacement.outcome, AdapterConnectionOutcome::ReplacedStale);
    assert_ne!(replacement.connection.generation(), original);
    assert_eq!(again.unwrap().outcome, AdapterConnectionOutcome::Reused);
    fs::remove_file(a).unwrap();
    let restored = resolve();
    assert_eq!(restored.fingerprint, fallback.fingerprint);
    assert!(activate_agent_launch(&id, Some(&restored.fingerprint)) > after);

    // Even an active generation may lose its desktop-only selection before
    // its first pooled process is created.
    let shim = first.join("zcode.cmd");
    fs::write(&shim, "@exit /b 93\r\n").unwrap();
    let mut desktop = resolve();
    assert_ne!(desktop.fingerprint, restored.fingerprint);
    let generation = activate_agent_launch(&id, Some(&desktop.fingerprint));
    desktop.bind_active_generation(generation);
    fs::remove_file(shim).unwrap();
    let manager = AdapterConnectionManager::default();
    let stale = manager.get_or_spawn_for_launch(
        PROVIDER,
        &desktop.adapter,
        root.to_owned(),
        false,
        false,
        Some(desktop.version()),
    );
    manager
        .close_all_connections_bounded(Duration::from_secs(2))
        .unwrap()
        .require_confirmation()
        .unwrap();
    activate_agent_launch(&id, None);
    let error = stale.err().expect("desktop launch must reject the new CLI");
    assert_eq!(
        crate::acp::client::doctor_diagnostic_error(&error).code,
        "setup.configuration-conflict"
    );
}
