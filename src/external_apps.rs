//! External editor / IDE catalog: which installed applications can open a workspace file, and how
//! to launch them with a file (optionally at a line and column).
//!
//! The catalog is pure data and every launch is a pure argument construction, so the contract
//! ("VS Code family `--goto path:line:col`, Zed `path:line:col`, JetBrains `[project] --line L
//! [--column C-1] path`") is unit-tested without spawning processes. Detection reads the
//! environment through [`DetectionEnv`] so it is testable with a fake PATH/PATHEXT/file system.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How an application expects the file target on its command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchStyle {
    /// `[path]`
    DirectPath,
    /// VS Code family: `--goto path:line:col` (directories: `--new-window dir`).
    Goto,
    /// Zed style: `path:line:col` (directories: `dir`).
    LineColumn,
    /// JetBrains IDEs: `[project] --line L [--column C-1] path`.
    Jetbrains,
}

impl LaunchStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            LaunchStyle::DirectPath => "direct-path",
            LaunchStyle::Goto => "goto",
            LaunchStyle::LineColumn => "line-column",
            LaunchStyle::Jetbrains => "jetbrains",
        }
    }
}

/// A known install location. `Env(name, rest)` joins an environment variable, `Home(rest)` joins
/// the user home directory, `Absolute(path)` is taken verbatim.
#[derive(Debug, Clone, Copy)]
pub enum InstallDir {
    Env(&'static str, &'static str),
    Home(&'static str),
    Absolute(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct ExternalAppSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub icon_key: &'static str,
    /// Main executable name (with `.exe` on Windows) looked up inside install directories.
    pub executable: &'static str,
    /// Command names resolved on `PATH` (Windows considers `PATHEXT`); earlier entries win.
    pub commands: &'static [&'static str],
    pub install_dirs: &'static [InstallDir],
    pub launch: LaunchStyle,
    /// When set, the candidate must print this case-sensitive marker for `--version` within the
    /// probe timeout; it rejects same-named impostors on `PATH` (only the editor prints `Zed `).
    pub version_marker: Option<&'static str>,
    /// JetBrains product name as the installer registers it (`SOFTWAREJetBrains<product><build>`);
    /// `None` for every other application.
    pub jetbrains_product: Option<&'static str>,
}

/// Built-in catalog in display order. Platform-specific directories are filtered at detection time
/// (an `Env` dir whose variable is unset is skipped, so the same catalog serves every OS).
pub static BUILTIN_APPS: &[ExternalAppSpec] = &[
    ExternalAppSpec {
        id: "vscode",
        label: "Visual Studio Code",
        icon_key: "vscode",
        executable: if cfg!(windows) { "Code.exe" } else { "code" },
        commands: &["code"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/Microsoft VS Code"),
            InstallDir::Env("ProgramFiles", "Microsoft VS Code"),
            InstallDir::Env("ProgramFiles(x86)", "Microsoft VS Code"),
            InstallDir::Env("ProgramW6432", "Microsoft VS Code"),
            InstallDir::Absolute("/usr/share/code"),
            InstallDir::Absolute("/usr/bin"),
            InstallDir::Absolute("/snap/bin"),
            InstallDir::Home(".local/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "vscode-insiders",
        label: "Visual Studio Code - Insiders",
        icon_key: "vscode-insiders",
        executable: if cfg!(windows) {
            "Code - Insiders.exe"
        } else {
            "code-insiders"
        },
        commands: &["code-insiders"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/Microsoft VS Code Insiders"),
            InstallDir::Env("ProgramFiles", "Microsoft VS Code Insiders"),
            InstallDir::Absolute("/usr/share/code-insiders"),
            InstallDir::Absolute("/snap/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "vscodium",
        label: "VSCodium",
        icon_key: "vscodium",
        executable: if cfg!(windows) {
            "VSCodium.exe"
        } else {
            "codium"
        },
        commands: &["codium"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/VSCodium"),
            InstallDir::Env("ProgramFiles", "VSCodium"),
            InstallDir::Absolute("/usr/share/codium"),
            InstallDir::Absolute("/usr/bin"),
            InstallDir::Absolute("/snap/bin"),
            InstallDir::Home(".local/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "cursor",
        label: "Cursor",
        icon_key: "cursor",
        executable: if cfg!(windows) {
            "Cursor.exe"
        } else {
            "cursor"
        },
        commands: &["cursor"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/cursor"),
            InstallDir::Env("ProgramFiles", "cursor"),
            InstallDir::Absolute("/opt/Cursor"),
            InstallDir::Absolute("/usr/bin"),
            InstallDir::Home(".local/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "windsurf",
        label: "Windsurf",
        icon_key: "windsurf",
        executable: if cfg!(windows) {
            "Windsurf.exe"
        } else {
            "windsurf"
        },
        commands: &["windsurf"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/Windsurf"),
            InstallDir::Env("ProgramFiles", "Windsurf"),
            InstallDir::Home(".windsurf/bin"),
            InstallDir::Absolute("/usr/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "trae",
        label: "Trae",
        icon_key: "trae",
        executable: if cfg!(windows) { "Trae.exe" } else { "trae" },
        commands: &["trae"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/Trae"),
            InstallDir::Env("ProgramFiles", "Trae"),
            InstallDir::Home(".trae/bin"),
            InstallDir::Absolute("/usr/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "kiro",
        label: "Kiro",
        icon_key: "kiro",
        executable: if cfg!(windows) { "Kiro.exe" } else { "kiro" },
        commands: &["kiro"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/Kiro"),
            InstallDir::Env("ProgramFiles", "Kiro"),
            InstallDir::Home(".kiro/bin"),
            InstallDir::Absolute("/usr/bin"),
        ],
        launch: LaunchStyle::Goto,
        version_marker: None,
        jetbrains_product: None,
    },
    ExternalAppSpec {
        id: "zed",
        label: "Zed",
        icon_key: "zed",
        executable: if cfg!(windows) { "zed.exe" } else { "zed" },
        commands: &["zed", "zeditor"],
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "Programs/Zed"),
            InstallDir::Env("ProgramFiles", "Zed"),
            InstallDir::Absolute("/usr/bin"),
            InstallDir::Absolute("/snap/bin"),
            InstallDir::Home(".local/bin"),
        ],
        launch: LaunchStyle::LineColumn,
        // OpenZFS ships an unrelated `zed`; only the editor prints "Zed" for `--version`.
        // The editor prints `Zed 0.x – <path>`; OpenZFS's unrelated `zed` prints a lowercase
        // `zed version-2.x`. Matching is case-sensitive, so the capital keeps the impostor out.
        version_marker: Some("Zed"),
        jetbrains_product: None,
    },
    jetbrains_app(
        "jetbrains-idea",
        "IntelliJ IDEA",
        "idea",
        "idea64.exe",
        &["idea"],
    ),
    jetbrains_app(
        "jetbrains-pycharm",
        "PyCharm",
        "pycharm",
        "pycharm64.exe",
        &["pycharm"],
    ),
    jetbrains_app(
        "jetbrains-webstorm",
        "WebStorm",
        "webstorm",
        "webstorm64.exe",
        &["webstorm"],
    ),
    jetbrains_app(
        "jetbrains-goland",
        "GoLand",
        "goland",
        "goland64.exe",
        &["goland"],
    ),
    jetbrains_app(
        "jetbrains-rider",
        "Rider",
        "rider",
        "rider64.exe",
        &["rider"],
    ),
    jetbrains_app(
        "jetbrains-clion",
        "CLion",
        "clion",
        "clion64.exe",
        &["clion"],
    ),
    jetbrains_app(
        "jetbrains-phpstorm",
        "PhpStorm",
        "phpstorm",
        "phpstorm64.exe",
        &["phpstorm"],
    ),
    jetbrains_app(
        "jetbrains-rustrover",
        "RustRover",
        "rustrover",
        "rustrover64.exe",
        &["rustrover"],
    ),
];

/// `executable` is the Toolbox launcher name on Unix; Windows installs carry `bin<windows_executable>`
/// and never join `PATH`.
const fn jetbrains_app(
    id: &'static str,
    label: &'static str,
    executable: &'static str,
    windows_executable: &'static str,
    commands: &'static [&'static str],
) -> ExternalAppSpec {
    ExternalAppSpec {
        id,
        label,
        icon_key: "jetbrains",
        executable: if cfg!(windows) {
            windows_executable
        } else {
            executable
        },
        commands,
        install_dirs: &[
            InstallDir::Env("LOCALAPPDATA", "JetBrains/Toolbox/scripts"),
            InstallDir::Home(".local/share/JetBrains/Toolbox/scripts"),
            InstallDir::Home("Library/Application Support/JetBrains/Toolbox/scripts"),
            InstallDir::Absolute("/usr/local/bin"),
            InstallDir::Absolute("/snap/bin"),
        ],
        launch: LaunchStyle::Jetbrains,
        version_marker: None,
        jetbrains_product: Some(label),
    }
}

/// A user-defined command from settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomApp {
    pub id: String,
    pub label: String,
    pub executable: String,
    /// Argument template; placeholders `{file}` `{line}` `{column}` `{folder}` `{project}`.
    pub argument_template: Vec<String>,
}

/// Everything that can open a file: built-in catalog plus the user's custom commands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalAppPreferences {
    pub hidden: Vec<String>,
    /// Explicit ordering of app ids; apps missing from the list keep catalog order after them.
    pub order: Vec<String>,
    pub custom: Vec<CustomApp>,
}

/// The file (or directory) an app should open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchTarget {
    pub path: PathBuf,
    pub is_directory: bool,
    /// 1-based; `None` opens the file without a position.
    pub line: Option<u32>,
    /// 1-based.
    pub column: Option<u32>,
    /// Workspace root, used by IDEs that need a project (`[project]` for JetBrains).
    pub project_dir: Option<PathBuf>,
}

fn position_suffix(line: Option<u32>, column: Option<u32>) -> String {
    match (line, column) {
        (Some(line), Some(column)) if column > 1 => format!(":{line}:{column}"),
        (Some(line), _) => format!(":{line}"),
        (None, _) => String::new(),
    }
}

fn quoted_positional(path: &Path, suffix: &str) -> OsString {
    // Arguments are passed as an array (never through a shell), so no quoting is needed beyond
    // joining the path and the position suffix.
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    value
}

fn option(name: &'static str, value: u32) -> Vec<OsString> {
    vec![OsString::from(name), OsString::from(value.to_string())]
}

/// Command-line arguments for `style` opening `target`. Pure: the same target always yields the
/// same vector, which is what the Tauri command passes to [`crate::process::background_command`].
pub fn launch_arguments(style: LaunchStyle, target: &LaunchTarget) -> Vec<OsString> {
    let path = target.path.as_os_str();
    match style {
        LaunchStyle::DirectPath => vec![path.to_os_string()],
        LaunchStyle::Goto => {
            if target.is_directory {
                return vec![OsString::from("--new-window"), path.to_os_string()];
            }
            vec![
                OsString::from("--goto"),
                quoted_positional(&target.path, &position_suffix(target.line, target.column)),
            ]
        }
        LaunchStyle::LineColumn => {
            if target.is_directory {
                return vec![path.to_os_string()];
            }
            vec![quoted_positional(
                &target.path,
                &position_suffix(target.line, target.column),
            )]
        }
        LaunchStyle::Jetbrains => {
            let mut args = Vec::new();
            args.extend(
                target
                    .project_dir
                    .as_ref()
                    .map(|dir| dir.as_os_str().to_os_string()),
            );
            if !target.is_directory
                && let Some(line) = target.line
            {
                args.extend(option("--line", line));
                // JetBrains columns are zero-based.
                if let Some(column) = target.column {
                    args.extend(option("--column", column.saturating_sub(1)));
                }
            }
            args.push(path.to_os_string());
            args
        }
    }
}

/// Renders a custom command's argument template. Unknown placeholders are kept verbatim so a
/// misconfigured template fails visibly instead of silently dropping an argument.
pub fn custom_arguments(template: &[String], target: &LaunchTarget) -> Vec<OsString> {
    template
        .iter()
        .map(|part| {
            let folder = target
                .path
                .parent()
                .map(|parent| parent.as_os_str().to_os_string())
                .unwrap_or_default();
            let line = target
                .line
                .map(|value| value.to_string())
                .unwrap_or_default();
            let column = target
                .column
                .map(|value| value.to_string())
                .unwrap_or_default();
            match part.as_str() {
                "{file}" => target.path.as_os_str().to_os_string(),
                "{folder}" => folder,
                "{line}" => OsString::from(line),
                "{column}" => OsString::from(column),
                "{project}" => target
                    .project_dir
                    .as_ref()
                    .map(|dir| dir.as_os_str().to_os_string())
                    .unwrap_or_default(),
                other => OsString::from(other),
            }
        })
        .collect()
}

/// Splits a template string into arguments on whitespace. A placeholder is always one argument.
pub fn parse_argument_template(template: &str) -> Vec<String> {
    template.split_whitespace().map(str::to_string).collect()
}

/// Everything detection needs from the machine. `RealEnv` reads the process environment and the
/// Windows registry.
pub trait DetectionEnv {
    fn var(&self, name: &str) -> Option<String>;
    fn path(&self) -> Option<OsString>;
    /// Windows `PATHEXT`; empty on other platforms.
    fn path_extensions(&self) -> Vec<String>;
    fn is_file(&self, path: &Path) -> bool;
    fn home_dir(&self) -> Option<PathBuf>;
    /// Executables registered under `SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\<exe>`
    /// (HKCU then HKLM). Editors register these even when installed outside `PATH` and the
    /// well-known directories; empty on other platforms.
    fn app_paths_executable(&self, exe_name: &str) -> Vec<PathBuf>;
    /// Install directories the JetBrains installer registered for `product` under
    /// `SOFTWARE\JetBrains\<product>\<build>` (both registry hives and both views), newest build
    /// first. Standalone installs land anywhere (commonly a custom drive root) and never join
    /// `PATH`; empty on other platforms.
    fn jetbrains_install_dirs(&self, product: &str) -> Vec<PathBuf>;
}

pub struct RealEnv;

impl DetectionEnv for RealEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    }
    fn path(&self) -> Option<OsString> {
        std::env::var_os("PATH").filter(|value| !value.is_empty())
    }
    fn path_extensions(&self) -> Vec<String> {
        if !cfg!(windows) {
            return Vec::new();
        }
        std::env::var("PATHEXT")
            .map(|value| {
                value
                    .split(';')
                    .filter(|part| !part.trim().is_empty())
                    .map(|part| part.trim().to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_else(|_| {
                [".com", ".exe", ".bat", ".cmd"]
                    .iter()
                    .map(|part| part.to_string())
                    .collect()
            })
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn home_dir(&self) -> Option<PathBuf> {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    fn app_paths_executable(&self, exe_name: &str) -> Vec<PathBuf> {
        registry_values(&format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}"
        ))
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
    fn jetbrains_install_dirs(&self, product: &str) -> Vec<PathBuf> {
        jetbrains_registered_install_dirs(product)
    }
}

/// The default value of `subkey` under HKCU then HKLM, reading both registry views (a 64-bit
/// process sees the 32-bit installer's `WOW6432Node` entries only through `KEY_WOW64_32KEY`).
/// Returns nothing outside Windows.
fn registry_values(subkey: &str) -> Vec<String> {
    #[cfg(not(windows))]
    {
        let _ = subkey;
        Vec::new()
    }
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        };
        let mut values = Vec::new();
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let base = RegKey::predef(hive);
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let Ok(key) = base.open_subkey_with_flags(subkey, KEY_READ | view) else {
                    continue;
                };
                if let Ok(value) = key.get_value::<String, _>("") {
                    values.push(value);
                }
            }
        }
        values
    }
}

/// `SOFTWARE\JetBrains\<product>\<build>` default values (the install directory), newest build
/// first, across HKCU/HKLM and both registry views. Returns nothing outside Windows.
fn jetbrains_registered_install_dirs(product: &str) -> Vec<PathBuf> {
    #[cfg(not(windows))]
    {
        let _ = product;
        Vec::new()
    }
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        };
        let subkey = format!(r"SOFTWARE\JetBrains\{product}");
        let mut dirs = Vec::new();
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let base = RegKey::predef(hive);
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let Ok(product_key) = base.open_subkey_with_flags(&subkey, KEY_READ | view) else {
                    continue;
                };
                let mut builds: Vec<(String, String)> = product_key
                    .enum_keys()
                    .flatten()
                    .filter_map(|build| {
                        let dir: String =
                            product_key.open_subkey(&build).ok()?.get_value("").ok()?;
                        Some((build, dir))
                    })
                    .collect();
                builds.sort_by(|a, b| b.0.cmp(&a.0));
                dirs.extend(builds.into_iter().map(|(_, dir)| PathBuf::from(dir)));
            }
        }
        dirs
    }
}

fn resolve_install_dir(env: &dyn DetectionEnv, dir: InstallDir) -> Option<PathBuf> {
    match dir {
        InstallDir::Env(name, rest) => env.var(name).map(|base| Path::new(&base).join(rest)),
        InstallDir::Home(rest) => env.home_dir().map(|home| home.join(rest)),
        InstallDir::Absolute(path) => Some(PathBuf::from(path)),
    }
}

/// Candidate executables for a command name on `PATH`, in `PATHEXT` order (`.exe` before `.cmd`).
fn path_candidates(env: &dyn DetectionEnv, name: &str) -> Vec<PathBuf> {
    let Some(path_var) = env.path() else {
        return Vec::new();
    };
    let extensions = env.path_extensions();
    let mut found = Vec::new();
    for dir in std::env::split_paths(&path_var) {
        if !dir.is_absolute() {
            continue;
        }
        if Path::new(name).extension().is_some() || extensions.is_empty() {
            let candidate = dir.join(name);
            if env.is_file(&candidate) {
                found.push(candidate);
            }
            continue;
        }
        for extension in &extensions {
            let candidate = dir.join(format!("{name}{extension}"));
            if env.is_file(&candidate) {
                found.push(candidate);
                break;
            }
        }
    }
    found
}

/// Windows launcher shims (`bin\code.cmd`) hide the real editor; prefer the sibling executable so
/// launching never depends on `cmd.exe` or a console window.
fn real_executable_for_shim(
    env: &dyn DetectionEnv,
    shim: &Path,
    executable: &str,
) -> Option<PathBuf> {
    let is_script = shim
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        .unwrap_or(false);
    if !is_script {
        return None;
    }
    let bin_dir = shim.parent()?;
    let install_dir = bin_dir.parent()?;
    let candidate = install_dir.join(executable);
    env.is_file(&candidate).then_some(candidate)
}

pub struct DetectedApp {
    pub id: String,
    pub label: String,
    pub icon_key: String,
    pub executable: PathBuf,
    pub launch: ResolvedLaunch,
}

pub enum ResolvedLaunch {
    Style(LaunchStyle),
    Custom { argument_template: Vec<String> },
}

/// Resolves one built-in spec to an executable on this machine.
///
/// Order: install directories (no process spawn) → Windows registry registrations (`App Paths`
/// for every application, the JetBrains installer's per-build keys for its IDEs) → `PATH`
/// (preferring the real executable behind a shim) → `--version` probe for specs that declare a
/// marker. The probe runs for every candidate when a marker exists, because an impostor may also
/// be installed in a well-known directory.
pub fn detect_spec(
    spec: &ExternalAppSpec,
    env: &dyn DetectionEnv,
    probe: &dyn VersionProbe,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = spec
        .install_dirs
        .iter()
        .filter_map(|dir| resolve_install_dir(env, *dir))
        .map(|dir| dir.join(spec.executable))
        .filter(|path| env.is_file(path))
        .collect();
    if let Some(product) = spec.jetbrains_product {
        candidates.extend(
            env.jetbrains_install_dirs(product)
                .into_iter()
                .map(|install_dir| install_dir.join("bin").join(spec.executable))
                .filter(|path| env.is_file(path)),
        );
    }
    candidates.extend(
        env.app_paths_executable(spec.executable)
            .into_iter()
            .filter(|path| env.is_file(path)),
    );
    for command in spec.commands {
        for candidate in path_candidates(env, command) {
            match real_executable_for_shim(env, &candidate, spec.executable) {
                Some(real) => candidates.push(real),
                None => candidates.push(candidate),
            }
        }
    }
    candidates.dedup();
    candidates
        .into_iter()
        .find(|candidate| match spec.version_marker {
            None => true,
            Some(marker) => probe
                .probe(candidate)
                .map(|output| output.contains(marker))
                .unwrap_or(false),
        })
}

/// Runs `executable --version` and returns its stdout (first line is enough for marker checks).
pub trait VersionProbe {
    fn probe(&self, executable: &Path) -> Option<String>;
}

pub struct RealVersionProbe {
    pub timeout: Duration,
}

impl Default for RealVersionProbe {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(2),
        }
    }
}

