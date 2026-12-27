//! Exercise Forge selection, freezing and preview without a model or desktop shell.
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::{
    app::{App, CreateConversationTaskCommand, forge_service::ForgeSourceItem},
    config::{ConversationDirectConfig, ConversationRunMode, RuntimeConfig, SkillSource},
    skill::claude_plugin::{select_workbuddy_directory, workbuddy_source},
    storage::{GoldBandPaths, StoragePathConfig},
};
use serde_json::{Value, json};
use std::fs;

#[cfg(windows)]
#[path = "support/windows_symlink.rs"]
mod windows_symlink;

fn write(root: &Utf8Path, rel: &str, text: &str) {
    let file = root.join(rel);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn fixture(files: &[(&str, &str)]) -> (App, tempfile::TempDir, Utf8PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(tmp.path()).unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    let cfg = StoragePathConfig {
        app_key: "forge-discovery",
        config_dir_name: ".gold-band",
        home_env_var: "GOLD_BAND_DISCOVERY_FIXTURE_HOME",
    };
    assert!(
        GoldBandPaths::new_with_path_config(repo.clone(), cfg)
            .user_gold_band_root
            .starts_with(&repo)
    );
    let app = App::with_config_and_path_config(repo, RuntimeConfig::default(), cfg);
    let plugin = root.join("manual");
    write(
        &plugin,
        ".codebuddy-plugin/plugin.json",
        r#"{"name":"checks","version":"1.0.0"}"#,
    );
    for (path, body) in files {
        write(&plugin, path, body);
    }
    select_workbuddy_directory(&app.paths, SkillSource::Project, &plugin).unwrap();
    (app, tmp, plugin)
}

#[test]
fn exclusion_blocks_every_alias_of_the_same_definition() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(
        &root,
        ".claude-plugin/plugin.json",
        r#"{"name":"checks","commands":{
        "one":{"source":"./commands/private.md"},
        "two":{"source":"commands/private.md"},
        "review":{"content":"Run /checks:two or [one](commands/private.md)."}
    }}"#,
    );
    write(&root, "commands/private.md", "MUST_NOT_LEAK");
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let blocked = plugin.assets.iter().find(|a| a.name == "one").unwrap();
    let items = vec![ForgeSourceItem::PluginPackage {
        source: plugin.source,
        plugin_id: plugin.plugin_id,
        excluded_asset_ids: vec![blocked.asset_id.clone()],
    }];
    let visible = app.forge_items_material(&items).unwrap();
    assert!(!visible.content.contains("MUST_NOT_LEAK"));
    assert_eq!(
        app.forge_items_digest(&items).unwrap()[0].asset_count,
        Some(1)
    );
    let result = preview(&app, items.clone());
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["status"], "excluded");
    assert!(candidates[0]["digest"].is_null());

    // A later send can reach the same exclusion indirectly. The invalid bytes must
    // not be decoded via the second alias, even for a different path spelling.
    write(
        &root,
        ".claude-plugin/plugin.json",
        r#"{"name":"checks","commands":{
        "one":{"source":"./commands/private.md"},
        "two":{"source":"commands/private.md"},
        "review":{"content":"[instructions](docs/review.md)"}
    }}"#,
    );
    write(
        &root,
        "docs/review.md",
        "command:two [private](../commands/PRIVATE.md)",
    );
    fs::write(root.join("commands/private.md"), [0xffu8]).unwrap();
    let indirect = preview(&app, items);
    let linked = indirect["dependencyCandidates"].as_array().unwrap();
    assert_eq!(linked.len(), 2);
    let excluded = linked.iter().find(|c| c["status"] == "excluded").unwrap();
    assert_eq!(excluded["id"], candidates[0]["id"]);
    assert!(excluded["digest"].is_null());
}

fn select(app: &App, name: &str) -> ForgeSourceItem {
    let plugin = workbuddy_source(&app.paths, SkillSource::Project).unwrap();
    ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin
            .assets
            .iter()
            .find(|a| a.name == name)
            .unwrap()
            .asset_id
            .clone(),
    }
}

fn command(items: Vec<ForgeSourceItem>) -> CreateConversationTaskCommand {
    let mut command =
        CreateConversationTaskCommand::new("test", "Review".into(), ConversationRunMode::Direct);
    command.direct_config = Some(ConversationDirectConfig {
        agent_type: "claude-acp".into(),
        model_id: None,
        permission_mode: None,
        auto_accept: false,
        config_options: Default::default(),
        model_bound_overrides: Default::default(),
    });
    command.forge_source_items = Some(items);
    command
}

fn preview(app: &App, items: Vec<ForgeSourceItem>) -> Value {
    let (id, uuid, _) = app
        .prepare_conversation_task(&command(items))
        .unwrap()
        .accept();
    json!(
        app.forge_spec_for_instance(&id, &uuid.unwrap())
            .unwrap()
            .unwrap()
    )
}

#[test]
fn final_boundary_unicode_alias_of_an_exclusion_is_never_frozen() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(
        &root,
        ".claude-plugin/plugin.json",
        r#"{"name":"checks","commands":{"private":{"source":"commands/café.md"},"run":{"content":"[ref](commands/café.md)"}}}"#,
    );
    write(&root, "commands/café.md", "PRIVATE");
    // Both spellings may resolve to one file on normalization-insensitive volumes.
    // A portable exclusion must win even when only the declared spelling exists.
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let blocked = plugin.assets.iter().find(|a| a.name == "private").unwrap();
    let result = preview(
        &app,
        vec![ForgeSourceItem::PluginPackage {
            source: plugin.source,
            plugin_id: plugin.plugin_id,
            excluded_asset_ids: vec![blocked.asset_id.clone()],
        }],
    );
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["status"], "excluded");
    assert!(candidates[0]["digest"].is_null());
}

#[test]
fn final_boundary_ambiguous_spelling_does_not_hide_or_inherit_the_exact_reference() {
    for text in ["command:check ./CHECK.md", "./CHECK.md command:check"] {
        let (app, _tmp, _) = fixture(&[("commands/check.md", "REVIEW"), ("commands/run.md", text)]);
        let result = preview(&app, vec![select(&app, "run")]);
        let candidates = result["dependencyCandidates"].as_array().unwrap();
        assert!(
            candidates
                .iter()
                .any(|c| c["status"] == "available" && c["digest"].is_string()),
            "{candidates:?}"
        );
        assert!(
            candidates
                .iter()
                .any(|c| c["status"] == "ambiguous" && c["digest"].is_null()),
            "{candidates:?}"
        );
    }
}

