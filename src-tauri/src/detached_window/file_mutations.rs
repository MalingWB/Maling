use std::path::{Path, PathBuf};

use crate::commands::{CommandErrorVm, CommandResult};
use crate::workspace_files::path_is_within;

use super::{Registry, Transfer, WorkspaceWindows, error};

const FILE_OPEN_IN_DETACHED_WINDOW: &str = "workspace-file.open-in-detached-window";

impl Transfer {
    fn detached_file_path(&self) -> CommandResult<Option<&Path>> {
        let resource = &self.data["resource"];
        if resource["kind"].as_str() != Some("file") {
            return Ok(None);
        }
        let path = resource["locator"]["canonicalPath"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or_else(error)?;
        Ok(Some(path))
    }
}

impl Registry {
    pub(super) fn check_file_window_open(&self, transfer: &Transfer) -> CommandResult<()> {
        if let Some(file) = transfer.detached_file_path()?
            && self
                .file_renames
                .iter()
                .any(|source| path_is_within(file, source))
        {
            return Err(CommandErrorVm::new(
                "workspace-file.changed-on-disk",
                serde_json::Value::Null,
            ));
        }
        Ok(())
    }
}

pub(crate) struct FileRenameReservation {
    windows: WorkspaceWindows,
    source: PathBuf,
}

impl WorkspaceWindows {
    pub(crate) fn reserve_file_rename(
        &self,
        source: &Path,
    ) -> CommandResult<FileRenameReservation> {
        let mut registry = self.0.lock().map_err(|_| error())?;
        for entry in registry.entries.values() {
            if let Some(file) = entry.transfer.detached_file_path()?
                && path_is_within(file, source)
            {
                return Err(CommandErrorVm::new(
                    FILE_OPEN_IN_DETACHED_WINDOW,
                    serde_json::Value::Null,
                ));
            }
        }
        let source = source.to_path_buf();
        registry.file_renames.push(source.clone());
        // The blocking task holds the reservation rather than the registry lock while doing I/O.
        Ok(FileRenameReservation {
            windows: self.clone(),
            source,
        })
    }
}

impl Drop for FileRenameReservation {
    fn drop(&mut self) {
        if let Ok(mut registry) = self.windows.0.lock()
            && let Some(index) = registry
                .file_renames
                .iter()
                .position(|path| path == &self.source)
        {
            registry.file_renames.swap_remove(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FILE_OPEN_IN_DETACHED_WINDOW, Transfer, WorkspaceWindows};
    use crate::state::{DesktopContext, DesktopState};
    use crate::workspace_files::{
        RenameWorkspaceEntryInput, WorkspaceFileRuntime, rename_workspace_entry,
    };
    use camino::Utf8PathBuf;
    use gold_band::config::{ConversationWorkspaceEntry, RuntimeConfig};
    use std::path::Path;
    use tauri::Manager;

    const ISOLATED_RENAME_TEST: &str = "GOLD_BAND_DETACHED_RENAME_TEST";

    fn file_transfer(project_id: &str, path: &Path) -> Transfer {
        Transfer {
            key: format!("file:{project_id}:{}", path.display()),
            title: "draft.md".into(),
            data: serde_json::json!({"resource": {
                "kind": "file", "projectId": project_id,
                "locator": {"canonicalPath": path}
            }}),
        }
    }

    #[test]
    fn file_window_reservation_waits_for_an_overlapping_rename() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("docs");
        let in_source = file_transfer("project", &source.join("draft.md"));
        let sibling = file_transfer("project", &temp.path().join("docs-other/draft.md"));
        let windows = WorkspaceWindows::default();
        let rename = windows.reserve_file_rename(&source).unwrap();
        let other_rename = windows.reserve_file_rename(&source).unwrap();
        drop(other_rename);
        {
            let registry = windows.0.lock().unwrap();
            assert_eq!(
                registry
                    .check_file_window_open(&in_source)
                    .unwrap_err()
                    .code,
                "workspace-file.changed-on-disk"
            );
            assert!(registry.check_file_window_open(&sibling).is_ok());
        }
        drop(rename);
        assert!(
            windows
                .0
                .lock()
                .unwrap()
                .check_file_window_open(&in_source)
                .is_ok()
        );
    }

    #[test]
    fn rename_waits_until_the_detached_file_editor_closes() {
        if std::env::var_os(ISOLATED_RENAME_TEST).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = gold_band::process::background_command(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::rename_waits_until_the_detached_file_editor_closes"
                    )
                    .trim_start_matches("gold_band_desktop::"),
                ])
                .arg("--nocapture")
                .env(ISOLATED_RENAME_TEST, "1")
                .env(
                    gold_band::storage::active_storage_path_config().home_env_var,
                    home.path(),
                )
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        tauri::async_runtime::block_on(check_rename());
    }

    async fn check_rename() {
        let temp = tempfile::tempdir().unwrap();
        // Match the canonical locator emitted by the file service, including macOS /var aliases.
        let repo = Utf8PathBuf::from_path_buf(temp.path().canonicalize().unwrap()).unwrap();
        let source = repo.join("docs");
        let file = source.join("draft.md");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(&file, "saved on disk").unwrap();
        std::fs::create_dir(repo.join("docs-other")).unwrap();
        let context = DesktopContext {
            repo_root: repo.clone(),
            config: RuntimeConfig::default(),
            recent_workspaces: Vec::new(),
            needs_workspace: false,
            connection_mcp_endpoint: None,
        };
        let core = context.app();
        let project_id = core.paths.project_id.clone();
        core.with_state(|state| {
            state
                .conversation_workspaces
                .push(ConversationWorkspaceEntry {
                    project_id: project_id.clone(),
                    workspace_path: repo.to_string(),
                    name: "Detached editor test".into(),
                    added_at: String::new(),
                });
            (true, ())
        })
        .unwrap();
        let app = tauri::test::mock_app();
        app.manage(DesktopState::new(context));
        app.manage(WorkspaceFileRuntime::default());
        app.manage(WorkspaceWindows::default());
        let windows = app.state::<WorkspaceWindows>();
        // The same physical file can be reached from another workspace scope.
        let (owner, _) = windows
            .0
            .lock()
            .unwrap()
            .reserve(file_transfer("other-project", file.as_std_path()));
        let rename = |old: &str, new: &str| {
            rename_workspace_entry(
                app.state(),
                app.state(),
                app.state(),
                RenameWorkspaceEntryInput {
                    project_id: project_id.clone(),
                    workspace_path: None,
                    relative_path: old.into(),
                    new_name: new.into(),
                },
            )
        };

        for (old, new) in [("docs/draft.md", "renamed.md"), ("docs", "renamed")] {
            let result = rename(old, new).await;
            assert_eq!(result.unwrap_err().code, FILE_OPEN_IN_DETACHED_WINDOW);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved on disk");
        }
        assert_eq!(
            rename("docs-other", "other").await.unwrap().relative_path,
            "other"
        );

        assert!(windows.0.lock().unwrap().remove(&owner.label));
        let renamed = rename("docs", "renamed").await.unwrap();
        assert_eq!(renamed.relative_path, "renamed");
        assert_eq!(
            std::fs::read_to_string(repo.join("renamed/draft.md")).unwrap(),
            "saved on disk"
        );
    }
}
