use std::fmt;

use rusqlite::{Row, Rows, Statement, params};
use serde::{Deserialize, Serialize};

use super::super::{DeliveryStore, StoreError, store, valid_key, validate_scope};
use super::{Submission, read_submission};
use crate::config::RemoteTranscriptOrigin;

mod review;
pub use review::*;

#[cfg(test)]
mod tests;

const PAGE_SIZE: usize = 50;
const MAX_CURSOR_TASK_KEY_BYTES: usize = 8192;

/// Current backend authorization for listing, not permission to submit a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingScope {
    pub origin: RemoteTranscriptOrigin,
    pub workspace_id: String,
    pub runtime_id: String,
}

pub(super) fn scope_key(
    origin: &RemoteTranscriptOrigin,
    workspace_id: &str,
    runtime_id: &str,
) -> Result<Vec<u8>, StoreError> {
    validate_scope(origin, workspace_id, runtime_id)?;
    store::encode(&(&origin.server, &origin.account, workspace_id, runtime_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PendingCategory {
    Verify,
    Revise,
    /// Last upload or creation confirmed; listing does not authorize the next step.
    Continue,
}

impl PendingCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verify => "verify",
            Self::Revise => "revise",
            Self::Continue => "continue",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "verify" => Some(Self::Verify),
            "revise" => Some(Self::Revise),
            "continue" => Some(Self::Continue),
            _ => None,
        }
    }
}

/// Opaque continuation of one listing. Never a source of authorization.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingCursor {
    scope: PendingScope,
    category: PendingCategory,
    updated_at: i64,
    task_key: Vec<u8>,
}

