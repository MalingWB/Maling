use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};

use crate::config::AcpAdapterConfig;
use crate::process::{
    ManagedProcessGroup, background_command, find_executable_in_paths, resolved_child_path,
};

const REQUIRE_LOCAL_CLAUDE_ENV: &str = "GOLD_BAND_REQUIRE_LOCAL_CLAUDE";
#[cfg(windows)]
const ZCODE_BIN: &str = "ZCODE_BIN";
#[cfg(windows)]
const ZCODE_PROVIDER: &str = "zcode-acp";
const CLAUDE_CODE_META_KEY: &str = "claudeCode";
const DISABLE_BACKGROUND_TASKS_ENV: &str = "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS";
const MONITOR_TOOL: &str = "Monitor";
const THINKING_OPTION: &str = "thinking";
const THINKING_TYPE_ADAPTIVE: &str = "adaptive";
// Recent Claude models default thinking display to "omitted", which streams
// signature-only blocks and leaves the timeline silent while the model thinks.
const THINKING_DISPLAY_SUMMARIZED: &str = "summarized";

#[derive(Debug, thiserror::Error)]
#[error("{code}: {msg}")]
struct InvalidSessionOptions {
    code: &'static str,
    msg: String,
}

impl InvalidSessionOptions {
    fn expected(path: &str, kind: &str) -> Self {
        Self {
            code: "acp.invalid-session-options",
            msg: format!("expected {kind} at {path}"),
        }
    }
}

pub(crate) fn is_session_options_method(method: &str) -> bool {
    matches!(
        method,
        "session/new" | "session/load" | "session/resume" | "session/fork"
    )
}

/// Claude Code session options travel in `_meta.claudeCode.options`; only
/// adapters that negotiated the `claudeCode` extension at initialize accept
/// them, whatever provider id or launch command the user configured.
pub(crate) fn supports_claude_code_session_options(agent_capabilities: &Value) -> bool {
    agent_capabilities
        .pointer(&format!("/_meta/{CLAUDE_CODE_META_KEY}"))
        .is_some_and(Value::is_object)
}

pub(crate) fn apply_session_execution_policy(
    agent_capabilities: Option<&Value>,
    method: &str,
    params: &mut Value,
) -> Result<()> {
    apply_session_execution_policy_for_surface(agent_capabilities, method, params, false)
}

