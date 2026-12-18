//! The host owns both the call and its evidence. Provider output and artifacts
//! are never parsed as receipts. Nothing here runs while editing a definition.
use super::{
    DependencyError, DependencyKind, DependencyUsage, WorkflowDependency, resources, runner,
};
use crate::app::App;
use crate::domain::RunStatus;
use crate::dsl::{NodeDsl, ValidatedWorkflow, WorkerNode, WorkflowDsl};
use crate::provider::{PromptHiddenSection, WorkerInvocation};
use crate::runtime::{BranchWorkspaceOwner, NodeState, RoundState, RunState};
use crate::runtime_error::{RecoveryMode, RuntimeErrorDomain, RuntimeErrorInfo, runtime_error};
use crate::storage::{read_json, write_json};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::sync::OnceLock;

const PROMPT_BYTES: usize = 96 * 1024;
pub const RECEIPT_DIR: &str = "dependency-receipts";
pub const RECEIPT_KEY_FILE: &str = "dependency-receipts.key";
const MAX_RECEIPT_BYTES: u64 = 128 * 1024;
const SECTION: &str = "Workflow dependencies";

#[derive(Serialize)]
struct Delivery {
    #[serde(flatten)]
    dep: WorkflowDependency,
    status: super::DependencyStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<Utf8PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
}

impl Delivery {
    fn refresh_optional(&mut self, app: &App) {
        use super::DependencyStatus;
        if self.dep.usage != DependencyUsage::Optional {
            return;
        }
        if runner::is_material(&self.dep) {
            self.path = resources::resolve(&app.paths, &self.dep).ok();
            self.status = if self.path.is_some() {
                DependencyStatus::Available
            } else {
                DependencyStatus::Unavailable
            };
        } else {
            self.status = if self.dep.kind == DependencyKind::Script {
                DependencyStatus::Unsupported
            } else {
                DependencyStatus::External
            };
        }
    }
}

fn hidden_json<T: Serialize + ?Sized>(value: &T) -> Result<String> {
    // Never let inert metadata or tool output terminate the hidden envelope.
    Ok(serde_json::to_string(value)?.replace('<', "\\u003c"))
}

fn payload(items: &[Delivery]) -> Result<String> {
    let json = hidden_json(items)?;
    ensure!(json.len() <= PROMPT_BYTES, DependencyError::Limit);
    Ok(json)
}

// Only survives provider retries and output repair in the SAME orchestration
// frame. The host never persists stdout or replays it from model text.
#[derive(Default)]
pub(crate) struct Dispatch {
    // Only invocation results are reusable. Optional availability and the
    // rendered prompt are projected anew at every actual provider boundary.
    items: Option<Vec<Delivery>>,
}

