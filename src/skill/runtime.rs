//! Local runtime assets. Directory names are identities; frontmatter is presentation only.
#[cfg(test)]
mod tests;

use super::bundle_fs::{
    Library, REMOVED, bundle_lock, check_deadline, is_link, optional, plain_dir, purge_dir,
    write_before,
};
use super::{SkillManager, symlink};
use crate::config::{SKILL_FILE_NAME, SkillSource};
use crate::frontmatter::parse_frontmatter_document;
use anyhow::{Context, Result, ensure};
#[cfg(test)]
use camino::Utf8Path;
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::Instant;

pub const RUNTIME_SKILL_MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
pub const RUNTIME_SKILL_MAX_BUNDLE_BYTES: usize = super::SKILL_BUNDLE_MAX_BUNDLE_BYTES as usize;
pub const RUNTIME_SKILL_MAX_FILES: usize = super::SKILL_BUNDLE_MAX_FILES;
// The list is not a bundle parser. For unusually large headers the key alone is sufficient.
const LIST_HEADER_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSkillSummary {
    pub key: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSkillBundle {
    pub name: String,
    pub description: String,
    pub content: String,
    pub files: Vec<RuntimeSkillFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSkillFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

pub(crate) fn validate_component(value: &str) -> Result<()> {
    let device = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let port = device
        .strip_prefix("COM")
        .or_else(|| device.strip_prefix("LPT"));
    ensure!(
        !value.is_empty()
            && !value.ends_with(['.', ' '])
            && !value
                .chars()
                .any(|c| c.is_control() || "/\\<>:\"|?*".contains(c))
            && !matches!(
                device.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
            )
            && !matches!(
                port,
                Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
            && !value
                .as_bytes()
                .windows(2)
                .any(|p| p[0] == b'~' && p[1].is_ascii_digit()),
        "invalid skill path component: {value}"
    );
    Ok(())
}

pub(super) fn validate_key(key: &str) -> Result<()> {
    validate_component(key)
}

// Index each component by its parent and portable case-insensitive identity. Detect duplicate
// files, mixed spelling of shared directories, and file-vs-directory collisions before writing.
fn validate_files<'a>(files: impl Iterator<Item = (&'a str, usize)>) -> Result<()> {
    let mut entries = HashMap::new();
    let mut total = 0;
    for (i, (path, len)) in files.enumerate() {
        ensure!(
            i < RUNTIME_SKILL_MAX_FILES,
            "skill exceeds file count limit"
        );
        ensure!(
            len <= RUNTIME_SKILL_MAX_FILE_BYTES,
            "skill file exceeds 4MiB limit: {path}"
        );
        total += len;
        ensure!(
            total <= RUNTIME_SKILL_MAX_BUNDLE_BYTES,
            "skill exceeds 8MiB limit"
        );
        ensure!(path.encode_utf16().count() <= 32767, "skill path too long");
        let mut parent = 0;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            validate_component(part)?;
            let file = parts.peek().is_none();
            let next_id = entries.len() + 1;
            let (id, spelling, is_file) = entries
                .entry((parent, part.to_uppercase()))
                .or_insert((next_id, part, file));
            ensure!(
                *id == next_id || (!file && !*is_file && *spelling == part),
                "conflicting skill path: {path}"
            );
            parent = *id;
        }
    }
    Ok(())
}

impl RuntimeSkillBundle {
    fn validate(&self) -> Result<()> {
        validate_files(
            std::iter::once((SKILL_FILE_NAME, self.content.len()))
                .chain(self.files.iter().map(|f| (f.path.as_str(), f.bytes.len()))),
        )?;
        required_display(&self.content)?;
        Ok(())
    }
}

fn required_display(content: &str) -> Result<(String, String)> {
    let fields = parse_frontmatter_document(content)?.fields;
    let field = |key: &str| -> Result<String> {
        Ok(fields
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .with_context(|| format!("missing SKILL.md frontmatter {key}"))?
            .to_owned())
    };
    Ok((field("name")?, field("description")?))
}

