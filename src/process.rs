mod deadline_group;
pub(crate) use deadline_group::DeadlineGroup;

use parking_lot::Mutex;
#[cfg(unix)]
use std::process::Stdio;
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{ChildStderr, ChildStdin, ChildStdout, Command as ProcessCommand, ExitStatus},
    sync::{Arc, LazyLock, Weak},
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::io::{Read, Seek};
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(unix)]
use std::sync::OnceLock;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

pub const PROCESS_GROUP_TERMINATION_GRACE: Duration = Duration::from_secs(2);
const PROCESS_GROUP_WAIT_INTERVAL: Duration = Duration::from_millis(20);

#[cfg(unix)]
const LOGIN_SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const LOGIN_SHELL_OUTPUT_LIMIT: u64 = 1024 * 1024;
#[cfg(unix)]
const LOGIN_SHELL_ENV_START: &[u8] = b"_GOLD_BAND_SHELL_ENV_START_";
#[cfg(unix)]
const LOGIN_SHELL_ENV_END: &[u8] = b"_GOLD_BAND_SHELL_ENV_END_";
#[cfg(unix)]
const LOGIN_SHELL_ENV_COMMAND: &str = "command printf '_GOLD_BAND_SHELL_ENV_START_'; command env; command printf '_GOLD_BAND_SHELL_ENV_END_'; exit";

#[cfg(unix)]
static LOGIN_SHELL_PATH: OnceLock<Option<OsString>> = OnceLock::new();

/// Resolves the PATH inherited by an external desktop child process.
///
/// Explicit adapter entries always have the highest priority. Unix desktop
/// builds then use the user's cached login-shell PATH before the current
/// process PATH. Windows refreshes the user and machine PATH values from the
/// registry for every launch. Common platform locations are appended last.
pub fn resolved_child_path(configured_path: Option<&OsStr>) -> Option<OsString> {
    let current_path = std::env::var_os("PATH");

    #[cfg(unix)]
    let login_shell_path = login_shell_path();
    #[cfg(not(unix))]
    let login_shell_path: Option<OsString> = None;

    #[cfg(windows)]
    let platform_paths = windows_registry_paths();
    #[cfg(not(windows))]
    let platform_paths = Vec::new();

    #[cfg(not(windows))]
    let suggested_dirs = suggested_unix_path_dirs();
    #[cfg(windows)]
    let suggested_dirs = suggested_windows_path_dirs();

    resolved_child_path_from_sources(
        configured_path,
        login_shell_path.as_deref(),
        current_path.as_deref(),
        &platform_paths,
        &suggested_dirs,
        !cfg!(windows),
    )
}

fn resolved_child_path_from_sources(
    configured_path: Option<&OsStr>,
    login_shell_path: Option<&OsStr>,
    current_path: Option<&OsStr>,
    platform_paths: &[OsString],
    appended_entries: &[PathBuf],
    case_sensitive: bool,
) -> Option<OsString> {
    let mut sources = Vec::new();
    if let Some(path) = configured_path.filter(|path| !path.is_empty()) {
        sources.push(path.to_os_string());
    }
    if let Some(path) = login_shell_path.filter(|path| !path.is_empty()) {
        sources.push(path.to_os_string());
    }
    if let Some(path) = current_path.filter(|path| !path.is_empty()) {
        sources.push(path.to_os_string());
    }
    sources.extend(platform_paths.iter().cloned());

    merge_path_sources(&sources, appended_entries, case_sensitive)
}

fn merge_path_sources(
    sources: &[OsString],
    appended_entries: &[PathBuf],
    case_sensitive: bool,
) -> Option<OsString> {
    let mut entries = Vec::new();
    for source in sources {
        for entry in std::env::split_paths(source) {
            push_unique_path(&mut entries, entry, case_sensitive);
        }
    }
    for entry in appended_entries {
        push_unique_path(&mut entries, entry.clone(), case_sensitive);
    }

    (!entries.is_empty())
        .then(|| std::env::join_paths(entries).ok())
        .flatten()
}

fn push_unique_path(entries: &mut Vec<PathBuf>, entry: PathBuf, case_sensitive: bool) {
    if entry.as_os_str().is_empty()
        || entries
            .iter()
            .any(|existing| paths_equal(existing, &entry, case_sensitive))
    {
        return;
    }
    entries.push(entry);
}

fn paths_equal(left: &Path, right: &Path, case_sensitive: bool) -> bool {
    if case_sensitive {
        left == right
    } else {
        left.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
    }
}

#[cfg(windows)]
fn windows_registry_paths() -> Vec<OsString> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    const USER_ENVIRONMENT: &str = "Environment";
    const MACHINE_ENVIRONMENT: &str =
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

    [
        (HKEY_CURRENT_USER, USER_ENVIRONMENT),
        (HKEY_LOCAL_MACHINE, MACHINE_ENVIRONMENT),
    ]
    .into_iter()
    .filter_map(|(hive, key)| {
        let value: String = RegKey::predef(hive)
            .open_subkey(key)
            .ok()?
            .get_value("Path")
            .ok()?;
        let expanded = expand_windows_environment_variables(&value);
        (!expanded.is_empty()).then(|| OsString::from(expanded))
    })
    .collect()
}

#[cfg(windows)]
fn expand_windows_environment_variables(value: &str) -> String {
    let environment = std::env::vars()
        .map(|(key, value)| (key.to_ascii_uppercase(), value))
        .collect::<std::collections::HashMap<_, _>>();
    expand_windows_environment_variables_with(value, |name| {
        environment.get(&name.to_ascii_uppercase()).cloned()
    })
}

#[cfg(windows)]
fn expand_windows_environment_variables_with(
    value: &str,
    resolve: impl Fn(&str) -> Option<String>,
) -> String {
    let mut expanded = String::with_capacity(value.len());
    let mut remainder = value;
    while let Some(start) = remainder.find('%') {
        expanded.push_str(&remainder[..start]);
        let after_start = &remainder[start + 1..];
        let Some(end) = after_start.find('%') else {
            expanded.push_str(&remainder[start..]);
            return expanded;
        };
        let name = &after_start[..end];
        if let Some(resolved) = (!name.is_empty()).then(|| resolve(name)).flatten() {
            expanded.push_str(&resolved);
        } else {
            expanded.push('%');
            expanded.push_str(name);
            expanded.push('%');
        }
        remainder = &after_start[end + 1..];
    }
    expanded.push_str(remainder);
    expanded
}