impl Dispatch {
    pub(crate) fn attach(
        &mut self,
        app: &App,
        workflow: &ValidatedWorkflow,
        run: &RunState,
        round: &RoundState,
        node: &NodeState,
        invocation: &mut WorkerInvocation,
    ) -> Result<()> {
        let Some(NodeDsl::Worker(worker)) = workflow.get_node(&node.node_id) else {
            return Ok(());
        };
        if worker.dependencies.is_empty() {
            return Ok(());
        }
        let attempt = Attempt {
            app,
            run,
            round,
            node,
        };
        let mut attach = || -> Result<()> {
            ensure!(
                node.resolved_config
                    .get("provider")
                    .and_then(|v| v.as_str())
                    == worker.provider.as_deref(),
                DependencyError::Changed
            );
            attempt.current()?;
            let authority = if required(worker).any(executable) {
                authority(
                    app,
                    &run.task_id,
                    Some(&run.id),
                    run.worktree.as_ref().and_then(|ws| ws.graph_owner.as_ref()),
                    &workflow.raw,
                )?
            } else {
                Cow::Borrowed(&workflow.raw)
            };
            let actor = match &authority {
                Cow::Borrowed(_) => worker,
                Cow::Owned(source) => authorized_worker(source, worker)?,
            };
            let retry = self.items.is_some();
            if !retry {
                resources::protect_feedback(&app.paths, &run.task_id)?;
                self.items = Some(deliver(
                    &attempt,
                    worker,
                    &workflow.raw,
                    &authority,
                    actor,
                    &invocation.workspace_dir,
                )?);
            }
            let items = self.items.as_mut().expect("initialized host delivery");
            let recheck = retry || required(worker).any(executable);
            if recheck {
                for item in items.iter_mut() {
                    item.refresh_optional(app);
                }
            }
            let content = crate::prompts::render(
                crate::prompts::RUNTIME_WORKFLOW_DEPENDENCIES.resolve(app.config.desktop_language),
                serde_json::json!({"dependencies_json":payload(items)?}),
            )?;
            // A later call can outlive an earlier grant. Recheck the entire
            // signed batch before its first disclosure as well as on retries.
            if recheck {
                verify_receipts(app, workflow, run, round, node, Some((&authority, actor)))?;
            }
            attempt.current()?;
            let section = PromptHiddenSection {
                title: SECTION.to_owned(),
                content,
            };
            // Runtime resume/repair prompts normally carry only the resume
            // text. Ensure the same hidden delivery reaches those turns.
            if matches!(
                invocation.user_prompt_render_mode,
                crate::provider::UserPromptRenderMode::RequirementTask
            ) || (matches!(
                invocation.user_prompt_render_mode,
                crate::provider::UserPromptRenderMode::WorkflowResume
            ) && invocation.prompt_envelope
                == crate::dsl::PromptEnvelopeMode::RuntimeManaged)
            {
                invocation.extra_hidden_sections.push(section);
            } else {
                let prompt = invocation.resume_prompt.get_or_insert_with(String::new);
                prompt.push_str("\n\n");
                prompt.push_str(&crate::provider::gold_band_hidden_block(
                    SECTION,
                    &section.content,
                ));
            }
            Ok(())
        };
        attach().map_err(|error| failure(&worker.id, "", error))
    }
}

