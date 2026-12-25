//! Shared directory locks and recoverable, capability-relative bundle transactions.
use crate::config::SKILL_FILE_NAME;
use anyhow::{Context, Result, ensure};
use camino::Utf8Path;
use cap_std::fs::{Dir, OpenOptions};
use parking_lot::{RwLock, RwLockWriteGuard};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::Path,
    time::Instant,
};

static LOCKS: [RwLock<()>; 32] = [const { RwLock::new(()) }; 32];
fn stripe(key: &str) -> usize {
    let mut h = DefaultHasher::new();
    key.to_uppercase().hash(&mut h);
    h.finish() as usize % LOCKS.len()
}
pub(super) fn bundle_lock(key: &str) -> &'static RwLock<()> {
    &LOCKS[stripe(key)]
}
pub(super) fn write_keys(first: &str, second: Option<&str>) -> Vec<RwLockWriteGuard<'static, ()>> {
    let mut ids = vec![stripe(first)];
    if let Some(second) = second {
        ids.push(stripe(second));
    }
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter().map(|i| LOCKS[i].write()).collect()
}
pub(super) fn check_deadline(d: Option<Instant>) -> Result<()> {
    ensure!(
        d.is_none_or(|d| Instant::now() < d),
        "skill write deadline expired"
    );
    Ok(())
}
pub(super) fn write_before(key: &str, d: Option<Instant>) -> Result<RwLockWriteGuard<'static, ()>> {
    check_deadline(d)?;
    let lock = bundle_lock(key);
    match d {
        Some(d) => lock
            .try_write_until(d)
            .context("skill write deadline expired"),
        None => Ok(lock.write()),
    }
}
pub(super) fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    optional(fs::symlink_metadata(path))
}
pub(super) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
pub(super) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}
pub(crate) fn plain_dir(base: &Dir, name: &Path) -> io::Result<Dir> {
    let file = cap_primitives::fs::open_dir_nofollow(&base.try_clone()?.into_std_file(), name)?;
    let m = file.metadata()?;
    if !m.is_dir() || is_link(&m) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "not a plain directory",
        ));
    }
    Ok(Dir::from_std_file(file))
}
pub(crate) fn child(base: &Dir, name: &str, create: bool) -> io::Result<Option<Dir>> {
    if create {
        match base.create_dir(name) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    optional(plain_dir(base, name.as_ref()))
}
const OWNER: &[u8] = b"Gold Band owned skill transactions v1\n";
const OWNER_FILE: &str = "owner-v1";
pub(super) const OLD: &str = "previous";
pub(super) const NEXT: &str = "next";
pub(super) const REMOVED: &str = "removed";
// Unlike ordinary rename, these primitives cannot replace even an empty destination directory.
// Both names are library-generated single components under the same bound parent.
#[cfg(windows)]
pub(crate) fn publish_space(parent: &Dir, stage: &str, dest: &str) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    // cap-std opens this directory without FILE_SHARE_DELETE, pinning its path during MoveFileW.
    let base = winx::file::get_file_path(&parent.try_clone()?.into_std_file())?;
    let wide = |name: &str| {
        base.join(name)
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (src, dst) = (wide(stage), wide(dest));
    // SAFETY: both nul-terminated UTF-16 buffers remain alive throughout the call.
    if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(src.as_ptr(), dst.as_ptr()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
pub(crate) fn publish_space(parent: &Dir, stage: &str, dest: &str) -> io::Result<()> {
    rustix::fs::renameat_with(
        parent,
        stage,
        parent,
        dest,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    Ok(())
}
#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
pub(crate) fn publish_space(_: &Dir, _: &str, _: &str) -> io::Result<()> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "atomic no-replace directory rename unavailable",
    ))
}

/// Only the user's home (or the project root for the legacy project scope) is ambient. Keep
/// `.gold-band` and `skills` bound for the whole operation, including both renames and cleanup.
pub(super) struct Library {
    pub skills: Dir,
    app: Dir,
    space_name: String,
}
impl Library {
    pub fn open(root: &Utf8Path, create: bool) -> Result<Option<Self>> {
        ensure!(root.is_absolute(), "missing absolute skill library");
        let app = root.parent().context("missing application directory")?;
        let base = app.parent().context("missing trusted skill home")?;
        let Some(home) = optional(Dir::open_ambient_dir(base, cap_std::ambient_authority()))?
        else {
            return Ok(None);
        };
        let Some(app) = child(
            &home,
            app.file_name().context("invalid application directory")?,
            create,
        )?
        else {
            return Ok(None);
        };
        let name = root.file_name().context("invalid skill library")?;
        let Some(skills) = child(&app, name, create)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            skills,
            app,
            space_name: format!(".{name}-gold-band-transactions-v1"),
        }))
    }
    pub fn space(&self, create: bool) -> Result<Option<Dir>> {
        self.space_with(create, |space| {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            let mut marker = space.open_with(OWNER_FILE, &opts)?;
            marker.write_all(OWNER)?;
            marker.sync_all()
        })
    }
    fn space_with(
        &self,
        create: bool,
        mark: impl FnOnce(&Dir) -> io::Result<()>,
    ) -> Result<Option<Dir>> {
        let space = match optional(plain_dir(&self.app, self.space_name.as_ref()))? {
            Some(existing) => existing,
            None if !create => return Ok(None),
            None => {
                let name = format!(".skill-tx-init-{}", uuid::Uuid::new_v4());
                self.app.create_dir(&name)?;
                let stage = plain_dir(&self.app, name.as_ref())?;
                // On failure leave the unpublished stage isolated: its pathname is not proof
                // we own what currently occupies it. Never unlink a marker by reopening it.
                mark(&stage)?;
                drop(stage); // Windows pins an open directory against rename.
                if let Err(e) = publish_space(&self.app, &name, &self.space_name) {
                    // Another process may have won the race. Open and verify its marker below;
                    // never initialize, replace or delete anything at the winning name.
                    optional(plain_dir(&self.app, self.space_name.as_ref()))?.ok_or(e)?
                } else {
                    plain_dir(&self.app, self.space_name.as_ref())?
                }
            }
        };
        // Never adopt an existing unknown directory just because its name matches ours.
        let marker = space.symlink_metadata(OWNER_FILE)?;
        ensure!(
            marker.is_file() && marker.len() == OWNER.len() as u64,
            "unknown skill transaction space"
        );
        let bytes = super::runtime::read_bytes(&space, OWNER_FILE.as_ref(), OWNER.len())?;
        ensure!(bytes == OWNER, "unknown skill transaction space");
        // Metadata and arbitrary user keys live in disjoint namespaces.
        Ok(child(&space, "items", create)?)
    }
    pub fn transaction(&self, key: &str, create: bool) -> Result<Option<Dir>> {
        let Some(space) = self.space(create)? else {
            return Ok(None);
        };
        Ok(child(&space, key, create)?)
    }
    pub fn exists(&self, key: &str) -> Result<bool> {
        Ok(optional(self.skills.symlink_metadata(key))?.is_some())
    }
    pub fn exact_key(&self, key: &str) -> Result<()> {
        let folded = key.to_uppercase();
        for entry in self.skills.entries()? {
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string() {
                ensure!(
                    name == key || name.to_uppercase() != folded,
                    "ambiguous skill key: {key}"
                );
            }
        }
        Ok(())
    }
    /// A missing target plus a previous copy is the interrupted gap between the renames. Reads
    /// and skips only restore that sole copy: they do not depend on post-commit garbage collection.
    pub fn recover(&self, key: &str) -> Result<bool> {
        if self.exists(key)? {
            return Ok(false);
        }
        if let Some(tx) = self.transaction(key, false)?
            && optional(tx.symlink_metadata(OLD))?.is_some()
        {
            drop(plain_dir(&tx, OLD.as_ref())?);
            tx.rename(OLD, &self.skills, key)?;
            return Ok(true);
        }
        Ok(false)
    }
    pub fn forget_empty(&self, key: &str) {
        if let Ok(Some(space)) = self.space(false) {
            let _ = space.remove_dir(key);
        }
    }
    pub fn replace<'a, G>(
        &self,
        key: &str,
        content: &'a str,
        files: impl Iterator<Item = (&'a str, &'a [u8])>,
        overwrite: bool,
        deadline: Option<Instant>,
        authorize: impl FnOnce() -> Result<G>,
        after_swap: impl FnOnce() -> Result<()>,
        after_rollback: impl FnOnce(),
    ) -> Result<()> {
        let tx = self
            .transaction(key, true)?
            .context("missing skill transaction")?;
        ensure!(
            optional(tx.symlink_metadata(REMOVED))?.is_none(),
            "pending skill uninstall"
        );
        for name in [NEXT, OLD] {
            if optional(tx.symlink_metadata(name))?.is_some() {
                purge_dir(&tx, name)?;
            }
        }
        tx.create_dir(NEXT)?;
        let result = (|| -> Result<()> {
            {
                let staged = plain_dir(&tx, NEXT.as_ref())?;
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                for (path, bytes) in
                    files.chain(std::iter::once((SKILL_FILE_NAME, content.as_bytes())))
                {
                    let path = Path::new(path);
                    if let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        staged.create_dir_all(p)?;
                    }
                    staged.open_with(path, &opts)?.write_all(bytes)?;
                }
            }
            // Staging and key-lock waits are outside the account lock. Keep the permit
            // through both renames (and any rollback), not just the permission check.
            let authority = authorize()?;
            check_deadline(deadline)?;
            if overwrite {
                self.skills.rename(key, &tx, OLD)?;
            }
            if let Err(e) = tx.rename(NEXT, &self.skills, key) {
                if overwrite {
                    tx.rename(OLD, &self.skills, key)
                        .context("restore previous skill")?;
                }
                return Err(e.into());
            }
            if let Err(e) = after_swap() {
                self.skills.rename(key, &tx, NEXT)?;
                if overwrite {
                    tx.rename(OLD, &self.skills, key)?;
                }
                after_rollback();
                return Err(e);
            }
            drop(authority);
            if overwrite {
                let _ = purge_dir(&tx, OLD);
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = purge_dir(&tx, NEXT);
        }
        drop(tx);
        self.forget_empty(key);
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr53_transaction_space_publication_never_replaces_racing_empty_directory() {
        let root = tempfile::tempdir().unwrap();
        let skills = root.path().join("app/skills");
        let lib = Library::open(Utf8Path::from_path(&skills).unwrap(), true)
            .unwrap()
            .unwrap();
        let result = lib.space_with(true, |dir| {
            dir.write(OWNER_FILE, OWNER)?;
            lib.app
                .create_dir(&lib.space_name)
                .expect("final name occupied before marker was ready");
            Ok(())
        });
        assert!(result.is_err());
        let unknown = plain_dir(&lib.app, lib.space_name.as_ref()).unwrap();
        assert_eq!(unknown.entries().unwrap().count(), 0);
        assert!(lib.space(true).is_err());
    }

    #[test]
    fn pr53_marker_creation_conflict_never_unlinks_an_unknown_marker() {
        let root = tempfile::tempdir().unwrap();
        let skills = root.path().join("app/skills");
        let lib = Library::open(Utf8Path::from_path(&skills).unwrap(), true)
            .unwrap()
            .unwrap();
        let result = lib.space_with(true, |dir| {
            dir.write(OWNER_FILE, b"unrelated marker")?;
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            dir.open_with(OWNER_FILE, &opts).map(|_| ())
        });
        assert!(result.is_err());
        let retained = lib.app.entries().unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".skill-tx-init-")
                && entry
                    .open_dir()
                    .and_then(|dir| dir.read(OWNER_FILE))
                    .is_ok_and(|bytes| bytes == b"unrelated marker")
        });
        assert!(
            retained,
            "an unknown marker was deleted after create_new failed"
        );
        assert!(lib.space(true).unwrap().is_some());
    }

    #[test]
    fn pr53_interrupted_transaction_space_marker_never_becomes_visible() {
        let root = tempfile::tempdir().unwrap();
        let skills = root.path().join("app/skills");
        let lib = Library::open(Utf8Path::from_path(&skills).unwrap(), true)
            .unwrap()
            .unwrap();
        let result = lib.space_with(true, |dir| {
            dir.write(OWNER_FILE, &OWNER[..2])?;
            Err(io::Error::other("interrupted marker write"))
        });
        assert_eq!(
            result.err().unwrap().to_string(),
            "interrupted marker write"
        );
        assert!(
            optional(lib.app.symlink_metadata(&lib.space_name))
                .unwrap()
                .is_none(),
            "partial marker published under final name"
        );
        assert!(lib.space(true).unwrap().is_some());
    }
}

/// Call only after recovery, before making the authoritative key disappear. A leftover rollback
/// copy would otherwise be indistinguishable from an interrupted install on the next read.
pub(super) fn discard_previous(tx: &Dir) -> Result<()> {
    if optional(tx.symlink_metadata(OLD))?.is_some() {
        purge_dir(tx, OLD)?;
    }
    Ok(())
}

pub(super) fn purge_dir(parent: &Dir, name: &str) -> Result<()> {
    drop(plain_dir(parent, name.as_ref())?);
    parent.remove_dir_all(name)?;
    Ok(())
}
