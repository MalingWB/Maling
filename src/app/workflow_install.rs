//! Workflow bundles preserve source role IDs; standalone role installs deliberately do not.
use super::workflow_share::{MissingWorkflowRole, workflow_role_ids, workflow_role_refs};
use super::*;
use crate::storage::configuration;
use std::collections::{BTreeMap, BTreeSet};

/// Crash recovery has the configuration root, not an App or a workspace. Locale affects
/// display metadata only; this lookup uses canonical role identity and never persists names.
pub(crate) fn workflow_bundle_existing_ids(
    root: &camino::Utf8Path,
    required: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>> {
    Ok(profiles::bundle_role_inventory(
        root,
        &required.keys().map(String::as_str).collect(),
        crate::config::DesktopLanguage::ZhCn,
    )?
    .ids)
}

#[derive(Debug)]
pub struct MulticaWorkflowInstall {
    pub template: WorkflowTemplate,
    pub outcome: MulticaInstallOutcome,
    pub roles_created: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("multica.workflow.invalid-role: role={role_id}")]
struct InvalidBundleRole {
    role_id: String,
}

impl App {
    pub fn install_workflow_template_from_multica(
        &self,
        exchange: &MulticaWorkflowExchange,
    ) -> Result<(WorkflowTemplate, MulticaInstallOutcome)> {
        let installed = self.install_workflow_bundle_from_multica(exchange)?;
        Ok((installed.template, installed.outcome))
    }

    pub fn install_workflow_bundle_from_multica(
        &self,
        exchange: &MulticaWorkflowExchange,
    ) -> Result<MulticaWorkflowInstall> {
        self.install_workflow_bundle_authorized(exchange, || Ok(()))
    }

    /// Obtain the caller's authority under the configuration lock, after preparation and
    /// before any writes. Its guard pins the authority until publication is complete.
    pub fn install_workflow_bundle_authorized<G>(
        &self,
        exchange: &MulticaWorkflowExchange,
        authorize: impl FnOnce() -> Result<G>,
    ) -> Result<MulticaWorkflowInstall> {
        exchange.validate_bundle_limits()?;
        let name = exchange.name.trim();
        anyhow::ensure!(!name.is_empty(), "workflow template name cannot be empty");
        let allowed = workflow_role_ids(&exchange.workflow);
        let mut inputs = BTreeMap::new();
        for role in &exchange.roles {
            let id = role.name.as_str();
            anyhow::ensure!(
                configuration::is_bundle_slug(id),
                "multica.workflow.invalid-role-id"
            );
            if !allowed.contains(id) || inputs.contains_key(id) {
                return Err(InvalidBundleRole { role_id: id.into() }.into());
            }
            inputs.insert(id, profiles::bundle_role_input(role)?);
        }

        let root = self.paths.user_gold_band_dir();
        configuration::with_configuration(&root, || {
            configuration::check_workflow_bundle_paths(&root)?;
            let (mut store, needs_initial_save) =
                self.prepare_workflow_template_store_unlocked(true)?;
            // The local template is canonical on replay; the envelope can describe a different graph.
            let existing = store
                .templates
                .iter()
                .find(|t| t.id == exchange.id && !t.is_built_in);
            let (template, outcome) = if let Some(existing) = existing {
                (existing.clone(), MulticaInstallOutcome::ReusedExisting)
            } else {
                validate_unique_workflow_template_name(&store, name, None)?;
                let mut workflow = exchange.workflow.clone();
                workflow.id = next_workflow_id();
                let mut model_bindings = WorkflowModelBindings::default();
                reconcile_authoring_workflow_for_save(
                    &mut workflow,
                    &mut model_bindings,
                    None,
                    None,
                )?;
                let validated = validate_authoring_workflow(workflow)?;
                let id = if exchange.id.trim().is_empty()
                    || store.templates.iter().any(|t| t.id == exchange.id)
                {
                    next_workflow_template_id()
                } else {
                    exchange.id.clone()
                };
                let now = now_rfc3339_like();
                (
                    WorkflowTemplate {
                        id,
                        name: name.into(),
                        is_built_in: false,
                        source: Some(TemplateSource::Imported),
                        optional_entry_stage: None,
                        workflow: validated.raw,
                        model_bindings,
                        created_at: now.clone(),
                        updated_at: now,
                    },
                    MulticaInstallOutcome::Created,
                )
            };
            let required = workflow_role_refs(&template.workflow).collect::<Vec<_>>();
            let ids: BTreeSet<_> = required.iter().map(|(_, id)| *id).collect();
            let profiles::BundleRoleInventory {
                ids: mut present,
                names: mut used_names,
            } = profiles::bundle_role_inventory(&root, &ids, self.config.desktop_language)?;
            let mut additions = BTreeMap::new();
            let mut required_roles = BTreeMap::new();
            for (node, id) in required {
                required_roles
                    .entry(id.to_owned())
                    .or_insert_with(|| node.to_owned());
                if present.contains(id) {
                    continue;
                }
                let input = inputs
                    .remove(id)
                    .filter(|_| !profiles::is_builtin_role_id(id))
                    .ok_or_else(|| MissingWorkflowRole {
                        node_id: node.into(),
                        role_id: id.into(),
                    })?;
                let markdown = profiles::bundle_role_markdown(id, input, &mut used_names)?;
                additions.insert(id.to_owned(), markdown);
                present.insert(id.to_owned());
            }
            let roles_created = additions.len();
            let _authority = authorize()?;
            // First-use initialization / migration is itself a write; do not let an
            // expired request publish even this baseline while preparing its bundle.
            if needs_initial_save {
                self.save_workflow_template_store(&mut store)?;
            }
            if outcome == MulticaInstallOutcome::Created {
                store.templates.push(template.clone());
            }
            if roles_created > 0 {
                configuration::commit_workflow_bundle(
                    &root,
                    additions,
                    required_roles,
                    (outcome == MulticaInstallOutcome::Created).then_some(&store),
                    &store.storage_revision,
                )?;
            } else if outcome == MulticaInstallOutcome::Created {
                self.save_workflow_template_store(&mut store)?;
            }
            Ok(MulticaWorkflowInstall {
                template,
                outcome,
                roles_created,
            })
        })
    }
}
