//! All branches in one physical attempt share a lifetime lock. Local workers
//! may take another reference to their executor's lock. Maintenance may never
//! borrow it, even from the same process. No directory enumeration or stale
//! lock deletion is involved.
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Weak};

use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use parking_lot::Mutex;

use super::timeline::maintenance::{self, LogKind, MaintenanceError};
use crate::runtime_error::{RuntimeErrorDomain, manual_runtime_error_info, runtime_error};

pub(crate) mod pending;

pub fn valid_component(id: &str) -> bool {
    Utf8Path::new(id).file_name() == Some(id)
        && !id.is_empty()
        && !id.ends_with(['.', ' '])
        && !id.contains(['/', '\\', ':', '\0'])
}

pub fn read_local<T: serde::de::DeserializeOwned>(root: &Utf8Path, path: &Utf8Path) -> Result<T> {
    let file = maintenance::open_evidence(root, path)?.ok_or(MaintenanceError::InvalidEvidence)?;
    Ok(serde_json::from_reader(std::io::BufReader::new(file))?)
}

/// Bind a maintenance record to the validated locator's physical directory
/// and task generation. The client never supplies this path.
pub fn scope_digest(
    project_id: &str,
    task_uuid: Option<&str>,
    attempt_dir: &Utf8Path,
    branch_id: &str,
) -> Result<String> {
    let dir = attempt_dir.canonicalize_utf8()?;
    let bytes = serde_json::to_vec(&(project_id, task_uuid, dir, branch_id))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn pending_bit(kind: LogKind) -> u8 {
    match kind {
        LogKind::Timeline => 1,
        LogKind::Raw => 2,
    }
}

const LOCK_NAME: &str = "acp.maintenance.lock";
const BUSY: &str = "acp.attempt-busy";
const UNVERIFIED: &str = "acp.attempt-owner-unverified";
const UNREACHABLE: &str = "acp.control-unavailable";

fn ownership_error(code: &'static str) -> anyhow::Error {
    runtime_error(manual_runtime_error_info(
        RuntimeErrorDomain::RuntimeIo,
        code,
        code,
        serde_json::json!({}),
    ))
}

pub(super) fn unverified() -> anyhow::Error {
    ownership_error(UNVERIFIED)
}

pub(super) fn control_unavailable() -> anyhow::Error {
    ownership_error(UNREACHABLE)
}

pub fn is_busy(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::runtime_error::RuntimeError>()
        .is_some_and(|e| e.info.code_str() == BUSY)
}

pub(super) fn busy() -> anyhow::Error {
    ownership_error(BUSY)
}

// Only slot lookup/removal holds the registry lock. The per-attempt mutex
// serializes concurrent local first opens, never provider calls or log I/O.
static SLOTS: LazyLock<Mutex<HashMap<Utf8PathBuf, Weak<Slot>>>> = LazyLock::new(Mutex::default);

struct Slot {
    dir: Utf8PathBuf,
    current: Mutex<Weak<HeldLock>>,
}

impl Slot {
    fn for_dir(dir: Utf8PathBuf) -> Arc<Self> {
        let mut slots = SLOTS.lock();
        if let Some(existing) = slots.get(&dir).and_then(Weak::upgrade) {
            return existing;
        }
        let slot = Arc::new(Self {
            dir,
            current: Mutex::default(),
        });
        slots.insert(slot.dir.clone(), Arc::downgrade(&slot));
        slot
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut slots = SLOTS.lock();
        if slots
            .get(&self.dir)
            .is_some_and(|slot| std::ptr::eq(slot.as_ptr(), self))
        {
            slots.remove(&self.dir);
        }
    }
}

struct HeldLock {
    // The last owner releases this descriptor's lock before it closes.
    _file: File,
    slot: Arc<Slot>,
    proof: String,
    maintenance: bool,
    pending: AtomicU8,
    // Local writers share the same physical attempt, including path aliases.
    // Queue reconciliation and replacement of its last admission must serialize.
    prompt_queue: std::sync::Mutex<()>,
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        // A forked child keeps a copy of this descriptor until exec. Closing
        // only our copy would leave the lock with that copy; LOCK_UN on the
        // shared open file description releases it for every copy at once.
        let _ = fs2::FileExt::unlock(&self._file);
    }
}

#[must_use]
pub struct AttemptLease(Option<Arc<HeldLock>>);

