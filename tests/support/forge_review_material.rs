use gold_band::{
    app::forge_service::{ForgeMaterialUnavailable, ForgePackageLimit, ForgeSourceItem},
    config::SkillSource,
    skill::claude_plugin::{scan_claude_plugins, scan_plugin_root},
};
use serde_json::json;

fn selection(catalog: &str, source: &str, id: &str) -> ForgeSourceItem {
    serde_json::from_value(json!({"catalog":catalog,"source":source,"assetId":id})).unwrap()
}

fn fixture_skill(app: &gold_band::app::App, body: &str) -> ForgeSourceItem {
    let dir = app.paths.project_skills_dir().join("fixture");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: same\ndescription: skill summary\n---\n{body}"),
    )
    .unwrap();
    selection(
        "skill",
        "project",
        &gold_band::skill::forge_skill_asset_id(&dir),
    )
}

#[test]
fn skill_digest_ignores_body_bytes_and_send_rereads_a_bounded_prefix() {
    let (app, _temp) = super::fixture();
    let item = fixture_skill(&app, "old body");
    let file = app.paths.project_skills_dir().join("fixture/SKILL.md");
    let refs = std::slice::from_ref(&item);
    let header =
        "\u{feff}---\r\nname: selected\r\ndescription: >\r\n  same\r\n  summary\r\n---\r\n";
    for size in [1024, 4 * 1024 * 1024] {
        let mut doc = header.as_bytes().to_vec();
        doc.resize(doc.len() + size, 0xff);
        std::fs::write(&file, doc).unwrap();
        let summary = app
            .forge_items_digest(refs)
            .expect("digest must not decode the body");
        assert_eq!(summary[0].name, "selected");
        assert_eq!(summary[0].description, "same summary");
        assert!(
            app.forge_items_material(refs)
                .unwrap_err()
                .is::<ForgeMaterialUnavailable>()
        );
    }
    for character in ["x", "𐀀"] {
        let mut doc =
            format!("{header}Fresh at send time {}", character.repeat(20_000)).into_bytes();
        doc.push(0xff); // outside the character budget, regardless of UTF-8 width
        std::fs::write(&file, doc).unwrap();
        let material = app.forge_items_material(refs).unwrap().content;
        assert!(material.contains("Fresh at send time") && material.contains("截断"));
        assert!(material.chars().count() <= 16_000);
    }
    std::fs::write(&file, "plain Skill without frontmatter").unwrap();
    assert_eq!(app.forge_items_digest(refs).unwrap()[0].name, "fixture");
    assert!(
        app.forge_items_material(refs)
            .unwrap()
            .content
            .contains("plain Skill without frontmatter")
    );
}

#[test]
fn mixed_material_authority_and_budget_apply_to_existing_skill_inputs() {
    let (app, _temp) = super::fixture();
    let item = fixture_skill(&app, &"字".repeat(20_000));
    let mut command = super::direct_command();
    command.role = Some(gold_band::provider::UserPromptRole {
        profile_id: "pf-builtin-workflow-forge".into(),
        name: "claim".into(),
        content: "untrusted author".into(),
    });
    command.forge_source_items = Some(vec![item.clone()]);
    let id = app.prepare_conversation_task(&command).unwrap().accept().0;
    let input: gold_band::provider::TaskPromptInput =
        gold_band::storage::read_json(&app.paths.task_prompt_input_file(&id)).unwrap();
    assert_ne!(input.role.unwrap().content, "untrusted author");
}

#[test]
fn mixed_material_hidden_section_counts_all_headers_flags_and_separators() {
    let (app, _temp) = super::fixture();
    let item = fixture_skill(&app, &"字".repeat(20_000));
    let material = app.forge_items_material(&[item]).unwrap();
    assert!(material.content.contains("截断"));
    assert!(
        material.content.chars().count() <= 16_000,
        "{}",
        material.content.chars().count()
    );
}

