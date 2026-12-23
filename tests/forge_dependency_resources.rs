//! Files selected or discovered for a workflow are not ambient read/execute permissions.
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::{
    app::{App, CreateConversationTaskCommand},
    config::{ConversationDirectConfig, ConversationRunMode, RuntimeConfig},
    skill::RUNTIME_SKILL_MAX_FILE_BYTES,
    storage::{GoldBandPaths, StoragePathConfig},
    workflow_dependency::{
        DependencyCandidate, DependencyError, DependencyKind, DependencyStatus, DependencyUsage,
        WorkflowDependency,
        resources::{
            self, import_file, publish, publish_for_instance, read_verified, resolve, stage,
            stage_all,
        },
    },
};
use std::fs;

const TASK: &str = "task-001";
const UUID: &str = "instance-1";
const BODY: &[u8] = b"NOT A PROMPT OR AN ATTACHMENT";
const CONFIG: StoragePathConfig = StoragePathConfig {
    app_key: "resource-fixture",
    config_dir_name: ".gold-band",
    home_env_var: "GOLD_BAND_RESOURCE_TEST_HOME",
};

fn task(paths: &GoldBandPaths, uuid: &str) {
    fs::create_dir_all(paths.task_dir(TASK)).unwrap();
    gold_band::storage::write_json(
        &paths.task_file(TASK),
        &serde_json::json!({
            "version": gold_band::domain::VERSION, "id":TASK, "uuid":uuid,
        }),
    )
    .unwrap();
}

fn fixture() -> (tempfile::TempDir, GoldBandPaths) {
    let root = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(root.path()).unwrap().to_owned();
    let paths = GoldBandPaths::new_with_path_config(repo.clone(), CONFIG);
    assert!(paths.user_gold_band_root.starts_with(&repo));
    task(&paths, UUID);
    (root, paths)
}

fn sample(id: &str) -> (DependencyCandidate, WorkflowDependency) {
    let dep = WorkflowDependency {
        id: id.into(),
        kind: DependencyKind::Document,
        name: "rules.md".into(),
        purpose: "review".into(),
        usage: DependencyUsage::Optional,
        digest: Some(blake3::hash(BODY).to_hex().to_string()),
    };
    (
        DependencyCandidate {
            id: dep.id.clone(),
            kind: dep.kind,
            name: dep.name.clone(),
            source: "fixture".into(),
            status: DependencyStatus::Available,
            digest: dep.digest.clone(),
            via: vec![],
        },
        dep,
    )
}

fn staged_file(paths: &GoldBandPaths) -> Utf8PathBuf {
    let mut files = paths
        .task_dir(TASK)
        .join(resources::RESOURCE_DIR)
        .read_dir_utf8()
        .unwrap();
    let file = files.next().unwrap().unwrap().path().to_owned();
    assert!(files.next().is_none());
    file
}

#[test]
fn staged_bytes_are_private_and_survive_only_explicit_publication() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc:chosen");
    let (other, omitted) = sample("doc:omitted");
    stage_all(&paths, TASK, [(&candidate, BODY), (&other, BODY)]).unwrap();
    assert_eq!(
        resources::staged_reader(&paths, TASK, UUID).unwrap()(&candidate).unwrap(),
        BODY
    );
    assert!(resources::staged_reader(&paths, TASK, "wrong").is_err());
    assert!(resolve(&paths, &dep).is_err());
    assert!(!paths.task_dir(TASK).join("authoring/inputs").exists());
    let mut external = omitted.clone();
    external.kind = DependencyKind::Cli;
    external.digest = None;
    let mut second_stage = dep.clone();
    second_stage.purpose = "compare".into();
    second_stage.usage = DependencyUsage::Required;
    let approved = [dep.clone(), second_stage, external];
    publish_for_instance(&paths, TASK, UUID, &approved).unwrap();
    publish(&paths, TASK, &approved).unwrap();
    assert!(resolve(&paths, &omitted).is_err());
    let published = resolve(&paths, &approved[1]).unwrap();
    assert!(!published.starts_with(paths.tasks_dir()));
    fs::remove_dir_all(paths.task_dir(TASK)).unwrap();
    let reopened = GoldBandPaths::new_with_path_config(paths.repo_root.clone(), CONFIG);
    assert_eq!(read_verified(&reopened, &dep).unwrap(), BODY);
    assert_eq!(resolve(&reopened, &dep).unwrap(), published);
    let mut other_project =
        GoldBandPaths::new_with_path_config(paths.repo_root.join("other"), CONFIG);
    other_project.user_gold_band_root = paths.user_gold_band_root.clone();
    other_project.runtime_root = other_project.projects_dir().join(&other_project.project_id);
    assert!(resolve(&other_project, &dep).is_err());
}

