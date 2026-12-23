//! Local authority is intentionally process-local. No template, task file, model
//! response or serialized IPC grant is itself executable authority.
mod launch;
mod pipes;
mod projection;
mod transport;
#[cfg(unix)]
mod unix_script;

pub(crate) use projection::{bind_dynamic, bind_trial, resolve_projection};

use super::{
    DependencyError as E, DependencyKind as Kind, DependencyUsage, WorkflowDependency, resources,
};
use crate::{
    app::{App, WorkflowTemplateStore},
    config::ManagedAgentId,
    dsl::{NodeDsl, WorkerNode, WorkflowDsl, validate_workflow},
    workflow_model_binding::validate_and_inject,
};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock, Weak},
    time::SystemTime,
};
use uuid::Uuid;

const MAX_GRANTS: usize = 256;
const MAX_INPUT_BYTES: usize = 16 * 1024;

/// These entries prove delivery of verified content, never a tool invocation.
pub fn is_material(dep: &WorkflowDependency) -> bool {
    dep.digest.is_some()
        && matches!(
            dep.kind,
            Kind::Document | Kind::Template | Kind::Skill | Kind::Agent | Kind::Command
        )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependencyTarget {
    pub template_id: String,
    pub updated_at: String,
    pub worker_id: String,
    pub dependency_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DependencyGrant {
    Cli {
        args: Vec<String>,
    },
    Script {
        args: Vec<String>,
    },
    Mcp {
        server_id: String,
        tool: String,
        arguments: Map<String, Value>,
    },
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Scope {
    project: String,
    template: String,
    worker: String,
    dependency: String,
}

impl DependencyTarget {
    fn template_revision(&self) -> (&str, &str) {
        (&self.template_id, &self.updated_at)
    }

    fn scope(&self, app: &App) -> Scope {
        Scope {
            project: app.paths.project_id.clone(),
            template: self.template_id.clone(),
            worker: self.worker_id.clone(),
            dependency: self.dependency_id.clone(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Binding {
    target: DependencyTarget,
    workspace: Utf8PathBuf,
    template: blake3::Hash,
    workflow: blake3::Hash,
    worker: blake3::Hash,
    agent: (ManagedAgentId, blake3::Hash),
    dependency: WorkflowDependency,
}

struct Authority {
    id: String,
    // Template libraries can be shared by several projects, but an absent
    // revision in another user home says nothing about this grant.
    library: Utf8PathBuf,
    binding: Binding,
    grant: DependencyGrant,
    launch: launch::Pin,
    store_stamp: Mutex<StoreStamp>,
}

/// A weak ticket makes concurrent confirmation latest-only and lets revoke
/// invalidate a still-open native dialog without retaining the dialog payload.
#[derive(Default)]
struct Slot {
    pending: Weak<()>,
    active: Option<Arc<Authority>>,
}
static GRANTS: LazyLock<Mutex<BTreeMap<Scope, Slot>>> = LazyLock::new(Default::default);

/// Not deserializable: the native host retains this exact object while it asks
/// for confirmation. It must not reconstruct a selection from dialog text.
pub struct PreparedDependencyGrant {
    scope: Scope,
    ticket: Arc<()>,
    description: String,
    authority: Authority,
}

impl PreparedDependencyGrant {
    pub fn description(&self) -> &str {
        &self.description
    }
}

fn digest(value: &impl Serialize) -> Result<blake3::Hash> {
    let mut hash = blake3::Hasher::new();
    serde_json::to_writer(&mut hash, value).map_err(|_| E::Invalid)?;
    Ok(hash.finalize())
}

// Background Apps keep a runtime snapshot. An Agent removed or replaced in
// settings must not remain authorized merely because the old snapshot exists.
fn agent_binding(
    app: &App,
    worker: &WorkerNode,
    settings: &crate::config::SettingsConfig,
) -> Result<(ManagedAgentId, blake3::Hash)> {
    let id: ManagedAgentId = worker
        .provider
        .as_deref()
        .ok_or(E::Unavailable)?
        .parse()
        .map_err(|_| E::Unavailable)?;
    let hash = agent_digest(app, &id, settings)?;
    Ok((id, hash))
}

fn agent_digest(
    app: &App,
    id: &ManagedAgentId,
    settings: &crate::config::SettingsConfig,
) -> Result<blake3::Hash> {
    let current = digest(app.config.agents.get(id).ok_or(E::Unavailable)?)?;
    if let Some(agents) = &settings.agents {
        let mut saved = agents.get(id).ok_or(E::Unavailable)?.clone();
        saved.adapter.apply_catalog_launch(id);
        ensure!(digest(&saved)? == current, E::Changed);
    } else {
        // With no saved Agent map a fresh App has only the runtime defaults.
        // Do not let a background snapshot supply a removed customization.
        let defaults = crate::config::RuntimeConfig::default();
        let default = defaults.agents.get(id).ok_or(E::Unavailable)?;
        ensure!(digest(default)? == current, E::Unavailable);
    }
    Ok(current)
}

#[cfg(test)]
#[test]
fn preflight_reloads_the_template_once_after_a_library_change() {
    let reads = std::cell::Cell::new(0);
    let expected = blake3::hash(b"current template");
    let load = || {
        reads.set(reads.get() + 1);
        Ok(expected)
    };
    let mut batch = TemplateInspection::default();
    for _ in 0..super::MAX_DEPENDENCIES_PER_WORKER {
        batch.verify_saved("template-a", expected, load).unwrap();
    }
    assert_eq!(reads.get(), 1);
    assert!(
        batch
            .verify_saved("template-a", blake3::hash(b"old"), load)
            .is_err()
    );
    assert!(batch.verify_saved("template-b", expected, load).is_err());
    let mut next = TemplateInspection::default();
    next.verify_saved("template-a", expected, load).unwrap();
    assert_eq!(reads.get(), 2);
}

// This stamp avoids reloading the template library during a preflight pass.
// It is not proof of identity: dispatch always checks the saved digest as well.
#[derive(Clone, Copy, PartialEq, Eq)]
struct StoreStamp(SystemTime, u64);

// A preflight inspects one immutable executable graph. All its granted workers
// must refer to the same saved template, even if a concurrent library write
// invalidated every grant's stamp. Do not open workflows.json per dependency.
#[derive(Default)]
struct TemplateInspection {
    stamp: Option<StoreStamp>,
    saved: Option<(String, blake3::Hash)>,
}

impl TemplateInspection {
    fn verify(&mut self, app: &App, active: &Authority) -> Result<()> {
        let current = match self.stamp {
            Some(value) => value,
            None => *self.stamp.insert(stamp(app)?),
        };
        if *active.store_stamp.lock() != current {
            let binding = &active.binding;
            self.verify_saved(&binding.target.template_id, binding.template, || {
                digest(&saved_template(template_store(app)?, &binding.target)?)
            })?;
            *active.store_stamp.lock() = current;
        }
        Ok(())
    }

    fn verify_saved(
        &mut self,
        id: &str,
        expected: blake3::Hash,
        read: impl FnOnce() -> Result<blake3::Hash>,
    ) -> Result<()> {
        if self.saved.is_none() {
            self.saved = Some((id.to_owned(), read()?));
        }
        ensure!(
            self.saved
                .as_ref()
                .is_some_and(|(key, hash)| key == id && *hash == expected),
            E::Changed
        );
        Ok(())
    }
}
fn stamp(app: &App) -> Result<StoreStamp> {
    let file =
        std::fs::metadata(app.paths.workflow_templates_file()).map_err(|_| E::Unavailable)?;
    Ok(StoreStamp(
        file.modified().map_err(|_| E::Unavailable)?,
        file.len(),
    ))
}

fn template_store(app: &App) -> Result<WorkflowTemplateStore> {
    // read_json acquires the configuration lock for the authoritative file.
    // A read-only lookup needs neither migration nor a second file-revision read.
    crate::storage::read_json(&app.paths.workflow_templates_file())
        .map_err(|_| E::Unavailable.into())
}

fn template_by_id(
    store: WorkflowTemplateStore,
    template_id: &str,
) -> Result<crate::app::WorkflowTemplate> {
    let mut matched = store.templates.into_iter().filter(|t| t.id == template_id);
    let template = matched.next().ok_or(E::Unavailable)?;
    ensure!(matched.next().is_none(), E::Invalid);
    Ok(template)
}

fn saved_template(
    store: WorkflowTemplateStore,
    target: &DependencyTarget,
) -> Result<crate::app::WorkflowTemplate> {
    let template = template_by_id(store, &target.template_id)?;
    ensure!(template.updated_at == target.updated_at, E::Changed);
    Ok(template)
}

// Snapshot candidates BEFORE reading the library, so a concurrent confirmation
// cannot be evicted by an older read. Only the grant's own library can prove
// its revision gone. Never evict merely because a program or Agent is offline.
fn prepare_store(
    app: &App,
    scope: &Scope,
    library: &Utf8Path,
) -> Result<(WorkflowTemplateStore, BTreeSet<String>)> {
    let candidates: Vec<_> = {
        let grants = GRANTS.lock();
        if grants.len() < MAX_GRANTS || grants.contains_key(scope) {
            Vec::new()
        } else {
            grants
                .values()
                .filter_map(|slot| slot.active.as_ref())
                .filter(|active| active.library == library)
                .cloned()
                .collect()
        }
    };
    let store = template_store(app)?;
    let mut missing: BTreeSet<_> = candidates
        .iter()
        .map(|a| a.binding.target.template_revision())
        .collect();
    if !missing.is_empty() {
        for template in &store.templates {
            missing.remove(&(template.id.as_str(), template.updated_at.as_str()));
        }
    }
    let expired = candidates
        .iter()
        .filter(|a| missing.contains(&a.binding.target.template_revision()))
        .map(|a| a.id.clone())
        .collect();
    Ok((store, expired))
}

fn resolve_binding(
    app: &App,
    target: &DependencyTarget,
    store: WorkflowTemplateStore,
) -> Result<(Binding, Value)> {
    let template = saved_template(store, target)?;
    let workflow = validate_and_inject(
        &template.workflow,
        &template.model_bindings,
        &app.config.agents,
        &app.provider_diagnostics(),
    )
    .map_err(|_| E::Unavailable)?;
    let workflow = validate_workflow(workflow).map_err(|_| E::Invalid)?;
    let Some(NodeDsl::Worker(worker)) = workflow.get_node(&target.worker_id) else {
        return Err(E::Unavailable.into());
    };
    let dep = worker
        .dependencies
        .iter()
        .find(|dep| dep.id == target.dependency_id)
        .ok_or(E::Unavailable)?;
    ensure!(dep.usage == DependencyUsage::Required, E::Unsupported);
    let workspace = launch::canonical(app.paths.project_root())?;
    let description = json!({
        "template": template.name, "templateId":template.id, "worker": worker.id,
        "agent":worker.provider, "dependency":dep.name, "kind":dep.kind,
        "digest":dep.digest, "purpose":dep.purpose, "workspace":workspace,
        "managedWorktrees":true,
    });
    Ok((
        Binding {
            target: target.clone(),
            workspace,
            template: digest(&template)?,
            workflow: digest(&workflow.raw)?,
            worker: digest(worker)?,
            agent: agent_binding(
                app,
                worker,
                &app.load_settings().map_err(|_| E::Unavailable)?,
            )?,
            dependency: dep.clone(),
        },
        description,
    ))
}

impl App {
    pub fn prepare_dependency_grant(
        &self,
        target: &DependencyTarget,
        grant: DependencyGrant,
        picked: Option<&Utf8Path>,
    ) -> Result<PreparedDependencyGrant> {
        ensure!(
            serde_json::to_vec(&grant).map_err(|_| E::Invalid)?.len() <= MAX_INPUT_BYTES,
            E::Limit
        );
        let store_stamp = stamp(self)?;
        let scope = target.scope(self);
        let library = launch::canonical(&self.paths.workflow_templates_file())?;
        let (store, expired) = prepare_store(self, &scope, &library)?;
        let (binding, mut description) = resolve_binding(self, target, store)?;
        let pin =
            launch::Pin::prepare(self, &binding.dependency, &grant, picked, &mut description)?;
        description["grant"] = json!(grant);
        let ticket = Arc::new(());
        {
            let mut grants = GRANTS.lock();
            // Keep open dialogs and in-flight batches. Compare grant IDs, not
            // scopes: the same scope may already have been re-authorized.
            grants.retain(|_, slot| {
                slot.pending.strong_count() > 0
                    || slot.active.as_ref().is_some_and(|active| {
                        !expired.contains(&active.id) || Arc::strong_count(active) > 1
                    })
            });
            ensure!(
                grants.len() < MAX_GRANTS || grants.contains_key(&scope),
                E::Limit
            );
            grants.entry(scope.clone()).or_default().pending = Arc::downgrade(&ticket);
        }
        Ok(PreparedDependencyGrant {
            scope,
            ticket,
            description: description.to_string(),
            authority: Authority {
                id: Uuid::new_v4().to_string(),
                library,
                binding,
                grant,
                launch: pin,
                store_stamp: Mutex::new(store_stamp),
            },
        })
    }

    pub fn confirm_dependency_grant(&self, prepared: PreparedDependencyGrant) -> Result<()> {
        let PreparedDependencyGrant {
            scope,
            ticket,
            authority,
            ..
        } = prepared;
        ensure!(scope.project == self.paths.project_id, E::Unauthorized);
        ensure!(
            authority.library == launch::canonical(&self.paths.workflow_templates_file())?,
            E::Changed
        );
        let (binding, _) = resolve_binding(self, &authority.binding.target, template_store(self)?)?;
        ensure!(authority.binding == binding, E::Changed);
        let _verified = authority
            .launch
            .verify(self, &binding.dependency, &authority.grant)?;
        let mut grants = GRANTS.lock();
        let slot = grants.get_mut(&scope).ok_or(E::Changed)?;
        ensure!(slot.pending.ptr_eq(&Arc::downgrade(&ticket)), E::Changed);
        slot.active = Some(Arc::new(authority));
        slot.pending = Weak::new();
        Ok(())
    }

    /// Trusted native callers only. The desktop IPC uses prepare/confirm, never
    /// this convenience method or a caller-supplied executable string.
    pub fn grant_dependency(
        &self,
        target: &DependencyTarget,
        grant: DependencyGrant,
        picked: Option<&Utf8Path>,
    ) -> Result<()> {
        self.confirm_dependency_grant(self.prepare_dependency_grant(target, grant, picked)?)
    }

    pub fn revoke_dependency(&self, target: &DependencyTarget) -> Result<()> {
        let scope = target.scope(self);
        let mut grants = GRANTS.lock();
        if let Some(active) = grants.get(&scope).and_then(|slot| slot.active.as_ref()) {
            ensure!(active.binding.target == *target, E::Changed);
        }
        grants.remove(&scope);
        Ok(())
    }

    pub fn check_dependency(&self, target: &DependencyTarget) -> Result<()> {
        let (binding, _) = resolve_binding(self, target, template_store(self)?)?;
        if is_material(&binding.dependency) {
            return resources::resolve(&self.paths, &binding.dependency).map(|_| ());
        }
        ensure!(
            matches!(
                binding.dependency.kind,
                Kind::Cli | Kind::Mcp | Kind::Script
            ),
            E::Unsupported
        );
        let active = GRANTS
            .lock()
            .get(&target.scope(self))
            .and_then(|s| s.active.clone())
            .ok_or(E::Unauthorized)?;
        ensure!(active.binding == binding, E::Changed);
        active
            .launch
            .verify(self, &binding.dependency, &active.grant)?;
        Ok(())
    }
}

fn authority(
    app: &App,
    workflow: &WorkflowDsl,
    worker: &WorkerNode,
    dep: &WorkflowDependency,
) -> Result<Arc<Authority>> {
    match_authority(
        app,
        digest(workflow)?,
        worker,
        digest(worker)?,
        dep,
        &mut None,
        &mut TemplateInspection::default(),
    )
}

fn match_authority(
    app: &App,
    workflow_hash: blake3::Hash,
    worker: &WorkerNode,
    worker_hash: blake3::Hash,
    dep: &WorkflowDependency,
    settings: &mut Option<crate::config::SettingsConfig>,
    templates: &mut TemplateInspection,
) -> Result<Arc<Authority>> {
    ensure!(
        dep.usage == DependencyUsage::Required
            && matches!(dep.kind, Kind::Mcp | Kind::Cli | Kind::Script),
        E::Unsupported
    );
    let active = GRANTS
        .lock()
        .iter()
        .find_map(|(scope, slot)| {
            let active = slot.active.as_ref()?;
            (scope.project == app.paths.project_id
                && scope.worker == worker.id
                && scope.dependency == dep.id
                && active.binding.workflow == workflow_hash)
                .then(|| Arc::clone(active))
        })
        .ok_or(E::Unauthorized)?;
    let binding = &active.binding;
    let current_settings = match settings {
        Some(current) => current,
        None => settings.insert(app.load_settings().map_err(|_| E::Unavailable)?),
    };
    ensure!(
        binding.worker == worker_hash
            && binding.dependency == *dep
            && binding.workspace == launch::canonical(app.paths.project_root())?
            && binding.agent == agent_binding(app, worker, current_settings)?,
        E::Changed
    );
    templates.verify(app, &active)?;
    Ok(active)
}

/// The MCP server IDs this host executes on behalf of `worker` right now, taken
/// from the active (already verified) grants rather than from the definition.
/// A definition may *declare* a required MCP, but only a confirmed grant makes
/// the host its caller. The caller withholds exactly these from the agent's
/// ambient MCP list, so every other enabled server stays reachable. The project
/// scope is part of the match: a same-numbered worker in another project must
/// never silence a server here.
pub(crate) fn host_managed_mcp_server_ids(app: &App, worker: &WorkerNode) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for dep in worker
        .dependencies
        .iter()
        .filter(|d| d.usage == DependencyUsage::Required)
    {
        if dep.kind != Kind::Mcp {
            continue;
        }
        let active = GRANTS.lock().iter().find_map(|(scope, slot)| {
            let active = slot.active.as_ref()?;
            (scope.project == app.paths.project_id
                && scope.worker == worker.id
                && scope.dependency == dep.id)
                .then(|| Arc::clone(active))
        });
        // Borrow: the grant also carries an arguments map that this lookup never needs.
        if let Some(DependencyGrant::Mcp { server_id, .. }) = active.as_ref().map(|a| &a.grant) {
            ids.insert(server_id.clone());
        }
    }
    ids
}

// Immutable borrows bound memoization to one inspection pass. Never cache an
// invocation or trust a previous pass as proof that a binary still matches.
#[derive(Default)]
pub(crate) struct Preflight<'a> {
    workflow: Option<(&'a WorkflowDsl, blake3::Hash)>,
    worker: Option<(&'a WorkerNode, blake3::Hash)>,
    templates: TemplateInspection,
    verified: GrantBatch,
}

// One dispatch owns the inspected settings and file pins. No provider retry
// or later attempt inherits their lifetime or the result of a permit check.
#[derive(Default)]
pub(super) struct GrantBatch {
    grants: Vec<(Scope, Arc<Authority>)>,
    #[cfg(unix)]
    materials: BTreeMap<Utf8PathBuf, (String, String)>,
    inspection: launch::Inspection,
    template_stamp: Option<StoreStamp>,
}

impl Authority {
    fn failure(&self, cause: anyhow::Error) -> anyhow::Error {
        let target = &self.binding.target;
        super::execution::failure(&target.worker_id, &target.dependency_id, cause)
    }
}

impl GrantBatch {
    fn record(&mut self, app: &App, active: Arc<Authority>) {
        self.grants.push((active.binding.target.scope(app), active));
    }

    pub(super) fn ensure_current(&self) -> Result<()> {
        if self.grants.is_empty() {
            return Ok(());
        }
        let grants = GRANTS.lock();
        for (scope, checked) in &self.grants {
            let current = grants.get(scope).and_then(|slot| slot.active.as_ref());
            if !current.is_some_and(|active| Arc::ptr_eq(active, checked)) {
                drop(grants);
                return Err(checked.failure(E::Changed.into()));
            }
        }
        Ok(())
    }

    fn authorize(&mut self, app: &App) -> Result<()> {
        let Some((_, first)) = self.grants.first() else {
            return Ok(());
        };
        // A settings write does not replace the in-memory grants. Compare the
        // canonical content revision once, not one settings read per grant.
        let revision = crate::storage::configuration::revision(&app.paths.user_settings_file())
            .map_err(|_| first.failure(E::Unavailable.into()))?;
        if self
            .inspection
            .settings
            .as_ref()
            .is_none_or(|s| s.storage_revision != revision)
        {
            let fresh = app
                .load_settings()
                .map_err(|_| first.failure(E::Unavailable.into()))?;
            for (_, checked) in &self.grants {
                let (id, expected) = &checked.binding.agent;
                let current = agent_digest(app, id, &fresh).map_err(|e| checked.failure(e))?;
                if current != *expected {
                    return Err(checked.failure(E::Changed.into()));
                }
                checked
                    .launch
                    .check_server(&checked.grant, &fresh)
                    .map_err(|e| checked.failure(e))?;
            }
            self.inspection.settings = Some(fresh);
        }
        let current = stamp(app).map_err(|e| first.failure(e))?;
        if self.template_stamp != Some(current) {
            let template = template_store(app)
                .and_then(|store| saved_template(store, &first.binding.target))
                .map_err(|e| first.failure(e))?;
            if digest(&template)? != first.binding.template {
                return Err(first.failure(E::Changed.into()));
            }
            self.template_stamp = Some(current);
        }
        #[cfg(unix)]
        if let Some(path) = self.inspection.changed_program() {
            if let Some((worker, id)) = self.materials.get(path) {
                let error = if path.try_exists().unwrap_or(false) {
                    E::Changed
                } else {
                    E::Unavailable
                };
                return Err(super::execution::failure(worker, id, error.into()));
            }
            let target = self
                .grants
                .iter()
                .find(|(_, active)| {
                    let dep = &active.binding.dependency;
                    active.launch.uses(path)
                        || (dep.kind == Kind::Script
                            && resources::locator(&app.paths, dep).ok().as_deref() == Some(path))
                })
                .map_or(first, |(_, active)| active);
            return Err(target.failure(E::Changed.into()));
        }
        // Last step only: never hold GRANTS during filesystem or config I/O.
        self.ensure_current()
    }
}

fn batch_digest<'a, T: Serialize>(
    cached: &mut Option<(&'a T, blake3::Hash)>,
    value: &'a T,
) -> Result<blake3::Hash> {
    if let Some((old, hash)) = *cached
        && std::ptr::eq(old, value)
    {
        return Ok(hash);
    }
    let hash = digest(value)?;
    *cached = Some((value, hash));
    Ok(hash)
}

impl<'a> Preflight<'a> {
    pub(super) fn pin_material(
        &mut self,
        app: &App,
        _worker: &str,
        dep: &WorkflowDependency,
    ) -> Result<()> {
        self.verified.inspection.track_retained(app, dep)?;
        #[cfg(unix)]
        self.verified.materials.insert(
            resources::locator(&app.paths, dep)?,
            (_worker.to_owned(), dep.id.clone()),
        );
        Ok(())
    }

    pub(crate) fn check_binding(
        &mut self,
        app: &App,
        workflow: &'a WorkflowDsl,
        worker: &'a WorkerNode,
        dep: &WorkflowDependency,
    ) -> Result<()> {
        if is_material(dep) {
            return resources::size(&app.paths, dep).map(|_| ());
        }
        let active = self.binding(app, workflow, worker, dep)?;
        active
            .launch
            .check_presence(app, &active.grant, &self.verified.inspection)
    }

    fn binding(
        &mut self,
        app: &App,
        workflow: &'a WorkflowDsl,
        worker: &'a WorkerNode,
        dep: &WorkflowDependency,
    ) -> Result<Arc<Authority>> {
        match_authority(
            app,
            batch_digest(&mut self.workflow, workflow)?,
            worker,
            batch_digest(&mut self.worker, worker)?,
            dep,
            &mut self.verified.inspection.settings,
            &mut self.templates,
        )
    }

    pub(crate) fn check(
        &mut self,
        app: &App,
        workflow: &'a WorkflowDsl,
        worker: &'a WorkerNode,
        dep: &WorkflowDependency,
    ) -> Result<()> {
        if dep.kind == Kind::Script {
            let active = self.binding(app, workflow, worker, dep)?;
            active
                .launch
                .check_interpreter(&mut self.verified.inspection)?;
            self.verified.inspection.track_retained(app, dep)?;
            self.verified.record(app, active);
            return Ok(());
        }
        self.fingerprint(app, workflow, worker, dep).map(|_| ())
    }

    pub(crate) fn fingerprint(
        &mut self,
        app: &App,
        workflow: &'a WorkflowDsl,
        worker: &'a WorkerNode,
        dep: &WorkflowDependency,
    ) -> Result<String> {
        if dep.usage == DependencyUsage::Optional || is_material(dep) {
            let hash = dep.digest.as_ref().ok_or(E::Unavailable)?;
            resources::resolve(&app.paths, dep)?;
            return Ok(hash.clone());
        }
        let active = self.binding(app, workflow, worker, dep)?;
        active
            .launch
            .verify_with(app, dep, &active.grant, Some(&mut self.verified.inspection))?;
        let id = active.id.clone();
        self.verified.record(app, active);
        Ok(id)
    }

    /// Linearize after all potentially slow content checks, including assets.
    /// A previous grant might have changed while hashing a later program.
    pub(super) fn finish(mut self, app: &App) -> Result<GrantBatch> {
        self.verified.template_stamp = self.templates.stamp;
        self.verified.authorize(app)?;
        Ok(self.verified)
    }
}

pub fn check(
    app: &App,
    workflow: &WorkflowDsl,
    worker: &WorkerNode,
    dep: &WorkflowDependency,
) -> Result<()> {
    Preflight::default()
        .fingerprint(app, workflow, worker, dep)
        .map(|_| ())
}

pub fn fingerprint(
    app: &App,
    workflow: &WorkflowDsl,
    worker: &WorkerNode,
    dep: &WorkflowDependency,
) -> Result<String> {
    if is_material(dep) {
        check(app, workflow, worker, dep)?;
        return dep.digest.clone().ok_or_else(|| E::Unavailable.into());
    }
    Ok(authority(app, workflow, worker, dep)?.id.clone())
}

pub fn invoke(
    app: &App,
    workflow: &WorkflowDsl,
    worker: &WorkerNode,
    dep: &WorkflowDependency,
    cwd: &Utf8Path,
    expected_grant_id: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, String)> {
    GrantBatch::default().invoke(
        app,
        workflow,
        worker,
        dep,
        cwd,
        expected_grant_id,
        cancelled,
    )
}

impl GrantBatch {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn invoke(
        &mut self,
        app: &App,
        workflow: &WorkflowDsl,
        worker: &WorkerNode,
        dep: &WorkflowDependency,
        cwd: &Utf8Path,
        expected_grant_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(String, String)> {
        ensure!(!cancelled(), E::UnknownResult);
        let active = authority(app, workflow, worker, dep)?;
        ensure!(active.id == expected_grant_id, E::Changed);
        // The public single-call entry has no preceding workflow inspection.
        // Subject it to the same late configuration and MCP call permits.
        let standalone = self.grants.is_empty();
        if standalone {
            self.template_stamp = Some(*active.store_stamp.lock());
            self.record(app, Arc::clone(&active));
        }
        let cwd = launch::approved_cwd(app, &active.binding.workspace, cwd)?;
        // Standalone calls establish their pins here. A Unix batch already
        // tracks versions, but must rehash at launch because handles allow writes.
        let inspection = (standalone || cfg!(windows)).then_some(&mut self.inspection);
        let verified = active
            .launch
            .verify_with(app, dep, &active.grant, inspection)?;
        // Re-read after hashing the binary: a concurrent template edit may have
        // happened during verification, including a same-size replacement.
        ensure!(
            digest(&saved_template(
                template_store(app)?,
                &active.binding.target
            )?)? == active.binding.template,
            E::Changed
        );
        let scope = active.binding.target.scope(app);
        let revoked = || {
            GRANTS
                .lock()
                .get(&scope)
                .and_then(|slot| slot.active.as_ref())
                .is_none_or(|current| !Arc::ptr_eq(current, &active))
        };
        ensure!(!revoked(), E::Changed);
        // The whole batch must still be valid at each new side effect. Once a
        // call is in flight, only cancellation or revocation of that call makes
        // its outcome unknown; a sibling change must not discard a known result.
        let result = transport::run(
            verified,
            &active.grant,
            &cwd,
            &|| cancelled() || revoked(),
            &mut || self.authorize(app),
        )?;
        Ok((active.id.clone(), result))
    }
}