#[test]
fn material_locator_overlapping_skill_declarations_register_one_asset() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(
        &root,
        ".claude-plugin/plugin.json",
        r#"{"name":"checks","skills":"./skills"}"#,
    );
    write(&root, "commands/run.md", "skill:audit");
    let skill = "---\nname: audit\ndescription: check\n---\nAUDIT_BODY";
    write(&root, "skills/audit/SKILL.md", skill);
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let selected = vec![ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin
            .assets
            .iter()
            .find(|a| a.name == "run")
            .unwrap()
            .asset_id
            .clone(),
    }];
    let package = vec![ForgeSourceItem::PluginPackage {
        source: plugin.source,
        plugin_id: plugin.plugin_id,
        excluded_asset_ids: vec![],
    }];
    let single = app.forge_items_material(&selected);
    let whole = app.forge_items_material(&package);
    assert!(
        single.is_ok() && whole.is_ok(),
        "single={single:?}, whole={whole:?}"
    );
    assert_eq!(plugin.assets.len(), 2);
    assert!(!single.unwrap().content.contains("AUDIT_BODY"));
    assert_eq!(whole.unwrap().content.matches("AUDIT_BODY").count(), 1);
    assert_eq!(
        app.forge_items_digest(&package).unwrap()[0].asset_count,
        Some(2)
    );
    for items in [selected, package] {
        let result = preview(&app, items);
        let candidates = result["dependencyCandidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0]["digest"],
            blake3::hash(skill.as_bytes()).to_hex().as_str()
        );
    }
}

#[test]
fn material_locator_distinct_documents_with_equal_uppercase_paths_are_both_frozen() {
    let (app, _tmp, root) = fixture(&[("commands/check.md", "initial")]);
    // Unicode expansion also exercises the collision on case-insensitive NTFS.
    for (first, second) in [("Straße.md", "STRASSE.md"), ("Guide.md", "guide.md")] {
        assert_eq!(first.to_uppercase(), second.to_uppercase());
        write(&root, &format!("docs/{first}"), "first document");
        if root.join("docs").join(second).exists() {
            continue;
        }
        write(&root, &format!("docs/{second}"), "second document");
        write(
            &root,
            "commands/check.md",
            &format!(
                "[first](../docs/{first}) [second](../docs/{second}) [again](../docs/{first})"
            ),
        );
        let result = preview(&app, vec![select(&app, "check")]);
        let docs = result["dependencyCandidates"].as_array().unwrap();
        assert_eq!(docs.len(), 2, "{docs:?}");
        assert_ne!(docs[0]["id"], docs[1]["id"]);
        for (doc, bytes) in docs.iter().zip(["first document", "second document"]) {
            assert_eq!(
                doc["digest"],
                blake3::hash(bytes.as_bytes()).to_hex().as_str()
            );
        }
    }
}

#[test]
fn material_locator_conflicting_spellings_of_one_document_fail_closed() {
    let (app, _tmp, root) = fixture(&[
        (
            "commands/check.md",
            "[first](../docs/Guide.md) [second](../docs/guide.md)",
        ),
        ("docs/Guide.md", "one document"),
    ]);
    if root.join("docs/guide.md").exists() {
        let items = vec![select(&app, "check")];
        assert_eq!(
            app.prepare_conversation_task(&command(items))
                .err()
                .expect("conflicting locator spellings")
                .to_string(),
            "plugin.asset-unavailable"
        );
    }
}

#[test]
fn material_scope_manual_selection_cannot_switch_between_manifest_and_loose_skill() {
    let (app, _tmp, root) = fixture(&[
        ("commands/public.md", "declared"),
        (
            "SKILL.md",
            "---\nname: private\ndescription: loose\n---\nMUST_NOT_LEAK",
        ),
    ]);
    let source = SkillSource::Project;
    let selected = workbuddy_source(&app.paths, source).unwrap();
    let items = vec![ForgeSourceItem::PluginPackage {
        source,
        plugin_id: selected.plugin_id.clone(),
        excluded_asset_ids: vec![],
    }];
    assert!(
        app.forge_items_material(&items)
            .unwrap()
            .content
            .contains("declared")
    );
    fs::remove_dir_all(root.join(".codebuddy-plugin")).unwrap();
    assert!(
        app.forge_items_material(&items).is_err(),
        "stale package exposed root SKILL.md"
    );
    assert!(
        app.prepare_conversation_task(&command(items.clone()))
            .is_err()
    );
    assert!(workbuddy_source(&app.paths, source).unwrap().unavailable);
    let loose = select_workbuddy_directory(&app.paths, source, &root).unwrap();
    assert_ne!(selected.plugin_id, loose.plugin_id);
    write(
        &root,
        ".workbuddy-plugin/plugin.json",
        r#"{"name":"checks"}"#,
    );
    assert!(workbuddy_source(&app.paths, source).unwrap().unavailable);
    let replacement = select_workbuddy_directory(&app.paths, source, &root).unwrap();
    assert_ne!(selected.plugin_id, replacement.plugin_id);
    assert!(app.forge_items_digest(&items).is_err());
}

#[test]
fn material_scope_buddy_support_shares_the_request_index_with_other_installations() {
    let (app, _tmp, buddy) = fixture(&[
        (
            "skills/check/SKILL.md",
            "---\nname: check\ndescription: test\n---\nselected",
        ),
        ("skills/check/references/guide.md", "unused"),
    ]);
    let manual = workbuddy_source(&app.paths, SkillSource::Project).unwrap();
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(&root, "commands/run.md", "selected");
    for i in 0..64 {
        write(&root, &format!("misc/{i}.txt"), "");
    }
    for i in 0..58 {
        write(&root, &format!("extra/{i}.txt"), "");
    }
    let mut dirs = vec!["misc"; 62];
    dirs.extend(["extra", "commands"]);
    write(
        &root,
        ".claude-plugin/plugin.json",
        &json!({"commands":dirs}).to_string(),
    );
    let claude = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![
        ForgeSourceItem::Plugin {
            source: claude.source,
            asset_id: claude.assets[0].asset_id.clone(),
        },
        ForgeSourceItem::PluginPackage {
            source: manual.source,
            plugin_id: manual.plugin_id,
            excluded_asset_ids: vec![],
        },
    ];
    // 4092 Claude entries, one Buddy skill, then SKILL.md, references/ and guide.md.
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 2);
    write(&buddy, "skills/check/references/overflow.md", "unused");
    assert_eq!(
        app.forge_items_digest(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    assert_eq!(
        app.prepare_conversation_task(&command(items))
            .err()
            .expect("4097 entries")
            .to_string(),
        "plugin.package-limit"
    );
}

#[test]
fn material_scope_inventory_keeps_known_broken_manifests_without_default_assets() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let repo = &app.paths.repo_root;
    let root = repo.join(".claude/skills/checks");
    write(&root, ".claude-plugin/plugin.json", r#"{"name":"checks"}"#);
    write(&root, "commands/private.md", "not for a broken manifest");
    write(
        &repo.join(".claude/skills/other"),
        "commands/unrelated.md",
        "unrelated",
    );
    let list = || {
        gold_band::skill::claude_plugin::scan_claude_plugins(
            &repo.join("empty-cache"),
            &repo.join("empty-home"),
            Some(repo),
        )
    };
    let selected = list().remove(0);
    let assert_unavailable = || {
        let rows = list();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].plugin_id, selected.plugin_id);
        assert!(rows[0].unavailable && rows[0].assets.is_empty());
    };
    let manifest = root.join(".claude-plugin/plugin.json");
    fs::write(&manifest, "{").unwrap();
    assert_unavailable();
    fs::remove_file(&manifest).unwrap();
    fs::create_dir(&manifest).unwrap();
    assert_unavailable();
    fs::remove_dir(&manifest).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("missing.json", &manifest).unwrap();
    #[cfg(windows)]
    {
        let target = manifest.with_file_name("missing.json");
        fs::write(&target, "{}").unwrap();
        if !windows_symlink::create_file_symlink_fixture(
            target.as_std_path(),
            manifest.as_std_path(),
        ) {
            return;
        }
        fs::remove_file(&target).unwrap();
    }
    assert!(manifest.as_std_path().is_symlink() && !manifest.exists());
    assert_unavailable();
}