#[cfg(not(windows))]
fn suggested_unix_path_dirs() -> Vec<PathBuf> {
    suggested_unix_path_dirs_with_home(dirs::home_dir().as_deref())
}

#[cfg(not(windows))]
fn suggested_unix_path_dirs_with_home(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        push_dir_if_exists(&mut dirs, home.join(".local/bin"));
        push_dir_if_exists(&mut dirs, home.join(".cargo/bin"));
        push_dir_if_exists(&mut dirs, home.join(".volta/bin"));
        for dir in nvm_bin_dirs(home) {
            push_dir_if_exists(&mut dirs, dir);
        }
    }
    push_dir_if_exists(&mut dirs, PathBuf::from("/opt/homebrew/bin"));
    push_dir_if_exists(&mut dirs, PathBuf::from("/opt/homebrew/sbin"));
    push_dir_if_exists(&mut dirs, PathBuf::from("/usr/local/bin"));
    push_dir_if_exists(&mut dirs, PathBuf::from("/usr/local/sbin"));
    dirs
}

#[cfg(not(windows))]
fn nvm_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let versions_dir = home.join(".nvm/versions/node");
    let Ok(entries) = std::fs::read_dir(versions_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path().join("bin")))
        .collect()
}

fn push_dir_if_exists(dirs: &mut Vec<PathBuf>, dir: PathBuf) {
    if dir.is_dir() && !dirs.iter().any(|existing| existing == &dir) {
        dirs.push(dir);
    }
}

#[cfg(windows)]
fn suggested_windows_path_dirs() -> Vec<PathBuf> {
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let local_app_data = std::env::var_os("LocalAppData")
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir);
    suggested_windows_path_dirs_from(
        program_files.as_deref(),
        program_files_x86.as_deref(),
        local_app_data.as_deref(),
    )
}

fn suggested_windows_path_dirs_from(
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(root) = program_files {
        push_dir_if_exists(&mut dirs, root.join("Git").join("cmd"));
    }
    if let Some(root) = program_files_x86 {
        push_dir_if_exists(&mut dirs, root.join("Git").join("cmd"));
    }
    if let Some(root) = local_app_data {
        push_dir_if_exists(&mut dirs, root.join("Programs").join("Git").join("cmd"));
    }
    dirs
}

#[cfg(unix)]
fn login_shell_path() -> Option<OsString> {
    LOGIN_SHELL_PATH
        .get_or_init(|| {
            discover_login_shell_path(
                &login_shell_candidates(),
                dirs::home_dir().as_deref(),
                LOGIN_SHELL_PATH_TIMEOUT,
            )
        })
        .clone()
}

#[cfg(unix)]
fn login_shell_candidates() -> Vec<PathBuf> {
    use uzers::os::unix::UserExt;

    let account_shell =
        uzers::get_user_by_uid(uzers::get_current_uid()).map(|user| user.shell().to_path_buf());
    let environment_shell = std::env::var_os("SHELL").map(PathBuf::from);

    #[cfg(target_os = "macos")]
    let fallbacks = ["/bin/zsh", "/bin/bash", "/bin/sh"];
    #[cfg(not(target_os = "macos"))]
    let fallbacks = ["/bin/bash", "/bin/zsh", "/bin/sh"];

    login_shell_candidates_from(
        account_shell,
        environment_shell,
        &fallbacks.map(PathBuf::from),
    )
}

#[cfg(unix)]
fn login_shell_candidates_from(
    account_shell: Option<PathBuf>,
    environment_shell: Option<PathBuf>,
    fallback_shells: &[PathBuf],
) -> Vec<PathBuf> {
    let mut shells = Vec::new();
    for shell in account_shell
        .into_iter()
        .chain(environment_shell)
        .chain(fallback_shells.iter().cloned())
    {
        if shell.is_file() && !shells.iter().any(|existing| existing == &shell) {
            shells.push(shell);
        }
    }
    shells
}

#[cfg(unix)]
fn discover_login_shell_path(
    shells: &[PathBuf],
    home: Option<&Path>,
    timeout: Duration,
) -> Option<OsString> {
    let deadline = Instant::now().checked_add(timeout)?;
    for shell in shells {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match run_login_shell_path(shell, home, remaining) {
            Ok(Some(path)) => return Some(path),
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(shell = %shell.display(), %error, "failed to read login-shell PATH");
            }
        }
    }
    None
}

#[cfg(unix)]
fn run_login_shell_path(
    shell: &Path,
    home: Option<&Path>,
    timeout: Duration,
) -> std::io::Result<Option<OsString>> {
    let mut output_file = tempfile::tempfile()?;
    let child_output = output_file.try_clone()?;
    let mut command = background_command(shell);
    command
        .args(["-ilc", LOGIN_SHELL_ENV_COMMAND])
        .stdin(Stdio::null())
        .stdout(Stdio::from(child_output))
        .stderr(Stdio::null())
        .env("DISABLE_AUTO_UPDATE", "true")
        .env("ZSH_TMUX_AUTOSTARTED", "true")
        .env("ZSH_TMUX_AUTOSTART", "false");
    if let Some(home) = home.filter(|path| path.is_dir()) {
        command.current_dir(home);
    }

    let mut child = ManagedProcessGroup::spawn(&mut command)?;
    let Some(status) = child.wait_timeout(timeout)? else {
        let _ = child.force_kill();
        return Ok(None);
    };
    if !status.success() {
        return Ok(None);
    }

    output_file.rewind()?;
    let mut output = Vec::new();
    output_file
        .take(LOGIN_SHELL_OUTPUT_LIMIT)
        .read_to_end(&mut output)?;
    Ok(parse_login_shell_path_output(&output))
}

