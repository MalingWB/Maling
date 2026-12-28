//! Create, rename, move, copy, delete (to system trash) and restore workspace entries.
//! Callers resolve and authorize paths; these functions only mutate.

use std::fs::OpenOptions;
use std::path::Path;

use crate::commands::CommandResult;

use super::models::{WorkspaceDirectoryEntryVm, WorkspaceEntryKindInput};
use super::paths::{
    ResolvedWorkspaceRoot, display_path, error, io_path_error, path_is_within, validate_entry_name,
};
use super::service::entry_vm_for_path;
use super::trash_bin::{TrashError, TrashedEntry, move_to_trash, restore_from_trash};

pub(crate) fn create_entry(
    root: &ResolvedWorkspaceRoot,
    parent: &Path,
    name: &str,
    kind: WorkspaceEntryKindInput,
) -> CommandResult<WorkspaceDirectoryEntryVm> {
    validate_entry_name(name)?;
    let target = parent.join(name);
    match kind {
        WorkspaceEntryKindInput::File => OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map(drop),
        WorkspaceEntryKindInput::Directory => std::fs::create_dir(&target),
    }
    .map_err(|io_error| io_path_error(io_error, &target, "write"))?;
    entry_vm_for_path(root, &target)
}

pub(crate) fn rename_entry(
    root: &ResolvedWorkspaceRoot,
    source: &Path,
    new_name: &str,
) -> CommandResult<WorkspaceDirectoryEntryVm> {
    validate_entry_name(new_name)?;
    let target = source
        .parent()
        .ok_or_else(|| {
            error(
                "workspace-file.path-invalid",
                serde_json::json!({ "path": display_path(source) }),
            )
        })?
        .join(new_name);
    if target.as_os_str() == source.as_os_str() {
        return entry_vm_for_path(root, source);
    }
    relocate_entry(root, source, &target)
}

/// Moves an entry into another directory of the same workspace root (same volume, so `rename`
/// is atomic). `new_name` defaults to the current name. Rejects an occupied destination and a
/// directory moved into itself or a descendant.
pub(crate) fn move_entry(
    root: &ResolvedWorkspaceRoot,
    source: &Path,
    target_parent: &Path,
    new_name: Option<&str>,
) -> CommandResult<WorkspaceDirectoryEntryVm> {
    let name: String = new_name.map(str::to_string).unwrap_or_else(|| {
        source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    validate_entry_name(&name)?;
    let target = target_parent.join(&name);
    if target.as_os_str() == source.as_os_str() {
        return entry_vm_for_path(root, source);
    }
    if source.is_dir() && path_is_within(target_parent, source) {
        return Err(error(
            "workspace-file.path-invalid",
            serde_json::json!({ "path": display_path(&target), "reason": "into-self" }),
        ));
    }
    relocate_entry(root, source, &target)
}

fn relocate_entry(
    root: &ResolvedWorkspaceRoot,
    source: &Path,
    target: &Path,
) -> CommandResult<WorkspaceDirectoryEntryVm> {
    gold_band::storage::publish_noreplace(source, target)
        .map_err(|io| io_path_error(io, target, "write"))?;
    entry_vm_for_path(root, target)
}

/// Copies a file or a whole directory. An occupied name yields the next free Explorer-style
/// name (`name (2).ext`, `name (2)`); permissions are preserved for files. The caller keeps the
/// final component unresolved, so a symlink is copied as the link itself on Unix and refused on
/// Windows (no privilege) instead of following it out of the workspace; a directory is never
/// copied into its own subtree.
pub(crate) fn copy_entry(
    root: &ResolvedWorkspaceRoot,
    source: &Path,
    target_parent: &Path,
) -> CommandResult<WorkspaceDirectoryEntryVm> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|io_error| io_path_error(io_error, source, "read"))?;
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let target = unique_destination(target_parent, &name)?;
    if metadata.is_dir() && path_is_within(target_parent, source) {
        return Err(error(
            "workspace-file.path-invalid",
            serde_json::json!({ "path": display_path(&target), "reason": "into-self" }),
        ));
    }
    // Only publish once every child has copied successfully. TempDir owns cleanup on error;
    // the final rename never replaces a destination created by another writer in the meantime.
    let stage = tempfile::Builder::new()
        .prefix(".gold-band-copy-")
        .tempdir_in(target_parent)
        .map_err(|io| io_path_error(io, target_parent, "write"))?;
    let payload = stage.path().join("entry");
    copy_one(source, &payload, &metadata)?;
    if metadata.is_dir() && !metadata.is_symlink() {
        for item in walkdir::WalkDir::new(source)
            .min_depth(1)
            .follow_links(false)
            .follow_root_links(false)
        {
            let item = item.map_err(|err| io_path_error(err.into(), source, "read"))?;
            let relative = item
                .path()
                .strip_prefix(source)
                .expect("walker entries are rooted at source");
            let meta = item
                .metadata()
                .map_err(|err| io_path_error(err.into(), item.path(), "read"))?;
            copy_one(item.path(), &payload.join(relative), &meta)?;
        }
    }
    gold_band::storage::publish_noreplace(&payload, &target)
        .map_err(|io| io_path_error(io, &target, "write"))?;
    entry_vm_for_path(root, &target)
}

