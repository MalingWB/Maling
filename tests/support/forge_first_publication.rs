use super::*;
use std::os::windows::fs::OpenOptionsExt;

fn proposal() -> ForgeSpec {
    let mut proposal = spec();
    let stage = &mut proposal.workflows[0].stages[0];
    stage.role = StageRole::Custom {
        profile_name: "Author".into(),
    };
    stage.role_definition = Some("Write the local report".into());
    proposal
}

// A real Windows sharing violation: both compile and reopen may read the archive,
// but the final atomic rename cannot replace it while this reader holds the file.
fn interrupted(proposal: ForgeSpec) -> (TempDir, String, String, String) {
    let (app, home) = fixture();
    let task = task(&app);
    let draft = app.save_forge_spec(&task, &proposal).unwrap();
    let archive = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task));
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(archive)
        .unwrap();
    let error = app.forge_compile(&draft, Some(&task), 1).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<ForgeError>(),
            Some(ForgeError::InvalidSpec { .. })
        ),
        "{error:#}"
    );
    assert_eq!(json!(app.forge_spec(&task).unwrap().unwrap()), json!(draft));
    let installed = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|t| t.name == "First")
        .unwrap();
    let role = installed.workflow.nodes[0].profile().unwrap().to_owned();
    assert_eq!(
        app.profile_show(&role).unwrap().content,
        "Write the local report"
    );
    drop(reader);
    (home, task, installed.id, role)
}

#[test]
fn reopened_first_publish_checkpoints_the_exact_installed_template_and_role() {
    let (home, task, id, role) = interrupted(proposal());
    let app = app_over(home.path());
    let draft = app.forge_spec(&task).unwrap().unwrap();
    let before = json!(template_of(&app, &id));
    let profiles = app.profiles().unwrap().profiles.len();
    let saved = expect_saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(saved.template_ids, [id.clone()]);
    assert_eq!(app.forge_template_targets(&task).unwrap(), [id.clone()]);
    let saved = saved.spec.unwrap();
    assert_eq!(saved.revision, draft.revision + 1);
    assert_eq!(
        saved.workflows[0].stages[0].profile_id.as_deref(),
        Some(role.as_str())
    );
    assert_eq!(
        json!(template_of(&app, &id)),
        before,
        "checkpoint replay must not republish"
    );
    assert_eq!(app.profiles().unwrap().profiles.len(), profiles);
}

#[test]
fn reopen_uses_the_actual_archived_input_to_finish_a_submitted_rename() {
    let (app, home) = fixture();
    let task = task(&app);
    let archived = app.save_forge_spec(&task, &proposal()).unwrap();
    let mut submitted = archived.clone();
    submitted.name = Some("Second".into());
    let path = gold_band::forge::archive::spec_archive_path(&app.paths.task_dir(&task));
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .unwrap();
    assert!(app.forge_compile(&submitted, Some(&task), 1).is_err());
    let before = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|t| t.name == "Second")
        .unwrap();
    drop(reader);
    drop(app);
    let app = app_over(home.path());
    let reopened = app.forge_spec(&task).unwrap().unwrap();
    assert_eq!(reopened.name.as_deref(), Some("First"));
    let mut different = reopened.clone();
    different.intent = "different request".into();
    assert!(app.forge_compile(&different, Some(&task), 1).is_err());
    let saved = expect_saved(app.forge_compile(&reopened, Some(&task), 1));
    assert_eq!(saved.template_ids, [before.id.clone()]);
    assert_eq!(saved.spec.unwrap().name.as_deref(), Some("Second"));
    assert_eq!(json!(template_of(&app, &before.id)), json!(before));
}

#[test]
fn recovery_does_not_revalidate_or_republish_a_deleted_completed_prefix() {
    use std::sync::{Arc, Mutex};
    let (app, home) = fixture();
    let task = task(&app);
    let mut batch = proposal();
    batch.name = None;
    for (name, id) in [("Second", "s2"), ("Third", "s3")] {
        let mut sibling = spec().workflows.remove(0);
        sibling.name = name.into();
        sibling.stages[0].id = Some(id.into());
        batch.workflows.push(sibling);
    }
    let draft = app.save_forge_spec(&task, &batch).unwrap();
    let rev = draft.revision;
    let dir = app.paths.task_dir(&task);
    let reader = Arc::new(Mutex::new(None));
    let keep_reader = Arc::clone(&reader);
    // The public diagnostics source is consulted synchronously during authoring.
    // Wait for the canonical checkpoint, not for an elapsed time or call count.
    let app = app.with_provider_diagnostics_source(Arc::new(move || {
        let mut hold = keep_reader.lock().unwrap();
        if hold.is_none()
            && gold_band::forge::archive::load_spec_archive(&dir)?
                .is_some_and(|s| s.revision == rev + 1)
        {
            *hold = Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(gold_band::forge::archive::spec_archive_path(&dir))?,
            );
        }
        Ok(Default::default())
    }));
    assert!(app.forge_compile(&draft, Some(&task), 1).is_err());
    assert!(reader.lock().unwrap().take().is_some());
    let ids = app.forge_template_targets(&task).unwrap();
    assert_eq!(ids.len(), 1);
    let second = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|t| t.name == "Second")
        .unwrap();
    app.delete_workflow_template(&ids[0]).unwrap();
    drop(app);
    let app = app_over(home.path());
    let reopened = app.forge_spec(&task).unwrap().unwrap();
    let saved = expect_saved(app.forge_compile(&reopened, Some(&task), 1));
    assert_eq!(saved.template_ids[..2], [ids[0].clone(), second.id.clone()]);
    assert_eq!(json!(template_of(&app, &second.id)), json!(second));
    assert_eq!(template_of(&app, &saved.template_ids[2]).name, "Third");
    assert!(
        app.workflow_templates()
            .unwrap()
            .templates
            .iter()
            .all(|t| t.name != "First")
    );
}