fn deliver(
    attempt: &Attempt<'_>,
    worker: &WorkerNode,
    workflow: &WorkflowDsl,
    authority: &WorkflowDsl,
    actor: &WorkerNode,
    cwd: &Utf8Path,
) -> Result<Vec<Delivery>> {
    let app = attempt.app;
    let mut items = Vec::new();
    let mut grants = Vec::new();
    let mut batch = runner::Preflight::default();
    // Resolve every item before the FIRST side effect. Carry paths, not asset
    // bodies. An optional capability remains a declaration, never a grant.
    use super::DependencyStatus;
    let has_calls = worker
        .dependencies
        .iter()
        .any(|d| d.usage == DependencyUsage::Required && executable(d));
    for dep in &worker.dependencies {
        let path = if dep.usage == DependencyUsage::Optional {
            None
        } else if runner::is_material(dep) {
            if has_calls {
                batch
                    .pin_material(app, &worker.id, dep)
                    .map_err(|e| failure(&worker.id, &dep.id, e))?;
            }
            let path =
                resources::resolve(&app.paths, dep).map_err(|e| failure(&worker.id, &dep.id, e))?;
            grants.push(dep.digest.clone().ok_or(DependencyError::Unavailable)?);
            Some(path)
        } else if executable(dep) {
            let grant = batch
                .fingerprint(app, authority, actor, dep)
                .map_err(|e| failure(&worker.id, &dep.id, e))?;
            grants.push(grant);
            None
        } else {
            return Err(failure(
                &worker.id,
                &dep.id,
                DependencyError::Unsupported.into(),
            ));
        };
        let mut item = Delivery {
            dep: dep.clone(),
            status: DependencyStatus::Available,
            path,
            // Reserve the result field, including quotes, for every call before
            // executing any of them. A failed batch is never returned.
            result: (dep.usage == DependencyUsage::Required && executable(dep)).then(String::new),
        };
        item.refresh_optional(app);
        items.push(item);
    }
    let mut checked = batch.finish(app)?;
    if !grants.is_empty() {
        let key = signing_key(app, true)?;
        let path = attempt.path()?;
        let mut evidence = Evidence {
            attempt: attempt.identity()?,
            execution_id: attempt
                .node
                .runtime_execution_id
                .clone()
                .ok_or(DependencyError::Unverified)?,
            worker_digest: digest(&(&workflow.id, worker))?,
            receipts: Vec::with_capacity(grants.len()),
            seal: String::new(),
        };
        let mut output_bytes = payload(&items)?.len();
        for (item, grant) in items
            .iter_mut()
            .filter(|item| item.dep.usage == DependencyUsage::Required)
            .zip(grants)
        {
            let dep = &item.dep;
            let invoke = executable(dep);
            evidence.receipts.push(DependencyReceipt {
                dependency_id: dep.id.clone(),
                digest: digest(dep)?,
                grant: grant.clone(),
                call_id: uuid::Uuid::new_v4().to_string(),
                outcome: if invoke {
                    ReceiptOutcome::Pending
                } else {
                    ReceiptOutcome::Delivered
                },
            });
            if !invoke {
                continue;
            }
            checked.ensure_current()?;
            attempt.commit(&path, &key, &mut evidence)?;
            let result = checked.invoke(app, authority, actor, dep, cwd, &grant, &|| {
                attempt.current().is_err()
            });
            let receipt = evidence.receipts.last_mut().expect("reserved call");
            match result {
                Ok((actual, output)) if actual == grant => {
                    receipt.outcome = ReceiptOutcome::Invoked {
                        result_digest: blake3::hash(output.as_bytes()).to_hex().to_string(),
                    };
                    attempt.commit(&path, &key, &mut evidence)?;
                    // Only the contents of the reserved JSON string changed.
                    // Charge its exact escaped bytes, not the entire batch again.
                    output_bytes += hidden_json(&output)?.len() - 2; // exclude both quotes
                    if output_bytes > PROMPT_BYTES {
                        return Err(failure(&worker.id, &dep.id, DependencyError::Limit.into()));
                    }
                    item.result = Some(output);
                }
                other => {
                    let error = other
                        .err()
                        .unwrap_or_else(|| DependencyError::UnknownResult.into());
                    receipt.outcome = match error.downcast_ref::<DependencyError>() {
                        None | Some(DependencyError::UnknownResult) => ReceiptOutcome::Unknown,
                        _ => ReceiptOutcome::Failed,
                    };
                    attempt.commit(&path, &key, &mut evidence)?;
                    return Err(failure(&worker.id, &dep.id, error));
                }
            }
        }
        if evidence
            .receipts
            .last()
            .is_some_and(|receipt| matches!(receipt.outcome, ReceiptOutcome::Delivered))
        {
            attempt.commit(&path, &key, &mut evidence)?;
        }
    }
    Ok(items)
}

fn executable(dep: &WorkflowDependency) -> bool {
    matches!(
        dep.kind,
        DependencyKind::Script | DependencyKind::Cli | DependencyKind::Mcp
    )
}

fn required(worker: &WorkerNode) -> impl Iterator<Item = &WorkflowDependency> {
    worker
        .dependencies
        .iter()
        .filter(|dep| dep.usage == DependencyUsage::Required)
}

pub(crate) fn needs_receipts(workflow: &ValidatedWorkflow, id: &str) -> bool {
    matches!(workflow.get_node(id), Some(NodeDsl::Worker(worker)) if required(worker).next().is_some())
}

