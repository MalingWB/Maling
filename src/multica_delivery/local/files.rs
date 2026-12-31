//! Blocking I/O outside the draft transaction. Treat all Agent-writable directories as untrusted.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cap_primitives::fs as cap;
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};

use super::{ReviewAttachment, StoreError};
use crate::multica_delivery::{
    DeliveryError, FieldValue, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, Manifest, NodeRules,
    OutputSchema, SchemaError, decode_v1, normalize_output, parse_v1,
};

#[cfg(test)]
mod tests;

pub(super) const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
pub(super) const BUFFER_BYTES: usize = 64 * 1024;
const RESULT: &str = "result.json";
const CHANGES_PENDING: &str = "changes-pending";
const FILES: &str = "files";

/// The managed directories of the private root, each named for its kind and a
/// fresh UUID. A snapshot is referenced by a committed row; the others live only
/// as long as the turn or execution that created them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Managed {
    Turn,
    Snapshot,
    Inputs,
}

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
    #[error("delivery_directory_capacity")]
    DirectoryCapacity,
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

/// A directory created under the private root; dropping it removes it unless persisted.
#[derive(Debug)]
pub(super) struct DirGuard {
    root: PathBuf,
    path: PathBuf,
    id: String,
    managed: Managed,
    live: bool,
}

impl DirGuard {
    pub(super) fn create(root: &Path, managed: Managed) -> Result<Self, StoreError> {
        super::store::check_root(root)?;
        // A fresh random ID with an exclusive create: an existing path is never adopted.
        let id = Uuid::new_v4().to_string();
        let path = root.join(managed_name(&id, managed)?);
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
            managed,
            live: true,
        })
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// No directory handle is held: the path is all a caller keeps.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Called only after the reference has committed.
    pub(super) fn persist(mut self) {
        self.live = false;
    }
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        if self.live
            && let Err(error) = remove_registered(&self.root, &self.id, self.managed)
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

pub(super) fn review(attachments: &[Attachment]) -> Vec<ReviewAttachment> {
    attachments
        .iter()
        .map(|entry| ReviewAttachment {
            field: entry.field.clone(),
            name: entry.name.clone(),
            bytes: entry.bytes,
        })
        .collect()
}

/// Metadata pinned at admission; the previous directory remains private to the store.
pub(super) struct Previous {
    id: String,
    attachments: Vec<Attachment>,
    pub(super) review: Vec<ReviewAttachment>,
}

type Reused<'a> = BTreeMap<String, (&'a str, &'a Attachment)>;

impl Previous {
    pub(super) fn new(id: String, attachments: Vec<Attachment>) -> Result<Self, StoreError> {
        if attachments.len() > MAX_LOCAL_ATTACHMENTS {
            return Err(StoreError::Corrupt);
        }
        Ok(Self {
            id,
            review: review(&attachments),
            attachments,
        })
    }

    /// Resolve only an exact slot, never a path or a guessed filename. A file name
    /// cannot denote both a turn-local input and a preceding blob in the same result.
    fn resolve<'a>(
        &'a self,
        root: &mut serde_json::Map<String, serde_json::Value>,
    ) -> Result<Reused<'a>, FileError> {
        let mut reused = BTreeMap::new();
        let mut local = BTreeSet::new();
        let mut count = 0;
        let mut resolve = |item: &mut serde_json::Value| -> Result<(), FileError> {
            let Some(entry) = item.as_object_mut() else {
                return Ok(());
            };
            count += 1;
            if count > MAX_LOCAL_ATTACHMENTS {
                return Err(FileError::Delivery(DeliveryError::TooManyLocalAttachments));
            }
            if let Some(slot) = entry.get("previous") {
                let previous = self
                    .attachments
                    .iter()
                    .find(|attachment| Some(attachment.field.as_str()) == slot.as_str())
                    .filter(|_| entry.len() == 1)
                    .ok_or(FileError::InvalidSnapshot)?;
                reused.insert(previous.name.clone(), (self.id.as_str(), previous));
                entry.clear();
                entry.insert("file".into(), previous.name.clone().into());
            } else if let Some(name) = entry.get("file").and_then(|name| name.as_str()) {
                local.insert(name.to_owned());
            }
            Ok(())
        };
        if let Some(serde_json::Value::Object(fields)) = root.get_mut("fields") {
            for item in fields.values_mut() {
                resolve(item)?;
            }
        }
        if let Some(serde_json::Value::Array(files)) = root.get_mut("files") {
            for item in files {
                resolve(item)?;
            }
        }
        if local.iter().any(|name| reused.contains_key(name)) {
            return Err(FileError::InvalidSnapshot);
        }
        Ok(reused)
    }
}

