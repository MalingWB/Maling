use super::*;
use crate::config::{ManagedAgentId, catalog_agent_default_config};
use crate::skill::bundle_fs::OLD;
use crate::storage::GoldBandPaths;
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Barrier;
use tempfile::{TempDir, tempdir};

fn manager(temp: &TempDir) -> SkillManager {
    let home = Utf8Path::from_path(temp.path()).unwrap();
    let mut agents = BTreeMap::new();
    for id in ["claude-acp", "codex-acp", "cursor"] {
        let mut config = catalog_agent_default_config(id).unwrap();
        config.primary_agent_dir = Some(home.join(id).into_string());
        agents.insert(id.parse::<ManagedAgentId>().unwrap(), config);
    }
    let mut manager = SkillManager::new(GoldBandPaths::new(home), agents);
    manager.owned_global_root = home.join(".gold-band/skills");
    manager
}

fn bundle(label: &str) -> RuntimeSkillBundle {
    RuntimeSkillBundle {
        name: label.to_string(),
        description: "a description".into(),
        content: format!("---\nname: {label}\ndescription: a description\n---\nbody"),
        files: vec![RuntimeSkillFile {
            path: "a/b/c/d/e/icon.png".into(),
            bytes: vec![0xff, 0, 1],
        }],
    }
}

#[test]
fn runtime_skill_key_round_trip_skip_overwrite_and_uninstall_preserve_other_owners() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let key = "review-key";
    let initial = bundle("Review");
    let mut updated = bundle("Review renamed");
    updated.files[0].path = "new.bin".into();
    assert!(m.runtime_skill_install(key, &initial, false).unwrap());
    let source = m.owned_global_root.join(key);
    let managed = temp.path().join("claude-acp/skills").join(key);
    let native = temp.path().join("codex-acp/skills").join(key);
    let foreign = temp.path().join("cursor/skills").join(key);
    assert!(!managed.exists() && !native.exists() && !foreign.exists());
    fs::create_dir_all(managed.parent().unwrap()).unwrap();
    fs::create_dir_all(&native).unwrap();
    fs::write(native.join("mine"), "mine").unwrap();
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    symlink::create_link(source.as_std_path(), &managed);
    symlink::create_link(&native, &foreign);
    assert!(managed.read_link().is_ok() && foreign.read_link().is_ok());
    assert!(!m.runtime_skill_install(key, &updated, false).unwrap());
    assert_eq!(m.runtime_skill_export(key).unwrap(), initial);
    assert!(m.runtime_skill_install(key, &updated, true).unwrap());
    assert_eq!(m.runtime_skill_export(key).unwrap(), updated);
    assert_eq!(fs::read(managed.join("new.bin")).unwrap(), [255, 0, 1]);
    assert_eq!(
        m.runtime_skill_list().unwrap(),
        vec![RuntimeSkillSummary {
            key: key.into(),
            name: updated.name,
            description: updated.description
        }]
    );
    assert!(m.runtime_skill_uninstall(key).unwrap());
    assert!(!m.runtime_skill_uninstall(key).unwrap());
    assert!(fs::symlink_metadata(managed).is_err());
    assert_eq!(fs::read(foreign.join("mine")).unwrap(), b"mine");
    assert_eq!(fs::read(native.join("mine")).unwrap(), b"mine");
    assert!(m.runtime_skill_export(key).is_err());
}

#[test]
fn runtime_skill_list_reads_only_owned_headers_and_preserves_user_pid_names() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let root = &m.owned_global_root;
    for name in [
        "ok",
        "oversized-header",
        ".mstaging-ok-42",
        ".mbackup-ok-42",
    ] {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(
            root.join(name).join(SKILL_FILE_NAME),
            bundle("Metadata").content,
        )
        .unwrap();
    }
    // Invalid UTF-8 beyond the delimiter and an oversized attachment would defeat a bundle scan.
    fs::OpenOptions::new()
        .append(true)
        .open(root.join("ok").join(SKILL_FILE_NAME))
        .unwrap()
        .write_all(&[0xff])
        .unwrap();
    fs::File::create(root.join("ok/huge.bin"))
        .unwrap()
        .set_len(RUNTIME_SKILL_MAX_FILE_BYTES as u64 + 1)
        .unwrap();
    fs::write(
        root.join("oversized-header").join(SKILL_FILE_NAME),
        format!(
            "---\nnote: {}\nname: not loaded\n---\n",
            "x".repeat(LIST_HEADER_BYTES as usize)
        ),
    )
    .unwrap();
    let rows = m.runtime_skill_list().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(
        (rows[2].key.as_str(), rows[2].name.as_str()),
        ("ok", "Metadata")
    );
    assert_eq!(rows[3].name, "oversized-header");
    assert!(m.runtime_skill_export("ok").is_err());
}