#[test]
fn material_scope_inventory_does_not_retain_hidden_plugin_bodies() {
    use gold_band::skill::claude_plugin::{
        resolve_plugin_assets, scan_claude_plugins, scan_plugin_root,
    };
    let (app, _tmp, _) = fixture(&[("commands/run.md", "buddy definition")]);
    let repo = &app.paths.repo_root;
    let root = repo.join(".claude/skills/checks");
    let content = "x".repeat(900 * 1024);
    write(
        &root,
        ".claude-plugin/plugin.json",
        &json!({"commands":{"run":{"content":content}}}).to_string(),
    );
    let list = scan_claude_plugins(
        &repo.join("empty-cache"),
        &repo.join("empty-home"),
        Some(repo),
    );
    let manual = workbuddy_source(&app.paths, SkillSource::Project).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].assets.len(), 1);
    assert_eq!(manual.assets.len(), 1);
    let bytes: usize = list[0]
        .assets
        .iter()
        .chain(&manual.assets)
        .filter_map(|a| a.content.as_ref())
        .map(String::len)
        .sum();
    assert_eq!(bytes, 0);
    let direct = scan_plugin_root(&root, SkillSource::Project);
    assert_eq!(direct.assets[0].content.as_deref(), Some(content.as_str()));
    let imported = resolve_plugin_assets(
        &app.paths,
        SkillSource::Project,
        [manual.assets[0].asset_id.as_str()],
    );
    assert_eq!(
        imported[0].assets[0].content.as_deref(),
        Some("buddy definition")
    );
}

#[test]
fn selected_package_cannot_revert_to_private_defaults_when_manifest_becomes_unavailable() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    let manifest = ".claude-plugin/plugin.json";
    write(&root, manifest, r#"{"name":"checks","commands":"public/"}"#);
    write(&root, "public/check.md", "public only");
    write(&root, "commands/private.md", "MUST_NOT_LEAK");
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![ForgeSourceItem::PluginPackage {
        source: plugin.source,
        plugin_id: plugin.plugin_id,
        excluded_asset_ids: vec![],
    }];
    let before = app.forge_items_material(&items).unwrap().content;
    assert!(before.contains("public only") && !before.contains("MUST_NOT_LEAK"));
    let rejected = || {
        assert!(
            app.prepare_conversation_task(&command(items.clone()))
                .is_err()
        );
        assert!(app.forge_items_digest(&items).is_err());
        assert!(app.forge_items_material(&items).is_err());
    };
    write(
        &root,
        manifest,
        &json!({"commands":"public/", "padding":"x".repeat(1024 * 1024)}).to_string(),
    );
    rejected();
    for invalid in ["{", "null", "[]"] {
        write(&root, manifest, invalid);
        rejected();
    }
    fs::remove_file(root.join(manifest)).unwrap();
    rejected();
    fs::create_dir(root.join(manifest)).unwrap();
    rejected();
}

#[test]
fn selected_file_follows_inline_commands_on_demand_and_keeps_their_bodies_hidden() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(
        &root,
        ".claude-plugin/plugin.json",
        r#"{"name":"checks","commands":{
        "run":{"source":"commands/run.md"},
        "review":{"content":"command:finish"},
        "finish":{"content":"INTERNAL_FINISH"},
        "unrelated":{"content":"cli:unwanted"}
    }}"#,
    );
    write(&root, "commands/run.md", "command:review");
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin
            .assets
            .iter()
            .find(|a| a.name == "run")
            .unwrap()
            .asset_id
            .clone(),
    }];
    let hidden = app.forge_items_material(&items).unwrap().content;
    assert!(!hidden.contains("INTERNAL_FINISH") && !hidden.contains("command:finish"));
    let result = preview(&app, items);
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2);
    for (candidate, text) in candidates.iter().zip(["command:finish", "INTERNAL_FINISH"]) {
        assert_eq!(
            candidate["digest"],
            blake3::hash(text.as_bytes()).to_hex().as_str()
        );
    }
}

#[test]
fn material_locator_inline_budget_counts_selected_and_followed_commands_once() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "ignored")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    let mut run = "command:review command:review ".to_owned();
    let body = "x".repeat(1024 * 1024);
    for i in 0..8 {
        let path = format!("docs/{i}.txt");
        run.push_str(&format!("[ref]({path}) "));
        write(&root, &path, &body);
    }
    let manifest = |review: &str| {
        write(
            &root,
            ".claude-plugin/plugin.json",
            &json!({"commands":{
                "run":{"content":run}, "review":{"content":review}, "unused":{"content":"ignored"}
            }})
            .to_string(),
        );
    };
    manifest("x");
    write(&root, "docs/7.txt", &body[run.len() + 1..]);
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin
            .assets
            .iter()
            .find(|a| a.name == "run")
            .unwrap()
            .asset_id
            .clone(),
    }];
    let result = preview(&app, items.clone());
    assert_eq!(result["dependencyCandidates"].as_array().unwrap().len(), 9);
    manifest("xx");
    assert_eq!(
        app.prepare_conversation_task(&command(items))
            .err()
            .expect("one extra referenced inline byte exceeds 8 MiB")
            .to_string(),
        "plugin.package-limit"
    );
}

#[test]
fn selected_command_does_not_spend_body_budget_on_257_sibling_locators() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(&root, ".claude-plugin/plugin.json", r#"{"name":"checks"}"#);
    write(&root, "commands/check.md", "command:review");
    write(&root, "commands/review.md", "frozen sibling");
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin
            .assets
            .iter()
            .find(|a| a.name == "check")
            .unwrap()
            .asset_id
            .clone(),
    }];
    for i in 0..256 {
        fs::write(root.join(format!("commands/unrelated-{i}.md")), [0xffu8]).unwrap();
    }
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
    let result = preview(&app, items);
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0]["digest"],
        blake3::hash(b"frozen sibling").to_hex().as_str()
    );
}

