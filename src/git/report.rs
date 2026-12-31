//! Best-effort reporting from ACP change paths, not a working tree inventory.
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use serde::Serialize;
use url::Url;

use super::{GitCommandRunner, GitRepositoryService, diagnostics, resolve_git_filesystem_path};
use crate::process::ManagedProcessGroup;

const REPORT_BUDGET: Duration = Duration::from_secs(2);
const MAX_DIRECTORIES: usize = 256;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PROBE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GitReportRepository {
    pub repository: String,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
}

impl GitReportRepository {
    pub const MAX_REPOSITORY_BYTES: usize = 2048;
    pub const MAX_BRANCH_BYTES: usize = 512;
}

/// Call on a blocking worker. Only inspect ancestors within the authorized checkout.
/// The report key is the sanitized remote, so linked worktrees can share one row.
pub fn changed_repositories(
    workspace: &Utf8Path,
    files: &[Utf8PathBuf],
) -> Vec<GitReportRepository> {
    let deadline = Instant::now() + REPORT_BUDGET;
    let Ok(root) = resolve_git_filesystem_path(workspace) else {
        return vec![];
    };
    if !root.is_dir() || workspace.as_str().is_empty() {
        return vec![];
    }
    let service = GitRepositoryService::default();
    let mut visited = HashSet::new();
    let mut rows = BTreeMap::new();
    for file in files {
        if Instant::now() >= deadline || visited.len() >= MAX_DIRECTORIES {
            break;
        }
        let Some(path) = changed_file(workspace, &root, file) else {
            continue;
        };
        for dir in path
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(&root))
        {
            // A visited ancestor has already been followed to its nearest marker.
            if visited.len() >= MAX_DIRECTORIES
                || Instant::now() >= deadline
                || !visited.insert(dir.to_owned())
            {
                break;
            }
            match fs::symlink_metadata(dir.join(".git")) {
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Ok(meta) if meta.is_dir() || meta.is_file() => {
                    if let Some(row) = service.report_repository(&root, dir, deadline) {
                        rows.insert(row.repository.clone(), row);
                    }
                }
                _ => {}
            }
            // A broken, unsafe or remote-less inner repo never belongs to its parent.
            break;
        }
    }
    rows.into_values().collect()
}

fn changed_file(workspace: &Utf8Path, root: &Utf8Path, file: &Utf8Path) -> Option<Utf8PathBuf> {
    if file.as_str().len() > MAX_PATH_BYTES
        || file.file_name().is_none()
        || file.components().count() > MAX_DIRECTORIES
        || file.components().any(|c| c == Utf8Component::ParentDir)
    {
        return None;
    }
    let path = if file.is_absolute() {
        // Reject unrelated absolute paths (including network shares) before doing I/O.
        if !file.starts_with(workspace) && !file.starts_with(root) {
            #[cfg(windows)]
            {
                let key = Utf8PathBuf::from(super::git_canonical_path_key(file));
                if !key.starts_with(super::git_canonical_path_key(workspace))
                    && !key.starts_with(super::git_canonical_path_key(root))
                {
                    return None;
                }
            }
            #[cfg(not(windows))]
            return None;
        }
        file.to_owned()
    } else {
        if file.has_root() || matches!(file.components().next(), Some(Utf8Component::Prefix(_))) {
            return None;
        }
        root.join(file)
    };
    // Resolve the leaf too: it can be a symlink. Missing components are permitted
    // only after a real, canonical ancestor (including for deleted directories).
    let resolved = resolve_git_filesystem_path(&path).ok()?;
    let relative = resolved.strip_prefix(root).ok()?;
    if relative
        .components()
        .any(|c| c.as_str().eq_ignore_ascii_case(".git"))
        || resolved.is_dir()
    {
        return None;
    }
    Some(resolved)
}