#[test]
fn runtime_skill_rejects_aliases_unsafe_paths_and_invalid_documents_before_overwrite() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let original = bundle("Demo");
    m.runtime_skill_install("demo", &original, false).unwrap();
    for key in [
        "../escape",
        "a/b",
        "C:abs",
        "NUL.txt",
        "DEMO~1",
        "x.",
        "d:stream",
        "Demo",
    ] {
        assert!(
            m.runtime_skill_install(key, &original, true).is_err(),
            "{key}"
        );
        assert!(m.runtime_skill_uninstall(key).is_err(), "{key}");
    }
    for paths in [
        vec!["a", "a"],
        vec!["a", "A"],
        vec!["Foo/x", "foo/y"],
        vec!["prefix", "prefix/file"],
        vec!["sKILL.md"],
        vec!["sub/x ", "sub/x"],
        vec!["SKILL.md/a"],
        vec!["C:/absolute"],
        vec!["../a"],
        vec!["a/./b"],
        vec!["a//b"],
        vec!["\\\\host\\share"],
        vec!["a:stream"],
        vec!["Com¹.bin"],
        vec!["longfi~1.txt"],
    ] {
        let mut bad = original.clone();
        bad.files = paths
            .iter()
            .map(|p| RuntimeSkillFile {
                path: p.to_string(),
                bytes: vec![],
            })
            .collect();
        assert!(
            m.runtime_skill_install("demo", &bad, true).is_err(),
            "{paths:?}"
        );
    }
    let mut bad = original.clone();
    bad.content = "---\nname: Demo\n---\nmissing description".into();
    assert!(m.runtime_skill_install("demo", &bad, true).is_err());
    assert_eq!(m.runtime_skill_export("demo").unwrap(), original);
}

#[test]
fn runtime_skill_install_and_export_enforce_inclusive_byte_and_file_limits() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let mut b = bundle("Limits");
    b.content
        .push_str(&"x".repeat(RUNTIME_SKILL_MAX_FILE_BYTES - b.content.len()));
    b.files = (0..RUNTIME_SKILL_MAX_FILES - 1)
        .map(|i| RuntimeSkillFile {
            path: format!("f{i}"),
            bytes: vec![],
        })
        .collect();
    b.files[0].bytes.resize(RUNTIME_SKILL_MAX_FILE_BYTES, 0xff);
    m.runtime_skill_install("limits", &b, false).unwrap();
    assert_eq!(
        m.runtime_skill_export("limits").unwrap().files.len(),
        RUNTIME_SKILL_MAX_FILES - 1
    );
    let root = m.owned_global_root.join("limits");
    b.files[1].bytes.push(1);
    assert!(m.runtime_skill_install("limits", &b, true).is_err());
    fs::write(root.join("f1"), [1]).unwrap();
    assert!(m.runtime_skill_export("limits").is_err());
    fs::write(root.join("f1"), []).unwrap();
    b.files[1].bytes.clear();
    b.files.push(RuntimeSkillFile {
        path: "extra".into(),
        bytes: vec![],
    });
    assert!(m.runtime_skill_install("limits", &b, true).is_err());
    fs::write(root.join("extra"), []).unwrap();
    assert!(m.runtime_skill_export("limits").is_err());
    fs::remove_file(root.join("extra")).unwrap();
    b.files.clear();
    b.content.push('!');
    assert!(m.runtime_skill_install("limits", &b, true).is_err());
    fs::write(root.join(SKILL_FILE_NAME), &b.content).unwrap();
    assert!(m.runtime_skill_export("limits").is_err());
}