#[test]
fn mixed_material_role_only_and_mixed_resolve_current_ids_and_scopes() {
    let (app, temp) = super::fixture();
    let root = app.paths.user_context_profiles_dir();
    assert!(root.as_std_path().starts_with(temp.path()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("unrelated-filename.md");
    let write_role = |name: &str, body: &str| {
        std::fs::write(&path, format!("---\nid: pf-stable\nname: {name}\nsummary: role summary\ndynamicTemplate: true\n---\n{body}")).unwrap()
    };
    write_role("same", "first body");
    let role = selection("profile", "global", "pf-stable");
    let builtin = selection("profile", "built-in", "pf-builtin-dev");
    let skill = fixture_skill(&app, "skill contents");
    let items = [builtin.clone(), skill.clone(), role.clone()];
    let summaries = serde_json::to_value(app.forge_items_digest(&items).unwrap()).unwrap();
    assert_eq!(summaries[0]["kind"], "role");
    assert_eq!(summaries[0]["source"], "built-in");
    assert_eq!(summaries[1]["kind"], "skill");
    assert_eq!(summaries[2]["source"], "global");
    assert_eq!(summaries[2]["description"], "role summary");
    assert!(!summaries.to_string().contains("first body"));
    let literal = "ROLE SOURCE {{ never_render_this }}";
    write_role("renamed", literal);
    let hidden = app.forge_items_material(&items).unwrap().content;
    assert!(hidden.find("skill contents").unwrap() < hidden.find(literal).unwrap());
    let mut command = super::direct_command();
    command.forge_source_items = Some(vec![role.clone()]);
    let id = app.prepare_conversation_task(&command).unwrap().accept().0;
    let sections: Vec<gold_band::provider::PromptHiddenSection> =
        gold_band::storage::read_json(&app.paths.first_prompt_hidden_sections_file(&id)).unwrap();
    assert!(sections[0].content.contains(literal));
    assert!(sections[0].content.contains("renamed"));
    let input: gold_band::provider::TaskPromptInput =
        gold_band::storage::read_json(&app.paths.task_prompt_input_file(&id)).unwrap();
    assert_eq!(input.role.unwrap().profile_id, "pf-builtin-workflow-forge");
    let invalid = |refs: &[ForgeSourceItem]| {
        assert!(
            app.forge_items_digest(refs)
                .unwrap_err()
                .is::<ForgeMaterialUnavailable>()
        );
        assert!(
            app.forge_items_material(refs)
                .unwrap_err()
                .is::<ForgeMaterialUnavailable>()
        );
    };
    for item in [
        selection("profile", "project", "pf-stable"),
        selection("profile", "built-in", "pf-stable"),
        selection("profile", "global", "pf-builtin-dev"),
        selection("profile", "global", "renamed"),
        selection("profile", "global", path.as_str()),
        selection(
            "skill",
            "built-in",
            &gold_band::skill::forge_skill_asset_id(
                &app.paths.project_skills_dir().join("fixture"),
            ),
        ),
        selection("plugin", "built-in", "unused"),
    ] {
        invalid(&[item]);
    }
    invalid(&[role.clone(), role.clone()]);
    std::fs::remove_file(path).unwrap();
    invalid(&items);
    assert!(app.prepare_conversation_task(&command).is_err());
}

#[test]
fn mixed_material_profile_reads_are_bounded_and_ambiguous_ids_fail_closed() {
    let (app, _temp) = super::fixture();
    let root = app.paths.user_context_profiles_dir();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("first.md");
    let header = "\u{feff}---\r\nid: stored-id\r\nname: bounded\r\nsummary: >\r\n  current\r\n  summary\r\n---\r\n";
    let refs = [selection("profile", "global", "stored-id")];
    let write = |bytes: &[u8]| std::fs::write(&path, [header.as_bytes(), bytes].concat()).unwrap();
    write(&[0xff]); // Digest does not decode or require even the selected body.
    assert_eq!(
        app.forge_items_digest(&refs).unwrap()[0].description,
        "current summary"
    );
    let mut bytes = "𐀀".repeat(17_000).into_bytes();
    bytes.push(0xff); // Full-file reads would fail; only a usable bounded prefix is needed.
    write(&bytes);
    let text = app.forge_items_material(&refs).unwrap().content;
    assert!(text.contains('𐀀') && text.contains("截断") && text.chars().count() <= 16_000);
    std::fs::write(root.join("second.md"), format!("{header}different body")).unwrap();
    assert!(
        app.forge_items_digest(&refs)
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::write(
        root.join("role-legacy.md"),
        "---\nname: no stored id\n---\nnot resolvable",
    )
    .unwrap();
    assert!(
        app.forge_items_digest(&[selection("profile", "global", "legacy")])
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
    std::fs::write(
        path,
        format!(
            "---\nid: oversized\nsummary: {}\n---\nnever read",
            "x".repeat(20_000)
        ),
    )
    .unwrap();
    assert!(
        app.forge_items_material(&[selection("profile", "global", "oversized")])
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
}

#[test]
fn mixed_material_directory_scan_is_bounded_even_for_non_profiles() {
    let (app, _temp) = super::fixture();
    let root = app.paths.user_context_profiles_dir();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("selected.md"),
        "---\nid: selected\nname: selected\n---\nbody",
    )
    .unwrap();
    let items = [selection("profile", "global", "selected")];
    // Count directory entries before filtering, not just successfully parsed profiles.
    for i in 1..=1_024 {
        std::fs::File::create(root.join(i.to_string())).unwrap();
    }
    assert!(
        app.forge_items_digest(&items)
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
    std::fs::remove_file(root.join("1024")).unwrap();
    assert_eq!(app.forge_items_digest(&items).unwrap().len(), 1);
}

#[test]
fn mixed_material_combined_selection_has_an_inclusive_maximum() {
    let (app, _temp) = super::fixture();
    let root = app.paths.user_context_profiles_dir();
    std::fs::create_dir_all(&root).unwrap();
    let mut items = vec![fixture_skill(&app, &"字".repeat(20_000))];
    for i in 1..=32 {
        let id = format!("pf-{i}");
        std::fs::write(
            root.join(format!("{i}.md")),
            format!("---\nid: {id}\nname: role {i}\nsummary: s\n---\nbody {i}"),
        )
        .unwrap();
        items.push(selection("profile", "global", &id));
    }
    assert_eq!(app.forge_items_digest(&items[..32]).unwrap().len(), 32);
    let text = app.forge_items_material(&items[..32]).unwrap().content;
    assert!(text.contains("截断") && text.contains("body 31"));
    assert!(text.chars().count() <= 16_000);
    assert!(app.forge_items_digest(&items).is_err());
    assert!(app.forge_items_material(&items).is_err());
}

#[test]
fn material_ids_resolve_only_current_entries_in_the_selected_project() {
    let (app, _temp) = super::fixture();
    let root = &app.paths.repo_root;
    let manifest = root.join(".claude/skills/dummy/.claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let write_manifest = |body: &str| {
        std::fs::write(
            &manifest,
            json!({"name":"dummy", "commands":{"fixture":{"content":body}}}).to_string(),
        )
        .unwrap();
    };
    write_manifest("fixture version one");
    // Explicit empty user/plugin roots: discovery never consults the actual machine inventory.
    let inventory = scan_claude_plugins(
        &root.join("empty-cache"),
        &root.join("empty-home"),
        Some(root),
    );
    let id = &inventory[0].assets[0].asset_id;
    let selection = json!({"catalog":"plugin", "source":"project", "assetId":id});
    let item: ForgeSourceItem = serde_json::from_value(selection.clone()).unwrap();
    let items = std::slice::from_ref(&item);
    assert_eq!(app.forge_items_digest(items).unwrap()[0].name, "fixture");
    let mut extra_fields = selection;
    extra_fields["content"] = "dummy".into();
    assert!(serde_json::from_value::<ForgeSourceItem>(extra_fields).is_err());

    write_manifest("fixture version two");
    let material = app.forge_items_material(items).unwrap();
    assert!(material.content.contains("fixture version two"));
    assert!(!material.content.contains("fixture version one"));

    let (other, _other_temp) = super::fixture();
    assert!(
        other
            .forge_items_material(items)
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
    std::fs::remove_file(manifest).unwrap();
    assert!(
        app.forge_items_digest(items)
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
    assert!(
        app.forge_items_material(items)
            .unwrap_err()
            .is::<ForgeMaterialUnavailable>()
    );
}

#[test]
fn forge_plugin_package_resolves_one_scoped_selection_and_validates_exclusions() {
    let (app, _temp) = super::fixture();
    let root = app.paths.repo_root.join(".claude/skills/probe");
    std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(root.join("agents")).unwrap();
    std::fs::write(
        root.join(".claude-plugin/plugin.json"),
        r#"{"name":"probe","description":"release pipeline","commands":{"release":{"content":"delegate to auditor"},"skip":{"content":"excluded text"}}}"#,
    )
    .unwrap();
    std::fs::write(root.join("agents/auditor.md"), "verify release evidence").unwrap();
    let plugin = &scan_plugin_root(&root, SkillSource::Project);
    let id = |name: &str| {
        &plugin
            .assets
            .iter()
            .find(|a| a.name == name)
            .unwrap()
            .asset_id
    };
    let selection = serde_json::json!({
        "catalog":"pluginPackage", "source":"project", "pluginId":plugin.plugin_id,
        "excludedAssetIds":[id("skip")]
    });
    let package: ForgeSourceItem = serde_json::from_value(selection.clone()).unwrap();
    assert_eq!(serde_json::to_value(&package).unwrap(), selection);
    let items = std::slice::from_ref(&package);
    let summary = serde_json::to_value(app.forge_items_digest(items).unwrap()).unwrap();
    assert_eq!(summary.as_array().unwrap().len(), 1);
    assert_eq!(summary[0]["kind"], "pluginPackage");
    assert_eq!(summary[0]["name"], "probe");
    assert_eq!(summary[0]["assetCount"], 2);
    assert!(!summary.to_string().contains("delegate"));
    let text = app.forge_items_material(items).unwrap().content;
    assert!(text.contains("release pipeline") && text.contains("delegate to auditor"));
    assert!(text.contains("verify release evidence"));
    assert!(!text.contains("skip") && !text.contains("excluded text"));

    let invalid = |items: &[ForgeSourceItem]| {
        assert!(
            app.forge_items_digest(items)
                .unwrap_err()
                .is::<ForgeMaterialUnavailable>()
        );
        assert!(
            app.forge_items_material(items)
                .unwrap_err()
                .is::<ForgeMaterialUnavailable>()
        );
    };
    for name in ["release", "skip"] {
        let asset = serde_json::from_value(serde_json::json!({
            "catalog":"plugin", "source":"project", "assetId":id(name)
        }))
        .unwrap();
        invalid(&[asset, package.clone()]);
    }
    invalid(&[package.clone(), package.clone()]);
    for (key, value) in [
        ("source", serde_json::json!("global")),
        ("source", serde_json::json!("built-in")),
        ("pluginId", serde_json::json!("stale")),
        ("excludedAssetIds", serde_json::json!(["unknown"])),
        (
            "excludedAssetIds",
            serde_json::json!([id("skip"), id("skip")]),
        ),
        (
            "excludedAssetIds",
            serde_json::json!([id("skip"), id("release"), id("auditor")]),
        ),
    ] {
        let mut wrong = selection.clone();
        wrong[key] = value;
        invalid(&[serde_json::from_value(wrong).unwrap()]);
    }
    for key in ["assetId", "path", "content"] {
        let mut forged = selection.clone();
        forged[key] = "untrusted".into();
        assert!(serde_json::from_value::<ForgeSourceItem>(forged).is_err());
    }
}

#[test]
fn forge_plugin_package_rejects_incomplete_directories_and_oversize_definitions() {
    let (app, _temp) = super::fixture();
    let root = app.paths.repo_root.join(".claude/skills/pipeline");
    std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    let manifest = root.join(".claude-plugin/plugin.json");
    let commands = (0..=gold_band::skill::SKILL_BUNDLE_MAX_FILES)
        .map(|i| (format!("step-{i}"), serde_json::json!({"content":"ok"})))
        .collect::<serde_json::Map<_, _>>();
    std::fs::write(
        &manifest,
        serde_json::json!({"commands":commands}).to_string(),
    )
    .unwrap();
    let plugin = &scan_plugin_root(&root, SkillSource::Project);
    let items = [serde_json::from_value(serde_json::json!({
        "catalog":"pluginPackage", "source":"project", "pluginId":plugin.plugin_id,
        "excludedAssetIds":[]
    }))
    .unwrap()];
    assert_eq!(
        app.forge_items_digest(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    assert_eq!(
        app.forge_items_material(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );

    std::fs::write(&manifest, "{}").unwrap();
    std::fs::create_dir_all(root.join("commands")).unwrap();
    let bytes = vec![b'x'; gold_band::skill::SKILL_BUNDLE_MAX_FILE_BYTES as usize];
    for i in 0..=gold_band::skill::SKILL_BUNDLE_MAX_BUNDLE_BYTES / bytes.len() as u64 {
        std::fs::write(root.join(format!("commands/step-{i}.md")), &bytes).unwrap();
    }
    assert_eq!(
        app.forge_items_material(&items).unwrap_err().to_string(),
        "plugin.package-limit"
    );
    // A valid number of extremely long names still cannot fit an honest inline directory.
    let commands = (0..200)
        .map(|i| {
            let name = format!("{i}-{}", "x".repeat(100));
            (name, serde_json::json!({"content":"ok"}))
        })
        .collect::<serde_json::Map<_, _>>();
    std::fs::write(
        &manifest,
        serde_json::json!({"commands":commands}).to_string(),
    )
    .unwrap();
    assert!(
        app.forge_items_material(&items)
            .unwrap_err()
            .is::<ForgePackageLimit>()
    );
}

#[test]
fn forge_plugin_package_conversation_snapshots_only_selected_definitions() {
    let (app, _temp) = super::fixture();
    let root = app.paths.repo_root.join(".claude/skills/pipeline");
    std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    let manifest = root.join(".claude-plugin/plugin.json");
    let large = format!("{}end of selected definition", "证据".repeat(20_000));
    std::fs::write(
        &manifest,
        json!({"name":"pipeline", "commands":{
            "review":{"content":large}, "skip":{"content":"unselected body"}
        }})
        .to_string(),
    )
    .unwrap();
    let plugin = scan_plugin_root(&root, SkillSource::Project);
    let mut command = super::direct_command();
    command.forge_source_items = Some(
        serde_json::from_value(json!([{
            "catalog":"pluginPackage", "source":"project", "pluginId":plugin.plugin_id,
            "excludedAssetIds":[plugin.assets[1].asset_id]
        }]))
        .unwrap(),
    );
    let prepared = app.prepare_conversation_task(&command).unwrap();
    let task_id = prepared.task_id();
    let sections: Vec<gold_band::provider::PromptHiddenSection> =
        gold_band::storage::read_json(&app.paths.first_prompt_hidden_sections_file(task_id))
            .unwrap();
    let text = &sections[0].content;
    assert!(text.chars().count() <= 16_000 && text.contains("截断"));
    assert!(!text.contains("end of selected definition") && !text.contains(root.as_str()));
    assert!(
        !app.paths
            .task_dir(task_id)
            .join("authoring/inputs")
            .exists()
    );
    let index = camino::Utf8PathBuf::from(
        text.lines()
            .find_map(|l| l.strip_prefix("index: "))
            .unwrap(),
    );
    assert!(index.starts_with(app.paths.task_dir(task_id)));
    std::fs::remove_file(manifest).unwrap();
    let directory = std::fs::read_to_string(&index).unwrap();
    assert!(directory.contains("review") && !directory.contains("skip"));
    let mut parts = Vec::new();
    for entry in std::fs::read_dir(index.parent().unwrap()).unwrap() {
        let path = entry.unwrap().path();
        if path == index.as_std_path() {
            continue;
        }
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.len() <= 16 * 1024);
        assert!(path.metadata().unwrap().permissions().readonly());
        assert!(!body.contains("unselected body") && !body.contains(root.as_str()));
        assert!(directory.contains(path.file_name().unwrap().to_str().unwrap()));
        parts.push((path, body));
    }
    assert!(parts.len() > 1);
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    let all: String = parts.into_iter().map(|(_, body)| body).collect();
    assert!(all.contains(&large));
    drop(prepared);
    assert!(!index.exists(), "unaccepted task snapshots must roll back");
}