#[test]
fn a_reused_task_number_cannot_publish_a_previous_generations_bytes() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc");
    stage(&paths, TASK, &candidate, BODY).unwrap();
    task(&paths, "instance-2");
    assert!(publish_for_instance(&paths, TASK, UUID, std::slice::from_ref(&dep)).is_err());
    assert!(publish(&paths, TASK, std::slice::from_ref(&dep)).is_err());
    assert!(resolve(&paths, &dep).is_err());
}

#[test]
fn staging_rejects_wrong_status_unsafe_paths_and_unbounded_inputs_before_writing() {
    let (_root, paths) = fixture();
    let (candidate, _) = sample("doc");
    for status in [
        DependencyStatus::Excluded,
        DependencyStatus::Unavailable,
        DependencyStatus::Ambiguous,
        DependencyStatus::External,
        DependencyStatus::Unsupported,
    ] {
        let mut invalid = candidate.clone();
        invalid.status = status;
        assert!(stage(&paths, TASK, &invalid, BODY).is_err());
    }
    for invalid in [
        "../task-001",
        "..\\task-001",
        "task-001.",
        "NUL",
        "task-001:ads",
    ] {
        assert!(stage(&paths, invalid, &candidate, BODY).is_err());
    }
    let mut invalid = candidate.clone();
    invalid.id = "../../published".into();
    assert!(stage(&paths, TASK, &invalid, BODY).is_err());
    let (second, _) = sample("doc-2");
    assert!(
        stage_all(
            &paths,
            TASK,
            [(&candidate, BODY), (&second, b"changed" as &[u8])]
        )
        .is_err()
    );
    let bytes = vec![b'x'; RUNTIME_SKILL_MAX_FILE_BYTES];
    let large: Vec<_> = (0..3)
        .map(|i| {
            let (mut asset, _) = sample(&format!("doc-{i}"));
            asset.digest = Some(blake3::hash(&bytes).to_hex().to_string());
            asset
        })
        .collect();
    let result = stage_all(
        &paths,
        TASK,
        large.iter().map(|asset| (asset, bytes.as_slice())),
    );
    assert!(matches!(
        result.unwrap_err().downcast_ref::<DependencyError>(),
        Some(DependencyError::Limit)
    ));
    assert!(!paths.task_dir(TASK).join(resources::RESOURCE_DIR).exists());
}

#[test]
fn a_split_stage_cannot_bypass_the_task_budget() {
    let (_root, paths) = fixture();
    let bytes = vec![b'd'; RUNTIME_SKILL_MAX_FILE_BYTES];
    let mut large = sample("doc1").0;
    large.digest = Some(blake3::hash(&bytes).to_hex().to_string());
    stage(&paths, TASK, &large, &bytes).unwrap();
    large.id = "doc2".into();
    stage(&paths, TASK, &large, &bytes).unwrap();
    stage(&paths, TASK, &large, &bytes).unwrap();
    let err = stage(&paths, TASK, &sample("doc3").0, BODY).unwrap_err();
    assert_eq!(
        err.downcast_ref::<DependencyError>(),
        Some(&DependencyError::Limit)
    );
}

#[test]
fn publication_is_all_validated_before_first_write_and_retry_does_not_repair_tampering() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc");
    let (second, missing) = sample("missing");
    stage(&paths, TASK, &candidate, BODY).unwrap();
    let file = staged_file(&paths);
    fs::write(&file, b"different").unwrap();
    assert!(publish(&paths, TASK, std::slice::from_ref(&dep)).is_err());
    assert!(resolve(&paths, &dep).is_err());
    fs::write(&file, BODY).unwrap();
    let both = [dep.clone(), missing.clone()];
    assert!(publish(&paths, TASK, &both).is_err());
    assert!(resolve(&paths, &dep).is_err());
    stage(&paths, TASK, &second, BODY).unwrap();
    publish(&paths, TASK, std::slice::from_ref(&dep)).unwrap();
    // Simulate interruption after a single immutable entry was committed.
    publish(&paths, TASK, &both).unwrap();
    let published = resolve(&paths, &dep).unwrap();
    fs::remove_file(&published).unwrap();
    fs::write(&published, b"tampered").unwrap();
    assert!(read_verified(&paths, &dep).is_err());
    assert!(publish(&paths, TASK, &both).is_err());
    assert_eq!(fs::read(published).unwrap(), b"tampered");
    assert_eq!(read_verified(&paths, &missing).unwrap(), BODY);
}

