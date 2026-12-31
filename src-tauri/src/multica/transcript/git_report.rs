//! One managed execution (or one follow-up), never an inventory of the local Run.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use camino::Utf8PathBuf;
use gold_band::{
    acp::{
        branches::event_branch_id,
        events::AcpUiEvent,
        turn_files::{TurnFileChangeSetStatus, TurnFileStore, change_set_id},
    },
    app::{AcpLiveEventContext, App},
    git::{GitReportRepository, changed_repositories},
    runtime::RunState,
    storage::GoldBandPaths,
};

use super::safe_component;

const MAX_CHANGE_SETS: usize = 256;
const MAX_FILES: usize = 4096;
const MAX_PATH_BYTES: usize = 4096;

type Locators = BTreeSet<(Utf8PathBuf, String)>;

struct Execution {
    paths: GoldBandPaths,
    workspace: Utf8PathBuf,
    task_id: String,
    task_uuid: Option<String>,
    run_id: String,
    // Taking the set seals even callbacks retained by a Direct session.
    pending: Mutex<Option<Locators>>,
}

#[derive(Clone)]
pub(crate) struct GitChanges(Arc<Execution>);

impl GitChanges {
    pub(crate) fn new(app: &App, run: &RunState) -> Self {
        Self::for_run(&app.paths, run)
    }

    fn for_run(paths: &GoldBandPaths, run: &RunState) -> Self {
        Self(Arc::new(Execution {
            paths: paths.clone(),
            workspace: run
                .worktree
                .as_ref()
                .map_or_else(|| paths.repo_root.clone(), |worktree| worktree.path.clone()),
            task_id: run.task_id.clone(),
            task_uuid: run.task_uuid.clone(),
            run_id: run.id.clone(),
            pending: Mutex::new(Some(Locators::new())),
        }))
    }

    pub(crate) fn observe(&self, context: &AcpLiveEventContext, event: &AcpUiEvent) {
        let scope = &self.0;
        if event.kind != "fileChangeSet"
            || context.task_id != scope.task_id
            || context.run_id != scope.run_id
            || context.task_uuid.is_none()
            || context.task_uuid != scope.task_uuid
        {
            return;
        }
        let Some(raw) = event.raw.as_ref() else {
            return;
        };
        let Some(turn) = raw["turnId"].as_str().filter(|turn| !turn.is_empty()) else {
            return;
        };
        let id = change_set_id(turn, &event_branch_id(event));
        if raw["changeSetId"].as_str() != Some(id.as_str()) {
            return;
        }
        let Some(dir) = scope.attempt_dir(context) else {
            return;
        };
        if let Ok(mut pending) = scope.pending.lock()
            && let Some(locators) = pending.as_mut()
            && locators.len() < MAX_CHANGE_SETS
        {
            locators.insert((dir, id));
        }
    }

    pub(crate) async fn collect(&self) -> Vec<GitReportRepository> {
        let Some(locators) = self.0.pending.lock().ok().and_then(|mut set| set.take()) else {
            return vec![];
        };
        if locators.is_empty() {
            return vec![];
        }
        let workspace = self.0.workspace.clone();
        tokio::task::spawn_blocking(move || {
            let files = changed_files(locators, &workspace);
            if files.is_empty() {
                return vec![];
            }
            changed_repositories(&workspace, &files)
        })
        .await
        .unwrap_or_default()
    }
}

impl Execution {
    fn attempt_dir(&self, ctx: &AcpLiveEventContext) -> Option<Utf8PathBuf> {
        if ![
            &self.task_id,
            &self.run_id,
            &ctx.round_id,
            &ctx.node_id,
            &ctx.attempt_id,
        ]
        .into_iter()
        .all(|part| safe_component(part))
        {
            return None;
        }
        let dir = match (&ctx.outer_node_id, &ctx.outer_attempt_id) {
            (None, None) => self.paths.attempt_dir(
                &self.task_id,
                &self.run_id,
                &ctx.round_id,
                &ctx.node_id,
                &ctx.attempt_id,
            ),
            (Some(node), Some(attempt)) if safe_component(node) && safe_component(attempt) => {
                self.paths.dynamic_node_attempt_dir(
                    &self.task_id,
                    &self.run_id,
                    &ctx.round_id,
                    node,
                    attempt,
                    &ctx.node_id,
                    &ctx.attempt_id,
                )
            }
            _ => return None,
        };
        (dir.as_str().len() <= MAX_PATH_BYTES).then_some(dir)
    }
}

