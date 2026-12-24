//! Project-owned immutable workflow inputs. A digest is a version, not an access
//! key: both namespaces bind the complete asset identity and only the task-local
//! namespace binds a particular generation of a Forge conversation.
use super::{
    DependencyCandidate, DependencyError as Error, DependencyKind, DependencyStatus,
    DependencyUsage, WorkflowDependency,
};
use crate::{
    skill::{
        RUNTIME_SKILL_MAX_BUNDLE_BYTES as MAX_BYTES, RUNTIME_SKILL_MAX_FILE_BYTES as MAX_FILE,
        RUNTIME_SKILL_MAX_FILES as MAX_FILES,
        bundle_fs::{child, publish_space},
        runtime::{open_regular, validate_component},
    },
    storage::{GoldBandPaths, PlainFileRoot},
};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use cap_std::fs::{Dir, OpenOptions};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{ErrorKind, Read, Write},
};

/// Excluded from feedback. Never stage under authoring/inputs or in the repository.
pub const RESOURCE_DIR: &str = "workflow-resources";
const COPY_CHUNK: usize = 64 * 1024;
const FEEDBACK_PRIVATE: &str = ".workflow-private";

/// A task may outlive the workflow revision and the source files that once
/// populated its history. Record this fact *before* the first such delivery.
/// Never clear it on retry, replacement or completion; it dies with the task.
pub fn protect_feedback(paths: &GoldBandPaths, task_id: &str) -> Result<()> {
    let root = paths
        .open_task_root(task_id)
        .map_err(|_| Error::Unavailable)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    match root.0.open_with(FEEDBACK_PRIVATE, &options) {
        Ok(file) => file.sync_all().map_err(|_| Error::Unavailable.into()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            open_regular(&root.0, FEEDBACK_PRIVATE.as_ref()).map_err(|_| Error::Unavailable)?;
            Ok(())
        }
        Err(_) => Err(Error::Unavailable.into()),
    }
}

/// Checked using the same pinned task capability that supplies the archive.
pub fn feedback_protected(root: &PlainFileRoot) -> Result<bool> {
    match root.0.symlink_metadata(FEEDBACK_PRIVATE) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::Unavailable.into()),
    }
}

fn component(value: &str) -> Result<()> {
    validate_component(value).map_err(|_| Error::Invalid.into())
}

fn directory(parent: &Dir, name: &str, create: bool) -> Result<Dir> {
    component(name)?;
    child(parent, name, create)
        .map_err(|_| Error::Unauthorized)?
        .ok_or_else(|| Error::Unavailable.into())
}

fn home(paths: &GoldBandPaths, create: bool) -> Result<Dir> {
    component(&paths.project_id)?;
    let root = &paths.user_gold_band_root;
    ensure!(
        root.is_absolute() && paths.runtime_root == paths.projects_dir().join(&paths.project_id),
        Error::Invalid
    );
    // Only the configured user home is ambient. The application directory and
    // every child are opened separately without following links/junctions.
    let base = root.parent().ok_or(Error::Invalid)?;
    if create {
        std::fs::create_dir_all(base).map_err(|_| Error::Unavailable)?;
    }
    let dir = Dir::open_ambient_dir(base, cap_std::ambient_authority())
        .map_err(|_| Error::Unavailable)?;
    directory(&dir, root.file_name().ok_or(Error::Invalid)?, create)
}

fn library(paths: &GoldBandPaths, create: bool) -> Result<Dir> {
    let parent = directory(&home(paths, create)?, RESOURCE_DIR, create)?;
    directory(&parent, &paths.project_id, create)
}

fn staging(
    paths: &GoldBandPaths,
    task_id: &str,
    expected: Option<&str>,
    create: bool,
) -> Result<(Dir, String)> {
    #[derive(serde::Deserialize)]
    struct Identity {
        id: String,
        uuid: String,
    }
    component(task_id)?;
    let task = paths
        .open_task_root(task_id)
        .map_err(|_| Error::Unavailable)?
        .0;
    let manifest = open_regular(&task, "task.json".as_ref()).map_err(|_| Error::Unavailable)?;
    let identity: Identity =
        serde_json::from_slice(&read_bounded(manifest, MAX_FILE)?).map_err(|_| Error::Invalid)?;
    ensure!(
        identity.id == task_id
            && !identity.uuid.is_empty()
            && expected.is_none_or(|uuid| uuid == identity.uuid),
        Error::Changed
    );
    Ok((directory(&task, RESOURCE_DIR, create)?, identity.uuid))
}