#[test]
fn runtime_skill_links_do_not_escape_and_foreign_directories_are_not_assets() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let root = &m.owned_global_root;
    let b = bundle("Original");
    m.runtime_skill_install("key", &b, false).unwrap();
    let foreign = temp.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join(SKILL_FILE_NAME), &b.content).unwrap();
    let link = root.join("external");
    symlink::create_link(&foreign, link.as_std_path());
    assert!(link.read_link().is_ok());
    assert!(m.runtime_skill_export("external").is_err());
    assert!(m.runtime_skill_install("external", &b, true).is_err());
    assert!(m.runtime_skill_uninstall("external").unwrap());
    assert!(foreign.join(SKILL_FILE_NAME).exists());
    let inside = root.join("key/subdir");
    symlink::create_link(&foreign, inside.as_std_path());
    assert!(m.runtime_skill_export("key").is_err());
    symlink::unlink(
        inside.as_std_path(),
        &fs::symlink_metadata(&inside).unwrap(),
    )
    .unwrap();
    fs::hard_link(foreign.join(SKILL_FILE_NAME), root.join("key/hard")).unwrap();
    assert!(m.runtime_skill_export("key").is_err());
    assert!(m.runtime_skill_uninstall("key").unwrap());
    assert!(foreign.join(SKILL_FILE_NAME).exists());
    fs::create_dir(root.join("not-a-skill")).unwrap();
    assert!(m.runtime_skill_uninstall("not-a-skill").is_err());
    assert!(m.runtime_skill_install("not-a-skill", &b, true).is_err());
    fs::remove_dir_all(root).unwrap();
    symlink::create_link(&foreign, root.as_std_path());
    assert!(m.runtime_skill_install("new", &b, false).is_err());
    assert!(m.runtime_skill_list().is_err());
    assert!(!foreign.join("new").exists());
}

#[test]
fn runtime_skill_reads_recover_unique_copy_and_skip_is_independent_of_gc() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let root = &m.owned_global_root;
    let old = bundle("Old");
    m.runtime_skill_install("key", &old, false).unwrap();
    let lib = Library::open(root, false).unwrap().unwrap();
    let tx = lib.transaction("key", true).unwrap().unwrap();
    lib.skills.rename("key", &tx, OLD).unwrap();
    drop(tx);
    assert_eq!(m.runtime_skill_list().unwrap()[0].key, "key");
    let tx = lib.transaction("key", true).unwrap().unwrap();
    lib.skills.rename("key", &tx, OLD).unwrap();
    drop(tx);
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);
    assert!(
        !m.runtime_skill_install("key", &bundle("New"), false)
            .unwrap()
    );
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);
    let mut unwritable = bundle("New");
    unwritable.files.push(RuntimeSkillFile {
        path: "f".repeat(1024),
        bytes: vec![1],
    });
    assert!(m.runtime_skill_install("key", &unwritable, true).is_err());
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);

    let foreign = temp.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join(SKILL_FILE_NAME), "untouched").unwrap();
    drop(lib.transaction("key", true).unwrap().unwrap());
    let previous = root
        .parent()
        .unwrap()
        .join(".skills-gold-band-transactions-v1/items/key/previous");
    symlink::create_link(&foreign, previous.as_std_path());
    assert!(previous.read_link().is_ok());
    assert!(
        !m.runtime_skill_install("key", &bundle("New"), false)
            .unwrap()
    );
    assert!(
        m.runtime_skill_install("key", &bundle("New"), true)
            .is_err()
    );
    assert_eq!(
        fs::read(foreign.join(SKILL_FILE_NAME)).unwrap(),
        b"untouched"
    );
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);
}