pub(crate) fn apply_session_execution_policy_for_surface(
    agent_capabilities: Option<&Value>,
    method: &str,
    params: &mut Value,
    allow_background: bool,
) -> Result<()> {
    if !is_session_options_method(method)
        || !agent_capabilities.is_some_and(supports_claude_code_session_options)
    {
        return Ok(());
    }
    let mut options = params;
    for key in ["_meta", CLAUDE_CODE_META_KEY, "options"] {
        let object = options
            .as_object_mut()
            .ok_or_else(|| InvalidSessionOptions::expected(key, "object"))?;
        options = object.entry(key).or_insert_with(|| json!({}));
    }
    let options = options
        .as_object_mut()
        .ok_or_else(|| InvalidSessionOptions::expected("options", "object"))?;
    if allow_background {
        options.entry(THINKING_OPTION).or_insert_with(|| {
            json!({
                "type": THINKING_TYPE_ADAPTIVE, "display": THINKING_DISPLAY_SUMMARIZED,
            })
        });
        return Ok(());
    }
    let tools = options
        .entry("disallowedTools")
        .or_insert_with(|| json!([]));
    let tools = tools
        .as_array_mut()
        .ok_or_else(|| InvalidSessionOptions::expected("disallowedTools", "array"))?;
    if !tools.iter().all(Value::is_string) {
        return Err(InvalidSessionOptions::expected("disallowedTools", "tool names").into());
    }
    if !tools.iter().any(|tool| tool == MONITOR_TOOL) {
        tools.push(json!(MONITOR_TOOL));
    }
    options.entry(THINKING_OPTION).or_insert_with(|| {
        json!({
            "type": THINKING_TYPE_ADAPTIVE,
            "display": THINKING_DISPLAY_SUMMARIZED,
        })
    });
    // Claude settings are applied after the child environment. Enforce the same
    // policy at both tiers so project settings cannot re-enable background work.
    let env = options.entry("env").or_insert_with(|| json!({}));
    let env = env
        .as_object_mut()
        .ok_or_else(|| InvalidSessionOptions::expected("env", "object"))?;
    env.insert(DISABLE_BACKGROUND_TASKS_ENV.to_string(), json!("1"));
    let settings = options.entry("settings").or_insert_with(|| json!({}));
    let settings = settings
        .as_object_mut()
        .ok_or_else(|| InvalidSessionOptions::expected("settings", "object"))?;
    let env = settings.entry("env").or_insert_with(|| json!({}));
    let env = env
        .as_object_mut()
        .ok_or_else(|| InvalidSessionOptions::expected("settings.env", "object"))?;
    env.insert(DISABLE_BACKGROUND_TASKS_ENV.to_string(), json!("1"));
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ResolvedAcpAdapter {
    pub adapter_id: String,
    pub display_name: String,
    pub command: String,
    pub args: Vec<String>,
}

/// Persisted `args` are already real process arguments: the editor splits
/// them on whitespace when saving. Launch must never split them again, or an
/// argument that legitimately contains whitespace (a script path, a `-c`
/// body) is turned into several arguments on every POSIX platform.
pub fn resolve_adapter(config: &AcpAdapterConfig) -> Result<ResolvedAcpAdapter> {
    adapter_with_args(config, config.args.clone())
}

fn adapter_with_args(config: &AcpAdapterConfig, args: Vec<String>) -> Result<ResolvedAcpAdapter> {
    ensure!(
        !config.command.trim().is_empty(),
        "ACP adapter command cannot be empty"
    );
    Ok(ResolvedAcpAdapter {
        adapter_id: config.command.clone(),
        display_name: config.display_name.clone(),
        command: config.command.clone(),
        args,
    })
}

/// The npm shim may use a different Node even when the shim itself is unchanged.
pub(crate) fn pin_dsh_backend(
    provider_id: &str,
    config: &mut AcpAdapterConfig,
) -> Result<Option<(PathBuf, PathBuf)>> {
    let Some(backend) = super::dsh::resolve(
        provider_id,
        Path::new(&config.command),
        &config.args,
        config.env.get("PATH").map(String::as_str),
    ) else {
        return Ok(None);
    };
    let node = dunce::canonicalize(&backend.node)?;
    config.command = node.to_string_lossy().into_owned();
    config.args = backend.args();
    Ok(Some((node, backend.manifest)))
}

/// A prepared launch already owns all backend selections, including the
/// absence of a CLI. Only raw adapters may make a selection during spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterLaunchMode {
    Raw {
        use_local_claude: bool,
        require_local_claude_executable: bool,
    },
    Prepared,
}

pub fn spawn_adapter(
    config: &AcpAdapterConfig,
    cwd: &Path,
    use_local_claude: bool,
    require_local_claude_executable: bool,
) -> Result<(ResolvedAcpAdapter, ManagedProcessGroup)> {
    spawn_adapter_for_provider(
        "",
        config,
        cwd,
        AdapterLaunchMode::Raw {
            use_local_claude,
            require_local_claude_executable,
        },
    )
}

