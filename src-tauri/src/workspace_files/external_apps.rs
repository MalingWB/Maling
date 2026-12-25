//! Tauri commands for "打开方式": which installed editors/IDEs can open a workspace file, with
//! which arguments, and the user's custom commands. Detection spawns `--version` probes, so it runs
//! in the blocking pool behind a shared 60 s cache and never on the first-screen critical path.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gold_band::external_apps::{
    CustomApp, CustomAppError, DetectedEntry, DetectionCache, ExternalAppPreferences, LaunchTarget,
    RealEnv, RealVersionProbe, custom_app_id, detect_all, resolve_launch, validate_custom_app,
};
use serde::{Deserialize, Serialize};
use tauri::State;

use super::runtime::WorkspaceFileRuntime;
use super::{paths, resolve_workspace_root};
use crate::commands::CommandErrorVm;
use crate::commands::{CommandResult, spawn_blocking_command};
use crate::state::DesktopState;

/// Shared detection cache for every "打开方式" menu, plus the executable icons already read.
#[derive(Default)]
pub struct ExternalAppRegistry {
    cache: Mutex<DetectionCache>,
    /// Base64 PNG per executable path; `None` records an executable without a readable icon.
    icons: Mutex<std::collections::HashMap<String, Option<String>>>,
}

const PREFERENCE_KEY: &str = "externalApps";
const PREFERENCE_SCHEMA_VERSION: u64 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomAppVm {
    pub id: String,
    pub label: String,
    pub executable: String,
    /// Space-separated argument template using `{file}` `{line}` `{column}` `{folder}` `{project}`.
    pub argument_template: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAppPreferencesVm {
    pub hidden: Vec<String>,
    pub order: Vec<String>,
    pub custom: Vec<CustomAppVm>,
}

impl ExternalAppPreferencesVm {
    fn to_model(&self) -> ExternalAppPreferences {
        ExternalAppPreferences {
            hidden: self.hidden.clone(),
            order: self.order.clone(),
            custom: self
                .custom
                .iter()
                .map(|custom| CustomApp {
                    id: custom.id.clone(),
                    label: custom.label.clone(),
                    executable: custom.executable.clone(),
                    argument_template: gold_band::external_apps::parse_argument_template(
                        &custom.argument_template,
                    ),
                })
                .collect(),
        }
    }
}

fn preferences_from_state(state: &gold_band::config::StateConfig) -> ExternalAppPreferencesVm {
    let Some(value) = state.preferences.get(PREFERENCE_KEY) else {
        return ExternalAppPreferencesVm::default();
    };
    parse_preferences(value).unwrap_or_default()
}

fn parse_preferences(value: &serde_json::Value) -> Option<ExternalAppPreferencesVm> {
    let schema_version = value
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)?;
    if schema_version != PREFERENCE_SCHEMA_VERSION {
        return None;
    }
    let prefs: ExternalAppPreferencesVm = serde_json::from_value(value.clone()).ok()?;
    Some(ExternalAppPreferencesVm {
        hidden: prefs.hidden,
        order: prefs.order,
        custom: prefs
            .custom
            .into_iter()
            .map(|custom| {
                // (body unchanged; the closure below returns the value directly)
                let id = if custom.id.trim().is_empty() {
                    custom_app_id(&custom.label)
                } else {
                    custom.id
                };
                let argument_template = if custom.argument_template.trim().is_empty() {
                    "{file}".to_string()
                } else {
                    custom.argument_template
                };
                CustomAppVm {
                    id,
                    label: custom.label,
                    executable: custom.executable,
                    argument_template,
                }
            })
            .collect(),
    })
}

fn preferences_value(prefs: &ExternalAppPreferencesVm) -> serde_json::Value {
    let mut value = serde_json::to_value(prefs).unwrap_or(serde_json::Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "schemaVersion".to_string(),
            serde_json::Value::from(PREFERENCE_SCHEMA_VERSION),
        );
    }
    value
}

fn load_preferences(state: &DesktopState) -> CommandResult<ExternalAppPreferencesVm> {
    let app = state.app().map_err(crate::commands::command_error)?;
    let prefs = app.load_state().map_err(crate::commands::command_error)?;
    Ok(preferences_from_state(&prefs))
}

fn custom_app_error(error: CustomAppError) -> CommandErrorVm {
    CommandErrorVm::new(
        "workspace-file.external-app-invalid",
        serde_json::json!({ "reason": error.reason() }),
    )
}