#[test]
fn selected_workbuddy_command_ignores_unreadable_siblings_added_after_selection() {
    let (app, _tmp, root) = fixture(&[("commands/check.md", "selected")]);
    let items = vec![select(&app, "check")];
    for i in 0..256 {
        fs::write(root.join(format!("commands/unrelated-{i}.md")), [0xffu8]).unwrap();
    }
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
    assert!(
        preview(&app, items)["dependencyCandidates"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
}

#[test]
fn selected_scope_caps_walk_before_filtering_non_markdown_entries() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(&root, ".claude-plugin/plugin.json", r#"{"name":"checks"}"#);
    write(&root, "commands/check.md", "selected");
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin.assets[0].asset_id.clone(),
    }];
    // Repeated declarations exercise one shared index budget without creating 4097 files.
    for i in 0..64 {
        write(&root, &format!("misc/{i}.txt"), "");
    }
    let mut dirs = vec!["misc"; 64];
    dirs.push("commands");
    write(
        &root,
        ".claude-plugin/plugin.json",
        &json!({"name":"checks","commands":dirs}).to_string(),
    );
    let error = app
        .prepare_conversation_task(&command(items.clone()))
        .err()
        .expect("over 4096 scanned entries");
    assert_eq!(error.to_string(), "plugin.package-limit");

    // One installation + 62 × (one declaration + 64 entries) + 63 + 2 = 4096.
    // Unrelated installation entries and recursive Agent entries share this budget.
    for i in 0..62 {
        write(&root, &format!("extra/{i}.txt"), "");
    }
    let mut dirs = vec!["misc"; 62];
    dirs.extend(["extra", "commands"]);
    write(
        &root,
        ".claude-plugin/plugin.json",
        &json!({"name":"checks","commands":dirs}).to_string(),
    );
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
    // A standalone Skill is part of this same request, not a second unbounded walk.
    let skill = app.paths.project_skills_dir().join("verify");
    write(&skill, "SKILL.md", "verify");
    let mut mixed = items.clone();
    mixed.push(ForgeSourceItem::Skill {
        source: SkillSource::Project,
        asset_id: gold_band::skill::forge_skill_asset_id(&skill),
    });
    assert_eq!(
        app.forge_items_digest(&mixed).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    let unrelated = root.parent().unwrap().join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    assert_eq!(
        app.forge_items_digest(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    fs::remove_dir(unrelated).unwrap();
    write(&root, "agents/ignored.txt", "");
    assert_eq!(
        app.forge_items_digest(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    assert_eq!(
        gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project)
            .assets
            .len(),
        1
    );
}

#[test]
fn material_index_charges_cli_and_mcp_names_across_installations() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let mut items = Vec::new();
    // Each installation consumes one directory entry, one command and 254 declarations.
    let names = (0..127).map(|i| format!("tool-{i}")).collect::<Vec<_>>();
    let manifest = json!({"cli": names, "mcpServers": names}).to_string();
    for i in 0..16 {
        let root = app
            .paths
            .repo_root
            .join(format!(".claude/skills/plugin-{i}"));
        write(&root, "commands/run.md", "selected");
        write(&root, ".claude-plugin/plugin.json", &manifest);
        let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
        items.push(ForgeSourceItem::Plugin {
            source: plugin.source,
            asset_id: plugin.assets[0].asset_id.clone(),
        });
    }
    assert!(app.forge_items_material(&items).is_ok(), "4096 entries");
    let mut extra = names.clone();
    extra.push("tool-extra".into());
    for over in [
        json!({"cli": extra, "mcpServers": names}),
        json!({"cli": names, "mcpServers": extra}),
    ] {
        write(
            &app.paths.repo_root,
            ".claude/skills/plugin-0/.claude-plugin/plugin.json",
            &over.to_string(),
        );
        assert_eq!(
            app.forge_items_material(&items).unwrap_err().to_string(),
            "plugin.package-limit"
        );
    }
}

#[test]
fn oversized_manifest_names_fail_at_material_collection_before_discovery() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(&root, "commands/check.md", "selected");
    write(
        &root,
        ".claude-plugin/plugin.json",
        &json!({
            "name":"checks", "cli":"x".repeat(900 * 1024)
        })
        .to_string(),
    );
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = [ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin.assets[0].asset_id.clone(),
    }];
    assert_eq!(
        app.forge_items_material(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );
}

#[test]
fn buddy_excluded_revision_reads_share_one_budget_across_installations() {
    let (app, _tmp, root) = fixture(&[("commands/check.md", "selected")]);
    let body = "x".repeat(1024 * 1024);
    for i in 0..4 {
        write(&root, &format!("commands/excluded-{i}.md"), &body);
    }
    let mut selections = Vec::new();
    for scope in [SkillSource::Project, SkillSource::Global] {
        let plugin = select_workbuddy_directory(&app.paths, scope, &root).unwrap();
        let excluded_asset_ids = plugin
            .assets
            .into_iter()
            .filter(|a| a.name != "check")
            .map(|a| a.asset_id)
            .collect();
        selections.push(ForgeSourceItem::PluginPackage {
            source: scope,
            plugin_id: plugin.plugin_id,
            excluded_asset_ids,
        });
    }
    // Same display names, distinct installations. Each four-MiB set is needed to
    // verify the Buddy revisions even though none can reach the model.
    assert_eq!(
        app.forge_items_digest(&selections[..1]).unwrap()[0].asset_count,
        Some(1)
    );
    assert_eq!(
        app.forge_items_digest(&selections).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    assert_eq!(
        app.forge_items_material(&selections)
            .unwrap_err()
            .to_string(),
        "plugin.package-limit"
    );
}

#[test]
fn selected_command_freezes_only_its_referenced_document_for_review() {
    let (app, _tmp, _) = fixture(&[
        ("commands/check.md", "Follow [rules](../docs/rules.md)."),
        ("docs/rules.md", "UNSELECTED_RULE_TEXT"),
        ("docs/unrelated.md", "UNRELATED_TEXT"),
    ]);
    let items = vec![select(&app, "check")];
    let result = preview(&app, items);
    let candidates = &result["dependencyCandidates"];
    assert_eq!(candidates[0]["kind"], "document", "{result}");
    assert_eq!(candidates.as_array().unwrap().len(), 1);
    assert_eq!(candidates[0]["status"], "available");
    assert_eq!(
        candidates[0]["digest"],
        blake3::hash(b"UNSELECTED_RULE_TEXT").to_hex().as_str()
    );
    assert!(!result.to_string().contains("UNSELECTED_RULE_TEXT"));
}

#[test]
fn explicit_edges_follow_the_installation_not_display_names_and_break_cycles() {
    let (app, _tmp, root) = fixture(&[
        (
            "commands/check.md",
            "Run `/checks:inspect`, then `command:inspect`.",
        ),
        (
            "commands/inspect.md",
            "---\nname: misleading\n---\nagent:audit",
        ),
        ("agents/audit.md", "skill:report"),
        (
            "skills/report/SKILL.md",
            "---\nname: report\ndescription: print\n---\n[template](templates/report.md)",
        ),
        (
            "skills/report/templates/report.md",
            "[run](../scripts/print.py) and [self](report.md); /checks:check",
        ),
        ("skills/report/scripts/print.py", "print('NOT_EXECUTED')"),
        (
            "commands/unrelated.md",
            "---\nname: inspect\n---\ncli:unrelated",
        ),
    ]);
    let items = vec![select(&app, "check")];
    let (id, uuid, _) = app
        .prepare_conversation_task(&command(items))
        .unwrap()
        .accept();
    fs::remove_dir_all(&root).unwrap();
    let result = json!(
        app.forge_spec_for_instance(&id, &uuid.unwrap())
            .unwrap()
            .unwrap()
    );
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    let mut kinds = candidates
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect::<Vec<_>>();
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        ["agent", "command", "command", "script", "skill", "template"]
    );
    assert!(
        candidates
            .iter()
            .all(|c| c["status"] == "available" && !c["via"].as_array().unwrap().is_empty())
    );
    let sections = fs::read_to_string(app.paths.first_prompt_hidden_sections_file(&id)).unwrap();
    for forbidden in [
        "NOT_EXECUTED",
        "cli:unrelated",
        "agent:audit",
        "skill:report",
        root.as_str(),
    ] {
        assert!(!sections.contains(forbidden));
        assert!(!result.to_string().contains(forbidden));
    }
}

#[test]
fn manifest_and_explicit_tools_are_candidates_not_grants_or_configuration() {
    let (app, _tmp, _) = fixture(&[
        (
            ".codebuddy-plugin/plugin.json",
            r#"{"name":"checks","mcpServers":{"reports":{"command":"secret-command","env":{"TOKEN":"never-copy"}}},"hooks":{"PreToolUse":[{"command":"never-copy"}]}}"#,
        ),
        (
            "commands/check.md",
            "cli:git mcp__reports__list cli:${TOOL} command:missing [lost](../docs/absent.md)",
        ),
    ]);
    let result = preview(&app, vec![select(&app, "check")]);
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert!(candidates.iter().all(|c| c["digest"].is_null()));
    for (kind, status) in [
        ("mcp", "external"),
        ("cli", "external"),
        ("hook", "unsupported"),
        ("cli", "unsupported"),
        ("command", "unavailable"),
        ("document", "unavailable"),
    ] {
        assert!(
            candidates
                .iter()
                .any(|c| c["kind"] == kind && c["status"] == status),
            "{candidates:?}"
        );
    }
    for forbidden in ["secret-command", "never-copy", "${TOOL}"] {
        assert!(!result.to_string().contains(forbidden));
    }
}

#[test]
fn standalone_discovery_reads_past_the_hidden_prompt_limit_for_skill_and_role() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let skill = app.paths.project_skills_dir().join("review");
    let prefix = "题".repeat(17_000);
    write(
        &skill,
        "SKILL.md",
        &format!("{prefix}\n\n[guide](references/check.md)"),
    );
    write(&skill, "references/check.md", "LATE_DOCUMENT");
    write(
        &app.paths.user_context_profiles_dir(),
        "review.md",
        &format!("---\nid: review\nname: review\n---\n{prefix}\n\ncli:late-tool"),
    );
    let items = vec![
        ForgeSourceItem::Skill {
            source: SkillSource::Project,
            asset_id: gold_band::skill::forge_skill_asset_id(&skill),
        },
        ForgeSourceItem::Profile {
            source: SkillSource::Global,
            asset_id: "review".into(),
        },
    ];
    let (id, uuid, _) = app
        .prepare_conversation_task(&command(items))
        .unwrap()
        .accept();
    let hidden: Vec<gold_band::provider::PromptHiddenSection> =
        gold_band::storage::read_json(&app.paths.first_prompt_hidden_sections_file(&id)).unwrap();
    let material = &hidden[0].content;
    assert!(material.chars().count() <= 16_000 && material.contains("截断"));
    assert!(!material.contains("check.md") && !material.contains("late-tool"));
    let result = json!(
        app.forge_spec_for_instance(&id, &uuid.unwrap())
            .unwrap()
            .unwrap()
    );
    let candidates = result["dependencyCandidates"]
        .as_array()
        .expect("late Skill and role dependencies");
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates
            .iter()
            .any(|c| c["digest"] == blake3::hash(b"LATE_DOCUMENT").to_hex().as_str())
    );
    assert!(
        candidates
            .iter()
            .any(|c| c["name"] == "late-tool" && c["status"] == "external")
    );
}

