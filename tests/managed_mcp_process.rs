// Regression for the shared managed-process boundary. This subprocess is an
// isolated MCP server, intentionally still running when initialize fails.
use camino::Utf8Path;
use gold_band::{
    config::{McpServerConfig, McpTransportConfig, SettingsConfig},
    mcp::McpManager,
    storage::save_settings_file,
};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::PathBuf,
    time::Duration,
};

const FIXTURE: &str = "GOLD_BAND_MCP_ERROR_FIXTURE";
const LEASE: &str = "server.lease";
const WATCHDOG: &str = "watchdog";

#[test]
#[ignore]
fn stdio_mcp_error_fixture() {
    let Some(home) = std::env::var_os(FIXTURE) else {
        return;
    };
    assert_eq!(std::env::var_os("GOLD_BAND_HOME"), Some(home.clone()));
    let dir = PathBuf::from(home);
    let lease = File::create_new(dir.join(LEASE)).unwrap();
    fs2::FileExt::try_lock_exclusive(&lease).unwrap();
    let mut request = String::new();
    std::io::stdin().read_line(&mut request).unwrap();
    let message: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(message["method"], "initialize");
    println!(
        "\n{}",
        serde_json::json!({
            "id": message["id"], "jsonrpc":"2.0",
            "error":{"code":-32603,"message":"isolated MCP failure"}
        })
    );
    std::io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(8));
    File::create_new(dir.join(WATCHDOG)).unwrap();
}

#[test]
fn mcp_protocol_failure_releases_server_and_preserves_original_error() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(temp.path()).unwrap();
    let path = dir.join("settings.json");
    let settings = SettingsConfig {
        context_servers: Some(vec![McpServerConfig {
            id: "fixture".to_string(),
            name: "Fixture".to_string(),
            enabled: true,
            managed: false,
            help_message: None,
            transport: McpTransportConfig::Stdio {
                command: std::env::current_exe().unwrap().to_str().unwrap().into(),
                args: [
                    "--exact",
                    "stdio_mcp_error_fixture",
                    "--ignored",
                    "--nocapture",
                ]
                .map(String::from)
                .to_vec(),
                env: BTreeMap::from([
                    (FIXTURE.into(), dir.to_string()),
                    ("GOLD_BAND_HOME".into(), dir.to_string()),
                ]),
            },
        }]),
        ..Default::default()
    };
    save_settings_file(&path, &settings).unwrap();
    let manager = McpManager::new(path);
    let Err(error) = manager.check_health("fixture") else {
        panic!("failed initialize published healthy")
    };
    assert!(
        format!("{error:#}").contains("isolated MCP failure"),
        "{error:#}"
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(LEASE))
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).expect("server still retained its process lease");
    assert!(
        !dir.join(WATCHDOG).exists(),
        "server outlived the shutdown path"
    );
}
