use std::{collections::HashMap, fmt};

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::super::{
    DeliveryRecord, DeliverySource, DeliveryStore, DeliveryTask, StoreError, store, valid_key,
    validate_scope,
};
use super::Submission;
use crate::{
    config::RemoteTranscriptOrigin, provider::workspace_files::PromptFileAttemptLocator,
    storage::GoldBandPaths,
};

const PAGE_SIZE: usize = 50;
const MAX_CURSOR_TASK_KEY_BYTES: usize = 8192;

// A claim expires; its immutable local owner is already in the task. Exclude
// corrupt JSON from both index creation on an existing database and lookup.
const RUN_OWNER: &str =
    "json_extract(CAST(task AS TEXT), '$.owner.projectId', '$.owner.taskUuid', '$.owner.runUuid')";

pub(in crate::multica_delivery::local) fn index_run_owner(
    db: &rusqlite::Connection,
) -> Result<(), StoreError> {
    db.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS deliveries_run_owner ON deliveries({RUN_OWNER})
         WHERE json_valid(CAST(task AS TEXT));"
    ))?;
    Ok(())
}

// The store writes [] as a BLOB. Guard JSON functions so a damaged history yields
// NULL for this row instead of aborting the page or granting a retry.
const HAS_CREATED_SQL: &str = "CASE
    WHEN d.created=X'5B5D' THEN 0
    WHEN json_valid(CAST(d.created AS TEXT)) THEN
        CASE WHEN json_type(CAST(d.created AS TEXT))='array'
             THEN json_array_length(CAST(d.created AS TEXT)) > 0 END
    END AS has_created";

fn read_pending_submission(row: &Row<'_>) -> Result<(Submission, bool), StoreError> {
    let submission = Submission::read(row)?;
    let has_created = row.get("has_created").map_err(|_| StoreError::Corrupt)?;
    let resubmittable = submission.resubmittable(has_created);
    Ok((submission, resubmittable))
}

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

impl PendingScope {
    pub(crate) fn key(&self, task: &str) -> Result<Vec<u8>, StoreError> {
        store::scoped_task_key(&self.origin, &self.workspace_id, &self.runtime_id, task)
    }
}

/// Actionable local results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PendingCategory {
    /// A published result or an explicit missing-result notice.
    Draft,
    /// A failed or unknown submission not yet closed or acknowledged.
    Attention,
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
        let scope = &cursor.scope;
        if cursor.updated_at < 0
            || cursor.task_key.is_empty()
            || cursor.task_key.len() > MAX_CURSOR_TASK_KEY_BYTES
            || validate_scope(&scope.origin, &scope.workspace_id, &scope.runtime_id).is_err()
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
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub stale_after_change: bool,
    pub remote_task_id: String,
    /// Corruption is local to this task; its position remains usable for paging.
    pub submission: Result<Submission, StoreError>,
    /// Record eligibility only; not authorization to write.
    pub resubmittable: bool,
    pub updated_at: i64,
    /// The revision of the draft this row belongs to; a manual check expects it.
    pub revision: u64,
    pub missing_result: bool,
}

/// Conversation notice for a single claimed task. Never materializes the draft,
/// its attachment manifest, history of created resources, or output schema.
pub struct PendingRunState {
    pub task: DeliveryTask,
    pub source: DeliverySource,
    pub revision: u64,
    pub conclusion: Option<&'static str>,
    pub stale_after_change: bool,
    pub submission: Submission,
    /// Record eligibility only; not authorization to write.
    pub resubmittable: bool,
}

#[derive(Debug)]
pub struct PendingPage {
    pub items: Vec<PendingSummary>,
    pub next_cursor: Option<PendingCursor>,
}

/// The same local identity check applies to pending and settled rows. A damaged
/// row cannot link to a conversation or suppress the rest of a page.
fn bound_locator(
    row: &Row<'_>,
    scope: &PendingScope,
    remote_task_id: &str,
    issue_id: Option<&str>,
) -> Option<PromptFileAttemptLocator> {
    let task: DeliveryTask = store::decode(row.get_ref("task").ok()?.as_blob().ok()?).ok()?;
    let source: DeliverySource = store::decode(row.get_ref("source").ok()?.as_blob().ok()?).ok()?;
    (task.validate().is_ok()
        && task.remote_task_id == remote_task_id
        && task.owner.origin == scope.origin
        && task.owner.workspace_id == scope.workspace_id
        && task.owner.runtime_id == scope.runtime_id
        && issue_id.is_none_or(|issue| task.owner.issue_id.as_deref() == Some(issue))
        && source.validate(&task.owner))
    .then_some(source.locator)
}

