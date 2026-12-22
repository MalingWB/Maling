//! Blocking I/O, outside the draft transaction. The canonical root is private to
//! the Runtime; only the contents of the issued turn directory are untrusted.
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use cap_primitives::fs as cap;
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};

use super::{
    StoreError,
    resources::{Directory, Registry},
};
use crate::multica_delivery::{
    DeliveryError, FieldValue, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, OutputSchema,
    SchemaError, parse_delivery_v1, safe_file_name,
};

#[cfg(test)]
mod tests;

pub(super) const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;
pub(super) const MAX_MATERIALS_BYTES: usize = 64 * 1024;
const MATERIALS: &str = "materials.json";
const RESULT: &str = "result.json";
const FILES: &str = "files";
const SNAPSHOT_PREFIX: &str = "snapshot-";
pub(super) const EXECUTION_LOCK: &str = ".submission.lock";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FileError {
    #[error("delivery_file_io")]
    Io(io::ErrorKind),
    #[error("delivery_file_unsafe")]
    UnsafeFile,
    #[error("delivery_file_changed")]
    Changed,
    #[error("delivery_attachment_limit")]
    AttachmentLimit { field: String },
    #[error("delivery_invalid_materials")]
    InvalidMaterials,
    #[error("delivery_material_capacity")]
    MaterialCapacity,
    #[error("delivery_directory_capacity")]
    DirectoryCapacity,
    #[error("delivery_snapshot_capacity")]
    SnapshotCapacity,
    #[error("delivery_material_unregistered")]
    UnregisteredMaterial { field: String },
    #[error("delivery_invalid_snapshot")]
    InvalidSnapshot,
    #[error("delivery_invalid_result")]
    Delivery(DeliveryError),
    #[error(transparent)]
    Schema(#[from] SchemaError),
}

impl From<io::Error> for FileError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Attachment {
    pub(super) field: String,
    pub(super) name: String,
    pub(super) bytes: u64,
    pub(super) digest: [u8; 32],
}

// A field occurs once in the validated object. Neither its key nor the Agent's
// filename (including on recovery from SQLite) is used as a path component.
fn blob_name(field: &str) -> String {
    blake3::hash(field.as_bytes()).to_hex().to_string()
}

/// One binding's in-flight copies and live material snapshots. The final draft
/// has its own preflight and persistent quota; neither uses this lock.
#[derive(Debug, Default)]
pub(super) struct MaterialBudget {
    used: parking_lot::Mutex<MaterialUsage>,
}

#[derive(Debug, Default)]
struct MaterialUsage {
    count: usize,
    bytes: u64,
}

#[derive(Debug)]
struct MaterialReservation {
    budget: Arc<MaterialBudget>,
    usage: MaterialUsage,
}

impl MaterialBudget {
    fn reserve(
        self: &Arc<Self>,
        count: usize,
        bytes: u64,
    ) -> Result<MaterialReservation, FileError> {
        let mut used = self.used.lock();
        if count > MAX_LOCAL_ATTACHMENTS - used.count || bytes > MAX_ATTACHMENT_BYTES - used.bytes {
            return Err(FileError::MaterialCapacity);
        }
        used.count += count;
        used.bytes += bytes;
        Ok(MaterialReservation {
            budget: Arc::clone(self),
            usage: MaterialUsage { count, bytes },
        })
    }
}

impl Drop for MaterialReservation {
    fn drop(&mut self) {
        let mut used = self.budget.used.lock();
        used.count -= self.usage.count;
        used.bytes -= self.usage.bytes;
    }
}

#[derive(Debug)]
pub(super) struct Frozen {
    pub(super) result: Vec<u8>,
    pub(super) attachments: Vec<Attachment>,
    dir: Option<Directory>,
    // Binding-local capacity follows live references. The shared disk quota
    // remains charged even when filesystem cleanup fails after the last drop.
    _reservation: Option<MaterialReservation>,
}

impl Frozen {
    pub(super) fn id(&self) -> Option<&str> {
        self.dir.as_ref().map(Directory::id)
    }

    pub(super) fn transfer(
        &self,
        tx: &rusqlite::Transaction<'_>,
        key: &[u8],
        bytes: u64,
    ) -> Result<(), StoreError> {
        match (&self.dir, self.attachments.is_empty()) {
            (Some(dir), false) => dir.transfer(tx, key, bytes),
            (None, true) => Ok(()),
            _ => Err(FileError::InvalidSnapshot.into()),
        }
    }

    /// Called only after the reference has committed. No rename or other
    /// fallible publication step may remain at this point.
    pub(super) fn persist(self) {
        if let Some(dir) = self.dir {
            dir.detach();
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaterialsManifest {
    files: Vec<String>,
}

struct Input {
    field: String,
    name: String,
    source: Source,
    // Required for all already-frozen inputs, including a previous published draft.
    material_digest: Option<[u8; 32]>,
}

#[derive(Debug)]
pub(super) struct OutputDir {
    // Close the pinned handles before reclaiming the directory on Windows.
    turn: File,
    files: File,
    dir: Directory,
    candidate_key: Option<Vec<u8>>,
}

impl OutputDir {
    pub(super) fn create(
        registry: &Arc<Registry>,
        candidate_key: Option<Vec<u8>>,
    ) -> Result<Self, StoreError> {
        let dir = registry.turn()?;
        // Only actual output directory I/O is optional in the material producer.
        let turn = cap::open_ambient_dir(dir.path(), cap_std::ambient_authority())
            .map_err(FileError::from)?;
        fs::create_dir(dir.path().join(FILES)).map_err(FileError::from)?;
        let files = directory(&turn, FILES.as_ref())?;
        Ok(Self {
            turn,
            files,
            dir,
            candidate_key,
        })
    }

    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    fn check_anchors(&self, root: &Path) -> Result<(), FileError> {
        if self.path().parent() != Some(root) {
            return Err(FileError::Changed);
        }
        let parent = cap::open_ambient_dir(root, cap_std::ambient_authority())?;
        let name = self.path().file_name().ok_or(FileError::Changed)?;
        let turn = directory(&parent, name.as_ref())?;
        if Stamp::get(&turn)? != Stamp::get(&self.turn)?
            || Stamp::get(&directory(&turn, FILES.as_ref())?)? != Stamp::get(&self.files)?
        {
            return Err(FileError::Changed);
        }
        Ok(())
    }

    pub(super) fn freeze_materials(
        &self,
        root: &Path,
        budget: &Arc<MaterialBudget>,
    ) -> Result<Frozen, StoreError> {
        self.check_anchors(root)?;
        self.freeze_files(
            root,
            (MATERIALS, Source::open(&self.turn, MATERIALS)?),
            MAX_MATERIALS_BYTES,
            FileError::InvalidMaterials,
            Some(budget),
            |bytes| {
                // Serde accepts positional arrays for structs; this wire format is object-only.
                if bytes.trim_ascii_start().first() != Some(&b'{') {
                    return Err(FileError::InvalidMaterials);
                }
                let manifest: MaterialsManifest =
                    serde_json::from_slice(bytes).map_err(|_| FileError::InvalidMaterials)?;
                if !(1..=MAX_LOCAL_ATTACHMENTS).contains(&manifest.files.len())
                    || !manifest.files.iter().all(|name| safe_file_name(name))
                {
                    return Err(FileError::InvalidMaterials);
                }
                let mut seen = std::collections::HashSet::new();
                let mut inputs = Vec::with_capacity(manifest.files.len());
                for name in manifest.files {
                    let source = Source::open(&self.files, &name)?;
                    // Also reject filesystem aliases, not just repeated JSON strings.
                    if !seen.insert(source.stamp.identity) {
                        return Err(FileError::InvalidMaterials);
                    }
                    inputs.push(Input {
                        field: Uuid::new_v4().to_string(),
                        name,
                        source,
                        material_digest: None,
                    });
                }
                Ok(inputs)
            },
        )
    }

    pub(super) fn freeze<'a>(
        &self,
        root: &Path,
        schema: &OutputSchema,
        materials: impl IntoIterator<Item = (&'a str, &'a Attachment)> + Clone,
    ) -> Result<Option<Frozen>, StoreError> {
        self.check_anchors(root)?;
        // Only the first no-follow lookup of the result itself can attest absence.
        // Once observed, even NotFound from opening that entry remains an error.
        let meta = match cap::stat(&self.turn, RESULT.as_ref(), cap::FollowSymlinks::No) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.check_anchors(root)?;
                return Ok(None);
            }
            Err(error) => return Err(FileError::from(error).into()),
        };
        self.freeze_files(
            root,
            (RESULT, Source::open_observed(&self.turn, RESULT, meta)?),
            MAX_DELIVERY_BYTES,
            FileError::Delivery(DeliveryError::TooLarge),
            None,
            |bytes| {
                let delivery = parse_delivery_v1(bytes).map_err(FileError::Delivery)?;
                schema.validate(&delivery)?;
                let mut inputs = Vec::new();
                for (field, value) in delivery.fields().into_iter().flatten() {
                    let (name, source, material_digest) = match value {
                        FieldValue::Material(id) => {
                            let (snapshot, material) = materials
                                .clone()
                                .into_iter()
                                .find(|(_, a)| &a.field == id)
                                .ok_or_else(|| FileError::UnregisteredMaterial {
                                    field: field.clone(),
                                })?;
                            let source = snapshot_source(root, snapshot, material)?;
                            (&material.name, source, Some(material.digest))
                        }
                        FieldValue::File(name) => (name, Source::open(&self.files, name)?, None),
                        FieldValue::Number(_) | FieldValue::Text(_) => continue,
                    };
                    inputs.push(Input {
                        field: field.clone(),
                        name: name.clone(),
                        source,
                        material_digest,
                    });
                }
                Ok(inputs)
            },
        )
        .map(Some)
    }

    fn freeze_files(
        &self,
        root: &Path,
        (manifest, mut candidate): (&str, Source),
        limit: usize,
        too_large: FileError,
        budget: Option<&Arc<MaterialBudget>>,
        resolve: impl FnOnce(&[u8]) -> Result<Vec<Input>, FileError>,
    ) -> Result<Frozen, StoreError> {
        if candidate.stamp.bytes > limit as u64 {
            return Err(too_large.into());
        }
        let mut result = Vec::with_capacity(candidate.stamp.bytes as usize);
        let mut buffer = vec![0; BUFFER_BYTES];
        let result_digest = candidate.stream(&mut result, &mut buffer)?;
        let mut sources = resolve(&result)?;
        let frozen = Frozen::from_inputs(
            self.dir.registry(),
            self.candidate_key.as_deref(),
            result,
            &mut sources,
            budget,
            &mut buffer,
        )?;
        // Mutable inputs must still match their handles and directory entries.
        // Private material bytes were checked against their frozen digest.
        for (input, attachment) in sources.iter_mut().zip(&frozen.attachments) {
            if input.material_digest.is_none() {
                input
                    .source
                    .verify(&self.files, &input.name, attachment.digest, &mut buffer)?;
            }
        }
        candidate.verify(&self.turn, manifest, result_digest, &mut buffer)?;
        self.check_anchors(root)?;
        Ok(frozen)
    }
}

/// Only copy the validated field blobs from the published snapshot. Neither the
/// original turn/materials nor the previous operation's execution lock is input.
pub(super) fn freeze_revision(
    registry: &Arc<Registry>,
    root: &Path,
    key: &[u8],
    result: Vec<u8>,
    snapshot: Option<&str>,
    entries: Vec<Attachment>,
) -> Result<Frozen, StoreError> {
    if registry.root() != root {
        return Err(StoreError::UntrustedRoot);
    }
    let id = match snapshot {
        None if entries.is_empty() => {
            return Ok(Frozen {
                result,
                attachments: entries,
                dir: None,
                _reservation: None,
            });
        }
        Some(id) if (1..=MAX_LOCAL_ATTACHMENTS).contains(&entries.len()) => id,
        _ => return Err(StoreError::Corrupt),
    };
    super::store::check_root(root)?;
    let mut sources = Vec::with_capacity(entries.len());
    for entry in entries {
        if !safe_file_name(&entry.name) {
            return Err(StoreError::Corrupt);
        }
        let source = snapshot_source(root, id, &entry)?;
        sources.push(Input {
            field: entry.field,
            name: entry.name,
            source,
            material_digest: Some(entry.digest),
        });
    }
    Frozen::from_inputs(
        registry,
        Some(key),
        result,
        &mut sources,
        None,
        &mut vec![0; BUFFER_BYTES],
    )
}

impl Frozen {
    // All inputs are pinned before reserving space. The short registration
    // transaction commits before any payload is streamed into the candidate.
    fn from_inputs(
        registry: &Arc<Registry>,
        key: Option<&[u8]>,
        result: Vec<u8>,
        sources: &mut [Input],
        budget: Option<&Arc<MaterialBudget>>,
        buffer: &mut [u8],
    ) -> Result<Self, StoreError> {
        let mut remaining = MAX_ATTACHMENT_BYTES;
        for input in sources.iter() {
            remaining = remaining
                .checked_sub(input.source.stamp.bytes)
                .ok_or_else(|| FileError::AttachmentLimit {
                    field: input.field.clone(),
                })?;
        }

        let bytes = MAX_ATTACHMENT_BYTES - remaining;
        let reservation = budget
            .map(|budget| budget.reserve(sources.len(), bytes))
            .transpose()?;
        let mut attachments = Vec::with_capacity(sources.len());
        // A zero-byte file still needs a blob and a registered directory.
        let dir = if sources.is_empty() {
            None
        } else {
            let dir = registry.snapshot(bytes, key)?;
            for input in sources {
                let mut dest = File::create_new(dir.path().join(blob_name(&input.field)))?;
                let digest = input.source.stream(&mut dest, buffer)?;
                if input
                    .material_digest
                    .is_some_and(|expected| expected != digest)
                {
                    return Err(FileError::InvalidSnapshot.into());
                }
                dest.sync_all()?;
                if dest.metadata()?.len() != input.source.stamp.bytes {
                    return Err(FileError::Changed.into());
                }
                attachments.push(Attachment {
                    field: input.field.clone(),
                    name: input.name.clone(),
                    bytes: input.source.stamp.bytes,
                    digest,
                });
            }
            #[cfg(unix)]
            {
                File::open(dir.path())?.sync_all()?;
                File::open(registry.root())?.sync_all()?;
            }
            Some(dir)
        };
        Ok(Frozen {
            result,
            attachments,
            dir,
            _reservation: reservation,
        })
    }
}

pub(super) fn managed_name(id: &str, turn: bool) -> Result<String, FileError> {
    let uuid = Uuid::try_parse(id).map_err(|_| FileError::InvalidSnapshot)?;
    if uuid.get_version_num() != 4
        || uuid.get_variant() != Variant::RFC4122
        || uuid.to_string() != id
    {
        return Err(FileError::InvalidSnapshot);
    }
    let prefix = if turn { "turn-" } else { SNAPSHOT_PREFIX };
    Ok(format!("{prefix}{id}"))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cleanup {
    Done,
    More,
}

/// The caller has already locked and verified the exact durable registration.
/// The fast path only handles a small directory and the known `files/` level.
/// Never use path-based recursive deletion on provider-controlled descendants.
pub(super) fn remove_registered(
    root: &Path,
    id: &str,
    turn: bool,
    background: bool,
) -> Result<Cleanup, FileError> {
    let name = managed_name(id, turn)?;
    match fs::symlink_metadata(root.join(&name)) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => (),
        Ok(_) => return Err(FileError::InvalidSnapshot),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Cleanup::Done),
        Err(error) => return Err(error.into()),
    }
    let parent = cap::open_ambient_dir(root, cap_std::ambient_authority())?;
    let dir = directory(&parent, name.as_ref())?;
    // Each background batch can advance past the entire allowed nesting depth.
    // Only a spent batch requests another pass, never an arbitrary I/O failure.
    let (mut remaining, depth) = if background {
        (512, 16)
    } else {
        (MAX_LOCAL_ATTACHMENTS + 4, 0)
    };
    if clear_directory(&dir, &mut remaining, depth, turn)? == Cleanup::More {
        return Ok(Cleanup::More);
    }
    drop(dir);
    cap::remove_dir(&parent, name.as_ref())?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(Cleanup::Done)
}

