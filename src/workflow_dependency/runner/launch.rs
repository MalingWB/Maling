use super::{
    App, BTreeMap, DependencyGrant, E, Kind, MAX_INPUT_BYTES, Result, Utf8Path, Utf8PathBuf, Value,
    WorkflowDependency, digest, ensure, json, resources,
};
use crate::{
    config::{McpServerConfig, McpTransportConfig},
    process::background_command,
};
use std::{fs::File, io::Read, process::Command};

const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SCRIPT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ARGS: usize = 64;

pub(super) fn canonical(path: &Utf8Path) -> Result<Utf8PathBuf> {
    ensure!(path.is_absolute(), E::Invalid);
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(path.as_std_path().components().next(),Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            E::Unsupported
        );
    }
    Utf8PathBuf::from_path_buf(dunce::canonicalize(path).map_err(|_| E::Unavailable)?)
        .map_err(|_| E::Invalid.into())
}

/// `workspace_dir_for_run` checks Git registration/owner. Recheck containment
/// here against the approved project, never against a supplied command path.
pub(super) fn approved_cwd(app: &App, project: &Utf8Path, cwd: &Utf8Path) -> Result<Utf8PathBuf> {
    let cwd = canonical(cwd)?;
    if cwd == project {
        return Ok(cwd);
    }
    let root = project
        .join(
            app.paths
                .repo_gold_band_root
                .file_name()
                .ok_or(E::Invalid)?,
        )
        .join("worktrees");
    let runtime = canonical(&app.paths.user_gold_band_dir())?
        .join("projects")
        .join(&app.paths.project_id)
        .join("worktrees");
    let managed = cwd
        .strip_prefix(&root)
        .is_ok_and(|suffix| suffix.components().count() == 3)
        || cwd
            .strip_prefix(&runtime)
            .is_ok_and(|suffix| suffix.components().next().is_some());
    ensure!(managed && cwd.join(".git").is_file(), E::Unauthorized);
    Ok(cwd)
}

// Keep handles open until the child has finished. In particular, Windows
// refuses concurrent writers and rename/delete while these handles live.
fn open_file(path: &Utf8Path, limit: u64) -> Result<(File, u64)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| E::Unavailable)?;
    let metadata = file.metadata().map_err(|_| E::Unavailable)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            E::Unsupported
        );
    }
    ensure!(metadata.is_file() && metadata.len() > 0, E::Invalid);
    ensure!(metadata.len() <= limit, E::Limit);
    Ok((file, metadata.len()))
}

fn verified_file(path: &Utf8Path, limit: u64) -> Result<(File, blake3::Hash)> {
    let (mut file, len) = open_file(path, limit)?;
    let mut hash = blake3::Hasher::new();
    let read = std::io::copy(&mut Read::by_ref(&mut file).take(limit + 1), &mut hash)
        .map_err(|_| E::Unavailable)?;
    ensure!(read == len, E::Changed);
    Ok((file, hash.finalize()))
}

/// Windows interpreters re-open the entry by name. Protect the entire path,
/// not only the file: a replaced parent could redirect that second open. Keep
/// the original location for modules resolved relative to the entry script.
#[cfg(windows)]
fn pin_windows_entry<T>(
    configured: &Utf8Path,
    script: &Utf8Path,
    open: impl FnOnce(&Utf8Path, u64) -> Result<(File, T)>,
) -> Result<(Vec<File>, T)> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    };
    const MAX_PARENT_DEPTH: usize = 64;
    let requested = dunce::simplified(configured.as_std_path());
    ensure!(
        requested
            .to_str()
            .ok_or(E::Invalid)?
            .replace('/', "\\")
            .eq_ignore_ascii_case(&script.as_str().replace('/', "\\")),
        E::Unsupported
    );
    let mut parents = Vec::new();
    for parent in script
        .ancestors()
        .skip(1)
        .take_while(|p| p.file_name().is_some())
    {
        ensure!(parents.len() < MAX_PARENT_DEPTH, E::Limit);
        parents.push(parent);
    }
    let mut handles = Vec::with_capacity(parents.len() + 1);
    for parent in parents.into_iter().rev() {
        let handle = File::options()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(parent)
            .map_err(|_| E::Unsupported)?;
        let meta = handle.metadata().map_err(|_| E::Unavailable)?;
        ensure!(
            meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            E::Unsupported
        );
        handles.push(handle);
    }
    let (entry, info) = open(script, MAX_SCRIPT_BYTES)?;
    handles.push(entry);
    ensure!(canonical(configured)? == script, E::Changed);
    Ok((handles, info))
}