#[test]
fn abandoned_approval_never_exposes_a_resource_or_removes_another_approval() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc");
    stage(&paths, TASK, &candidate, BODY).unwrap();
    let prepare = || {
        resources::prepare_publish_for_instance(&paths, TASK, UUID, std::slice::from_ref(&dep))
            .unwrap()
    };
    let cancelled = prepare();
    assert!(resolve(&paths, &dep).is_err());
    drop(cancelled);
    assert!(read_verified(&paths, &dep).is_err());
    let stale = prepare();
    let success = prepare();
    success.commit().unwrap();
    drop(stale);
    assert_eq!(read_verified(&paths, &dep).unwrap(), BODY);
    let published = resolve(&paths, &dep).unwrap();
    assert_eq!(
        published.parent().unwrap().read_dir_utf8().unwrap().count(),
        1
    );
}

#[test]
fn a_modified_pending_file_never_occupies_the_durable_resource_name() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc");
    stage(&paths, TASK, &candidate, BODY).unwrap();
    let deps = std::slice::from_ref(&dep);
    let batch = resources::prepare_publish_for_instance(&paths, TASK, UUID, deps).unwrap();
    let library = paths
        .user_gold_band_root
        .join(resources::RESOURCE_DIR)
        .join(&paths.project_id);
    let pending = library
        .read_dir_utf8()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .to_owned();
    fs::write(pending, b"modified").unwrap();
    assert!(batch.commit().is_err());
    assert_eq!(library.read_dir_utf8().unwrap().count(), 0);
    publish_for_instance(&paths, TASK, UUID, deps).unwrap();
    assert_eq!(read_verified(&paths, &dep).unwrap(), BODY);
}

#[test]
fn privacy_protection_is_task_local_idempotent_and_independent_of_staging() {
    let (_root, paths) = fixture();
    let dir = paths.open_task_root(TASK).unwrap();
    assert!(!resources::feedback_protected(&dir).unwrap());
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| resources::protect_feedback(&paths, TASK).unwrap());
        }
    });
    assert!(resources::feedback_protected(&dir).unwrap());
    assert!(!paths.task_dir(TASK).join(resources::RESOURCE_DIR).exists());
}

#[test]
fn concurrent_publishers_reuse_one_verified_object_without_temporary_files() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc");
    stage(&paths, TASK, &candidate, BODY).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                publish_for_instance(&paths, TASK, UUID, std::slice::from_ref(&dep)).unwrap();
            });
        }
    });
    let path = resolve(&paths, &dep).unwrap();
    assert_eq!(path.parent().unwrap().read_dir_utf8().unwrap().count(), 1);
    assert_eq!(fs::read(path).unwrap(), BODY);
}

#[test]
fn no_retained_resources_does_not_inspect_or_create_any_store() {
    let (_root, paths) = fixture();
    let mut dep = sample("external").1;
    dep.kind = DependencyKind::Cli;
    dep.digest = None;
    stage_all(&paths, "nonexistent", []).unwrap();
    resources::verify_published(&paths, [&dep]).unwrap();
    publish_for_instance(&paths, "nonexistent", UUID, &[dep]).unwrap();
    assert!(
        !paths
            .user_gold_band_root
            .join(resources::RESOURCE_DIR)
            .exists()
    );
    assert!(!paths.task_dir("nonexistent").exists());
}