#[cfg(unix)]
fn parse_login_shell_path_output(output: &[u8]) -> Option<OsString> {
    let start = find_bytes(output, LOGIN_SHELL_ENV_START)? + LOGIN_SHELL_ENV_START.len();
    let end = find_bytes(&output[start..], LOGIN_SHELL_ENV_END)? + start;
    let environment = &output[start..end];
    for line in environment.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(path) = line.strip_prefix(b"PATH=")
            && !path.is_empty()
        {
            return Some(OsString::from_vec(path.to_vec()));
        }
    }
    None
}

#[cfg(unix)]
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    (!needle.is_empty())
        .then(|| {
            haystack
                .windows(needle.len())
                .position(|window| window == needle)
        })
        .flatten()
}

pub fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = resolved_child_path(None);
    find_executable_in_paths(name, path_var.as_deref())
}

pub fn find_executable_in_paths(name: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(&path_var) {
        #[cfg(windows)]
        {
            for candidate in windows_executable_candidates(&dir, name) {
                if is_usable_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let candidate = dir.join(name);
            if is_usable_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_usable_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(windows)]
    if metadata.len() == 0 {
        return false;
    }
    true
}

#[cfg(windows)]
fn windows_executable_candidates(dir: &Path, name: &str) -> Vec<PathBuf> {
    const EXECUTABLE_EXTENSIONS: [&str; 4] = ["exe", "com", "cmd", "bat"];

    if Path::new(name).extension().is_some() {
        return vec![dir.join(name)];
    }

    EXECUTABLE_EXTENSIONS
        .iter()
        .map(|extension| dir.join(format!("{name}.{extension}")))
        .collect()
}

/// Creates a command for non-interactive background work.
///
/// Desktop runtime callers should use this for helper CLI processes such as Git,
/// MCP stdio checks, and Windows shell fallbacks so the app does not surface a
/// transient console window while the command runs.
pub fn background_command(program: impl AsRef<OsStr>) -> ProcessCommand {
    #[allow(clippy::disallowed_methods)] // The single sanctioned constructor.
    let mut command = ProcessCommand::new(program);
    apply_background_process_flags(&mut command);
    command
}

pub fn apply_background_process_flags(_command: &mut ProcessCommand) {
    #[cfg(windows)]
    _command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(windows)]
mod windows_job;
#[cfg(windows)]
use windows_job::ProcessTree;
#[cfg(unix)]
mod unix_group;
#[cfg(unix)]
use unix_group::ProcessTree;

type Registry = Arc<Mutex<RegistryState>>;
static LIVE_PROCESS_GROUPS: LazyLock<Registry> = LazyLock::new(Registry::default);

#[derive(Debug, Default)]
struct RegistryState {
    closed: bool,
    shutdown_deadline: Option<Instant>,
    serial: u64,
    starting: usize,
    live: HashMap<u64, TerminationHandle>,
    peak: usize,
    unconfirmed: usize,
}

/// A reservation covers admission through group publication or rollback.
/// Synchronous output calls retain it through completion instead. No OS
/// operation runs under the registry lock.
struct Reservation<'a> {
    id: u64,
    registry: &'a Registry,
}

fn admission_closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "managed process admission closed",
    )
}

impl<'a> Reservation<'a> {
    fn begin(registry: &'a Registry) -> io::Result<Self> {
        let mut state = registry.lock();
        if state.closed {
            return Err(admission_closed());
        }
        state.serial = state
            .serial
            .checked_add(1)
            .ok_or_else(|| io::Error::other("process identity exhausted"))?;
        state.starting += 1;
        Ok(Self {
            id: state.serial,
            registry,
        })
    }

    fn spawn(self, command: &mut ProcessCommand) -> io::Result<ManagedProcessGroup> {
        if self.registry.lock().closed {
            return Err(admission_closed());
        }
        #[cfg(windows)]
        let mut tree = ProcessTree::spawn(command, self.registry)?;
        #[cfg(unix)]
        let mut tree = ProcessTree::spawn(command)?;
        let child = tree.child();
        let (pid, stdin, stdout, stderr) = (
            child.id(),
            child.stdin.take(),
            child.stdout.take(),
            child.stderr.take(),
        );
        let control = Arc::new(Mutex::new(GroupState::Running {
            tree,
            force_deadline: None,
            #[cfg(unix)]
            graceful: false,
        }));
        let handle = TerminationHandle {
            id: self.id,
            control: Arc::downgrade(&control),
        };
        let mut group = ManagedProcessGroup {
            pid,
            stdin,
            stdout,
            stderr,
            control,
            handle,
            registry: self.registry.clone(),
        };
        #[cfg(test)]
        lifecycle_tests::before_publication(self.registry);
        let mut state = self.registry.lock();
        if state.closed {
            drop(state);
            // Still counted as starting, never made visible to the caller.
            let deadline = group.cleanup_deadline();
            group.force_before(deadline, false)?;
            return Err(admission_closed());
        }
        state.live.insert(self.id, group.handle.clone());
        let live = state.live.len();
        state.peak = state.peak.max(live);
        drop(state);
        tracing::debug!(
            instance = self.id,
            pid,
            live,
            "managed process group published"
        );
        Ok(group)
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.registry.lock().starting -= 1;
    }
}

/// Preserve Command::output's pipe handling and normal completion semantics
/// for synchronous Git commands, including repository writes. Closing admission
/// rejects new calls and counts outstanding ones against the shared deadline.
pub(crate) fn admitted_output(command: &mut ProcessCommand) -> io::Result<std::process::Output> {
    let _reservation = Reservation::begin(&LIVE_PROCESS_GROUPS)?;
    command.output()
}

#[derive(Debug)]
enum GroupState {
    Running {
        tree: ProcessTree,
        force_deadline: Option<Instant>,
        #[cfg(unix)]
        graceful: bool,
    },
    Complete(ExitStatus),
    Unconfirmed,
}

#[derive(Clone, Debug)]
pub(crate) struct TerminationHandle {
    id: u64,
    // Neither the registry nor a pending snapshot keeps the Job, child or pipes alive.
    control: Weak<Mutex<GroupState>>,
}