#[test]
fn recovery_finishes_the_untouched_batch_suffix() {
    let mut batch = proposal();
    batch.name = None;
    let mut sibling = spec().workflows.remove(0);
    sibling.name = "Second".into();
    sibling.stages[0].id = Some("s2".into());
    batch.workflows.push(sibling);
    let (home, task, id, role) = interrupted(batch);
    let app = app_over(home.path());
    let draft = app.forge_spec(&task).unwrap().unwrap();
    let saved = expect_saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(saved.template_ids.len(), 2);
    assert_eq!(saved.template_ids[0], id);
    assert_eq!(template_of(&app, &saved.template_ids[1]).name, "Second");
    let saved = saved.spec.unwrap();
    assert_eq!(saved.revision, draft.revision + 2);
    assert_eq!(
        saved.workflows[0].stages[0].profile_id.as_deref(),
        Some(role.as_str())
    );
}

#[test]
fn retry_after_template_library_write_failure_reuses_the_already_written_role() {
    let (app, home) = fixture();
    let task = task(&app);
    let draft = app.save_forge_spec(&task, &proposal()).unwrap();
    let before = app.workflow_templates().unwrap().templates.len();
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(app.paths.workflow_templates_file())
        .unwrap();
    assert!(app.forge_compile(&draft, Some(&task), 1).is_err());
    assert_eq!(app.workflow_templates().unwrap().templates.len(), before);
    let role = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.forged)
        .unwrap();
    drop(reader);
    drop(app);
    let app = app_over(home.path());
    let saved = expect_saved(app.forge_compile(&draft, Some(&task), 1));
    assert_eq!(
        template_of(&app, &saved.template_ids[0]).workflow.nodes[0].profile(),
        Some(role.id.as_str())
    );
    assert_eq!(
        app.profiles()
            .unwrap()
            .profiles
            .iter()
            .filter(|p| p.forged)
            .count(),
        1
    );
}

#[test]
fn retry_cannot_resurrect_a_deleted_orphan_after_the_library_refused_publication() {
    let (app, home) = fixture();
    let task = task(&app);
    let draft = app.save_forge_spec(&task, &proposal()).unwrap();
    app.workflow_templates().unwrap();
    let guard = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(app.paths.workflow_templates_file())
        .unwrap();
    assert!(app.forge_compile(&draft, Some(&task), 1).is_err());
    drop(guard);
    let role = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.forged)
        .unwrap();
    app.delete_profile(&role.id, false).unwrap();
    drop(app);
    let app = app_over(home.path());
    let rejected = app.forge_compile(&draft, Some(&task), 1).unwrap_err();
    assert!(
        matches!(
            rejected.downcast_ref::<ForgeError>(),
            Some(ForgeError::RoleRevisionConflict { .. })
        ),
        "{rejected:#}"
    );
    assert!(app.profile_show(&role.id).is_err());
    assert!(
        app.workflow_templates()
            .unwrap()
            .templates
            .iter()
            .all(|t| t.name != "First")
    );
    let copy =
        expect_saved(app.forge_compile_as_copy(&draft, &task, &draft.workflows[0].id, "Fresh", 1));
    assert_ne!(
        template_of(&app, &copy.template_ids[0]).workflow.nodes[0].profile(),
        Some(role.id.as_str())
    );
}