#[test]
fn published_batch_checks_budget_per_distinct_asset_version_not_per_worker() {
    let (_root, paths) = fixture();
    let source = paths.repo_root.join("rules.md");
    let mut body = vec![b'd'; RUNTIME_SKILL_MAX_FILE_BYTES];
    fs::write(&source, &body).unwrap();
    let first = import_file(&paths, &source, DependencyKind::Document).unwrap();
    body[0] = b'a';
    fs::write(&source, &body).unwrap();
    drop(body);
    let second = import_file(&paths, &source, DependencyKind::Document).unwrap();
    let mut another_worker = first.clone();
    another_worker.purpose = "summarize".into();
    resources::verify_published(&paths, [&first, &second, &another_worker]).unwrap();
    fs::write(&source, b"next").unwrap();
    let third = import_file(&paths, &source, DependencyKind::Document).unwrap();
    let err = resources::verify_published(&paths, [&first, &second, &third]).unwrap_err();
    assert_eq!(
        err.downcast_ref::<DependencyError>(),
        Some(&DependencyError::Limit)
    );
    fs::remove_file(resolve(&paths, &first).unwrap()).unwrap();
    assert!(resources::verify_published(&paths, [&first, &second]).is_err());
}

#[test]
fn native_import_copies_once_without_path_disclosure_and_checks_the_whole_identity() {
    let (_root, paths) = fixture();
    let source = paths.repo_root.join("rules.js");
    fs::write(&source, BODY).unwrap();
    let dep = import_file(&paths, &source, DependencyKind::Script).unwrap();
    assert_eq!(
        dep,
        import_file(&paths, &source, DependencyKind::Script).unwrap()
    );
    assert_eq!(dep.usage, DependencyUsage::Optional);
    assert_eq!(dep.name, "rules.js");
    assert!(!dep.purpose.trim().is_empty());
    assert!(
        !serde_json::to_string(&dep)
            .unwrap()
            .contains("resource-fixture")
    );
    let published = resolve(&paths, &dep).unwrap();
    assert_eq!(published.extension(), Some("js"));
    assert_ne!(source, published);
    let other = paths.repo_root.join("another/rules.js");
    fs::create_dir(other.parent().unwrap()).unwrap();
    fs::write(&other, BODY).unwrap();
    let other_dep = import_file(&paths, &other, DependencyKind::Script).unwrap();
    assert_ne!(dep.id, other_dep.id);
    assert_eq!(dep.digest, other_dep.digest);
    fs::write(&source, b"new version").unwrap();
    let new = import_file(&paths, &source, DependencyKind::Script).unwrap();
    assert_eq!(dep.id, new.id);
    assert_ne!(dep.digest, new.digest);
    fs::remove_file(&source).unwrap();
    assert_eq!(read_verified(&paths, &new).unwrap(), b"new version");
    assert_eq!(read_verified(&paths, &dep).unwrap(), BODY);
    for forged in [
        WorkflowDependency {
            id: "forged".into(),
            ..dep.clone()
        },
        WorkflowDependency {
            kind: DependencyKind::Document,
            ..dep.clone()
        },
        WorkflowDependency {
            name: "other.js".into(),
            ..dep.clone()
        },
        WorkflowDependency {
            digest: Some("../other".into()),
            ..dep.clone()
        },
        WorkflowDependency {
            digest: None,
            ..dep.clone()
        },
    ] {
        assert!(resolve(&paths, &forged).is_err());
    }
}

