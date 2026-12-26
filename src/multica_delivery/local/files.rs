//! Blocking I/O outside the draft transaction; only the issued turn directory is untrusted.
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use cap_primitives::fs as cap;
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};

use super::StoreError;
use crate::multica_delivery::{
    DeliveryError, FieldValue, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, NodeRules, OutputSchema,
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

// A field occurs once; neither its key nor the Agent's filename becomes a path component.
fn blob_name(field: &str) -> String {
    blake3::hash(field.as_bytes()).to_hex().to_string()
}

/// In-flight material copies of one binding; published drafts have their own quota.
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

/// A directory created under the private root; dropping it removes it unless persisted.
#[derive(Debug)]
pub(super) struct DirGuard {
    root: PathBuf,
    path: PathBuf,
    id: String,
    turn: bool,
    live: bool,
}

impl DirGuard {
    fn create(root: &Path, turn: bool) -> Result<Self, StoreError> {
        super::store::check_root(root)?;
        // A fresh random ID with an exclusive create: an existing path is never adopted.
        let id = Uuid::new_v4().to_string();
        let path = root.join(managed_name(&id, turn)?);
        fs::create_dir(&path).map_err(FileError::from)?;
        #[cfg(unix)]
        File::open(root)
            .map_err(FileError::from)?
            .sync_all()
            .map_err(FileError::from)?;
        Ok(Self {
            root: root.to_owned(),
            path,
            id,
            turn,
            live: true,
        })
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// Called only after the reference has committed.
    pub(super) fn persist(mut self) {
        self.live = false;
    }
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        if self.live
            && let Err(error) = remove_registered(&self.root, &self.id, self.turn)
        {
            // Startup maintenance removes what is left.
            tracing::warn!(code = "delivery.directory_cleanup_failed", reason = %error);
        }
    }
}

#[derive(Debug)]
pub(super) struct Frozen {
    pub(super) result: Vec<u8>,
    pub(super) attachments: Vec<Attachment>,
    dir: Option<DirGuard>,
    // Binding-local capacity follows live references; the shared quota stays charged on drop.
    _reservation: Option<MaterialReservation>,
}

impl Frozen {
    pub(super) fn id(&self) -> Option<&str> {
        self.dir.as_ref().map(DirGuard::id)
    }

    pub(super) fn persist(self) {
        if let Some(dir) = self.dir {
            dir.persist();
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
    dir: DirGuard,
}

impl OutputDir {
    pub(super) fn create(root: &Path) -> Result<Self, StoreError> {
        let dir = DirGuard::create(root, true)?;
        let turn = cap::open_ambient_dir(&dir.path, cap_std::ambient_authority())
            .map_err(FileError::from)?;
        fs::create_dir(dir.path.join(FILES)).map_err(FileError::from)?;
        let files = directory(&turn, FILES.as_ref())?;
        Ok(Self { turn, files, dir })
    }

    pub(super) fn path(&self) -> &Path {
        &self.dir.path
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
        rules: &NodeRules,
        materials: impl IntoIterator<Item = (&'a str, &'a Attachment)> + Clone,
    ) -> Result<Option<Frozen>, StoreError> {
        self.check_anchors(root)?;
        // Only the first no-follow lookup attests absence; a later NotFound is an error.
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
                rules.validate(&delivery)?;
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
        let frozen = Frozen::from_inputs(root, result, &mut sources, budget, &mut buffer)?;
        // Mutable inputs must still match their handles; private material bytes keep their digest.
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

impl Frozen {
    // All inputs are pinned before any byte is streamed into the candidate.
    fn from_inputs(
        root: &Path,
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
            let dir = DirGuard::create(root, false)?;
            for input in sources {
                let mut dest = File::create_new(dir.path.join(blob_name(&input.field)))?;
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
                File::open(root)?.sync_all()?;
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
    let prefix = if turn { "turn-" } else { "snapshot-" };
    Ok(format!("{prefix}{id}"))
}

/// Remove one managed directory without following a link; the caller ensures no draft
/// references it. Never use path-based recursive deletion on provider-controlled paths.
pub(super) fn remove_registered(root: &Path, id: &str, turn: bool) -> Result<(), FileError> {
    let name = managed_name(id, turn)?;
    match fs::symlink_metadata(root.join(&name)) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => (),
        Ok(_) => return Err(FileError::InvalidSnapshot),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let parent = cap::open_ambient_dir(root, cap_std::ambient_authority())?;
    let dir = directory(&parent, name.as_ref())?;
    clear_directory(&dir, 0)?;
    drop(dir);
    cap::remove_dir(&parent, name.as_ref())?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

// Removal is bounded per directory and in depth, so a provider's tree cannot be walked whole.
const MAX_CLEANUP_ENTRIES: usize = 512;
const MAX_CLEANUP_DEPTH: usize = 16;

fn clear_directory(dir: &File, depth: usize) -> Result<(), FileError> {
    if depth >= MAX_CLEANUP_DEPTH {
        return Err(FileError::DirectoryCapacity);
    }
    for (index, entry) in cap::read_base_dir(dir)?.enumerate() {
        if index >= MAX_CLEANUP_ENTRIES {
            return Err(FileError::DirectoryCapacity);
        }
        let entry = entry?;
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
                // Windows enumeration omits the link count; inspect the handle without reading.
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
            clear_directory(&directory(dir, entry.file_name().as_ref())?, depth + 1)?;
            entry.remove_dir()?;
        } else {
            return Err(FileError::UnsafeFile);
        }
    }
    Ok(())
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

fn directory(parent: &File, name: &Path) -> Result<File, FileError> {
    let dir = cap::open_dir_nofollow(parent, name)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(FileError::UnsafeFile);
    }
    Ok(dir)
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
            let id = (info.volume_serial_number(), info.file_index());
            (id, info.number_of_links())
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
    // Names are one validated component or generated; reject special files, then recheck the handle.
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