pub(super) fn failure(node_id: &str, dep_id: &str, cause: anyhow::Error) -> anyhow::Error {
    // A batch permit can fail on a different dependency from the current call.
    // Preserve its exact target and structured reason through receipt settlement.
    if cause.is::<crate::runtime_error::RuntimeError>() {
        return cause;
    }
    let code = cause
        .downcast_ref::<DependencyError>()
        .cloned()
        .unwrap_or(DependencyError::Unverified);
    let recovery = match code {
        DependencyError::UnknownResult | DependencyError::Unverified => RecoveryMode::Blocked,
        _ => RecoveryMode::Manual,
    };
    runtime_error(RuntimeErrorInfo::new(
        RuntimeErrorDomain::Workflow,
        code.code(),
        recovery,
        code.code(),
        serde_json::json!({"nodeId":node_id,"dependencyId":dep_id}),
        None,
    ))
    .context(code)
}

impl App {
    /// Composer / IPC inspection only. A positive result is not authorization;
    /// admission and dispatch independently verify bytes and executable pins.
    pub fn check_workflow_dependencies(&self, workflow: &WorkflowDsl) -> Result<()> {
        preflight(self, workflow, workflow, Inspection::Bindings)
    }
}

#[derive(PartialEq, Eq)]
enum Inspection {
    Bindings,
    Snapshot,
}

pub(crate) fn has_executables(workflow: &WorkflowDsl) -> bool {
    workflow
        .nodes
        .iter()
        .any(|node| matches!(node, NodeDsl::Worker(worker) if required(worker).any(executable)))
}

fn authorized_worker<'a>(
    authority: &'a WorkflowDsl,
    worker: &WorkerNode,
) -> Result<&'a WorkerNode> {
    let Some(NodeDsl::Worker(actor)) = authority.nodes.iter().find(|node| node.id() == worker.id)
    else {
        return Err(DependencyError::Changed.into());
    };
    ensure!(
        actor.dependencies == worker.dependencies && actor.provider == worker.provider,
        DependencyError::Changed
    );
    Ok(actor)
}

pub(crate) fn preflight_dynamic(
    app: &App,
    derived: &WorkflowDsl,
    source: &WorkflowDsl,
) -> Result<()> {
    preflight(app, derived, source, Inspection::Snapshot)
}

fn preflight(
    app: &App,
    workflow: &WorkflowDsl,
    authority: &WorkflowDsl,
    mode: Inspection,
) -> Result<()> {
    use crate::skill::{RUNTIME_SKILL_MAX_BUNDLE_BYTES, RUNTIME_SKILL_MAX_FILES};
    let mut assets = std::collections::BTreeMap::new();
    let mut batch = runner::Preflight::default();
    for node in &workflow.nodes {
        let NodeDsl::Worker(worker) = node else {
            continue;
        };
        if worker.dependencies.is_empty() {
            continue;
        }
        super::validate_dependencies(&worker.dependencies)
            .map_err(|error| failure(&worker.id, "", error.into()))?;
        let actor = if std::ptr::eq(workflow, authority) {
            worker
        } else {
            authorized_worker(authority, worker)?
        };
        for dep in &worker.dependencies {
            if let Some(digest) = &dep.digest {
                // Usage and purpose belong to a worker. A shared asset must
                // still be counted and read once, even across different roles.
                let entry = assets.entry((&dep.id, digest)).or_insert((&worker.id, dep));
                if entry.1.kind != dep.kind || entry.1.name != dep.name {
                    return Err(failure(
                        &worker.id,
                        &dep.id,
                        DependencyError::Changed.into(),
                    ));
                }
                if dep.usage == DependencyUsage::Required {
                    *entry = (&worker.id, dep);
                }
                if assets.len() > RUNTIME_SKILL_MAX_FILES {
                    return Err(failure(&worker.id, &dep.id, DependencyError::Limit.into()));
                }
            }
            if dep.usage == DependencyUsage::Required && !runner::is_material(dep) {
                let result = match mode {
                    Inspection::Bindings => batch.check_binding(app, authority, actor, dep),
                    Inspection::Snapshot => batch.check(app, authority, actor, dep),
                };
                result.map_err(|error| failure(&worker.id, &dep.id, error))?;
            }
        }
    }
    if !assets.is_empty() {
        let read = resources::budget_reader(&app.paths);
        let mut remaining = RUNTIME_SKILL_MAX_BUNDLE_BYTES;
        for (worker, dep) in assets.into_values() {
            let result = match &read {
                Ok(read) => read(
                    dep,
                    mode == Inspection::Snapshot && dep.usage == DependencyUsage::Required,
                    remaining,
                ),
                Err(_) => Err(DependencyError::Unavailable.into()),
            };
            match result {
                Ok(size) => {
                    remaining = remaining
                        .checked_sub(size)
                        .ok_or_else(|| failure(worker, &dep.id, DependencyError::Limit.into()))?
                }
                Err(error)
                    if dep.usage == DependencyUsage::Optional
                        && error.downcast_ref::<DependencyError>()
                            != Some(&DependencyError::Limit) =>
                {
                    ()
                }
                Err(error) => return Err(failure(worker, &dep.id, error)),
            }
        }
    }
    batch.finish(app).map(drop)
}