fn check_kind(kind: DependencyKind) -> Result<()> {
    ensure!(
        matches!(
            kind,
            DependencyKind::Document
                | DependencyKind::Template
                | DependencyKind::Script
                | DependencyKind::Skill
                | DependencyKind::Command
                | DependencyKind::Agent
        ),
        Error::Unsupported
    );
    Ok(())
}

fn candidate_asset(candidate: &DependencyCandidate) -> Result<WorkflowDependency> {
    if candidate.status == DependencyStatus::Excluded {
        return Err(Error::Excluded.into());
    }
    ensure!(
        candidate.status == DependencyStatus::Available,
        Error::Unavailable
    );
    let dep = WorkflowDependency {
        id: candidate.id.clone(),
        kind: candidate.kind,
        name: candidate.name.clone(),
        digest: candidate.digest.clone(),
        purpose: candidate.name.clone(),
        usage: DependencyUsage::Optional,
    };
    check_asset(&dep)?;
    Ok(dep)
}

fn check_asset(dep: &WorkflowDependency) -> Result<()> {
    check_kind(dep.kind)?;
    ensure!(dep.digest.is_some(), Error::Unavailable);
    dep.validate()?;
    Ok(())
}

fn key(value: impl serde::Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(&value).map_err(|_| Error::Invalid)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

/// Purpose and usage are decided per worker; neither identifies the bytes. No
/// user-provided identifier, path or digest is ever used as a path component.
fn filename(
    paths: &GoldBandPaths,
    scope: Option<(&str, &str)>,
    dep: &WorkflowDependency,
) -> Result<String> {
    let mut name = key((
        "workflow-resource-v1",
        &paths.project_id,
        scope,
        &dep.id,
        dep.kind,
        &dep.name,
        &dep.digest,
    ))?;
    // Some interpreters require the file extension, never the source basename.
    if let Some(ext) = Utf8Path::new(&dep.name).extension()
        && (1..=12).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        name.push('.');
        name.push_str(ext);
    }
    Ok(name)
}

fn read_bounded(mut file: File, budget: usize) -> Result<Vec<u8>> {
    let len = file.metadata().map_err(|_| Error::Unavailable)?.len();
    ensure!(len <= budget.min(MAX_FILE) as u64, Error::Limit);
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes).map_err(|_| Error::Changed)?;
    ensure!(
        file.read(&mut [0]).map_err(|_| Error::Changed)? == 0,
        Error::Changed
    );
    Ok(bytes)
}

fn check_text(bytes: &[u8]) -> Result<()> {
    ensure!(
        !bytes.is_empty() && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok(),
        Error::Unsupported
    );
    Ok(())
}

fn check_bytes(dep: &WorkflowDependency, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= MAX_FILE, Error::Limit);
    ensure!(
        Some(blake3::hash(bytes).to_hex().as_str()) == dep.digest.as_deref(),
        Error::Changed
    );
    check_text(bytes)
}

fn read_asset(
    dir: &Dir,
    name: &str,
    dep: &WorkflowDependency,
    remaining: usize,
) -> Result<Vec<u8>> {
    let file = open_regular(dir, name.as_ref()).map_err(|_| Error::Unavailable)?;
    let bytes = read_bounded(file, remaining)?;
    check_bytes(dep, &bytes)?;
    Ok(bytes)
}

fn inspect(
    dir: &Dir,
    name: &str,
    dep: &WorkflowDependency,
    remaining: usize,
    hash: bool,
) -> Result<usize> {
    let file = open_regular(dir, name.as_ref()).map_err(|_| Error::Unavailable)?;
    let len = file.metadata().map_err(|_| Error::Unavailable)?.len();
    ensure!(len <= remaining.min(MAX_FILE) as u64, Error::Limit);
    if hash {
        let mut digest = blake3::Hasher::new();
        let read =
            std::io::copy(&mut file.take(len + 1), &mut digest).map_err(|_| Error::Unavailable)?;
        ensure!(
            read == len && Some(digest.finalize().to_hex().as_str()) == dep.digest.as_deref(),
            Error::Changed
        );
    }
    Ok(len as usize)
}

fn verify(dir: &Dir, name: &str, dep: &WorkflowDependency, remaining: usize) -> Result<usize> {
    inspect(dir, name, dep, remaining, true)
}

