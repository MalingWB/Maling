//! Published snapshot preflight and confirmed resources, not a second operation log.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};

use rusqlite::{Connection, Row, Rows, Statement, ToSql, Transaction, params, params_from_iter};
use uuid::Uuid;

use super::super::{
    DeliveryRecord, DeliveryStore, DeliveryTask, FileError, StoreError, files, store,
};
use super::{ReadyProof, Submission, SubmissionState};
use crate::multica_delivery::{
    FieldValue, MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, safe_file_name,
};

#[cfg(test)]
mod tests;

pub struct UploadRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub field: &'a str,
    pub name: &'a str,
    pub bytes: u64,
    pub reader: &'a mut dyn Read,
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
}

pub(super) enum UploadOutcome {
    Confirmed(Uuid),
    /// Only a local failure before transport can establish this for an owned intent.
    NotSent,
    Rejected,
    Unknown,
}

pub(super) struct PreparedUpload {
    attachment: files::Attachment,
    file: File,
    stamp: files::Stamp,
}

// A rejection can release the operation, but cannot undo an earlier upload.
// Keep one confirmation per exact identity across revisions of the same T.
pub(super) fn create_table(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(&format!(
        "CREATE TABLE delivery_uploads (
            task_key BLOB NOT NULL,
            field TEXT NOT NULL,
            name TEXT NOT NULL,
            bytes INTEGER NOT NULL CHECK(bytes BETWEEN 0 AND {}),
            digest BLOB NOT NULL CHECK(length(digest)={}),
            revision INTEGER NOT NULL CHECK(revision > 0),
            attachment_id TEXT NOT NULL,
            PRIMARY KEY(task_key,field,name,bytes,digest)
        ) STRICT, WITHOUT ROWID;",
        files::MAX_ATTACHMENT_BYTES,
        blake3::OUT_LEN,
    ))
}

// The field keys and file names fit in the result. Each material name can also
// come from a separate offer. Allow space for the JSON keys, length and digest.
const MAX_MANIFEST_BYTES: usize =
    MAX_DELIVERY_BYTES + MAX_LOCAL_ATTACHMENTS * (files::MAX_MATERIALS_BYTES + 256);

struct Snapshot {
    id: String,
    // Bind the full task and the complete canonical field/name/length/digest manifest.
    binding: blake3::Hash,
}

#[derive(PartialEq, Eq)]
pub(super) struct Receipt {
    pub(super) id: Uuid,
    revision: u64,
}

#[derive(Default)]
pub(super) struct Batch {
    files: Vec<PreparedUpload>,
    pub(super) confirmed: BTreeMap<String, Receipt>,
    snapshot: Option<Snapshot>,
    execution: Option<files::ExecutionLock>,
}

/// Only the bounded metadata is copied under the DB guard. No blob or directory
/// is opened when validating a review, including a material's frozen display name.
pub(super) struct Manifest {
    snapshot: String,
    raw: Vec<u8>,
    total: u64,
}

impl Manifest {
    pub(super) fn read(row: &Row<'_>) -> Result<Option<Self>, StoreError> {
        let snapshot = row
            .get_ref("snapshot_id")?
            .as_str_or_null()
            .map_err(|_| StoreError::Corrupt)?;
        let raw = row
            .get_ref("attachments")?
            .as_blob()
            .map_err(|_| StoreError::Corrupt)?;
        let total = row
            .get::<_, u64>("attachment_bytes")
            .map_err(|_| StoreError::Corrupt)?;
        let Some(snapshot) = snapshot else {
            return if raw == b"[]" && total == 0 {
                Ok(None)
            } else {
                Err(StoreError::Corrupt)
            };
        };
        if snapshot.len() != 36
            || raw.len() > MAX_MANIFEST_BYTES
            || total > files::MAX_ATTACHMENT_BYTES
        {
            return Err(StoreError::Corrupt);
        }
        Ok(Some(Self {
            snapshot: snapshot.to_owned(),
            raw: raw.to_vec(),
            total,
        }))
    }

