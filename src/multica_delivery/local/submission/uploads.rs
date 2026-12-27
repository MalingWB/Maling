//! Open and verify the frozen attachments of a draft, then stream each one at most once.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use uuid::Uuid;

use super::super::{DeliveryTask, FileError, StoreError, files, store};
use super::{Halt, Stop};

pub struct UploadRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub field: &'a str,
    pub name: &'a str,
    pub bytes: u64,
    pub reader: &'a mut (dyn Read + Send),
}

pub enum UploadReply {
    Confirmed(UploadConfirmation),
    Rejected,
    Unknown,
}

pub struct UploadConfirmation {
    pub task: DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub field: String,
    pub attachment_id: Uuid,
    /// The link the server returns for the attachment; None when its reply has none.
    pub markdown_url: Option<String>,
}

pub(super) struct PreparedUpload {
    attachment: files::Attachment,
    file: File,
    stamp: files::Stamp,
}

/// File I/O only: it runs before any store lock and before any transport.
pub(super) fn prepare(
    root: &Path,
    snapshot: &str,
    entries: &[files::Attachment],
) -> Result<Vec<PreparedUpload>, StoreError> {
    store::check_root(root)?;
    entries
        .iter()
        .map(|attachment| {
            let file = files::open_verified(root, snapshot, attachment)?;
            let stamp = files::Stamp::get(&file)?;
            if stamp.bytes != attachment.bytes {
                return Err(FileError::Changed.into());
            }
            Ok(PreparedUpload {
                attachment: attachment.clone(),
                file,
                stamp,
            })
        })
        .collect()
}

impl PreparedUpload {
    pub(super) fn attachment(&self) -> &files::Attachment {
        &self.attachment
    }

    /// Upload exactly the verified bytes. Only a complete, matching receipt confirms,
    /// and it names the attachment and the link the server gives it.
    pub(super) fn send(
        &mut self,
        task: &DeliveryTask,
        revision: u64,
        operation_id: Uuid,
        upload: impl FnOnce(UploadRequest<'_>) -> UploadReply,
    ) -> Result<(Uuid, Option<String>), Halt> {
        // A changed file proves the transport was never entered.
        if !files::Stamp::get(&self.file).is_ok_and(|stamp| stamp == self.stamp) {
            return Err(Halt::local(FileError::Changed));
        }
        let a = &self.attachment;
        let mut reader = UploadReader {
            source: (&self.file).take(a.bytes),
            hash: blake3::Hasher::new(),
            failed: false,
        };
        let reply = upload(UploadRequest {
            task,
            revision,
            operation_id,
            field: &a.field,
            name: &a.name,
            bytes: a.bytes,
            reader: &mut reader,
        });
        let unknown = || {
            Halt(
                Stop::UploadUnknown {
                    field: a.field.clone(),
                },
                None,
            )
        };
        match reply {
            UploadReply::Rejected => Err(Halt(
                Stop::UploadRejected {
                    field: a.field.clone(),
                },
                None,
            )),
            UploadReply::Confirmed(receipt)
                if receipt.task == *task
                    && receipt.revision == revision
                    && receipt.operation_id == operation_id
                    && receipt.field == a.field
                    && !receipt.attachment_id.is_nil()
                    && !reader.failed
                    && reader.source.limit() == 0
                    && reader.hash.finalize().as_bytes() == &a.digest
                    && files::Stamp::get(&self.file).is_ok_and(|stamp| stamp == self.stamp) =>
            {
                Ok((receipt.attachment_id, receipt.markdown_url))
            }
            UploadReply::Confirmed(_) | UploadReply::Unknown => Err(unknown()),
        }
    }
}

// The only adapter escaping into the callback; never finish a short transfer or trust its errors.
struct UploadReader<'a> {
    source: io::Take<&'a File>,
    hash: blake3::Hasher,
    failed: bool,
}

impl Read for UploadReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read(buf).inspect_err(|_| self.failed = true)?;
        if n == 0 && !buf.is_empty() && self.source.limit() != 0 {
            self.failed = true;
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}