/// Pin one library per preflight. Metadata alone never authorizes delivery.
pub(crate) fn budget_reader(
    paths: &GoldBandPaths,
) -> Result<impl Fn(&WorkflowDependency, bool, usize) -> Result<usize> + '_> {
    let dir = library(paths, false)?;
    Ok(
        move |dep: &WorkflowDependency, hash: bool, remaining: usize| {
            check_asset(dep)?;
            inspect(&dir, &filename(paths, None, dep)?, dep, remaining, hash)
        },
    )
}

pub(crate) fn size(paths: &GoldBandPaths, dep: &WorkflowDependency) -> Result<usize> {
    budget_reader(paths)?(dep, false, MAX_FILE)
}

/// Atomic no-replace rename on the same volume. Concurrent publishers may share
/// only an already verified winner. A failed/crashed attempt never exposes a
/// partial file under a final key. Do not use the Windows read-only attribute:
/// task rollback must be able to remove snapshots without chmod'ing through links.
fn prepare_file(
    dir: &Dir,
    name: &str,
    dep: &WorkflowDependency,
    bytes: &[u8],
) -> Result<Option<String>> {
    match dir.symlink_metadata(name) {
        Ok(_) => return verify(dir, name, dep, MAX_FILE).map(|_| None),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(_) => return Err(Error::Unavailable.into()),
    }
    let tmp = format!(".pending-{}", uuid::Uuid::new_v4());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = dir
        .open_with(&tmp, &options)
        .map_err(|_| Error::Unavailable)?;
    let result = (|| -> Result<()> {
        for chunk in bytes.chunks(COPY_CHUNK) {
            file.write_all(chunk).map_err(|_| Error::Unavailable)?;
        }
        file.sync_all().map_err(|_| Error::Unavailable)?;
        drop(file);
        Ok(())
    })();
    if let Err(error) = result {
        let _ = dir.remove_file(&tmp);
        return Err(error);
    }
    Ok(Some(tmp))
}

fn commit_file(
    dir: &Dir,
    pending: Option<String>,
    name: &str,
    dep: &WorkflowDependency,
) -> Result<()> {
    if let Some(tmp) = pending
        && publish_space(dir, &tmp, name).is_err()
    {
        let _ = dir.remove_file(&tmp);
    }
    // Verify the final name, including any concurrent publisher's winner.
    verify(dir, name, dep, MAX_FILE).map(|_| ())
}

fn put(dir: &Dir, name: &str, dep: &WorkflowDependency, bytes: &[u8]) -> Result<()> {
    if let Some(tmp) = prepare_file(dir, name, dep, bytes)? {
        commit_file(dir, Some(tmp), name, dep)?;
    }
    Ok(())
}

pub fn stage(
    paths: &GoldBandPaths,
    task_id: &str,
    candidate: &DependencyCandidate,
    bytes: &[u8],
) -> Result<()> {
    stage_all(paths, task_id, [(candidate, bytes)])
}

/// Called once during creation, inside the unaccepted task's rollback guard.
/// Validate the complete batch without duplicating its already frozen bytes.
pub fn stage_all<'a>(
    paths: &GoldBandPaths,
    task_id: &str,
    files: impl IntoIterator<Item = (&'a DependencyCandidate, &'a [u8])>,
) -> Result<()> {
    let mut batch = BTreeMap::new();
    let mut remaining = MAX_BYTES;
    for (candidate, bytes) in files {
        ensure!(batch.len() < MAX_FILES, Error::Limit);
        let dep = candidate_asset(candidate)?;
        remaining = remaining.checked_sub(bytes.len()).ok_or(Error::Limit)?;
        check_bytes(&dep, bytes)?;
        ensure!(
            batch.insert(&candidate.id, (dep, bytes)).is_none(),
            Error::Invalid
        );
    }
    if batch.is_empty() {
        return Ok(());
    }
    let (dir, uuid) = staging(paths, task_id, None, true)?;
    let mut writes = BTreeMap::new();
    for (dep, bytes) in batch.into_values() {
        writes.insert(filename(paths, Some((task_id, &uuid)), &dep)?, (dep, bytes));
    }
    // Production freezes one batch per new task. Also bound repeated calls to
    // stage(), without enumerating any other task or the published store.
    let mut slots = MAX_FILES - writes.len();
    for (i, entry) in dir.entries().map_err(|_| Error::Unavailable)?.enumerate() {
        ensure!(i < MAX_FILES, Error::Limit);
        let entry = entry.map_err(|_| Error::Unavailable)?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Error::Invalid)?;
        if !writes.contains_key(&name) {
            slots = slots.checked_sub(1).ok_or(Error::Limit)?;
            let meta = dir
                .symlink_metadata(&name)
                .map_err(|_| Error::Unavailable)?;
            ensure!(
                meta.is_file() && meta.len() <= remaining as u64,
                Error::Limit
            );
            remaining -= meta.len() as usize;
        }
    }
    for (name, (dep, bytes)) in writes {
        put(&dir, &name, &dep, bytes)?;
    }
    Ok(())
}

