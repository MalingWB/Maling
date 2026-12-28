use std::path::Path;
pub fn create_file_symlink_fixture(target: &Path, link: &Path) -> bool {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD},
            Storage::FileSystem::{CreateSymbolicLinkW, SYMBOLIC_LINK_FLAGS},
        },
        core::HSTRING,
    };

    assert!(target.is_file());
    assert!(link.parent().unwrap().is_dir());
    let error = match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => return true,
        Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
            // Some hosts report FILE_NOT_FOUND for the developer-mode flag even
            // with valid paths. Try the ordinary file-link mode on the same paths.
            let link = HSTRING::from(link);
            let target = HSTRING::from(target);
            // SAFETY: both path buffers are NUL-terminated and live through the call.
            if unsafe { CreateSymbolicLinkW(&link, &target, SYMBOLIC_LINK_FLAGS::default()) } {
                return true;
            }
            std::io::Error::last_os_error()
        }
        Err(error) => error,
    };
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_PRIVILEGE_NOT_HELD.0 as i32),
        "creating file symlink {} -> {}: {error}",
        link.display(),
        target.display()
    );
    eprintln!("file symlink fixture skipped: {error}");
    false
}
