use std::fs;
use std::path::Path;

use tracing::{debug, warn};

use crate::process::background_command;

pub fn create_link(src: &Path, dst: &Path) {
    #[cfg(unix)]
    {
        match std::os::unix::fs::symlink(src, dst) {
            Ok(()) => debug!("created symlink: {:?} -> {:?}", dst, src),
            Err(error) => warn!("failed to create symlink {:?} -> {:?}: {error}", dst, src),
        }
    }

    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(src, dst) {
            Ok(()) => {
                debug!("created symlink: {:?} -> {:?}", dst, src);
                return;
            }
            Err(error) => debug!("symlink_dir failed (will try junction): {error}"),
        }

        // mklink interprets forward slashes as switches even inside an absolute Rust path.
        let dst: std::path::PathBuf = dst.components().collect();
        let src: std::path::PathBuf = src.components().collect();
        let output = background_command("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dst.as_os_str())
            .arg(src.as_os_str())
            .output();

        match output {
            Ok(result) if result.status.success() => {
                debug!("created junction: {:?} -> {:?}", dst, src);
            }
            Ok(result) => {
                let stderr = String::from_utf8_lossy(&result.stderr);
                warn!(
                    "failed to create link {:?} -> {:?}: {}. Try enabling Developer Mode or run as Administrator.",
                    dst,
                    src,
                    stderr.trim()
                );
            }
            Err(error) => warn!("failed to create link {:?} -> {:?}: {error}", dst, src),
        }
    }
}

pub fn remove_link_if_points_to(link_path: &Path, expected_src: &Path) {
    if let Err(error) = remove_direct_link(link_path, expected_src) {
        debug!(%error, "skill link cleanup failed");
    }
}

/// Compare the named directory entry, not the final referent: distinct links may ultimately
/// lead to the same foreign directory. This also removes managed links to a missing skill.
pub(super) fn remove_direct_link(link: &Path, expected: &Path) -> std::io::Result<bool> {
    let Some(meta) = super::bundle_fs::metadata(link)? else {
        return Ok(false);
    };
    if !super::bundle_fs::is_link(&meta) {
        return Ok(false);
    }
    let target = link
        .parent()
        .unwrap_or(Path::new(""))
        .join(fs::read_link(link)?);
    fn entry_identity(path: &Path) -> Option<std::path::PathBuf> {
        let parent = path.parent()?;
        Some(
            dunce::canonicalize(parent)
                .unwrap_or_else(|_| parent.to_owned())
                .join(path.file_name()?),
        )
    }
    if entry_identity(&target).is_none_or(|target| Some(target) != entry_identity(expected)) {
        return Ok(false);
    }
    unlink(link, &meta)?;
    Ok(true)
}

pub(super) fn unlink(path: &Path, _meta: &fs::Metadata) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if _meta.file_attributes() & 0x10 != 0 {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

pub(super) fn cap_reparse(meta: &cap_std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}
pub(super) fn is_directory_link(
    dir: &cap_std::fs::Dir,
    key: &str,
    m: &cap_std::fs::Metadata,
    _parent: &Path,
) -> std::io::Result<bool> {
    if !cap_reparse(m) {
        return Ok(false);
    }
    let Ok(_target) = dir.read_link_contents(key) else {
        return Ok(false);
    }; // excludes unknown reparse tags
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        Ok(m.file_attributes() & 0x10 != 0)
    }
    #[cfg(not(windows))]
    {
        Ok(fs::metadata(_parent.join(_target)).is_ok_and(|m| m.is_dir()))
    }
}
pub(super) fn unlink_detached_dir_link(
    dir: &cap_std::fs::Dir,
    key: &str,
    m: &cap_std::fs::Metadata,
) -> std::io::Result<()> {
    if !cap_reparse(m) {
        return Err(std::io::Error::other("not a directory link"));
    }
    dir.read_link_contents(key)?;
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        if m.file_attributes() & 0x10 == 0 {
            return Err(std::io::Error::other("not a directory link"));
        }
        dir.remove_dir(key)
    }
    #[cfg(not(windows))]
    {
        dir.remove_file(key)
    }
}
/// Bind the configured Agent directory without following any intermediate link. Once bound,
/// a redirected parent cannot make the deletion operate on another tree.
pub(super) fn bind_managed_link_candidate(
    agent_dir: &Path,
    key: &str,
) -> anyhow::Result<Option<cap_std::fs::Dir>> {
    use cap_std::fs::Dir;
    use std::path::Component;
    anyhow::ensure!(agent_dir.is_absolute(), "invalid Agent skills root");
    let mut path = std::path::PathBuf::new();
    let mut components = agent_dir.components().peekable();
    while matches!(
        components.peek(),
        Some(Component::Prefix(_) | Component::RootDir)
    ) {
        path.push(components.next().unwrap());
    }
    let mut dir = Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
    for component in components {
        let Component::Normal(name) = component else {
            return Ok(None);
        };
        let Some(m) = super::bundle_fs::optional(dir.symlink_metadata(name))? else {
            return Ok(None);
        };
        if !m.is_dir() || cap_reparse(&m) {
            return Ok(None);
        }
        dir = super::bundle_fs::plain_dir(&dir, name.as_ref())?;
    }
    Ok(super::bundle_fs::optional(dir.symlink_metadata(key))?
        .filter(cap_reparse)
        .map(|_| dir))
}

pub(super) fn remove_bound_managed_link(
    dir: &cap_std::fs::Dir,
    agent_dir: &Path,
    key: &str,
    owned: &Path,
) -> anyhow::Result<bool> {
    let Some(m) = super::bundle_fs::optional(dir.symlink_metadata(key))? else {
        return Ok(false);
    };
    if !cap_reparse(&m) {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        if m.file_attributes() & 0x10 == 0 {
            return Ok(false);
        }
    }
    let Ok(target) = dir.read_link_contents(key) else {
        return Ok(false);
    };
    let target = agent_dir.join(target);
    let Some(target_key) = target.file_name().and_then(|s| s.to_str()) else {
        return Ok(false);
    };
    #[cfg(windows)]
    let name_matches = target_key.to_uppercase() == key.to_uppercase();
    #[cfg(not(windows))]
    let name_matches = target_key == key;
    if !name_matches {
        return Ok(false);
    }
    let Some(parent) = target.parent() else {
        return Ok(false);
    };
    let parent =
        dunce::canonicalize(parent).unwrap_or_else(|_| dunce::simplified(parent).to_owned());
    let expected =
        dunce::canonicalize(owned).unwrap_or_else(|_| dunce::simplified(owned).to_owned());
    if parent != expected {
        return Ok(false);
    }
    unlink_detached_dir_link(dir, key, &m)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn remove_link_if_points_to_only_removes_matching_link() {
        let tmp = std::env::temp_dir().join(format!("gb-symlink-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let src_dir = tmp.join("source-skill");
        let other_dir = tmp.join("other-skill");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        fs::write(src_dir.join("SKILL.md"), "content").unwrap();
        fs::write(other_dir.join("SKILL.md"), "content").unwrap();

        let matching_link = tmp.join("matching-link");
        let other_link = tmp.join("other-link");
        create_link(&src_dir, &matching_link);
        create_link(&other_dir, &other_link);

        remove_link_if_points_to(&matching_link, &src_dir);
        remove_link_if_points_to(&other_link, &src_dir);

        assert!(!matching_link.exists());
        assert!(other_link.exists() || other_link.read_link().is_ok());

        let _ = fs::remove_dir_all(&tmp);
    }
}