#[test]
fn ambiguous_missing_install_is_never_resurrected_but_explicit_save_as_can_exit() {
    let (home, task, original, old_role) = interrupted(proposal());
    let app = app_over(home.path());
    app.delete_workflow_template(&original).unwrap();
    let draft = app.forge_spec(&task).unwrap().unwrap();
    let workflow = &draft.workflows[0].id;
    // Missing after admission is indistinguishable from a crash just before install.
    for result in [
        app.forge_compile(&draft, Some(&task), 1),
        app.forge_compile_as_copy(&draft, &task, workflow, "First", 1),
    ] {
        assert!(matches!(
            result.unwrap_err().downcast_ref::<ForgeError>(),
            Some(ForgeError::TargetUnavailable { .. })
        ));
    }
    let saved =
        expect_saved(app.forge_compile_as_copy(&draft, &task, workflow, "Recovered copy", 1));
    let copy = template_of(&app, &saved.template_ids[0]);
    assert_ne!(copy.id, original);
    assert_eq!(copy.name, "Recovered copy");
    assert_ne!(copy.workflow.nodes[0].profile(), Some(old_role.as_str()));
    assert!(
        app.workflow_templates()
            .unwrap()
            .templates
            .iter()
            .all(|t| t.id != original && t.name != "First")
    );
    let mut editable = saved.spec.unwrap();
    editable.intent = "Editable again".into();
    let updated = app.save_forge_spec(&task, &editable).unwrap();
    assert_eq!(
        expect_saved(app.forge_compile(&updated, Some(&task), 1)).template_ids,
        [copy.id]
    );
}

#[test]
fn title_write_failure_is_after_the_publication_checkpoint() {
    let (app, home) = fixture();
    let task = task(&app);
    let draft = app.save_forge_spec(&task, &proposal()).unwrap();
    let metadata_path = app.paths.task_file(&task);
    let mut metadata = app.task_show(&task).unwrap();
    metadata.forge_naming = Some(gold_band::runtime::ForgeNaming::Automatic { fallback: None });
    metadata.title = Some("Previous".into());
    gold_band::storage::write_json(&metadata_path, &metadata).unwrap();
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(metadata_path)
        .unwrap();
    let error = app.forge_compile(&draft, Some(&task), 1).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<ForgeError>(),
            Some(ForgeError::TitleSyncPending)
        ),
        "{error:#}"
    );
    let current = app.forge_spec(&task).unwrap().unwrap();
    assert_eq!(current.revision, draft.revision + 1);
    let targets = app.forge_template_targets(&task).unwrap();
    assert_eq!(targets.len(), 1);
    drop(reader);
    drop(app);
    let app = app_over(home.path());
    let saved = expect_saved(app.forge_compile(&current, Some(&task), 1));
    assert_eq!(saved.template_ids, targets);
    assert_eq!((saved.created_count, saved.updated_count), (0, 1));
    assert_eq!(
        app.task_show(&task).unwrap().title.as_deref(),
        Some("First")
    );
}

#[test]
fn interrupted_publication_does_not_adopt_an_edited_role_template_or_replacement() {
    for mutation in ["role", "template", "replacement"] {
        let (home, task, id, role) = interrupted(proposal());
        let app = app_over(home.path());
        let draft = app.forge_spec(&task).unwrap().unwrap();
        let installed = template_of(&app, &id);
        let watched = match mutation {
            "role" => {
                let entry = app.profile_show(&role).unwrap();
                app.update_profile(
                    &role,
                    gold_band::app::ProfileInput {
                        name: entry.name,
                        content: "Externally revised".into(),
                        summary: entry.summary,
                        dynamic_template: entry.dynamic_template,
                    },
                )
                .unwrap();
                id
            }
            "template" => {
                app.update_workflow_template_with_name(
                    &id,
                    Some("Externally renamed"),
                    installed.workflow,
                    installed.model_bindings,
                )
                .unwrap();
                id
            }
            _ => {
                app.delete_workflow_template(&id).unwrap();
                expect_saved(app.forge_compile(&spec(), None, 1))
                    .template_ids
                    .remove(0)
            }
        };
        let before = json!(template_of(&app, &watched));
        let error = app.forge_compile(&draft, Some(&task), 1).unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<ForgeError>(),
                Some(
                    ForgeError::TargetUnavailable { .. } | ForgeError::RoleRevisionConflict { .. }
                )
            ),
            "{mutation}: {error:#}"
        );
        assert_eq!(json!(template_of(&app, &watched)), before);
        assert_eq!(json!(app.forge_spec(&task).unwrap().unwrap()), json!(draft));
        assert!(app.forge_template_targets(&task).unwrap().is_empty());
        let copy = expect_saved(app.forge_compile_as_copy(
            &draft,
            &task,
            &draft.workflows[0].id,
            "Independent",
            1,
        ));
        let copy = template_of(&app, &copy.template_ids[0]);
        assert_ne!(copy.id, watched);
        assert_ne!(copy.workflow.nodes[0].profile(), Some(role.as_str()));
        assert_eq!(json!(template_of(&app, &watched)), before);
        if mutation == "role" {
            assert_eq!(
                app.profile_show(&role).unwrap().content,
                "Externally revised"
            );
        }
    }
}