// A static branch's workflow.id is only the branch id. Never look up a grant
// by that id: reconstruct the exact projection of the owning parent instead.
fn authority<'a>(
    app: &App,
    task: &str,
    run_id: Option<&str>,
    owner: Option<&BranchWorkspaceOwner>,
    workflow: &'a WorkflowDsl,
) -> Result<Cow<'a, WorkflowDsl>> {
    if !has_executables(workflow) {
        return Ok(Cow::Borrowed(workflow));
    }
    let Some(owner) = owner else {
        return Ok(
            match runner::resolve_projection(app, task, run_id, workflow)? {
                Some(source) => Cow::Owned(source),
                None => Cow::Borrowed(workflow),
            },
        );
    };
    ensure!(
        crate::dsl::is_portable_component(&owner.run_id),
        DependencyError::Invalid
    );
    let parent = crate::dsl::validate_workflow_snapshot(
        crate::execution_plan::load_workflow_projection(&app.paths, task, &owner.run_id)?,
    )?;
    let Some(NodeDsl::ParallelGroup(group)) = parent.get_node(&owner.group_id) else {
        return Err(DependencyError::Changed.into());
    };
    let branch = group
        .branches
        .iter()
        .find(|branch| branch.id == workflow.id)
        .ok_or(DependencyError::Changed)?;
    ensure!(
        digest(&branch.workflow(&parent)?)? == digest(workflow)?,
        DependencyError::Changed
    );
    Ok(Cow::Owned(
        runner::resolve_projection(app, task, Some(&owner.run_id), &parent.raw)?
            .unwrap_or(parent.raw),
    ))
}

pub(crate) fn preflight_snapshot(
    app: &App,
    task: &str,
    run_id: Option<&str>,
    owner: Option<&BranchWorkspaceOwner>,
    workflow: &WorkflowDsl,
) -> Result<()> {
    if !workflow
        .nodes
        .iter()
        .any(|node| matches!(node, NodeDsl::Worker(w) if !w.dependencies.is_empty()))
    {
        return Ok(());
    }
    let authority = authority(app, task, run_id, owner, workflow)
        .map_err(|error| failure(&workflow.entry, "", error))?;
    preflight(app, workflow, &authority, Inspection::Snapshot)
}

pub(crate) fn host_manages_mcp(worker: &WorkerNode) -> bool {
    required(worker).any(|dep| dep.kind == DependencyKind::Mcp)
}

fn digest(value: &impl Serialize) -> Result<String> {
    let mut hash = blake3::Hasher::new();
    serde_json::to_writer(&mut hash, value)?;
    Ok(hash.finalize().to_hex().to_string())
}

