//! A manual revision fixes the previously confirmed resources, not subsequent
//! creations on this revision. Those still use the operation's v7 Ready proof.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::ValueRef};
use uuid::Uuid;

use super::super::super::{
    DEFECT_REVIEW_SQL, DeliveryRecord, DeliveryStore, DeliveryTask, StoreError, files,
    revision_proof, store,
};
use super::super::{
    Replacement, SubmissionState, confirmation, defects,
    uploads::{self, Batch, Manifest, Receipt},
};
use crate::multica_delivery::{FieldValue, MAX_DELIVERY_BYTES, MAX_NEW_DEFECTS};

type Proof = [u8; blake3::OUT_LEN];

#[derive(Clone, PartialEq, Eq)]
pub(in crate::multica_delivery::local::submission) struct Anchor {
    pub(super) snapshot: Option<String>,
    body: blake3::Hash,
    pub(in crate::multica_delivery::local::submission) proof: Option<Proof>,
}

impl Anchor {
    pub(in crate::multica_delivery::local::submission) fn read(
        row: &Row<'_>,
        proof: Option<Proof>,
    ) -> Result<Self, StoreError> {
        let body = row
            .get_ref("result")?
            .as_blob()
            .map_err(|_| StoreError::Corrupt)?;
        let snapshot = row
            .get_ref("snapshot_id")?
            .as_str_or_null()
            .map_err(|_| StoreError::Corrupt)?;
        if body.len() > MAX_DELIVERY_BYTES || snapshot.is_some_and(|s| s.len() != 36) {
            return Err(StoreError::Corrupt);
        }
        Ok(Self {
            snapshot: snapshot.map(str::to_owned),
            body: blake3::hash(body),
            proof,
        })
    }
}

/// Ephemeral, prepared outside the writer. No file handles, authorizations or
/// historical bodies are stored in the ticket or in the new evidence column.
pub(in crate::multica_delivery::local) struct RevisionBasis {
    pub(super) anchor: Anchor,
    pub(super) entries: Vec<files::Attachment>,
    pub(super) manifest: Vec<u8>,
    pub(super) total: u64,
    pub(super) generation: u64,
    pub(super) ledger: defects::Ledger,
    uploads: BTreeMap<String, Receipt>,
}