#[test]
fn runtime_skill_legacy_pull_and_export_serialize_across_manager_instances() {
    let temp = tempdir().unwrap();
    let old = manager(&temp);
    let new = manager(&temp);
    let reader = manager(&temp);
    let key = "concurrent";
    let mut a = bundle("Runtime");
    a.files = vec![RuntimeSkillFile {
        path: "marker".into(),
        bytes: b"runtime".to_vec(),
    }];
    let legacy = bundle("Legacy");
    new.runtime_skill_install(key, &a, false).unwrap();
    let start = Barrier::new(3);
    std::thread::scope(|s| {
        s.spawn(|| {
            start.wait();
            for _ in 0..10 {
                new.runtime_skill_install(key, &a, true).unwrap();
            }
        });
        s.spawn(|| {
            start.wait();
            for _ in 0..10 {
                old.write_bundle_instance(
                    key,
                    SkillSource::Global,
                    &legacy.content,
                    &[("marker".into(), "legacy".into())],
                    None,
                    Some(old.owned_global_root.join(key).as_str()),
                    Some(&[]),
                )
                .unwrap();
            }
        });
        start.wait();
        for _ in 0..20 {
            let b = reader.runtime_skill_export(key).unwrap();
            assert!(b == a || (b.name == "Legacy" && b.files[0].bytes == b"legacy"));
        }
    });
}

#[test]
fn pr53_skill_install_revoked_after_staging_preserves_old_bundle() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let old = bundle("Old");
    m.runtime_skill_install("key", &old, false).unwrap();
    let lib = Library::open(&m.owned_global_root, false).unwrap().unwrap();
    let until = Instant::now() + std::time::Duration::from_secs(30);
    let result = m.runtime_skill_install_before("key", &bundle("Incoming"), true, until, || {
        if let Some(tx) = lib.transaction("key", false)?
            && tx.try_exists(format!(
                "{}/{SKILL_FILE_NAME}",
                super::super::bundle_fs::NEXT
            ))?
        {
            anyhow::bail!("revoked after staging");
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().to_string(), "revoked after staging");
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);
}

#[test]
fn pr53_link_only_uninstall_rechecks_the_bound_leaf_at_commit() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let key = "orphan";
    let source = m.owned_global_root.join(key);
    fs::create_dir_all(&source).unwrap();
    let link = temp.path().join("claude-acp/skills").join(key);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink::create_link(source.as_std_path(), &link);
    fs::remove_dir(&source).unwrap();
    let other = temp.path().join("foreign");
    fs::create_dir(&other).unwrap();
    let checked = std::cell::Cell::new(false);
    let changed = m
        .runtime_skill_uninstall_before(
            key,
            Instant::now() + std::time::Duration::from_secs(30),
            || {
                if checked.replace(true) {
                    // Replace the candidate after path discovery but before the authorization guard returns.
                    symlink::unlink(&link, &fs::symlink_metadata(&link)?)?;
                    symlink::create_link(&other, &link);
                }
                Ok(())
            },
        )
        .unwrap();
    assert!(!changed);
    assert_eq!(
        fs::canonicalize(link).unwrap(),
        fs::canonicalize(other).unwrap()
    );
}

#[test]
fn pr53_skill_uninstall_revoked_at_commit_preserves_bundle() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let old = bundle("Old");
    m.runtime_skill_install("key", &old, false).unwrap();
    let until = Instant::now() + std::time::Duration::from_secs(30);
    let lib = Library::open(&m.owned_global_root, false).unwrap().unwrap();
    let result = m.runtime_skill_uninstall_before("key", until, || {
        // The order is still valid at preflight. Revoke only after the detach transaction exists.
        ensure!(lib.transaction("key", false)?.is_none(), "revoked");
        Ok(())
    });
    assert_eq!(result.unwrap_err().to_string(), "revoked");
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);
}