#[test]
fn standalone_discovery_rejects_oversized_sources_without_breaking_bounded_preview() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let skill = app.paths.project_skills_dir().join("review");
    let oversized = "x".repeat(1024 * 1024 + 1);
    write(&skill, "SKILL.md", &oversized);
    write(
        &app.paths.user_context_profiles_dir(),
        "review.md",
        &format!("---\nid: review\nname: review\n---\n{oversized}"),
    );
    for item in [
        ForgeSourceItem::Skill {
            source: SkillSource::Project,
            asset_id: gold_band::skill::forge_skill_asset_id(&skill),
        },
        ForgeSourceItem::Profile {
            source: SkillSource::Global,
            asset_id: "review".into(),
        },
    ] {
        let items = vec![item];
        assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
        assert!(
            app.forge_items_material(&items)
                .unwrap()
                .content
                .contains("截断")
        );
        assert_eq!(
            app.prepare_conversation_task(&command(items))
                .err()
                .expect("complete analysis requires a source within 1 MiB")
                .to_string(),
            "plugin.package-limit"
        );
    }
}

#[test]
fn standalone_discovery_sends_only_within_the_shared_byte_budget() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let text = "x".repeat(1024 * 1024);
    let mut items = vec![];
    for i in 0..7 {
        let skill = app.paths.project_skills_dir().join(format!("check-{i}"));
        write(&skill, "SKILL.md", &text);
        items.push(ForgeSourceItem::Skill {
            source: SkillSource::Project,
            asset_id: gold_band::skill::forge_skill_asset_id(&skill),
        });
    }
    let roles = app.paths.user_context_profiles_dir();
    let header = "---\nid: review\nname: review\n---\n";
    write(
        &roles,
        "review.md",
        &format!("{header}{}", &text[header.len()..]),
    );
    items.push(ForgeSourceItem::Profile {
        source: SkillSource::Global,
        asset_id: "review".into(),
    });
    drop(
        app.prepare_conversation_task(&command(items.clone()))
            .unwrap(),
    );
    write(&roles, "extra.md", "---\nid: extra\nname: extra\n---\nx");
    items.push(ForgeSourceItem::Profile {
        source: SkillSource::Global,
        asset_id: "extra".into(),
    });
    assert!(app.forge_items_digest(&items).is_ok());
    assert_eq!(
        app.prepare_conversation_task(&command(items))
            .err()
            .expect("over 8 MiB")
            .to_string(),
        "plugin.package-limit"
    );
}

#[test]
fn skill_directory_references_are_literal_resources_not_markup_examples() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "unrelated")]);
    let skill = app.paths.project_skills_dir().join("publisher");
    write(
        &skill,
        "SKILL.md",
        r#"Read `${CLAUDE_SKILL_DIR}/references/help.md`. The bundled CLI is `scripts/render.mjs`.
```bash
node "${CLAUDE_SKILL_DIR}/scripts/render.mjs" render
```
The format examples are `src=path/to/file.ts` and `file=examples/file.ts`.
```markdown
[example](examples/input.md)
```
A real declared missing input is [input](references/missing.md)."#,
    );
    write(
        &skill,
        "references/help.md",
        "Run `${CLAUDE_SKILL_DIR}/scripts/render.mjs`.",
    );
    write(&skill, "scripts/render.mjs", "// fixture, not executed");
    let result = preview(
        &app,
        vec![ForgeSourceItem::Skill {
            source: SkillSource::Project,
            asset_id: gold_band::skill::forge_skill_asset_id(&skill),
        }],
    );
    let rows = result["dependencyCandidates"].as_array().unwrap();
    let mut summary: Vec<_> = rows
        .iter()
        .map(|r| (r["name"].as_str().unwrap(), r["status"].as_str().unwrap()))
        .collect();
    summary.sort_unstable();
    assert_eq!(
        summary,
        [
            ("help.md", "available"),
            ("missing.md", "unavailable"),
            ("render.mjs", "available")
        ]
    );
}