/// A conversation can exist before any result is published.
pub struct BoardRunLink {
    pub locator: PromptFileAttemptLocator,
    pub delivery_revision: Option<u64>,
}

impl DeliveryStore {
    /// One primary-key read for an already bounded, de-duplicated board page.
    /// The caller pins the registration across this read. Links grant no authority.
    pub fn board_run_locators<'a>(
        paths: &GoldBandPaths,
        scope: &PendingScope,
        tasks: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Result<HashMap<String, BoardRunLink>, StoreError> {
        let mut requested = HashMap::new();
        for (remote, issue) in tasks {
            requested.insert(scope.key(remote)?, (remote, issue));
        }
        let mut links = HashMap::new();
        if requested.is_empty() {
            return Ok(links);
        }
        let Some(db) = store::read_only(paths.user_gold_band_dir().as_std_path())? else {
            return Ok(links);
        };
        let keys = vec!["?"; requested.len()].join(",");
        // Preserve session links even for reservations. Match pending_run_state's readable
        // states without selecting the result body or granting submission authority.
        let mut stmt = db.prepare(&format!(
            "SELECT d.task_key, d.task, d.source, d.revision, s.remote_task_id
             FROM deliveries d LEFT JOIN submissions s ON s.task_key=d.task_key
               AND s.scope=? AND s.manually_checked_at IS NULL
               AND s.state IN ('none','failed','unknown','accepted')
               AND d.result IS NOT NULL AND d.missing_result=0
             WHERE d.task_key IN ({keys})"
        ))?;
        let scope_key = scope_key(&scope.origin, &scope.workspace_id, &scope.runtime_id)?;
        let params = std::iter::once(&scope_key).chain(requested.keys());
        let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            if let Ok(key) = row.get_ref(0)?.as_blob()
                && let Some(&(remote, issue)) = requested.get(key)
                && let Some(locator) = bound_locator(row, scope, remote, Some(issue))
            {
                let submission_id = row.get_ref("remote_task_id")?.as_str().ok();
                let delivery_revision = row
                    .get::<_, u64>("revision")
                    .ok()
                    .filter(|_| submission_id == Some(remote));
                links.insert(
                    remote.to_owned(),
                    BoardRunLink {
                        locator,
                        delivery_revision,
                    },
                );
            }
        }
        Ok(links)
    }

    /// Run on a blocking worker. `current_scope` is a short read-only lookup, rechecked
    /// after any wait and the page read without holding the mutex across it. Hidden rows
    /// may shorten a page; only `next_cursor` signals more.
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
            let mut stmt = conn.prepare(&page_sql(category, after.is_some()))?;
            let mut rows = match after {
                Some(cursor) => stmt.query(params![&key, cursor.updated_at, cursor.task_key])?,
                None => stmt.query(params![&key])?,
            };
            // Count raw rows, not visible items. Even a fully hidden page must advance.
            for consumed in 1..=PAGE_SIZE {
                let Some(row) = rows.next()? else { break };
                let task_key = row
                    .get_ref("task_key")?
                    .as_blob()
                    .map_err(rusqlite::Error::from)?
                    .to_vec();
                let updated_at = row.get("updated_at")?;
                if let Some(item) = read_summary(row, &scope, &task_key, updated_at)? {
                    items.push(item);
                }
                if consumed == PAGE_SIZE {
                    boundary = rows.next()?.is_some().then_some((updated_at, task_key));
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

    /// Read-only lookup after a restart or claim removal. An ambiguous local
    /// identity is not a locator. Never infer a claim from a stored result.
    pub fn archived_run_state(
        &self,
        project_id: &str,
        task_uuid: &str,
        run_uuid: &str,
        mut current_scope: impl FnMut(&str) -> Option<PendingScope>,
    ) -> Result<Option<PendingRunState>, StoreError> {
        let key = {
            let db = self.connection()?;
            let mut statement = db.prepare(&format!(
                "SELECT task_key FROM deliveries INDEXED BY deliveries_run_owner
                 WHERE json_valid(CAST(task AS TEXT)) AND {RUN_OWNER}=json_array(?1,?2,?3) LIMIT 2"
            ))?;
            let mut rows = statement.query(params![project_id, task_uuid, run_uuid])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let key = row.get::<_, Vec<u8>>(0)?;
            if rows.next()?.is_some() {
                return Ok(None);
            }
            key
        };
        let [_, _, workspace, _, remote] = store::decode::<[String; 5]>(&key)?;
        let state = match self.pending_run_state(
            || {
                current_scope(&workspace)
                    .filter(|scope| scope.key(&remote).as_ref().ok() == Some(&key))
            },
            &remote,
        ) {
            // An old account, a changed registration or a mismatched binding must
            // not even expose the existence of an archived delivery.
            Err(StoreError::InvalidClaim) => return Ok(None),
            other => other?,
        };
        Ok(state
            .filter(|state| {
                let owner = &state.task.owner;
                owner.project_id == project_id
                    && owner.task_uuid == task_uuid
                    && owner.run_uuid == run_uuid
            })
            .map(|mut state| {
                state.resubmittable = false;
                state
            }))
    }

    /// Primary-key projection for the conversation, independent of list membership.
    pub fn pending_run_state(
        &self,
        mut current_scope: impl FnMut() -> Option<PendingScope>,
        remote_task_id: &str,
    ) -> Result<Option<PendingRunState>, StoreError> {
        let scope = current_scope().ok_or(StoreError::InvalidClaim)?;
        let key = scope.key(remote_task_id)?;
        let raw = self
            .connection()?
            .query_row(
                &format!(
                    "SELECT d.task, d.source, d.revision, d.missing_result,
                            json_extract(CAST(d.result AS TEXT), '$.conclusion'),
                            s.state, s.step, s.detail, s.updated_at, s.manually_checked_at,
                            {HAS_CREATED_SQL}
                     FROM deliveries d JOIN submissions s ON s.task_key=d.task_key
                     WHERE d.task_key=?1 AND s.remote_task_id=?2 AND s.manually_checked_at IS NULL
                       AND s.state IN ('none','failed','unknown','accepted')
                       AND (d.result IS NOT NULL OR d.missing_result=1)"
                ),
                params![key, remote_task_id],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, u64>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        read_pending_submission(row),
                    ))
                },
            )
            .optional()?;
        if current_scope().as_ref() != Some(&scope) {
            return Err(StoreError::InvalidClaim);
        }
        let Some((task, source, revision, missing, conclusion, submission)) = raw else {
            return Ok(None);
        };
        let task: DeliveryTask = store::decode(&task)?;
        let owner = &task.owner;
        if task.remote_task_id != remote_task_id
            || owner.origin != scope.origin
            || owner.workspace_id != scope.workspace_id
            || owner.runtime_id != scope.runtime_id
        {
            return Err(StoreError::InvalidClaim);
        }
        let source = store::decode_turn_source(&source, owner, revision, missing)?;
        if !source.validate(owner) {
            return Err(StoreError::InvalidSource);
        }
        let conclusion = match (missing, conclusion.as_deref()) {
            (true, None) => None,
            (false, Some("pass")) => Some("pass"),
            (false, Some("fail")) => Some("fail"),
            (false, Some("blocked")) => Some("blocked"),
            _ => return Err(StoreError::Corrupt),
        };
        let (submission, resubmittable) = submission?;
        Ok(Some(PendingRunState {
            task,
            source,
            revision,
            stale_after_change: submission.stale_after_change(),
            conclusion,
            submission,
            resubmittable,
        }))
    }

    /// Read one task through the current scope, no claim required, so it stays visible after restart.
    pub fn load_scoped(
        &self,
        mut current_scope: impl FnMut() -> Option<PendingScope>,
        remote_task_id: &str,
    ) -> Result<Option<DeliveryRecord>, StoreError> {
        let scope = current_scope().ok_or(StoreError::InvalidClaim)?;
        let key = scope.key(remote_task_id)?;
        let record = self.read(&key)?;
        if current_scope().as_ref() != Some(&scope) {
            return Err(StoreError::InvalidClaim);
        }
        let Some((raw, submission)) = record else {
            return Ok(None);
        };
        let record = raw.decode(submission)?;
        let owner = &record.task.owner;
        if owner.origin != scope.origin
            || owner.workspace_id != scope.workspace_id
            || owner.runtime_id != scope.runtime_id
            || record.task.remote_task_id != remote_task_id
        {
            return Err(StoreError::NotFound);
        }
        Ok(Some(record))
    }
}