fn changed_files(locators: Locators, workspace: &camino::Utf8Path) -> Vec<Utf8PathBuf> {
    // ACP records the display root with forward slashes. Never resolve or probe that
    // untrusted value: a different leaf checkout cannot expand this Run's authority.
    let expected = workspace.as_str().replace('\\', "/");
    let mut files = BTreeSet::new();
    'sets: for (dir, id) in locators {
        let store = TurnFileStore::new(dir, Default::default());
        let Ok(set) = store.read_change_set_metadata(&id) else {
            tracing::debug!(code = "multica.git.change_set_unavailable");
            continue;
        };
        if set.id != id
            || change_set_id(&set.turn_id, &set.branch_id) != id
            || set.status == TurnFileChangeSetStatus::Capturing
            || set.workspace_root.as_deref() != Some(expected.as_str())
        {
            tracing::debug!(code = "multica.git.change_set_mismatch");
            continue;
        }
        for change in set.changes {
            for path in [Some(change.logical_path), change.previous_logical_path]
                .into_iter()
                .flatten()
            {
                if !path.is_empty() && path.len() <= MAX_PATH_BYTES {
                    files.insert(Utf8PathBuf::from(path));
                    if files.len() == MAX_FILES {
                        break 'sets;
                    }
                }
            }
        }
    }
    files.into_iter().collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use camino::Utf8Path;
    use gold_band::acp::turn_files::TurnFileToolTerminalOutcome;
    use serde_json::json;

    pub(crate) fn fixture(root: &Utf8Path) -> (GitChanges, AcpLiveEventContext, Utf8PathBuf) {
        let mut paths = GoldBandPaths::new(root.join("project"));
        paths.runtime_root = root.join("runtime");
        let run: RunState = serde_json::from_value(json!({
            "version":"0.1", "task_id":"task", "task_uuid":"task-uuid", "id":"run",
            "status":"completed", "outcome":"success", "started_at":"1Z", "updated_at":"2Z",
            "workflow_snapshot":"workflow", "worktree":{"path":root,"branch":"test","forkCommit":"base"}
        })).unwrap();
        let context = AcpLiveEventContext {
            task_uuid: run.task_uuid.clone(),
            ..super::super::projector::test_context()
        };
        let attempt = paths.attempt_dir("task", "run", "round", "node", "a");
        (GitChanges::for_run(&paths, &run), context, attempt)
    }

    pub(crate) fn repository(root: &Utf8Path, url: &str) {
        std::fs::create_dir_all(root).unwrap();
        for args in [
            &["init", "-b", "test"][..],
            &["remote", "add", "origin", url],
        ] {
            let output = gold_band::process::background_command("git")
                .current_dir(root)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
    }

    pub(crate) fn record(dir: &Utf8Path, root: &Utf8Path, turn: &str, path: &str) -> AcpUiEvent {
        let store = TurnFileStore::new(dir.to_owned(), Default::default());
        let diff =
            json!({"content":[{"type":"diff","path":path,"oldText":"before","newText":"after"}]});
        store
            .capture_event_diffs(turn, "prompt", "root", "edit", 1, "1Z", &diff)
            .unwrap();
        let set = store
            .finalize_turn_branch_with_attachments(
                turn,
                "prompt",
                "root",
                "1Z",
                "2Z",
                &[("edit".into(), TurnFileToolTerminalOutcome::Succeeded)].into(),
                Some(root),
                &Default::default(),
                false,
            )
            .unwrap()
            .unwrap();
        serde_json::from_value(json!({
            "id":format!("turn-file-change-set:{}", set.id), "kind":"fileChangeSet",
            "timestamp":"2Z", "seq":2, "status":"finalized",
            "raw":{"changeSetId":set.id,"turnId":turn,"promptEventId":"prompt",
                   "_meta":{"goldBandConversation":{"branchId":"root"}}}
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn only_observed_workflow_attempts_are_collected_and_sealed_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let (changes, context, dir) = fixture(root);
        repository(root, "https://example.invalid/a.git");
        repository(&root.join("child"), "https://example.invalid/b.git");
        // Same turn and branch yield the same change set ID under different attempts.
        let main = record(&dir, root, "turn", "src/main.rs");
        let nested = AcpLiveEventContext {
            outer_node_id: Some("outer".into()),
            outer_attempt_id: Some("first".into()),
            ..context.clone()
        };
        let inner = changes
            .0
            .paths
            .dynamic_node_attempt_dir("task", "run", "round", "outer", "first", "node", "a");
        let child = record(&inner, root, "turn", "child/src/lib.rs");
        let retained = changes.clone();
        retained.observe(&nested, &child);
        retained.observe(&context, &main);
        retained.observe(&context, &main);
        assert_eq!(changes.0.pending.lock().unwrap().as_ref().unwrap().len(), 2);
        let rows = changes.collect().await;
        let remotes: BTreeSet<_> = rows.iter().map(|row| row.repository.as_str()).collect();
        assert_eq!(
            remotes,
            [
                "https://example.invalid/a.git",
                "https://example.invalid/b.git"
            ]
            .into()
        );
        retained.observe(&context, &main);
        assert!(retained.collect().await.is_empty());
    }

    #[tokio::test]
    async fn wrong_identity_turn_or_workspace_never_authorizes_a_repository() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let (changes, context, dir) = fixture(root);
        repository(&root.join("project"), "https://example.invalid/other.git");
        let mut edit = record(&dir, root, "old", "project/file");
        let mut other = context.clone();
        other.task_uuid = Some("foreign".into());
        changes.observe(&other, &edit);
        other = context.clone();
        other.outer_attempt_id = Some("half-locator".into());
        changes.observe(&other, &edit);
        other = context.clone();
        other.node_id = "../node".into();
        changes.observe(&other, &edit);
        edit.raw.as_mut().unwrap()["turnId"] = json!("new");
        changes.observe(&context, &edit);
        let foreign = record(&dir, &root.join("project"), "new", "project/file");
        changes.observe(&context, &foreign);
        assert_eq!(changes.0.pending.lock().unwrap().as_ref().unwrap().len(), 1);
        assert!(changes.collect().await.is_empty());
    }
}
