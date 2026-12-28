//! The automatic Multica baseline is a local ref, not the user's current checkout.
//! Pin its commit once at admission and pass it to the existing worktree launcher.
use anyhow::{Result, ensure};
use camino::Utf8Path;

use crate::app::{
    App, ConversationWorkLocation, CreateConversationTaskCommand, PreparedConversationTask,
    PreparedRun,
};
use crate::config::ConversationRunMode;
use crate::git::GitSourceControlService;
use crate::multica_delivery::local::StoreError;

fn fork_commit(repo: &Utf8Path, selected: Option<&str>) -> Result<String> {
    let branch = selected
        .filter(|name| !name.is_empty())
        .ok_or(StoreError::InvalidSource)?;
    let snapshot = GitSourceControlService::default().branch_picker_snapshot(repo)?;
    ensure!(
        snapshot.operation_in_progress.is_none() && !snapshot.lock.locked,
        StoreError::Unavailable
    );
    snapshot
        .branches
        .into_iter()
        .find(|item| item.name == branch && !item.target_oid.is_empty())
        .map(|item| item.target_oid)
        .ok_or_else(|| StoreError::InvalidSource.into())
}

pub(super) fn prepare(
    worker: &App,
    command: &CreateConversationTaskCommand,
) -> Result<(PreparedConversationTask, PreparedRun)> {
    ensure!(
        command.run_mode == ConversationRunMode::Direct
            && command.work_location == ConversationWorkLocation::Worktree
            && command.connection_ids.is_empty(),
        StoreError::InvalidSource
    );
    let fork = fork_commit(&worker.paths.repo_root, command.selected_branch.as_deref())?;
    let task = worker.prepare_conversation_task(command)?;
    let run = worker.prepare_run_in_worktree_at(task.task_id(), None, fork)?;
    Ok((task, run))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_baseline_is_pinned_without_switching_the_users_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Utf8Path::from_path(dir.path()).unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::background_command("git")
                .current_dir(repo)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-b", "feature-a"]);
        git(&["commit", "--allow-empty", "-m", "baseline"]);
        let baseline = git(&["rev-parse", "HEAD"]);
        git(&["branch", "develop"]);
        git(&["commit", "--allow-empty", "-m", "local change"]);
        let head = git(&["rev-parse", "HEAD"]);
        assert_ne!(baseline, head);
        std::fs::write(repo.join("draft.txt"), b"user changes").unwrap();
        assert_eq!(fork_commit(repo, Some("develop")).unwrap(), baseline);
        assert!(fork_commit(repo, Some("unknown")).is_err());
        assert!(fork_commit(repo, None).is_err());
        assert_eq!(git(&["branch", "--show-current"]), "feature-a");
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        assert_eq!(
            std::fs::read(repo.join("draft.txt")).unwrap(),
            b"user changes"
        );
    }
}
