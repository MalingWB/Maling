//! A host-created executable input with no writable public pathname.
use crate::workflow_dependency::DependencyError as E;
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{Seek, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::Command,
};

pub(super) fn inherit(command: &mut Command, bytes: &[u8]) -> Result<File> {
    #[cfg(target_os = "linux")]
    let mut file = File::from(
        rustix::fs::memfd_create(
            "workflow-entry",
            rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
        )
        .map_err(|_| E::Unavailable)?,
    );
    #[cfg(not(target_os = "linux"))]
    let mut file = tempfile::tempfile().map_err(|_| E::Unavailable)?;
    file.write_all(bytes)
        .and_then(|_| file.rewind())
        .map_err(|_| E::Unavailable)?;
    #[cfg(target_os = "linux")]
    rustix::fs::fcntl_add_seals(
        &file,
        rustix::fs::SealFlags::WRITE
            | rustix::fs::SealFlags::GROW
            | rustix::fs::SealFlags::SHRINK
            | rustix::fs::SealFlags::SEAL,
    )
    .map_err(|_| E::Unsupported)?;
    let fd = file.as_raw_fd();
    ensure!(fd >= 3, E::Unavailable);
    // SAFETY: only async-signal-safe fcntl runs between fork and exec. The
    // caller owns file until dispatch completes; other children retain CLOEXEC.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_is_anonymous_and_inherited_only_by_the_target() {
        let mut cmd = crate::process::background_command("/bin/sh");
        let mut file = inherit(&mut cmd, b"printf '%s' checked").unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(
            file.write_all(b"changed").unwrap_err().raw_os_error(),
            Some(libc::EPERM)
        );
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            std::os::unix::fs::MetadataExt::nlink(&file.metadata().unwrap()),
            0
        );
        // The parent never clears CLOEXEC, even while building another command.
        assert!(
            rustix::io::fcntl_getfd(&file)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        let output = cmd
            .arg(format!("/dev/fd/{}", file.as_raw_fd()))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"checked");
    }
}