#[test]
fn runtime_skill_deadlines_fail_before_commit_and_lock_wait_is_bounded() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let old = bundle("Old");
    m.runtime_skill_install("key", &old, false).unwrap();
    let guard = bundle_lock("key").write();
    let deadline = Instant::now() + std::time::Duration::from_millis(20);
    assert!(
        m.runtime_skill_install_before("key", &bundle("Late"), true, deadline, || Ok(()))
            .is_err()
    );
    drop(guard);
    assert!(
        m.runtime_skill_uninstall_before("key", Instant::now(), || Ok(()))
            .is_err()
    );
    assert_eq!(m.runtime_skill_export("key").unwrap(), old);
}
#[test]
fn runtime_skill_traversal_budget_includes_empty_directories_and_relative_home_is_rejected() {
    let temp = tempdir().unwrap();
    let mut m = manager(&temp);
    let mut b = bundle("Only");
    b.files.clear();
    m.runtime_skill_install("key", &b, false).unwrap();
    for i in 0..4 {
        fs::create_dir(m.owned_global_root.join(format!("key/empty{i}"))).unwrap();
    }
    assert!(m.export_with_budget("key", 4).is_err());
    assert_eq!(m.export_with_budget("key", 5).unwrap(), b);
    m.owned_global_root = ".gold-band/skills".into();
    assert!(m.runtime_skill_list().is_err());
    assert!(m.runtime_skill_uninstall("missing").is_err());
}
#[test]
fn runtime_skill_unknown_transaction_folder_is_not_adopted_and_detach_failure_preserves_links() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let app = m.owned_global_root.parent().unwrap();
    let tx = app.join(".skills-gold-band-transactions-v1");
    fs::create_dir_all(&tx).unwrap();
    fs::write(tx.join("mine"), "keep").unwrap();
    assert!(
        m.runtime_skill_install("key", &bundle("New"), true)
            .is_err()
    );
    assert_eq!(fs::read(tx.join("mine")).unwrap(), b"keep");
    fs::remove_file(tx.join("mine")).unwrap();
    fs::remove_dir(&tx).unwrap();
    m.runtime_skill_install("key", &bundle("Original"), false)
        .unwrap();
    let src = m.owned_global_root.join("key");
    let link = temp.path().join("claude-acp/skills/key");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink::create_link(src.as_std_path(), &link);
    assert!(link.read_link().is_ok());
    let lib = Library::open(&m.owned_global_root, false).unwrap().unwrap();
    let slot = lib.transaction("key", true).unwrap().unwrap();
    slot.write(OLD, b"unexpected").unwrap();
    drop(slot);
    assert!(m.runtime_skill_uninstall("key").is_err());
    assert!(link.read_link().is_ok() && src.is_dir());
}

#[test]
fn runtime_skill_uninstall_retries_committed_tombstone_before_reinstall() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let b = bundle("Old");
    m.runtime_skill_install("key", &b, false).unwrap();
    let root = &m.owned_global_root;
    let link = temp.path().join("claude-acp/skills/key");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(windows)]
    let linked_key = "KEY";
    #[cfg(not(windows))]
    let linked_key = "key";
    symlink::create_link(root.join(linked_key).as_std_path(), &link);
    assert!(link.read_link().is_ok());
    let lib = Library::open(root, false).unwrap().unwrap();
    let tx = lib.transaction("key", true).unwrap().unwrap();
    lib.skills.rename("key", &tx, REMOVED).unwrap();
    drop(tx);
    m.runtime_skill_install("key", &bundle("New"), false)
        .unwrap();
    assert!(fs::symlink_metadata(link).is_err());
    assert_eq!(m.runtime_skill_export("key").unwrap().name, "New");
    fs::hard_link(root.join("key/SKILL.md"), root.join("plain-file")).unwrap();
    assert!(m.runtime_skill_uninstall("plain-file").is_err());
    assert!(root.join("plain-file").exists());
}
// Model the state immediately after the install commit, before garbage collection.
fn with_stale_previous(m: &SkillManager) -> Dir {
    let b = bundle("Current");
    m.runtime_skill_install("original", &b, false).unwrap();
    let lib = Library::open(&m.owned_global_root, false).unwrap().unwrap();
    let tx = lib.transaction("original", true).unwrap().unwrap();
    tx.create_dir(OLD).unwrap();
    tx.write(format!("{OLD}/{SKILL_FILE_NAME}"), bundle("Stale").content)
        .unwrap();
    tx
}

#[test]
fn runtime_skill_local_delete_does_not_resurrect_previous() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let tx = with_stale_previous(&m);
    drop(tx);
    m.delete_at_path(&m.owned_global_root.join("original"))
        .unwrap();
    assert!(m.runtime_skill_list().unwrap().is_empty());
    assert!(m.runtime_skill_export("original").is_err());
}