pub(super) fn spawn_adapter_for_provider(
    provider_id: &str,
    config: &AcpAdapterConfig,
    cwd: &std::path::Path,
    mode: AdapterLaunchMode,
) -> Result<(ResolvedAcpAdapter, ManagedProcessGroup)> {
    // Prepared argv already contains individual arguments, including scripts
    // and absolute paths with spaces. Never split them a second time.
    let adapter = match mode {
        AdapterLaunchMode::Raw { .. } => resolve_adapter(config)?,
        AdapterLaunchMode::Prepared => adapter_with_args(config, config.args.clone())?,
    };
    let executable = platform_adapter_command(&adapter.command);
    let (use_local_claude, require_local_claude_executable, resolved_env) = match mode {
        AdapterLaunchMode::Raw {
            use_local_claude,
            require_local_claude_executable,
        } => (
            use_local_claude,
            require_local_claude_executable,
            std::borrow::Cow::Owned(resolved_adapter_env(&config.env)),
        ),
        AdapterLaunchMode::Prepared => (false, false, std::borrow::Cow::Borrowed(&config.env)),
    };
    let mut command = match crate::npx_cache::cached_launch(
        config,
        &adapter.args,
        cwd,
        &resolved_env,
    ) {
        Some(launch) => {
            tracing::debug!(script = %launch.script.display(), "launching cached npx adapter directly");
            let mut command = background_command(&launch.node);
            command.arg(&launch.script).args(&launch.args);
            command
        }
        None => {
            let path = resolved_env.get("PATH").map(String::as_str);
            let resolved = resolve_command_with_path(&executable, path);
            let dsh = match mode {
                AdapterLaunchMode::Raw { .. } => {
                    super::dsh::launch(provider_id, Path::new(&resolved), &adapter.args, path)
                }
                AdapterLaunchMode::Prepared => None,
            };
            dsh.unwrap_or_else(|| {
                let mut command = background_command(resolved);
                command.args(&adapter.args);
                command
            })
        }
    };
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in resolved_env.iter() {
        command.env(key, value);
    }
    #[cfg(windows)]
    if provider_id == ZCODE_PROVIDER
        && let Some(backend) = zcode_backend_for_env(cwd, &resolved_env)
    {
        match mode {
            AdapterLaunchMode::Raw { .. } => {
                command.env(ZCODE_BIN, backend);
            }
            AdapterLaunchMode::Prepared => {
                // A CLI may have appeared while this desktop-only request
                // was queued. Never run it under the old launch fingerprint.
                if resolved_env.get(ZCODE_BIN).map(Path::new) != Some(backend.as_path()) {
                    return Err(crate::onboarding::model::SetupError::new(
                        "setup.configuration-conflict",
                    )
                    .into());
                }
            }
        }
    }
    match local_claude_executable_for_env(use_local_claude, &resolved_env) {
        Some(claude_path) => {
            command.env("CLAUDE_CODE_EXECUTABLE", claude_path);
        }
        None if should_require_local_claude_resolution(
            use_local_claude,
            require_local_claude_executable,
            &resolved_env,
        ) =>
        {
            return Err(anyhow!(
                "local Claude executable is required but could not be resolved"
            ));
        }
        None => {}
    }
    let child = ManagedProcessGroup::spawn(&mut command).map_err(|error| {
        anyhow!(AcpAdapterStartFailed {
            command: executable.clone(),
            source: error,
        })
    })?;
    Ok((adapter, child))
}

#[derive(Debug)]
pub(crate) struct AcpAdapterStartFailed {
    pub command: String,
    pub source: std::io::Error,
}

impl std::fmt::Display for AcpAdapterStartFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "failed to start ACP adapter `{}`: {}",
            self.command, self.source
        )
    }
}

impl std::error::Error for AcpAdapterStartFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[cfg(windows)]
pub(crate) fn platform_adapter_command(command: &str) -> String {
    if command.eq_ignore_ascii_case("npx") {
        "npx.cmd".to_string()
    } else {
        command.to_string()
    }
}

#[cfg(not(windows))]
pub(crate) fn platform_adapter_command(command: &str) -> String {
    command.to_string()
}

#[cfg(windows)]
fn configured_zcode_bin(env: &BTreeMap<String, String>) -> Option<std::ffi::OsString> {
    env.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(ZCODE_BIN))
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| std::env::var_os(ZCODE_BIN))
}

#[cfg(windows)]
pub(crate) fn has_relative_zcode_backend(
    provider_id: &str,
    env: &BTreeMap<String, String>,
) -> bool {
    provider_id == ZCODE_PROVIDER
        && configured_zcode_bin(env).is_some_and(|value| {
            let path = Path::new(&value);
            path.is_relative() && path.components().count() > 1
        })
}