fn new_key() -> [u8; 32] {
    let mut entropy = [0; 32];
    for bytes in entropy.chunks_exact_mut(16) {
        bytes.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    blake3::derive_key("gold-band.workflow-dependency.receipt.v1", &entropy)
}

// A process-local key is the only safe choice for portable/test layouts
// which place runtime_root inside the working tree. Such evidence fails
// closed across restarts. Normal projects keep a private, durable host key.
pub(super) fn signing_key(app: &App, create: bool) -> Result<[u8; 32]> {
    static LOCAL: OnceLock<[u8; 32]> = OnceLock::new();
    let root = app.paths.runtime_root.canonicalize_utf8()?;
    if root.starts_with(app.paths.project_root().canonicalize_utf8()?)
        || root.starts_with(app.paths.repo_root.canonicalize_utf8()?)
    {
        return Ok(*LOCAL.get_or_init(new_key));
    }
    let path = root.join(RECEIPT_KEY_FILE);
    crate::storage::with_file_lock(&path, || {
        if create && !path.try_exists()? {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&path)?;
            let key: [u8; 32] = new_key();
            file.write_all(&key)?;
            file.sync_all()?;
            return Ok(key);
        }
        let mut file = crate::storage::PlainFileRoot::bind(root.as_std_path())?
            .open(RECEIPT_KEY_FILE.as_ref())?;
        ensure!(file.metadata()?.len() == 32, DependencyError::Unverified);
        let mut key = [0; 32];
        file.read_exact(&mut key)?;
        Ok(key)
    })
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DependencyReceipt {
    dependency_id: String,
    digest: String,
    grant: String,
    call_id: String,
    outcome: ReceiptOutcome,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum ReceiptOutcome {
    Pending,
    Delivered,
    Invoked { result_digest: String },
    Failed,
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Evidence {
    attempt: String,
    execution_id: String,
    worker_digest: String,
    receipts: Vec<DependencyReceipt>,
    seal: String,
}

impl Evidence {
    fn sign(&self, key: &[u8; 32]) -> Result<blake3::Hash> {
        let mut mac = blake3::Hasher::new_keyed(key);
        serde_json::to_writer(
            &mut mac,
            &(
                &self.attempt,
                &self.execution_id,
                &self.worker_digest,
                &self.receipts,
            ),
        )?;
        Ok(mac.finalize())
    }

    fn read(path: &Utf8Path, key: &[u8; 32]) -> Result<Self> {
        let root = path.ancestors().nth(2).ok_or(DependencyError::Invalid)?;
        let file = crate::storage::PlainFileRoot::bind(root.as_std_path())?
            .open(path.strip_prefix(root)?.as_std_path())?;
        ensure!(
            file.metadata()?.len() <= MAX_RECEIPT_BYTES,
            DependencyError::Unverified
        );
        let mut bytes = Vec::new();
        file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_RECEIPT_BYTES,
            DependencyError::Unverified
        );
        let evidence: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            evidence.sign(key)? == blake3::Hash::from_hex(&evidence.seal)?,
            DependencyError::Unverified
        );
        Ok(evidence)
    }

    fn ensure_redeliverable(&self) -> Result<()> {
        self.settled()?;
        // Tool output is never persisted. A new runtime generation cannot
        // reconstruct it from a digest or call the tool twice in one attempt.
        ensure!(
            self.receipts
                .iter()
                .all(|r| matches!(r.outcome, ReceiptOutcome::Delivered)),
            DependencyError::Unverified
        );
        Ok(())
    }

    fn settled(&self) -> Result<()> {
        ensure!(
            !self
                .receipts
                .iter()
                .any(|r| matches!(r.outcome, ReceiptOutcome::Pending | ReceiptOutcome::Unknown)),
            DependencyError::UnknownResult
        );
        Ok(())
    }
}

struct Attempt<'a> {
    app: &'a App,
    run: &'a RunState,
    round: &'a RoundState,
    node: &'a NodeState,
}