fn validate_binary(path: &Utf8Path, file: &mut File) -> Result<()> {
    use std::io::Seek;
    file.rewind().map_err(|_| E::Unavailable)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).map_err(|_| E::Unsupported)?;
    #[cfg(windows)]
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && magic.starts_with(b"MZ"),
        E::Unsupported
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = path;
        ensure!(
            file.metadata()
                .map_err(|_| E::Unavailable)?
                .permissions()
                .mode()
                & 0o111
                != 0,
            E::Unavailable
        );
        ensure!(
            &magic == b"\x7fELF"
                || matches!(
                    u32::from_be_bytes(magic),
                    0xcafebabe | 0xcafebabf | 0xfeedfacf | 0xcffaedfe
                ),
            E::Unsupported
        );
    }
    Ok(())
}

fn check_args(args: &[String]) -> Result<()> {
    ensure!(
        args.len() <= MAX_ARGS && args.iter().map(String::len).sum::<usize>() <= MAX_INPUT_BYTES,
        E::Limit
    );
    ensure!(args.iter().all(|s| !s.contains('\0')), E::Invalid);
    Ok(())
}

fn executable_name(path: &Utf8Path) -> String {
    let name = path.file_name().unwrap_or_default().to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

// Only direct, fixed-argv interpreter invocations. In particular, a retained
// file can never be concatenated into -c/-Command, a batch file, or an installer.
fn script_prefix(program: &str, ext: &str) -> Result<&'static [&'static str]> {
    match (program, ext) {
        ("sh" | "bash" | "zsh" | "dash" | "ksh", "sh" | "bash" | "zsh") => Ok(&[]),
        (python, "py")
            if python.starts_with("python")
                && python[6..].bytes().all(|c| c.is_ascii_digit() || c == b'.') =>
        {
            Ok(&["-I"])
        }
        ("node" | "nodejs", "js" | "mjs" | "cjs") => Ok(&[]),
        ("cscript", "js" | "vbs") => Ok(&["//NoLogo"]),
        ("powershell" | "pwsh", "ps1") => Ok(&["-NoProfile", "-NonInteractive", "-File"]),
        ("ruby", "rb") | ("perl", "pl") => Ok(&[]),
        _ => Err(E::Unsupported.into()),
    }
}

fn interpreter(name: &str) -> bool {
    name.starts_with("python")
        || matches!(
            name,
            "bash"
                | "dash"
                | "sh"
                | "zsh"
                | "ksh"
                | "node"
                | "nodejs"
                | "powershell"
                | "pwsh"
                | "cscript"
                | "ruby"
                | "perl"
        )
}

fn server(app: &App, id: &str, batch: Option<&Inspection>) -> Result<McpServerConfig> {
    let fresh;
    let servers = if let Some(settings) = batch.and_then(|b| b.settings.as_ref()) {
        settings.context_servers.as_deref().unwrap_or_default()
    } else {
        fresh = app.list_mcp_servers().map_err(|_| E::Unavailable)?;
        fresh.as_slice()
    };
    Ok(enabled_server(servers, id)?.clone())
}

fn enabled_server<'a>(servers: &'a [McpServerConfig], id: &str) -> Result<&'a McpServerConfig> {
    let mut matches = servers.iter().filter(|s| s.id == id);
    let server = matches.next().ok_or(E::Unavailable)?;
    ensure!(matches.next().is_none(), E::Invalid);
    ensure!(!server.managed, E::Unsupported);
    ensure!(server.enabled, E::Unavailable);
    ensure!(
        matches!(server.transport, McpTransportConfig::Stdio { .. }),
        E::Unsupported
    );
    Ok(server)
}

