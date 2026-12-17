//! Exercise the ordinary inventory and ACP command menu, not Forge's material resolver.
use camino::Utf8Path;
use gold_band::{
    acp::commands::scan_native_skill_commands,
    config::{
        AgentSkillDirectoryPolicy, AgentSkillDirectoryScopePolicy, catalog_agent_default_config,
    },
    skill::SkillManager,
    storage::GoldBandPaths,
};
use std::{collections::BTreeMap, fs, path::Path};

fn write(root: &Path, folder: &str, bytes: &[u8]) {
    let dir = root.join(folder);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), bytes).unwrap();
}

#[cfg(windows)]
fn create_file_symlink_fixture(target: &Path, link: &Path) {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD},
            Storage::FileSystem::{CreateSymbolicLinkW, SYMBOLIC_LINK_FLAGS},
        },
        core::HSTRING,
    };

    assert!(target.is_file());
    assert!(link.parent().unwrap().is_dir());
    let error = match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => return,
        Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
            // Some hosts report FILE_NOT_FOUND for the developer-mode flag even
            // with valid paths. Try the ordinary file-link mode on the same paths.
            let link = HSTRING::from(link);
            let target = HSTRING::from(target);
            // SAFETY: both path buffers are NUL-terminated and live through the call.
            if unsafe { CreateSymbolicLinkW(&link, &target, SYMBOLIC_LINK_FLAGS::default()) } {
                return;
            }
            std::io::Error::last_os_error()
        }
        Err(error) => error,
    };
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_PRIVILEGE_NOT_HELD.0 as i32),
        "creating file symlink {} -> {}: {error}",
        link.display(),
        target.display()
    );
    eprintln!("file symlink fixture skipped: {error}");
}

fn sample(root: &Path) {
    let mut doc =
        "\u{feff}---\r\nname: 'fixture:skill'\r\ndescription: >\r\n  first\r\n  second\r\n---\r\n"
            .as_bytes()
            .to_vec();
    doc.resize(1024 * 1024, 0xff);
    write(root, "fixture", &doc);
    write(
        root,
        "fixture/assets",
        b"---\nname: not-a-command\n---\nattachment",
    );
}

fn policy() -> AgentSkillDirectoryPolicy {
    AgentSkillDirectoryPolicy {
        global: AgentSkillDirectoryScopePolicy {
            read_dir_names: vec![],
            write_dir_names: vec![],
        },
        project: AgentSkillDirectoryScopePolicy {
            read_dir_names: vec![".claude".into()],
            write_dir_names: vec![],
        },
    }
}

fn manager(repo: &Utf8Path) -> SkillManager {
    SkillManager::new(
        GoldBandPaths::new(repo.to_owned()),
        BTreeMap::from([(
            "claude-acp".parse().unwrap(),
            catalog_agent_default_config("claude-acp").unwrap(),
        )]),
    )
}

#[test]
fn workspace_inventory_reads_the_header_independently_of_the_body() {
    let temp = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(temp.path()).unwrap();
    sample(&temp.path().join(".claude/skills"));
    let manager = manager(repo);
    let rows = manager.list_by_workspace(repo.as_str()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&*rows[0].name, &*rows[0].description),
        ("fixture:skill", "first second")
    );
}

#[test]
fn acp_inventory_reads_the_header_independently_of_the_body() {
    let temp = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(temp.path()).unwrap();
    sample(&temp.path().join(".claude/skills"));
    let rows = scan_native_skill_commands(&policy(), repo, &BTreeMap::new());
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&*rows[0].name, &*rows[0].description),
        ("fixture:skill", "first second")
    );
}

#[test]
fn optional_header_compatibility_errors_and_limits_are_per_entry() {
    let temp = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(temp.path()).unwrap();
    let root = temp.path().join(".claude").join("skills");
    write(&root, "plain", b"# no YAML\n---\nname: not-metadata\n---");
    write(&root, "unterminated", b"---\nname: not-a-header");
    write(&root, "invalid", b"---\nname: [\n---\n");
    write(&root, "invalid-utf8", b"---\nname: \xff\n---\n");
    let mut header = b"---\nname: exact\n#".to_vec();
    header.resize(16 * 1024 - 5, b'x');
    header.extend_from_slice(b"\n---\n");
    write(&root, "exact", &header);
    header[10..15].copy_from_slice(b"large");
    header.insert(header.len() - 5, b'x'); // Still valid YAML, exactly one byte over.
    write(&root, "over", &header);
    let rows = manager(repo).list_by_workspace(repo.as_str()).unwrap();
    assert_eq!(
        rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
        ["exact", "plain", "unterminated"]
    );
    let commands = scan_native_skill_commands(&policy(), repo, &BTreeMap::new());
    assert_eq!(
        commands
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["exact", "plain", "unterminated"]
    );
    assert!(commands.iter().all(|row| row.description.is_empty()));
}