impl Attempt<'_> {
    fn identity(&self) -> Result<String> {
        let Self {
            app,
            run,
            round,
            node,
        } = self;
        ensure!(
            run.current_round.as_deref() == Some(round.id.as_str())
                && run.current_node.as_deref() == Some(node.node_id.as_str())
                && run.current_attempt.as_deref() == Some(node.attempt_id.as_str())
                && run.id == round.run_id
                && run.id == node.run_id
                && round.id == node.round_id
                && node.uuid.is_some()
                && run.uuid.is_some(),
            DependencyError::Unverified
        );
        digest(&(
            &app.paths.project_id,
            &run.task_id,
            &run.task_uuid,
            &run.id,
            &run.uuid,
            &round.id,
            &round.uuid,
            &node.node_id,
            &node.attempt_id,
            &node.uuid,
        ))
    }

    fn path(&self) -> Result<Utf8PathBuf> {
        ensure!(
            crate::dsl::is_portable_component(&self.run.task_id)
                && crate::dsl::is_portable_component(&self.run.id),
            DependencyError::Invalid
        );
        let root = self.app.paths.run_dir(&self.run.task_id, &self.run.id);
        let canonical = self
            .app
            .paths
            .runtime_root
            .canonicalize_utf8()?
            .join(root.strip_prefix(&self.app.paths.runtime_root)?);
        ensure!(
            root.canonicalize_utf8()? == canonical,
            DependencyError::Unverified
        );
        let dir = root.join(RECEIPT_DIR);
        match dir.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_dir() && dir.canonicalize_utf8()? == canonical.join(RECEIPT_DIR),
                DependencyError::Unverified
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        Ok(dir.join(format!(
            "{}.json",
            digest(&(&self.round.id, &self.node.node_id, &self.node.attempt_id))?
        )))
    }

    fn current(&self) -> Result<()> {
        let Self {
            app,
            run,
            round,
            node,
        } = self;
        let durable_run: RunState = read_json(&app.paths.run_file(&run.task_id, &run.id))?;
        let current: NodeState = read_json(&app.paths.node_file(
            &run.task_id,
            &run.id,
            &round.id,
            &node.node_id,
            &node.attempt_id,
        ))?;
        ensure!(
            !durable_run.is_sealed()
                && durable_run.status == RunStatus::Running
                && current.status == RunStatus::Running
                && current.runtime_execution_id == node.runtime_execution_id
                && durable_run.task_id == run.task_id
                && durable_run.id == run.id
                && current.run_id == node.run_id
                && current.round_id == node.round_id
                && current.node_id == node.node_id
                && current.attempt_id == node.attempt_id
                && durable_run.uuid == run.uuid
                && durable_run.task_uuid == run.task_uuid
                && durable_run.execution.locator == durable_run.current_execution_locator()
                && current.uuid == node.uuid
                && durable_run.current_round == run.current_round
                && durable_run.current_node == run.current_node
                && durable_run.current_attempt == run.current_attempt,
            DependencyError::Unverified
        );
        Ok(())
    }

    // The same short lock as stop/continue. Only CAS + an atomic metadata write
    // here; never retain it during a tool call, resource hashing or provider I/O.
    fn commit(&self, path: &Utf8Path, key: &[u8; 32], evidence: &mut Evidence) -> Result<()> {
        let Self {
            app,
            run,
            round,
            node,
        } = self;
        let lock = crate::app::attempt_runtime_state_lock(
            app,
            &run.task_id,
            &run.id,
            &round.id,
            &node.node_id,
            &node.attempt_id,
        );
        let _guard = lock.lock().map_err(|_| DependencyError::Unverified)?;
        self.current()?;
        if path.try_exists()? {
            let previous = Evidence::read(path, key)?;
            if evidence.seal.is_empty() {
                previous.ensure_redeliverable()?;
                ensure!(
                    previous.attempt == evidence.attempt
                        && previous.execution_id != evidence.execution_id,
                    DependencyError::Unverified
                );
            } else {
                ensure!(previous.seal == evidence.seal, DependencyError::Unverified);
            }
        } else {
            ensure!(evidence.seal.is_empty(), DependencyError::Unverified);
        }
        evidence.seal = evidence.sign(key)?.to_hex().to_string();
        write_json(path, evidence)
    }
}