fn clear_directory(
    dir: &File,
    remaining: &mut usize,
    depth: usize,
    turn: bool,
) -> Result<Cleanup, FileError> {
    for entry in cap::read_base_dir(dir)? {
        let entry = entry?;
        if *remaining == 0 {
            return Ok(Cleanup::More);
        }
        *remaining -= 1;
        let meta = entry.metadata()?;
        #[cfg(windows)]
        if cap::MetadataExt::file_attributes(&meta)
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(FileError::UnsafeFile);
        }
        if meta.is_symlink() {
            return Err(FileError::UnsafeFile);
        } else if meta.is_file() {
            #[cfg(unix)]
            if cap::MetadataExt::nlink(&meta) != 1 {
                return Err(FileError::UnsafeFile);
            }
            #[cfg(windows)]
            {
                // Windows directory enumeration omits the link count. Inspect
                // the file handle without reading its contents or following links.
                use cap::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
                let mut options = cap::OpenOptions::new();
                options
                    .access_mode(0)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
                Stamp::get(&cap::open(dir, entry.file_name().as_ref(), &options)?)?;
            }
            entry.remove_file()?;
        } else if meta.is_dir() {
            let name = entry.file_name();
            if depth != 0 || (turn && name == FILES) {
                let child = directory(dir, name.as_ref())?;
                if clear_directory(&child, remaining, depth.saturating_sub(1), false)?
                    == Cleanup::More
                {
                    return Ok(Cleanup::More);
                }
            }
            // Empty unexpected subdirectories need no traversal at all.
            entry.remove_dir()?;
        } else {
            return Err(FileError::UnsafeFile);
        }
    }
    Ok(Cleanup::Done)
}