fn normalized_input(mut input: ExternalAppPreferencesVm) -> ExternalAppPreferencesVm {
    for custom in &mut input.custom {
        if custom.id.trim().is_empty() {
            custom.id = custom_app_id(&custom.label);
        }
        if custom.argument_template.trim().is_empty() {
            custom.argument_template = "{file}".to_string();
        }
    }
    input
}

fn validate_preferences(input: &ExternalAppPreferencesVm) -> CommandResult<()> {
    let model = input.to_model();
    for custom in &model.custom {
        validate_custom_app(custom, &model).map_err(custom_app_error)?;
    }
    // `hidden` and `order` may legitimately overlap (a reordered app can be hidden later); only a
    // duplicate inside one list, or a custom id that shadows a built-in app, is invalid.
    let duplicated = |ids: &[&String]| {
        let mut seen = std::collections::HashSet::new();
        ids.iter().any(|id| !seen.insert((*id).clone()))
    };
    let custom_ids = input
        .custom
        .iter()
        .map(|custom| &custom.id)
        .collect::<Vec<_>>();
    let builtin_ids = gold_band::external_apps::BUILTIN_APPS
        .iter()
        .map(|app| app.id);
    if duplicated(&input.hidden.iter().collect::<Vec<_>>())
        || duplicated(&input.order.iter().collect::<Vec<_>>())
        || duplicated(&custom_ids)
        || input
            .custom
            .iter()
            .any(|custom| builtin_ids.clone().any(|id| id == custom.id))
    {
        return Err(CommandErrorVm::new(
            "workspace-file.external-app-invalid",
            serde_json::json!({ "reason": "duplicate-id" }),
        ));
    }
    Ok(())
}

/// Lists every catalog entry and custom command with its availability on this machine.
#[tauri::command]
pub async fn list_external_apps(
    registry: State<'_, ExternalAppRegistry>,
    state: State<'_, DesktopState>,
    force_refresh: Option<bool>,
) -> CommandResult<Vec<DetectedEntry>> {
    detect(
        registry.inner(),
        state.inner(),
        force_refresh.unwrap_or(false),
    )
    .await
}

async fn detect(
    registry: &ExternalAppRegistry,
    state: &DesktopState,
    force_refresh: bool,
) -> CommandResult<Vec<DetectedEntry>> {
    if !force_refresh
        && let Ok(cache) = registry.cache.lock()
        && let Some(entries) = cache.get()
    {
        return Ok(entries.to_vec());
    }
    let prefs = load_preferences(state)?;
    let model = prefs.to_model();
    let entries = spawn_blocking_command(move || {
        Ok(detect_all(&RealEnv, &RealVersionProbe::default(), &model))
    })
    .await?;
    let mut cache = registry.cache.lock().map_err(|_| {
        CommandErrorVm::new(
            "workspace-file.external-app-unavailable",
            serde_json::json!({ "appId": "" }),
        )
    })?;
    cache.install(entries.clone());
    Ok(entries)
}

#[tauri::command]
pub fn get_external_app_preferences(
    state: State<'_, DesktopState>,
) -> CommandResult<ExternalAppPreferencesVm> {
    load_preferences(state.inner())
}

/// The application's own icon (base64 PNG) as the shell shows its executable, so every installed
/// product and every custom command carries its real mark instead of a brand family placeholder.
/// The executable is the one detection or the saved preferences already name for `app_id`; the
/// webview never passes a path. `None` when the app is not installed or has no readable icon.
#[tauri::command]
pub async fn external_app_icon(
    registry: State<'_, ExternalAppRegistry>,
    state: State<'_, DesktopState>,
    app_id: String,
) -> CommandResult<Option<String>> {
    let entries = detect(registry.inner(), state.inner(), false).await?;
    let executable = entries
        .iter()
        .find(|entry| entry.id == app_id)
        .and_then(|entry| entry.executable.clone())
        .or_else(|| {
            load_preferences(state.inner())
                .ok()?
                .custom
                .into_iter()
                .find(|custom| custom.id == app_id)
                .map(|custom| custom.executable)
        });
    let Some(executable) = executable else {
        return Ok(None);
    };
    if let Ok(icons) = registry.icons.lock()
        && let Some(cached) = icons.get(&executable)
    {
        return Ok(cached.clone());
    }
    let path = PathBuf::from(&executable);
    let icon = spawn_blocking_command(move || {
        Ok(super::external_app_executable::executable_icon_base64(
            &path,
        ))
    })
    .await?;
    if let Ok(mut icons) = registry.icons.lock() {
        icons.insert(executable, icon.clone());
    }
    Ok(icon)
}