#[derive(PartialEq, Eq, Debug)]
enum ForceDisposition {
    Submitted,
    AlreadyRequested,
    Revoked,
}

impl TerminationHandle {
    fn request_force(&self, deadline: Instant) -> io::Result<ForceDisposition> {
        let Some(control) = self.control.upgrade() else {
            return Ok(ForceDisposition::Revoked);
        };
        let mut guard = control.lock();
        let GroupState::Running {
            tree,
            force_deadline,
            ..
        } = &mut *guard
        else {
            return Ok(ForceDisposition::Revoked);
        };
        if let Some(previous) = force_deadline {
            *previous = (*previous).min(deadline);
            return Ok(ForceDisposition::AlreadyRequested);
        }
        #[cfg(test)]
        lifecycle_tests::record_request(tree.child().id())?;
        tree.kill()?;
        *force_deadline = Some(deadline);
        Ok(ForceDisposition::Submitted)
    }

    fn unregister(&self, registry: &Registry) {
        let mut state = registry.lock();
        if state
            .live
            .get(&self.id)
            .is_some_and(|entry| Weak::ptr_eq(&entry.control, &self.control))
        {
            state.live.remove(&self.id);
        }
    }

    fn poll(
        &self,
        registry: &Registry,
        _deadline: Option<Instant>,
    ) -> io::Result<Option<ExitStatus>> {
        self.poll_with(
            registry,
            #[cfg(target_os = "linux")]
            |group| unix_group::has_descendants(group, _deadline),
            #[cfg(all(unix, not(target_os = "linux")))]
            unix_group::has_descendants,
        )
    }

    fn poll_with(
        &self,
        registry: &Registry,
        #[cfg(unix)] observe: impl FnOnce(u32) -> io::Result<bool>,
    ) -> io::Result<Option<ExitStatus>> {
        #[cfg(test)]
        lifecycle_tests::record_poll();
        let Some(control) = self.control.upgrade() else {
            return Err(io::ErrorKind::NotConnected.into());
        };
        let mut guard = control.lock();
        #[cfg(unix)]
        if let GroupState::Running { tree, .. } = &mut *guard {
            if !tree.leader_exited()? {
                return Ok(None);
            }
            let group = tree.child().id();
            // A /proc enumeration can be slow. Never block a termination
            // request behind it. Re-check the very same control before reaping.
            drop(guard);
            let descendants = observe(group);
            guard = control.lock();
            if matches!(*guard, GroupState::Running { .. }) && descendants? {
                return Ok(None);
            }
        }
        let status = match &mut *guard {
            GroupState::Complete(status) => return Ok(Some(*status)),
            GroupState::Unconfirmed => return Err(io::ErrorKind::NotConnected.into()),
            GroupState::Running { tree, .. } => {
                let Some(status) = tree.try_wait()? else {
                    return Ok(None);
                };
                status
            }
        };
        *guard = GroupState::Complete(status);
        self.unregister(registry);
        drop(guard);
        tracing::debug!(instance = self.id, ?status, "managed process group exited");
        Ok(Some(status))
    }
}

/// The sole owner of a child process group and its unclaimed pipes. A snapshot
/// can request termination, but cannot keep any of these resources alive.
#[derive(Debug)]
pub struct ManagedProcessGroup {
    pid: u32,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    control: Arc<Mutex<GroupState>>,
    handle: TerminationHandle,
    registry: Registry,
}

impl ManagedProcessGroup {
    pub fn spawn(command: &mut ProcessCommand) -> io::Result<Self> {
        Self::spawn_in(command, &LIVE_PROCESS_GROUPS)
    }

    fn spawn_in(command: &mut ProcessCommand, registry: &Registry) -> io::Result<Self> {
        Reservation::begin(registry)?.spawn(command)
    }

    pub fn id(&self) -> u32 {
        self.pid
    }

    // Preserve the original control for the subsequent shared observation.
    // A snapshot cannot outlive the owner's authority to signal this group.
    pub(crate) fn submit_force(
        &self,
        confirmation: Option<Instant>,
    ) -> io::Result<Option<TerminationHandle>> {
        let deadline = confirmation.unwrap_or_else(|| self.cleanup_deadline());
        match self.handle.request_force(deadline)? {
            ForceDisposition::Revoked => Ok(None),
            _ => Ok(Some(self.handle.clone())),
        }
    }

    pub(crate) fn confirmed_status(&self) -> Option<ExitStatus> {
        match &*self.control.lock() {
            GroupState::Complete(status) => Some(*status),
            _ => None,
        }
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.stderr.take()
    }