pub(crate) fn ensure_resumable(
    app: &App,
    workflow: &ValidatedWorkflow,
    run: &RunState,
    round: &RoundState,
    node: &NodeState,
) -> Result<()> {
    ensure_settled(app, run, round, node)?;
    // A paused provider would need the original trusted output, which is
    // deliberately transient. Never regenerate it or trust ACP history. A
    // completed node only advances control and can still use its signed proof.
    if node.status == RunStatus::Paused
        && !node.manual_check_pending
        && let Some(NodeDsl::Worker(worker)) = workflow.get_node(&node.node_id)
        && let Some(dep) = required(worker).find(|dep| executable(dep))
    {
        return Err(failure(
            &worker.id,
            &dep.id,
            DependencyError::Unverified.into(),
        ));
    }
    Ok(())
}

pub(crate) fn ensure_settled(
    app: &App,
    run: &RunState,
    round: &RoundState,
    node: &NodeState,
) -> Result<()> {
    let attempt = Attempt {
        app,
        run,
        round,
        node,
    };
    let check = || -> Result<()> {
        let path = attempt.path()?;
        if path.try_exists()? {
            let evidence = Evidence::read(&path, &signing_key(app, false)?)?;
            ensure!(
                evidence.attempt == attempt.identity()?,
                DependencyError::Unverified
            );
            evidence.settled()?;
        }
        Ok(())
    };
    check().map_err(|error| failure(&node.node_id, "", error))
}

pub(crate) fn verify(
    app: &App,
    workflow: &ValidatedWorkflow,
    run: &RunState,
    round: &RoundState,
    node: &NodeState,
) -> Result<()> {
    verify_receipts(app, workflow, run, round, node, None)
}

fn verify_receipts(
    app: &App,
    workflow: &ValidatedWorkflow,
    run: &RunState,
    round: &RoundState,
    node: &NodeState,
    dispatch: Option<(&WorkflowDsl, &WorkerNode)>,
) -> Result<()> {
    let Some(NodeDsl::Worker(worker)) = workflow.get_node(&node.node_id) else {
        return Ok(());
    };
    let Some(first) = required(worker).next() else {
        return Ok(());
    };
    let check = || -> Result<()> {
        let attempt = Attempt {
            app,
            run,
            round,
            node,
        };
        let evidence = Evidence::read(&attempt.path()?, &signing_key(app, false)?)?;
        ensure!(
            evidence.attempt == attempt.identity()?
                && Some(&evidence.execution_id) == node.runtime_execution_id.as_ref()
                && evidence.worker_digest == digest(&(&workflow.raw.id, worker))?
                && evidence.receipts.len() == required(worker).count(),
            DependencyError::Unverified
        );
        evidence.settled()?;
        let mut calls = BTreeSet::new();
        let mut inspection = runner::Preflight::default();
        for (receipt, dep) in evidence.receipts.iter().zip(required(worker)) {
            if let Some((authority, actor)) = dispatch {
                // Checking only availability would let replacement B inherit
                // A's cached output. Compare against the actual signed call.
                let pin = inspection
                    .fingerprint(app, authority, actor, dep)
                    .map_err(|e| failure(&worker.id, &dep.id, e))?;
                if pin != receipt.grant {
                    return Err(failure(
                        &worker.id,
                        &dep.id,
                        DependencyError::Changed.into(),
                    ));
                }
            }
            ensure!(
                receipt.dependency_id == dep.id
                    && receipt.digest == digest(dep)?
                    && !receipt.grant.is_empty()
                    && calls.insert(&receipt.call_id)
                    && !receipt.call_id.is_empty(),
                DependencyError::Unverified
            );
            match &receipt.outcome {
                ReceiptOutcome::Delivered
                    if runner::is_material(dep) && dep.digest.as_ref() == Some(&receipt.grant) =>
                {
                    ()
                }
                ReceiptOutcome::Invoked { .. } if executable(dep) => (),
                _ => return Err(DependencyError::Unverified.into()),
            }
        }
        inspection.finish(app).map(drop)
    };
    check().map_err(|error| failure(&node.node_id, &first.id, error))
}
