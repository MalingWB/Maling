//! Manual proof fixes the initial resources. New uploads and creations on this
//! revision are bound to the operation's Ready proof, not added to that baseline.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::ValueRef};
use uuid::Uuid;

use super::super::super::{
    DEFECT_REVIEW_SQL, DeliveryRecord, DeliveryStore, DeliveryTask, DeliveryVersion, StoreError,
    files, revision_proof, store,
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
    edit_generation: u64,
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
                "SELECT EXISTS(SELECT 1 FROM deliveries WHERE task_key=?1 AND revision=?2
                 AND confirmation_generation=?3 AND edit_generation=?4 AND missing_result=0
                 AND EXISTS(SELECT 1 FROM delivery_operations WHERE task_key=?1)=?5)",
                params![
                    key,
                    record.revision,
                    generation,
                    record.edit_generation,
                    record.submission.is_some()
                ],
                |row| row.get(0),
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
        let pending = entries.iter().find(|a| !uploads.contains_key(&a.field));
        let latest = uploads
            .iter()
            .rev()
            .find_map(|(field, r)| (r.revision == record.revision).then_some(field.as_str()));
        // Before any intent only earlier uploads can match. A refused upload is
        // the first missing field; a Ready upload is the last newly confirmed
        // field. Later fields can have reusable receipts in either case.
        let valid_step = match record.submission.as_ref() {
            None => ledger.current.is_empty() && latest.is_none(),
            Some(op) => match op.step.field() {
                None => pending.is_none(),
                Some(field) if op.state == SubmissionState::Ready => {
                    latest == Some(field) && pending.is_none_or(|a| a.field.as_str() > field)
                }
                Some(field) => {
                    pending.is_some_and(|a| a.field == field)
                        && latest.is_none_or(|last| last < field)
                }
            },
        };
        if !valid_step
            || entries.is_empty() != anchor.snapshot.is_none()
            || (record.manual_only
                && record.edit_generation == 0
                && (pending.is_some() || latest.is_some()))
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
            edit_generation: record.edit_generation,
        };
        if let Some(expected) = basis.anchor.proof
            && basis.digest(
                &record.task,
                record.revision,
                basis.anchor.body,
                &basis.ledger.history,
                record.edit_generation != 0,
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
        edited: bool,
    ) -> Result<Proof, StoreError> {
        Self::resource_digest(
            task,
            revision,
            body,
            &self.manifest,
            &self.uploads,
            history,
            edited,
        )
    }

    // No previous draft or Anchor exists. The first manual version has neither
    // frozen files nor inherited receipts, even if older turns uploaded files.
    pub(super) fn supplement_proof(
        task: &DeliveryTask,
        revision: u64,
        body: &[u8],
        manifest: &[u8],
    ) -> Result<Proof, StoreError> {
        Self::resource_digest(
            task,
            revision,
            blake3::hash(body),
            manifest,
            &BTreeMap::new(),
            &[],
            true,
        )
    }

    fn resource_digest(
        task: &DeliveryTask,
        revision: u64,
        body: blake3::Hash,
        manifest: &[u8],
        receipts: &BTreeMap<String, Receipt>,
        history: &[(u64, usize, [u8; 16])],
        edited: bool,
    ) -> Result<Proof, StoreError> {
        // In v9 the difference between the complete manifest and the inherited
        // receipts is exactly the set that still had to be uploaded on entry.
        let uploads: Vec<_> = receipts
            .iter()
            .filter(|(_, receipt)| !edited || receipt.revision < revision)
            .map(|(field, receipt)| (field, receipt.revision, receipt.id.as_bytes()))
            .collect();
        let domain = if edited {
            "delivery.revision.v9"
        } else {
            "delivery.revision.v8"
        };
        Ok(*blake3::hash(&store::encode(&(
            domain,
            task,
            revision,
            body.as_bytes(),
            blake3::hash(manifest).as_bytes(),
            uploads,
            history,
        ))?)
        .as_bytes())
    }

    pub(super) fn next_proof(
        &self,
        task: &DeliveryTask,
        revision: u64,
        edit_generation: u64,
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
        self.digest(
            task,
            revision,
            blake3::hash(body),
            &history,
            edit_generation != 0,
        )
    }

    pub(super) fn edit_proof(
        &self,
        task: &DeliveryTask,
        revision: u64,
    ) -> Result<Proof, StoreError> {
        // For same-version transitions only the first takeover changes the domain,
        // after prepare has checked any existing v8 proof.
        if self.edit_generation != 0 {
            return self.anchor.proof.ok_or(StoreError::Corrupt);
        }
        self.digest(task, revision, self.anchor.body, &self.ledger.history, true)
    }

    pub(super) fn ticket_evidence(&self, record: &DeliveryRecord) -> Result<Proof, StoreError> {
        // A correction ticket also pins uploads made since the manual baseline.
        let prior = match self.anchor.proof {
            Some(verified) => verified,
            None => self.digest(
                &record.task,
                record.revision,
                self.anchor.body,
                &self.ledger.history,
                false,
            )?,
        };
        let uploads: Vec<_> = self
            .uploads
            .iter()
            .filter(|(_, r)| r.revision == record.revision)
            .map(|(field, r)| (field, r.id.as_bytes()))
            .collect();
        let current: Vec<_> = self.ledger.current.iter().map(Uuid::as_bytes).collect();
        Ok(*blake3::hash(&store::encode(&(prior, uploads, current))?).as_bytes())
    }

    pub(in crate::multica_delivery::local) fn recheck(
        &self,
        db: &Connection,
        key: &[u8],
        revision: u64,
    ) -> Result<(), StoreError> {
        self.recheck_with(db, key, revision, &self.uploads, &self.ledger.current)
    }

    // take_pending consumes batch.files. Keep the complete original manifest
    // here and compare against the receipts extended only by this execution.
    pub(in crate::multica_delivery::local::submission) fn recheck_batch(
        &self,
        db: &Connection,
        key: &[u8],
        revision: u64,
        batch: &Batch,
    ) -> Result<(), StoreError> {
        self.recheck_with(db, key, revision, &batch.confirmed, &batch.created)
    }

    fn recheck_with(
        &self,
        db: &Connection,
        key: &[u8],
        revision: u64,
        confirmed: &BTreeMap<String, Receipt>,
        current: &[Uuid],
    ) -> Result<(), StoreError> {
        {
            let mut stmt = db.prepare(
                "SELECT result, snapshot_id, manual_only, revision_proof, confirmation_generation, defects_confirmed,
                 attachments IS ?3 AND attachment_bytes=?4 AS same_manifest
                 FROM deliveries WHERE task_key=?1 AND revision=?2 AND edit_generation=?5 AND missing_result=0",
            )?;
            let mut rows = stmt.query(params![
                key,
                revision,
                self.manifest,
                self.total,
                self.edit_generation
            ])?;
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
            || uploads::matched_receipts(db, key, revision, &self.entries)? != *confirmed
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
        expected: DeliveryVersion,
    ) -> Result<Option<Self>, StoreError> {
        if expected.revision == 0 {
            return if expected.edit_generation == 0 {
                Ok(None)
            } else {
                Err(StoreError::Conflict)
            };
        }
        let binding = store::encode(task)?;
        let (needs_evidence, edit_generation) = store
            .connection()?
            .query_row(
                "SELECT d.manual_only != 0 OR o.task_key IS NOT NULL, d.edit_generation
             FROM deliveries d LEFT JOIN delivery_operations o ON o.task_key=d.task_key
             WHERE d.task_key=?1 AND d.revision=?2 AND d.task=?3 AND d.output_schema IS ?4
               AND (o.task_key IS NULL OR o.state IN ('not_sent','rejected'))",
                params![key, expected.revision, binding, schema],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, u64>(1))),
            )
            .optional()?
            .ok_or(StoreError::Conflict)?;
        let edit_generation = edit_generation.map_err(|_| StoreError::Corrupt)?;
        if edit_generation != expected.edit_generation || edit_generation % 2 == 1 {
            return Err(StoreError::Conflict);
        }
        if !needs_evidence && edit_generation == 0 {
            return Ok(None);
        }
        if defects::has_created(&*store.connection()?, key)? {
            return Err(StoreError::Conflict);
        }
        let (record, ((generation, confirmed), anchor, manifest)) = store
            .load_detail(
                &task.owner,
                &task.remote_task_id,
                None,
                DEFECT_REVIEW_SQL,
                |row, _| {
                    if row.get::<_, u64>("delivery_revision")? != expected.revision
                        || row.get_ref("task")? != ValueRef::Blob(&binding)
                        || row.get_ref("output_schema")?
                            != schema.map_or(ValueRef::Null, ValueRef::Blob)
                        || row
                            .get::<_, u64>("edit_generation")
                            .map_err(|_| StoreError::Corrupt)?
                            != expected.edit_generation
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