impl RevisionBasis {
    pub(super) fn review(
        store: &DeliveryStore,
        key: &[u8],
        record: &DeliveryRecord,
        generation: u64,
        anchor: Anchor,
        manifest: Option<Manifest>,
    ) -> Result<Self, StoreError> {
        let local = record
            .draft
            .as_ref()
            .and_then(|d| d.fields())
            .is_some_and(|fields| {
                fields
                    .values()
                    .any(|v| matches!(v, FieldValue::File(_) | FieldValue::Material(_)))
            });
        if local != manifest.is_some()
            || manifest.as_ref().map(Manifest::snapshot_id) != anchor.snapshot.as_deref()
        {
            return Err(StoreError::Corrupt);
        }
        let entries = manifest
            .map(|m| m.entries(record))
            .transpose()?
            .unwrap_or_default();
        // Parsing the manifest released the detail reader. Pin both ledgers to one
        // read snapshot of that revision, not a mix from a concurrent replacement.
        let (uploads, ledger) = {
            let mut db = store.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let same: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND revision=?2 AND confirmation_generation=?3)",
                params![key, record.revision, generation], |row| row.get(0),
            )?;
            if !same {
                return Err(StoreError::Conflict);
            }
            let uploads = uploads::matched_receipts(&tx, key, record.revision, &entries)?;
            let ledger = defects::ledger(&tx, key, record.revision)?;
            tx.commit()?;
            (uploads, ledger)
        };
        Self::prepare(record, generation, anchor, entries, uploads, ledger)
    }

    pub(in crate::multica_delivery::local::submission) fn for_batch(
        store: &DeliveryStore,
        key: &[u8],
        record: &DeliveryRecord,
        generation: u64,
        anchor: &Anchor,
        batch: &Batch,
    ) -> Result<Self, StoreError> {
        let ledger = defects::ledger(&*store.connection()?, key, record.revision)?;
        if ledger.current != batch.created {
            return Err(StoreError::Corrupt);
        }
        let entries = batch.attachments().cloned().collect();
        Self::prepare(
            record,
            generation,
            anchor.clone(),
            entries,
            batch.confirmed.clone(),
            ledger,
        )
    }

    fn prepare(
        record: &DeliveryRecord,
        generation: u64,
        anchor: Anchor,
        entries: Vec<files::Attachment>,
        uploads: BTreeMap<String, Receipt>,
        ledger: defects::Ledger,
    ) -> Result<Self, StoreError> {
        // A refused upload was the first unmatched field, not necessarily the last
        // field: later entries may already have reusable receipts. All other steps
        // (and every manual revision) require a completely confirmed manifest.
        let upload = record.submission.as_ref().and_then(|op| op.step.field());
        let pending = entries.iter().find(|a| !uploads.contains_key(&a.field));
        if entries.is_empty() != anchor.snapshot.is_none()
            || pending.map(|a| a.field.as_str()) != upload
            || (upload.is_none() && entries.len() != uploads.len())
            || (record.manual_only && upload.is_some())
        {
            return Err(StoreError::Corrupt);
        }
        let ids = defects::existing(record);
        let history = &ledger.history;
        if (!record.manual_only && !history.is_empty())
            || history.len() + defects::proposals(record).len() > MAX_NEW_DEFECTS
            || ids.len() < history.len()
            || history
                .iter()
                .rev()
                .zip(ids.iter().rev())
                .any(|((_, _, id), locked)| id != locked.as_bytes())
            || ledger.current.iter().any(|id| ids.contains(id))
        {
            return Err(StoreError::Corrupt);
        }
        let basis = Self {
            anchor,
            manifest: store::encode(&entries)?,
            total: entries.iter().map(|a| a.bytes).sum(),
            entries,
            uploads,
            ledger,
            generation,
        };
        if let Some(expected) = basis.anchor.proof
            && basis.digest(
                &record.task,
                record.revision,
                basis.anchor.body,
                &basis.ledger.history,
            )? != expected
        {
            return Err(StoreError::Corrupt);
        }
        Ok(basis)
    }

    // The exact M0 body binds ordered bug_ids, including pre-existing IDs, and
    // immutable file references. Never include a directory, lock or operation ID.
    fn digest(
        &self,
        task: &DeliveryTask,
        revision: u64,
        body: blake3::Hash,
        history: &[(u64, usize, [u8; 16])],
    ) -> Result<Proof, StoreError> {
        let uploads: Vec<_> = self
            .uploads
            .iter()
            .map(|(field, receipt)| (field, receipt.revision, receipt.id.as_bytes()))
            .collect();
        Ok(*blake3::hash(&store::encode(&(
            "delivery.revision.v8",
            task,
            revision,
            body.as_bytes(),
            blake3::hash(&self.manifest).as_bytes(),
            uploads,
            history,
        ))?)
        .as_bytes())
    }

    pub(super) fn next_proof(
        &self,
        task: &DeliveryTask,
        revision: u64,
        body: &[u8],
    ) -> Result<Proof, StoreError> {
        let mut history = self.ledger.history.clone();
        history.extend(
            self.ledger
                .current
                .iter()
                .enumerate()
                .map(|(ordinal, id)| (revision - 1, ordinal, *id.as_bytes())),
        );
        self.digest(task, revision, blake3::hash(body), &history)
    }

    pub(super) fn ticket_evidence(&self, record: &DeliveryRecord) -> Result<Proof, StoreError> {
        let current: Vec<_> = self.ledger.current.iter().map(Uuid::as_bytes).collect();
        let prior = match self.anchor.proof {
            Some(verified) => verified,
            None => self.digest(
                &record.task,
                record.revision,
                self.anchor.body,
                &self.ledger.history,
            )?,
        };
        Ok(*blake3::hash(&store::encode(&(prior, current))?).as_bytes())
    }

    /// Compare the same raw row and the same two bounded receipt sets. A later
    /// successful creation can only extend the caller's own in-memory prefix.
    pub(in crate::multica_delivery::local) fn recheck(
        &self,
        db: &Connection,
        key: &[u8],
        revision: u64,
        current: &[Uuid],
    ) -> Result<(), StoreError> {
        {
            let mut stmt = db.prepare(
                "SELECT result, snapshot_id, manual_only, revision_proof, confirmation_generation, defects_confirmed,
                 attachments IS ?3 AND attachment_bytes=?4 AS same_manifest
                 FROM deliveries WHERE task_key=?1 AND revision=?2",
            )?;
            let mut rows = stmt.query(params![key, revision, self.manifest, self.total])?;
            let row = rows.next()?.ok_or(StoreError::Conflict)?;
            if confirmation::read_state(row)?.0 != self.generation {
                return Err(StoreError::Conflict);
            }
            if !row.get::<_, bool>("same_manifest")?
                || Anchor::read(row, revision_proof(row)?)? != self.anchor
            {
                return Err(StoreError::Corrupt);
            }
        }
        let ledger = defects::ledger(db, key, revision)?;
        if ledger.history != self.ledger.history
            || ledger.current != current
            || uploads::matched_receipts(db, key, revision, &self.entries)? != self.uploads
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}