#[test]
fn a_packaged_skill_and_its_guide_share_the_declared_skill_directory() {
    let (app, _tmp, _) = fixture(&[
        (
            "skills/publisher/SKILL.md",
            "---\nname: publisher\ndescription: test\n---\nRead `${CLAUDE_SKILL_DIR}/references/guide.md`.",
        ),
        (
            "skills/publisher/references/guide.md",
            "Run `$CLAUDE_SKILL_DIR/scripts/render.mjs`.",
        ),
        ("skills/publisher/scripts/render.mjs", "// local renderer"),
        (
            "commands/other.md",
            "Use `${CLAUDE_SKILL_DIR}/scripts/render.mjs`.",
        ),
        ("scripts/render.mjs", "// unrelated plugin-root file"),
    ]);
    let selected = preview(&app, vec![select(&app, "publisher")]);
    let rows = selected["dependencyCandidates"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|r| r["status"] == "available"));
    let renderer = rows.iter().find(|r| r["name"] == "render.mjs").unwrap();
    assert_eq!(
        renderer["digest"],
        blake3::hash(b"// local renderer").to_hex().as_str()
    );
    let command = preview(&app, vec![select(&app, "other")]);
    let rows = command["dependencyCandidates"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "unsupported");
    assert!(rows[0]["digest"].is_null());
}

#[test]
fn host_ui_slash_text_is_not_a_missing_plugin_command() {
    let (app, _tmp, _) = fixture(&[
        (
            "commands/check.md",
            "Use `/review` for this package. Manage the host in `/settings`. A declared command is command:needed.",
        ),
        ("commands/review.md", "Review fixture"),
    ]);
    let result = preview(&app, vec![select(&app, "check")]);
    let rows = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter()
            .any(|r| r["name"] == "review.md" && r["status"] == "available")
    );
    assert!(
        rows.iter()
            .any(|r| r["name"] == "needed" && r["status"] == "unavailable")
    );
}

#[test]
fn standalone_skill_resolves_only_its_own_directory_and_role_never_gets_a_root() {
    use gold_band::{app::ProfileInput, skill::forge_skill_asset_id};
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let skill = app.paths.project_skills_dir().join("review");
    write(
        &skill,
        "SKILL.md",
        "Read [guide](references/guide.md), not [sibling](../peer/guide.md).",
    );
    write(&skill, "references/guide.md", "internal guide");
    write(&skill, "../peer/guide.md", "not authorized");
    let role = app
        .create_profile(ProfileInput {
            name: "reviewer".into(),
            summary: "Reviewer".into(),
            dynamic_template: false,
            content: "cli:git [role file](documents/invalid.md)".into(),
        })
        .unwrap();
    let result = preview(
        &app,
        vec![
            ForgeSourceItem::Skill {
                source: SkillSource::Project,
                asset_id: forge_skill_asset_id(&skill),
            },
            ForgeSourceItem::Profile {
                source: SkillSource::Global,
                asset_id: role.id,
            },
        ],
    );
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 3, "{result}");
    assert_eq!(
        candidates
            .iter()
            .filter(|c| c["status"] == "available")
            .count(),
        1
    );
    assert!(
        candidates
            .iter()
            .any(|c| c["name"] == "git" && c["status"] == "external")
    );
    assert!(candidates.iter().any(|c| c["status"] == "unsupported"));
}

#[test]
fn unrelated_unreadable_files_and_other_plugins_are_not_consulted() {
    let (app, _tmp, plugin) = fixture(&[("commands/check.md", "command:elsewhere")]);
    let items = vec![select(&app, "check")];
    fs::write(plugin.join("commands/unreadable.md"), [0xffu8]).unwrap();
    let other = app.paths.repo_root.join(".claude/skills/checks");
    write(&other, ".claude-plugin/plugin.json", r#"{"name":"checks"}"#);
    write(&other, "commands/elsewhere.md", "other installation");
    let result = preview(&app, items);
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["status"], "unavailable");
    assert!(candidates[0]["digest"].is_null());
}

#[test]
fn duplicate_local_command_names_require_review_not_first_file_wins() {
    let (app, _tmp, _) = fixture(&[
        (
            ".codebuddy-plugin/plugin.json",
            r#"{"name":"checks","commands":["commands","other"]}"#,
        ),
        ("commands/check.md", "command:review"),
        ("commands/review.md", "first"),
        ("other/review.md", "second"),
    ]);
    let result = preview(&app, vec![select(&app, "check")]);
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["status"], "ambiguous");
    assert!(candidates[0]["digest"].is_null());
}

#[test]
fn repeated_references_are_frozen_once_and_excessive_chains_fail_closed() {
    let repeated = "[rules](../docs/report.md) ".repeat(400);
    let (app, _tmp, root) = fixture(&[("commands/check.md", &repeated)]);
    write(&root, "docs/report.md", &"x".repeat(512 * 1024));
    let items = vec![select(&app, "check")];
    let began = std::time::Instant::now();
    let result = preview(&app, items.clone());
    assert_eq!(result["dependencyCandidates"].as_array().unwrap().len(), 1);
    eprintln!(
        "discovery 400 references to one 512 KiB document {:?}",
        began.elapsed()
    );
    write(&root, "docs/report.md", "[next](0.md)");
    for i in 0..12 {
        write(
            &root,
            &format!("docs/{i}.md"),
            &format!("[next]({}.md)", i + 1),
        );
    }
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
    let error = app
        .prepare_conversation_task(&command(items))
        .err()
        .expect("deep chains must not silently disappear");
    assert_eq!(error.to_string(), "workflow-dependency.limit");
}

#[test]
fn candidate_and_edge_limits_never_affect_digest_or_publish_a_partial_graph() {
    let (app, _tmp, root) = fixture(&[("commands/check.md", "initial")]);
    for text in [
        "cli:one ".repeat(1_025),
        (0..129).map(|i| format!("cli:tool-{i} ")).collect(),
        (0..100)
            .map(|i| format!("cli:tool-{i}-{} ", "a".repeat(220)))
            .collect(),
    ] {
        write(&root, "commands/check.md", &text);
        let items = vec![select(&app, "check")];
        assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
        let error = app
            .prepare_conversation_task(&command(items))
            .err()
            .expect("oversize graph");
        assert_eq!(error.to_string(), "workflow-dependency.limit");
    }
}

#[test]
fn freezing_and_installation_bytes_share_a_single_send_budget() {
    let refs = (0..8)
        .map(|i| format!("[ref](../docs/{i}.txt) "))
        .collect::<String>();
    let (app, _tmp, root) = fixture(&[("commands/check.md", &refs)]);
    let body = "x".repeat(1024 * 1024);
    for i in 0..8 {
        write(&root, &format!("docs/{i}.txt"), &body);
    }
    let items = vec![select(&app, "check")];
    let error = app
        .prepare_conversation_task(&command(items.clone()))
        .err()
        .expect("over 8 MiB including selected roots");
    assert_eq!(error.to_string(), "plugin.package-limit");
    write(&root, "docs/7.txt", &body[..body.len() - refs.len()]);
    let start = std::time::Instant::now();
    let prepared = app.prepare_conversation_task(&command(items)).unwrap();
    let dir = app.paths.task_dir(prepared.task_id());
    eprintln!(
        "discovery + freeze at the inclusive 8 MiB limit {:?}",
        start.elapsed()
    );
    drop(prepared);
    assert!(!dir.exists(), "unaccepted tasks must discard staged files");
}

