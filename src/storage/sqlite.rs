use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use tracing::warn;

use crate::acp::events::{AcpSessionMetadata, load_timeline_items};
use crate::runtime::{TaskOrigin, TaskState};
use crate::storage::read_json;

// ── global singleton ─────────────────────────────────────────────────

static SEARCH_INDEX: OnceLock<Arc<SearchIndex>> = OnceLock::new();

pub fn init_search_index(
    db_path: &Utf8Path,
    projects_dir: &Utf8Path,
) -> Result<Arc<SearchIndex>, rusqlite::Error> {
    let index = Arc::new(SearchIndex::open(db_path)?);

    let _ = SEARCH_INDEX.set(index.clone());
    index.start_maintenance(projects_dir);
    Ok(index)
}

pub fn search_index() -> Option<&'static Arc<SearchIndex>> {
    SEARCH_INDEX.get()
}

// ── attempt indexing context ─────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AttemptIndexContext {
    pub task_id: String,
    pub run_id: String,
    pub round_id: String,
    pub node_id: String,
    pub attempt_id: String,
    pub outer_node_id: Option<String>,
    pub outer_attempt_id: Option<String>,
}

#[derive(Debug)]
struct LoadedSessionIndexCandidate {
    attempt_dir: Utf8PathBuf,
    attempt_path: String,
    context: AttemptIndexContext,
    session_id: Option<String>,
    status: &'static str,
    title: String,
    created_at: String,
    updated_at: String,
    prompts: Vec<LoadedPromptIndexCandidate>,
}

#[derive(Debug)]
struct LoadedPromptIndexCandidate {
    id: String,
    prompt_id: Option<String>,
    timestamp: String,
    text: String,
    normalized_text: String,
}

/// Convenience: index an attempt with retry, using the global search index.
/// Call this from any `spawn_blocking` context after files are written.
/// No-op if the search index hasn't been initialized.
pub fn index_attempt_with_retry(attempt_dir: &Utf8Path, ctx: &AttemptIndexContext) {
    let Some(index) = search_index() else {
        return;
    };
    index.index_session_with_retry(attempt_dir, ctx);
}

/// Convenience: index a task with retry, using the global search index.
/// Reads `task.json` and `authoring/requirement.md` from `task_dir`.
/// No-op if the search index hasn't been initialized.
pub fn index_task_with_retry(task_dir: &Utf8Path, task_id: &str) {
    let Some(index) = search_index() else {
        return;
    };
    index.index_task_with_retry(task_dir, task_id);
}

/// Project the latest durable Task conversation activity into SQLite.
/// The canonical files must already have been written before this is called.
pub fn index_task_activity_with_retry(task_dir: &Utf8Path, task_id: &str, activity_at: &str) {
    let Some(index) = search_index() else {
        return;
    };
    index.index_task_activity_with_retry(task_dir, task_id, activity_at);
}

/// Read the lightweight activity projection for one canonical task root.
/// Missing or unavailable index rows are handled by the caller's canonical-ID fallback.
pub fn task_activities_in_task_root(task_root: &Utf8Path) -> Vec<TaskActivityIndexEntry> {
    let Some(index) = search_index() else {
        return Vec::new();
    };
    match index.task_activities_in_task_root(task_root) {
        Ok(entries) => entries,
        Err(error) => {
            warn!(%error, %task_root, "sqlite task activity query failed");
            Vec::new()
        }
    }
}

pub fn delete_task(task_dir: &Utf8Path) {
    let Some(index) = search_index() else {
        return;
    };
    if let Err(error) = index.delete_task(task_dir) {
        warn!("sqlite delete_task failed for {}: {:#}", task_dir, error);
    }
}

// ── SearchIndex ──────────────────────────────────────────────────────

const MAX_RETRIES: u32 = 3;
const RETRY_DELAYS_MS: [u64; 3] = [200, 500, 1500];
pub const SEARCH_INDEX_SCHEMA_VERSION: i32 = 7;
/// v6 库升级到 v7 仅新增 tasks.origin 列(ALTER ADD COLUMN,不触碰 FTS
/// 可搜索列),跳过 FTS 重建与 sessions 表重建。
const SEARCH_INDEX_ALTER_ONLY_SCHEMA_VERSION: i32 = 6;
const SEARCH_INDEX_FULL_REBUILD_SCHEMA_VERSION: i32 = 5;
const UNTRACKED_TASK_ACTIVITY_AT: &str = "1970-01-01T00:00:00Z";
const LEGACY_TASK_PROJECTION_REPAIR: &str = "legacy-task-uuid-and-forge-title";
const GENERATION_ORIGINS_SQL: &str = "origin IN ('forge','forge-trial')";
const GENERATION_TIME_SQL: &str = "coalesce(CAST(round((julianday(updated_at)-2440587.5)*86400000) AS INTEGER), -9223372036854775808)";
const GENERATION_SEQUENCE_SQL: &str = "CAST(substr(task_id,6) AS INTEGER)";
// A completed v1 feedback backfill already discovered all projects.
const FEEDBACK_PROJECT_DISCOVERY: &str = "feedback-task-summaries-v1";
const FEEDBACK_PENDING_PROJECT: &str = "feedback-task-project:";
const SEARCH_PENDING_ATTEMPTS: &str = "search-attempts-project:";
const FEEDBACK_ACTIVITY_SQL: &str = "CASE
    WHEN updated_at = '1970-01-01T00:00:00Z' THEN -9223372036854775808
    WHEN rtrim(trim(updated_at),'Z') <> ''
      AND rtrim(trim(updated_at),'Z') NOT GLOB '*[^0-9.]*'
      THEN CAST(CAST(rtrim(trim(updated_at),'Z') AS REAL) * 1000 AS INTEGER)
    ELSE coalesce(CAST(round((julianday(updated_at)-2440587.5)*86400000) AS INTEGER), -9223372036854775808)
END";
const FEEDBACK_TASK_PAGE_CAP: usize = 50;
const FEEDBACK_SHORT_SCAN_BATCH: usize = 256;
const FEEDBACK_SHORT_SCAN_BATCHES: usize = 8;

fn feedback_root_expression() -> &'static str {
    if cfg!(windows) {
        "replace(substr(task_path,1,length(task_path)-length(task_id)-1),char(92),'/') COLLATE NOCASE"
    } else {
        generation_root_expression()
    }
}

fn generation_root_expression() -> &'static str {
    if cfg!(windows) {
        "substr(task_path,1,length(task_path)-length(task_id)-1) COLLATE NOCASE"
    } else {
        "substr(task_path,1,length(task_path)-length(task_id)-1)"
    }
}

pub const GENERATION_HISTORY_PAGE_CAP: usize = 100;

#[derive(Debug, Clone, serde::Serialize, Deserialize)]
pub struct GenerationHistoryCursor {
    activity_millis: i64,
    sequence: i64,
    pub project_id: String,
    pub task_id: String,
}

pub struct GenerationHistoryCandidate {
    pub key: GenerationHistoryCursor,
    /// An unverified legacy row may locate a canonical header for browsing only.
    pub task_uuid: Option<String>,
    pub origin: String,
    pub title: String,
    pub description: String,
}

pub struct FeedbackTaskCandidate {
    pub key: GenerationHistoryCursor,
    pub task_uuid: Option<String>,
    pub title: String,
    pub last_activity_at: Option<String>,
}

pub struct FeedbackTaskPage {
    pub items: Vec<FeedbackTaskCandidate>,
    pub next: Option<GenerationHistoryCursor>,
}

enum FeedbackTaskFilter<'a> {
    Recent,
    TaskId(&'a str),
    Title(&'a str),
}

#[derive(Debug, Clone, Copy)]
enum ProjectIndexRepair {
    Tasks,
    Attempts,
}

impl ProjectIndexRepair {
    fn prefix(self) -> &'static str {
        match self {
            Self::Tasks => FEEDBACK_PENDING_PROJECT,
            Self::Attempts => SEARCH_PENDING_ATTEMPTS,
        }
    }

    fn key(self, project_id: &str) -> String {
        format!("{}{project_id}", self.prefix())
    }
}