/// Pin and validate the task instance once per approved internalization batch.
/// Never look up a live installation or reopen a reused task number mid-batch.
pub fn staged_reader<'a>(
    paths: &'a GoldBandPaths,
    task_id: &'a str,
    task_uuid: &'a str,
) -> Result<impl Fn(&DependencyCandidate) -> Result<Vec<u8>> + 'a> {
    let (dir, _) = staging(paths, task_id, Some(task_uuid), false)?;
    Ok(move |candidate: &DependencyCandidate| {
        let dep = candidate_asset(candidate)?;
        let name = filename(paths, Some((task_id, task_uuid)), &dep)?;
        read_asset(&dir, &name, &dep, MAX_FILE)
    })
}

pub fn publish(
    paths: &GoldBandPaths,
    task_id: &str,
    dependencies: &[WorkflowDependency],
) -> Result<()> {
    prepare_approved(paths, task_id, None, dependencies)?.commit()
}

pub fn publish_for_instance(
    paths: &GoldBandPaths,
    task_id: &str,
    task_uuid: &str,
    dependencies: &[WorkflowDependency],
) -> Result<()> {
    prepare_publish_for_instance(paths, task_id, task_uuid, dependencies)?.commit()
}

struct PendingAsset {
    tmp: Option<String>,
    name: String,
    dep: WorkflowDependency,
}

/// A failed revision check or draft checkpoint drops the uncommitted batch.
/// Only random preparation names are owned; final names can be shared by other
/// approvals and are never removed by rollback.
#[must_use]
#[derive(Default)]
pub struct PreparedPublication {
    store: Option<Dir>,
    assets: Vec<PendingAsset>,
}

impl Drop for PreparedPublication {
    fn drop(&mut self) {
        if let Some(store) = &self.store {
            for asset in &self.assets {
                if let Some(tmp) = &asset.tmp {
                    let _ = store.remove_file(tmp);
                }
            }
        }
    }
}

impl PreparedPublication {
    /// Call only once the reviewed bindings are durable. If interrupted after
    /// this point, reapproving the same versions reuses verified final entries.
    pub fn commit(mut self) -> Result<()> {
        if let Some(store) = &self.store {
            // The checkpoint can take time. Reject substitutions before they can
            // occupy even one immutable name and block recovery from the stage.
            for asset in &self.assets {
                if let Some(tmp) = &asset.tmp {
                    verify(store, tmp, &asset.dep, MAX_FILE)?;
                }
            }
            for asset in &mut self.assets {
                commit_file(store, asset.tmp.take(), &asset.name, &asset.dep)?;
            }
        }
        Ok(())
    }
}

pub fn prepare_publish_for_instance(
    paths: &GoldBandPaths,
    task_id: &str,
    task_uuid: &str,
    dependencies: &[WorkflowDependency],
) -> Result<PreparedPublication> {
    prepare_approved(paths, task_id, Some(task_uuid), dependencies)
}

fn prepare_approved(
    paths: &GoldBandPaths,
    task_id: &str,
    expected: Option<&str>,
    dependencies: &[WorkflowDependency],
) -> Result<PreparedPublication> {
    let mut distinct = BTreeMap::new();
    for dep in dependencies {
        dep.validate()?;
        if dep.digest.is_none() {
            continue;
        }
        if let Some(old) = distinct.insert(&dep.id, dep) {
            ensure!(
                old.kind == dep.kind && old.name == dep.name && old.digest == dep.digest,
                Error::Invalid
            );
        }
        ensure!(distinct.len() <= MAX_FILES, Error::Limit);
    }
    if distinct.is_empty() {
        return Ok(PreparedPublication::default());
    }
    let (stage, uuid) = staging(paths, task_id, expected, false)?;
    let mut remaining = MAX_BYTES;
    let mut prepared = PreparedPublication {
        store: Some(library(paths, true)?),
        assets: Vec::with_capacity(distinct.len()),
    };
    let store = prepared.store.as_ref().ok_or(Error::Unavailable)?;
    for dep in distinct.into_values() {
        let staged = filename(paths, Some((task_id, &uuid)), dep)?;
        let bytes = read_asset(&stage, &staged, dep, remaining)?;
        remaining -= bytes.len();
        let name = filename(paths, None, dep)?;
        let tmp = prepare_file(store, &name, dep, &bytes)?;
        prepared.assets.push(PendingAsset {
            tmp,
            name,
            dep: dep.clone(),
        });
    }
    Ok(prepared)
}