fn snapshot_source(root: &Path, id: &str, attachment: &Attachment) -> Result<Source, FileError> {
    let parent = cap::open_ambient_dir(root, cap_std::ambient_authority())?;
    let dir = directory(&parent, managed_name(id, false)?.as_ref())?;
    let source = Source::open(&dir, &blob_name(&attachment.field))?;
    if attachment.bytes > MAX_ATTACHMENT_BYTES || source.stamp.bytes != attachment.bytes {
        return Err(FileError::InvalidSnapshot);
    }
    Ok(source)
}

pub(super) fn open_verified(
    root: &Path,
    id: &str,
    attachment: &Attachment,
) -> Result<File, FileError> {
    let mut source = snapshot_source(root, id, attachment)?;
    if source.stream(io::sink(), &mut vec![0; BUFFER_BYTES])? != attachment.digest {
        return Err(FileError::InvalidSnapshot);
    }
    source.file.rewind()?;
    Ok(source.file)
}

pub(super) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(unix)]
    {
        meta.is_symlink()
    }
}

/// Lock files live directly under the private root, never inside untrusted
/// output. Different contenders open independent handles; files are never unlinked.
/// Only a new reservation or a retirement may create a missing lock. A live
/// holder of an existing registration might still own the old inode.
pub(super) fn try_slot_lock(
    root: &Path,
    slot: usize,
    create: bool,
) -> Result<Option<File>, StoreError> {
    try_exclusive(open_slot(root, slot, create)?.0)
}