// Prepared launches carry one absolute selection to both Doctor and the
// pool. No selection means the bridge keeps its own desktop discovery.
#[cfg(windows)]
pub(crate) fn pin_zcode_backend(
    provider_id: &str,
    cwd: &Path,
    env: &mut BTreeMap<String, String>,
) -> Result<Option<PathBuf>> {
    if provider_id != ZCODE_PROVIDER {
        return Ok(None);
    }
    let path = zcode_backend_for_env(cwd, env).or_else(|| {
        // Explicit JS paths and custom backends are consumed by the bridge.
        // Preserve that choice without resolving arbitrary commands on PATH.
        let configured = configured_zcode_bin(env)?;
        let path = Path::new(&configured);
        (path.is_absolute() || path.components().count() > 1).then(|| cwd.join(path))
    });
    let Some(path) = path else {
        return Ok(None);
    };
    // Canonicalize existing files so the normalized desktop scope and the
    // original repository path agree. Leave a configured missing binary to
    // the bridge, as with the raw-adapter invocation.
    let path = dunce::canonicalize(&path).or_else(|_| std::path::absolute(path))?;
    let value = path.to_str().ok_or_else(|| anyhow!("agent.probe-failed"))?;
    env.retain(|key, _| !key.eq_ignore_ascii_case(ZCODE_BIN));
    env.insert(ZCODE_BIN.to_owned(), value.to_owned());
    Ok(Some(path))
}

// The ZCode bridge spawns the backend without a shell. On Windows an npm
// launcher is a script, while the package's JS bin is a supported ZCODE_BIN.
#[cfg(windows)]
fn zcode_backend_for_env(cwd: &Path, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    const CLI_NAME: &str = "zcode";
    let configured = configured_zcode_bin(env);
    let selected = Path::new(
        configured
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or(OsStr::new(CLI_NAME)),
    );
    if !selected
        .file_stem()?
        .to_str()?
        .eq_ignore_ascii_case(CLI_NAME)
    {
        return None;
    }
    let name = selected.to_str()?;
    let executable = if command_requires_path_lookup(name) {
        find_executable_in_paths(name, configured_path(env).map(OsStr::new))?
    } else {
        cwd.join(selected)
    };
    match executable.extension().and_then(OsStr::to_str) {
        Some(ext) if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com") => {
            Some(executable)
        }
        Some("js" | "mjs" | "cjs") => None,
        _ => {
            super::npm::resolve(&executable, "zcode-community-cli", CLI_NAME).map(|bin| bin.script)
        }
    }
}

pub(crate) fn resolved_adapter_env(
    config_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = config_env.clone();
    let configured_path = configured_path(&env);
    if let Some(path) = resolved_child_path(configured_path.map(OsStr::new)) {
        remove_configured_path_keys(&mut env);
        env.insert("PATH".to_string(), path.to_string_lossy().into_owned());
    }
    env
}

fn configured_path(env: &BTreeMap<String, String>) -> Option<&str> {
    #[cfg(windows)]
    return env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.as_str());

    #[cfg(not(windows))]
    env.get("PATH").map(String::as_str)
}

fn remove_configured_path_keys(env: &mut BTreeMap<String, String>) {
    #[cfg(windows)]
    env.retain(|key, _| !key.eq_ignore_ascii_case("PATH"));

    #[cfg(not(windows))]
    {
        env.remove("PATH");
    }
}

pub(crate) fn resolve_command_with_path(command: &str, path: Option<&str>) -> String {
    if !command_requires_path_lookup(command) {
        return command.to_string();
    }
    find_executable_in_paths(command, path.map(OsStr::new))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| command.to_string())
}

pub(crate) fn local_claude_executable_for_env(
    use_local_claude: bool,
    resolved_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    if !use_local_claude || resolved_env.contains_key("CLAUDE_CODE_EXECUTABLE") {
        return None;
    }
    resolve_local_claude_executable(resolved_env.get("PATH").map(String::as_str))
}

pub(crate) fn should_require_local_claude_resolution(
    use_local_claude: bool,
    require_local_claude_executable: bool,
    resolved_env: &BTreeMap<String, String>,
) -> bool {
    use_local_claude
        && !resolved_env.contains_key("CLAUDE_CODE_EXECUTABLE")
        && (require_local_claude_executable
            || require_local_claude_env_enabled(resolved_env.get(REQUIRE_LOCAL_CLAUDE_ENV)))
}

fn require_local_claude_env_enabled(config_value: Option<&String>) -> bool {
    if let Some(value) = config_value {
        return bool_flag_enabled(value);
    }
    std::env::var(REQUIRE_LOCAL_CLAUDE_ENV)
        .ok()
        .is_some_and(|value| bool_flag_enabled(&value))
}

