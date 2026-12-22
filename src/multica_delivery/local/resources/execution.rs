//! A proposal-only submission has no snapshot directory. Its operation owns a
//! fixed slot until it can no longer advance or be resumed from Ready.
use rusqlite::OptionalExtension;

use super::super::submission::{
    Submission, SubmissionState, SubmissionStep, read_bound_submission,
};
use super::*;

#[cfg(test)]
mod tests;

pub(in super::super) struct ExecutionSlot {
    registry: Arc<Registry>,
    resource: Resource,
    lock: Option<File>,
    identity: blake3::Hash,
}

fn registered_slot(db: &Connection, key: &[u8], id: &str) -> Result<Option<usize>, StoreError> {
    let slot = db.query_row(
        "SELECT slot FROM delivery_resources WHERE id=?1 AND task_key=?2 AND kind=?3 AND bytes=0",
        params![id, key, EXECUTION],
        |row| row.get(0),
    );
    Ok(slot.optional()?)
}

impl Resource {
    fn execution_key(&self) -> Result<&[u8], StoreError> {
        if self.kind != EXECUTION || self.bytes != 0 {
            return Err(StoreError::Corrupt);
        }
        self.task_key.as_deref().ok_or(StoreError::Corrupt)
    }

    // Use the same identity and step decoder as the submission path. Missing or
    // inconsistent operations are not evidence that a slot is free.
    fn execution_owner(&self, db: &Connection) -> Result<Submission, StoreError> {
        let key = self.execution_key()?;
        let parts: [String; 5] = store::decode(key)?;
        if store::encode(&parts)? != key {
            return Err(StoreError::Corrupt);
        }
        let [server, account, workspace, runtime, task] = parts;
        let scope = store::encode(&[server, account, workspace, runtime])?;
        db.query_row(
            "SELECT o.scope,o.remote_task_id,o.operation_id,o.revision,o.mode,o.state,
                    o.step_field,o.step_ordinal,d.revision AS published_revision
             FROM delivery_operations o JOIN deliveries d ON d.task_key=o.task_key
             WHERE o.task_key=?1 AND o.operation_id=?2 AND o.mode='explicit' AND o.step_field IS NULL
               AND d.snapshot_id IS NULL AND d.result IS NOT NULL AND d.missing_result=0
               AND d.defects_confirmed=1 AND d.confirmation_generation % 2 = 1",
            params![key, self.id],
            |row| {
                let revision = row.get("published_revision")?;
                Ok(read_bound_submission(row, &scope, &task, Some(revision)))
            },
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?
    }

    pub(super) fn require_first_intent(&self, tx: &Transaction<'_>) -> Result<(), StoreError> {
        let owner = self.execution_owner(tx)?;
        if owner.state != SubmissionState::Intent
            || !matches!(owner.step, SubmissionStep::CreateDefect { ordinal: 0 })
            || registered_slot(tx, self.execution_key()?, &self.id)?.is_some()
        {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    fn lock_identity(&self, stamp: files::Stamp) -> Result<blake3::Hash, StoreError> {
        if stamp.bytes != 0 {
            return Err(StoreError::Corrupt);
        }
        let mut hash = blake3::Hasher::new();
        hash.update(&store::encode(&(self.slot, &self.id, stamp))?);
        hash.update(self.execution_key()?);
        Ok(hash.finalize())
    }
}

impl Registry {
    pub(in super::super) fn execution(
        self: &Arc<Self>,
        key: &[u8],
        operation_id: Uuid,
        create: bool,
    ) -> Result<ExecutionSlot, StoreError> {
        store::check_root(&self.root)?;
        let id = operation_id.to_string();
        let (resource, lock) = if create {
            self.reserve(id, EXECUTION, 0, Some(key.to_vec()))?
        } else {
            // Never create a substitute file or reserve another slot on resume.
            let slot = {
                let db = self.connection()?;
                registered_slot(&db, key, &id)?
                    .filter(|&n| n < MAX_SLOTS)
                    .ok_or(StoreError::Corrupt)?
            };
            let lock = files::try_slot_lock(&self.root, slot, false)
                .map_err(|error| match error {
                    StoreError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        StoreError::Corrupt
                    }
                    other => other,
                })?
                .ok_or(StoreError::Conflict)?;
            let resource = Resource {
                slot,
                id,
                kind: EXECUTION.into(),
                bytes: 0,
                task_key: Some(key.to_vec()),
            };
            {
                let db = self.connection()?;
                if resource.execution_owner(&db)?.state != SubmissionState::Ready {
                    return Err(StoreError::Conflict);
                }
            }
            (resource, lock)
        };
        let identity = resource.lock_identity(files::Stamp::get(&lock)?)?;
        let slot = ExecutionSlot {
            registry: Arc::clone(self),
            resource,
            lock: Some(lock),
            identity,
        };
        slot.check()?;
        Ok(slot)
    }

    pub(super) fn cleanup_execution(
        &self,
        resource: &Resource,
        lock: &File,
        background: bool,
    ) -> Result<Cleanup, StoreError> {
        // All file operations precede the writer. No path derived from the
        // operation UUID is ever opened, created or removed.
        let stamp = files::slot_stamp(&self.root, resource.slot)?;
        if stamp.bytes != 0 || stamp != files::Stamp::get(lock)? {
            return Err(StoreError::Corrupt);
        }
        self.cleanup_db(background, |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if resource.execution_owner(&tx)?.state != SubmissionState::Ready {
                // The DELETE compares every observed column. Even an abandoned
                // Intent loses only its slot, never the durable operation.
                resource.unregister(&tx)?;
                tx.commit()?;
            }
            Ok(Cleanup::Done)
        })
    }
}

impl ExecutionSlot {
    pub(in super::super) fn identity(&self) -> blake3::Hash {
        self.identity
    }

    pub(in super::super) fn check(&self) -> Result<(), StoreError> {
        let r = &self.resource;
        {
            let db = self.registry.connection()?;
            if registered_slot(&db, r.execution_key()?, &r.id)? != Some(r.slot) {
                return Err(StoreError::Corrupt);
            }
        }
        let stamp = files::slot_stamp(&self.registry.root, r.slot)?;
        if r.lock_identity(stamp)? != self.identity {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}

impl Drop for ExecutionSlot {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            let result = self
                .registry
                .cleanup_execution(&self.resource, &lock, false);
            drop(lock);
            self.registry.defer_if_needed(result);
        }
    }
}