#[test]
fn invalid_paths_never_disclose_bytes_or_machine_paths() {
    let (app, _tmp, root) = fixture(&[(
        "commands/check.md",
        "[traversal](../../private.md) [absolute](/tmp/private.md) [device](../con.md) [dynamic](../docs/${FILE}.md) [hidden](../.secret/notes.md) [hard](../docs/hard.md) [link](../docs/link/private.md) [config](../hooks/hooks.json) [empty](../docs/empty.txt) [bad](../docs/invalid.md)",
    )]);
    write(&root, ".secret/notes.md", "SECRET");
    let outside = root.parent().unwrap();
    write(outside, "private.md", "SECRET");
    write(&root, "hooks/hooks.json", r#"{"command":"SECRET"}"#);
    write(&root, "docs/empty.txt", " \n\t");
    fs::write(root.join("docs/invalid.md"), [0xffu8]).unwrap();
    fs::hard_link(outside.join("private.md"), root.join("docs/hard.md")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside, root.join("docs/link")).unwrap();
    let result = preview(&app, vec![select(&app, "check")]);
    let candidates = result["dependencyCandidates"].as_array().unwrap();
    assert!(!candidates.is_empty());
    assert!(
        candidates
            .iter()
            .all(|c| c["status"] != "available" && c["digest"].is_null())
    );
    for forbidden in ["SECRET", "${FILE}", "/tmp/", root.as_str()] {
        assert!(!result.to_string().contains(forbidden));
    }
}

#[test]
fn qr33_same_root_skill_cannot_refreeze_excluded_package_command() {
    use gold_band::workflow_dependency::{DependencyStatus, resources};
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(&root, ".claude-plugin/plugin.json", r#"{"name":"checks"}"#);
    write(
        &root,
        "SKILL.md",
        "---\nname: checks\ndescription: test\n---\n[guide](commands/private.md)",
    );
    let private = "QR33_EXCLUDED_DEFINITION";
    write(&root, "commands/private.md", private);
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let blocked = plugin.assets.iter().find(|a| a.name == "private").unwrap();
    let items = vec![
        ForgeSourceItem::PluginPackage {
            source: plugin.source,
            plugin_id: plugin.plugin_id,
            excluded_asset_ids: vec![blocked.asset_id.clone()],
        },
        ForgeSourceItem::Skill {
            source: SkillSource::Project,
            asset_id: gold_band::skill::forge_skill_asset_id(&root),
        },
    ];
    assert_eq!(
        app.forge_items_digest(&items).unwrap()[0].asset_count,
        Some(1)
    );
    assert!(
        !app.forge_items_material(&items)
            .unwrap()
            .content
            .contains(private)
    );
    let (id, uuid, _) = app
        .prepare_conversation_task(&command(items))
        .unwrap()
        .accept();
    let uuid = uuid.unwrap();
    fs::remove_file(root.join("commands/private.md")).unwrap();
    let candidates = app
        .forge_spec_for_instance(&id, &uuid)
        .unwrap()
        .unwrap()
        .dependency_candidates;
    assert!(
        candidates
            .iter()
            .any(|c| c.status == DependencyStatus::Excluded),
        "{candidates:?}"
    );
    for c in candidates.iter().filter(|c| c.digest.is_some()) {
        let read = resources::staged_reader(&app.paths, &id, &uuid).unwrap();
        assert_ne!(
            read(c).unwrap().as_slice(),
            private.as_bytes(),
            "excluded bytes survived source deletion: {candidates:?}"
        );
    }
    assert!(
        candidates
            .iter()
            .all(|c| c.status == DependencyStatus::Excluded && c.digest.is_none()),
        "{candidates:?}"
    );
}

#[cfg(any(unix, windows))]
fn check_replaced_skill_document(replace: impl FnOnce(&Utf8Path, &Utf8Path)) {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.project_skills_dir().join("audit");
    write(
        &root,
        "SKILL.md",
        "---\nname: audit\ndescription: test\n---\nORIGINAL",
    );
    let asset_id = gold_band::skill::forge_skill_asset_id(&root);
    let listed = || {
        app.skill_manager()
            .list_by_workspace(app.paths.repo_root.as_str())
            .unwrap()
            .iter()
            .any(|m| {
                gold_band::skill::forge_skill_asset_id(Utf8Path::new(&m.directory_path)) == asset_id
            })
    };
    assert!(listed());
    let items = vec![ForgeSourceItem::Skill {
        source: SkillSource::Project,
        asset_id: asset_id.clone(),
    }];
    assert!(
        app.forge_items_material(&items)
            .unwrap()
            .content
            .contains("ORIGINAL")
    );
    write(
        &root,
        "other.md",
        "---\nname: audit\ndescription: test\n---\nQR33_REPLACEMENT",
    );
    let file = root.join("SKILL.md");
    fs::remove_file(&file).unwrap();
    replace(&root.join("other.md"), &file);
    let visible = listed();
    let digest = app.forge_items_digest(&items);
    let material = app.forge_items_material(&items);
    let send_error = match app.prepare_conversation_task(&command(items)) {
        Err(error) => Some(error.to_string()),
        Ok(prepared) => {
            let (id, _, _) = prepared.accept();
            let hidden =
                fs::read_to_string(app.paths.first_prompt_hidden_sections_file(&id)).unwrap();
            assert!(
                !hidden.contains("QR33_REPLACEMENT"),
                "untrusted link target entered first prompt; listed={visible}, digest={digest:?}, material={material:?}"
            );
            None
        }
    };
    assert!(!visible, "a linked SKILL.md must be absent from inventory");
    assert_eq!(send_error.as_deref(), Some("plugin.asset-unavailable"));
    assert!(digest.is_err() && material.is_err());
}

#[test]
#[cfg(any(unix, windows))]
fn qr33_inventory_and_send_reject_replaced_same_directory_skill_hard_link() {
    check_replaced_skill_document(|target, file| fs::hard_link(target, file).unwrap());
}

#[test]
#[cfg(any(unix, windows))]
#[cfg_attr(
    windows,
    ignore = "requires Windows file symlink permission; run with --ignored (1314 blocks the fixture)"
)]
fn qr33_inventory_and_send_reject_replaced_same_directory_skill_link() {
    check_replaced_skill_document(|target, file| {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target.file_name().unwrap(), file).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(target.file_name().unwrap(), file)
            .expect("fixture needs file symlink permission (Windows 1314 is not product evidence)");
    });
}