/// Reopen without locking to compare the current path with a pinned file.
pub(super) fn slot_stamp(root: &Path, slot: usize) -> Result<Stamp, StoreError> {
    super::store::check_root(root)?;
    Ok(open_slot(root, slot, false)?.1)
}

fn open_slot(root: &Path, slot: usize, create: bool) -> Result<(File, Stamp), StoreError> {
    let path = root.join(format!(".delivery-{slot}.lock"));
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && !is_link(&meta) => (),
        Ok(_) => return Err(StoreError::UntrustedRoot),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let mut options = fs::OpenOptions::new();
    options
        .create(create)
        .truncate(false)
        .read(true)
        .write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(StoreError::UntrustedRoot);
    }
    let stamp = Stamp::get(&file).map_err(|_| StoreError::UntrustedRoot)?;
    Ok((file, stamp))
}

fn try_exclusive(file: File) -> Result<Option<File>, StoreError> {
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(file)),
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn directory(parent: &File, name: &Path) -> Result<File, FileError> {
    let dir = cap::open_dir_nofollow(parent, name)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(FileError::UnsafeFile);
    }
    Ok(dir)
}

/// The temporary registry slot is released at publication. Pin the published
/// directory and a separate, empty file for the lifetime of one upload chain.
pub(super) struct ExecutionLock {
    _dir: File,
    _file: File,
    pub(super) identity: blake3::Hash,
}