    pub(super) fn entries(
        &self,
        record: &DeliveryRecord,
    ) -> Result<Vec<files::Attachment>, StoreError> {
        files::managed_name(&self.snapshot, false).map_err(|_| StoreError::Corrupt)?;
        let mut entries: Vec<files::Attachment> = store::decode(&self.raw)?;
        if !(1..=MAX_LOCAL_ATTACHMENTS).contains(&entries.len())
            || store::encode(&entries)? != self.raw
        {
            return Err(StoreError::Corrupt);
        }
        // The final freeze resolves a material into a new, field-keyed blob. Its
        // display name is in this manifest, never a path derived from material_id.
        let fields = record
            .draft
            .as_ref()
            .and_then(|d| d.fields())
            .ok_or(StoreError::Corrupt)?;
        let mut expected = fields
            .iter()
            .filter(|(_, value)| matches!(value, FieldValue::File(_) | FieldValue::Material(_)));
        entries.sort_unstable_by(|a, b| a.field.cmp(&b.field));
        let mut remaining = self.total;
        for entry in &entries {
            let (field, value) = expected.next().ok_or(StoreError::Corrupt)?;
            if field != &entry.field
                || !safe_file_name(&entry.name)
                || matches!(value, FieldValue::File(name) if name != &entry.name)
            {
                return Err(StoreError::Corrupt);
            }
            remaining = remaining
                .checked_sub(entry.bytes)
                .ok_or(StoreError::Corrupt)?;
        }
        if remaining != 0 || expected.next().is_some() {
            return Err(StoreError::Corrupt);
        }
        Ok(entries)
    }
}

fn manifest(
    store: &DeliveryStore,
    record: &DeliveryRecord,
    key: &[u8],
) -> Result<(Snapshot, Vec<files::Attachment>), StoreError> {
    let binding = store::encode(&record.task)?;
    let manifest = {
        let db = store.connection()?;
        let mut stmt = db.prepare(
            "SELECT snapshot_id, attachments, attachment_bytes FROM deliveries
             WHERE task_key=?1 AND revision=?2 AND task=?3 AND result IS NOT NULL",
        )?;
        let mut rows = stmt.query(params![key, record.revision, binding])?;
        Manifest::read(rows.next()?.ok_or(StoreError::Conflict)?)?.ok_or(StoreError::Corrupt)?
    };
    let entries = manifest.entries(record)?;
    let binding = blake3::Hasher::new()
        .update(&binding)
        .update(manifest.snapshot.as_bytes())
        .update(&manifest.raw)
        .finalize();
    Ok((
        Snapshot {
            id: manifest.snapshot,
            binding,
        },
        entries,
    ))
}

pub(super) fn prepare(
    store: &DeliveryStore,
    record: &DeliveryRecord,
    key: &[u8],
) -> Result<Batch, StoreError> {
    let (snapshot, entries) = manifest(store, record, key)?;
    preflight(store, record.revision, key, snapshot, entries)
}

pub(super) fn resume(
    store: &DeliveryStore,
    record: &DeliveryRecord,
    key: &[u8],
    ready: &Submission,
) -> Result<(Batch, ReadyProof), StoreError> {
    let (snapshot, entries) = manifest(store, record, key)?;
    // Contention must not wait behind a writer, hash payloads or request evidence.
    let lock = files::ExecutionLock::acquire(&store.root, &snapshot.id, false)?;
    let field = ready.step.field().ok_or(StoreError::Corrupt)?;
    let expected = store
        .connection()?
        .query_row_and_then(
            "SELECT ready_proof FROM delivery_operations WHERE task_key=?1 AND revision=?2
         AND operation_id=?3 AND mode=?4 AND state='ready' AND step_field=?5",
            params![
                key,
                ready.revision,
                ready.operation_id.to_string(),
                ready.mode.as_str(),
                field
            ],
            |row| row.get::<_, ReadyProof>(0).map_err(|_| StoreError::Corrupt),
        )
        .map_err(|error| match error {
            StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows) => StoreError::Conflict,
            other => other,
        })?;
    let mut batch = preflight(store, record.revision, key, snapshot, entries)?;
    batch.execution = Some(lock);
    if batch
        .confirmed
        .get(field)
        .is_none_or(|r| r.revision != ready.revision)
        || batch
            .first_pending()
            .is_some_and(|file| file.field() <= field)
        || batch.proof(ready)? != expected
    {
        return Err(StoreError::Corrupt);
    }
    Ok((batch, expected))
}

