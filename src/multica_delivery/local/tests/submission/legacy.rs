//! Historical schemas only. All drafts, operations, receipts and approvals come
//! from the public lifecycle before the fixture removes newer schema objects.
use super::{DeliveryStore, GoldBandPaths};

pub const MIGRATED_VERSION: u32 = 11;

#[track_caller]
pub fn reopen_upgraded(paths: &GoldBandPaths, expected_bytes: usize) -> DeliveryStore {
    let store = reopen_unedited(paths, expected_bytes);
    // Neither earlier confirmations nor an occupied operation imply a human revision.
    let manual: bool = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries
                 WHERE manual_only IS NOT 0 OR revision_proof IS NOT NULL)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!manual);
    store
}

#[track_caller]
pub(super) fn reopen_unedited(paths: &GoldBandPaths, expected_bytes: usize) -> DeliveryStore {
    let store = DeliveryStore::open(paths).unwrap();
    let facts: (u32, usize, bool) = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT user_version, used, EXISTS(SELECT 1 FROM deliveries
                 WHERE edit_generation IS NOT 0 OR missing_result IS NOT 0)
             FROM pragma_user_version, quota",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(facts, (MIGRATED_VERSION, expected_bytes, false));
    store
}

pub fn restore(store: &DeliveryStore, version: u32) {
    assert!((1..=10).contains(&version));
    let mut db = store.connection().unwrap();
    let tx = db.transaction().unwrap();
    // Every restored version predates the v11 manual-check table.
    tx.execute_batch("DROP TABLE delivery_manual_checks;").unwrap();
    if version < 10 {
        tx.execute_batch("ALTER TABLE deliveries DROP COLUMN missing_result;")
            .unwrap();
    }
    if version < 9 {
        tx.execute_batch("ALTER TABLE deliveries DROP COLUMN edit_generation;")
            .unwrap();
    }
    // 7a56f2ff6: v8 already persisted manual revisions and their original proof.
    if version < 8 {
        tx.execute_batch(
            "ALTER TABLE deliveries DROP COLUMN revision_proof;
             ALTER TABLE deliveries DROP COLUMN manual_only;",
        )
        .unwrap();
    }
    if version < 7 {
        restore_pre_v7(&tx, version);
    }
    tx.pragma_update(None, "user_version", version).unwrap();
    tx.commit().unwrap();
}

fn restore_pre_v7(tx: &rusqlite::Transaction<'_>, version: u32) {
    tx.execute_batch("DROP TABLE delivery_defects;").unwrap();
    if version < 6 {
        tx.execute_batch(
            "ALTER TABLE deliveries DROP COLUMN defects_confirmed;
             ALTER TABLE deliveries DROP COLUMN confirmation_generation;",
        )
        .unwrap();
    }
    if version == 1 {
        tx.execute_batch("DROP INDEX deliveries_snapshot_id; DROP TABLE delivery_resources;")
            .unwrap();
    } else {
        tx.execute_batch(RESOURCES_V2_TO_V6).unwrap();
    }
    if version < 4 {
        tx.execute_batch("DROP TABLE delivery_uploads;").unwrap();
    }
    if version < 3 {
        tx.execute_batch("DROP TABLE delivery_operations;").unwrap();
    } else {
        tx.execute_batch(
            "DROP INDEX delivery_operations_pending;
             ALTER TABLE delivery_operations RENAME TO prior;",
        )
        .unwrap();
        tx.execute_batch(match version {
            3 => OPERATIONS_V3,
            4 => OPERATIONS_V4,
            5 | 6 => OPERATIONS_V5_AND_V6,
            _ => unreachable!(),
        })
        .unwrap();
        tx.execute_batch(
            "DROP TABLE prior;
             CREATE INDEX delivery_operations_pending ON delivery_operations
                (scope, category, updated_at DESC, task_key DESC);",
        )
        .unwrap();
    }
}