#[derive(PartialEq, Eq)]
pub(super) struct Pin {
    program: Utf8PathBuf,
    binary: blake3::Hash,
    server: Option<blake3::Hash>,
    server_script: Option<(Utf8PathBuf, blake3::Hash)>,
}

// One snapshot inspection or dispatch. Windows handles exclude writes and
// replacement; Unix checks for invalidation and rehashes the actual launch.
#[derive(Default)]
pub(super) struct Inspection {
    pub settings: Option<crate::config::SettingsConfig>,
    files: BTreeMap<Utf8PathBuf, (File, blake3::Hash)>,
    #[cfg(windows)]
    entries: BTreeMap<Utf8PathBuf, Vec<File>>,
    #[cfg(unix)]
    versions: BTreeMap<Utf8PathBuf, FileVersion>,
}

#[cfg(unix)]
#[derive(PartialEq, Eq)]
struct FileVersion(u64, u64, i64, i64, u64);

#[cfg(unix)]
impl From<std::fs::Metadata> for FileVersion {
    fn from(meta: std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(
            meta.dev(),
            meta.ino(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.len(),
        )
    }
}

impl Inspection {
    // Pin before the capability-based content read, including when the
    // snapshot's shared asset budget owns that read. Never rehash all scripts
    // before each sibling call.
    pub fn track_retained(&mut self, app: &App, dep: &WorkflowDependency) -> Result<()> {
        let path = resources::locator(&app.paths, dep)?;
        #[cfg(windows)]
        if !self.entries.contains_key(&path) {
            let (handles, _) = pin_windows_entry(&path, &canonical(&path)?, open_file)?;
            self.entries.insert(path, handles);
        }
        #[cfg(unix)]
        self.track(&path)?;
        Ok(())
    }

