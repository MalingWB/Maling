//! A one-shot change signal for a cached Skill root. There is no background
//! thread or event queue. A signaled or unavailable handle requires validation.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification,
    FindFirstChangeNotificationW,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

pub(super) struct DirectoryChange(isize);

impl DirectoryChange {
    pub(super) fn new(root: &Path) -> Option<Self> {
        let path: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
        let changes = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_ATTRIBUTES;
        // SAFETY: this canonical directory path is NUL terminated and lives through the call.
        let handle = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 1, changes) };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        Some(Self(handle as isize))
    }

    pub(super) fn unchanged(&self) -> bool {
        // SAFETY: the handle remains owned by the borrowed catalog. Never block or reset it.
        unsafe { WaitForSingleObject(self.0 as _, 0) == WAIT_TIMEOUT }
    }
}

impl Drop for DirectoryChange {
    fn drop(&mut self) {
        // SAFETY: the sole owner closes the handle with its matching Win32 API.
        unsafe {
            FindCloseChangeNotification(self.0 as _);
        }
    }
}