fn qr33_check_unselected_sibling(sibling: &str) {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.repo_root.join(".claude/skills/checks");
    write(&root, ".claude-plugin/plugin.json", r#"{"name":"checks"}"#);
    write(&root, "commands/run.md", "QR33_SELECTED");
    let plugin = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let items = vec![ForgeSourceItem::Plugin {
        source: plugin.source,
        asset_id: plugin
            .assets
            .iter()
            .find(|a| a.name == "run")
            .unwrap()
            .asset_id
            .clone(),
    }];
    let before = app.forge_items_material(&items).unwrap().content;
    assert!(before.contains("QR33_SELECTED"));
    drop(
        app.prepare_conversation_task(&command(items.clone()))
            .unwrap(),
    );
    write(&root, sibling, "QR33_UNRELATED");
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
    let after = app.forge_items_material(&items).map(|m| m.content);
    let send_error = app.prepare_conversation_task(&command(items)).err();
    assert!(
        after.as_ref().is_ok_and(|body| body == &before) && send_error.is_none(),
        "unselected {sibling} affected run.md: material={after:?}, send_error={send_error:?}"
    );
    let listed = gold_band::skill::claude_plugin::scan_plugin_root(&root, SkillSource::Project);
    let bad = listed
        .assets
        .iter()
        .find(|a| {
            a.path
                .as_deref()
                .is_some_and(|p| Utf8Path::new(p).ends_with(sibling))
        })
        .unwrap();
    let selected_bad = vec![ForgeSourceItem::Plugin {
        source: listed.source,
        asset_id: bad.asset_id.clone(),
    }];
    assert!(app.forge_items_material(&selected_bad).is_err());
    assert!(
        app.prepare_conversation_task(&command(selected_bad))
            .is_err()
    );
}

#[test]
fn qr33_unselected_dot_command_does_not_block_run() {
    qr33_check_unselected_sibling("commands/.draft.md");
}

#[test]
fn qr33_unselected_hash_command_does_not_block_run() {
    qr33_check_unselected_sibling("commands/review#old.md");
}

#[test]
fn business_settings_named_attachments_stay_reviewable_material() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let skill = app.paths.project_skills_dir().join("settings-guide");
    write(
        &skill,
        "SKILL.md",
        "---\nname: settings-guide\ndescription: test\n---\n\
         Uses [app](references/settings.json), [auth](references/auth.json), \
         [hook doc](references/hooks.json), [params](references/params.json) \
         and [absent](references/missing.json).",
    );
    // Same basenames as host wiring at business positions: visible as todo
    // items, still denied a read (no digest, no staged bytes), while ordinary
    // business JSON stays available and a missing file stays explicit.
    let present = "BUSINESS_PARAMS_BODY";
    write(&skill, "references/settings.json", "SECRET_SETTINGS");
    write(&skill, "references/hooks.json", "SECRET_HOOK_DOC");
    write(&skill, "references/auth.json", "SECRET_AUTH");
    write(&skill, "references/params.json", present);
    let items = vec![ForgeSourceItem::Skill {
        source: SkillSource::Project,
        asset_id: gold_band::skill::forge_skill_asset_id(&skill),
    }];
    let (id, uuid, _) = app
        .prepare_conversation_task(&command(items))
        .unwrap()
        .accept();
    let uuid = uuid.unwrap();
    let result = json!(app.forge_spec_for_instance(&id, &uuid).unwrap().unwrap());
    let rows = result["dependencyCandidates"].as_array().unwrap();
    let mut summary: Vec<_> = rows
        .iter()
        .map(|r| (r["name"].as_str().unwrap(), r["status"].as_str().unwrap()))
        .collect();
    summary.sort_unstable();
    assert_eq!(
        summary,
        [
            ("auth.json", "unsupported"),
            ("hooks.json", "unsupported"),
            ("missing.json", "unavailable"),
            ("params.json", "available"),
            ("settings.json", "unsupported")
        ],
        "{result}"
    );
    for denied in ["settings.json", "hooks.json", "auth.json"] {
        let row = rows.iter().find(|r| r["name"] == denied).unwrap();
        assert!(row["digest"].is_null(), "{denied} must not be read");
    }
    for secret in ["SECRET_SETTINGS", "SECRET_HOOK_DOC", "SECRET_AUTH"] {
        assert!(!result.to_string().contains(secret));
    }
    let read =
        gold_band::workflow_dependency::resources::staged_reader(&app.paths, &id, &uuid).unwrap();
    let candidates = app
        .forge_spec_for_instance(&id, &uuid)
        .unwrap()
        .unwrap()
        .dependency_candidates;
    for candidate in &candidates {
        let staged = read(candidate);
        if candidate.name == "params.json" {
            assert_eq!(staged.unwrap().as_slice(), present.as_bytes());
        } else {
            assert!(staged.is_err(), "denied bytes staged: {candidate:?}");
        }
    }
}

#[test]
fn host_configuration_references_never_become_candidates_or_attachments() {
    let (app, _tmp, _) = fixture(&[("commands/other.md", "ignored")]);
    let skill = app.paths.project_skills_dir().join("host-config-guide");
    write(
        &skill,
        "SKILL.md",
        "---\nname: host-config-guide\ndescription: test\n---\n\
         Read [project settings](./.claude/settings.json) and [user settings](.claude/settings.json). \
         Wiring: [hooks](hooks/hooks.json), [mcp](${CLAUDE_PLUGIN_ROOT}/mcp.json), \
         [manifest](${CLAUDE_PLUGIN_ROOT}/.claude-plugin/plugin.json).",
    );
    // The real host location plus in-root decoys all carry sentinels; none may be read.
    write(
        &app.paths.repo_root,
        ".claude/settings.json",
        "HOST_SETTINGS_BODY",
    );
    write(&skill, "hooks/hooks.json", "HOST_HOOKS_BODY");
    write(&skill, "mcp.json", "HOST_MCP_BODY");
    let items = vec![ForgeSourceItem::Skill {
        source: SkillSource::Project,
        asset_id: gold_band::skill::forge_skill_asset_id(&skill),
    }];
    let result = preview(&app, items);
    assert!(
        result["dependencyCandidates"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{result}"
    );
    for forbidden in [
        "HOST_SETTINGS_BODY",
        "HOST_HOOKS_BODY",
        "HOST_MCP_BODY",
        "hooks.json",
        "mcp.json",
        skill.as_str(),
        app.paths.repo_root.as_str(),
    ] {
        assert!(!result.to_string().contains(forbidden), "{forbidden}");
    }
}

#[test]
fn qr33_standalone_allowed_tools_mcp_is_external_even_without_body_reference() {
    let (app, _tmp, _) = fixture(&[("commands/unused.md", "other installation")]);
    let root = app.paths.project_skills_dir().join("audit");
    let tool = "mcp__reports__list";
    let check = |field: &str, body: &str| {
        write(
            &root,
            "SKILL.md",
            &format!("---\nname: audit\ndescription: test\n{field}---\n{body}"),
        );
        let result = preview(
            &app,
            vec![ForgeSourceItem::Skill {
                source: SkillSource::Project,
                asset_id: gold_band::skill::forge_skill_asset_id(&root),
            }],
        );
        let candidates = &result["dependencyCandidates"];
        assert!(
            candidates.as_array().is_some_and(|rows| rows.len() == 1
                && rows.iter().any(|c| c["kind"] == "mcp"
                    && c["name"] == tool
                    && c["status"] == "external"
                    && c["digest"].is_null())),
            "field={field:?}, body={body:?}, candidates={candidates}"
        );
    };
    check("", tool);
    check(&format!("allowed-tools: {tool}\n"), "Review reports.");
    check(
        &format!("allowed-tools: [Read, {tool}, ./private.md]\n"),
        tool,
    );
}
