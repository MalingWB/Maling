//! The input files of one execution: what the upstream nodes delivered and what
//! the Issue attaches, downloaded before the Agent starts. They are streamed
//! into a fresh private directory that goes away with the execution.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::{DeliveryStore, DeliveryTask, StoreError, files};
use crate::multica_delivery::{
    MAX_INPUT_FILE_BYTES, MAX_INPUT_FILES, MAX_INPUT_TOTAL_BYTES, safe_file_name,
};

/// Why an execution could not get its inputs. One code for every caller; the
/// reason names which step failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("multica.inputs-unavailable")]
pub enum InputsError {
    /// The claim carried no input list at all, so "none" cannot be told from "not loaded".
    NotLoaded,
    /// An input could not be read or written.
    Unavailable,
    /// A file, the file count or the total exceeds its limit.
    TooLarge,
    /// A name that is not one portable filename.
    UnsafeName,
}

impl InputsError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotLoaded => "not_loaded",
            Self::Unavailable => "unavailable",
            Self::TooLarge => "too_large",
            Self::UnsafeName => "unsafe_name",
        }
    }
}

/// One execution's input directory under the private root. Dropping it removes
/// it; startup maintenance removes what a crash leaves. No directory handle is
/// held, so the Agent may read it while the execution runs.
#[derive(Debug)]
pub struct InputDir {
    dir: files::DirGuard,
    files: AtomicUsize,
    bytes: AtomicU64,
}

impl DeliveryStore {
    /// A fresh, empty input directory for this task's execution.
    pub fn begin_inputs(&self, task: &DeliveryTask) -> Result<InputDir, StoreError> {
        task.validate()?;
        Ok(InputDir {
            dir: files::DirGuard::create(&self.root, files::Managed::Inputs)?,
            files: AtomicUsize::new(0),
            bytes: AtomicU64::new(0),
        })
    }
}

impl InputDir {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Stream one input under its own name. The file is created once and never
    /// replaced; a size the server named is checked once the stream ends.
    pub fn write(
        &self,
        name: &str,
        expected: Option<u64>,
        reader: &mut dyn Read,
    ) -> Result<(), InputsError> {
        if !safe_file_name(name) {
            return Err(InputsError::UnsafeName);
        }
        if self.files.fetch_add(1, Ordering::Relaxed) >= MAX_INPUT_FILES {
            return Err(InputsError::TooLarge);
        }
        let mut file = File::create_new(self.path().join(name)).map_err(unavailable)?;
        let mut buffer = vec![0; files::BUFFER_BYTES];
        let mut written = 0u64;
        loop {
            let read = reader.read(&mut buffer).map_err(unavailable)?;
            if read == 0 {
                break;
            }
            written += read as u64;
            if written > MAX_INPUT_FILE_BYTES || expected.is_some_and(|bytes| written > bytes) {
                return Err(InputsError::TooLarge);
            }
            self.bytes
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(read as u64)
                        .filter(|used| *used <= MAX_INPUT_TOTAL_BYTES)
                })
                .map_err(|_| InputsError::TooLarge)?;
            file.write_all(&buffer[..read]).map_err(unavailable)?;
        }
        // A short stream is an incomplete download, never a smaller file to run with.
        match expected {
            Some(bytes) if written < bytes => Err(InputsError::Unavailable),
            _ => Ok(()),
        }
    }
}

fn unavailable(_: io::Error) -> InputsError {
    InputsError::Unavailable
}