impl VersionProbe for RealVersionProbe {
    fn probe(&self, executable: &Path) -> Option<String> {
        use std::io::Read;
        let mut child = crate::process::background_command(executable)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_status)) => break,
                Ok(None) => {
                    if started.elapsed() > self.timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
        let mut output = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let mut buffer = Vec::new();
            let _ = stdout.read_to_end(&mut buffer);
            output = String::from_utf8_lossy(&buffer).into_owned();
        }
        Some(output)
    }
}

fn is_custom_available(env: &dyn DetectionEnv, custom: &CustomApp) -> bool {
    let executable = Path::new(&custom.executable);
    if executable.is_absolute() {
        return env.is_file(executable);
    }
    !path_candidates(env, &custom.executable).is_empty()
}

/// Detects every catalog entry plus the user's custom commands. Unavailable entries are reported
/// with `available: false` so settings can show the full list; menus only render available ones.
pub fn detect_all(
    env: &dyn DetectionEnv,
    probe: &dyn VersionProbe,
    preferences: &ExternalAppPreferences,
) -> Vec<DetectedEntry> {
    let mut entries = Vec::new();
    for spec in BUILTIN_APPS {
        let executable = detect_spec(spec, env, probe);
        entries.push(DetectedEntry {
            id: spec.id.to_string(),
            label: spec.label.to_string(),
            icon_key: spec.icon_key.to_string(),
            available: executable.is_some(),
            executable: executable.map(|path| path.to_string_lossy().into_owned()),
            launch: spec.launch.as_str(),
            builtin: true,
            hidden: preferences.hidden.iter().any(|id| id == spec.id),
        });
    }
    for custom in &preferences.custom {
        let available = is_custom_available(env, custom);
        entries.push(DetectedEntry {
            id: custom.id.clone(),
            label: custom.label.clone(),
            icon_key: String::new(),
            available,
            executable: Some(custom.executable.clone()),
            launch: "custom",
            builtin: false,
            hidden: preferences.hidden.contains(&custom.id),
        });
    }
    entries
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedEntry {
    pub id: String,
    pub label: String,
    pub icon_key: String,
    pub available: bool,
    pub executable: Option<String>,
    pub launch: &'static str,
    pub builtin: bool,
    pub hidden: bool,
}

impl DetectedEntry {
    pub fn is_available(&self) -> bool {
        self.available
    }
}

/// A cache of detection results shared by all menus; detection spawns `--version` probes, so it
/// never runs on the first-screen critical path and is refreshed at most once per TTL.
#[derive(Debug)]
pub struct DetectionCache {
    entries: Vec<DetectedEntry>,
    detected_at: Option<Instant>,
    pub ttl: Duration,
}

impl Default for DetectionCache {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            detected_at: None,
            ttl: Duration::from_secs(60),
        }
    }
}