#[cfg(any(unix, windows))]
fn directory_link(target: &Utf8Path, link: &Utf8Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // Junctions need no Developer Mode or elevated symlink privilege.
        let result = gold_band::process::background_command("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link.as_str().replace('/', "\\"))
            .arg(target.as_str().replace('/', "\\"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
#[cfg(any(unix, windows))]
fn a_redirected_task_or_project_store_must_not_write_outside() {
    let (_root, paths) = fixture();
    let outside = paths.repo_root.join("outside");
    fs::create_dir(&outside).unwrap();
    directory_link(
        &outside,
        &paths.task_dir(TASK).join(resources::RESOURCE_DIR),
    );
    directory_link(
        &outside,
        &paths.user_gold_band_root.join(resources::RESOURCE_DIR),
    );
    let (candidate, _) = sample("doc");
    assert!(stage(&paths, TASK, &candidate, BODY).is_err());
    let file = paths.repo_root.join("rules.md");
    fs::write(&file, BODY).unwrap();
    assert!(import_file(&paths, &file, DependencyKind::Document).is_err());
    assert_eq!(outside.read_dir_utf8().unwrap().count(), 0);
}

#[test]
fn native_import_does_not_follow_links_accept_device_paths_or_publish_binary_data() {
    let (_root, paths) = fixture();
    let source = paths.repo_root.join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("rules.md");
    fs::write(&file, BODY).unwrap();
    let import = |file: &Utf8Path| import_file(&paths, file, DependencyKind::Document);
    assert!(import(Utf8Path::new("rules.md")).is_err());
    assert!(import(&source.join("../source/rules.md")).is_err());
    assert!(import(&source).is_err());
    for kind in [
        DependencyKind::Mcp,
        DependencyKind::Cli,
        DependencyKind::Hook,
    ] {
        assert!(import_file(&paths, &file, kind).is_err());
    }
    for invalid in ["con.txt", "a:b", "trailing.", "foo~1.md"] {
        #[cfg(unix)]
        fs::write(source.join(invalid), BODY).unwrap();
        assert!(import(&source.join(invalid)).is_err());
    }
    let hardlink = source.join("alias.md");
    fs::hard_link(&file, &hardlink).unwrap();
    assert!(import(&hardlink).is_err());
    fs::remove_file(hardlink).unwrap();
    #[cfg(any(unix, windows))]
    {
        let alias = paths.repo_root.join("alias");
        directory_link(&source, &alias);
        assert!(import(&alias.join("rules.md")).is_err());
    }
    fs::write(&file, b"foo\0bar").unwrap();
    assert!(import(&file).is_err());
    fs::File::create(&file)
        .unwrap()
        .set_len(RUNTIME_SKILL_MAX_FILE_BYTES as u64 + 1)
        .unwrap();
    assert!(import(&file).is_err());
}

#[test]
fn even_matching_bytes_do_not_authorize_linked_storage() {
    let (_root, paths) = fixture();
    let (candidate, dep) = sample("doc");
    stage(&paths, TASK, &candidate, BODY).unwrap();
    let outside = paths.repo_root.join("outside");
    fs::write(&outside, BODY).unwrap();
    let file = staged_file(&paths);
    fs::remove_file(&file).unwrap();
    fs::hard_link(&outside, &file).unwrap();
    assert!(publish(&paths, TASK, std::slice::from_ref(&dep)).is_err());
    fs::remove_file(&file).unwrap();
    stage(&paths, TASK, &candidate, BODY).unwrap();
    publish(&paths, TASK, std::slice::from_ref(&dep)).unwrap();
    let published = resolve(&paths, &dep).unwrap();
    fs::remove_file(&published).unwrap();
    fs::hard_link(&outside, &published).unwrap();
    assert!(resolve(&paths, &dep).is_err());
    fs::remove_file(&published).unwrap();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside, &published).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&outside, &published).is_ok();
    if linked {
        assert!(resolve(&paths, &dep).is_err());
        assert!(publish(&paths, TASK, std::slice::from_ref(&dep)).is_err());
    }
    assert_eq!(fs::read(outside).unwrap(), BODY);
}

#[test]
fn unaccepted_conversation_rolls_back_all_staging_including_on_windows() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = Utf8Path::from_path(tmp.path()).unwrap().to_owned();
    assert!(
        GoldBandPaths::new_with_path_config(repo.clone(), CONFIG)
            .user_gold_band_root
            .starts_with(&repo)
    );
    let app = App::with_config_and_path_config(repo, RuntimeConfig::default(), CONFIG);
    let mut input =
        CreateConversationTaskCommand::new("fixture", "check".into(), ConversationRunMode::Direct);
    input.direct_config = Some(ConversationDirectConfig {
        agent_type: "claude-acp".into(),
        model_id: None,
        permission_mode: None,
        auto_accept: false,
        config_options: Default::default(),
        model_bound_overrides: Default::default(),
    });
    let prepared = app.prepare_conversation_task(&input).unwrap();
    let dir = app.paths.task_dir(prepared.task_id());
    let (candidate, dep) = sample("doc");
    stage(&app.paths, prepared.task_id(), &candidate, BODY).unwrap();
    let staged = dir.join(resources::RESOURCE_DIR);
    assert!(staged.is_dir());
    #[cfg(windows)]
    for file in staged.read_dir_utf8().unwrap() {
        assert!(!file.unwrap().metadata().unwrap().permissions().readonly());
    }
    drop(prepared);
    assert!(!dir.exists());
    assert!(resolve(&app.paths, &dep).is_err());
}
