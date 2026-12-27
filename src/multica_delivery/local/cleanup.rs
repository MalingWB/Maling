//! Startup maintenance, once per process and root, when the root is first opened.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use rusqlite::{Connection, params};

use super::{StoreError, files, store, submission::Stop};

static PREPARED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// The first opener of a root runs maintenance while holding the gate.
pub(super) fn prepare(root: &Path, db: &mut Connection) {
    let Ok(mut prepared) = PREPARED.lock() else {
        return;
    };
    if !prepared.insert(root.to_path_buf()) {
        return;
    }
    if let Err(error) = run(root, db) {
        tracing::warn!(code = "delivery.startup_maintenance_failed", reason = %error);
    }
}

fn run(root: &Path, db: &mut Connection) -> Result<(), StoreError> {
    // A row left sending by a crash may or may not have reached the remote.
    let detail = store::encode(&Stop::Interrupted)?;
    let now = Utc::now().timestamp_millis();
    db.execute(
        "UPDATE submissions SET state='unknown',detail=?1,updated_at=?2 WHERE state='sending'",
        params![detail, now],
    )?;
    let referenced: HashSet<String> = db
        .prepare("SELECT snapshot_id FROM deliveries WHERE snapshot_id IS NOT NULL")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let transient = name
            .strip_prefix("turn-")
            .map(|id| (files::Managed::Turn, id))
            .or_else(|| {
                name.strip_prefix("inputs-")
                    .map(|id| (files::Managed::Inputs, id))
            });
        let removed = match transient {
            // No turn or input directory outlives the process that created it.
            Some((managed, id)) => {
                files::remove_registered(root, id, managed).map_err(StoreError::from)
            }
            None => match name.strip_prefix("snapshot-") {
                Some(id) if referenced.contains(id) => Ok(()),
                Some(id) => files::remove_registered(root, id, files::Managed::Snapshot)
                    .map_err(StoreError::from),
                // Lock files of the retired slot registry.
                None if name.starts_with(".delivery-") && name.ends_with(".lock") => {
                    fs::remove_file(entry.path()).map_err(StoreError::from)
                }
                None => Ok(()),
            },
        };
        // One directory that cannot be removed must not keep the others.
        if let Err(error) = removed {
            tracing::warn!(code = "delivery.startup_maintenance_failed", reason = %error);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn reset(root: &Path) {
    if let Ok(mut prepared) = PREPARED.lock() {
        prepared.remove(root);
    }
}