impl DetectionCache {
    pub fn get(&self) -> Option<&[DetectedEntry]> {
        self.detected_at
            .filter(|at| at.elapsed() < self.ttl)
            .map(|_| self.entries.as_slice())
    }

    pub fn install(&mut self, entries: Vec<DetectedEntry>) {
        self.entries = entries;
        self.detected_at = Some(Instant::now());
    }

    pub fn invalidate(&mut self) {
        self.detected_at = None;
    }
}

/// Resolves the launch for an app id given detection results and preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLaunch {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
}

pub fn resolve_launch(
    app_id: &str,
    target: &LaunchTarget,
    entries: &[DetectedEntry],
    preferences: &ExternalAppPreferences,
) -> Result<AppLaunch, LaunchError> {
    let Some(entry) = entries
        .iter()
        .find(|entry| entry.id == app_id && entry.available)
    else {
        return Err(LaunchError::Unavailable(app_id.to_string()));
    };
    let Some(executable) = entry.executable.as_deref() else {
        return Err(LaunchError::Unavailable(app_id.to_string()));
    };
    let arguments = if entry.launch == "custom" {
        let custom = preferences
            .custom
            .iter()
            .find(|custom| custom.id == app_id)
            .ok_or_else(|| LaunchError::Unknown(app_id.to_string()))?;
        custom_arguments(&custom.argument_template, target)
    } else {
        let style = match entry.launch {
            "goto" => LaunchStyle::Goto,
            "line-column" => LaunchStyle::LineColumn,
            "jetbrains" => LaunchStyle::Jetbrains,
            _ => LaunchStyle::DirectPath,
        };
        launch_arguments(style, target)
    };
    Ok(AppLaunch {
        executable: PathBuf::from(executable),
        arguments,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    Unknown(String),
    Unavailable(String),
}

impl LaunchError {
    pub fn code(&self) -> &'static str {
        match self {
            LaunchError::Unknown(_) => "workspace-file.external-app-unknown",
            LaunchError::Unavailable(_) => "workspace-file.external-app-unavailable",
        }
    }

    pub fn app_id(&self) -> &str {
        match self {
            LaunchError::Unknown(id) | LaunchError::Unavailable(id) => id,
        }
    }
}

/// Validates a custom app definition before it is persisted.
pub fn validate_custom_app(
    custom: &CustomApp,
    preferences: &ExternalAppPreferences,
) -> Result<(), CustomAppError> {
    let label = custom.label.trim();
    if label.is_empty() {
        return Err(CustomAppError::LabelRequired);
    }
    if label.chars().count() > 48 {
        return Err(CustomAppError::LabelTooLong);
    }
    if custom.executable.trim().is_empty() {
        return Err(CustomAppError::ExecutableRequired);
    }
    if custom.argument_template.is_empty() {
        return Err(CustomAppError::TemplateRequired);
    }
    if !custom.argument_template.iter().any(|part| part == "{file}") {
        return Err(CustomAppError::TemplateMissingFile);
    }
    if preferences
        .custom
        .iter()
        .any(|existing| existing.id != custom.id && existing.label.eq_ignore_ascii_case(label))
    {
        return Err(CustomAppError::DuplicateLabel);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomAppError {
    LabelRequired,
    LabelTooLong,
    ExecutableRequired,
    TemplateRequired,
    TemplateMissingFile,
    DuplicateLabel,
}

impl CustomAppError {
    pub fn reason(&self) -> &'static str {
        match self {
            CustomAppError::LabelRequired => "label-required",
            CustomAppError::LabelTooLong => "label-too-long",
            CustomAppError::ExecutableRequired => "executable-required",
            CustomAppError::TemplateRequired => "template-required",
            CustomAppError::TemplateMissingFile => "template-missing-file",
            CustomAppError::DuplicateLabel => "duplicate-label",
        }
    }
}

/// Generates a stable id for a new custom app from its label.
pub fn custom_app_id(label: &str) -> String {
    let slug: String = label
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    // Labels that only differ in punctuation or script (`My Editor` / `My-Editor`, any CJK
    // name) must not collapse onto one id: a short digest of the label keeps ids unique while
    // the slug keeps them readable.
    let digest = blake3::hash(label.trim().as_bytes()).to_hex();
    let readable = if slug.is_empty() {
        "app"
    } else {
        slug.as_str()
    };
    format!(
        "custom-{}-{}",
        &readable[..readable.len().min(32)],
        &digest[..8]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};

    struct FakeEnv {
        vars: HashMap<String, String>,
        path: OsString,
        pathext: Vec<String>,
        files: HashSet<PathBuf>,
        home: Option<PathBuf>,
        app_paths: HashMap<String, Vec<PathBuf>>,
        jetbrains: HashMap<String, Vec<PathBuf>>,
    }

    fn fake_env() -> FakeEnv {
        FakeEnv {
            vars: HashMap::new(),
            path: OsString::new(),
            pathext: if cfg!(windows) {
                vec![".com".into(), ".exe".into(), ".bat".into(), ".cmd".into()]
            } else {
                Vec::new()
            },
            files: HashSet::new(),
            home: Some(PathBuf::from("/home/user")),
            app_paths: HashMap::new(),
            jetbrains: HashMap::new(),
        }
    }

    impl DetectionEnv for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.vars.get(name).cloned()
        }
        fn path(&self) -> Option<OsString> {
            Some(self.path.clone())
        }
        fn path_extensions(&self) -> Vec<String> {
            self.pathext.clone()
        }
        fn is_file(&self, path: &Path) -> bool {
            self.files.contains(path)
        }
        fn home_dir(&self) -> Option<PathBuf> {
            self.home.clone()
        }
        fn app_paths_executable(&self, exe_name: &str) -> Vec<PathBuf> {
            self.app_paths.get(exe_name).cloned().unwrap_or_default()
        }
        fn jetbrains_install_dirs(&self, product: &str) -> Vec<PathBuf> {
            self.jetbrains.get(product).cloned().unwrap_or_default()
        }
    }

    struct ScriptedProbe {
        outputs: HashMap<PathBuf, Option<String>>,
        calls: RefCell<Vec<PathBuf>>,
    }

    impl VersionProbe for ScriptedProbe {
        fn probe(&self, executable: &Path) -> Option<String> {
            self.calls.borrow_mut().push(executable.to_path_buf());
            self.outputs.get(executable).cloned().unwrap_or(None)
        }
    }

    /// Absolute on every platform: a temp-dir root keeps fake PATH entries usable on Windows.
    fn abs(path: &str) -> PathBuf {
        std::env::temp_dir().join(path)
    }
    fn path_var(dirs: &[PathBuf]) -> OsString {
        std::env::join_paths(dirs).expect("joinable PATH")
    }
    /// Windows resolves bare names through PATHEXT, so fixtures carry the extension there.
    fn exe_name(name: &str) -> String {
        if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        }
    }

    fn target(path: &str) -> LaunchTarget {
        LaunchTarget {
            path: PathBuf::from(path),
            is_directory: false,
            line: None,
            column: None,
            project_dir: None,
        }
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn goto_style_opens_files_at_a_position_and_directories_in_a_new_window() {
        let mut with_position = target("D:\\repo space\\main.rs");
        with_position.line = Some(12);
        with_position.column = Some(5);
        assert_eq!(
            launch_arguments(LaunchStyle::Goto, &with_position),
            os(&["--goto", "D:\\repo space\\main.rs:12:5"])
        );

        with_position.column = Some(1);
        assert_eq!(
            launch_arguments(LaunchStyle::Goto, &with_position),
            os(&["--goto", "D:\\repo space\\main.rs:12"])
        );

        let plain = target("D:/repo/main.rs");
        assert_eq!(
            launch_arguments(LaunchStyle::Goto, &plain),
            os(&["--goto", "D:/repo/main.rs"])
        );

        let directory = LaunchTarget {
            path: PathBuf::from("D:/repo/src"),
            is_directory: true,
            line: Some(3),
            column: None,
            project_dir: None,
        };
        assert_eq!(
            launch_arguments(LaunchStyle::Goto, &directory),
            os(&["--new-window", "D:/repo/src"])
        );
    }

    #[test]
    fn line_column_and_jetbrains_styles_follow_their_own_contracts() {
        let mut positioned = target("/repo/src/main.rs");
        positioned.line = Some(40);
        positioned.column = Some(7);
        positioned.project_dir = Some(PathBuf::from("/repo"));
        assert_eq!(
            launch_arguments(LaunchStyle::LineColumn, &positioned),
            os(&["/repo/src/main.rs:40:7"])
        );
        assert_eq!(
            launch_arguments(LaunchStyle::Jetbrains, &positioned),
            os(&[
                "/repo",
                "--line",
                "40",
                "--column",
                "6",
                "/repo/src/main.rs"
            ])
        );
        positioned.column = None;
        assert_eq!(
            launch_arguments(LaunchStyle::Jetbrains, &positioned),
            os(&["/repo", "--line", "40", "/repo/src/main.rs"])
        );
        positioned.line = None;
        assert_eq!(
            launch_arguments(LaunchStyle::Jetbrains, &positioned),
            os(&["/repo", "/repo/src/main.rs"])
        );
        assert_eq!(
            launch_arguments(LaunchStyle::DirectPath, &positioned),
            os(&["/repo/src/main.rs"])
        );
    }

    #[test]
    fn custom_templates_render_placeholders_and_keep_unknown_text() {
        let mut positioned = target("/repo/docs/readme.md");
        positioned.line = Some(3);
        positioned.column = Some(1);
        positioned.project_dir = Some(PathBuf::from("/repo"));
        let template = parse_argument_template("{file} --line {line} {unknown} {folder}");
        assert_eq!(
            template,
            vec!["{file}", "--line", "{line}", "{unknown}", "{folder}"]
        );
        assert_eq!(
            custom_arguments(&template, &positioned),
            os(&[
                "/repo/docs/readme.md",
                "--line",
                "3",
                "{unknown}",
                "/repo/docs"
            ])
        );
        assert_eq!(
            custom_arguments(
                &["{column}".to_string(), "{project}".to_string()],
                &positioned
            ),
            os(&["1", "/repo"])
        );
    }

    #[test]
    fn detection_prefers_install_dirs_then_the_real_executable_behind_a_shim() {
        let env = fake_env();
        let spec = BUILTIN_APPS
            .iter()
            .find(|spec| spec.id == "vscode")
            .unwrap();
        let probe = ScriptedProbe {
            outputs: HashMap::new(),
            calls: RefCell::new(Vec::new()),
        };

        // Nothing installed: unavailable, and the probe never runs.
        assert!(detect_spec(spec, &env, &probe).is_none());
        assert!(probe.calls.borrow().is_empty());
    }

    #[test]
    fn detection_uses_path_candidates_and_shim_siblings() {
        let mut env = fake_env();
        env.pathext = vec![".cmd".into()];
        let install = abs("opt/VS Code");
        env.files.insert(install.join("bin/code.cmd"));
        env.files.insert(install.join("code"));
        env.path = path_var(&[install.join("bin")]);
        let spec = ExternalAppSpec {
            id: "fixture",
            label: "Fixture",
            icon_key: "fixture",
            executable: "code",
            commands: &["code"],
            install_dirs: &[],
            launch: LaunchStyle::Goto,
            version_marker: None,
            jetbrains_product: None,
        };
        let probe = ScriptedProbe {
            outputs: HashMap::new(),
            calls: RefCell::new(Vec::new()),
        };
        assert_eq!(detect_spec(&spec, &env, &probe), Some(install.join("code")));
    }

    #[test]
    fn detection_reads_app_paths_registrations_without_path() {
        let mut env = fake_env();
        let code = abs("D/VSCode/Microsoft VS Code/Code.exe");
        env.files.insert(code.clone());
        env.app_paths.insert("Code.exe".into(), vec![code.clone()]);
        let spec = BUILTIN_APPS
            .iter()
            .find(|spec| spec.id == "vscode")
            .unwrap();
        let probe = ScriptedProbe {
            outputs: HashMap::new(),
            calls: RefCell::new(Vec::new()),
        };
        #[cfg(windows)]
        assert_eq!(spec.executable, "Code.exe");
        let windows_spec = ExternalAppSpec {
            executable: "Code.exe",
            ..*spec
        };
        assert_eq!(detect_spec(&windows_spec, &env, &probe), Some(code));
    }

    #[test]
    fn detection_reads_jetbrains_installer_registry_outside_path_and_known_dirs() {
        // Standalone IDEs install to any drive root, never join PATH and are not in a known
        // directory; the installer's registration is the only machine-readable location.
        let mut env = fake_env();
        let install = abs("D/IntelliJ IDEA 2024.1.1");
        let idea = BUILTIN_APPS
            .iter()
            .find(|spec| spec.id == "jetbrains-idea")
            .unwrap();
        let executable = install.join("bin").join(idea.executable);
        env.files.insert(executable.clone());
        env.jetbrains
            .insert("IntelliJ IDEA".into(), vec![install.clone()]);
        let probe = ScriptedProbe {
            outputs: HashMap::new(),
            calls: RefCell::new(Vec::new()),
        };
        assert_eq!(detect_spec(idea, &env, &probe), Some(executable));

        // Another product's registration must not leak into this one.
        let pycharm = BUILTIN_APPS
            .iter()
            .find(|spec| spec.id == "jetbrains-pycharm")
            .unwrap();
        assert!(detect_spec(pycharm, &env, &probe).is_none());
    }

    #[test]
    fn version_marker_rejects_impostors() {
        let mut env = fake_env();
        let zed = abs("usr/bin").join(exe_name("zed"));
        env.files.insert(zed.clone());
        env.path = path_var(&[zed.parent().unwrap().to_path_buf()]);
        let spec = ExternalAppSpec {
            id: "fixture",
            label: "Fixture",
            icon_key: "fixture",
            executable: "zed",
            commands: &["zed"],
            install_dirs: &[],
            launch: LaunchStyle::LineColumn,
            version_marker: Some("Zed"),
            jetbrains_product: None,
        };
        let imposter = ScriptedProbe {
            outputs: HashMap::from([(zed.clone(), Some("zed version 2.2 (OpenZFS)".to_string()))]),
            calls: RefCell::new(Vec::new()),
        };
        assert!(detect_spec(&spec, &env, &imposter).is_none());
        let editor = ScriptedProbe {
            outputs: HashMap::from([(zed.clone(), Some("Zed 0.200.0".to_string()))]),
            calls: RefCell::new(Vec::new()),
        };
        assert_eq!(detect_spec(&spec, &env, &editor), Some(zed));
    }

    #[test]
    fn detect_all_reports_custom_commands_and_hidden_flags() {
        let mut env = fake_env();
        env.files
            .insert(abs("home/user/bin").join(exe_name("my-editor")));
        env.path = path_var(&[abs("home/user/bin")]);
        let preferences = ExternalAppPreferences {
            hidden: vec!["cursor".to_string()],
            order: Vec::new(),
            custom: vec![CustomApp {
                id: "custom-my-editor".to_string(),
                label: "My Editor".to_string(),
                executable: "my-editor".to_string(),
                argument_template: vec!["{file}".to_string()],
            }],
        };
        let probe = ScriptedProbe {
            outputs: HashMap::new(),
            calls: RefCell::new(Vec::new()),
        };
        let entries = detect_all(&env, &probe, &preferences);
        let cursor = entries.iter().find(|entry| entry.id == "cursor").unwrap();
        assert!(cursor.hidden && !cursor.available);
        let custom = entries
            .iter()
            .find(|entry| entry.id == "custom-my-editor")
            .unwrap();
        assert!(custom.available && !custom.builtin && custom.launch == "custom");
        let hidden_count = entries.iter().filter(|entry| entry.hidden).count();
        assert_eq!(hidden_count, 1);
    }

    #[test]
    fn resolve_launch_builds_arguments_for_available_apps_only() {
        let entries = vec![
            DetectedEntry {
                id: "zed".to_string(),
                label: "Zed".to_string(),
                icon_key: "zed".to_string(),
                available: true,
                executable: Some("/usr/bin/zed".to_string()),
                launch: "line-column",
                builtin: true,
                hidden: false,
            },
            DetectedEntry {
                id: "custom-x".to_string(),
                label: "X".to_string(),
                icon_key: String::new(),
                available: true,
                executable: Some("/usr/bin/x".to_string()),
                launch: "custom",
                builtin: false,
                hidden: false,
            },
        ];
        let preferences = ExternalAppPreferences {
            hidden: Vec::new(),
            order: Vec::new(),
            custom: vec![CustomApp {
                id: "custom-x".to_string(),
                label: "X".to_string(),
                executable: "/usr/bin/x".to_string(),
                argument_template: vec!["{file}".to_string(), "{line}".to_string()],
            }],
        };
        let mut positioned = target("/repo/a.rs");
        positioned.line = Some(9);
        let launch = resolve_launch("zed", &positioned, &entries, &preferences).unwrap();
        assert_eq!(launch.executable, PathBuf::from("/usr/bin/zed"));
        assert_eq!(launch.arguments, os(&["/repo/a.rs:9"]));
        let custom = resolve_launch("custom-x", &positioned, &entries, &preferences).unwrap();
        assert_eq!(custom.arguments, os(&["/repo/a.rs", "9"]));
        assert_eq!(
            resolve_launch("cursor", &positioned, &entries, &preferences)
                .unwrap_err()
                .code(),
            "workspace-file.external-app-unavailable"
        );
        assert_eq!(
            resolve_launch("nope", &positioned, &entries, &preferences)
                .unwrap_err()
                .code(),
            "workspace-file.external-app-unavailable"
        );
    }

    #[test]
    fn custom_app_validation_reports_structured_reasons() {
        let preferences = ExternalAppPreferences::default();
        let valid = CustomApp {
            id: "custom-x".to_string(),
            label: "X".to_string(),
            executable: "/usr/bin/x".to_string(),
            argument_template: vec!["{file}".to_string()],
        };
        assert_eq!(validate_custom_app(&valid, &preferences), Ok(()));
        let mut missing_file = valid.clone();
        missing_file.argument_template = vec!["--open".to_string()];
        assert_eq!(
            validate_custom_app(&missing_file, &preferences)
                .unwrap_err()
                .reason(),
            "template-missing-file"
        );
        let mut blank = valid.clone();
        blank.label = "  ".to_string();
        assert_eq!(
            validate_custom_app(&blank, &preferences)
                .unwrap_err()
                .reason(),
            "label-required"
        );
        assert!(custom_app_id("My Editor 2").starts_with("custom-my-editor-2-"));
        assert!(custom_app_id("   ").starts_with("custom-app-"));
        // Distinct labels never share an id, even when their slugs collide.
        assert_ne!(custom_app_id("My Editor"), custom_app_id("My-Editor"));
        assert_ne!(custom_app_id("记事本"), custom_app_id("编辑器"));
        assert_eq!(custom_app_id("记事本"), custom_app_id("记事本"));
    }

    #[test]
    fn detection_cache_expires_after_its_ttl() {
        let mut cache = DetectionCache {
            entries: Vec::new(),
            detected_at: None,
            ttl: Duration::from_millis(0),
        };
        assert!(cache.get().is_none());
        cache.install(Vec::new());
        // A zero TTL expires immediately on the next read.
        assert!(cache.get().is_none());
        cache.ttl = Duration::from_secs(60);
        cache.install(Vec::new());
        assert!(cache.get().is_some());
        cache.invalidate();
        assert!(cache.get().is_none());
    }
}