fn read_summary(
    row: &Row<'_>,
    scope: &PendingScope,
    task_key: &[u8],
    updated_at: i64,
) -> Result<Option<PendingSummary>, StoreError> {
    let matches_key = |id: &str| -> Result<bool, StoreError> {
        Ok(valid_key(id) && scope.key(id)?.as_slice() == task_key)
    };
    // A submission without its draft row cannot be read or acknowledged.
    let Some(revision) = row.get::<_, Option<u64>>("revision")? else {
        return Ok(None);
    };
    // A pending turn has a submission row before it has a draft. Count it against
    // the page budget rather than walking arbitrary history looking for results.
    let missing_result: bool = row.get("missing_result")?;
    if row.get::<_, bool>("unpublished")? {
        return Ok(None);
    }
    let (remote_task_id, submission) = if let Ok(id) = row.get_ref("remote_task_id")?.as_str()
        && matches_key(id)?
    {
        (id.to_owned(), read_pending_submission(row))
    } else {
        // Re-encode a damaged projection with the authorized scope before exposing even the ID.
        let Ok([_, _, _, _, id]) = store::decode::<[String; 5]>(task_key) else {
            return Ok(None);
        };
        if !matches_key(&id)? {
            return Ok(None);
        }
        (id, Err(StoreError::Corrupt))
    };
    if submission.as_ref().is_ok_and(|(s, _)| s.settled()) {
        return Ok(None);
    }
    let locator = bound_locator(row, scope, &remote_task_id, None);
    let stale_after_change = submission
        .as_ref()
        .is_ok_and(|(s, _)| s.stale_after_change());
    let resubmittable = locator.is_some() && submission.as_ref().is_ok_and(|(_, allowed)| *allowed);
    Ok(Some(PendingSummary {
        project_id: locator.as_ref().map(|l| l.project_id.clone()),
        task_id: locator.as_ref().map(|l| l.task_id.clone()),
        run_id: locator.map(|l| l.run_id),
        stale_after_change,
        remote_task_id,
        submission: submission.map(|(submission, _)| submission),
        resubmittable,
        updated_at,
        revision,
        missing_result,
    }))
}