impl ExecutionLock {
    pub(super) fn acquire(root: &Path, id: &str, create: bool) -> Result<Self, StoreError> {
        super::store::check_root(root)?;
        let (dir, file, identity) = Self::open(root, id, create)?;
        let file = try_exclusive(file)?.ok_or(StoreError::Conflict)?;
        if create {
            file.sync_all()?;
            #[cfg(unix)]
            {
                // cap's no-follow directory handle can be O_PATH, not fsync-able.
                use rustix::fs::{Mode, OFlags, openat};
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
                File::from(openat(&dir, ".", flags, Mode::empty()).map_err(io::Error::from)?)
                    .sync_all()?;
            }
        }
        let lock = Self {
            _dir: dir,
            _file: file,
            identity,
        };
        lock.check(root, id)?;
        Ok(lock)
    }

    /// A pathname alone does not prove that a contender locked the same inode.
    pub(super) fn check(&self, root: &Path, id: &str) -> Result<(), StoreError> {
        if Self::open(root, id, false)?.2 != self.identity {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }

    fn open(root: &Path, id: &str, create: bool) -> Result<(File, File, blake3::Hash), StoreError> {
        let name = managed_name(id, false)?;
        let parent = cap::open_ambient_dir(root, cap_std::ambient_authority())?;
        let dir = directory(&parent, name.as_ref()).map_err(|_| StoreError::Corrupt)?;
        if !create
            && !cap::stat(&dir, EXECUTION_LOCK.as_ref(), cap::FollowSymlinks::No)
                .is_ok_and(|meta| meta.is_file())
        {
            return Err(StoreError::Corrupt);
        }
        #[cfg(unix)]
        let opened = {
            use rustix::fs::{Mode, OFlags, openat};
            let mut flags = OFlags::RDWR
                | OFlags::NONBLOCK
                | OFlags::NOFOLLOW
                | OFlags::NOCTTY
                | OFlags::CLOEXEC;
            if create {
                flags |= OFlags::CREATE | OFlags::EXCL;
            }
            openat(&dir, EXECUTION_LOCK, flags, Mode::RUSR | Mode::WUSR)
                .map(File::from)
                .map_err(io::Error::from)
        };
        #[cfg(windows)]
        let opened = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            // Both directories are pinned without FILE_SHARE_DELETE above.
            fs::OpenOptions::new()
                .create_new(create)
                .read(true)
                .write(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(root.join(name).join(EXECUTION_LOCK))
        };
        let file = opened.map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists => StoreError::Corrupt,
            _ => e.into(),
        })?;
        let stamp = Stamp::get(&file).map_err(|_| StoreError::Corrupt)?;
        if stamp.bytes != 0 || !file.metadata()?.is_file() {
            return Err(StoreError::Corrupt);
        }
        let identity = super::store::encode(&(Stamp::get(&dir)?.identity, stamp))?;
        Ok((dir, file, blake3::hash(&identity)))
    }
}