impl PendingCursor {
    pub fn encode(&self) -> Result<Vec<u8>, StoreError> {
        store::encode(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let cursor: Self = store::decode(bytes).map_err(|_| StoreError::Conflict)?;
        if cursor.updated_at < 0
            || cursor.task_key.is_empty()
            || cursor.task_key.len() > MAX_CURSOR_TASK_KEY_BYTES
            || [
                cursor.scope.origin.server.as_str(),
                cursor.scope.origin.account.as_str(),
                cursor.scope.workspace_id.as_str(),
                cursor.scope.runtime_id.as_str(),
            ]
            .into_iter()
            .any(str::is_empty)
        {
            return Err(StoreError::Conflict);
        }
        Ok(cursor)
    }
}

impl fmt::Debug for PendingCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The raw boundary can belong to a hidden row in a different scope.
        f.debug_struct("PendingCursor").finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct PendingSummary {
    pub remote_task_id: String,
    /// Corruption is local to this task; its position remains usable for paging.
    pub submission: Result<Submission, StoreError>,
    pub updated_at: i64,
}

#[derive(Debug)]
pub struct PendingPage {
    pub items: Vec<PendingSummary>,
    pub next_cursor: Option<PendingCursor>,
}

impl DeliveryStore {
    /// Run on a blocking worker. `current_scope` is a short, read-only backend
    /// lookup. Recheck after any wait for the connection and the page read,
    /// without holding the database mutex across either callback. A page may be
    /// short or empty when rows are hidden; only `next_cursor` signals more rows.
    pub fn pending_submissions(
        &self,
        mut current_scope: impl FnMut() -> Option<PendingScope>,
        category: PendingCategory,
        after: Option<&PendingCursor>,
    ) -> Result<PendingPage, StoreError> {
        let scope = current_scope().ok_or(StoreError::InvalidClaim)?;
        let key = scope_key(&scope.origin, &scope.workspace_id, &scope.runtime_id)?;
        if after.is_some_and(|cursor| cursor.scope != scope || cursor.category != category) {
            return Err(StoreError::Conflict);
        }

        let mut items = Vec::with_capacity(PAGE_SIZE);
        let mut boundary = None;
        {
            let conn = self.connection()?;
            let mut stmt = conn.prepare(&page_sql(category, after))?;
            let mut rows = page_rows(&mut stmt, &key, category, after)?;
            // Count raw rows, not visible items. Even a fully hidden page must advance.
            for consumed in 1..=PAGE_SIZE {
                let Some(row) = rows.next()? else { break };
                let task_key = row
                    .get_ref("task_key")?
                    .as_blob()
                    .map_err(rusqlite::Error::from)?;
                let updated_at = row.get("updated_at")?;
                if let Some(item) = read_summary(row, &scope, task_key, updated_at)? {
                    items.push(item);
                }
                if consumed == PAGE_SIZE {
                    let position = (updated_at, task_key.to_vec());
                    boundary = rows.next()?.is_some().then_some(position);
                }
            }
        }
        if current_scope().as_ref() != Some(&scope) {
            return Err(StoreError::InvalidClaim);
        }
        let next_cursor = boundary.map(|(updated_at, task_key)| PendingCursor {
            scope,
            category,
            updated_at,
            task_key,
        });
        Ok(PendingPage { items, next_cursor })
    }
}

fn read_summary(
    row: &Row<'_>,
    scope: &PendingScope,
    task_key: &[u8],
    updated_at: i64,
) -> Result<Option<PendingSummary>, StoreError> {
    let matches_key = |id: &str| -> Result<bool, StoreError> {
        Ok(valid_key(id)
            && store::scoped_task_key(&scope.origin, &scope.workspace_id, &scope.runtime_id, id)?
                .as_slice()
                == task_key)
    };
    let (remote_task_id, submission) = if let Ok(id) = row.get_ref("remote_task_id")?.as_str()
        && matches_key(id)?
    {
        (
            id.to_owned(),
            read_submission(row).map_err(|_| StoreError::Corrupt),
        )
    } else {
        // Only a damaged projection needs decoding. Re-encode with the authorized
        // scope to reject foreign or noncanonical keys before exposing even the ID.
        let Ok([_, _, _, _, id]) = store::decode::<[String; 5]>(task_key) else {
            return Ok(None);
        };
        if !matches_key(&id)? {
            return Ok(None);
        }
        (id, Err(StoreError::Corrupt))
    };
    Ok(Some(PendingSummary {
        remote_task_id,
        submission,
        updated_at,
    }))
}

// A nullable-cursor OR would prevent a range seek on deep pages. Use the unique
// primary key for ties, not the fallible remote_task_id projection.
fn page_sql(category: PendingCategory, after: Option<&PendingCursor>) -> String {
    let seek = if after.is_some() {
        "AND (updated_at, task_key) < (?3, ?4)"
    } else {
        ""
    };
    // A manual check only ends tracking while the operation is still pending
    // verification. If that same operation later moves to continue/revise it
    // must become actionable again, so other categories never consult the table.
    let manual_filter = if category == PendingCategory::Verify {
        " AND NOT EXISTS (
             SELECT 1 FROM delivery_manual_checks c
             WHERE c.task_key = delivery_operations.task_key
               AND c.operation_id = delivery_operations.operation_id
               AND c.revision = delivery_operations.revision
           )"
    } else {
        ""
    };
    // The fetch bound is fixed. A bound LIMIT makes SQLite STAT4 reprepare on step.
    let limit = PAGE_SIZE + 1;
    format!(
        "SELECT task_key, remote_task_id, operation_id, revision, mode, state,
                step_field, step_ordinal, updated_at
         FROM delivery_operations WHERE scope = ?1 AND category = ?2 {seek}{manual_filter}
         ORDER BY updated_at DESC, task_key DESC LIMIT {limit}"
    )
}

fn page_rows<'stmt>(
    stmt: &'stmt mut Statement<'_>,
    scope: &[u8],
    category: PendingCategory,
    after: Option<&PendingCursor>,
) -> rusqlite::Result<Rows<'stmt>> {
    let category = category.as_str();
    match after {
        Some(cursor) => stmt.query(params![scope, category, cursor.updated_at, cursor.task_key]),
        None => stmt.query(params![scope, category]),
    }
}