/// The publisher's name for an executable the user just picked ("Visual Studio Code", "记事本"),
/// so a custom command needs no typed label. Reading version resources never runs the file.
#[tauri::command]
pub async fn describe_executable(path: String) -> CommandResult<Option<String>> {
    let path = PathBuf::from(path);
    spawn_blocking_command(move || {
        Ok(super::external_app_executable::executable_description(
            &path,
        ))
    })
    .await
}

/// Where the picker for a custom command opens: the user's Desktop, where shortcuts live, rather
/// than the system directory a bare dialog starts in.
#[tauri::command]
pub fn external_app_picker_directory() -> Option<String> {
    desktop_directory().map(|path| paths::display_path(&path))
}

#[cfg(windows)]
fn desktop_directory() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    // SAFETY: the shell allocates the path for the caller, who frees it through CoTaskMemFree.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.as_ptr() as *const std::ffi::c_void));
        text.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn desktop_directory() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Desktop"))
}

/// Replaces the whole preference document (hidden ids, ordering, custom commands); all-or-nothing so
/// an invalid custom command never leaves a partial write.
#[tauri::command]
pub fn save_external_app_preferences(
    registry: State<'_, ExternalAppRegistry>,
    state: State<'_, DesktopState>,
    input: ExternalAppPreferencesVm,
) -> CommandResult<ExternalAppPreferencesVm> {
    let input = normalized_input(input);
    validate_preferences(&input)?;
    let value = preferences_value(&input);
    let app = state.app().map_err(crate::commands::command_error)?;
    app.with_state(|app_state| {
        app_state
            .preferences
            .insert(PREFERENCE_KEY.to_string(), value.clone());
        (true, ())
    })
    .map_err(crate::commands::command_error)?;
    if let Ok(mut cache) = registry.cache.lock() {
        cache.invalidate();
    }
    Ok(input)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenWithExternalAppInput {
    pub app_id: String,
    pub project_id: String,
    #[serde(default)]
    pub workspace_path: Option<String>,
    pub canonical_path: String,
    #[serde(default)]
    pub external_access_token: Option<String>,
    /// 1-based line to open at; omitted for an unpositioned open.
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub column: Option<u32>,
}

/// Opens a workspace file (or directory) in the requested external application. The path goes
/// through the same root / external-grant authorization as reading it; the application is launched
/// through `background_command` with an argument array (never a shell string).
#[tauri::command]
pub async fn open_with_external_app(
    registry: State<'_, ExternalAppRegistry>,
    runtime: State<'_, WorkspaceFileRuntime>,
    state: State<'_, DesktopState>,
    input: OpenWithExternalAppInput,
) -> CommandResult<()> {
    let root = resolve_workspace_root(
        state.inner(),
        runtime.inner(),
        &input.project_id,
        input.workspace_path.as_deref(),
    )
    .await?;
    let entries = detect(registry.inner(), state.inner(), false).await?;
    let prefs = load_preferences(state.inner())?.to_model();
    let app_id = input.app_id.clone();
    let (line, column) = (
        input.line.filter(|line| *line > 0),
        input.column.filter(|column| *column > 0),
    );
    let file_runtime = runtime.inner().clone();
    spawn_blocking_command(move || {
        let path = super::system_open_target(
            &file_runtime,
            &root.project_id,
            &root.path,
            Path::new(&input.canonical_path),
            input.external_access_token.as_deref(),
        )?;
        // IDEs that need a project get the workspace root when the target is inside it, else the
        // file's own directory; external files (opened through a grant) have no workspace root.
        let project_dir = if paths::path_is_within(&path, &root.path) {
            Some(root.path.clone())
        } else {
            path.parent().map(Path::to_path_buf)
        };
        let target = launch_target_for(path, project_dir, line, column);
        let launch = resolve_launch(&app_id, &target, &entries, &prefs).map_err(|error| {
            CommandErrorVm::new(error.code(), serde_json::json!({ "appId": error.app_id() }))
        })?;
        launch_editor(launch, target.project_dir.as_deref())
    })
    .await
}

/// Editors receive the path a user would type ([`paths::display_path`]), never the `\\?\`
/// verbatim form Windows canonicalization yields: VS Code's URI parsing and the JetBrains
/// launchers do not resolve that prefix, so the application opens without the file.
fn launch_target_for(
    path: PathBuf,
    project_dir: Option<PathBuf>,
    line: Option<u32>,
    column: Option<u32>,
) -> LaunchTarget {
    LaunchTarget {
        is_directory: path.is_dir(),
        path: PathBuf::from(paths::display_path(&path)),
        line,
        column,
        project_dir: project_dir.map(|dir| PathBuf::from(paths::display_path(&dir))),
    }
}

fn launch_editor(
    launch: gold_band::external_apps::AppLaunch,
    working_dir: Option<&Path>,
) -> CommandResult<()> {
    let mut command = gold_band::process::background_command(&launch.executable);
    command
        .args(&launch.arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(dir) = working_dir {
        command.current_dir(dir);
    }
    command.spawn().map(|_| ()).map_err(|error| {
        paths::error(
            "workspace-file.external-app-launch-failed",
            serde_json::json!({
                "appId": launch.executable.to_string_lossy(),
                "reason": error.to_string(),
            }),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_through_the_persisted_document() {
        let prefs = ExternalAppPreferencesVm {
            hidden: vec!["cursor".to_string()],
            order: vec!["zed".to_string(), "vscode".to_string()],
            custom: vec![CustomAppVm {
                id: String::new(),
                label: "My Editor".to_string(),
                executable: "/usr/bin/my-editor".to_string(),
                argument_template: "  ".to_string(),
            }],
        };
        let normalized = normalized_input(prefs);
        assert!(normalized.custom[0].id.starts_with("custom-my-editor-"));
        assert_eq!(normalized.custom[0].argument_template, "{file}");
        let value = preferences_value(&normalized);
        assert_eq!(value["schemaVersion"], PREFERENCE_SCHEMA_VERSION);
        assert_eq!(parse_preferences(&value), Some(normalized));
    }

    #[test]
    fn foreign_versions_and_garbage_fall_back_to_defaults() {
        assert_eq!(
            parse_preferences(&serde_json::json!({ "schemaVersion": 99, "hidden": [] })),
            None
        );
        assert_eq!(parse_preferences(&serde_json::json!("nope")), None);
    }

    #[test]
    fn invalid_custom_commands_are_rejected_before_persisting() {
        let prefs = ExternalAppPreferencesVm {
            hidden: Vec::new(),
            order: Vec::new(),
            custom: vec![CustomAppVm {
                id: "custom-x".to_string(),
                label: "X".to_string(),
                executable: "/bin/x".to_string(),
                argument_template: "--open".to_string(),
            }],
        };
        let error = validate_preferences(&prefs).unwrap_err();
        assert_eq!(error.code, "workspace-file.external-app-invalid");
        assert_eq!(error.params["reason"], "template-missing-file");
        // A reordered app may be hidden later: the overlap between `order` and `hidden` is valid.
        let overlap = ExternalAppPreferencesVm {
            hidden: vec!["vscode".to_string()],
            order: vec!["vscode".to_string()],
            custom: Vec::new(),
        };
        assert!(validate_preferences(&overlap).is_ok());
        let duplicate = ExternalAppPreferencesVm {
            hidden: vec!["vscode".to_string(), "vscode".to_string()],
            order: Vec::new(),
            custom: Vec::new(),
        };
        assert_eq!(
            validate_preferences(&duplicate).unwrap_err().params["reason"],
            "duplicate-id"
        );
        let shadowing = ExternalAppPreferencesVm {
            hidden: Vec::new(),
            order: Vec::new(),
            custom: vec![CustomAppVm {
                id: "zed".to_string(),
                label: "Fake Zed".to_string(),
                executable: "/bin/true".to_string(),
                argument_template: "{file}".to_string(),
            }],
        };
        assert_eq!(
            validate_preferences(&shadowing).unwrap_err().params["reason"],
            "duplicate-id"
        );
    }

    #[test]
    fn launch_targets_carry_display_paths_not_verbatim_prefixes() {
        // Canonicalization yields `\\?\` paths; editors' URI parsing does not understand that
        // prefix, so an editor launched with it never shows the file.
        let target = launch_target_for(
            PathBuf::from(r"\\?\D:\Projects\demo\README.md"),
            Some(PathBuf::from(r"\\?\D:\Projects\demo")),
            Some(12),
            None,
        );
        assert_eq!(target.path, PathBuf::from(r"D:\Projects\demo\README.md"));
        assert_eq!(
            target.project_dir.as_deref(),
            Some(Path::new(r"D:\Projects\demo"))
        );
        assert_eq!((target.line, target.column), (Some(12), None));
        assert!(!target.is_directory);

        let unc = launch_target_for(
            PathBuf::from(r"\\?\UNC\server\share\a.txt"),
            None,
            None,
            None,
        );
        assert_eq!(unc.path, PathBuf::from(r"\\server\share\a.txt"));
        assert_eq!(unc.project_dir, None);
    }
}
