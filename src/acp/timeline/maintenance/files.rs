//! All paths are derived locally. Copying a file never substitutes one file's
//! identity for another's, even when the bytes are identical.
use super::*;
use crate::acp::ownership::regular_file_id;
use std::fs::OpenOptions;
use tempfile::NamedTempFile;

pub(super) const BLOCK: usize = 64 * 1024;
const STAGE_PREFIX: &str = ".acp-stage-";

fn temporary(dir: &Utf8Path) -> Result<NamedTempFile> {
    Ok(tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempfile_in(dir)?)
}

// Only a new explicit confirmation can collect abandoned, uncommitted
// preparation files, and only in this original digest's private directory.
pub(super) fn clean_stages(dir: &Utf8Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(STAGE_PREFIX)
            || name
                .strip_suffix(".candidate.json")
                .is_some_and(valid_digest)
        {
            let path = dir.join(name);
            required(&path)?;
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Content {
    pub len: u64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Source {
    pub identity: String,
    pub bytes: Content,
}

pub(super) fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub(super) fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn directories(root: &Utf8Path, path: &Utf8Path, create: bool) -> Result<bool> {
    let mut parent = root.to_owned();
    for part in path
        .strip_prefix(root)
        .map_err(|_| MaintenanceError::InvalidScope)?
        .components()
    {
        ensure!(
            matches!(part, camino::Utf8Component::Normal(_)),
            MaintenanceError::InvalidScope
        );
        parent.push(part.as_str());
        if create {
            let builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            if let Err(error) = builder.create(&parent)
                && error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        let metadata = match std::fs::symlink_metadata(&parent) {
            Ok(meta) => meta,
            Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_dir() && !metadata.is_symlink(),
            MaintenanceError::InvalidScope
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            ensure!(
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                MaintenanceError::InvalidScope
            );
        }
    }
    Ok(true)
}

pub(super) fn optional(path: &Utf8Path) -> Result<Option<(File, String)>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    match options.open(path) {
        Ok(file) => {
            let identity = regular_file_id(&file).context(MaintenanceError::InvalidScope)?;
            Ok(Some((file, identity)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(anyhow::Error::from(err).context(MaintenanceError::IoFailed)),
    }
}

pub(super) fn required(path: &Utf8Path) -> Result<(File, String)> {
    optional(path)?.ok_or_else(|| MaintenanceError::InvalidEvidence.into())
}

pub(super) fn fingerprint(path: &Utf8Path) -> Result<Option<Source>> {
    let Some((mut file, identity)) = optional(path)? else {
        return Ok(None);
    };
    let mut hash = blake3::Hasher::new();
    let len = std::io::copy(&mut file, &mut hash)?;
    Ok(Some(Source {
        identity,
        bytes: Content {
            len,
            digest: hash.finalize().to_hex().to_string(),
        },
    }))
}

pub(super) fn verify(path: &Utf8Path, expected: &Content) -> Result<()> {
    ensure!(
        fingerprint(path)?.is_some_and(|source| source.bytes == *expected),
        MaintenanceError::InvalidEvidence
    );
    Ok(())
}

/// Only publish a new backup once its data is durable. A previous attempt can
/// supply a backup, but never replace it. Verify the persisted handle anew.
pub(super) fn backup(source: &Utf8Path, dest: &Utf8Path, expected: &Source) -> Result<()> {
    if optional(dest)?.is_none() {
        let (mut input, identity) = required(source)?;
        ensure!(
            identity == expected.identity,
            MaintenanceError::RecheckRequired
        );
        let mut temp = temporary(dest.parent().ok_or(MaintenanceError::InvalidScope)?)?;
        fault!(BackupWrite);
        let len = std::io::copy(&mut input, temp.as_file_mut())?;
        ensure!(len == expected.bytes.len, MaintenanceError::RecheckRequired);
        fault!(BackupSync);
        temp.as_file().sync_all()?;
        verify(utf8_temp(&temp)?, &expected.bytes)?;
        temp.persist_noclobber(dest).map_err(|error| error.error)?;
        sync_parent(dest)?;
    }
    verify(dest, &expected.bytes)
}

pub(super) fn utf8_temp(temp: &NamedTempFile) -> Result<&Utf8Path> {
    Utf8Path::from_path(temp.path()).ok_or_else(|| MaintenanceError::InvalidScope.into())
}

pub(super) fn candidate(
    backup: &Utf8Path,
    parent: &Utf8Path,
    bytes: &Content,
) -> Result<NamedTempFile> {
    let (input, _) = required(backup)?;
    let mut temp = temporary(parent)?;
    let len = std::io::copy(&mut input.take(bytes.len), temp.as_file_mut())?;
    ensure!(len == bytes.len, MaintenanceError::InvalidEvidence);
    fault!(CandidateSync);
    temp.as_file().sync_all()?;
    verify(utf8_temp(&temp)?, bytes)?;
    Ok(temp)
}

pub(super) fn sync_parent(path: &Utf8Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path.parent().ok_or(MaintenanceError::InvalidScope)?)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