struct Input {
    field: String,
    name: String,
    source: Source,
    expected_digest: Option<[u8; 32]>,
}

/// The files a manifest delivers, in attachment order: the field files by field
/// name, then its standalone files in its order. A standalone file is keyed by its
/// name and frozen once, never beside a field that already names it.
fn select(
    manifest: &Manifest,
    root: &Path,
    files: &File,
    reused: &Reused<'_>,
) -> Result<Vec<Input>, FileError> {
    let open = |field: String, name: &str| -> Result<Input, FileError> {
        let (source, expected_digest) = match reused.get(name) {
            Some((id, prior)) => (snapshot_source(root, id, prior)?, Some(prior.digest)),
            None => (Source::open(files, name)?, None),
        };
        Ok(Input {
            field,
            name: name.to_owned(),
            source,
            expected_digest,
        })
    };
    let mut sources = Vec::new();
    let mut named = BTreeSet::new();
    for (field, value) in manifest.delivery.fields().into_iter().flatten() {
        if let FieldValue::File(name) = value
            && named.insert(name.clone())
        {
            sources.push(open(field.clone(), name)?);
        }
    }
    for name in &manifest.files {
        if named.insert(name.clone()) {
            // File names and schema keys are independent namespaces. Keep the
            // real name for upload; only the internal snapshot slot must be unique.
            let mut slot = name.clone();
            while sources.iter().any(|entry| entry.field == slot) {
                slot.insert(0, '_');
            }
            sources.push(open(slot, name)?);
        }
    }
    Ok(sources)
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
        let dir = DirGuard::create(root, Managed::Turn)?;
        let turn = cap::open_ambient_dir(&dir.path, cap_std::ambient_authority())
            .map_err(FileError::from)?;
        fs::create_dir(dir.path.join(FILES)).map_err(FileError::from)?;
        let files = directory(&turn, FILES.as_ref())?;
        Ok(Self { turn, files, dir })
    }

    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn files_path(&self) -> PathBuf {
        self.path().join(FILES)
    }

    pub(super) fn check_anchors(&self, root: &Path) -> Result<(), FileError> {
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

    pub(super) fn changes_pending(&self, root: &Path) -> Result<bool, FileError> {
        self.check_anchors(root)?;
        match cap::stat(
            &self.turn,
            CHANGES_PENDING.as_ref(),
            cap::FollowSymlinks::No,
        ) {
            Ok(meta) => Ok(meta.is_file()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn freeze(
        &self,
        root: &Path,
        schema: &OutputSchema,
        rules: &NodeRules,
        shared: Option<&OutputDir>,
        previous: Option<&Previous>,
    ) -> Result<Option<Frozen>, StoreError> {
        // Result authority is always turn-local. Resolve every listed file in
        // exactly one pinned directory, never by falling back to a second path.
        self.check_anchors(root)?;
        // Only the first no-follow lookup attests absence; a later NotFound is an error.
        let meta = match cap::stat(&self.turn, RESULT.as_ref(), cap::FollowSymlinks::No) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.check_anchors(root)?;
                return Ok(None);
            }
            Err(error) => return Err(StoreError::ResultFile(error.into())),
        };
        let mut candidate =
            Source::open_observed(&self.turn, RESULT, meta).map_err(StoreError::ResultFile)?;
        if candidate.stamp.bytes > MAX_DELIVERY_BYTES as u64 {
            return Err(FileError::Delivery(DeliveryError::TooLarge).into());
        }
        let mut result = Vec::with_capacity(candidate.stamp.bytes as usize);
        let mut buffer = vec![0; BUFFER_BYTES];
        let result_digest = candidate
            .stream(&mut result, &mut buffer)
            .map_err(StoreError::ResultFile)?;
        let mut document = decode_v1(&result).map_err(FileError::Delivery)?;
        let reused = match previous {
            Some(prior) => prior.resolve(&mut document)?,
            None => BTreeMap::new(),
        };
        let normalized =
            normalize_output(&mut document, schema, rules).map_err(FileError::Delivery)?;
        if normalized || !reused.is_empty() {
            // Freeze the submitted shape, but verify the Agent's original bytes below.
            result = super::store::encode(&document)?;
            if result.len() > MAX_DELIVERY_BYTES {
                return Err(FileError::Delivery(DeliveryError::TooLarge).into());
            }
        }
        let manifest = parse_v1(document, true).map_err(FileError::Delivery)?;
        rules
            .validate_manifest(schema, &manifest)
            .map_err(FileError::from)?;
        if let Some(shared) = shared {
            shared.check_anchors(root)?;
        }
        let files = &shared.unwrap_or(self).files;
        let mut sources = select(&manifest, root, files, &reused)?;
        let frozen = Frozen::from_inputs(root, result, &mut sources, &mut buffer)?;
        for (input, attachment) in sources.iter_mut().zip(&frozen.attachments) {
            if input.expected_digest.is_none() {
                input
                    .source
                    .verify(files, &input.name, attachment.digest, &mut buffer)?;
            }
        }
        candidate
            .verify(&self.turn, RESULT, result_digest, &mut buffer)
            .map_err(StoreError::ResultFile)?;
        self.check_anchors(root)?;
        if let Some(shared) = shared {
            shared.check_anchors(root)?;
        }
        Ok(Some(frozen))
    }
}

impl Frozen {
    // All inputs are pinned before any byte is streamed into the candidate.
    fn from_inputs(
        root: &Path,
        result: Vec<u8>,
        sources: &mut [Input],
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
        let mut attachments = Vec::with_capacity(sources.len());
        // A zero-byte file still needs a blob and a registered directory.
        let dir = if sources.is_empty() {
            None
        } else {
            let dir = DirGuard::create(root, Managed::Snapshot)?;
            for input in sources {
                let mut dest = File::create_new(dir.path.join(blob_name(&input.field)))?;
                let digest = input.source.stream(&mut dest, buffer)?;
                if input
                    .expected_digest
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
                File::open(&dir.path)?.sync_all()?;
                File::open(root)?.sync_all()?;
            }
            Some(dir)
        };
        Ok(Frozen {
            result,
            attachments,
            dir,
        })
    }
}

pub(super) fn managed_name(id: &str, managed: Managed) -> Result<String, FileError> {
    let uuid = Uuid::try_parse(id).map_err(|_| FileError::InvalidSnapshot)?;
    if uuid.get_version_num() != 4
        || uuid.get_variant() != Variant::RFC4122
        || uuid.to_string() != id
    {
        return Err(FileError::InvalidSnapshot);
    }
    let prefix = match managed {
        Managed::Turn => "turn-",
        Managed::Snapshot => "snapshot-",
        Managed::Inputs => "inputs-",
    };
    Ok(format!("{prefix}{id}"))
}

/// Remove one managed directory without following a link; the caller ensures no draft
/// references it. Never use path-based recursive deletion on provider-controlled paths.
pub(super) fn remove_registered(root: &Path, id: &str, managed: Managed) -> Result<(), FileError> {
    let name = managed_name(id, managed)?;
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
    let dir = directory(&parent, managed_name(id, Managed::Snapshot)?.as_ref())?;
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