    #[cfg(unix)]
    fn track(&mut self, path: &Utf8Path) -> Result<()> {
        if !self.versions.contains_key(path) {
            let meta = path.symlink_metadata().map_err(|_| E::Unavailable)?;
            self.versions.insert(path.to_owned(), meta.into());
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn changed_program(&self) -> Option<&Utf8Path> {
        self.versions.iter().find_map(|(path, version)| {
            let current = path.symlink_metadata().ok().map(FileVersion::from);
            (current.as_ref() != Some(version)).then_some(path.as_path())
        })
    }

    fn open(&mut self, program: &Utf8Path) -> Result<(File, blake3::Hash)> {
        if let Some((file, hash)) = self.files.get(program) {
            #[cfg(windows)]
            {
                // A parent directory could redirect the same spelling. Only
                // reuse the digest when the path still names the locked file.
                let identity = |f: &File| {
                    winapi_util::file::information(f)
                        .map(|info| (info.volume_serial_number(), info.file_index()))
                        .map_err(|_| E::Unavailable)
                };
                let (current, _) = open_file(program, MAX_BINARY_BYTES)?;
                ensure!(identity(&current)? == identity(file)?, E::Changed);
                return Ok((current, *hash));
            }
            #[cfg(not(windows))]
            return Ok((file.try_clone().map_err(|_| E::Unavailable)?, *hash));
        }
        ensure!(self.files.len() < super::MAX_GRANTS, E::Limit);
        #[cfg(unix)]
        self.track(program)?;
        let (file, hash) = verified_file(program, MAX_BINARY_BYTES)?;
        self.files.insert(
            program.to_owned(),
            (file.try_clone().map_err(|_| E::Unavailable)?, hash),
        );
        Ok((file, hash))
    }
}

pub(super) struct Verified {
    pub command: Command,
    _binary: File,
    #[cfg(windows)]
    _entry_handles: Vec<File>,
    #[cfg(unix)]
    script: Option<ScriptInput>,
}

#[cfg(unix)]
struct ScriptInput {
    origin: Utf8PathBuf,
    mode: Option<super::unix_script::OriginMode>,
    bytes: Vec<u8>,
    args: Vec<String>,
}

impl Verified {
    #[cfg(unix)]
    pub fn materialize(&mut self) -> Result<Option<File>> {
        let Some(script) = self.script.take() else {
            return Ok(None);
        };
        super::unix_script::attach(
            &mut self.command,
            &script.bytes,
            &script.origin,
            script.mode.as_ref(),
            &script.args,
        )
        .map(Some)
    }
}

impl Pin {
    #[cfg(unix)]
    pub fn uses(&self, path: &Utf8Path) -> bool {
        self.program == path
            || self
                .server_script
                .as_ref()
                .is_some_and(|(entry, _)| entry == path)
    }

    pub fn check_server(
        &self,
        grant: &DependencyGrant,
        settings: &crate::config::SettingsConfig,
    ) -> Result<()> {
        if let DependencyGrant::Mcp { server_id, .. } = grant {
            let servers = settings.context_servers.as_deref().unwrap_or_default();
            let current = enabled_server(servers, server_id)?;
            ensure!(self.server == Some(digest(current)?), E::Changed);
        }
        Ok(())
    }

    // The execution layer verifies each retained script once under its shared
    // asset budget. Here check only the separately authorized interpreter.
    pub fn check_interpreter(&self, batch: &mut Inspection) -> Result<()> {
        let program = canonical(&self.program)?;
        ensure!(program == self.program, E::Changed);
        let (mut file, hash) = batch.open(&program)?;
        ensure!(hash == self.binary, E::Changed);
        validate_binary(&program, &mut file)
    }

    // Advisory only. Read metadata and the in-batch settings, not executable
    // contents. Authorization at dispatch always goes through verify().
    pub fn check_presence(
        &self,
        app: &App,
        grant: &DependencyGrant,
        batch: &Inspection,
    ) -> Result<()> {
        if let DependencyGrant::Mcp { server_id, .. } = grant {
            let config = server(app, server_id, Some(batch))?;
            ensure!(self.server == Some(digest(&config)?), E::Changed);
            if let Some((entry, _)) = &self.server_script {
                open_file(entry, MAX_SCRIPT_BYTES)?;
            }
        }
        open_file(&self.program, MAX_BINARY_BYTES)?;
        Ok(())
    }

    pub fn prepare(
        app: &App,
        dep: &WorkflowDependency,
        grant: &DependencyGrant,
        picked: Option<&Utf8Path>,
        description: &mut Value,
    ) -> Result<Self> {
        let program = match (dep.kind, grant) {
            (Kind::Cli, DependencyGrant::Cli { .. })
            | (Kind::Script, DependencyGrant::Script { .. }) => {
                Some(picked.ok_or(E::Unauthorized)?)
            }
            (Kind::Mcp, DependencyGrant::Mcp { .. }) if picked.is_none() => None,
            _ => return Err(E::Unsupported.into()),
        };
        let (pin, _) = Self::resolve(app, dep, grant, program, Some(description), None, None)?;
        Ok(pin)
    }

    pub fn verify(
        &self,
        app: &App,
        dep: &WorkflowDependency,
        grant: &DependencyGrant,
    ) -> Result<Verified> {
        self.verify_with(app, dep, grant, None)
    }

    pub fn verify_with(
        &self,
        app: &App,
        dep: &WorkflowDependency,
        grant: &DependencyGrant,
        binaries: Option<&mut Inspection>,
    ) -> Result<Verified> {
        let (_, verified) = Self::resolve(
            app,
            dep,
            grant,
            Some(&self.program),
            None,
            Some(self),
            binaries,
        )?;
        Ok(verified)
    }

    fn resolve(
        app: &App,
        dep: &WorkflowDependency,
        grant: &DependencyGrant,
        picked: Option<&Utf8Path>,
        description: Option<&mut Value>,
        expected: Option<&Self>,
        mut binaries: Option<&mut Inspection>,
    ) -> Result<(Self, Verified)> {
        let mut env = BTreeMap::new();
        let mut server_hash = None;
        let (path, mut args) = match grant {
            DependencyGrant::Cli { args } | DependencyGrant::Script { args } => {
                (picked.ok_or(E::Unauthorized)?.to_owned(), args.clone())
            }
            DependencyGrant::Mcp {
                server_id, tool, ..
            } => {
                ensure!(
                    !server_id.trim().is_empty()
                        && !tool.is_empty()
                        && tool.len() <= 128
                        && tool
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
                    E::Invalid
                );
                let config = server(app, server_id, binaries.as_deref())?;
                server_hash = Some(digest(&config)?);
                if let Some(old) = expected {
                    ensure!(old.server == server_hash, E::Changed);
                }
                let McpTransportConfig::Stdio {
                    command,
                    args,
                    env: vars,
                } = config.transport
                else {
                    return Err(E::Unsupported.into());
                };
                ensure!(
                    vars.len() <= MAX_ARGS
                        && vars.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
                            <= MAX_INPUT_BYTES,
                    E::Limit
                );
                env = vars;
                (Utf8PathBuf::from(command), args)
            }
        };
        check_args(&args)?;
        let program = canonical(&path)?;
        let name = executable_name(&program);
        ensure!(
            !matches!(
                name.as_str(),
                "cmd"
                    | "wscript"
                    | "npx"
                    | "npm"
                    | "uvx"
                    | "yarn"
                    | "pnpm"
                    | "env"
                    | "deno"
                    | "bun"
            ),
            E::Unsupported
        );
        let (mut binary_file, binary) = match binaries.as_deref_mut() {
            Some(batch) => batch.open(&program)?,
            None => verified_file(&program, MAX_BINARY_BYTES)?,
        };
        if let Some(old) = expected {
            ensure!(old.binary == binary && old.program == program, E::Changed);
        }
        validate_binary(&program, &mut binary_file)?;
        let mut server_script = None;
        #[cfg(windows)]
        let mut entry_handles = Vec::new();
        #[cfg(unix)]
        let mut script_bytes = None;
        #[cfg(target_os = "linux")]
        let mut command = {
            use std::{os::fd::AsRawFd, os::unix::process::CommandExt};
            // Use the verified inode rather than looking up a mutable filename again.
            let mut pinned =
                background_command(format!("/proc/self/fd/{}", binary_file.as_raw_fd()));
            pinned.arg0(&program);
            pinned
        };
        #[cfg(not(target_os = "linux"))]
        let mut command = background_command(&program);
        // Do not implicitly pass the host's credentials, preload hooks or shell startup settings.
        command.env_clear();
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR", "LANG"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        // Keep connection secrets out of the confirmation and receipts. Reject
        // startup hooks that would substitute unreviewed code for the pinned entry.
        for key in env.keys() {
            let key = key.to_ascii_uppercase();
            ensure!(
                !key.starts_with("LD_")
                    && !key.starts_with("DYLD_")
                    && !matches!(
                        key.as_str(),
                        "PATH"
                            | "SYSTEMROOT"
                            | "WINDIR"
                            | "BASH_ENV"
                            | "ENV"
                            | "NODE_OPTIONS"
                            | "NODE_PATH"
                            | "PYTHONPATH"
                            | "PYTHONHOME"
                            | "RUBYOPT"
                            | "PERL5OPT"
                            | "PSMODULEPATH"
                    ),
                E::Unsupported
            );
        }
        command.envs(&env);
        match grant {
            DependencyGrant::Script { .. } => {
                ensure!(dep.digest.is_some(), E::Unavailable);
                let ext = Utf8Path::new(&dep.name)
                    .extension()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                command.args(script_prefix(&name, &ext)?);
                let path = resources::locator(&app.paths, dep)?;
                #[cfg(windows)]
                {
                    if let Some(batch) = binaries {
                        batch.track_retained(app, dep)?;
                    } else {
                        entry_handles = pin_windows_entry(&path, &canonical(&path)?, open_file)?.0;
                    }
                    // Verify under the deny-write and deny-delete entry/ancestor pins.
                    // No writable temporary copy or pathname handoff is necessary.
                    let checked = resources::resolve(&app.paths, dep)?;
                    command.arg(canonical(&checked)?);
                }
                #[cfg(unix)]
                {
                    if let Some(batch) = binaries {
                        batch.track_retained(app, dep)?;
                    }
                    let mode = super::unix_script::OriginMode::for_program(&name).ok();
                    script_bytes = Some(ScriptInput {
                        origin: path,
                        mode,
                        bytes: resources::read_verified(&app.paths, dep)?,
                        args: args.clone(),
                    });
                }
            }
            DependencyGrant::Mcp { .. } if interpreter(&name) => {
                // An interpreter alone does not identify the service. Pin the actual
                // entry script too and reject inline code or path-search launchers.
                let idx = args
                    .iter()
                    .position(|s| Utf8Path::new(s).is_absolute() && !s.starts_with("//"))
                    .ok_or(E::Unsupported)?;
                let script = canonical(Utf8Path::new(&args[idx]))?;
                let ext = script.extension().unwrap_or_default().to_ascii_lowercase();
                let prefix = script_prefix(&name, &ext)?;
                ensure!(
                    args[..idx] == *prefix
                        || (idx == 0 && (name.starts_with("python") || name == "cscript")),
                    E::Unsupported
                );
                #[cfg(windows)]
                let hash = {
                    let (handles, hash) =
                        pin_windows_entry(Utf8Path::new(&args[idx]), &script, verified_file)?;
                    if let Some(batch) = binaries {
                        batch.entries.entry(script.clone()).or_insert(handles);
                    } else {
                        entry_handles = handles;
                    }
                    hash
                };
                #[cfg(not(windows))]
                let hash = {
                    #[cfg(unix)]
                    if let Some(batch) = binaries {
                        batch.track(&script)?;
                    }
                    // Unix descriptors do not prevent a writer or rename. Use
                    // a private byte snapshot; never fall back to the old path.
                    let (file, len) = open_file(&script, MAX_SCRIPT_BYTES)?;
                    let mut bytes = Vec::with_capacity(len as usize);
                    file.take(MAX_SCRIPT_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|_| E::Unavailable)?;
                    ensure!(bytes.len() as u64 == len, E::Changed);
                    command.args(&args[..idx]);
                    let hash = blake3::hash(&bytes);
                    script_bytes = Some(ScriptInput {
                        origin: script.clone(),
                        mode: Some(super::unix_script::OriginMode::for_program(&name)?),
                        bytes,
                        args: args[idx + 1..].to_vec(),
                    });
                    hash
                };
                args[idx] = script.to_string();
                server_script = Some((script, hash));
            }
            DependencyGrant::Cli { .. } if interpreter(&name) => return Err(E::Unsupported.into()),
            _ => {}
        }
        #[cfg(windows)]
        command.args(&args);
        #[cfg(unix)]
        if script_bytes.is_none() {
            command.args(&args);
        }
        let pin = Self {
            program,
            binary,
            server: server_hash,
            server_script,
        };
        if let Some(old) = expected {
            ensure!(*old == pin, E::Changed);
        }
        if let Some(out) = description {
            out["program"] = json!(pin.program);
            out["programDigest"] = json!(pin.binary.to_hex().as_str());
            if let Some(hash) = server_hash {
                out["serverDigest"] = json!(hash.to_hex().as_str());
                out["serverArgs"] = json!(args);
                out["environmentKeys"] = json!(env.keys().collect::<Vec<_>>());
            } else if matches!(grant, DependencyGrant::Script { .. }) {
                out["interpreterArgs"] = json!(
                    command
                        .get_args()
                        .map(|arg| arg.to_string_lossy())
                        .collect::<Vec<_>>()
                );
            }
            if let Some((_, hash)) = &pin.server_script {
                out["serverScriptDigest"] = json!(hash.to_hex().as_str());
            }
        }
        Ok((
            pin,
            Verified {
                command,
                _binary: binary_file,
                #[cfg(windows)]
                _entry_handles: entry_handles,
                #[cfg(unix)]
                script: script_bytes,
            },
        ))
    }
}