    #[cfg(all(test, any(windows, target_os = "linux")))]
    pub(crate) fn fixture_leader_exited(&mut self) -> bool {
        match &mut *self.control.lock() {
            #[cfg(windows)]
            GroupState::Running { tree, .. } => tree.child().try_wait().unwrap().is_some(),
            #[cfg(target_os = "linux")]
            GroupState::Running { tree, .. } => tree.leader_exited().unwrap(),
            GroupState::Complete(_) => true,
            GroupState::Unconfirmed => false,
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.poll_until(None)
    }

    fn poll_until(&self, deadline: Option<Instant>) -> io::Result<Option<ExitStatus>> {
        #[cfg(test)]
        if FIXTURE_OBSERVATION_ERRORS.get() > 0 {
            FIXTURE_OBSERVATION_ERRORS.set(FIXTURE_OBSERVATION_ERRORS.get() - 1);
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.handle.poll(&self.registry, deadline)
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        self.wait_until(None)?
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }

    pub fn wait_timeout(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        self.wait_until(Some(Instant::now() + timeout))
    }

    fn wait_until(&mut self, deadline: Option<Instant>) -> io::Result<Option<ExitStatus>> {
        #[cfg(windows)]
        if deadline.is_none_or(|until| until > Instant::now()) {
            let leader = match &*self.control.lock() {
                GroupState::Running { tree, .. } => Some(tree.leader()?),
                _ => None,
            };
            if let Some(leader) = leader {
                ProcessTree::wait_leader(
                    leader,
                    deadline.map(|until| until.saturating_duration_since(Instant::now())),
                )?;
            }
        }
        loop {
            match self.poll_until(deadline) {
                Ok(Some(status)) => return Ok(Some(status)),
                Ok(None) => {}
                Err(error)
                    if error.kind() == io::ErrorKind::TimedOut
                        && deadline.is_some_and(|end| Instant::now() >= end) =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
            let remaining = deadline
                .map(|until| until.saturating_duration_since(Instant::now()))
                .unwrap_or(PROCESS_GROUP_WAIT_INTERVAL);
            if remaining.is_zero() {
                return Ok(None);
            }
            thread::sleep(PROCESS_GROUP_WAIT_INTERVAL.min(remaining));
        }
    }

    pub fn terminate(&mut self, grace: Duration) -> io::Result<()> {
        let now = Instant::now();
        if grace.is_zero() {
            // Submission only. The final owner retains one bounded cleanup
            // interval if no other caller confirms this request.
            return self.force_before(now + PROCESS_GROUP_TERMINATION_GRACE, true);
        }
        self.terminate_until(now + grace)
    }

    pub(crate) fn terminate_until(&mut self, deadline: Instant) -> io::Result<()> {
        #[cfg(unix)]
        let started = Instant::now();
        #[cfg(unix)]
        if started < deadline {
            {
                let mut guard = self.control.lock();
                if let GroupState::Running {
                    tree,
                    force_deadline: None,
                    graceful,
                } = &mut *guard
                    && !*graceful
                {
                    tree.terminate()?;
                    *graceful = true;
                }
            }
            // Leave part of the caller's budget for SIGKILL and confirmation.
            return self.finish_graceful(started + (deadline - started) / 2, deadline);
        }
        // Even an elapsed deadline requires submission and a nonblocking poll.
        self.force_before(deadline, false)
    }

    #[cfg(any(unix, test))]
    fn finish_graceful(&mut self, grace_end: Instant, deadline: Instant) -> io::Result<()> {
        match self.wait_until(Some(grace_end)) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => self.force_before(deadline, false),
            Err(observation) => {
                // A failed member scan cannot prove exit. The signal path
                // independently revalidates the pinned leader before SIGKILL.
                if let Err(error) = self.force_before(deadline, false) {
                    tracing::warn!(instance = self.handle.id, %observation, %error, "forced process group exit unconfirmed");
                }
                Err(observation)
            }
        }
    }

    fn force_before(&mut self, deadline: Instant, submit_only: bool) -> io::Result<()> {
        let started = Instant::now();
        let disposition = self.handle.request_force(deadline)?;
        let submitted = started.elapsed();
        let confirmed = self
            .wait_until(Some(if submit_only { started } else { deadline }))?
            .is_some();
        tracing::debug!(instance=self.handle.id, ?disposition, ?submitted, elapsed=?started.elapsed(), confirmed, "managed process termination");
        if !confirmed {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    pub fn force_kill(&mut self) -> io::Result<()> {
        self.force_before(self.cleanup_deadline(), false)
    }

    fn cleanup_deadline(&self) -> Instant {
        let deadline = Instant::now() + PROCESS_GROUP_TERMINATION_GRACE;
        self.registry
            .lock()
            .shutdown_deadline
            .map_or(deadline, |limit| deadline.min(limit))
    }
}

impl Drop for ManagedProcessGroup {
    fn drop(&mut self) {
        let previous = match &*self.control.lock() {
            GroupState::Running { force_deadline, .. } => *force_deadline,
            _ => return,
        };
        let limit = self.cleanup_deadline();
        let deadline = previous.map_or(limit, |previous| previous.min(limit));
        if let Err(error) = self.force_before(deadline, false) {
            let mut guard = self.control.lock();
            // A group observation failure says nothing about the direct child.
            // Revoke every snapshot's signal authority before releasing a Unix
            // leader's PID, even if a concurrent poll is still scanning /proc.
            let mut tree = match std::mem::replace(&mut *guard, GroupState::Unconfirmed) {
                GroupState::Running { tree, .. } => tree,
                finished => {
                    *guard = finished;
                    return;
                }
            };
            drop(guard);
            self.registry.lock().unconfirmed += 1;
            self.handle.unregister(&self.registry);

            // Never wait past the shutdown deadline or infer group completion
            // from reaping the leader. No group operations are legal from here.
            let leader = tree.child().try_wait();
            #[cfg(test)]
            if matches!(leader, Ok(Some(_))) {
                lifecycle_tests::REAPED_LEADER.set(Some(self.pid));
            }
            tracing::warn!(instance=self.handle.id, %error, ?leader, "managed process exit unconfirmed");
        }
    }
}

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
thread_local! {
    pub(crate) static FIXTURE_OBSERVATION_ERRORS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(all(test, target_os = "linux"))]
pub(crate) use lifecycle_tests::FIXTURE_PROC;
#[cfg(test)]
pub(crate) use lifecycle_tests::{
    take_fixture_termination_requests, take_fixture_termination_trace, waiting_command,
};

pub fn close_managed_process_admission() {
    LIVE_PROCESS_GROUPS.lock().closed = true;
}

/// Force every current instance before checking any of them. All confirmations
/// and all earlier reservations share the same caller-owned deadline.
pub fn force_terminate_all_managed_process_groups(deadline: Instant) -> io::Result<()> {
    force_all(&LIVE_PROCESS_GROUPS, deadline)
}

fn force_all(registry: &Registry, deadline: Instant) -> io::Result<()> {
    let started = Instant::now();
    let mut handles = {
        let mut state = registry.lock();
        state.closed = true;
        state.shutdown_deadline = Some(deadline);
        state.live.values().cloned().collect::<Vec<_>>()
    };
    let mut failed = None;
    let mut refused = 0;
    handles.retain(|handle| match handle.request_force(deadline) {
        Ok(ForceDisposition::Revoked) => false,
        Ok(_) => true,
        Err(error) => {
            refused += 1;
            failed.get_or_insert(error);
            false
        }
    });
    let submitted = started.elapsed();
    if let Err(error) = confirm_submitted(registry, handles, deadline) {
        failed.get_or_insert(error);
    }
    loop {
        let state = registry.lock();
        let (live, peak, starting, unconfirmed) = (
            state.live.len(),
            state.peak,
            state.starting,
            state.unconfirmed,
        );
        drop(state);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if starting == 0 || remaining.is_zero() {
            let unconfirmed = unconfirmed + live + starting;
            tracing::info!(live, peak, starting, refused, unconfirmed, ?submitted, elapsed=?started.elapsed(), "managed process shutdown summary");
            return match failed {
                Some(error) => Err(error),
                None if unconfirmed != 0 => Err(io::ErrorKind::TimedOut.into()),
                None => Ok(()),
            };
        }
        thread::sleep(PROCESS_GROUP_WAIT_INTERVAL.min(remaining));
    }
}

/// Observe only the submitted instances. Unlike application exit, an ACP
/// close neither seals admission nor waits for unrelated reservations.
pub(crate) fn confirm_process_groups(
    handles: Vec<TerminationHandle>,
    deadline: Instant,
) -> io::Result<()> {
    confirm_submitted(&LIVE_PROCESS_GROUPS, handles, deadline)
}

fn confirm_submitted(
    registry: &Registry,
    mut handles: Vec<TerminationHandle>,
    deadline: Instant,
) -> io::Result<()> {
    let mut failed = None;
    while !handles.is_empty() {
        if Instant::now() >= deadline {
            return Err(failed.unwrap_or_else(|| io::ErrorKind::TimedOut.into()));
        }
        // Only leaders already pinned by WNOWAIT before the scan may consume
        // this round's observations. A later exit must wait for a fresh scan.
        #[cfg(target_os = "linux")]
        let observations = observe_exited_groups(&handles, deadline);
        handles.retain(|handle| {
            #[cfg(target_os = "linux")]
            let poll = handle.poll_with(registry, |id| {
                let groups = observations
                    .as_ref()
                    .map_err(|error| io::Error::from(error.kind()))?;
                match groups.get(&(id as i32)) {
                    Some(state) => state.has_running_member(),
                    None => Ok(true),
                }
            });
            #[cfg(not(target_os = "linux"))]
            let poll = handle.poll(registry, Some(deadline));
            match poll {
                Ok(None) => true,
                Ok(Some(_)) => false,
                Err(error) => {
                    // The owner may have completed and revoked the snapshot.
                    if registry.lock().live.contains_key(&handle.id) {
                        failed.get_or_insert(error);
                    }
                    false
                }
            }
        });
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failed.unwrap_or_else(|| io::ErrorKind::TimedOut.into()));
        }
        if !handles.is_empty() {
            thread::sleep(PROCESS_GROUP_WAIT_INTERVAL.min(remaining));
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(all(target_os = "linux", test))]
fn process_group_is_alive(group_id: u32) -> bool {
    process_group_has_running_member(Path::new("/proc"), group_id as i32, None).unwrap()
}

#[cfg(target_os = "linux")]
fn observe_exited_groups(
    handles: &[TerminationHandle],
    deadline: Instant,
) -> io::Result<HashMap<i32, ProcGroup>> {
    let mut groups = HashMap::new();
    for handle in handles {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(control) = handle.control.upgrade()
            && let GroupState::Running { tree, .. } = &mut *control.lock()
            && matches!(tree.leader_exited(), Ok(true))
        {
            groups.insert(tree.child().id() as i32, ProcGroup::default());
        }
    }
    scan_process_groups(Path::new("/proc"), &mut groups, Some(deadline))?;
    Ok(groups)
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct ProcGroup {
    saw_leader: bool,
    running: bool,
}

#[cfg(any(target_os = "linux", test))]
impl ProcGroup {
    fn has_running_member(&self) -> io::Result<bool> {
        if self.running || self.saw_leader {
            Ok(self.running)
        } else {
            Err(io::ErrorKind::NotConnected.into())
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn process_group_has_running_member(
    proc_root: &Path,
    group_id: i32,
    deadline: Option<Instant>,
) -> io::Result<bool> {
    let mut groups = HashMap::from([(group_id, ProcGroup::default())]);
    scan_process_groups(proc_root, &mut groups, deadline)?;
    groups[&group_id].has_running_member()
}

/// Inspect only the requested groups in one pass. Disappearing processes are
/// normal, but an incomplete scan must never prove that a group has exited.
#[cfg(any(target_os = "linux", test))]
fn scan_process_groups(
    proc_root: &Path,
    groups: &mut HashMap<i32, ProcGroup>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let mut remaining = groups.len();
    if remaining == 0 {
        return Ok(());
    }
    if deadline.is_some_and(|at| Instant::now() >= at) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    #[cfg(all(test, target_os = "linux"))]
    lifecycle_tests::record_scan();
    for entry in std::fs::read_dir(proc_root)? {
        if deadline.is_some_and(|at| Instant::now() >= at) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let bytes = match std::fs::read(entry.path().join("stat")) {
            Ok(bytes) => bytes,
            Err(error) if process_vanished(&error) => continue,
            Err(error) => return Err(error),
        };
        let (state, group) = proc_stat_state_and_group(&String::from_utf8_lossy(&bytes))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        if let Some(observed) = groups.get_mut(&group) {
            observed.saw_leader |= pid == group;
            if !observed.running && !matches!(state, 'Z' | 'X') {
                observed.running = true;
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
    }
    if deadline.is_some_and(|at| Instant::now() >= at) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

/// A process that disappeared between the directory listing and the stat read
/// reports ENOENT once its dentry is gone and, on Linux, ESRCH while only the
/// task is gone but its dentry is still listed. Both prove absence; any other
/// failure leaves the scan incomplete.
#[cfg(any(target_os = "linux", test))]
fn process_vanished(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        error.raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// State and process group of a `/proc/<pid>/stat` line: `pid (comm) state ppid pgrp ...`,
/// where `comm` may itself contain spaces and parentheses.
#[cfg(any(target_os = "linux", test))]
fn proc_stat_state_and_group(stat: &str) -> Option<(char, i32)> {
    let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
    let state = fields.next()?.chars().next()?;
    let group = fields.nth(1)?.parse().ok()?;
    Some((state, group))
}

#[cfg(test)]
mod tests {
    use super::{
        ManagedProcessGroup, merge_path_sources, paths_equal, resolved_child_path_from_sources,
    };
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader, Read};
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    #[cfg(target_os = "linux")]
    use std::time::Duration;

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_scan_treats_both_vanished_process_errors_as_disappeared() {
        assert!(super::process_vanished(&std::io::Error::from_raw_os_error(
            libc::ENOENT
        )));
        assert!(super::process_vanished(&std::io::Error::from_raw_os_error(
            libc::ESRCH
        )));
        assert!(!super::process_vanished(
            &std::io::Error::from_raw_os_error(libc::EACCES)
        ));
        assert!(!super::process_vanished(&std::io::Error::other("stat")));
    }

    #[test]
    fn path_sources_preserve_priority_and_remove_duplicates() {
        let configured = std::env::join_paths(["configured-bin", "shared-bin"]).unwrap();
        let current = std::env::join_paths(["current-bin", "shared-bin"]).unwrap();
        let user = std::env::join_paths(["user-bin", "shared-bin"]).unwrap();
        let system = std::env::join_paths(["system-bin", "current-bin"]).unwrap();

        let merged = merge_path_sources(
            &[configured, current, user, system],
            &["fallback-bin".into()],
            true,
        )
        .unwrap();
        let entries = std::env::split_paths(&merged).collect::<Vec<_>>();

        assert_eq!(
            entries,
            vec![
                Path::new("configured-bin"),
                Path::new("shared-bin"),
                Path::new("current-bin"),
                Path::new("user-bin"),
                Path::new("system-bin"),
                Path::new("fallback-bin"),
            ]
        );
    }

    #[test]
    fn windows_path_comparison_is_ascii_case_insensitive() {
        assert!(paths_equal(
            Path::new(r"C:\Users\Example\bin"),
            Path::new(r"c:\users\example\BIN"),
            false,
        ));
        assert!(!paths_equal(
            Path::new(r"C:\Users\Example\bin"),
            Path::new(r"c:\users\example\BIN"),
            true,
        ));
    }

    #[test]
    fn empty_sources_do_not_create_an_empty_path() {
        assert_eq!(merge_path_sources(&[], &[], true), None::<OsString>);
    }

    #[test]
    fn resolved_child_path_preserves_cross_platform_source_priority() {
        let configured = std::env::join_paths(["configured-bin", "shared-bin"]).unwrap();
        let login = std::env::join_paths(["login-bin", "shared-bin"]).unwrap();
        let current = std::env::join_paths(["current-bin", "login-bin"]).unwrap();
        let platform = std::env::join_paths(["platform-bin", "current-bin"]).unwrap();

        let resolved = resolved_child_path_from_sources(
            Some(configured.as_os_str()),
            Some(login.as_os_str()),
            Some(current.as_os_str()),
            &[platform],
            &[PathBuf::from("fallback-bin")],
            true,
        )
        .unwrap();

        assert_eq!(
            std::env::split_paths(&resolved).collect::<Vec<_>>(),
            vec![
                Path::new("configured-bin"),
                Path::new("shared-bin"),
                Path::new("login-bin"),
                Path::new("current-bin"),
                Path::new("platform-bin"),
                Path::new("fallback-bin"),
            ]
        );
    }

    #[test]
    fn managed_process_group_kills_descendants_and_closes_pipes() {
        #[cfg(unix)]
        let (program, args): (&str, Vec<&str>) = (
            "/bin/sh",
            // Report readiness from the descendant after it installs the trap.
            vec![
                "-c",
                r#"sh -c 'trap "" TERM; echo $$; while :; do sleep 1; done' &"#,
            ],
        );
        #[cfg(windows)]
        let (program, args): (&str, Vec<&str>) = (
            "powershell.exe",
            vec![
                "-NoProfile",
                "-Command",
                "$p=Start-Process ping.exe -ArgumentList '-n','60','127.0.0.1' -PassThru -WindowStyle Hidden; Write-Output $p.Id",
            ],
        );

        let mut command = super::background_command(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ManagedProcessGroup::spawn(&mut command).unwrap();
        let mut stdout = BufReader::new(child.take_stdout().unwrap());
        let mut descendant_pid = String::new();
        stdout.read_line(&mut descendant_pid).unwrap();
        assert!(descendant_pid.trim().parse::<u32>().is_ok());

        child
            .terminate(super::PROCESS_GROUP_TERMINATION_GRACE)
            .unwrap();
        let mut remainder = Vec::new();
        stdout.read_to_end(&mut remainder).unwrap();
        assert!(child.try_wait().unwrap().is_some());

        #[cfg(windows)]
        {
            let descendant_pid = descendant_pid.trim();
            let status = super::background_command("powershell.exe")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!(
                        "if (Get-Process -Id {descendant_pid} -ErrorAction SilentlyContinue) {{ exit 1 }}"
                    ),
                ])
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_group_of_unreaped_zombies_is_not_alive() {
        use std::os::unix::process::CommandExt;

        // A group whose only member is killed and never reaped, like an orphan
        // adopted by a container PID 1 that is not an init (here: this test).
        let mut member = super::background_command("sleep");
        member.arg("60").stdin(Stdio::null());
        member.process_group(0);
        let mut member = member.spawn().unwrap();
        let group_id = member.id();
        assert!(super::process_group_is_alive(group_id));

        unsafe { libc::kill(group_id as i32, libc::SIGKILL) };
        let stat = format!("/proc/{group_id}/stat");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&stat)
            .ok()
            .and_then(|stat| super::proc_stat_state_and_group(&stat))
            .is_none_or(|(state, _)| state != 'Z')
        {
            assert!(
                std::time::Instant::now() < deadline,
                "member never became a zombie"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(unsafe { libc::kill(-(group_id as i32), 0) }, 0);
        assert!(!super::process_group_is_alive(group_id));
        member.wait().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_parsing_tolerates_parentheses_in_the_command_name() {
        assert_eq!(
            super::proc_stat_state_and_group("42 (node (x) y) Z 1 40 40 0 -1"),
            Some(('Z', 40))
        );
        assert_eq!(super::proc_stat_state_and_group("garbage"), None);
    }

    #[test]
    fn windows_suggested_git_cmd_dirs_are_appended_when_present() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let program_files = temp.path().join("Program Files");
        let git_cmd = program_files.join("Git").join("cmd");
        fs::create_dir_all(&git_cmd).unwrap();
        let local_app_data = temp.path().join("Local");
        fs::create_dir_all(local_app_data.join("Programs").join("Git").join("cmd")).unwrap();

        let dirs = super::suggested_windows_path_dirs_from(
            Some(program_files.as_path()),
            None,
            Some(local_app_data.as_path()),
        );

        assert_eq!(
            dirs,
            vec![
                git_cmd,
                local_app_data.join("Programs").join("Git").join("cmd"),
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_lookup_skips_empty_app_execution_alias() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let alias_dir = temp.path().join("WindowsApps");
        let git_cmd = temp.path().join("Git").join("cmd");
        fs::create_dir_all(&alias_dir).unwrap();
        fs::create_dir_all(&git_cmd).unwrap();
        fs::write(alias_dir.join("git.exe"), "").unwrap();
        fs::write(git_cmd.join("git.exe"), "git").unwrap();
        let path = std::env::join_paths([&alias_dir, &git_cmd]).unwrap();

        let resolved = super::find_executable_in_paths("git", Some(path.as_os_str()));

        assert_eq!(resolved, Some(git_cmd.join("git.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_lookup_prefers_native_binary_over_npm_shims() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        fs::write(temp.path().join("opencode"), "#!/bin/sh\n").unwrap();
        fs::write(temp.path().join("opencode.cmd"), "@ECHO off\r\n").unwrap();
        fs::write(temp.path().join("opencode.exe"), "native-binary").unwrap();
        let path = std::env::join_paths([temp.path()]).unwrap();

        let resolved = super::find_executable_in_paths("opencode", Some(path.as_os_str()));

        assert_eq!(resolved, Some(temp.path().join("opencode.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_lookup_uses_cmd_instead_of_extensionless_npm_shim() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        fs::write(temp.path().join("opencode"), "#!/bin/sh\n").unwrap();
        fs::write(temp.path().join("opencode.cmd"), "@ECHO off\r\n").unwrap();
        let path = std::env::join_paths([temp.path()]).unwrap();

        let resolved = super::find_executable_in_paths("opencode", Some(path.as_os_str()));

        assert_eq!(resolved, Some(temp.path().join("opencode.cmd")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_bare_command_ignores_extensionless_unix_shim() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        fs::write(temp.path().join("opencode"), "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([temp.path()]).unwrap();

        let resolved = super::find_executable_in_paths("opencode", Some(path.as_os_str()));

        assert_eq!(resolved, None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_explicit_command_extension_is_preserved() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        fs::write(temp.path().join("opencode.cmd"), "@ECHO off\r\n").unwrap();
        fs::write(temp.path().join("opencode.cmd.exe"), "").unwrap();
        let path = std::env::join_paths([temp.path()]).unwrap();

        let resolved = super::find_executable_in_paths("opencode.cmd", Some(path.as_os_str()));

        assert_eq!(resolved, Some(temp.path().join("opencode.cmd")));
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_output_parser_ignores_profile_noise() {
        use std::os::unix::ffi::OsStrExt;

        let output = b"profile banner\n_GOLD_BAND_SHELL_ENV_START_HOME=/tmp\nPATH=/login/bin:/shared/bin\n_GOLD_BAND_SHELL_ENV_END_trailing";

        let path = super::parse_login_shell_path_output(output).unwrap();

        assert_eq!(path.as_os_str().as_bytes(), b"/login/bin:/shared/bin");
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_runner_reads_path_from_an_executable_shell() {
        use std::fs;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let shell = temp.path().join("test-shell");
        fs::write(
            &shell,
            "#!/bin/sh\nprintf 'profile banner\\n_GOLD_BAND_SHELL_ENV_START_HOME=/tmp\\nPATH=/login/bin:/shared/bin\\n_GOLD_BAND_SHELL_ENV_END_'\n",
        )
        .unwrap();
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();

        let path = super::discover_login_shell_path(
            std::slice::from_ref(&shell),
            Some(temp.path()),
            Duration::from_secs(1),
        )
        .unwrap();

        assert_eq!(path.as_os_str().as_bytes(), b"/login/bin:/shared/bin");
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_runner_stops_at_the_discovery_timeout() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let shell = temp.path().join("blocking-shell");
        fs::write(&shell, "#!/bin/sh\nwhile :; do :; done\n").unwrap();
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();

        let path = super::discover_login_shell_path(
            std::slice::from_ref(&shell),
            Some(temp.path()),
            Duration::from_millis(50),
        );

        assert!(path.is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_candidates_prefer_account_shell_and_deduplicate() {
        use std::fs;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let account = temp.path().join("account-shell");
        let environment = temp.path().join("environment-shell");
        fs::write(&account, "").unwrap();
        fs::write(&environment, "").unwrap();

        let candidates = super::login_shell_candidates_from(
            Some(account.clone()),
            Some(environment.clone()),
            &[account.clone(), PathBuf::from("missing-shell")],
        );

        assert_eq!(candidates, vec![account, environment]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_registry_variables_expand_case_insensitively() {
        let expanded = super::expand_windows_environment_variables_with(
            r"%SystemRoot%\System32;%USERPROFILE%\bin;%UNKNOWN%\bin",
            |name| match name.to_ascii_uppercase().as_str() {
                "SYSTEMROOT" => Some(r"C:\Windows".to_string()),
                "USERPROFILE" => Some(r"C:\Users\Example".to_string()),
                _ => None,
            },
        );

        assert_eq!(
            expanded,
            r"C:\Windows\System32;C:\Users\Example\bin;%UNKNOWN%\bin"
        );
    }
}