// 8d69f0d5e through 197a52cbd. The partial snapshot index belongs to deliveries.
const RESOURCES_V2_TO_V6: &str = "
    ALTER TABLE delivery_resources RENAME TO prior_resources;
    CREATE TABLE delivery_resources (
        slot INTEGER PRIMARY KEY CHECK(slot >= 0 AND slot < 128),
        id TEXT NOT NULL UNIQUE,
        kind TEXT NOT NULL CHECK(kind IN ('turn', 'snapshot', 'retired')),
        bytes INTEGER NOT NULL CHECK(bytes BETWEEN 0 AND 104857600),
        task_key BLOB,
        CHECK(kind != 'turn' OR (bytes = 0 AND task_key IS NULL)),
        CHECK(kind != 'retired' OR task_key IS NOT NULL)
    ) STRICT;
    INSERT INTO delivery_resources (slot,id,kind,bytes,task_key)
        SELECT slot,id,kind,bytes,task_key FROM prior_resources;
    DROP TABLE prior_resources;";

// ab405d636: only conclusion operations existed.
const OPERATIONS_V3: &str = "
    CREATE TABLE delivery_operations (
        task_key BLOB PRIMARY KEY NOT NULL,
        scope BLOB NOT NULL,
        remote_task_id TEXT NOT NULL,
        operation_id TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK(revision > 0),
        mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
        state TEXT NOT NULL CHECK(state IN ('intent','not_sent','accepted','rejected','unknown')),
        updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
        category TEXT GENERATED ALWAYS AS (CASE
            WHEN state IN ('intent','unknown') THEN 'verify'
            WHEN state IN ('not_sent','rejected') THEN 'revise'
        END) VIRTUAL
    ) STRICT;
    INSERT INTO delivery_operations
        SELECT task_key,scope,remote_task_id,operation_id,revision,mode,state,updated_at FROM prior;";

// 28836cfa8: v4 had the upload ledger but no Ready proof.
const OPERATIONS_V4: &str = "
    CREATE TABLE delivery_operations (
        task_key BLOB PRIMARY KEY NOT NULL,
        scope BLOB NOT NULL,
        remote_task_id TEXT NOT NULL,
        operation_id TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK(revision > 0),
        mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
        step_field TEXT CHECK(step_field IS NULL OR length(step_field) > 0),
        state TEXT NOT NULL CHECK(state IN ('intent','ready','not_sent','accepted','rejected','unknown')),
        updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
        category TEXT GENERATED ALWAYS AS (CASE
            WHEN state IN ('intent','unknown') THEN 'verify'
            WHEN state IN ('not_sent','rejected') THEN 'revise'
            WHEN state = 'ready' THEN 'continue'
        END) VIRTUAL,
        CHECK(state != 'ready' OR step_field IS NOT NULL),
        CHECK(state != 'accepted' OR step_field IS NULL)
    ) STRICT;
    INSERT INTO delivery_operations
        SELECT task_key,scope,remote_task_id,operation_id,revision,mode,step_field,state,updated_at
        FROM prior;";

// 08d67fcb5 and 197a52cbd: retain the stored proof verbatim, including NULL.
const OPERATIONS_V5_AND_V6: &str = "
    CREATE TABLE delivery_operations (
        task_key BLOB PRIMARY KEY NOT NULL,
        scope BLOB NOT NULL,
        remote_task_id TEXT NOT NULL,
        operation_id TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK(revision > 0),
        mode TEXT NOT NULL CHECK(mode IN ('automatic','explicit')),
        step_field TEXT CHECK(step_field IS NULL OR length(step_field) > 0),
        state TEXT NOT NULL CHECK(state IN ('intent','ready','not_sent','accepted','rejected','unknown')),
        updated_at INTEGER NOT NULL CHECK(updated_at >= 0),
        ready_proof BLOB,
        category TEXT GENERATED ALWAYS AS (CASE
            WHEN state = 'ready' AND length(ready_proof)=32 THEN 'continue'
            WHEN state IN ('intent','unknown','ready') THEN 'verify'
            WHEN state IN ('not_sent','rejected') THEN 'revise'
        END) VIRTUAL,
        CHECK(state != 'ready' OR step_field IS NOT NULL),
        CHECK(state != 'accepted' OR step_field IS NULL)
    ) STRICT;
    INSERT INTO delivery_operations
        SELECT task_key,scope,remote_task_id,operation_id,revision,mode,step_field,state,updated_at,ready_proof
        FROM prior;";