fn preflight(
    store: &DeliveryStore,
    revision: u64,
    key: &[u8],
    snapshot: Snapshot,
    entries: Vec<files::Attachment>,
) -> Result<Batch, StoreError> {
    store::check_root(&store.root)?;
    let mut uploads = Vec::with_capacity(entries.len());
    for attachment in entries {
        let file = files::open_verified(&store.root, &snapshot.id, &attachment)?;
        let stamp = files::Stamp::get(&file)?;
        if stamp.bytes != attachment.bytes {
            return Err(FileError::Changed.into());
        }
        uploads.push(PreparedUpload {
            attachment,
            file,
            stamp,
        });
    }

    let confirmed = receipts(&*store.connection()?, key, revision, &uploads)?;
    Ok(Batch {
        files: uploads,
        confirmed,
        snapshot: Some(snapshot),
        execution: None,
    })
}

fn receipts(
    db: &Connection,
    key: &[u8],
    published: u64,
    uploads: &[PreparedUpload],
) -> Result<BTreeMap<String, Receipt>, StoreError> {
    let mut matched = BTreeMap::new();
    let mut stmt = db.prepare(&match_sql(uploads.len()))?;
    let mut rows = match_rows(&mut stmt, key, uploads)?;
    while let Some(row) = rows.next()? {
        let raw = row.get_ref(1)?.as_str().map_err(|_| StoreError::Corrupt)?;
        let id = Uuid::try_parse(raw).map_err(|_| StoreError::Corrupt)?;
        let revision = row.get::<_, u64>(2).map_err(|_| StoreError::Corrupt)?;
        if id.is_nil() || id.to_string() != raw || !(1..=published).contains(&revision) {
            return Err(StoreError::Corrupt);
        }
        matched.insert(row.get::<_, String>(0)?, Receipt { id, revision });
    }
    Ok(matched)
}

impl Batch {
    pub(super) fn first_pending(&self) -> Option<&PreparedUpload> {
        self.files
            .iter()
            .find(|file| !self.confirmed.contains_key(file.field()))
    }

    pub(super) fn take_pending(&mut self) -> Vec<PreparedUpload> {
        let mut files = std::mem::take(&mut self.files);
        files.retain(|file| !self.confirmed.contains_key(file.field()));
        files
    }

    pub(super) fn start(&mut self, store: &DeliveryStore) -> Result<(), StoreError> {
        let snapshot = self.snapshot.as_ref().ok_or(StoreError::Corrupt)?;
        self.execution = Some(files::ExecutionLock::acquire(
            &store.root,
            &snapshot.id,
            true,
        )?);
        Ok(())
    }

    pub(super) fn check_lock(&self, store: &DeliveryStore) -> Result<(), StoreError> {
        let snapshot = self.snapshot.as_ref().ok_or(StoreError::Corrupt)?;
        self.execution
            .as_ref()
            .ok_or(StoreError::Corrupt)?
            .check(&store.root, &snapshot.id)
    }