// The state is written literally so the query can serve from the partial index.
pub(in crate::multica_delivery::local) fn page_sql(
    category: PendingCategory,
    after: bool,
) -> String {
    let seek = if after {
        "AND (s.updated_at, s.task_key) < (?2, ?3)"
    } else {
        ""
    };
    // Merge two ordered index ranges: IN would sort the entire failed/unknown history.
    let select = |state: &str| {
        format!(
        "SELECT s.task_key, s.remote_task_id, s.state, s.step, s.detail, s.updated_at,
                s.manually_checked_at, d.revision, d.missing_result, d.task, d.source, {HAS_CREATED_SQL},
                (s.state='none' AND d.result IS NULL AND d.missing_result=0) AS unpublished
         FROM submissions s LEFT JOIN deliveries d ON d.task_key=s.task_key
         WHERE s.scope = ?1 AND s.state = '{state}' AND s.manually_checked_at IS NULL {seek}"
    )
    };
    let rows = match category {
        PendingCategory::Draft => select("none"),
        PendingCategory::Attention => {
            format!("{} UNION ALL {}", select("failed"), select("unknown"))
        }
    };
    format!(
        "{rows} ORDER BY s.updated_at DESC, s.task_key DESC LIMIT {}",
        PAGE_SIZE + 1
    )
}