impl Drop for AttemptLease {
    fn drop(&mut self) {
        // Serialize last close with the next local open. Weak::upgrade can
        // fail as soon as the strong count hits zero, before File::drop.
        let held = self.0.take().expect("live attempt lease");
        let slot = held.slot.clone();
        let mask = {
            let _current = slot.current.lock();
            let mask = if Arc::strong_count(&held) == 1 {
                held.pending.load(Ordering::Relaxed)
            } else {
                0
            };
            drop(held);
            mask
        };
        if mask != 0 {
            pending::schedule(&slot.dir, mask);
        }
    }
}

impl AttemptLease {
    fn held(&self) -> &Arc<HeldLock> {
        self.0.as_ref().expect("live attempt lease")
    }

    pub fn try_write(attempt_dir: &Utf8Path) -> Result<Self> {
        Self::acquire(attempt_dir, false)
    }

    pub fn try_maintenance(attempt_dir: &Utf8Path) -> Result<Self> {
        Self::acquire(attempt_dir, true)
    }

    pub fn attempt_dir(&self) -> &Utf8Path {
        &self.held().slot.dir
    }

    pub(super) fn lock_prompt_queue(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.held().prompt_queue.lock().map_err(|_| unverified())
    }

    pub fn is_maintenance(&self) -> bool {
        self.held().maintenance
    }

    pub(super) fn share_writer(&self) -> Self {
        assert!(!self.is_maintenance());
        Self(Some(self.held().clone()))
    }

    /// Only rejected writes can request a follow-up. All local writers of
    /// this generation share these two bits until the last one has closed.
    pub(super) fn mark_pending(&self, kind: LogKind) {
        debug_assert!(!self.is_maintenance());
        self.held()
            .pending
            .fetch_or(pending_bit(kind), Ordering::Relaxed);
    }

    pub(super) fn proof(&self) -> &str {
        &self.held().proof
    }

    pub fn covers(&self, dir: &Utf8Path) -> bool {
        dir.canonicalize_utf8()
            .is_ok_and(|actual| actual == self.held().slot.dir)
    }

    fn acquire(dir: &Utf8Path, maintenance: bool) -> Result<Self> {
        let actual = match dir.canonicalize_utf8() {
            Ok(path) => path,
            Err(error) if !maintenance && error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dir).map_err(|_| unverified())?;
                dir.canonicalize_utf8().map_err(|_| unverified())?
            }
            Err(_) => return Err(unverified()),
        };
        let slot = Slot::for_dir(actual);
        let mut current = if maintenance {
            slot.current.try_lock().ok_or_else(busy)?
        } else {
            slot.current.lock()
        };
        if let Some(held) = current.upgrade() {
            return if maintenance || held.maintenance {
                Err(busy())
            } else {
                Ok(Self(Some(held)))
            };
        }
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            options
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let path = slot.dir.join(LOCK_NAME);
        let file = options.open(&path).map_err(|_| unverified())?;
        let proof = regular_file_id(&file)?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
            if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                busy()
            } else {
                unverified()
            }
        })?;
        let held = Arc::new(HeldLock {
            _file: file,
            slot: slot.clone(),
            maintenance,
            pending: AtomicU8::new(0),
            prompt_queue: std::sync::Mutex::new(()),
            proof,
        });
        *current = Arc::downgrade(&held);
        Ok(Self(Some(held)))
    }
}

#[cfg(windows)]
pub(super) fn regular_file_id(file: &File) -> Result<String> {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let info = winapi_util::file::information(file).map_err(|_| unverified())?;
    if !file.metadata().is_ok_and(|meta| meta.is_file())
        || info.file_attributes() & u64::from(FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || info.number_of_links() != 1
        || info.file_index() == 0
    {
        return Err(unverified());
    }
    Ok(format!(
        "v1-{:x}-{:x}",
        info.volume_serial_number(),
        info.file_index()
    ))
}

#[cfg(unix)]
pub(super) fn regular_file_id(file: &File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| unverified())?;
    if !meta.is_file() || meta.nlink() != 1 || meta.ino() == 0 {
        return Err(unverified());
    }
    Ok(format!(
        "v1-{:x}-{:x}-{:x}-{:x}",
        meta.dev(),
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec()
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    #[test]
    fn release_does_not_wait_for_inherited_descriptor_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(tmp.path())
            .unwrap()
            .canonicalize_utf8()
            .unwrap();
        let lease = AttemptLease::try_write(&dir).unwrap();
        // Model the fork -> exec window: another descriptor refers to the
        // same open file description and outlives the lease.
        let inherited =
            unsafe { libc::fcntl(lease.held()._file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        assert!(inherited >= 0);
        let inherited = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(inherited) };
        drop(lease);
        let again = AttemptLease::try_write(&dir);
        drop(inherited);
        again.expect("a released lease must not stay busy behind a descriptor copy");
    }
}