/// Resolve each portable component against a pinned parent. A relative path is
/// not authority to follow intermediate links into unrelated content.
pub(crate) fn open_relative(dir: &Dir, relative: &camino::Utf8Path) -> Result<fs::File> {
    let mut parent = None;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let name = part.as_str();
        validate_component(name)?;
        let dir = parent.as_ref().unwrap_or(dir);
        if parts.peek().is_none() {
            return open_regular(dir, Path::new(name));
        }
        parent = Some(plain_dir(dir, Path::new(name))?);
    }
    anyhow::bail!("invalid relative file path")
}

/// Open relative to the directory capability; do not follow the leaf or expose hard-linked files.
pub(crate) fn open_regular(dir: &Dir, path: &Path) -> Result<fs::File> {
    ensure!(
        dir.symlink_metadata(path)?.is_file(),
        "not a regular skill entry"
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = dir.open_with(path, &options)?.into_std();
    let m = file.metadata()?;
    ensure!(m.is_file() && !is_link(&m), "not a regular skill file");
    #[cfg(windows)]
    let links = winapi_util::file::information(&file)?.number_of_links();
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&m);
    #[cfg(any(windows, unix))]
    ensure!(links == 1, "hard-linked skill file");
    Ok(file)
}

fn read_summary(dir: &Dir, key: String) -> Result<RuntimeSkillSummary> {
    let file = open_regular(dir, SKILL_FILE_NAME.as_ref())?;
    let mut reader = BufReader::new(file.take(LIST_HEADER_BYTES));
    let mut header = Vec::new();
    let mut start = 0;
    let fields = loop {
        if reader.read_until(b'\n', &mut header)? == 0 {
            break None;
        }
        let line = header[start..]
            .strip_suffix(b"\n")
            .unwrap_or(&header[start..]);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if start == 0 {
            if line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line) != b"---" {
                break None;
            }
        } else if line == b"---" {
            break std::str::from_utf8(&header)
                .ok()
                .and_then(|s| parse_frontmatter_document(s).ok())
                .map(|d| d.fields);
        }
        start = header.len();
    }
    .unwrap_or_default();
    Ok(RuntimeSkillSummary {
        name: fields
            .get("name")
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| key.clone()),
        description: fields.get("description").cloned().unwrap_or_default(),
        key,
    })
}

pub(super) fn read_bytes(dir: &Dir, path: &Path, remaining: usize) -> Result<Vec<u8>> {
    let file = open_regular(dir, path)?;
    let bound = RUNTIME_SKILL_MAX_FILE_BYTES.min(remaining);
    let len = file.metadata()?.len();
    ensure!(
        len <= bound as u64,
        "skill file or bundle exceeds size limit"
    );
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(bound as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= bound,
        "skill file or bundle exceeds size limit"
    );
    Ok(bytes)
}