fn bool_flag_enabled(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true")
}

fn resolve_local_claude_executable(path: Option<&str>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        resolve_local_claude_executable_windows(path)
    }
    #[cfg(not(windows))]
    {
        find_executable_in_paths("claude", path.map(OsStr::new))
    }
}

#[cfg(windows)]
fn resolve_local_claude_executable_windows(path: Option<&str>) -> Option<PathBuf> {
    let path_var = path?;
    for dir in std::env::split_paths(OsStr::new(path_var)) {
        let native = dir.join("claude.exe");
        if native.is_file() {
            return Some(native);
        }

        let cmd = dir.join("claude.cmd");
        if let Some(native) = resolve_windows_cmd_to_exe(&cmd) {
            return Some(native);
        }
    }
    None
}

#[cfg(windows)]
fn resolve_windows_cmd_to_exe(cmd_path: &Path) -> Option<PathBuf> {
    if !cmd_path.is_file()
        || !cmd_path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("cmd"))
    {
        return None;
    }

    let contents = std::fs::read_to_string(cmd_path).ok()?;
    let cmd_dir = cmd_path.parent()?;
    for line in contents.lines().rev() {
        if let Some(path) = resolve_cmd_line_exe_reference(line, cmd_dir) {
            return Some(path);
        }
    }
    None
}

#[cfg(windows)]
fn resolve_cmd_line_exe_reference(line: &str, cmd_dir: &Path) -> Option<PathBuf> {
    let lower = line.to_ascii_lowercase();
    let token_start = lower.find("%dp0%").or_else(|| lower.find("%~dp0"))?;
    let exe_end = lower[token_start..].find(".exe")? + token_start + ".exe".len();
    let raw = extract_cmd_path_reference(line, token_start, exe_end);
    let raw_lower = raw.to_ascii_lowercase();
    let token = if raw_lower.contains("%dp0%") {
        "%dp0%"
    } else if raw_lower.contains("%~dp0") {
        "%~dp0"
    } else {
        return None;
    };
    let token_index = raw_lower.find(token)?;
    let suffix = &raw[token_index + token.len()..];
    let suffix = suffix.trim_start_matches(['\\', '/']);
    let resolved = if suffix.is_empty() {
        cmd_dir.to_path_buf()
    } else {
        cmd_dir.join(suffix)
    };
    resolved.is_file().then_some(resolved)
}

#[cfg(windows)]
fn extract_cmd_path_reference(line: &str, token_start: usize, exe_end: usize) -> &str {
    if let Some(quote_start) = line[..token_start].rfind('"')
        && let Some(quote_end) = line[exe_end..].find('"')
    {
        return &line[quote_start + 1..exe_end + quote_end];
    }
    &line[token_start..exe_end]
}