/// `name.ext` → `name (2).ext`, `name (3).ext` …; directories have no extension to split.
/// An exhausted range is a structured error, never a silent overwrite.
pub(crate) fn unique_destination(parent: &Path, name: &str) -> CommandResult<std::path::PathBuf> {
    let candidate = parent.join(name);
    if std::fs::symlink_metadata(&candidate).is_err() {
        return Ok(candidate);
    }
    let (stem, dot_ext) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    };
    (2..=10_000)
        .map(|counter| parent.join(format!("{stem} ({counter}){dot_ext}")))
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
        .ok_or_else(|| {
            error(
                "workspace-file.already-exists",
                serde_json::json!({ "path": display_path(&candidate) }),
            )
        })
}

fn copy_one(source: &Path, target: &Path, metadata: &std::fs::Metadata) -> CommandResult<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(error(
                "workspace-file.path-invalid",
                serde_json::json!({ "path": display_path(source), "reason": "symlink" }),
            ));
        }
    }
    #[cfg(unix)]
    if metadata.is_symlink() {
        let link = std::fs::read_link(source).map_err(|io| io_path_error(io, source, "read"))?;
        return std::os::unix::fs::symlink(link, target)
            .map_err(|io| io_path_error(io, source, "write"));
    }
    if metadata.is_dir() {
        std::fs::create_dir(target)
    } else {
        std::fs::copy(source, target).map(|_| ())
    }
    .map_err(|io| io_path_error(io, source, "write"))
}

pub(crate) fn delete_entry(
    root: &ResolvedWorkspaceRoot,
    path: &Path,
) -> CommandResult<(WorkspaceDirectoryEntryVm, TrashedEntry)> {
    let entry = entry_vm_for_path(root, path)?;
    let trashed =
        move_to_trash(path).map_err(|trash_error| trash_command_error(path, trash_error))?;
    Ok((entry, trashed))
}

pub(crate) fn restore_entry(
    root: &ResolvedWorkspaceRoot,
    trashed: &TrashedEntry,
) -> CommandResult<WorkspaceDirectoryEntryVm> {
    let original = &trashed.original_path;
    let parent_within_root = original
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .is_some_and(|parent| path_is_within(&parent, &root.path));
    if !parent_within_root {
        return Err(error(
            "workspace-file.restore-unavailable",
            serde_json::json!({ "path": display_path(original), "reason": "parent-missing" }),
        ));
    }
    restore_from_trash(trashed)
        .map_err(|trash_error| trash_command_error(original, trash_error))?;
    entry_vm_for_path(root, original)
}