// Count directories as well as files so a local tree of empty directories cannot defeat the wire limits.
const MAX_EXPORT_ENTRIES: usize = 4096;
impl SkillManager {
    pub fn runtime_skill_list(&self) -> Result<Vec<RuntimeSkillSummary>> {
        let Some(lib) = Library::open(&self.owned_global_root, false)? else {
            return Ok(vec![]);
        };
        let mut keys = std::collections::BTreeSet::new();
        // Transactions are enumerated separately. A key in the two-rename gap remains discoverable.
        for dir in std::iter::once(lib.skills.try_clone()?).chain(lib.space(false)?) {
            for entry in dir.entries()? {
                let entry = entry?;
                if entry.file_type()?.is_dir()
                    && let Ok(key) = entry.file_name().into_string()
                    && validate_key(&key).is_ok()
                {
                    keys.insert(key);
                }
            }
        }
        let mut rows = vec![];
        for key in keys {
            let _guard = bundle_lock(&key).write();
            lib.recover(&key)?;
            if let Ok(dir) = plain_dir(&lib.skills, key.as_ref())
                && let Ok(row) = read_summary(&dir, key)
            {
                rows.push(row);
            }
        }
        Ok(rows)
    }
    pub fn runtime_skill_export(&self, key: &str) -> Result<RuntimeSkillBundle> {
        self.export_with_budget(key, MAX_EXPORT_ENTRIES)
    }
    fn export_with_budget(&self, key: &str, budget: usize) -> Result<RuntimeSkillBundle> {
        validate_key(key)?;
        let _guard = bundle_lock(key).write();
        let lib = Library::open(&self.owned_global_root, false)?
            .with_context(|| format!("skill not found: {key}"))?;
        lib.recover(key)?;
        let dir = plain_dir(&lib.skills, key.as_ref())
            .with_context(|| format!("skill not found: {key}"))?;
        let content = String::from_utf8(read_bytes(
            &dir,
            SKILL_FILE_NAME.as_ref(),
            RUNTIME_SKILL_MAX_BUNDLE_BYTES,
        )?)?;
        let (name, description) = required_display(&content)?;
        let mut remaining = RUNTIME_SKILL_MAX_BUNDLE_BYTES - content.len();
        let mut files = vec![];
        // Keep paths, not open handles, for siblings in a wide directory.
        let mut pending = vec![String::new()];
        let mut visited = 0;
        while let Some(prefix) = pending.pop() {
            let parent = if prefix.is_empty() {
                dir.try_clone()?
            } else {
                plain_dir(&dir, prefix.as_ref())?
            };
            for entry in parent.entries()? {
                let entry = entry?;
                visited += 1;
                ensure!(visited <= budget, "skill tree traversal limit exceeded");
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("non UTF-8 skill path"))?;
                validate_component(&name)?;
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                let ty = entry.file_type()?;
                if ty.is_dir() {
                    pending.push(path);
                    continue;
                }
                ensure!(ty.is_file(), "invalid or linked skill entry");
                if path == SKILL_FILE_NAME {
                    continue;
                }
                ensure!(
                    files.len() < RUNTIME_SKILL_MAX_FILES - 1,
                    "skill exceeds file count limit"
                );
                let bytes = read_bytes(&parent, name.as_ref(), remaining)?;
                remaining -= bytes.len();
                files.push(RuntimeSkillFile { path, bytes });
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        validate_files(
            std::iter::once((SKILL_FILE_NAME, content.len()))
                .chain(files.iter().map(|f| (f.path.as_str(), f.bytes.len()))),
        )?;
        Ok(RuntimeSkillBundle {
            name,
            description,
            content,
            files,
        })
    }
    pub fn runtime_skill_install(
        &self,
        key: &str,
        b: &RuntimeSkillBundle,
        overwrite: bool,
    ) -> Result<bool> {
        self.install(key, b, overwrite, None, || Ok(()))
    }
    pub fn runtime_skill_install_before<G>(
        &self,
        key: &str,
        b: &RuntimeSkillBundle,
        overwrite: bool,
        deadline: Instant,
        authorize: impl Fn() -> Result<G>,
    ) -> Result<bool> {
        self.install(key, b, overwrite, Some(deadline), authorize)
    }
    fn install<G>(
        &self,
        key: &str,
        b: &RuntimeSkillBundle,
        overwrite: bool,
        deadline: Option<Instant>,
        authorize: impl Fn() -> Result<G>,
    ) -> Result<bool> {
        validate_key(key)?;
        check_deadline(deadline)?;
        b.validate()?;
        let _guard = write_before(key, deadline)?;
        // Do not stage or run recovery for an already revoked caller. Recovery, if needed,
        // completes an earlier committed transaction, not this incoming order.
        drop(authorize()?);
        let lib = Library::open(&self.owned_global_root, true)?.context("missing skill library")?;
        lib.exact_key(key)?;
        self.finish_removal(&lib, key)?;
        lib.recover(key)?;
        let exists = lib.exists(key)?;
        if exists {
            open_regular(
                &plain_dir(&lib.skills, key.as_ref())?,
                SKILL_FILE_NAME.as_ref(),
            )?;
            if !overwrite {
                let _authority = authorize()?;
                check_deadline(deadline)?;
                return Ok(false);
            }
        }
        lib.replace(
            key,
            &b.content,
            b.files
                .iter()
                .map(|f| (f.path.as_str(), f.bytes.as_slice())),
            exists,
            deadline,
            authorize,
            || Ok(()),
            || {},
        )?;
        Ok(true)
    }
    pub fn runtime_skill_uninstall(&self, key: &str) -> Result<bool> {
        self.uninstall(key, None, || Ok(()))
    }
    pub fn runtime_skill_uninstall_before<G>(
        &self,
        key: &str,
        deadline: Instant,
        authorize: impl Fn() -> Result<G>,
    ) -> Result<bool> {
        self.uninstall(key, Some(deadline), authorize)
    }
    fn uninstall<G>(
        &self,
        key: &str,
        deadline: Option<Instant>,
        authorize: impl Fn() -> Result<G>,
    ) -> Result<bool> {
        validate_key(key)?;
        let _guard = write_before(key, deadline)?;
        drop(authorize()?);
        let Some(lib) = Library::open(&self.owned_global_root, false)? else {
            return self.cleanup_runtime_links(key, deadline, authorize);
        };
        lib.exact_key(key)?;
        check_deadline(deadline)?;
        let finished = self.finish_removal(&lib, key)?;
        lib.recover(key)?;
        let Some(m) = optional(lib.skills.symlink_metadata(key))? else {
            return Ok(self.cleanup_runtime_links(key, deadline, authorize)? || finished);
        };
        if m.is_dir() && !symlink::cap_reparse(&m) {
            open_regular(
                &plain_dir(&lib.skills, key.as_ref())?,
                SKILL_FILE_NAME.as_ref(),
            )?;
        } else {
            ensure!(
                symlink::is_directory_link(
                    &lib.skills,
                    key,
                    &m,
                    self.owned_global_root.as_std_path()
                )?,
                "not an owned directory or directory link"
            );
        }
        let tx = lib
            .transaction(key, true)?
            .context("missing skill transaction")?;
        super::bundle_fs::discard_previous(&tx)?;
        {
            let _authority = authorize()?;
            check_deadline(deadline)?;
            lib.skills.rename(key, &tx, REMOVED)?;
        }
        drop(tx);
        // The rename is the commit. Any failed cleanup retains the tombstone for retry, including
        // before reinstall, and a failed detach has not removed any Agent choices.
        self.finish_removal(&lib, key)?;
        Ok(true)
    }
    pub(super) fn finish_removal(&self, lib: &Library, key: &str) -> Result<bool> {
        let Some(tx) = lib.transaction(key, false)? else {
            return Ok(false);
        };
        let Some(m) = optional(tx.symlink_metadata(REMOVED))? else {
            return Ok(false);
        };
        self.cleanup_runtime_links(key, None, || Ok(()))?;
        if m.is_dir() && !symlink::cap_reparse(&m) {
            purge_dir(&tx, REMOVED)?;
        } else {
            symlink::unlink_detached_dir_link(&tx, REMOVED, &m)?;
        }
        drop(tx);
        lib.forget_empty(key);
        Ok(true)
    }
    fn cleanup_runtime_links<G>(
        &self,
        key: &str,
        deadline: Option<Instant>,
        authorize: impl FnOnce() -> Result<G>,
    ) -> Result<bool> {
        let targets = self.configured_agent_dirs_for_scope(SkillSource::Global, None, None);
        // Probe configured paths before taking the binding lock. Only candidate directories
        // stay open; the leaf is checked again against the expected target before unlinking.
        let mut candidates = Vec::new();
        for agent in targets {
            if let Some(dir) =
                symlink::bind_managed_link_candidate(agent.skills_dir.as_std_path(), key)?
            {
                candidates.push((dir, agent.skills_dir));
            }
        }
        // No bundle/tombstone: detaching only managed links is itself the write. Authorize
        // the group, not each link separately, so revocation cannot cause a partial detach.
        let _authority = authorize()?;
        check_deadline(deadline)?;
        let mut changed = false;
        for (dir, agent_dir) in candidates {
            changed |= symlink::remove_bound_managed_link(
                &dir,
                agent_dir.as_std_path(),
                key,
                self.owned_global_root.as_std_path(),
            )?;
        }
        Ok(changed)
    }
}