impl Replacement {
    /// An ordinary unoccupied turn needs no body or manifest. For a refusal,
    /// verify the steps already completed; for a manual draft, verify its saved
    /// evidence even if the entire historical ledger has disappeared.
    pub(in crate::multica_delivery::local) fn prepare(
        store: &DeliveryStore,
        task: &DeliveryTask,
        key: &[u8],
        schema: Option<&[u8]>,
        expected: u64,
    ) -> Result<Option<Self>, StoreError> {
        if expected == 0 {
            return Ok(None);
        }
        let binding = store::encode(task)?;
        let needs_evidence = store
            .connection()?
            .query_row(
                "SELECT d.manual_only != 0 OR o.task_key IS NOT NULL
             FROM deliveries d LEFT JOIN delivery_operations o ON o.task_key=d.task_key
             WHERE d.task_key=?1 AND d.revision=?2 AND d.task=?3 AND d.output_schema IS ?4
               AND (o.task_key IS NULL OR o.state IN ('not_sent','rejected'))",
                params![key, expected, binding, schema],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .ok_or(StoreError::Conflict)?;
        if !needs_evidence {
            return Ok(None);
        }
        if defects::has_created(&*store.connection()?, key)? {
            return Err(StoreError::Conflict);
        }
        let (record, ((generation, confirmed), anchor, manifest)) = store
            .load_detail(
                &task.owner,
                &task.remote_task_id,
                DEFECT_REVIEW_SQL,
                |row, _| {
                    if row.get::<_, u64>("delivery_revision")? != expected
                        || row.get_ref("task")? != ValueRef::Blob(&binding)
                        || row.get_ref("output_schema")?
                            != schema.map_or(ValueRef::Null, ValueRef::Blob)
                    {
                        return Err(StoreError::Conflict);
                    }
                    Ok((
                        confirmation::read_state(row)?,
                        Anchor::read(row, revision_proof(row)?)?,
                        Manifest::read(row)?,
                    ))
                },
            )?
            .ok_or(StoreError::Conflict)?;
        match &record.submission {
            Some(op)
                if matches!(
                    op.state,
                    SubmissionState::NotSent | SubmissionState::Rejected
                ) =>
            {
                ()
            }
            None if record.manual_only => (),
            _ => return Err(StoreError::Conflict),
        }
        confirmation::validate_submission(&record, generation, confirmed)?;
        let basis = RevisionBasis::review(store, key, &record, generation, anchor, manifest)?;
        Ok(Some(Self {
            source: record.source,
            operation: record.submission,
            basis,
        }))
    }
}