fn trash_command_error(path: &Path, trash_error: TrashError) -> crate::commands::CommandErrorVm {
    let path = display_path(path);
    match trash_error {
        TrashError::Collision => error(
            "workspace-file.already-exists",
            serde_json::json!({ "path": path }),
        ),
        TrashError::Unavailable(reason) => error(
            "workspace-file.restore-unavailable",
            serde_json::json!({ "path": path, "reason": reason }),
        ),
        TrashError::Failed(reason) => error(
            "workspace-file.trash-failed",
            serde_json::json!({ "path": path, "reason": reason }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_files::paths::resolve_workspace_entry_path;
    use tempfile::tempdir;

    fn root_for(path: &Path) -> ResolvedWorkspaceRoot {
        ResolvedWorkspaceRoot {
            project_id: "project-1".to_string(),
            path: path.to_path_buf(),
            workspace_scope_path: None,
            config: gold_band::config::WorkspaceFilesConfig::default(),
        }
    }

    #[test]
    fn relocation_commit_never_replaces_another_writers_file() {
        let dir = tempdir().unwrap();
        let root = root_for(dir.path());
        let source = dir.path().join("source");
        let target = dir.path().join("destination");
        std::fs::write(&source, b"mine").unwrap();
        assert!(!target.exists());
        std::fs::write(&target, b"theirs").unwrap();
        let err = relocate_entry(&root, &source, &target).unwrap_err();
        assert_eq!(err.code, "workspace-file.already-exists");
        assert_eq!(std::fs::read(&source).unwrap(), b"mine");
        assert_eq!(std::fs::read(&target).unwrap(), b"theirs");
    }

    #[test]
    fn move_entry_moves_files_and_directories_and_rejects_bad_targets() {
        let dir = tempdir().unwrap();
        let root = root_for(dir.path());
        std::fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        std::fs::write(dir.path().join("src/a.txt"), "a").unwrap();
        std::fs::create_dir_all(dir.path().join("dst")).unwrap();
        let moved = move_entry(
            &root,
            &dir.path().join("src/a.txt"),
            &dir.path().join("dst"),
            None,
        )
        .unwrap();
        assert_eq!(moved.relative_path, "dst/a.txt");
        assert!(!dir.path().join("src/a.txt").exists());
        let renamed = move_entry(
            &root,
            &dir.path().join("dst/a.txt"),
            &dir.path().join("dst"),
            Some("b.txt"),
        )
        .unwrap();
        assert_eq!(renamed.relative_path, "dst/b.txt");
        // Occupied destination, directory into itself and invalid names are structured errors.
        std::fs::write(dir.path().join("src/c.txt"), "c").unwrap();
        let occupied = move_entry(
            &root,
            &dir.path().join("src/c.txt"),
            &dir.path().join("dst"),
            Some("b.txt"),
        )
        .unwrap_err();
        assert_eq!(occupied.code, "workspace-file.already-exists");
        assert_eq!(std::fs::read(dir.path().join("src/c.txt")).unwrap(), b"c");
        assert_eq!(std::fs::read(dir.path().join("dst/b.txt")).unwrap(), b"a");
        let into_self = move_entry(
            &root,
            &dir.path().join("src"),
            &dir.path().join("src/nested"),
            None,
        )
        .unwrap_err();
        assert_eq!(into_self.code, "workspace-file.path-invalid");
        assert_eq!(into_self.params["reason"], "into-self");
        let invalid = move_entry(
            &root,
            &dir.path().join("src/c.txt"),
            &dir.path().join("dst"),
            Some("bad/name"),
        )
        .unwrap_err();
        assert_eq!(invalid.code, "workspace-file.name-invalid");
        assert_eq!(invalid.params["reason"], "invalid-character");
        assert_eq!(std::fs::read(dir.path().join("src/c.txt")).unwrap(), b"c");
    }

    #[test]
    fn copy_entry_picks_the_next_free_name_and_copies_directories() {
        let dir = tempdir().unwrap();
        let root = root_for(dir.path());
        std::fs::create_dir_all(dir.path().join("pkg/lib")).unwrap();
        std::fs::write(dir.path().join("pkg/lib/x.rs"), "x").unwrap();
        std::fs::create_dir_all(dir.path().join("out")).unwrap();
        let first = copy_entry(
            &root,
            &dir.path().join("pkg/lib/x.rs"),
            &dir.path().join("out"),
        )
        .unwrap();
        assert_eq!(first.relative_path, "out/x.rs");
        let second = copy_entry(
            &root,
            &dir.path().join("pkg/lib/x.rs"),
            &dir.path().join("out"),
        )
        .unwrap();
        assert_eq!(second.relative_path, "out/x (2).rs");
        let folder = copy_entry(&root, &dir.path().join("pkg"), &dir.path().join("out")).unwrap();
        assert_eq!(folder.relative_path, "out/pkg");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("out/pkg/lib/x.rs")).unwrap(),
            "x"
        );
        assert_eq!(
            unique_destination(dir.path(), "notes")
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "notes"
        );
        // Copying a directory into its own subtree is refused before anything is written.
        std::fs::create_dir_all(dir.path().join("out/pkg/inner")).unwrap();
        let into_self = copy_entry(
            &root,
            &dir.path().join("out/pkg"),
            &dir.path().join("out/pkg/inner"),
        )
        .unwrap_err();
        assert_eq!(into_self.code, "workspace-file.path-invalid");
        assert_eq!(into_self.params["reason"], "into-self");
    }

    #[test]
    fn failed_directory_copy_does_not_publish_a_partial_and_can_retry_at_the_same_name() {
        let dir = tempdir().unwrap();
        let workspace = root_for(dir.path());
        let source = dir.path().join("source");
        let dest = dir.path().join("destination");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(source.join("keep.txt"), b"preserve").unwrap();
        let blocked = source.join("nested/blocked");
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::write(&blocked, b"locked").unwrap();
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&blocked)
                .unwrap()
        };
        #[cfg(unix)]
        let held = std::os::unix::net::UnixListener::bind(&blocked).unwrap();
        assert!(copy_entry(&workspace, &source, &dest).is_err());
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
        drop(held);
        std::fs::remove_file(&blocked).unwrap();
        assert_eq!(
            copy_entry(&workspace, &source, &dest)
                .unwrap()
                .relative_path,
            "destination/source"
        );
        assert_eq!(
            std::fs::read(dest.join("source/keep.txt")).unwrap(),
            b"preserve"
        );
    }

    #[cfg(windows)]
    #[test]
    fn rejects_directory_junctions_both_as_source_and_inside_a_copy() {
        let dir = tempdir().unwrap();
        let workspace = root_for(dir.path());
        let source = dir.path().join("source");
        let dest = dir.path().join("destination");
        let linked = dir.path().join("linked");
        for path in [&source, &dest, &linked] {
            std::fs::create_dir(path).unwrap();
        }
        let link = source.join("junction");
        let status = gold_band::process::background_command("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&linked)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        for path in [&link, &source] {
            let failure = copy_entry(&workspace, path, &dest).unwrap_err();
            assert_eq!(failure.code, "workspace-file.path-invalid");
            assert_eq!(failure.params["reason"], "symlink");
            assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
        }
    }

    fn root(path: &Path) -> ResolvedWorkspaceRoot {
        ResolvedWorkspaceRoot {
            project_id: "project-1".to_string(),
            path: std::fs::canonicalize(path).unwrap(),
            workspace_scope_path: None,
            config: gold_band::config::WorkspaceFilesConfig::default(),
        }
    }

    #[test]
    fn creates_an_empty_file_and_a_directory_without_overwriting() {
        let dir = tempdir().unwrap();
        let workspace = root(dir.path());

        let file = create_entry(
            &workspace,
            &workspace.path,
            "notes.md",
            WorkspaceEntryKindInput::File,
        )
        .unwrap();
        assert_eq!(file.kind, "file");
        assert_eq!(file.relative_path, "notes.md");
        assert_eq!(file.byte_length, Some(0));

        let folder = create_entry(
            &workspace,
            &workspace.path,
            "docs",
            WorkspaceEntryKindInput::Directory,
        )
        .unwrap();
        assert_eq!(folder.kind, "directory");
        assert!(!folder.has_children);

        std::fs::write(workspace.path.join("notes.md"), "keep").unwrap();
        let duplicate = create_entry(
            &workspace,
            &workspace.path,
            "notes.md",
            WorkspaceEntryKindInput::File,
        );
        assert_eq!(duplicate.unwrap_err().code, "workspace-file.already-exists");
        assert_eq!(
            std::fs::read_to_string(workspace.path.join("notes.md")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn rejects_names_that_escape_the_parent_or_are_empty() {
        let dir = tempdir().unwrap();
        let workspace = root(dir.path());
        for name in ["", "  ", "..", "a/b", "a\\b", " padded "] {
            let result = create_entry(
                &workspace,
                &workspace.path,
                name,
                WorkspaceEntryKindInput::File,
            );
            assert_eq!(
                result.unwrap_err().code,
                "workspace-file.name-invalid",
                "{name:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_reserved_names_and_characters() {
        let dir = tempdir().unwrap();
        let workspace = root(dir.path());
        for name in ["CON", "nul.txt", "a:b", "what?", "trailing."] {
            let result = create_entry(
                &workspace,
                &workspace.path,
                name,
                WorkspaceEntryKindInput::File,
            );
            assert_eq!(
                result.unwrap_err().code,
                "workspace-file.name-invalid",
                "{name:?}"
            );
        }
    }

    #[test]
    fn renames_within_the_same_parent_and_refuses_to_replace_another_entry() {
        let dir = tempdir().unwrap();
        let workspace = root(dir.path());
        std::fs::create_dir(workspace.path.join("src")).unwrap();
        std::fs::write(workspace.path.join("src").join("a.rs"), "a").unwrap();
        std::fs::write(workspace.path.join("src").join("b.rs"), "b").unwrap();
        let source = resolve_workspace_entry_path(&workspace, "src/a.rs").unwrap();

        let collision = rename_entry(&workspace, &source, "b.rs");
        assert_eq!(collision.unwrap_err().code, "workspace-file.already-exists");
        assert_eq!(
            std::fs::read_to_string(workspace.path.join("src").join("b.rs")).unwrap(),
            "b"
        );

        let renamed = rename_entry(&workspace, &source, "c.rs").unwrap();
        assert_eq!(renamed.relative_path, "src/c.rs");
        assert!(!workspace.path.join("src").join("a.rs").exists());
    }

    #[test]
    fn allows_a_case_only_rename() {
        let dir = tempdir().unwrap();
        let workspace = root(dir.path());
        std::fs::write(workspace.path.join("readme.md"), "doc").unwrap();
        let source = resolve_workspace_entry_path(&workspace, "readme.md").unwrap();

        let renamed = rename_entry(&workspace, &source, "README.md").unwrap();

        assert_eq!(renamed.name, "README.md");
        let names = std::fs::read_dir(&workspace.path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["README.md".to_string()]);
    }

    #[test]
    fn renames_a_directory_with_its_contents() {
        let dir = tempdir().unwrap();
        let workspace = root(dir.path());
        std::fs::create_dir_all(workspace.path.join("old").join("nested")).unwrap();
        std::fs::write(workspace.path.join("old").join("nested").join("x.txt"), "x").unwrap();
        let source = resolve_workspace_entry_path(&workspace, "old").unwrap();

        let renamed = rename_entry(&workspace, &source, "new").unwrap();

        assert_eq!(renamed.kind, "directory");
        assert_eq!(
            std::fs::read_to_string(workspace.path.join("new").join("nested").join("x.txt"))
                .unwrap(),
            "x"
        );
    }

    #[test]
    fn restore_rejects_an_original_parent_outside_the_workspace() {
        let workspace_dir = tempdir().unwrap();
        let outside_dir = tempdir().unwrap();
        let workspace = root(workspace_dir.path());
        let trashed = TrashedEntry {
            original_path: std::fs::canonicalize(outside_dir.path())
                .unwrap()
                .join("x.txt"),
            deleted_after_unix: 0,
            trashed_path: None,
        };

        let result = restore_entry(&workspace, &trashed);

        assert_eq!(
            result.unwrap_err().code,
            "workspace-file.restore-unavailable"
        );
    }
}