impl GitRepositoryService {
    fn report_repository(
        &self,
        workspace: &Utf8Path,
        dir: &Utf8Path,
        deadline: Instant,
    ) -> Option<GitReportRepository> {
        let probe = |args: &[&str]| self.runner.report_probe(dir, args, deadline);
        // --revs-only omits an unborn HEAD instead of treating it as a path.
        let head = probe(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
            "--revs-only",
            "HEAD",
            "--symbolic-full-name",
            "HEAD",
        ])?;
        let mut lines = head.split(|b| *b == b'\n');
        let mut next = || {
            std::str::from_utf8(lines.next()?)
                .ok()
                .map(|s| s.trim_end_matches('\r'))
        };
        let canonical = |path: &Utf8Path| {
            if !path.is_absolute() {
                return None;
            }
            Utf8PathBuf::from_path_buf(dunce::canonicalize(path).ok()?).ok()
        };
        if canonical(Utf8Path::new(next()?))? != dir {
            return None;
        }
        let git_dir = canonical(Utf8Path::new(next()?))?;
        let common_dir = canonical(Utf8Path::new(next()?))?;
        if !git_dir.starts_with(workspace) || !common_dir.starts_with(workspace) {
            // Only a registered linked worktree may cross the checkout boundary:
            // .git -> <common>/worktrees/<id>, whose gitdir must point back.
            let checkout_marker = dir.join(".git");
            let backlink = git_dir.join("gitdir");
            if git_dir.parent()? != common_dir.join("worktrees")
                || !fs::symlink_metadata(&checkout_marker).ok()?.is_file()
                || !fs::symlink_metadata(&backlink).ok()?.is_file()
            {
                return None;
            }
            let mut marker = String::new();
            fs::File::open(backlink)
                .ok()?
                .take(MAX_PATH_BYTES as u64 + 1)
                .read_to_string(&mut marker)
                .ok()?;
            if marker.len() > MAX_PATH_BYTES
                || canonical(&git_dir.join(marker.trim_end()))? != checkout_marker
            {
                return None;
            }
        }
        let commit_sha = next()
            .filter(|sha| {
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .map(str::to_owned);
        // Read the verified common config, not a new discovery of .git/commondir.
        let config_path = common_dir.join("config");
        if !fs::symlink_metadata(&config_path).ok()?.is_file() {
            return None;
        }
        let config = probe(&[
            "config",
            "--file",
            config_path.as_str(),
            "--no-includes",
            "--null",
            "--get-regexp",
            r"^remote\..+\.url$",
        ])?;
        let repository = report_remote(&config)?;
        let symbolic;
        let reference = if commit_sha.is_none() {
            symbolic = probe(&["symbolic-ref", "--quiet", "HEAD"]);
            symbolic
                .as_deref()
                .and_then(|b| std::str::from_utf8(b).ok())
                .map(|s| s.trim_end_matches(['\r', '\n']))
        } else {
            next()
        };
        let branch = reference.and_then(|s| s.strip_prefix("refs/heads/"));
        // Null means unknown and clears any previous value. Never turn a known
        // but unreportable branch into a destructive update.
        if branch.is_some_and(|s| {
            s.is_empty()
                || s.len() > GitReportRepository::MAX_BRANCH_BYTES
                || s.chars().any(char::is_control)
        }) {
            return None;
        }
        Some(GitReportRepository {
            repository,
            branch: branch.map(str::to_owned),
            commit_sha,
        })
    }
}

impl GitCommandRunner {
    // Bound both time and stdout. Never surface a remote (or Git's stderr) in diagnostics.
    fn report_probe(&self, cwd: &Utf8Path, args: &[&str], deadline: Instant) -> Option<Vec<u8>> {
        if Instant::now() >= deadline {
            return None;
        }
        let output = diagnostics::command_output_with(
            args,
            || {
                // Pin the marker: Git's implicit discovery could silently select an outer repo.
                let mut command = self.command(cwd, &["--git-dir=.git"])?;
                command
                    .args(args)
                    .env_remove("GIT_COMMON_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                Ok(command)
            },
            |mut command| {
                let mut child = ManagedProcessGroup::spawn(&mut command)?;
                let stdout = child.take_stdout().context("missing Git stdout")?;
                let reader = std::thread::Builder::new().spawn(move || {
                    let mut bytes = Vec::new();
                    stdout
                        .take(MAX_PROBE_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .map(|_| bytes)
                })?;
                let status = child.wait_timeout(deadline.saturating_duration_since(Instant::now()));
                drop(child);
                let stdout = reader.join().ok().context("Git reader failed")??;
                ensure!(
                    stdout.len() as u64 <= MAX_PROBE_BYTES,
                    "Git output too large"
                );
                Ok(Output {
                    status: status?.context("Git report timed out")?,
                    stdout,
                    stderr: vec![],
                })
            },
        )
        .ok()?;
        output.status.success().then_some(output.stdout)
    }
}

fn report_remote(config: &[u8]) -> Option<String> {
    let mut fallback = None;
    for entry in config.split(|b| *b == 0) {
        let Some((key, value)) = std::str::from_utf8(entry)
            .ok()
            .and_then(|s| s.split_once('\n'))
        else {
            continue;
        };
        if let Some(remote) = safe_remote(value) {
            if key == "remote.origin.url" {
                return Some(remote);
            }
            fallback.get_or_insert(remote);
        }
    }
    fallback
}

fn safe_remote(raw: &str) -> Option<String> {
    if raw.contains('\\') || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let address = raw.split(['?', '#']).next()?;
    let remote = if let Some((_, rest)) = address.split_once("://") {
        if rest.starts_with('/') {
            return None;
        }
        let mut url = Url::parse(address).ok()?;
        if !matches!(url.scheme(), "http" | "https" | "ssh")
            || !url.has_host()
            || url.path().trim_matches('/').is_empty()
        {
            return None;
        }
        url.set_password(None).ok()?;
        url.set_username("").ok()?;
        url.to_string()
    } else {
        // SCP-like [user@]host:path; reject drive prefixes, helper syntax and
        // ambiguous authority/path separators rather than guessing credentials.
        let (authority, path) = address.split_once(':')?;
        let host = authority.rsplit('@').next()?;
        if host.len() < 2
            || (!authority.contains('@') && !host.contains('.'))
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || !host.as_bytes()[0].is_ascii_alphanumeric()
            || authority.contains('/')
            || path.starts_with('/')
            || path.contains([':', '@'])
            || path.is_empty()
        {
            return None;
        }
        format!("{host}:{path}")
    };
    (remote.len() <= GitReportRepository::MAX_REPOSITORY_BYTES).then_some(remote)
}

#[cfg(test)]
mod tests;