fn command_requires_path_lookup(command: &str) -> bool {
    let path = Path::new(command);
    !path.is_absolute() && path.components().count() == 1
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolve_adapter_keeps_configured_arguments_as_argv() {
        let config = AcpAdapterConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "read fixture".into()],
            display_name: "Fixture".into(),
            env: Default::default(),
        };
        let resolved = super::resolve_adapter(&config).unwrap();
        assert_eq!(resolved.args, vec!["-c", "read fixture"]);
    }

    use super::{
        apply_session_execution_policy, local_claude_executable_for_env, resolve_command_with_path,
        resolve_local_claude_executable, should_require_local_claude_resolution, spawn_adapter,
    };
    use crate::config::AcpAdapterConfig;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::fs;
    use tempfile::tempdir;

    fn claude_code_capabilities() -> Value {
        json!({ "_meta": { "claudeCode": { "promptQueueing": true } } })
    }

    #[test]
    fn direct_session_policy_allows_background_without_changing_workflow_defaults() {
        for method in [
            "session/new",
            "session/load",
            "session/resume",
            "session/fork",
        ] {
            let mut params = json!({"cwd":"D:/work"});
            super::apply_session_execution_policy_for_surface(
                Some(&claude_code_capabilities()),
                method,
                &mut params,
                true,
            )
            .unwrap();
            let options = params.pointer("/_meta/claudeCode/options").unwrap();
            assert!(options.get("disallowedTools").is_none());
            assert!(options.get("env").is_none());
            assert_eq!(options["thinking"]["type"], "adaptive");
            apply_session_execution_policy(Some(&claude_code_capabilities()), method, &mut params)
                .unwrap();
            assert_eq!(
                params.pointer("/_meta/claudeCode/options/disallowedTools"),
                Some(&json!(["Monitor"]))
            );
        }
    }

    #[test]
    fn session_policy_follows_negotiated_claude_code_capability() {
        let mut params = json!({ "cwd": "D:/work" });
        apply_session_execution_policy(
            Some(&claude_code_capabilities()),
            "session/new",
            &mut params,
        )
        .unwrap();

        let options = params.pointer("/_meta/claudeCode/options").unwrap();
        assert_eq!(options["disallowedTools"], json!(["Monitor"]));
        assert_eq!(options["env"]["CLAUDE_CODE_DISABLE_BACKGROUND_TASKS"], "1");
        assert_eq!(
            options["settings"]["env"]["CLAUDE_CODE_DISABLE_BACKGROUND_TASKS"],
            "1"
        );
        assert_eq!(
            options["thinking"],
            json!({ "type": "adaptive", "display": "summarized" })
        );
    }

    #[test]
    fn session_policy_skips_adapters_without_claude_code_capability() {
        for capabilities in [
            None,
            Some(json!({})),
            Some(json!({ "_meta": { "claudeCode": true } })),
        ] {
            let mut params = json!({ "cwd": "D:/work" });
            apply_session_execution_policy(capabilities.as_ref(), "session/new", &mut params)
                .unwrap();
            assert_eq!(params, json!({ "cwd": "D:/work" }));
        }
    }

    #[test]
    fn session_policy_only_touches_session_options_methods() {
        let mut params = json!({ "sessionId": "s1", "prompt": [] });
        apply_session_execution_policy(
            Some(&claude_code_capabilities()),
            "session/prompt",
            &mut params,
        )
        .unwrap();
        assert_eq!(params, json!({ "sessionId": "s1", "prompt": [] }));
    }

    #[test]
    fn session_policy_keeps_caller_thinking_and_merges_disallowed_tools() {
        let mut params = json!({
            "_meta": { "claudeCode": { "options": {
                "thinking": { "type": "disabled" },
                "disallowedTools": ["WebFetch", "Monitor"],
            } } }
        });
        apply_session_execution_policy(
            Some(&claude_code_capabilities()),
            "session/resume",
            &mut params,
        )
        .unwrap();

        let options = params.pointer("/_meta/claudeCode/options").unwrap();
        assert_eq!(options["thinking"], json!({ "type": "disabled" }));
        assert_eq!(options["disallowedTools"], json!(["WebFetch", "Monitor"]));
    }

    #[test]
    fn resolve_command_uses_resolved_path() {
        let temp = tempdir().unwrap();
        let adapter_bin = temp.path().join("adapter-bin");
        fs::create_dir_all(&adapter_bin).unwrap();
        let executable_name = if cfg!(windows) { "npx.exe" } else { "npx" };
        fs::write(adapter_bin.join(executable_name), "native-binary").unwrap();

        let path = std::env::join_paths([adapter_bin.clone()]).unwrap();
        let resolved = resolve_command_with_path("npx", Some(path.to_str().unwrap()));

        assert_eq!(
            resolved,
            adapter_bin.join(executable_name).to_string_lossy()
        );
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_prefers_native_exe_on_windows() {
        let temp = tempdir().unwrap();
        fs::write(temp.path().join("claude.exe"), "").unwrap();
        fs::write(temp.path().join("claude.cmd"), "").unwrap();
        fs::write(temp.path().join("claude"), "").unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, Some(temp.path().join("claude.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_resolves_npm_package_binary_on_windows() {
        let temp = tempdir().unwrap();
        let cmd_path = temp.path().join("claude.cmd");
        fs::write(temp.path().join("claude"), "").unwrap();
        let npm_bin = temp
            .path()
            .join("node_modules/@anthropic-ai/claude-code/bin");
        fs::create_dir_all(&npm_bin).unwrap();
        fs::write(npm_bin.join("claude.exe"), "").unwrap();
        fs::write(
            cmd_path,
            r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0
"%dp0%\node_modules\@anthropic-ai\claude-code\bin\claude.exe"   %*
"#,
        )
        .unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, Some(npm_bin.join("claude.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_env_uses_npm_package_binary_on_windows() {
        let temp = tempdir().unwrap();
        let cmd_path = temp.path().join("claude.cmd");
        fs::write(temp.path().join("claude"), "").unwrap();
        let npm_bin = temp
            .path()
            .join("node_modules/@anthropic-ai/claude-code/bin");
        fs::create_dir_all(&npm_bin).unwrap();
        fs::write(npm_bin.join("claude.exe"), "").unwrap();
        fs::write(
            cmd_path,
            r#""%dp0%\node_modules\@anthropic-ai\claude-code\bin\claude.exe"   %*"#,
        )
        .unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let env = BTreeMap::from([("PATH".to_string(), path.to_string_lossy().into_owned())]);
        let resolved = local_claude_executable_for_env(true, &env);

        assert_eq!(resolved, Some(npm_bin.join("claude.exe")));
    }

    #[test]
    fn local_claude_env_respects_override_and_disabled_flag() {
        let env = BTreeMap::from([(
            "CLAUDE_CODE_EXECUTABLE".to_string(),
            "/custom/claude".to_string(),
        )]);

        assert!(local_claude_executable_for_env(true, &env).is_none());
        assert!(local_claude_executable_for_env(false, &BTreeMap::new()).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_requires_windows_shim_before_using_npm_binary() {
        let temp = tempdir().unwrap();
        let npm_bin = temp
            .path()
            .join("node_modules/@anthropic-ai/claude-code/bin");
        fs::create_dir_all(&npm_bin).unwrap();
        fs::write(npm_bin.join("claude.exe"), "").unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, None);
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_skips_bare_windows_shim_without_cmd_wrapper() {
        let temp = tempdir().unwrap();
        fs::write(temp.path().join("claude"), "").unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, None);
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_skips_cmd_wrapper_when_target_is_missing() {
        let temp = tempdir().unwrap();
        fs::write(
            temp.path().join("claude.cmd"),
            r#""%dp0%\node_modules\@anthropic-ai\claude-code\bin\claude.exe"   %*"#,
        )
        .unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, None);
    }

    #[cfg(windows)]
    #[test]
    fn local_claude_resolves_cmd_wrapper_with_tilde_dp0_token() {
        let temp = tempdir().unwrap();
        let npm_bin = temp
            .path()
            .join("node_modules/@anthropic-ai/claude-code/bin");
        fs::create_dir_all(&npm_bin).unwrap();
        fs::write(npm_bin.join("claude.exe"), "").unwrap();
        fs::write(
            temp.path().join("claude.cmd"),
            r#"%~dp0\node_modules\@anthropic-ai\claude-code\bin\claude.exe %*"#,
        )
        .unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, Some(npm_bin.join("claude.exe")));
    }

    #[cfg(not(windows))]
    #[test]
    fn local_claude_uses_path_entry_on_unix() {
        let temp = tempdir().unwrap();
        fs::write(temp.path().join("claude"), "").unwrap();

        let path = std::env::join_paths([temp.path()]).unwrap();
        let resolved = resolve_local_claude_executable(path.to_str());

        assert_eq!(resolved, Some(temp.path().join("claude")));
    }

    #[test]
    fn prepared_adapter_preserves_script_and_argv_with_spaces() {
        let temp = tempdir().unwrap();
        let node = crate::process::find_executable_in_paths(
            if cfg!(windows) { "node.exe" } else { "node" },
            std::env::var_os("PATH").as_deref(),
        )
        .expect("Node is required for the ACP fixture");
        let manifest = temp.path().join("npm prefix/package.json");
        let config = AcpAdapterConfig {
            command: node.to_str().unwrap().to_owned(),
            args: vec![
                "--input-type=commonjs".into(),
                "-e".into(),
                "const fs = require('node:fs'); fs.writeFileSync('argv.json', JSON.stringify(process.argv.slice(1)))".into(),
                "--".into(),
                manifest.to_str().unwrap().to_owned(),
                "two  spaces".into(),
                String::new(),
            ],
            display_name: "Synthetic".into(),
            env: BTreeMap::from([("NODE_OPTIONS".into(), String::new())]),
        };
        let (_, mut child) = super::spawn_adapter_for_provider(
            "deepseek-harness",
            &config,
            temp.path(),
            super::AdapterLaunchMode::Prepared,
        )
        .unwrap();
        let status = child
            .wait_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .expect("synthetic argv recorder did not exit");
        assert!(status.success(), "argv recorder exited with {status}");
        let received: Vec<String> =
            serde_json::from_slice(&fs::read(temp.path().join("argv.json")).unwrap()).unwrap();
        assert_eq!(received, &config.args[4..]);
    }

    #[test]
    fn spawn_adapter_error_includes_os_failure_details() {
        let temp = tempdir().unwrap();
        let config = AcpAdapterConfig {
            command: "missing-acp-command-for-test".to_string(),
            args: Vec::new(),
            display_name: "Missing".to_string(),
            env: Default::default(),
        };

        let error = spawn_adapter(&config, temp.path(), false, false).unwrap_err();
        let message = error.to_string();

        assert!(message.contains("missing-acp-command-for-test"));
        assert_ne!(
            message,
            "failed to start ACP adapter `missing-acp-command-for-test`"
        );
    }

    #[cfg(windows)]
    #[test]
    fn zcode_bridge_receives_the_selected_npm_backend_entry() {
        let temp = tempdir().unwrap();
        let modules = temp.path().join("npm prefix").join("node_modules");
        let bin = modules.join(".bin");
        let package = modules.join("zcode-community-cli");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(package.join("dist")).unwrap();
        let script = package.join("dist").join("zcode.cjs");
        fs::write(&script, "// fixture").unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"name":"zcode-community-cli","bin":{"zcode":"dist/zcode.cjs"}}"#,
        )
        .unwrap();
        let shim = bin.join("zcode.cmd");
        fs::write(&shim, r#""%dp0%\..\zcode-community-cli\dist\zcode.cjs" %*"#).unwrap();
        let bare_shim = bin.join("zcode");
        fs::write(
            &bare_shim,
            "#!/bin/sh\nnode \"$basedir/../zcode-community-cli/dist/zcode.cjs\" \"$@\"",
        )
        .unwrap();
        let bridge = temp.path().join("zcode-acp-server.cmd");
        fs::write(
            &bridge,
            "@echo off\r\nif /I \"%ZCODE_BIN%\"==\"%EXPECTED_BACKEND%\" exit /b 0\r\nexit /b 9\r\n",
        )
        .unwrap();
        let mut config = AcpAdapterConfig {
            command: bridge.display().to_string(),
            args: vec![],
            display_name: "ZCode".into(),
            env: BTreeMap::from([("PATH".into(), bin.display().to_string())]),
        };
        let custom = temp.path().join("company backend.cjs");
        let native = bin.join("zcode.exe");
        for (configured, expected) in [
            (String::new(), &script),
            ("zcode".to_owned(), &script),
            (shim.display().to_string(), &script),
            (bare_shim.display().to_string(), &script),
            (custom.display().to_string(), &custom),
            (native.display().to_string(), &native),
        ] {
            config.env.insert("ZCODE_BIN".into(), configured.clone());
            config
                .env
                .insert("EXPECTED_BACKEND".into(), expected.display().to_string());
            let (_, mut child) = super::spawn_adapter_for_provider(
                "zcode-acp",
                &config,
                temp.path(),
                super::AdapterLaunchMode::Raw {
                    use_local_claude: false,
                    require_local_claude_executable: false,
                },
            )
            .unwrap();
            assert!(
                child.wait().unwrap().success(),
                "backend configured as {configured}"
            );
        }
        fs::write(&native, "native fixture").unwrap();
        config.env.insert("ZCODE_BIN".into(), String::new());
        assert_eq!(
            super::zcode_backend_for_env(temp.path(), &config.env),
            Some(native)
        );
    }

    #[test]
    fn local_claude_resolution_can_be_required_by_config() {
        let temp = tempdir().unwrap();
        let env = BTreeMap::from([(
            "PATH".to_string(),
            temp.path().to_string_lossy().into_owned(),
        )]);

        assert!(should_require_local_claude_resolution(true, true, &env));
    }
}