#[test]
fn runtime_skill_local_rename_does_not_resurrect_previous() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let tx = with_stale_previous(&m);
    let src = m.owned_global_root.join("original");
    let rename = || {
        m.write_instance(
            "renamed",
            SkillSource::Global,
            &bundle("renamed").content,
            None,
            Some("original"),
            Some(src.as_str()),
            Some(&[]),
        )
    };
    // A non-directory in the rollback slot cannot safely be reclaimed: fail before moving anything.
    tx.rename(OLD, &tx, "saved").unwrap();
    tx.write(OLD, b"unknown").unwrap();
    assert!(rename().is_err());
    assert!(m.delete_at_path(&src).is_err());
    let link = temp.path().join("claude-acp/skills/original");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink::create_link(src.as_std_path(), &link);
    assert!(link.read_link().is_ok());
    m.cleanup_skill_instance_links("original", src.as_str(), SkillSource::Global, None, None);
    assert!(link.read_link().is_ok());
    assert_eq!(m.runtime_skill_export("original").unwrap().name, "Current");
    assert!(
        !m.runtime_skill_install("original", &bundle("Other"), false)
            .unwrap()
    );
    tx.remove_file(OLD).unwrap();
    tx.rename("saved", &tx, OLD).unwrap();
    drop(tx);
    rename().unwrap();
    assert!(m.runtime_skill_export("original").is_err());
    let rows = m.runtime_skill_list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "renamed");
}

#[test]
fn runtime_skill_owner_marker_name_is_a_legal_asset_key() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let key = "owner-v1";
    let b = bundle("Legal");
    assert!(m.runtime_skill_install(key, &b, false).unwrap());
    assert_eq!(m.runtime_skill_export(key).unwrap(), b);
    assert_eq!(m.runtime_skill_list().unwrap()[0].key, key);
    assert!(m.runtime_skill_uninstall(key).unwrap());
    assert!(m.runtime_skill_list().unwrap().is_empty());
    assert!(m.runtime_skill_install(key, &b, false).unwrap());
}

#[test]
fn runtime_skill_local_rename_locks_both_source_and_destination() {
    use std::sync::mpsc;
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    m.runtime_skill_install("first", &bundle("First"), false)
        .unwrap();
    for (from, to, held) in [("first", "second", "first"), ("second", "first", "first")] {
        let lock = bundle_lock(held).read();
        let (start, started) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.send(()).unwrap();
                let result = m.write_instance(
                    to,
                    SkillSource::Global,
                    &bundle(to).content,
                    None,
                    Some(from),
                    Some(m.owned_global_root.join(from).as_str()),
                    Some(&[]),
                );
                done.send(result).unwrap();
            });
            started.recv().unwrap();
            assert!(matches!(
                completed.recv_timeout(std::time::Duration::from_millis(30)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            drop(lock);
            completed.recv().unwrap().unwrap();
        });
        assert!(m.runtime_skill_export(from).is_err());
        assert_eq!(m.runtime_skill_export(to).unwrap().name, to);
    }
}
#[test]
fn runtime_skill_bound_library_does_not_follow_retargeted_directory() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    let root = &m.owned_global_root;
    let lib = Library::open(root, true).unwrap().unwrap();
    let saved = root.with_file_name("relocated");
    let foreign = temp.path().join("outside");
    fs::create_dir(&foreign).unwrap();
    match fs::rename(root, &saved) {
        Ok(()) => {
            symlink::create_link(&foreign, root.as_std_path());
            assert!(root.read_link().is_ok());
        }
        Err(e) => {
            // An open directory handle can block rename with a Windows sharing violation.
            const ERROR_SHARING_VIOLATION: i32 = 32;
            assert!(
                cfg!(windows)
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)),
                "{e}"
            );
        }
    }
    lib.replace(
        "owner-v1",
        &bundle("Pinned").content,
        std::iter::empty(),
        false,
        None,
        || Ok(()),
        || Ok(()),
        || {},
    )
    .unwrap();
    assert!(!foreign.join("owner-v1").exists());
    assert!(lib.exists("owner-v1").unwrap());
}
#[cfg(unix)]
#[test]
fn runtime_skill_uninstall_rejects_file_symlinks() {
    let temp = tempdir().unwrap();
    let m = manager(&temp);
    fs::create_dir_all(&m.owned_global_root).unwrap();
    let file = temp.path().join("outside");
    fs::write(&file, b"private").unwrap();
    let link = m.owned_global_root.join("file-link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(m.runtime_skill_uninstall("file-link").is_err());
    assert!(link.is_symlink());
    assert_eq!(fs::read(file).unwrap(), b"private");
}