#[derive(PartialEq, Eq, Serialize)]
pub(super) struct Stamp {
    identity: (u64, u64),
    pub(super) bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Stamp {
    pub(super) fn get(file: &File) -> Result<Self, FileError> {
        let meta = file.metadata()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(unix)]
        let (identity, links) = ((meta.dev(), meta.ino()), meta.nlink());
        #[cfg(windows)]
        let (identity, links) = {
            if !winapi_util::file::typ(file)?.is_disk() {
                return Err(FileError::UnsafeFile);
            }
            let info = winapi_util::file::information(file)?;
            (
                (info.volume_serial_number(), info.file_index()),
                info.number_of_links(),
            )
        };
        if is_link(&meta) || (!meta.is_dir() && (!meta.is_file() || links != 1)) {
            return Err(FileError::UnsafeFile);
        }
        Ok(Self {
            identity,
            bytes: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

struct Source {
    file: File,
    stamp: Stamp,
}

impl Source {
    // Names are one M0-validated component or generated internally. Reject
    // special files before open; enforce no-follow and recheck on the handle.
    fn open(parent: &File, name: &str) -> Result<Self, FileError> {
        let meta = cap::stat(parent, name.as_ref(), cap::FollowSymlinks::No)?;
        Self::open_observed(parent, name, meta)
    }

    fn open_observed(parent: &File, name: &str, meta: cap::Metadata) -> Result<Self, FileError> {
        if !meta.is_file() {
            return Err(FileError::UnsafeFile);
        }
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, openat};
            let flags = OFlags::RDONLY
                | OFlags::NONBLOCK
                | OFlags::NOFOLLOW
                | OFlags::NOCTTY
                | OFlags::CLOEXEC;
            File::from(openat(parent, name, flags, Mode::empty()).map_err(io::Error::from)?)
        };
        #[cfg(windows)]
        let file = {
            use cap::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            };
            let mut options = cap::OpenOptions::new();
            options
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ);
            cap::open(parent, name.as_ref(), &options)?
        };
        let stamp = Stamp::get(&file)?;
        if !file.metadata()?.is_file() {
            return Err(FileError::UnsafeFile);
        }
        Ok(Self { file, stamp })
    }

    fn stream(&mut self, mut dest: impl Write, buffer: &mut [u8]) -> Result<[u8; 32], FileError> {
        let mut hash = blake3::Hasher::new();
        let mut remaining = self.stamp.bytes;
        while remaining != 0 {
            let n = remaining.min(buffer.len() as u64) as usize;
            self.file.read_exact(&mut buffer[..n])?;
            hash.update(&buffer[..n]);
            dest.write_all(&buffer[..n])?;
            remaining -= n as u64;
        }
        if self.file.read(&mut [0])? != 0 || Stamp::get(&self.file)? != self.stamp {
            return Err(FileError::Changed);
        }
        Ok(*hash.finalize().as_bytes())
    }

    fn verify(
        &mut self,
        parent: &File,
        name: &str,
        digest: [u8; 32],
        buffer: &mut [u8],
    ) -> Result<(), FileError> {
        self.file.rewind()?;
        if self.stream(io::sink(), buffer)? != digest
            || Self::open(parent, name)?.stamp != self.stamp
        {
            return Err(FileError::Changed);
        }
        Ok(())
    }
}