/// Revalidate all distinct published versions before committing a template or
/// snapshot. Sharing one asset among workers must not multiply I/O or its budget.
pub fn verify_published<'a>(
    paths: &GoldBandPaths,
    dependencies: impl IntoIterator<Item = &'a WorkflowDependency>,
) -> Result<()> {
    let mut distinct = BTreeMap::new();
    for dep in dependencies {
        dep.validate()?;
        if dep.digest.is_some() {
            distinct.insert(filename(paths, None, dep)?, dep);
            ensure!(distinct.len() <= MAX_FILES, Error::Limit);
        }
    }
    if distinct.is_empty() {
        return Ok(());
    }
    let dir = library(paths, false)?;
    let mut remaining = MAX_BYTES;
    for (name, dep) in distinct {
        remaining -= verify(&dir, &name, dep, remaining)?;
    }
    Ok(())
}

fn library_path(paths: &GoldBandPaths, name: &str) -> Utf8PathBuf {
    paths
        .user_gold_band_root
        .join(RESOURCE_DIR)
        .join(&paths.project_id)
        .join(name)
}

/// For change detection only. Never read or execute via this path; the
/// capability-based reader must still verify the asset after it is pinned.
pub(super) fn locator(paths: &GoldBandPaths, dep: &WorkflowDependency) -> Result<Utf8PathBuf> {
    check_asset(dep)?;
    Ok(library_path(paths, &filename(paths, None, dep)?))
}

/// Internal host locator only. Never serialize this path into authoring data.
pub fn resolve(paths: &GoldBandPaths, dep: &WorkflowDependency) -> Result<Utf8PathBuf> {
    check_asset(dep)?;
    let name = filename(paths, None, dep)?;
    verify(&library(paths, false)?, &name, dep, MAX_FILE)?;
    Ok(library_path(paths, &name))
}

/// Use this instead of reopening a path for a prompt or a trusted invocation.
pub fn read_verified(paths: &GoldBandPaths, dep: &WorkflowDependency) -> Result<Vec<u8>> {
    check_asset(dep)?;
    read_asset(
        &library(paths, false)?,
        &filename(paths, None, dep)?,
        dep,
        MAX_FILE,
    )
}

/// The path must originate in the native picker, never in a model or IPC DTO.
/// Snapshot the opened handle once; only the basename and stable ID leave here.
pub fn import_file(
    paths: &GoldBandPaths,
    path: &Utf8Path,
    kind: DependencyKind,
) -> Result<WorkflowDependency> {
    check_kind(kind)?;
    ensure!(path.is_absolute(), Error::Invalid);
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = path.as_std_path().components().next() else {
            return Err(Error::Invalid.into());
        };
        ensure!(
            matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
            Error::Invalid
        );
    }
    let root = path.ancestors().last().ok_or(Error::Invalid)?;
    let relative = path.strip_prefix(root).map_err(|_| Error::Invalid)?;
    let name = path.file_name().ok_or(Error::Invalid)?;
    let file = PlainFileRoot::bind(root.as_std_path())
        .and_then(|root| root.open(relative.as_std_path()))
        .map_err(|_| Error::Unavailable)?;
    let bytes = read_bounded(file, MAX_FILE)?;
    check_text(&bytes)?;
    let digest = blake3::hash(&bytes).to_hex().to_string();
    // The opaque identity follows the selected local locator across edits. Only
    // the digest records its version; resolution never consults this path again.
    let id = key((
        "workflow-import-v1",
        &paths.project_id,
        kind,
        crate::storage::normalize_workspace_path(path),
    ))?;
    let dep = WorkflowDependency {
        id: format!("file:{id}"),
        kind,
        name: name.to_owned(),
        purpose: name.to_owned(),
        usage: DependencyUsage::Optional,
        digest: Some(digest),
    };
    check_asset(&dep)?;
    put(
        &library(paths, true)?,
        &filename(paths, None, &dep)?,
        &dep,
        &bytes,
    )?;
    Ok(dep)
}