#[test]
fn receiving_catalog_follows_only_synced_leaves_from_other_configured_agents() {
    use gold_band::config::SkillSource;
    let temp = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(temp.path()).unwrap();
    let mut sender = catalog_agent_default_config("claude-acp").unwrap();
    let mut receiver = catalog_agent_default_config("codex-acp").unwrap();
    for (cfg, name) in [(&mut sender, ".sender"), (&mut receiver, ".receiver")] {
        cfg.primary_agent_dir = Some(repo.join("unused-global").join(name).to_string());
        cfg.project_primary_agent_dir = Some(name.to_owned());
        cfg.compatible_agent_dirs.clear();
    }
    let receiving_policy = receiver.skill_directory_policy();
    let agents = BTreeMap::from([
        ("claude-acp".parse().unwrap(), sender),
        ("codex-acp".parse().unwrap(), receiver),
    ]);
    let manager = SkillManager::new(GoldBandPaths::new(repo.to_owned()), agents.clone());
    let source = repo.join(".sender").join("skills");
    write(source.as_std_path(), "private", b"not synced");
    write(
        source.as_std_path(),
        "shared",
        b"---\nname: synced-native\n---\nbody",
    );
    let src = source.join("shared");
    manager
        .sync_skill_instance(
            "synced-native",
            src.as_str(),
            SkillSource::Project,
            Some(repo.as_str()),
            Some(&["codex-acp".to_owned()]),
        )
        .unwrap();
    assert_eq!(
        repo.join(".receiver/skills/shared")
            .canonicalize_utf8()
            .unwrap(),
        src.canonicalize_utf8().unwrap()
    );
    // Neither a different scope of the same sender nor a linked namespace is a synced leaf.
    let other_scope = repo.join("unused-global").join(".sender").join("skills");
    write(other_scope.as_std_path(), "cross-scope", b"wrong scope");
    write(
        source.join("namespace").as_std_path(),
        "nested",
        b"wrong depth",
    );
    let dest = repo.join(".receiver").join("skills");
    for (target, name) in [
        (other_scope.join("cross-scope"), "cross-scope"),
        (source.join("namespace"), "namespace"),
    ] {
        let link = dest.join(name);
        gold_band::skill::symlink::create_link(target.as_std_path(), link.as_std_path());
        assert_eq!(
            link.canonicalize_utf8().unwrap(),
            target.canonicalize_utf8().unwrap()
        );
    }
    let commands = scan_native_skill_commands(&receiving_policy, repo, &agents);
    assert_eq!(
        commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["synced-native"]
    );
}

#[test]
fn project_roots_do_not_follow_aliases_and_only_acp_follows_synced_leaf_links() {
    let temp = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(temp.path()).unwrap();
    let root = temp.path().join(".claude").join("skills");
    let outside = external.path().join("skills");
    let managed = temp.path().join(".gold-band").join("skills");
    write(&managed, "synced", b"# legacy");
    write(&outside, "external", b"---\nname: outside\n---\n");
    write(&root, "group/nested", b"nested command");
    for (target, link) in [
        (managed.join("synced"), root.join("synced")),
        (outside.join("external"), root.join("escaped")),
        (outside.clone(), root.join("namespace-link")),
        (external.path().to_owned(), temp.path().join(".alias")),
    ] {
        gold_band::skill::symlink::create_link(&target, &link);
        assert!(link.exists(), "directory link fixture must be live");
    }
    fs::create_dir_all(root.join("linked-doc")).unwrap();
    let doc = root.join("linked-doc").join("SKILL.md");
    let target = outside.join("external").join("SKILL.md");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &doc).unwrap();
    #[cfg(windows)]
    create_file_symlink_fixture(&target, &doc);
    if doc.is_symlink() {
        assert_eq!(doc.canonicalize().unwrap(), target.canonicalize().unwrap());
    }
    let mut config = catalog_agent_default_config("claude-acp").unwrap();
    config.compatible_agent_dirs = vec![".alias".into(), external.path().to_str().unwrap().into()];
    let mut policy = config.skill_directory_policy();
    policy.global.read_dir_names.clear();
    let agents = BTreeMap::from([("claude-acp".parse().unwrap(), config)]);
    let manager = SkillManager::new(GoldBandPaths::new(repo.to_owned()), agents.clone());
    let rows = manager.list_by_workspace(repo.as_str()).unwrap();
    assert_eq!(
        rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
        ["synced"]
    );
    let commands = scan_native_skill_commands(&policy, repo, &agents);
    assert_eq!(
        commands
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["nested", "synced"]
    );
}