fn is_numbered_task_id(id: &str) -> bool {
    id.strip_prefix("task-")
        .is_some_and(|seq| !seq.is_empty() && seq.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Best-effort SQLite search index for cross-session prompt/timeline retrieval.
///
/// **Consistency model**: files are the authoritative source. Writes to SQLite happen
/// *after* files are successfully written. DB write failures are retried up to
/// `MAX_RETRIES` times with fresh file reads each attempt, then silently dropped
/// (logged via `tracing::warn`). Deleting the DB file has zero impact on session
/// detail, recovery, or diagnostics — a lazy backfill can rebuild it.
///
/// **Thread safety**: the internal `Mutex<Connection>` is held only for the
/// duration of each insert/query, never across file I/O. All DB access should
/// go through `spawn_blocking`.
pub struct SearchIndex {
    conn: Mutex<Connection>,
}

impl SearchIndex {
    pub fn open(db_path: &Utf8Path) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(db_path.as_std_path())?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=3000;")?;
        let index = Self {
            conn: Mutex::new(conn),
        };
        index.ensure_schema()?;
        Ok(index)
    }

    // ── schema ──────────────────────────────────────────────────

    fn ensure_schema(&self) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().expect("search index lock poisoned");
        let schema_version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

        if schema_version != SEARCH_INDEX_SCHEMA_VERSION {
            warn!(
                "sqlite search index schema version mismatch (found {}, expected {})",
                schema_version, SEARCH_INDEX_SCHEMA_VERSION
            );
        }

        let mut task_schema_migrated = false;
        let tasks_table_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks')",
            [],
            |row| row.get(0),
        )?;
        if tasks_table_exists {
            let task_path_is_primary_key = {
                let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
                let columns = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(1)?, row.get::<_, i32>(5)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                columns
                    .iter()
                    .any(|(name, primary_key)| name == "task_path" && *primary_key > 0)
            };
            if !task_path_is_primary_key {
                task_schema_migrated = true;
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(
                    "DROP TRIGGER IF EXISTS tasks_ai;
                    DROP TRIGGER IF EXISTS tasks_ad;
                    DROP TRIGGER IF EXISTS tasks_au;
                    DROP TABLE IF EXISTS tasks_fts;
                    ALTER TABLE tasks RENAME TO tasks_legacy;
                    CREATE TABLE tasks (
                        task_id      TEXT NOT NULL,
                        task_path    TEXT NOT NULL PRIMARY KEY,
                        title        TEXT NOT NULL DEFAULT '',
                        description  TEXT NOT NULL DEFAULT '',
                        requirement_text TEXT NOT NULL DEFAULT '',
                        origin       TEXT NOT NULL DEFAULT '',
                        created_at   TEXT NOT NULL DEFAULT '',
                        updated_at   TEXT NOT NULL DEFAULT ''
                    );
                    INSERT OR REPLACE INTO tasks (
                        task_id, task_path, title, description, requirement_text, created_at, updated_at
                    )
                    SELECT task_id, task_path, title, description, requirement_text, created_at, updated_at
                    FROM tasks_legacy;
                    DROP TABLE tasks_legacy;",
                )?;
                tx.commit()?;
            }
        }

        // v7: tasks 新增 origin 列(任务来源标记,非 FTS 可搜索列)。
        // 结构化检测缺列 + ALTER ADD COLUMN:带常量默认值,元数据操作不
        // 重写行;与版本号无关,幂等。置于主键迁移之后,避免被表重建覆盖。
        if tasks_table_exists {
            let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
            let columns = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);
            if !columns.iter().any(|name| name == "task_uuid") {
                conn.execute_batch("ALTER TABLE tasks ADD COLUMN task_uuid TEXT;")?;
            }
            if !columns.iter().any(|name| name == "origin") {
                conn.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN origin TEXT NOT NULL DEFAULT '';",
                )?;
            }
        }

        let rebuild_task_fts = tasks_table_exists
            && schema_version != SEARCH_INDEX_SCHEMA_VERSION
            && schema_version != SEARCH_INDEX_ALTER_ONLY_SCHEMA_VERSION
            && schema_version != SEARCH_INDEX_FULL_REBUILD_SCHEMA_VERSION;
        if rebuild_task_fts && !task_schema_migrated {
            conn.execute_batch(
                "DROP TRIGGER IF EXISTS tasks_ai;
                DROP TRIGGER IF EXISTS tasks_ad;
                DROP TRIGGER IF EXISTS tasks_au;
                DROP TABLE IF EXISTS tasks_fts;",
            )?;
        }

        if tasks_table_exists && schema_version != SEARCH_INDEX_SCHEMA_VERSION {
            // Schema v6 narrows the FTS maintenance trigger to searchable
            // columns. Advancing only `updated_at` must not retokenize a
            // potentially large requirement body.
            conn.execute_batch("DROP TRIGGER IF EXISTS tasks_au;")?;
        }

        if schema_version != SEARCH_INDEX_SCHEMA_VERSION
            && schema_version != SEARCH_INDEX_ALTER_ONLY_SCHEMA_VERSION
            && schema_version != SEARCH_INDEX_FULL_REBUILD_SCHEMA_VERSION
        {
            conn.execute_batch(
                "DROP TRIGGER IF EXISTS session_prompts_ai;
                DROP TRIGGER IF EXISTS session_prompts_ad;
                DROP TRIGGER IF EXISTS session_prompts_au;
                DROP TABLE IF EXISTS session_prompts_fts;
                DROP TABLE IF EXISTS session_prompts;
                DROP TABLE IF EXISTS sessions;",
            )?;
        }

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS tasks (
                task_id      TEXT NOT NULL,
                task_uuid    TEXT,
                task_path    TEXT NOT NULL PRIMARY KEY,
                title        TEXT NOT NULL DEFAULT '',
                description  TEXT NOT NULL DEFAULT '',
                requirement_text TEXT NOT NULL DEFAULT '',
                origin       TEXT NOT NULL DEFAULT '',
                created_at   TEXT NOT NULL DEFAULT '',
                updated_at   TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS index_maintenance (
                name TEXT PRIMARY KEY, after_path TEXT
            );

            CREATE TABLE IF NOT EXISTS sessions (
                session_id   TEXT,
                attempt_path TEXT NOT NULL PRIMARY KEY,
                task_id      TEXT NOT NULL,
                run_id       TEXT NOT NULL,
                round_id     TEXT NOT NULL,
                node_id      TEXT NOT NULL,
                attempt_id   TEXT NOT NULL,
                outer_node_id     TEXT,
                outer_attempt_id  TEXT,
                title        TEXT,
                status       TEXT NOT NULL DEFAULT '',
                created_at   TEXT NOT NULL DEFAULT '',
                updated_at   TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS session_prompts (
                id            TEXT NOT NULL,
                attempt_path  TEXT NOT NULL,
                session_id    TEXT,
                prompt_id     TEXT,
                timestamp     TEXT NOT NULL DEFAULT '',
                text          TEXT NOT NULL DEFAULT '',
                normalized_text TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (attempt_path, id)
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS session_prompts_fts
                USING fts5(text, content=session_prompts, content_rowid=rowid);

            CREATE TRIGGER IF NOT EXISTS session_prompts_ai AFTER INSERT ON session_prompts BEGIN
                INSERT INTO session_prompts_fts(rowid, text) VALUES (new.rowid, new.text);
            END;
            CREATE TRIGGER IF NOT EXISTS session_prompts_ad AFTER DELETE ON session_prompts BEGIN
                INSERT INTO session_prompts_fts(session_prompts_fts, rowid, text) VALUES('delete', old.rowid, old.text);
            END;
            CREATE TRIGGER IF NOT EXISTS session_prompts_au AFTER UPDATE ON session_prompts BEGIN
                INSERT INTO session_prompts_fts(session_prompts_fts, rowid, text) VALUES('delete', old.rowid, old.text);
                INSERT INTO session_prompts_fts(rowid, text) VALUES (new.rowid, new.text);
            END;

            CREATE VIRTUAL TABLE IF NOT EXISTS tasks_fts
                USING fts5(
                    title,
                    description,
                    requirement_text,
                    content=tasks,
                    content_rowid=rowid,
                    tokenize='trigram'
                );

            CREATE TRIGGER IF NOT EXISTS tasks_ai AFTER INSERT ON tasks BEGIN
                INSERT INTO tasks_fts(rowid, title, description, requirement_text)
                VALUES (new.rowid, new.title, new.description, new.requirement_text);
            END;
            CREATE TRIGGER IF NOT EXISTS tasks_ad AFTER DELETE ON tasks BEGIN
                INSERT INTO tasks_fts(tasks_fts, rowid, title, description, requirement_text)
                VALUES('delete', old.rowid, old.title, old.description, old.requirement_text);
            END;
            CREATE TRIGGER IF NOT EXISTS tasks_au
            AFTER UPDATE OF title, description, requirement_text ON tasks BEGIN
                INSERT INTO tasks_fts(tasks_fts, rowid, title, description, requirement_text)
                VALUES('delete', old.rowid, old.title, old.description, old.requirement_text);
                INSERT INTO tasks_fts(rowid, title, description, requirement_text)
                VALUES (new.rowid, new.title, new.description, new.requirement_text);
            END;",
        )?;
        // No FTS or session rebuild: this index covers only the two generation origins.
        conn.execute_batch(&format!("CREATE INDEX IF NOT EXISTS tasks_generation_page ON tasks ({}, {GENERATION_TIME_SQL} DESC, {GENERATION_SEQUENCE_SQL} DESC, task_id DESC) WHERE {GENERATION_ORIGINS_SQL}", generation_root_expression()))?;
        // Cross-root browsing seeks by time/sequence before the project tie-break.
        // The root-first partial index above remains the seek path for a selected project.
        conn.execute_batch(&format!("CREATE INDEX IF NOT EXISTS tasks_generation_global_page ON tasks ({GENERATION_TIME_SQL} DESC, {GENERATION_SEQUENCE_SQL} DESC) WHERE {GENERATION_ORIGINS_SQL}"))?;
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS tasks_feedback_recent ON tasks ({FEEDBACK_ACTIVITY_SQL} DESC, {GENERATION_SEQUENCE_SQL} DESC);
             CREATE INDEX IF NOT EXISTS tasks_feedback_root ON tasks ({}, {FEEDBACK_ACTIVITY_SQL} DESC, {GENERATION_SEQUENCE_SQL} DESC, task_id DESC);
             CREATE INDEX IF NOT EXISTS tasks_feedback_id ON tasks (task_id);",
            feedback_root_expression(),
        ))?;
        if task_schema_migrated || rebuild_task_fts {
            conn.execute("INSERT INTO tasks_fts(tasks_fts) VALUES('rebuild')", [])?;
        }
        conn.execute_batch(&format!(
            "PRAGMA user_version = {};",
            SEARCH_INDEX_SCHEMA_VERSION
        ))?;
        Ok(())
    }

    // ── backfill ───────────────────────────────────────────────

    fn is_empty(&self) -> bool {
        let conn = self.conn.lock().expect("search index lock poisoned");
        conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM tasks) AND NOT EXISTS(SELECT 1 FROM sessions)",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false)
    }

    fn start_maintenance(self: &Arc<Self>, projects_dir: &Utf8Path) -> std::thread::JoinHandle<()> {
        let empty = self.is_empty();
        let index = Arc::clone(self);
        let projects = projects_dir.to_owned();
        std::thread::spawn(move || {
            if let Err(error) = index.repair_feedback_task_summaries(&projects, empty) {
                warn!(%error, "sqlite feedback task repair did not complete");
            }
            if !empty && index.needs_task_activity_backfill() {
                index.backfill_task_activities_from_disk(&projects);
            }
            if let Err(error) =
                index.repair_pending_projects(&projects, ProjectIndexRepair::Attempts)
            {
                warn!(%error, "sqlite attempt history repair did not complete");
            }
            if let Err(error) = index.repair_generation_history(&projects) {
                warn!(%error, "sqlite generation history repair did not complete");
            }
        })
    }

    pub fn feedback_tasks_ready(&self, project_ids: &[&str]) -> Result<bool, rusqlite::Error> {
        let conn = self.conn.lock().expect("search index lock poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM index_maintenance WHERE name=?1 AND after_path IS NULL)
                AND NOT EXISTS(SELECT 1 FROM index_maintenance
                    WHERE name IN (SELECT ?2 || value FROM json_each(?3)))",
            params![
                FEEDBACK_PROJECT_DISCOVERY,
                FEEDBACK_PENDING_PROJECT,
                serde_json::json!(project_ids).to_string()
            ],
            |row| row.get(0),
        )
    }

    fn repair_feedback_task_summaries(
        &self,
        projects: &Utf8Path,
        recover_attempts: bool,
    ) -> anyhow::Result<()> {
        let discovery = self.discover_projects_to_repair(projects, recover_attempts);
        let repair = self.repair_pending_projects(projects, ProjectIndexRepair::Tasks);
        discovery.and(repair)
    }

    fn discover_projects_to_repair(
        &self,
        projects: &Utf8Path,
        recover_attempts: bool,
    ) -> anyhow::Result<()> {
        if !recover_attempts && self.feedback_tasks_ready(&[])? {
            return Ok(());
        }
        let entries = match std::fs::read_dir(projects) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let mut project_ids = Vec::new();
        for entry in entries.into_iter().flatten() {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Ok(id) = entry.file_name().into_string()
            {
                project_ids.push(id);
            }
        }

        // Make discovery and its pending scope visible together, before any task or attempt writes.
        let mut conn = self.conn.lock().expect("search index lock poisoned");
        let tx = conn.transaction()?;
        {
            let mut pending = tx.prepare(
                "INSERT OR IGNORE INTO index_maintenance (name, after_path) VALUES (?1, ?2)",
            )?;
            for id in &project_ids {
                pending.execute(params![ProjectIndexRepair::Tasks.key(id), id])?;
                if recover_attempts {
                    pending.execute(params![ProjectIndexRepair::Attempts.key(id), id])?;
                }
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO index_maintenance (name, after_path) VALUES (?1, NULL)",
            [FEEDBACK_PROJECT_DISCOVERY],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn repair_pending_projects(
        &self,
        projects: &Utf8Path,
        repair: ProjectIndexRepair,
    ) -> anyhow::Result<()> {
        let project_ids = {
            let conn = self.conn.lock().expect("search index lock poisoned");
            let mut stmt = conn.prepare(
                "SELECT after_path FROM index_maintenance WHERE name GLOB ?1 ORDER BY name",
            )?;
            stmt.query_map([format!("{}*", repair.prefix())], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        let mut failure = None;
        for id in project_ids {
            if let Err(error) = self.repair_index_project(projects, &id, repair) {
                warn!(%error, project_id = %id, ?repair, "sqlite project index repair failed");
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    pub fn mark_feedback_project_pending(&self, project_id: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().expect("search index lock poisoned");
        conn.execute(
            "INSERT OR IGNORE INTO index_maintenance (name, after_path) VALUES (?1, ?2)",
            params![ProjectIndexRepair::Tasks.key(project_id), project_id],
        )?;
        Ok(())
    }

    pub fn repair_feedback_project(
        &self,
        projects: &Utf8Path,
        project_id: &str,
    ) -> anyhow::Result<()> {
        self.repair_index_project(projects, project_id, ProjectIndexRepair::Tasks)
    }

    fn repair_index_project(
        &self,
        projects: &Utf8Path,
        project_id: &str,
        repair: ProjectIndexRepair,
    ) -> anyhow::Result<()> {
        let project = Utf8Path::new(project_id);
        anyhow::ensure!(
            project.file_name() == Some(project_id),
            "invalid index project ID"
        );
        let tasks = projects.join(project).join("tasks");
        Self::walk_task_directories(&tasks, |task_dir, task_id| match repair {
            ProjectIndexRepair::Tasks => self.index_missing_task(task_dir, task_id),
            ProjectIndexRepair::Attempts => self.backfill_task_attempts(task_dir, task_id),
        })?;
        let conn = self.conn.lock().expect("search index lock poisoned");
        conn.execute(
            "DELETE FROM index_maintenance WHERE name=?1",
            [repair.key(project_id)],
        )?;
        Ok(())
    }

    fn walk_task_directories(
        tasks: &Utf8Path,
        mut visit: impl FnMut(&Utf8Path, &str) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let entries = match std::fs::read_dir(tasks) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(path) = to_utf8(entry.path()) else {
                continue;
            };
            let Some(id) = path.file_name() else {
                continue;
            };
            visit(&path, id)?;
        }
        Ok(())
    }

    /// The normal task lifecycle owns existing rows, including inserts that race this repair.
    fn index_missing_task(&self, task_dir: &Utf8Path, task_id: &str) -> anyhow::Result<()> {
        let exists: bool = {
            let conn = self.conn.lock().expect("search index lock poisoned");
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_path=?1)",
                [task_dir.as_str()],
                |row| row.get(0),
            )?
        };
        if !exists {
            self.write_task_index(task_dir, task_id, None, true)?;
        }
        Ok(())
    }

    /// One cursor for the upgrade, not a second copy of history. NULL means complete.
    /// Keep only one page of locators; release the DB connection before touching files.
    fn repair_generation_history(&self, projects_dir: &Utf8Path) -> anyhow::Result<()> {
        if !projects_dir.try_exists()? {
            return Ok(());
        }
        let root = projects_dir.canonicalize_utf8()?;
        let cursor = {
            let conn = self.conn.lock().expect("search index lock poisoned");
            conn.execute(
                "INSERT OR IGNORE INTO index_maintenance(name,after_path) VALUES (?1,'')",
                [LEGACY_TASK_PROJECTION_REPAIR],
            )?;
            conn.query_row(
                "SELECT after_path FROM index_maintenance WHERE name=?1",
                [LEGACY_TASK_PROJECTION_REPAIR],
                |r| r.get::<_, Option<String>>(0),
            )?
        };
        let Some(mut after) = cursor else {
            return Ok(());
        };
        let mut blocked = false;
        loop {
            let rows = {
                let conn = self.conn.lock().expect("search index lock poisoned");
                let mut stmt = conn.prepare("SELECT task_path, task_id, task_uuid FROM tasks WHERE task_path > ?1 ORDER BY task_path LIMIT 64")?;
                stmt.query_map([&after], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            let mut progress = None;
            for (path, id, indexed_uuid) in &rows {
                if let Err(error) = self.repair_generation_task(
                    projects_dir,
                    &root,
                    Utf8Path::new(path),
                    id,
                    indexed_uuid.as_deref(),
                ) {
                    // Continue this pass, but leave the durable cursor before the first failure.
                    blocked = true;
                    warn!(%id, %error, "legacy generation metadata not repaired");
                }
                if !blocked {
                    progress = Some(path);
                }
            }
            if progress.is_some() || (rows.is_empty() && !blocked) {
                let conn = self.conn.lock().expect("search index lock poisoned");
                if conn.execute(
                    "UPDATE index_maintenance SET after_path=?1 WHERE name=?2 AND after_path=?3",
                    params![progress, LEGACY_TASK_PROJECTION_REPAIR, after],
                )? == 0
                {
                    return Ok(()); // Another maintenance pass advanced the checkpoint.
                }
            }
            let Some((last, _, _)) = rows.into_iter().last() else {
                break;
            };
            after = last;
        }
        Ok(())
    }

    fn repair_generation_task(
        &self,
        projects: &Utf8Path,
        root: &Utf8Path,
        dir: &Utf8Path,
        id: &str,
        indexed_uuid: Option<&str>,
    ) -> anyhow::Result<()> {
        use crate::runtime::ForgeNaming;
        let Some(project) = dir.parent().and_then(Utf8Path::parent) else {
            return Ok(());
        };
        let Some(project_id) = project.file_name() else {
            return Ok(());
        };
        // Indexed locators aren't authoring authority. Reject other roots, aliases and links.
        if project.parent() != Some(projects)
            || dir != project.join("tasks").join(id)
            || dir.file_name() != Some(id)
            || id.contains(['/', '\\', ':'])
        {
            return Ok(());
        }
        let file = dir.join("task.json");
        let expected = root.join(project_id).join("tasks").join(id);
        let read = || -> anyhow::Result<Option<TaskState>> {
            let canonical = match file.canonicalize_utf8() {
                Ok(path) => path,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            anyhow::ensure!(
                canonical == expected.join("task.json"),
                "noncanonical task path"
            );
            let task: TaskState = read_json(&canonical)?;
            anyhow::ensure!(task.id == id, "task locator mismatch");
            Ok(Some(task))
        };
        let Some(first) = read()? else { return Ok(()) };
        let mut indexed_uuid = indexed_uuid;
        if let Some(stale) = indexed_uuid.filter(|uuid| Some(*uuid) != first.uuid.as_deref()) {
            // This row is demonstrably another instance. Preserve its text for raw search,
            // but withdraw its navigation identity even when replacement sources are unreadable.
            let changed = self.conn.lock().expect("search index lock poisoned").execute(
                "UPDATE tasks SET task_uuid=NULL WHERE task_path=?1 AND task_id=?2 AND task_uuid=?3",
                params![dir.as_str(), id, stale],
            )?;
            if changed == 0 {
                return Ok(());
            }
            indexed_uuid = None;
        }
        if first.origin.is_none() {
            // This only writes the rebuildable projection. CAS rejects a concurrent
            // canonical writer's index update; do not allocate a lock shard per ordinary task.
            return self.repair_task_search_identity(dir, &expected, &first, indexed_uuid);
        }
        let key = crate::execution_plan::authoring_lock_key(project_id, id);
        let _guard = crate::execution_plan::acquire_plan_write_wait(&key)?;
        let Some(mut task) = read()? else {
            return Ok(());
        };
        let Some(origin) = task.origin else {
            return Ok(());
        };
        // Origin is independently knowable, even if an old draft or title metadata is corrupt.
        self.conn
            .lock()
            .expect("search index lock poisoned")
            .execute(
                "UPDATE tasks SET origin=?1 WHERE task_path=?2 AND task_id=?3 AND origin<>?1 AND (task_uuid IS NULL OR task_uuid IS ?4)",
                params![origin.as_str(), dir.as_str(), id, task.uuid],
            )?;
        if origin == TaskOrigin::Forge && task.forge_naming.is_none() {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Ownership {
                title_auto_generated: bool,
            }
            #[derive(Deserialize)]
            struct ArchivedName {
                name: Option<String>,
            }
            fn optional<T: serde::de::DeserializeOwned>(
                path: Utf8PathBuf,
            ) -> anyhow::Result<Option<T>> {
                match path.canonicalize_utf8() {
                    Ok(canonical) => {
                        anyhow::ensure!(canonical == path, "noncanonical authoring path");
                        let reader = std::io::BufReader::new(std::fs::File::open(&canonical)?);
                        Ok(Some(serde_json::from_reader(reader)?))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e.into()),
                }
            }
            let metadata: Option<Ownership> =
                optional(expected.join("authoring/conversation.json"))?;
            let naming = ForgeNaming::from_legacy_title(
                task.title.clone(),
                metadata.map(|m| m.title_auto_generated),
            );
            if matches!(naming, ForgeNaming::Automatic { .. }) {
                let draft: Option<ArchivedName> =
                    optional(crate::forge::archive::spec_archive_path(&expected))?;
                task.title = naming.effective_title(
                    task.title.as_deref(),
                    draft.as_ref().and_then(|d| d.name.as_deref()),
                );
            }
            task.forge_naming = Some(naming);
            crate::storage::write_json(&expected.join("task.json"), &task)?;
        }
        // Never INSERT/resurrect a deleted row. Touch FTS only when the title changed;
        // preserve requirement/description/activity even if their source files are unavailable.
        if indexed_uuid != task.uuid.as_deref() {
            return self.repair_task_search_identity(dir, &expected, &task, indexed_uuid);
        }
        let conn = self.conn.lock().expect("search index lock poisoned");
        let title = task.title.as_deref().unwrap_or("");
        conn.execute(
            "UPDATE tasks SET title=?1 WHERE task_path=?2 AND task_id=?3 AND title<>?1 AND task_uuid IS ?4",
            params![title, dir.as_str(), id, indexed_uuid],
        )?;
        Ok(())
    }

    /// Don't attach a new identity to an old preview merely because its path/title match.
    /// Reconstruct the *complete* searchable inputs for one row before publishing the UUID.
    fn repair_task_search_identity(
        &self,
        dir: &Utf8Path,
        canonical: &Utf8Path,
        task: &TaskState,
        indexed_uuid: Option<&str>,
    ) -> anyhow::Result<()> {
        use std::io::Read;
        const MAX_REPAIR_BODY_BYTES: u64 = 1024 * 1024;
        let Some(uuid) = task.uuid.as_deref().filter(|id| !id.trim().is_empty()) else {
            return Ok(());
        };
        if indexed_uuid == Some(uuid) {
            return Ok(());
        }
        let path = canonical.join("authoring").join("requirement.md");
        anyhow::ensure!(
            path.canonicalize_utf8()? == path,
            "noncanonical requirement"
        );
        let mut body = String::new();
        std::fs::File::open(&path)?
            .take(MAX_REPAIR_BODY_BYTES + 1)
            .read_to_string(&mut body)?;
        anyhow::ensure!(
            body.len() as u64 <= MAX_REPAIR_BODY_BYTES,
            "requirement exceeds startup repair budget"
        );
        // The ordinary-task path has no authoring writes. If the source changed while
        // sampling, leave it for the current writer or another maintenance pass.
        let task_file = canonical.join("task.json");
        anyhow::ensure!(
            task_file.canonicalize_utf8()? == task_file,
            "noncanonical task"
        );
        let current: TaskState = read_json(&task_file)?;
        anyhow::ensure!(
            current.id == task.id
                && current.uuid == task.uuid
                && current.title == task.title
                && current.description == task.description
                && current.origin == task.origin,
            "task changed during index repair"
        );
        let conn = self.conn.lock().expect("search index lock poisoned");
        let Some(bytes) = conn.query_row("SELECT octet_length(requirement_text) FROM tasks WHERE task_path=?1 AND task_id=?2 AND task_uuid IS ?3", params![dir.as_str(),task.id,indexed_uuid], |r| r.get::<_,u64>(0)).optional()? else { return Ok(()) };
        anyhow::ensure!(
            bytes <= MAX_REPAIR_BODY_BYTES,
            "indexed requirement exceeds startup repair budget"
        );
        let title = task.title.as_deref().unwrap_or("");
        let description = task.description.as_deref().unwrap_or("");
        let origin = task.origin.map(|o| o.as_str()).unwrap_or("");
        let fields = params![
            uuid,
            origin,
            title,
            description,
            body,
            dir.as_str(),
            task.id,
            indexed_uuid
        ];
        if conn.execute("UPDATE tasks SET task_uuid=?1,origin=?2 WHERE task_path=?6 AND task_id=?7 AND task_uuid IS ?8 AND title=?3 AND description=?4 AND requirement_text=?5", fields)? == 0 {
            conn.execute("UPDATE tasks SET task_uuid=?1,origin=?2,title=?3,description=?4,requirement_text=?5 WHERE task_path=?6 AND task_id=?7 AND task_uuid IS ?8", fields)?;
        }
        Ok(())
    }

    fn needs_task_activity_backfill(&self) -> bool {
        let conn = self.conn.lock().expect("search index lock poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE updated_at = '')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(true)
    }

    fn backfill_task_activities_from_disk(&self, projects_dir: &Utf8Path) {
        if let Err(error) = self.backfill_task_activities_from_disk_strict(projects_dir) {
            warn!(error = %error, "sqlite Task activity backfill did not complete");
        }
    }

    fn backfill_task_activities_from_disk_strict(
        &self,
        projects_dir: &Utf8Path,
    ) -> anyhow::Result<()> {
        if !projects_dir.is_dir() {
            return Ok(());
        }
        for project_entry in std::fs::read_dir(projects_dir.as_std_path())? {
            let project_entry = project_entry?;
            let Some(tasks_dir) = to_utf8(project_entry.path().join("tasks")) else {
                continue;
            };
            if !tasks_dir.is_dir() {
                continue;
            }
            for task_entry in std::fs::read_dir(tasks_dir.as_std_path())? {
                let task_entry = task_entry?;
                let Some(task_dir) = to_utf8(task_entry.path()) else {
                    continue;
                };
                if !task_dir.is_dir() || !task_dir.join("task.json").exists() {
                    continue;
                }
                let Some(task_id) = file_name(&task_dir) else {
                    continue;
                };
                let metadata = read_task_activity_metadata(&task_dir);
                let activity = metadata
                    .as_ref()
                    .and_then(|m| m.last_activity_at.as_deref().or(m.created_at.as_deref()));
                self.index_task_activity(
                    &task_dir,
                    task_id,
                    activity.unwrap_or(UNTRACKED_TASK_ACTIVITY_AT),
                )?;
            }
        }
        Ok(())
    }

    pub fn rebuild_from_disk(&self, projects_dir: &Utf8Path) -> anyhow::Result<()> {
        {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow::anyhow!("search index lock poisoned"))?;
            let transaction = conn.unchecked_transaction()?;
            transaction.execute("DELETE FROM session_prompts", [])?;
            transaction.execute("DELETE FROM sessions", [])?;
            transaction.execute("DELETE FROM tasks", [])?;
            transaction.commit()?;
        }
        self.backfill_from_disk_strict(projects_dir)?;
        // An explicit rebuild can discover files that weren't indexed during the upgrade.
        self.conn
            .lock()
            .expect("search index lock poisoned")
            .execute(
                "DELETE FROM index_maintenance WHERE name=?1",
                [LEGACY_TASK_PROJECTION_REPAIR],
            )?;
        self.repair_generation_history(projects_dir)
    }

    fn backfill_from_disk_strict(&self, projects_dir: &Utf8Path) -> anyhow::Result<()> {
        if !projects_dir.is_dir() {
            return Ok(());
        }
        for project_entry in std::fs::read_dir(projects_dir.as_std_path())? {
            let project_entry = project_entry?;
            let Some(tasks_dir) = to_utf8(project_entry.path().join("tasks")) else {
                continue;
            };
            if !tasks_dir.is_dir() {
                continue;
            }
            for task_entry in std::fs::read_dir(tasks_dir.as_std_path())? {
                let task_entry = task_entry?;
                let Some(task_dir) = to_utf8(task_entry.path()) else {
                    continue;
                };
                if !task_dir.is_dir() {
                    continue;
                }
                let Some(task_id) = file_name(&task_dir) else {
                    continue;
                };
                self.index_task(&task_dir, task_id)?;
                self.backfill_task_attempts(&task_dir, task_id)?;
            }
        }
        Ok(())
    }

    fn backfill_task_attempts(&self, task_dir: &Utf8Path, task_id: &str) -> anyhow::Result<()> {
        let runs_dir = task_dir.join("runs");
        if !runs_dir.is_dir() {
            return Ok(());
        }
        for run_entry in std::fs::read_dir(runs_dir.as_std_path())? {
            let run_entry = run_entry?;
            let Some(run_dir) = to_utf8(run_entry.path()) else {
                continue;
            };
            if !run_dir.is_dir() {
                continue;
            }
            let Some(run_id) = file_name(&run_dir) else {
                continue;
            };

            let rounds_dir = run_dir.join("rounds");
            if !rounds_dir.is_dir() {
                continue;
            }
            for round_entry in std::fs::read_dir(rounds_dir.as_std_path())? {
                let round_entry = round_entry?;
                let Some(round_dir) = to_utf8(round_entry.path()) else {
                    continue;
                };
                if !round_dir.is_dir() {
                    continue;
                }
                let Some(round_id) = file_name(&round_dir) else {
                    continue;
                };

                let nodes_dir = round_dir.join("nodes");
                if !nodes_dir.is_dir() {
                    continue;
                }
                for node_entry in std::fs::read_dir(nodes_dir.as_std_path())? {
                    let node_entry = node_entry?;
                    let Some(node_dir) = to_utf8(node_entry.path()) else {
                        continue;
                    };
                    if !node_dir.is_dir() {
                        continue;
                    }
                    let Some(node_id) = file_name(&node_dir) else {
                        continue;
                    };

                    for attempt_entry in std::fs::read_dir(node_dir.as_std_path())? {
                        let attempt_entry = attempt_entry?;
                        let Some(attempt_dir) = to_utf8(attempt_entry.path()) else {
                            continue;
                        };
                        if !attempt_dir.is_dir() {
                            continue;
                        }
                        if !attempt_dir.join("acp.snapshot.json").exists() {
                            continue;
                        }
                        let Some(attempt_id) = file_name(&attempt_dir) else {
                            continue;
                        };
                        let ctx = AttemptIndexContext {
                            task_id: task_id.to_string(),
                            run_id: run_id.to_string(),
                            round_id: round_id.to_string(),
                            node_id: node_id.to_string(),
                            attempt_id: attempt_id.to_string(),
                            outer_node_id: None,
                            outer_attempt_id: None,
                        };
                        self.index_session(&attempt_dir, &ctx)?;
                    }
                }
            }
        }
        Ok(())
    }

    // ── index with retry ────────────────────────────────────────

    /// Index a session attempt. Each retry re-reads `acp.snapshot.json` and
    /// `acp.timeline.jsonl` fresh from disk, so the write always uses the
    /// latest state even if the session was still streaming during earlier
    /// attempts.
    pub fn index_session_with_retry(&self, attempt_dir: &Utf8Path, ctx: &AttemptIndexContext) {
        for attempt in 0..MAX_RETRIES {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(RETRY_DELAYS_MS[attempt as usize]));
            }
            match self.index_session(attempt_dir, ctx) {
                Ok(()) => return,
                Err(e) => {
                    warn!(
                        "sqlite index_session failed (attempt {}/{}): {:#}",
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                }
            }
        }
    }

    fn index_session(
        &self,
        attempt_dir: &Utf8Path,
        ctx: &AttemptIndexContext,
    ) -> Result<(), rusqlite::Error> {
        let candidate = load_session_index_candidate(attempt_dir, ctx);
        self.commit_session_index_candidate(candidate)
    }

    fn commit_session_index_candidate(
        &self,
        candidate: LoadedSessionIndexCandidate,
    ) -> Result<(), rusqlite::Error> {
        let LoadedSessionIndexCandidate {
            attempt_dir,
            attempt_path,
            context,
            session_id,
            status,
            title,
            created_at,
            updated_at,
            prompts,
        } = candidate;
        let conn = self.conn.lock().expect("search index lock poisoned");
        if !attempt_dir.is_dir() {
            return Ok(());
        }
        let tx = conn.unchecked_transaction()?;

        tx.execute(
            "INSERT INTO sessions
                (session_id, attempt_path, task_id, run_id, round_id,
                 node_id, attempt_id, outer_node_id, outer_attempt_id,
                 title, status, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(attempt_path) DO UPDATE SET
                session_id=excluded.session_id,
                title=excluded.title,
                status=excluded.status,
                updated_at=excluded.updated_at",
            params![
                session_id,
                attempt_path,
                context.task_id,
                context.run_id,
                context.round_id,
                context.node_id,
                context.attempt_id,
                context.outer_node_id,
                context.outer_attempt_id,
                title,
                status,
                created_at,
                updated_at,
            ],
        )?;

        for prompt in prompts {
            tx.execute(
                "INSERT INTO session_prompts
                    (id, attempt_path, session_id, prompt_id, timestamp, text, normalized_text)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(attempt_path, id) DO UPDATE SET
                    session_id=excluded.session_id,
                    text=excluded.text,
                    normalized_text=excluded.normalized_text",
                params![
                    prompt.id,
                    attempt_path,
                    session_id,
                    prompt.prompt_id,
                    prompt.timestamp,
                    prompt.text,
                    prompt.normalized_text,
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    // ── search ──────────────────────────────────────────────────

    pub fn search_prompts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PromptSearchResult>, rusqlite::Error> {
        let conn = self.conn.lock().expect("search index lock poisoned");
        let normalized = normalize_for_search(query);
        let mut stmt = conn.prepare(
            "SELECT sp.id, sp.session_id, sp.prompt_id, sp.timestamp, sp.text,
                    s.attempt_path, s.task_id, s.run_id, s.round_id, s.node_id,
                    s.attempt_id, s.outer_node_id, s.outer_attempt_id, s.title
             FROM session_prompts_fts fts
             JOIN session_prompts sp ON fts.rowid = sp.rowid
             JOIN sessions s ON s.attempt_path = sp.attempt_path
             WHERE session_prompts_fts MATCH ?1
             ORDER BY rank
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![normalized, limit as i64], |row| {
            Ok(PromptSearchResult {
                prompt_event_id: row.get(0)?,
                session_id: row.get(1)?,
                prompt_id: row.get(2)?,
                timestamp: row.get(3)?,
                text: row.get(4)?,
                attempt_path: row.get(5)?,
                task_id: row.get(6)?,
                run_id: row.get(7)?,
                round_id: row.get(8)?,
                node_id: row.get(9)?,
                attempt_id: row.get(10)?,
                outer_node_id: row.get(11)?,
                outer_attempt_id: row.get(12)?,
                session_title: row.get(13)?,
            })
        })?;
        rows.collect()
    }

    // ── task indexing ──────────────────────────────────────────

    pub fn index_task_with_retry(&self, task_dir: &Utf8Path, task_id: &str) {
        for attempt in 0..MAX_RETRIES {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(RETRY_DELAYS_MS[attempt as usize]));
            }
            match self.index_task(task_dir, task_id) {
                Ok(()) => return,
                Err(e) => {
                    warn!(
                        "sqlite index_task failed (attempt {}/{}): {:#}",
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                }
            }
        }
    }

    pub fn index_task_activity_with_retry(
        &self,
        task_dir: &Utf8Path,
        task_id: &str,
        activity_at: &str,
    ) {
        for attempt in 0..MAX_RETRIES {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(RETRY_DELAYS_MS[attempt as usize]));
            }
            match self.index_task_activity(task_dir, task_id, activity_at) {
                Ok(()) => return,
                Err(e) => {
                    warn!(
                        "sqlite index_task_activity failed (attempt {}/{}): {:#}",
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                }
            }
        }
    }

    fn index_task(&self, task_dir: &Utf8Path, task_id: &str) -> Result<(), rusqlite::Error> {
        self.index_task_with_optional_activity(task_dir, task_id, None)
    }

    #[cfg(test)]
    fn index_task_with_activity(
        &self,
        task_dir: &Utf8Path,
        task_id: &str,
        activity_at: &str,
    ) -> Result<(), rusqlite::Error> {
        self.index_task_activity(task_dir, task_id, activity_at)
    }

    fn index_task_activity(
        &self,
        task_dir: &Utf8Path,
        task_id: &str,
        activity_at: &str,
    ) -> Result<(), rusqlite::Error> {
        let task_path = task_dir.to_string();
        {
            let mut conn = self.conn.lock().expect("search index lock poisoned");
            let tx = conn.transaction()?;
            let existing_activity_at = tx
                .query_row(
                    "SELECT updated_at FROM tasks WHERE task_path = ?1",
                    params![&task_path],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let Some(existing_activity_at) = existing_activity_at else {
                tx.commit()?;
                drop(conn);
                return self.index_task_with_optional_activity(
                    task_dir,
                    task_id,
                    Some(activity_at),
                );
            };
            let updated_at = latest_task_activity(
                (!existing_activity_at.is_empty()).then_some(existing_activity_at.as_str()),
                Some(activity_at),
            )
            .unwrap_or(UNTRACKED_TASK_ACTIVITY_AT);
            if updated_at != existing_activity_at {
                tx.execute(
                    "UPDATE tasks SET updated_at = ?1 WHERE task_path = ?2",
                    params![updated_at, &task_path],
                )?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    fn index_task_with_optional_activity(
        &self,
        task_dir: &Utf8Path,
        task_id: &str,
        activity_at: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        self.write_task_index(task_dir, task_id, activity_at, false)
    }

    fn write_task_index(
        &self,
        task_dir: &Utf8Path,
        task_id: &str,
        activity_at: Option<&str>,
        missing_only: bool,
    ) -> Result<(), rusqlite::Error> {
        let task_path = task_dir.to_string();
        let task: Option<TaskState> = read_json(&task_dir.join("task.json")).ok();
        if missing_only && task.as_ref().is_none_or(|task| task.id != task_id) {
            return Ok(());
        }
        let activity_metadata = read_task_activity_metadata(task_dir);
        let requirement_text = std::fs::read_to_string(
            task_dir
                .join("authoring")
                .join("requirement.md")
                .as_std_path(),
        )
        .unwrap_or_default();

        let (title, description) = task
            .as_ref()
            .map(|t| {
                (
                    t.title.as_deref().unwrap_or(""),
                    t.description.as_deref().unwrap_or(""),
                )
            })
            .unwrap_or(("", ""));
        let origin = task
            .as_ref()
            .and_then(|t| t.origin)
            .map(task_origin_index_value)
            .unwrap_or_default();

        let conn = self.conn.lock().expect("search index lock poisoned");
        let existing = conn
            .query_row(
                "SELECT created_at, updated_at FROM tasks WHERE task_path = ?1",
                params![&task_path],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let metadata_created_at = activity_metadata
            .as_ref()
            .and_then(|metadata| metadata.created_at.as_deref());
        let metadata_activity_at = activity_metadata
            .as_ref()
            .and_then(|metadata| metadata.last_activity_at.as_deref())
            .or(metadata_created_at);
        let incoming_activity_at = activity_at.or(metadata_activity_at);
        let created_at = existing
            .as_ref()
            .map(|(created_at, _)| created_at.as_str())
            .filter(|value| !value.is_empty() && *value != UNTRACKED_TASK_ACTIVITY_AT)
            .or(metadata_created_at)
            .or(incoming_activity_at)
            .unwrap_or(UNTRACKED_TASK_ACTIVITY_AT);
        let existing_activity_at = existing
            .as_ref()
            .map(|(_, updated_at)| updated_at.as_str())
            .filter(|value| !value.is_empty());
        let updated_at = latest_task_activity(existing_activity_at, incoming_activity_at)
            .unwrap_or(UNTRACKED_TASK_ACTIVITY_AT);
        let conflict = if missing_only {
            "DO NOTHING"
        } else {
            "DO UPDATE SET
                task_id=excluded.task_id,
                task_uuid=excluded.task_uuid,
                title=excluded.title,
                description=excluded.description,
                requirement_text=excluded.requirement_text,
                origin=excluded.origin,
                updated_at=excluded.updated_at"
        };
        conn.execute(
            &format!("INSERT INTO tasks (task_id, task_path, title, description, requirement_text, origin, created_at, updated_at, task_uuid)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(task_path) {conflict}"),
            params![
                task_id,
                task_path,
                title,
                description,
                requirement_text,
                origin,
                created_at,
                updated_at,
                task.as_ref().and_then(|t| t.uuid.as_deref()),
            ],
        )?;
        Ok(())
    }

    pub fn task_activities_in_task_root(
        &self,
        task_root: &Utf8Path,
    ) -> Result<Vec<TaskActivityIndexEntry>, rusqlite::Error> {
        let task_path_prefix = format!(
            "{}{}",
            task_root.as_str().trim_end_matches(['/', '\\']),
            std::path::MAIN_SEPARATOR
        );
        let conn = self.conn.lock().expect("search index lock poisoned");
        let scope = if cfg!(windows) {
            "substr(task_path, 1, length(?1)) = ?1 COLLATE NOCASE"
        } else {
            "substr(task_path, 1, length(?1)) = ?1"
        };
        let sql = format!(
            "SELECT task_id, task_path, updated_at
             FROM tasks
             WHERE {scope}
             ORDER BY updated_at DESC, task_id DESC"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(params![task_path_prefix], |row| {
            Ok(TaskActivityIndexEntry {
                task_id: row.get(0)?,
                task_path: row.get(1)?,
                updated_at: row.get(2)?,
            })
        })?;
        rows.collect()
    }

    /// Feedback only projects the task header. No session, run or requirement content is read.
    pub fn feedback_task_candidates(
        &self,
        roots: &std::collections::BTreeMap<String, String>,
        query: &str,
        before: Option<&GenerationHistoryCursor>,
        limit: usize,
    ) -> Result<FeedbackTaskPage, rusqlite::Error> {
        if roots.is_empty() {
            return Ok(FeedbackTaskPage {
                items: Vec::new(),
                next: None,
            });
        }
        let root_rows: serde_json::Map<_, _> = roots
            .iter()
            .map(|(project_id, root)| {
                let root = if cfg!(windows) {
                    root.replace('\\', "/")
                } else {
                    root.clone()
                };
                (project_id.clone(), root.into())
            })
            .collect();
        let roots_json = serde_json::Value::Object(root_rows).to_string();
        let limit = limit.clamp(1, FEEDBACK_TASK_PAGE_CAP);
        let query = normalize_for_search(query);
        let terms: Vec<_> = query.split_whitespace().collect();
        let title_filter;
        let filter = if query.is_empty() {
            Some(FeedbackTaskFilter::Recent)
        } else if is_numbered_task_id(&query) {
            Some(FeedbackTaskFilter::TaskId(&query))
        } else if terms.iter().all(|term| term.chars().count() >= 3) {
            title_filter = format!("title : ({})", compile_literal_fts_query(&terms));
            Some(FeedbackTaskFilter::Title(&title_filter))
        } else {
            None
        };
        if let Some(filter) = filter {
            let mut items = self.read_feedback_task_candidates(
                &roots_json,
                roots.len(),
                filter,
                before,
                limit + 1,
            )?;
            let next = (items.len() > limit).then(|| items[limit - 1].key.clone());
            items.truncate(limit);
            return Ok(FeedbackTaskPage { items, next });
        }

        // FTS5's trigram tokenizer has no postings for one- or two-character terms.
        // Scan at most this request's budget, releasing the SQLite lock after each chunk.
        let mut items = Vec::with_capacity(limit);
        let mut last_inspected = before.cloned();
        for _ in 0..FEEDBACK_SHORT_SCAN_BATCHES {
            let rows = self.read_feedback_task_candidates(
                &roots_json,
                roots.len(),
                FeedbackTaskFilter::Recent,
                last_inspected.as_ref(),
                FEEDBACK_SHORT_SCAN_BATCH + 1,
            )?;
            let has_more = rows.len() > FEEDBACK_SHORT_SCAN_BATCH;
            let mut rows = rows.into_iter().take(FEEDBACK_SHORT_SCAN_BATCH).peekable();
            while let Some(row) = rows.next() {
                last_inspected = Some(row.key.clone());
                let title = normalize_for_search(&row.title);
                if terms
                    .iter()
                    .all(|term| title.contains(term) || row.key.task_id.contains(term))
                {
                    items.push(row);
                    if items.len() == limit {
                        let next = (has_more || rows.peek().is_some())
                            .then_some(last_inspected)
                            .flatten();
                        return Ok(FeedbackTaskPage { items, next });
                    }
                }
            }
            if !has_more {
                return Ok(FeedbackTaskPage { items, next: None });
            }
        }
        Ok(FeedbackTaskPage {
            items,
            next: last_inspected,
        })
    }

    fn read_feedback_task_candidates(
        &self,
        roots_json: &str,
        root_count: usize,
        filter: FeedbackTaskFilter<'_>,
        before: Option<&GenerationHistoryCursor>,
        limit: usize,
    ) -> Result<Vec<FeedbackTaskCandidate>, rusqlite::Error> {
        let root = feedback_root_expression();
        let separator_path = if cfg!(windows) {
            "replace(task_path,char(92),'/')"
        } else {
            "task_path"
        };
        let (from, search, text) = match filter {
            FeedbackTaskFilter::Recent if root_count == 1 => (
                "roots CROSS JOIN tasks t INDEXED BY tasks_feedback_root",
                "",
                None,
            ),
            FeedbackTaskFilter::Recent => (
                "tasks t INDEXED BY tasks_feedback_recent CROSS JOIN roots",
                "",
                None,
            ),
            FeedbackTaskFilter::TaskId(id) => ("tasks t JOIN roots", "AND task_id = ?2", Some(id)),
            FeedbackTaskFilter::Title(fts) => (
                "tasks t JOIN roots",
                "AND t.rowid IN (SELECT rowid FROM tasks_fts WHERE tasks_fts MATCH ?2)",
                Some(fts),
            ),
        };
        let seek = if before.is_some() {
            format!("AND {FEEDBACK_ACTIVITY_SQL} <= ?3
                AND ({FEEDBACK_ACTIVITY_SQL},{GENERATION_SEQUENCE_SQL},project_id,task_id) < (?3,?4,?5,?6)")
        } else {
            String::new()
        };
        let tie = if root_count == 1 {
            ""
        } else {
            "project_id DESC,"
        };
        let sql = format!("WITH roots(project_id,root) AS MATERIALIZED (SELECT key,value FROM json_each(?1))
            SELECT project_id, task_id, {FEEDBACK_ACTIVITY_SQL}, {GENERATION_SEQUENCE_SQL}, title, task_uuid
            FROM {from} ON {root} = roots.root
            WHERE task_id GLOB 'task-[0-9]*' AND substr(task_id,6) NOT GLOB '*[^0-9]*'
                AND substr({separator_path},-length(task_id)-1) = '/' || task_id {search} {seek}
            ORDER BY {FEEDBACK_ACTIVITY_SQL} DESC,{GENERATION_SEQUENCE_SQL} DESC,{tie}task_id DESC LIMIT ?7");
        let conn = self.conn.lock().expect("search index lock poisoned");
        let mut stmt = conn.prepare_cached(&sql)?;
        stmt.query_map(
            params![
                roots_json,
                text,
                before.map(|key| key.activity_millis),
                before.map(|key| key.sequence),
                before.map(|key| &key.project_id),
                before.map(|key| &key.task_id),
                limit as i64,
            ],
            |row| {
                let millis = row.get::<_, i64>(2)?;
                Ok(FeedbackTaskCandidate {
                    key: GenerationHistoryCursor {
                        project_id: row.get(0)?,
                        task_id: row.get(1)?,
                        activity_millis: millis,
                        sequence: row.get(3)?,
                    },
                    title: row.get(4)?,
                    task_uuid: row.get(5)?,
                    last_activity_at: chrono::DateTime::from_timestamp_millis(millis)
                        .map(|time| time.to_rfc3339()),
                })
            },
        )?
        .collect()
    }

    /// Keyset over the registered task roots, not over all tasks in the user's home.
    /// The SQL limit bounds canonical header/run-summary reads even for a stale index.
    pub fn registered_generation_page(
        &self,
        roots: &std::collections::BTreeMap<String, String>,
        origin: Option<TaskOrigin>,
        query: &str,
        before: Option<&GenerationHistoryCursor>,
        limit: usize,
    ) -> Result<
        (
            Vec<GenerationHistoryCandidate>,
            Option<GenerationHistoryCursor>,
        ),
        rusqlite::Error,
    > {
        if roots.is_empty() {
            return Ok((Vec::new(), None));
        }
        let limit = limit.clamp(1, GENERATION_HISTORY_PAGE_CAP);
        let normalized = normalize_for_search(query);
        let terms: Vec<_> = normalized.split_whitespace().collect();
        let trigram = !terms.is_empty() && terms.iter().all(|term| term.chars().count() >= 3);
        // Drive selective text queries from FTS. The short-term fallback searches only
        // managed header fields, never the requirement body. All user text is bound data.
        let (search, text) = if trigram {
            (
                " AND t.rowid IN (SELECT rowid FROM tasks_fts WHERE tasks_fts MATCH ?3)",
                format!(
                    "{{title description}} : ({})",
                    compile_literal_fts_query(&terms)
                ),
            )
        } else if !terms.is_empty() {
            (
                " AND NOT EXISTS (SELECT 1 FROM json_each(?3) term WHERE instr(lower(t.title),term.value)=0 AND instr(lower(t.description),term.value)=0)",
                serde_json::json!(terms).to_string(),
            )
        } else {
            ("", String::new())
        };
        let verified_instance = if terms.is_empty() {
            ""
        } else {
            "AND task_uuid IS NOT NULL AND task_uuid<>''"
        };
        let scope = generation_root_expression();
        let from = if roots.len() == 1 {
            "roots CROSS JOIN tasks t INDEXED BY tasks_generation_page"
        } else if trigram {
            "tasks t JOIN roots"
        } else {
            "tasks t INDEXED BY tasks_generation_global_page CROSS JOIN roots"
        };
        let seek = if before.is_some() {
            format!(
                " AND {GENERATION_TIME_SQL} <= ?4 AND ({GENERATION_TIME_SQL}, {GENERATION_SEQUENCE_SQL}, project_id, task_id) < (?4, ?5, ?6, ?7)"
            )
        } else {
            String::new()
        };
        let tie = if roots.len() == 1 {
            ""
        } else {
            "project_id DESC,"
        };
        let sql = format!("WITH roots(project_id, root) AS MATERIALIZED (SELECT key, value FROM json_each(?1))
            SELECT project_id,task_id,{GENERATION_TIME_SQL},{GENERATION_SEQUENCE_SQL},task_uuid,origin,title,description
            FROM {from} ON {scope} = roots.root
            WHERE {GENERATION_ORIGINS_SQL} AND (?2 IS NULL OR origin=?2) {verified_instance}
              AND task_id GLOB 'task-[0-9]*' AND substr(task_id,6) NOT GLOB '*[^0-9]*'
              AND substr(task_path,-length(task_id)-1) = ?9 || task_id {search} {seek}
            ORDER BY {GENERATION_TIME_SQL} DESC,{GENERATION_SEQUENCE_SQL} DESC,{tie}task_id DESC LIMIT ?8");
        let roots_json = serde_json::json!(roots).to_string();
        let conn = self.conn.lock().expect("search index lock poisoned");
        let mut stmt = conn.prepare(&sql)?;
        let result = stmt.query_map(
            params![
                roots_json,
                origin.map(|o| o.as_str()),
                text,
                before.map(|key| key.activity_millis),
                before.map(|key| key.sequence),
                before.map(|key| &key.project_id),
                before.map(|key| &key.task_id),
                (limit + 1) as i64,
                std::path::MAIN_SEPARATOR_STR
            ],
            |row| {
                Ok(GenerationHistoryCandidate {
                    key: GenerationHistoryCursor {
                        project_id: row.get(0)?,
                        task_id: row.get(1)?,
                        activity_millis: row.get(2)?,
                        sequence: row.get(3)?,
                    },
                    task_uuid: row.get(4)?,
                    origin: row.get(5)?,
                    title: row.get(6)?,
                    description: row.get(7)?,
                })
            },
        )?;
        let mut rows = result.collect::<Result<Vec<_>, _>>()?;
        let next = (rows.len() > limit).then(|| rows[limit - 1].key.clone());
        rows.truncate(limit);
        Ok((rows, next))
    }

    // ── task search ────────────────────────────────────────────

    pub fn delete_task(&self, task_dir: &Utf8Path) -> Result<(), rusqlite::Error> {
        let task_path = task_dir.to_string();
        let conn = self.conn.lock().expect("search index lock poisoned");
        let tx = conn.unchecked_transaction()?;
        // The prefix includes the directory separator and is compared literally: task-100
        // is not task-1000, and `%` / `_` in a workspace path are ordinary characters.
        let (prefix, scope) = if cfg!(windows) {
            (
                format!("{}/", task_path.replace('\\', "/").trim_end_matches('/')),
                "substr(replace(attempt_path, char(92), '/'), 1, length(?1)) = ?1 COLLATE NOCASE",
            )
        } else {
            (
                format!("{}/", task_path.trim_end_matches('/')),
                "substr(attempt_path, 1, length(?1)) = ?1",
            )
        };
        tx.execute(
            &format!(
                "DELETE FROM session_prompts WHERE attempt_path IN (
            SELECT attempt_path FROM sessions WHERE {scope})"
            ),
            [&prefix],
        )?;
        tx.execute(&format!("DELETE FROM sessions WHERE {scope}"), [&prefix])?;
        tx.execute(
            "DELETE FROM tasks WHERE task_path = ?1",
            params![&task_path],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn search_tasks(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<TaskSearchResult>, rusqlite::Error> {
        self.search_tasks_with_scope(query, None, false, false, limit)
    }

    /// Search tasks whose indexed path belongs to one of the supplied task roots.
    ///
    /// Scope filtering is part of the SQL query so out-of-scope rows cannot consume
    /// the result limit before callers assemble workspace-specific view models.
    pub fn search_tasks_in_task_roots(
        &self,
        query: &str,
        task_roots: &[String],
        limit: usize,
    ) -> Result<Vec<TaskSearchResult>, rusqlite::Error> {
        if task_roots.is_empty() {
            return Ok(Vec::new());
        }

        self.search_tasks_with_scope(query, Some(task_roots), false, false, limit)
    }

    pub fn search_generation_tasks_in_task_root(
        &self,
        query: &str,
        root: &Utf8Path,
        limit: usize,
    ) -> Result<Vec<TaskSearchResult>, rusqlite::Error> {
        self.search_tasks_with_scope(query, Some(&[root.to_string()]), true, false, limit)
    }

    /// Unlike diagnostic index lookups, navigation may only return verified task instances.
    pub fn search_conversation_task_instances(
        &self,
        query: &str,
        roots: &[String],
        generation_only: bool,
        limit: usize,
    ) -> Result<Vec<TaskSearchResult>, rusqlite::Error> {
        if roots.is_empty() || (generation_only && roots.len() != 1) {
            return Ok(Vec::new());
        }
        self.search_tasks_with_scope(query, Some(roots), generation_only, true, limit)
    }

    fn search_tasks_with_scope(
        &self,
        query: &str,
        task_roots: Option<&[String]>,
        generation_only: bool,
        verified_instances_only: bool,
        limit: usize,
    ) -> Result<Vec<TaskSearchResult>, rusqlite::Error> {
        let normalized = normalize_for_search(query);
        let terms = normalized.split_whitespace().collect::<Vec<_>>();
        if terms.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.conn.lock().expect("search index lock poisoned");
        let use_trigram = terms.iter().all(|term| term.chars().count() >= 3);
        let task_path_prefixes = task_roots
            .unwrap_or_default()
            .iter()
            .map(|root| {
                let root = root.trim_end_matches(['/', '\\']);
                format!("{root}{}", std::path::MAIN_SEPARATOR)
            })
            .collect::<Vec<_>>();
        let query_parameter_count = if use_trigram { 1 } else { terms.len() };
        let scope_sql = task_path_prefixes
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let parameter = query_parameter_count + index + 1;
                if cfg!(windows) {
                    format!(
                        "substr(t.task_path, 1, length(?{parameter})) = ?{parameter} COLLATE NOCASE"
                    )
                } else {
                    format!("substr(t.task_path, 1, length(?{parameter})) = ?{parameter}")
                }
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        let scope_clause = if generation_only {
            // The public generation query always supplies exactly one project.
            format!(
                " AND {GENERATION_ORIGINS_SQL} AND {} = rtrim(?{}, '/\\')",
                generation_root_expression(),
                query_parameter_count + 1
            )
        } else if scope_sql.is_empty() {
            String::new()
        } else {
            format!(" AND ({scope_sql})")
        };
        let instance_clause = if verified_instances_only {
            " AND t.task_uuid IS NOT NULL AND t.task_uuid <> ''"
        } else {
            ""
        };
        let limit_parameter = query_parameter_count + task_path_prefixes.len() + 1;
        let (from_and_match, order_by) = if use_trigram {
            (
                "FROM tasks_fts fts
                 JOIN tasks t ON fts.rowid = t.rowid
                 WHERE tasks_fts MATCH ?1"
                    .to_string(),
                "ORDER BY bm25(tasks_fts, 10.0, 3.0, 1.0)".to_string(),
            )
        } else {
            let term_clauses = terms
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    let parameter = index + 1;
                    format!(
                        "(instr(lower(t.title), ?{parameter}) > 0
                          OR instr(lower(t.description), ?{parameter}) > 0
                          OR instr(lower(t.requirement_text), ?{parameter}) > 0)"
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            (
                format!("FROM tasks t WHERE {term_clauses}"),
                "ORDER BY CASE
                    WHEN instr(lower(t.title), ?1) > 0 THEN 0
                    WHEN instr(lower(t.description), ?1) > 0 THEN 1
                    ELSE 2
                 END,
                 t.rowid DESC"
                    .to_string(),
            )
        };
        let sql = format!(
            "SELECT t.task_id, t.task_path, t.title, t.description,
                    substr(t.requirement_text, 1, 500),
                    t.requirement_text,
                    t.origin, t.task_uuid
             {from_and_match}
             {scope_clause} {instance_clause}
             {order_by}
             LIMIT ?{limit_parameter}"
        );
        let mut stmt = conn.prepare(&sql)?;
        if use_trigram {
            stmt.raw_bind_parameter(1, compile_literal_fts_query(&terms))?;
        } else {
            for (index, term) in terms.iter().enumerate() {
                stmt.raw_bind_parameter(index + 1, term)?;
            }
        }
        for (index, prefix) in task_path_prefixes.iter().enumerate() {
            stmt.raw_bind_parameter(query_parameter_count + index + 1, prefix)?;
        }
        stmt.raw_bind_parameter(limit_parameter, limit as i64)?;

        let mut rows = stmt.raw_query();
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let title: String = row.get(2)?;
            let description: String = row.get(3)?;
            let requirement_text: String = row.get(5)?;
            results.push(TaskSearchResult {
                task_id: row.get(0)?,
                task_uuid: row.get(7)?,
                task_path: row.get(1)?,
                match_preview: task_match_preview(&title, &description, &requirement_text, &terms),
                title,
                description,
                requirement_preview: row.get(4)?,
                origin: row.get(6)?,
            });
        }
        Ok(results)
    }

    // ── session search ─────────────────────────────────────────

    pub fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SessionSearchResult>, rusqlite::Error> {
        let conn = self.conn.lock().expect("search index lock poisoned");
        let pattern = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = conn.prepare(
            "SELECT session_id, attempt_path, task_id, run_id, round_id, node_id,
                    attempt_id, outer_node_id, outer_attempt_id, title, status,
                    created_at, updated_at
             FROM sessions
             WHERE title LIKE ?1 ESCAPE '\\'
             ORDER BY updated_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, limit as i64], |row| {
            Ok(SessionSearchResult {
                session_id: row.get(0)?,
                attempt_path: row.get(1)?,
                task_id: row.get(2)?,
                run_id: row.get(3)?,
                round_id: row.get(4)?,
                node_id: row.get(5)?,
                attempt_id: row.get(6)?,
                outer_node_id: row.get(7)?,
                outer_attempt_id: row.get(8)?,
                title: row.get(9)?,
                status: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        })?;
        rows.collect()
    }
}

// ── helpers ──────────────────────────────────────────────────────────

fn load_session_index_candidate(
    attempt_dir: &Utf8Path,
    context: &AttemptIndexContext,
) -> LoadedSessionIndexCandidate {
    let attempt_path = attempt_dir.to_string();
    let snapshot = read_snapshot(attempt_dir);
    let (session_id, status, title, created_at, updated_at) = snapshot
        .map(|snapshot| {
            (
                snapshot.session_id,
                match snapshot.latest_turn_status {
                    crate::acp::events::AcpLatestTurnStatus::None => "none",
                    crate::acp::events::AcpLatestTurnStatus::Completed => "completed",
                    crate::acp::events::AcpLatestTurnStatus::Cancelled => "cancelled",
                    crate::acp::events::AcpLatestTurnStatus::Failed => "failed",
                },
                snapshot.title.unwrap_or_default(),
                snapshot.created_at,
                snapshot.updated_at,
            )
        })
        .unwrap_or((None, "", String::new(), String::new(), String::new()));
    let prompts = load_timeline_items(&attempt_dir.join("acp.timeline.jsonl"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| {
            if item.kind != "userTextDelta" {
                return None;
            }
            let text = item.content?;
            if text.trim().is_empty() {
                return None;
            }
            let prompt_id = item
                .raw
                .as_ref()
                .and_then(|raw| raw.get("promptId"))
                .and_then(|value| value.as_str())
                .map(String::from);
            Some(LoadedPromptIndexCandidate {
                id: item.id,
                prompt_id,
                timestamp: item.timestamp,
                normalized_text: normalize_for_search(&text),
                text,
            })
        })
        .collect();

    LoadedSessionIndexCandidate {
        attempt_dir: attempt_dir.to_path_buf(),
        attempt_path,
        context: context.clone(),
        session_id,
        status,
        title,
        created_at,
        updated_at,
        prompts,
    }
}

fn read_snapshot(attempt_dir: &Utf8Path) -> Option<AcpSessionMetadata> {
    let snapshot_path = attempt_dir.join("acp.snapshot.json");
    if snapshot_path.exists() {
        return crate::acp::events::load_session_metadata(&snapshot_path, None).ok();
    }
    let session_path = attempt_dir.join("acp.session.json");
    if session_path.exists() {
        return crate::acp::events::load_session_metadata(&session_path, None).ok();
    }
    None
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskActivityMetadata {
    created_at: Option<String>,
    last_activity_at: Option<String>,
}

fn read_task_activity_metadata(task_dir: &Utf8Path) -> Option<TaskActivityMetadata> {
    read_json(&task_dir.join("authoring").join("conversation.json")).ok()
}

fn task_activity_order_key(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    let epoch = trimmed.strip_suffix('Z').unwrap_or(trimmed);
    if !epoch.contains(['-', ':', 'T']) {
        return epoch.parse::<i64>().ok().map(|seconds| {
            if seconds.abs() >= 10_000_000_000 {
                seconds
            } else {
                seconds.saturating_mul(1_000)
            }
        });
    }
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|timestamp| timestamp.timestamp_millis())
}

fn latest_task_activity<'a>(left: Option<&'a str>, right: Option<&'a str>) -> Option<&'a str> {
    match (left, right) {
        (Some(left), Some(right)) => {
            let ordering = match (
                task_activity_order_key(left),
                task_activity_order_key(right),
            ) {
                (Some(left), Some(right)) => left.cmp(&right),
                _ => left.cmp(right),
            };
            Some(if ordering.is_lt() { right } else { left })
        }
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn to_utf8(path: std::path::PathBuf) -> Option<camino::Utf8PathBuf> {
    camino::Utf8PathBuf::from_path_buf(path).ok()
}

fn file_name(path: &camino::Utf8Path) -> Option<&str> {
    let name = path.file_name()?;
    if name.is_empty() { None } else { Some(name) }
}

fn normalize_for_search(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.extend(ch.to_lowercase());
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

fn compile_literal_fts_query(terms: &[&str]) -> String {
    terms
        .iter()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Task 来源 → 索引列存储值(与 `TaskOrigin::as_str` 对齐)。
fn task_origin_index_value(origin: TaskOrigin) -> String {
    origin.as_str().to_string()
}

fn task_match_preview(
    title: &str,
    description: &str,
    requirement_text: &str,
    terms: &[&str],
) -> String {
    let compact_title = compact_search_preview(title);
    let compact_description = compact_search_preview(description);
    let compact_requirement = compact_search_preview(requirement_text);
    for term in terms {
        for candidate in [&compact_title, &compact_description, &compact_requirement] {
            if let Some(preview) = excerpt_around_search_term(candidate, term) {
                return preview;
            }
        }
    }
    compact_requirement.chars().take(96).collect::<String>()
}

fn compact_search_preview(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn excerpt_around_search_term(text: &str, term: &str) -> Option<String> {
    const CONTEXT_BEFORE_CHARS: usize = 10;
    const MAX_PREVIEW_CHARS: usize = 96;

    let normalized_text = text.to_lowercase();
    let normalized_term = term.to_lowercase();
    let match_byte = normalized_text.find(&normalized_term)?;
    let match_start = normalized_text[..match_byte].chars().count();
    let match_length = normalized_term.chars().count();
    let chars = text.chars().collect::<Vec<_>>();
    if chars.len() <= MAX_PREVIEW_CHARS {
        return Some(text.to_string());
    }
    let start = match_start.saturating_sub(CONTEXT_BEFORE_CHARS);
    let minimum_end = match_start.saturating_add(match_length);
    let end = start
        .saturating_add(MAX_PREVIEW_CHARS)
        .max(minimum_end)
        .min(chars.len());
    let mut preview = chars[start..end].iter().collect::<String>();
    if start > 0 {
        preview.insert(0, '…');
    }
    if end < chars.len() {
        preview.push('…');
    }
    Some(preview)
}

// ── search result types ─────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSearchResult {
    pub prompt_event_id: String,
    pub session_id: Option<String>,
    pub prompt_id: Option<String>,
    pub timestamp: String,
    pub text: String,
    pub attempt_path: String,
    pub task_id: String,
    pub run_id: String,
    pub round_id: String,
    pub node_id: String,
    pub attempt_id: String,
    pub outer_node_id: Option<String>,
    pub outer_attempt_id: Option<String>,
    pub session_title: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSearchResult {
    pub task_id: String,
    pub task_uuid: Option<String>,
    pub task_path: String,
    pub title: String,
    pub description: String,
    /// First 500 chars of requirement content for search result preview
    pub requirement_preview: String,
    /// Context excerpt selected from the field that matched the current query.
    pub match_preview: String,
    /// 任务来源索引值(TaskOrigin::as_str;空串为普通任务)。
    pub origin: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchResult {
    pub session_id: Option<String>,
    pub attempt_path: String,
    pub task_id: String,
    pub run_id: String,
    pub round_id: String,
    pub node_id: String,
    pub attempt_id: String,
    pub outer_node_id: Option<String>,
    pub outer_attempt_id: Option<String>,
    pub title: Option<String>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskActivityIndexEntry {
    pub task_id: String,
    pub task_path: String,
    pub updated_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::write_json;
    use tempfile::tempdir;

    #[test]
    fn rebuilds_outdated_search_index_schema() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();

        {
            let conn = Connection::open(db_path.as_std_path()).unwrap();
            conn.execute_batch(
                "CREATE TABLE tasks (
                    task_id TEXT NOT NULL PRIMARY KEY,
                    task_path TEXT NOT NULL,
                    title TEXT NOT NULL DEFAULT '',
                    description TEXT NOT NULL DEFAULT '',
                    requirement_text TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL DEFAULT '',
                    updated_at TEXT NOT NULL DEFAULT ''
                );
                INSERT INTO tasks (task_id, task_path, title, description, requirement_text, created_at, updated_at)
                VALUES ('task-1', '/tmp/task-1', 'Task 1', '', '', '', '');
                CREATE TABLE sessions (
                    session_id TEXT,
                    adapter_id TEXT NOT NULL DEFAULT '',
                    attempt_path TEXT NOT NULL PRIMARY KEY
                );
                INSERT INTO sessions (session_id, adapter_id, attempt_path)
                VALUES ('session-real-123', 'npx', '/tmp/attempt-1');
                CREATE TABLE session_prompts (
                    id TEXT NOT NULL PRIMARY KEY,
                    session_id TEXT NOT NULL,
                    prompt_id TEXT,
                    timestamp TEXT NOT NULL DEFAULT '',
                    text TEXT NOT NULL DEFAULT '',
                    normalized_text TEXT NOT NULL DEFAULT ''
                );
                PRAGMA user_version = 4;",
            )
            .unwrap();
        }

        let index = SearchIndex::open(&db_path).unwrap();
        let conn = index.conn.lock().unwrap();
        let schema_version: i32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(schema_version, SEARCH_INDEX_SCHEMA_VERSION);

        let task_fts_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tasks_fts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(task_fts_sql.contains("tokenize='trigram'"));

        let task_update_trigger_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'tasks_au'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            task_update_trigger_sql
                .to_ascii_lowercase()
                .contains("after update of title, description, requirement_text on tasks")
        );

        let mut stmt = conn.prepare("PRAGMA table_info(session_prompts)").unwrap();
        let prompt_columns = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, i32>(3)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();

        assert!(
            prompt_columns
                .iter()
                .any(|(name, _)| name == "attempt_path")
        );
        assert!(
            prompt_columns
                .iter()
                .any(|(name, not_null)| name == "session_id" && *not_null == 0)
        );

        let mut session_stmt = conn.prepare("PRAGMA table_info(sessions)").unwrap();
        let session_columns = session_stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, i32>(3)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            session_columns
                .iter()
                .any(|(name, not_null)| name == "session_id" && *not_null == 0)
        );
        assert!(!session_columns.iter().any(|(name, _)| name == "adapter_id"));
        let session_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(session_count, 0);

        let mut task_stmt = conn.prepare("PRAGMA table_info(tasks)").unwrap();
        let task_columns = task_stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, i32>(5)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            task_columns
                .iter()
                .any(|(name, primary_key)| name == "task_path" && *primary_key > 0)
        );

        let task_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tasks WHERE task_id = 'task-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(task_count, 1);
        drop(stmt);
        drop(session_stmt);
        drop(task_stmt);
        drop(conn);
        let migrated_results = index.search_tasks("Task", 10).unwrap();
        assert_eq!(migrated_results.len(), 1);
        assert_eq!(migrated_results[0].task_id, "task-1");
    }

    #[test]
    fn v6_database_gains_origin_column_and_keeps_rows() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();

        {
            let conn = Connection::open(db_path.as_std_path()).unwrap();
            conn.execute_batch(include_str!("fixtures/search_tasks_v6.sql"))
                .unwrap();
            conn.execute_batch(
                "INSERT INTO tasks (task_id, task_path, title, description, requirement_text, created_at, updated_at)
                VALUES ('task-6', '/tmp/task-6', 'V6 Task', '', 'v6 body', '', '');",
            )
            .unwrap();
        }

        let index = SearchIndex::open(&db_path).unwrap();
        let conn = index.conn.lock().unwrap();
        let schema_version: i32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(schema_version, SEARCH_INDEX_SCHEMA_VERSION);

        let mut stmt = conn.prepare("PRAGMA table_info(tasks)").unwrap();
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        drop(stmt);
        assert!(columns.iter().any(|name| name == "origin"));

        // ALTER 路径不重写行:既有数据保留。
        let (count, origin): (i64, String) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(MAX(origin), '') FROM tasks WHERE task_id = 'task-6'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(origin, "");
        drop(conn);

        let results = index.search_tasks("v6 body", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].task_id, "task-6");
        assert_eq!(results[0].origin, "");
    }

    #[test]
    fn startup_repairs_v6_generation_history_without_rewriting_drafts_or_search_bodies() {
        use crate::runtime::ForgeNaming;
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let db = root.join("search.db");
        let projects = root.join("projects");
        let tasks = projects.join("project-a").join("tasks");
        let v6 = Connection::open(db.as_std_path()).unwrap();
        v6.execute_batch(include_str!("fixtures/search_tasks_v6.sql"))
            .unwrap();
        let draft = br#"{"name":"Saved workflow","futureField":42}"#;
        for (id, origin) in [
            ("task-1", "forge"),
            ("task-2", "forge"),
            ("task-3", "forge-trial"),
        ] {
            let dir = tasks.join(id);
            crate::storage::write_json(
                &dir.join("task.json"),
                &serde_json::json!({
                    "id":id, "version":"1", "title":"Original title", "origin":origin,
                    "uuid": (id == "task-1").then_some("original-forge-uuid")
                }),
            )
            .unwrap();
            if origin == "forge" {
                std::fs::create_dir_all(dir.join("forge")).unwrap();
                std::fs::write(crate::forge::archive::spec_archive_path(&dir), draft).unwrap();
            }
            v6.execute(
                "INSERT INTO tasks(task_path,task_id,title,requirement_text) VALUES(?1,?2,'Original title','Preserved search body')",
                params![dir.as_str(), id],
            ).unwrap();
        }
        let auto = tasks.join("task-1");
        let metadata = auto.join("authoring/conversation.json");
        // A damaged item is retried after restart without hiding the other rows.
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(&metadata, b"{").unwrap();
        std::fs::write(
            auto.join("authoring/requirement.md"),
            "Preserved search body",
        )
        .unwrap();
        drop(v6);
        let index = Arc::new(SearchIndex::open(&db).unwrap());
        assert!(
            !index.is_empty(),
            "tasks without sessions are not an empty DB"
        );
        assert_eq!(
            index
                .search_tasks("Preserved search body", 8)
                .unwrap()
                .len(),
            3
        );
        index.start_maintenance(&projects).join().unwrap();
        let manual: TaskState = read_json(&tasks.join("task-2/task.json")).unwrap();
        assert_eq!(manual.title.as_deref(), Some("Original title"));
        assert_eq!(manual.forge_naming, Some(ForgeNaming::Manual));
        assert_eq!(
            index
                .search_generation_tasks_in_task_root("Original title", &tasks, 8)
                .unwrap()
                .len(),
            3
        );
        drop(index);

        std::fs::write(&metadata, br#"{"titleAutoGenerated":true}"#).unwrap();
        let index = Arc::new(SearchIndex::open(&db).unwrap());
        index.start_maintenance(&projects).join().unwrap();
        index.start_maintenance(&projects).join().unwrap();
        let repaired: TaskState = read_json(&auto.join("task.json")).unwrap();
        assert_eq!(
            repaired.forge_naming,
            Some(ForgeNaming::Automatic {
                fallback: Some("Original title".into())
            })
        );
        assert_eq!(repaired.title.as_deref(), Some("Saved workflow"));
        assert_eq!(
            std::fs::read(crate::forge::archive::spec_archive_path(&auto)).unwrap(),
            draft
        );
        assert_eq!(
            index
                .search_conversation_task_instances("Saved workflow", &[tasks.to_string()], true, 8)
                .unwrap()[0]
                .task_uuid
                .as_deref(),
            Some("original-forge-uuid")
        );
        assert_eq!(
            index
                .search_generation_tasks_in_task_root("Preserved search body", &tasks, 8)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn legacy_uuids_publish_only_after_searchable_inputs_match_the_current_task() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let projects = root.join("projects");
        let tasks = projects.join("project-a").join("tasks");
        let index = Arc::new(SearchIndex::open(&root.join("search.db")).unwrap());
        for (id, indexed_id, indexed_body, body) in [
            (
                "task-1",
                None,
                "Unchanged requirement",
                Some("Unchanged requirement"),
            ),
            (
                "task-2",
                Some("replaced-uuid"),
                "Retired requirement",
                Some("Current requirement"),
            ),
            (
                "task-3",
                Some("also-replaced"),
                "Unverified requirement",
                None,
            ),
        ] {
            let dir = tasks.join(id);
            crate::storage::write_json(
                &dir.join("task.json"),
                &serde_json::json!({
                    "id":id,"version":"1","uuid":format!("current-{id}"),"title":"Same title"
                }),
            )
            .unwrap();
            if let Some(body) = body {
                std::fs::create_dir_all(dir.join("authoring")).unwrap();
                std::fs::write(dir.join("authoring/requirement.md"), body).unwrap();
            }
            index.conn.lock().unwrap().execute("INSERT INTO tasks(task_path,task_id,task_uuid,title,requirement_text,updated_at) VALUES(?1,?2,?3,'Same title',?4,'2025-01-01T00:00:00Z')",params![dir.as_str(),id,indexed_id,indexed_body]).unwrap();
        }
        // An old row and its replacement have the same locator, title and origin.
        index.start_maintenance(&projects).join().unwrap();
        let verified = |text| {
            index
                .search_conversation_task_instances(text, &[tasks.to_string()], false, 8)
                .unwrap()
        };
        assert_eq!(
            verified("Unchanged requirement")[0].task_uuid.as_deref(),
            Some("current-task-1")
        );
        assert!(verified("Retired requirement").is_empty());
        assert_eq!(
            verified("Current requirement")[0].task_uuid.as_deref(),
            Some("current-task-2")
        );
        assert!(verified("Unverified requirement").is_empty());
        assert_eq!(
            index.search_tasks("Unverified requirement", 8).unwrap()[0].task_uuid,
            None
        );
    }

    #[test]
    fn task_origin_indexed_and_returned_by_search() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let task_dir =
            camino::Utf8PathBuf::from_path_buf(dir.path().join("tasks").join("t1")).unwrap();
        std::fs::create_dir_all(task_dir.join("authoring").as_std_path()).unwrap();
        crate::storage::write_json(
            &task_dir.join("task.json"),
            &TaskState {
                commit_source_marker_enabled: false,

                forge_naming: None,
                version: crate::domain::VERSION.to_string(),
                id: "t1".to_string(),
                title: Some("Forge Session".to_string()),
                description: None,
                uuid: None,
                origin: Some(TaskOrigin::Forge),
            },
        )
        .unwrap();
        std::fs::write(
            task_dir
                .join("authoring")
                .join("requirement.md")
                .as_std_path(),
            "forge requirement body",
        )
        .unwrap();
        index.index_task_with_retry(&task_dir, "t1");

        let results = index.search_tasks("forge requirement", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].origin, "forge");
    }

    #[test]
    fn task_index_identity_is_workspace_path_not_local_task_id() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let task_a = camino::Utf8PathBuf::from_path_buf(
            dir.path()
                .join("projects")
                .join("a")
                .join("tasks")
                .join("task-001"),
        )
        .unwrap();
        let task_b = camino::Utf8PathBuf::from_path_buf(
            dir.path()
                .join("projects")
                .join("b")
                .join("tasks")
                .join("task-001"),
        )
        .unwrap();
        for (task_dir, title) in [(&task_a, "Shared Alpha"), (&task_b, "Shared Beta")] {
            std::fs::create_dir_all(task_dir.join("authoring").as_std_path()).unwrap();
            crate::storage::write_json(
                &task_dir.join("task.json"),
                &TaskState {
                    commit_source_marker_enabled: false,

                    forge_naming: None,
                    version: crate::domain::VERSION.to_string(),
                    id: "task-001".to_string(),
                    title: Some(title.to_string()),
                    description: None,
                    uuid: None,
                    origin: None,
                },
            )
            .unwrap();
            std::fs::write(
                task_dir
                    .join("authoring")
                    .join("requirement.md")
                    .as_std_path(),
                "shared requirement",
            )
            .unwrap();
            index.index_task(task_dir, "task-001").unwrap();
        }

        let results = index.search_tasks("shared", 10).unwrap();
        assert_eq!(results.len(), 2);
        assert_ne!(results[0].task_path, results[1].task_path);

        index.delete_task(&task_a).unwrap();
        let remaining = index.search_tasks("shared", 10).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].task_path, task_b.as_str());
    }

    #[test]
    fn deleting_task_sessions_respects_literal_component_boundaries() {
        let dir = tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(dir.path().into()).unwrap();
        let index = SearchIndex::open(&root.join("search.db")).unwrap();
        let target = root.join("a_%").join("task-100");
        let sibling = root.join("a_%").join("task-1000");
        let peer = root.join("aZZ").join("task-100");
        for dir in [&target, &sibling, &peer] {
            let path = dir.join("runs").join("attempt");
            let conn = index.conn.lock().unwrap();
            conn.execute("INSERT INTO sessions(attempt_path,task_id,run_id,round_id,node_id,attempt_id) VALUES (?1,?2,'r','round','n','a')", params![path.as_str(),dir.file_name()]).unwrap();
            conn.execute(
                "INSERT INTO session_prompts(id,attempt_path,text) VALUES ('p',?1,'synthetic')",
                [path.as_str()],
            )
            .unwrap();
        }
        index.delete_task(&target).unwrap();
        let conn = index.conn.lock().unwrap();
        for table in ["sessions", "session_prompts"] {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE attempt_path=?1");
            for (dir, count) in [(&target, 0), (&sibling, 1), (&peer, 1)] {
                let path = dir.join("runs").join("attempt");
                assert_eq!(
                    conn.query_row(&sql, [path.as_str()], |r| r.get::<_, i64>(0))
                        .unwrap(),
                    count
                );
            }
        }
    }

    #[test]
    fn feedback_pages_registered_workspaces_and_searches_without_runs() {
        let dir = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let index = SearchIndex::open(&root.join("search.db")).unwrap();
        let roots: std::collections::BTreeMap<_, _> = ["a", "b"]
            .into_iter()
            .map(|key| (key.to_string(), root.join(key).join("tasks").to_string()))
            .collect();
        {
            let conn = index.conn.lock().unwrap();
            for (project, count, activity) in [
                ("a", 30, "2026-11-01T09:00:00Z"),
                ("b", 1, "2026-12-02T01:00:00Z"),
                ("removed", 4, "2026-12-03T01:00:00Z"),
            ] {
                for seq in 1..=count {
                    let task_id = format!("task-{seq:03}");
                    let path = root.join(project).join("tasks").join(&task_id);
                    let title = if project == "a" && seq == 25 {
                        "找回历史任务"
                    } else {
                        "同名"
                    };
                    conn.execute(
                        "INSERT INTO tasks(task_id,task_path,title,updated_at) VALUES(?1,?2,?3,?4)",
                        params![task_id, path.as_str(), title, activity],
                    )
                    .unwrap();
                }
            }
        }
        let page = index
            .feedback_task_candidates(&roots, "", None, 20)
            .unwrap();
        assert_eq!(page.items[0].key.project_id, "b");
        assert_eq!(page.items[0].key.task_id, "task-001");
        assert!(
            page.items
                .iter()
                .skip(1)
                .all(|item| item.key.project_id == "a")
        );
        let next = index
            .feedback_task_candidates(&roots, "", page.next.as_ref(), 20)
            .unwrap();
        assert_eq!(next.items.len(), 11);
        assert_eq!(next.items.last().unwrap().key.task_id, "task-001");
        assert_eq!(next.items.last().unwrap().key.project_id, "a");
        assert!(next.next.is_none());

        for query in ["历史", "历史任务", "task-025"] {
            let matches = index
                .feedback_task_candidates(&roots, query, None, 20)
                .unwrap();
            assert_eq!(matches.items.len(), 1, "{query}");
            assert_eq!(matches.items[0].key.task_id, "task-025");
        }
        let filtered_roots = std::collections::BTreeMap::from([("a".into(), roots["a"].clone())]);
        let first = index
            .feedback_task_candidates(&filtered_roots, "同名", None, 2)
            .unwrap();
        let second = index
            .feedback_task_candidates(&filtered_roots, "同名", first.next.as_ref(), 2)
            .unwrap();
        assert_eq!(second.items[0].key.task_id, "task-028");
    }

    #[test]
    fn short_feedback_search_has_a_cursor_after_an_empty_scan_budget() {
        let dir = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let index = SearchIndex::open(&root.join("search.db")).unwrap();
        let tasks = root.join("tasks");
        let roots = std::collections::BTreeMap::from([("a".into(), tasks.to_string())]);
        {
            let mut conn = index.conn.lock().unwrap();
            let transaction = conn.transaction().unwrap();
            for seq in 1..=FEEDBACK_SHORT_SCAN_BATCH * FEEDBACK_SHORT_SCAN_BATCHES + 1 {
                let task_id = format!("task-{seq:03}");
                let title = if seq == 1 { "旧例" } else { "常规会话" };
                transaction.execute(
                    "INSERT INTO tasks(task_id,task_path,title,updated_at) VALUES(?1,?2,?3,'1Z')",
                    params![task_id, tasks.join(&task_id).as_str(), title],
                ).unwrap();
            }
            transaction.commit().unwrap();
        }
        let page = index
            .feedback_task_candidates(&roots, "旧例", None, 20)
            .unwrap();
        assert!(page.items.is_empty());
        assert!(page.next.is_some());
        let next = index
            .feedback_task_candidates(&roots, "旧例", page.next.as_ref(), 20)
            .unwrap();
        assert_eq!(next.items[0].key.task_id, "task-001");
        assert!(next.next.is_none());
    }

    fn write_history_task(tasks: &Utf8Path, task_id: &str) -> Utf8PathBuf {
        let task = tasks.join(task_id);
        write_json(
            &task.join("task.json"),
            &serde_json::json!({
                "version": crate::domain::VERSION, "id": task_id, "title": format!("History {task_id}"),
                "uuid": uuid::Uuid::new_v4().to_string(),
            }),
        )
        .unwrap();
        std::fs::create_dir_all(task.join("authoring")).unwrap();
        std::fs::write(
            task.join("authoring/requirement.md"),
            "Archived requirement",
        )
        .unwrap();
        task
    }

    #[test]
    fn feedback_upgrade_is_ready_for_healthy_projects_and_retries_the_failed_project() {
        let dir = tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let projects = root.join("projects");
        let healthy = projects.join("healthy").join("tasks");
        let broken = projects.join("broken").join("tasks");
        let db = root.join("search.db");
        let existing = write_history_task(&healthy, "task-001");
        write_history_task(&healthy, "task-002");
        std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
        std::fs::write(&broken, "an unreadable task root").unwrap();

        let index = Arc::new(SearchIndex::open(&db).unwrap());
        index.index_task(&existing, "task-001").unwrap();
        index.start_maintenance(&projects).join().unwrap();
        let roots = std::collections::BTreeMap::from([("healthy".into(), healthy.to_string())]);
        let page = index
            .feedback_task_candidates(&roots, "", None, 20)
            .unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(index.feedback_tasks_ready(&["healthy"]).unwrap());
        assert!(!index.feedback_tasks_ready(&["healthy", "broken"]).unwrap());
        drop(index);

        std::fs::remove_file(&broken).unwrap();
        write_history_task(&broken, "task-003");
        let index = Arc::new(SearchIndex::open(&db).unwrap());
        index.start_maintenance(&projects).join().unwrap();
        assert!(index.feedback_tasks_ready(&["healthy", "broken"]).unwrap());
        let roots = std::collections::BTreeMap::from([("broken".into(), broken.to_string())]);
        let page = index
            .feedback_task_candidates(&roots, "", None, 20)
            .unwrap();
        assert_eq!(page.items[0].key.task_id, "task-003");
    }

    #[test]
    fn empty_index_recovery_indexes_task_search_text_once() {
        let dir = tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let projects = root.join("projects");
        let tasks = projects.join("workspace").join("tasks");
        for sequence in 1..=24 {
            write_history_task(&tasks, &format!("task-{sequence:03}"));
        }
        let index = Arc::new(SearchIndex::open(&root.join("search.db")).unwrap());
        index.conn.lock().unwrap().execute_batch(
            "CREATE TABLE task_search_writes(kind TEXT);
             CREATE TRIGGER count_insert AFTER INSERT ON tasks BEGIN
                 INSERT INTO task_search_writes VALUES('insert');
             END;
             CREATE TRIGGER count_rewrite AFTER UPDATE OF title, description, requirement_text ON tasks BEGIN
                 INSERT INTO task_search_writes VALUES('rewrite');
             END;",
        ).unwrap();

        index.start_maintenance(&projects).join().unwrap();
        assert!(index.feedback_tasks_ready(&["workspace"]).unwrap());
        assert_eq!(
            index
                .search_tasks("Archived requirement", 50)
                .unwrap()
                .len(),
            24
        );
        let conn = index.conn.lock().unwrap();
        let writes: (i64, i64) = conn
            .query_row(
                "SELECT count(*), count(*) FILTER (WHERE kind='rewrite') FROM task_search_writes",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(writes, (24, 0), "total writes and FTS-triggering rewrites");
    }

    #[test]
    fn empty_index_recovery_resumes_attempts_after_task_summaries_are_ready() {
        let dir = tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let projects = root.join("projects");
        let db = root.join("search.db");
        let task = write_history_task(&projects.join("workspace").join("tasks"), "task-001");
        let attempt = [
            "runs",
            "run-001",
            "rounds",
            "round-001",
            "nodes",
            "direct",
            "attempt-001",
        ]
        .into_iter()
        .fold(task, |path, component| path.join(component));
        std::fs::create_dir_all(&attempt).unwrap();
        std::fs::write(attempt.join("acp.snapshot.json"), "{}").unwrap();
        let index = Arc::new(SearchIndex::open(&db).unwrap());
        index
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER pause_attempt_recovery BEFORE INSERT ON sessions BEGIN
                 SELECT RAISE(FAIL, 'interrupted session backfill');
             END;",
            )
            .unwrap();

        index.start_maintenance(&projects).join().unwrap();
        assert!(index.feedback_tasks_ready(&["workspace"]).unwrap());
        assert_eq!(
            index
                .search_tasks("Archived requirement", 10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            index
                .conn
                .lock()
                .unwrap()
                .query_row("SELECT NOT EXISTS(SELECT 1 FROM sessions)", [], |row| row
                    .get::<_, bool>(
                    0
                ),)
                .unwrap()
        );
        drop(index);

        let index = Arc::new(SearchIndex::open(&db).unwrap());
        index
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER pause_attempt_recovery")
            .unwrap();
        index.start_maintenance(&projects).join().unwrap();
        assert!(index.feedback_tasks_ready(&["workspace"]).unwrap());
        let conn = index.conn.lock().unwrap();
        let indexed: String = conn
            .query_row("SELECT attempt_path FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(indexed, attempt.as_str());
    }

    #[test]
    fn feedback_backfill_resumes_registered_projects_and_preserves_other_scopes() {
        let dir = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let projects = root.join("projects");
        let db = root.join("search.db");
        {
            let index = SearchIndex::open(&db).unwrap();
            index
                .repair_feedback_task_summaries(&projects, false)
                .unwrap();
            let task = projects.join("new-project/tasks/task-001");
            std::fs::create_dir_all(&task).unwrap();
            write_json(&task.join("task.json"), &serde_json::json!({
                "version": crate::domain::VERSION, "id": "task-001", "title": "Restored session",
            })).unwrap();
            index.mark_feedback_project_pending("new-project").unwrap();
            assert!(
                !index
                    .feedback_tasks_ready(&["new-project", "available"])
                    .unwrap()
            );
            assert!(index.feedback_tasks_ready(&["available"]).unwrap());
        }
        let index = SearchIndex::open(&db).unwrap();
        assert!(!index.feedback_tasks_ready(&["new-project"]).unwrap());
        index
            .repair_feedback_task_summaries(&projects, false)
            .unwrap();
        let roots = std::collections::BTreeMap::from([(
            "new-project".into(),
            projects.join("new-project/tasks").to_string(),
        )]);
        let page = index
            .feedback_task_candidates(&roots, "Restored", None, 20)
            .unwrap();
        assert_eq!(page.items[0].key.task_id, "task-001");
        assert!(index.feedback_tasks_ready(&["new-project"]).unwrap());
    }

    #[test]
    fn loaded_session_candidate_does_not_reappear_after_source_task_deletion() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let task_dir = camino::Utf8PathBuf::from_path_buf(
            dir.path()
                .join("projects")
                .join("project-a")
                .join("tasks")
                .join("task-1"),
        )
        .unwrap();
        let run_dir = task_dir.join("runs").join("run-a");
        let attempt_dir = run_dir.join("attempt-1");
        std::fs::create_dir_all(attempt_dir.as_std_path()).unwrap();
        let snapshot_path = attempt_dir.join("acp.snapshot.json");
        let submission = crate::acp::events::AcpPromptSubmission {
            turn_id: "turn-stale".to_string(),
            operation_id: "operation-stale".to_string(),
            adapter_id: "test".to_string(),
            adapter_display_name: "Test".to_string(),
            cwd: attempt_dir.to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "stale prompt".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-27T00:00:00Z".to_string(),
        };
        let admission =
            crate::acp::events::begin_session_turn(&snapshot_path, &submission).unwrap();
        crate::acp::events::write_timeline_items(
            &attempt_dir.join("acp.timeline.jsonl"),
            &[crate::acp::events::user_prompt_event(
                1,
                "session-stale".to_string(),
                "stale prompt".to_string(),
                Some("prompt-stale".to_string()),
                false,
                Vec::new(),
            )],
        )
        .unwrap();
        let context = AttemptIndexContext {
            task_id: "task-1".to_string(),
            run_id: "run-a".to_string(),
            round_id: "round-1".to_string(),
            node_id: "node-1".to_string(),
            attempt_id: "attempt-1".to_string(),
            outer_node_id: None,
            outer_attempt_id: None,
        };
        let candidate = load_session_index_candidate(&attempt_dir, &context);
        assert_eq!(candidate.prompts.len(), 1);

        let owner = crate::acp::events::AcpLifecycleOwner {
            turn_id: submission.turn_id,
            operation_id: submission.operation_id,
            revision: admission.header().revision,
        };
        assert!(crate::acp::events::release_session_admission(
            &snapshot_path,
            &owner
        ));
        std::fs::remove_dir_all(task_dir.as_std_path()).unwrap();
        index.delete_task(&task_dir).unwrap();
        index.commit_session_index_candidate(candidate).unwrap();

        let conn = index.conn.lock().unwrap();
        let sessions: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        let prompts: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_prompts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 0);
        assert_eq!(prompts, 0);
    }

    #[test]
    fn scoped_task_search_filters_workspaces_before_applying_limit() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let projects_dir = camino::Utf8PathBuf::from_path_buf(dir.path().join("projects")).unwrap();
        let excluded_tasks = projects_dir.join("excluded").join("tasks");
        let included_tasks = projects_dir.join("included").join("tasks");

        for number in 1..=3 {
            let task_dir = excluded_tasks.join(format!("task-{number:03}"));
            std::fs::create_dir_all(task_dir.join("authoring").as_std_path()).unwrap();
            crate::storage::write_json(
                &task_dir.join("task.json"),
                &TaskState {
                    commit_source_marker_enabled: false,

                    forge_naming: None,
                    version: crate::domain::VERSION.to_string(),
                    id: format!("task-{number:03}"),
                    title: Some("Needle".to_string()),
                    description: None,
                    uuid: None,
                    origin: None,
                },
            )
            .unwrap();
            index
                .index_task(&task_dir, &format!("task-{number:03}"))
                .unwrap();
        }

        let included_task = included_tasks.join("task-001");
        std::fs::create_dir_all(included_task.join("authoring").as_std_path()).unwrap();
        crate::storage::write_json(
            &included_task.join("task.json"),
            &TaskState {
                commit_source_marker_enabled: false,

                forge_naming: None,
                version: crate::domain::VERSION.to_string(),
                id: "task-001".to_string(),
                title: Some("Needle in sidebar workspace".to_string()),
                description: None,
                uuid: None,
                origin: None,
            },
        )
        .unwrap();
        index.index_task(&included_task, "task-001").unwrap();

        let results = index
            .search_tasks_in_task_roots("needle", &[included_tasks.to_string()], 1)
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].task_path, included_task.as_str());
    }

    #[test]
    fn task_activity_projection_is_monotonic_and_workspace_scoped() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let projects_dir = camino::Utf8PathBuf::from_path_buf(dir.path().join("projects")).unwrap();
        let workspace_a_tasks = projects_dir.join("a").join("tasks");
        let workspace_b_tasks = projects_dir.join("b").join("tasks");

        for (tasks_dir, task_id) in [
            (&workspace_a_tasks, "task-001"),
            (&workspace_a_tasks, "task-002"),
            (&workspace_b_tasks, "task-001"),
        ] {
            let task_dir = tasks_dir.join(task_id);
            std::fs::create_dir_all(task_dir.join("authoring").as_std_path()).unwrap();
            crate::storage::write_json(
                &task_dir.join("task.json"),
                &TaskState {
                    commit_source_marker_enabled: false,

                    forge_naming: None,
                    version: crate::domain::VERSION.to_string(),
                    id: task_id.to_string(),
                    title: Some(task_id.to_string()),
                    description: None,
                    uuid: None,
                    origin: None,
                },
            )
            .unwrap();
        }

        crate::storage::write_json(
            &workspace_a_tasks
                .join("task-001")
                .join("authoring")
                .join("conversation.json"),
            &serde_json::json!({
                "createdAt": "2026-08-29T09:00:00Z",
                "lastActivityAt": "2026-08-29T10:00:00Z"
            }),
        )
        .unwrap();
        index
            .index_task(&workspace_a_tasks.join("task-001"), "task-001")
            .unwrap();
        index
            .index_task_with_activity(
                &workspace_a_tasks.join("task-002"),
                "task-002",
                "2026-08-29T12:00:00Z",
            )
            .unwrap();
        index
            .index_task_with_activity(
                &workspace_b_tasks.join("task-001"),
                "task-001",
                "2026-08-29T13:00:00Z",
            )
            .unwrap();

        // A delayed event and an ordinary metadata reindex must not move time backwards.
        index
            .index_task_with_activity(
                &workspace_a_tasks.join("task-002"),
                "task-002",
                "2026-08-29T11:00:00Z",
            )
            .unwrap();
        index
            .index_task(&workspace_a_tasks.join("task-002"), "task-002")
            .unwrap();

        let activities = index
            .task_activities_in_task_root(&workspace_a_tasks)
            .unwrap();
        assert_eq!(activities.len(), 2);
        assert_eq!(activities[0].task_id, "task-002");
        assert_eq!(activities[0].updated_at, "2026-08-29T12:00:00Z");
        assert_eq!(activities[1].task_id, "task-001");
        assert_eq!(activities[1].updated_at, "2026-08-29T10:00:00Z");
    }

    #[test]
    fn task_activity_projection_does_not_reindex_heavy_task_fields() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let task_dir =
            camino::Utf8PathBuf::from_path_buf(dir.path().join("tasks/task-001")).unwrap();
        std::fs::create_dir_all(task_dir.join("authoring").as_std_path()).unwrap();
        crate::storage::write_json(
            &task_dir.join("task.json"),
            &TaskState {
                commit_source_marker_enabled: false,

                forge_naming: None,
                version: crate::domain::VERSION.to_string(),
                id: "task-001".to_string(),
                title: Some("Indexed title".to_string()),
                description: Some("Indexed description".to_string()),
                uuid: None,
                origin: None,
            },
        )
        .unwrap();
        std::fs::write(
            task_dir
                .join("authoring")
                .join("requirement.md")
                .as_std_path(),
            "indexed-requirement-needle",
        )
        .unwrap();
        index.index_task(&task_dir, "task-001").unwrap();

        std::fs::remove_file(task_dir.join("task.json").as_std_path()).unwrap();
        std::fs::remove_file(
            task_dir
                .join("authoring")
                .join("requirement.md")
                .as_std_path(),
        )
        .unwrap();
        index
            .index_task_with_activity(&task_dir, "task-001", "2026-08-30T12:00:00Z")
            .unwrap();

        let conn = index.conn.lock().unwrap();
        let projected: (String, String, String, String) = conn
            .query_row(
                "SELECT title, description, requirement_text, updated_at FROM tasks WHERE task_path = ?1",
                params![task_dir.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            projected,
            (
                "Indexed title".to_string(),
                "Indexed description".to_string(),
                "indexed-requirement-needle".to_string(),
                "2026-08-30T12:00:00Z".to_string(),
            )
        );
    }

    #[test]
    fn task_search_supports_cjk_short_queries_and_mixed_script_substrings() {
        let dir = tempdir().unwrap();
        let db_path = camino::Utf8PathBuf::from_path_buf(dir.path().join("search.db")).unwrap();
        let index = SearchIndex::open(&db_path).unwrap();
        let tasks_dir = camino::Utf8PathBuf::from_path_buf(dir.path().join("tasks")).unwrap();
        let mixed_task = tasks_dir.join("task-001");
        std::fs::create_dir_all(mixed_task.join("authoring").as_std_path()).unwrap();
        crate::storage::write_json(
            &mixed_task.join("task.json"),
            &TaskState {
                commit_source_marker_enabled: false,

                forge_naming: None,
                version: crate::domain::VERSION.to_string(),
                id: "task-001".to_string(),
                title: Some("随便用askUserQuestion".to_string()),
                description: None,
                uuid: None,
                origin: None,
            },
        )
        .unwrap();
        std::fs::write(
            mixed_task
                .join("authoring")
                .join("requirement.md")
                .as_std_path(),
            "随便用askUserQuestion工具问我几个问题",
        )
        .unwrap();
        index.index_task(&mixed_task, "task-001").unwrap();

        let hello_task = tasks_dir.join("task-002");
        std::fs::create_dir_all(hello_task.join("authoring").as_std_path()).unwrap();
        crate::storage::write_json(
            &hello_task.join("task.json"),
            &TaskState {
                commit_source_marker_enabled: false,

                forge_naming: None,
                version: crate::domain::VERSION.to_string(),
                id: "task-002".to_string(),
                title: Some("你好".to_string()),
                description: None,
                uuid: None,
                origin: None,
            },
        )
        .unwrap();
        index.index_task(&hello_task, "task-002").unwrap();

        for query in ["随便", "askUser", "工具问"] {
            let results = index
                .search_tasks_in_task_roots(query, &[tasks_dir.to_string()], 10)
                .unwrap();
            assert_eq!(results.len(), 1, "query={query}");
            assert_eq!(results[0].task_path, mixed_task.as_str(), "query={query}");
            assert!(
                results[0]
                    .match_preview
                    .to_lowercase()
                    .contains(&query.to_lowercase()),
                "query={query}, preview={}",
                results[0].match_preview
            );
            let preview_lower = results[0].match_preview.to_lowercase();
            let query_lower = query.to_lowercase();
            let match_byte = preview_lower.find(&query_lower).unwrap();
            assert!(
                preview_lower[..match_byte].chars().count() <= 32,
                "query={query}, preview={}",
                results[0].match_preview
            );
        }

        let hello_results = index
            .search_tasks_in_task_roots("你好", &[tasks_dir.to_string()], 10)
            .unwrap();
        assert_eq!(hello_results.len(), 1);
        assert_eq!(hello_results[0].task_path, hello_task.as_str());
        assert_eq!(hello_results[0].match_preview, "你好");

        let issue_results = index
            .search_tasks_in_task_roots("问题", &[tasks_dir.to_string()], 10)
            .unwrap();
        assert_eq!(issue_results.len(), 1);
        assert_eq!(
            issue_results[0].match_preview,
            "随便用askUserQuestion工具问我几个问题"
        );
    }

    #[test]
    fn long_match_preview_keeps_the_keyword_near_the_front() {
        let text = format!("{}关键词{}", "前置内容".repeat(30), "后置内容".repeat(30));
        let preview = excerpt_around_search_term(&text, "关键词").unwrap();
        let match_byte = preview.find("关键词").unwrap();

        assert!(preview.starts_with('…'));
        assert!(preview[..match_byte].chars().count() <= 11);
        assert!(preview.ends_with('…'));
    }
}
