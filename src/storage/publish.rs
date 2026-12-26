//! Atomic publication that never replaces an existing entry, even an empty directory.
use cap_std::fs::Dir;
use std::{ffi::OsStr, io, path::Path};

/// Move a completed, app-owned staging entry to its final name on the same filesystem.
/// The caller is responsible for resolving and authorizing both locations.
pub fn publish_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    fn parts(path: &Path) -> io::Result<(Dir, &OsStr)> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
        let name = path.file_name().ok_or_else(invalid)?;
        let parent = Dir::open_ambient_dir(
            path.parent().ok_or_else(invalid)?,
            cap_std::ambient_authority(),
        )?;
        Ok((parent, name))
    }
    let (from, stage) = parts(source)?;
    let (to, dest) = parts(destination)?;
    rename_at(&from, stage, &to, dest)
}

// Internal callers pass single components under bound parent directories.
#[cfg(windows)]
pub(crate) fn rename_at(from: &Dir, stage: &OsStr, to: &Dir, dest: &OsStr) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |parent: &Dir, name: &OsStr| -> io::Result<Vec<u16>> {
        let base = winx::file::get_file_path(&parent.try_clone()?.into_std_file())?;
        let mut path: Vec<_> = base.join(name).as_os_str().encode_wide().collect();
        if path.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        path.push(0);
        Ok(path)
    };
    let (src, dst) = (wide(from, stage)?, wide(to, dest)?);
    // SAFETY: the bound parents pin their paths; both nul-terminated buffers live throughout the call.
    if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(src.as_ptr(), dst.as_ptr()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
pub(crate) fn rename_at(from: &Dir, stage: &OsStr, to: &Dir, dest: &OsStr) -> io::Result<()> {
    rustix::fs::renameat_with(from, stage, to, dest, rustix::fs::RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
pub(crate) fn rename_at(_: &Dir, _: &OsStr, _: &Dir, _: &OsStr) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace rename unavailable",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_an_existing_empty_directory_without_consuming_the_staged_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let staged = tmp.path().join("staged");
        let dest = tmp.path().join("dest");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("payload"), b"kept").unwrap();
        std::fs::create_dir(&dest).unwrap();
        assert!(publish_noreplace(&staged, &dest).is_err());
        assert!(staged.join("payload").is_file());
        assert_eq!(std::fs::read_dir(dest).unwrap().count(), 0);
    }
}
