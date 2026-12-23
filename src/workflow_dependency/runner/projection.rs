//! A cropped trial or a child with a host-rendered goal is not a template.
//! Authenticate its origin at creation, then recover the exact saved source.
//! This proof never grants execution: all regular grant checks still apply.
use super::{
    App, E, GRANTS, NodeDsl, Result, WorkflowDsl, digest, ensure, template_by_id,
    validate_and_inject, validate_workflow,
};
use crate::{
    app::{WorkflowTemplate, forge_service::truncate_to_first_node},
    runtime::{RunState, TaskOrigin, TaskState},
    storage::{PlainFileRoot, read_json, write_json},
    workflow_dependency::execution::{has_executables, signing_key},
};
use serde::{Deserialize, Serialize};
use std::io::Read;

const FILE: &str = "dependency-projection.json";
const MAX_PROOF_BYTES: u64 = 2048;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proof {
    template_id: String,
    seal: String,
}

// Trial is a deterministic function of the template. Dynamic invocations also
// bind the full rendered child (including every host-supplied goal) and run.
fn seal(
    app: &App,
    key: [u8; 32],
    task_id: &str,
    task_uuid: Option<&str>,
    child: Option<(&RunState, &WorkflowDsl)>,
    template: blake3::Hash,
) -> Result<blake3::Hash> {
    let task_uuid = task_uuid.filter(|v| !v.is_empty()).ok_or(E::Unverified)?;
    let child = if let Some((run, derived)) = child {
        ensure!(
            run.task_id == task_id && run.task_uuid.as_deref() == Some(task_uuid),
            E::Unverified
        );
        Some((
            &run.id,
            run.uuid
                .as_deref()
                .filter(|v| !v.is_empty())
                .ok_or(E::Unverified)?,
            digest(derived)?.to_hex().to_string(),
        ))
    } else {
        None
    };
    let key = blake3::derive_key("gold-band.workflow-dependency.projection.v1", &key);
    let mut hash = blake3::Hasher::new_keyed(&key);
    serde_json::to_writer(
        &mut hash,
        &(
            &app.paths.project_id,
            task_id,
            task_uuid,
            child,
            template.to_hex().as_str(),
        ),
    )
    .map_err(|_| E::Invalid)?;
    Ok(hash.finalize())
}

pub(crate) fn bind_trial(
    app: &App,
    task: &TaskState,
    template: &WorkflowTemplate,
    derived: &WorkflowDsl,
) -> Result<()> {
    if !has_executables(derived) {
        return Ok(());
    }
    ensure!(
        task.origin == Some(TaskOrigin::ForgeTrial)
            && digest(&truncate_to_first_node(template.workflow.clone()))? == digest(derived)?,
        E::Changed
    );
    let hash = seal(
        app,
        signing_key(app, true)?,
        &task.id,
        task.uuid.as_deref(),
        None,
        digest(template)?,
    )?;
    write_json(
        &app.paths.task_dir(&task.id).join(FILE),
        &Proof {
            template_id: template.id.clone(),
            seal: hash.to_hex().to_string(),
        },
    )
}

pub(crate) fn bind_dynamic(
    app: &App,
    run: &RunState,
    source: &WorkflowDsl,
    derived: &WorkflowDsl,
) -> Result<()> {
    if !has_executables(derived) {
        return Ok(());
    }
    // The orchestrator has just preflighted the actual allowed snapshot.
    // Check every field except the host-rendered goal, then seal the precise
    // result once, inside the prepared-run rollback boundary.
    let mut restored = derived.clone();
    for (node, original) in restored.nodes.iter_mut().zip(&source.nodes) {
        if let (NodeDsl::Worker(current), NodeDsl::Worker(parent)) = (node, original) {
            current.goal.clone_from(&parent.goal);
        }
    }
    let source_digest = digest(source)?;
    ensure!(source_digest == digest(&restored)?, E::Changed);
    let (template_id, template) = GRANTS
        .lock()
        .iter()
        .find_map(|(scope, slot)| {
            let active = slot.active.as_ref()?;
            (scope.project == app.paths.project_id && active.binding.workflow == source_digest)
                .then(|| (scope.template.clone(), active.binding.template))
        })
        .ok_or(E::Unauthorized)?;
    let hash = seal(
        app,
        signing_key(app, true)?,
        &run.task_id,
        run.task_uuid.as_deref(),
        Some((run, derived)),
        template,
    )?;
    write_json(
        &app.paths.run_dir(&run.task_id, &run.id).join(FILE),
        &Proof {
            template_id,
            seal: hash.to_hex().to_string(),
        },
    )
}

pub(crate) fn resolve_projection(
    app: &App,
    task_id: &str,
    run_id: Option<&str>,
    workflow: &WorkflowDsl,
) -> Result<Option<WorkflowDsl>> {
    if !has_executables(workflow) {
        return Ok(None);
    }
    ensure!(
        crate::dsl::is_portable_component(task_id)
            && run_id.is_none_or(crate::dsl::is_portable_component),
        E::Invalid
    );
    let mut path = app.paths.task_dir(task_id).join(FILE);
    let mut child = None;
    if let Some(id) = run_id {
        let file = app.paths.run_dir(task_id, id).join(FILE);
        if file.try_exists().map_err(|_| E::Unverified)? {
            let run: RunState =
                read_json(&app.paths.run_file(task_id, id)).map_err(|_| E::Unverified)?;
            ensure!(run.id == id, E::Unverified);
            path = file;
            child = Some(run);
        }
    }
    if !path.try_exists().map_err(|_| E::Unverified)? {
        return Ok(None);
    }
    let task = app.task_show(task_id).map_err(|_| E::Unverified)?;
    ensure!(
        task.id == task_id && (child.is_some() || task.origin == Some(TaskOrigin::ForgeTrial)),
        E::Unverified
    );
    let relative = path
        .strip_prefix(&app.paths.runtime_root)
        .map_err(|_| E::Unverified)?;
    let file = PlainFileRoot::bind(app.paths.runtime_root.as_std_path())?
        .open(relative.as_std_path())
        .map_err(|_| E::Unverified)?;
    ensure!(file.metadata()?.len() <= MAX_PROOF_BYTES, E::Unverified);
    let proof: Proof =
        serde_json::from_reader(file.take(MAX_PROOF_BYTES)).map_err(|_| E::Unverified)?;
    let template = template_by_id(super::template_store(app)?, &proof.template_id)?;
    let expected = seal(
        app,
        signing_key(app, false)?,
        task_id,
        task.uuid.as_deref(),
        child.as_ref().map(|run| (run, workflow)),
        digest(&template)?,
    )?;
    ensure!(
        blake3::Hash::from_hex(&proof.seal).map_err(|_| E::Unverified)? == expected,
        E::Unverified
    );
    let source = validate_and_inject(
        &template.workflow,
        &template.model_bindings,
        &app.config.agents,
        &app.provider_diagnostics(),
    )
    .map_err(|_| E::Unavailable)?;
    let source = validate_workflow(source).map_err(|_| E::Invalid)?.raw;
    if child.is_none() {
        ensure!(
            digest(&truncate_to_first_node(source.clone()))? == digest(workflow)?,
            E::Changed
        );
    }
    Ok(Some(source))
}