    /// Recheck the evidence set after external verification, inside the admission writer.
    pub(super) fn recheck(
        &self,
        tx: &Transaction<'_>,
        key: &[u8],
        revision: u64,
    ) -> Result<(), StoreError> {
        if receipts(tx, key, revision, &self.files)? != self.confirmed {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }

    /// Extend the originally verified set, never derive a new baseline from a
    /// potentially incomplete ledger after entering transport.
    pub(super) fn confirm(
        &mut self,
        operation: &Submission,
        id: Uuid,
    ) -> Result<ReadyProof, StoreError> {
        let field = operation.step.field().ok_or(StoreError::Corrupt)?;
        let receipt = Receipt {
            id,
            revision: operation.revision,
        };
        if self.confirmed.insert(field.to_owned(), receipt).is_some() {
            return Err(StoreError::Corrupt);
        }
        self.proof(operation)
    }

    fn proof(&self, operation: &Submission) -> Result<ReadyProof, StoreError> {
        let snapshot = self.snapshot.as_ref().ok_or(StoreError::Corrupt)?;
        let lock = self.execution.as_ref().ok_or(StoreError::Corrupt)?;
        let receipts: Vec<_> = self
            .confirmed
            .iter()
            .map(|(field, receipt)| (field, receipt.revision, receipt.id.as_bytes()))
            .collect();
        let bytes = store::encode(&(
            snapshot.binding.as_bytes(),
            lock.identity.as_bytes(),
            operation.revision,
            operation.operation_id.as_bytes(),
            operation.mode.as_str(),
            operation.step.field(),
            receipts,
        ))?;
        Ok(*blake3::hash(&bytes).as_bytes())
    }
}

// Keep the bounded VALUES set on the outside of the join. Each lookup uses
// the full primary key, even when T has accumulated many prior revisions.
fn match_sql(count: usize) -> String {
    let values = vec!["(?,?,?,?)"; count].join(",");
    format!(
        "WITH requested(field,name,bytes,digest) AS (VALUES {values})
         SELECT u.field, u.attachment_id, u.revision
         FROM requested AS r CROSS JOIN delivery_uploads AS u
         WHERE u.task_key=? AND u.field=r.field AND u.name=r.name
           AND u.bytes=r.bytes AND u.digest=r.digest"
    )
}

fn match_rows<'stmt>(
    stmt: &'stmt mut Statement<'_>,
    key: &[u8],
    uploads: &[PreparedUpload],
) -> rusqlite::Result<Rows<'stmt>> {
    let values = uploads.iter().flat_map(|upload| {
        let a = &upload.attachment;
        [&a.field as &dyn ToSql, &a.name, &a.bytes, &a.digest]
    });
    stmt.query(params_from_iter(
        values.chain(std::iter::once(&key as &dyn ToSql)),
    ))
}

impl PreparedUpload {
    pub(super) fn field(&self) -> &str {
        &self.attachment.field
    }

    pub(super) fn send(
        &mut self,
        task: &DeliveryTask,
        operation: &Submission,
        upload: impl FnOnce(UploadRequest<'_>) -> UploadReply,
    ) -> UploadOutcome {
        if operation.state != SubmissionState::Intent
            || operation.step.field() != Some(self.field())
        {
            return UploadOutcome::Unknown;
        }
        if !files::Stamp::get(&self.file).is_ok_and(|stamp| stamp == self.stamp) {
            return UploadOutcome::NotSent;
        }
        let a = &self.attachment;
        let mut reader = UploadReader {
            source: (&self.file).take(a.bytes),
            hash: blake3::Hasher::new(),
            failed: false,
        };
        let reply = upload(UploadRequest {
            task,
            revision: operation.revision,
            operation_id: operation.operation_id,
            field: &a.field,
            name: &a.name,
            bytes: a.bytes,
            reader: &mut reader,
        });
        match reply {
            UploadReply::Rejected => UploadOutcome::Rejected,
            UploadReply::Confirmed(receipt)
                if receipt.task == *task
                    && receipt.revision == operation.revision
                    && receipt.operation_id == operation.operation_id
                    && receipt.field == a.field
                    && !receipt.attachment_id.is_nil()
                    && !reader.failed
                    && reader.source.limit() == 0
                    && reader.hash.finalize().as_bytes() == &a.digest
                    && files::Stamp::get(&self.file).is_ok_and(|stamp| stamp == self.stamp) =>
            {
                UploadOutcome::Confirmed(receipt.attachment_id)
            }
            UploadReply::Confirmed(_) | UploadReply::Unknown => UploadOutcome::Unknown,
        }
    }

    pub(super) fn confirm(
        &self,
        tx: &Transaction<'_>,
        key: &[u8],
        revision: u64,
        id: Uuid,
    ) -> Result<(), StoreError> {
        let a = &self.attachment;
        if id.is_nil() || tx.execute(
            "INSERT INTO delivery_uploads(task_key,field,name,bytes,digest,revision,attachment_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![key, a.field, a.name, a.bytes, a.digest, revision, id.to_string()],
        )? != 1 {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}

// Only this read-only adapter escapes into the callback. Never finish a short
// transfer on its behalf or trust the callback to propagate a read failure.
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
