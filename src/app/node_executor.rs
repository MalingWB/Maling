use anyhow::{Result, anyhow, bail, ensure};
use camino::Utf8PathBuf;
use std::collections::HashSet;
use std::time::Instant;

use tracing::{info, warn};

use crate::acp::events::annotate_runtime_control_output;
use crate::artifacts::parse_json_artifact;
use crate::domain::{
    InvocationKind, NodeOutcome, RunStatus, SessionMode, TurnControlMode, VERSION,
};
use crate::dsl::{JsonPathSegment, NodeDsl, ValidatedWorkflow, WorkerNode, parse_json_path};
use crate::dynamic::AI_DYNAMIC_RESULT_ARTIFACT;
use crate::observability::{ProgressStage, progress};
use crate::prompts::PromptExecutionSurface;
use crate::provider::{
    ConversationPromptInput, PromptArtifactRef, PromptAttachmentRef, PromptPredecessorContext,
    PromptRuntimeContext, PromptVisibility, ProviderRunResult, ProviderRunStatus,
    RuntimeControlIntent, RuntimeControlOutput, StreamMode, UserPromptRenderMode, WorkerInvocation,
};
use crate::runtime::{
    NodeState, RoundState, RoundTraceStep, WorkerRefState, validate_node_state,
    validate_worker_ref_state, write_node_state,
};
use crate::runtime_error::runtime_error;
use crate::storage::sqlite::{AttemptIndexContext, index_attempt_with_retry};
use crate::storage::{read_json, write_json};

use super::ids::now_rfc3339_like;
use super::{AcpLiveEventContext, App};

fn worker_task_instruction(worker: &WorkerNode) -> Option<String> {
    worker
        .goal
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn attempt_is_still_current_running(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    node_id: &str,
    attempt_id: &str,
) -> Result<bool> {
    let run: crate::runtime::RunState = read_json(&app.paths.run_file(task_id, run_id))?;
    Ok(run.status == RunStatus::Running
        && run.current_round.as_deref() == Some(round_id)
        && run.current_node.as_deref() == Some(node_id)
        && run.current_attempt.as_deref() == Some(attempt_id))
}

mod output_contract;
use output_contract::worker_output_contract;

fn runtime_prompt_context(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    node_id: &str,
    attempt_id: &str,
) -> PromptRuntimeContext {
    PromptRuntimeContext {
        project_root: app.paths.project_root().to_owned(),
        project_id: app.paths.project_id.clone(),
        task_id: task_id.to_string(),
        run_id: run_id.to_string(),
        round_id: round_id.to_string(),
        node_id: node_id.to_string(),
        attempt_id: attempt_id.to_string(),
        runtime_node_id: None,
        runtime_attempt_id: None,
        attempt_state_file: Some(
            app.paths
                .node_file(task_id, run_id, round_id, node_id, attempt_id),
        ),
        language: app.config.desktop_language,
        run_dir: app.paths.run_dir(task_id, run_id),
        round_dir: app.paths.round_dir(task_id, run_id, round_id),
        node_dir: app.paths.node_dir(task_id, run_id, round_id, node_id),
        attempt_dir: app
            .paths
            .attempt_dir(task_id, run_id, round_id, node_id, attempt_id),
        attachments_dir: app
            .paths
            .attachments_dir(task_id, run_id, round_id, node_id, attempt_id),
        task_inputs_dir: super::existing_task_inputs_dir(app, task_id),
    }
}

#[derive(Clone)]
struct TraceRef {
    round_id: String,
    step: RoundTraceStep,
}

fn load_rounds_through_current(
    app: &App,
    task_id: &str,
    run_id: &str,
    current_round: &RoundState,
) -> Vec<RoundState> {
    if current_round.trigger != crate::domain::RoundTrigger::NewRound {
        return vec![current_round.clone()];
    }
    let rounds_dir = app.paths.run_dir(task_id, run_id).join("rounds");
    let mut rounds = std::fs::read_dir(rounds_dir.as_std_path())
        .ok()
        .into_iter()
        .flat_map(|entries| entries.filter_map(std::result::Result::ok))
        .filter_map(|entry| Utf8PathBuf::from_path_buf(entry.path()).ok())
        .map(|path| path.join("round.json"))
        .filter(|path| path.exists())
        .filter_map(|path| read_json::<RoundState>(&path).ok())
        .filter(|round| round.id != current_round.id)
        .collect::<Vec<_>>();
    rounds.push(current_round.clone());
    rounds.sort_by_key(|round| round.index);
    rounds
}

fn trace_refs_before_current_attempt(
    round: &RoundState,
    current_node_id: &str,
    current_attempt_id: &str,
) -> Vec<TraceRef> {
    let mut refs = Vec::new();
    let mut trace = round.trace.clone();
    trace.sort_by_key(|step| step.sequence);
    for step in trace {
        if step.node_id == current_node_id && step.attempt_id == current_attempt_id {
            return refs;
        }
        refs.push(TraceRef {
            round_id: round.id.clone(),
            step,
        });
    }
    refs
}

fn current_round_entry_step(round: &RoundState) -> Option<RoundTraceStep> {
    round.trace.iter().min_by_key(|step| step.sequence).cloned()
}

const WORKER_ENTRY_EDGES: &[&str] = &["retry"];
const PARALLEL_ENTRY_EDGES: &[&str] = &["retry", "failure"];

fn is_current_round_entry_attempt(
    round: &RoundState,
    current_node_id: &str,
    current_attempt_id: &str,
) -> bool {
    entry_lineage_through(
        round,
        current_node_id,
        current_attempt_id,
        WORKER_ENTRY_EDGES,
    )
}

fn entry_lineage_through(
    round: &RoundState,
    current_node_id: &str,
    current_attempt_id: &str,
    retry_edges: &[&str],
) -> bool {
    let Some(entry) = current_round_entry_step(round) else {
        return false;
    };
    if entry.node_id != current_node_id {
        return false;
    }
    let Some(current) = round
        .trace
        .iter()
        .find(|step| step.node_id == current_node_id && step.attempt_id == current_attempt_id)
    else {
        return false;
    };

    // Only an uninterrupted sequence of accepted self-edges belongs to this entry.
    // Returning through another stage is always a new visit.
    round
        .trace
        .iter()
        .filter(|step| step.sequence <= current.sequence)
        .all(|step| {
            if step.sequence == entry.sequence {
                step.node_id == entry.node_id && step.attempt_id == entry.attempt_id
            } else {
                step.node_id == entry.node_id
                    && step.from_node_id.as_deref() == Some(entry.node_id.as_str())
                    && step
                        .edge_outcome
                        .as_deref()
                        .is_some_and(|edge| retry_edges.contains(&edge))
            }
        })
}

fn stable_prefix_node_ids(rounds: &[RoundState], current_round: &RoundState) -> Vec<String> {
    if current_round.trigger != crate::domain::RoundTrigger::NewRound {
        return Vec::new();
    }
    let Some(entry_step) = current_round_entry_step(current_round) else {
        return Vec::new();
    };
    let mut best = Vec::new();
    for round in rounds
        .iter()
        .filter(|round| round.index < current_round.index)
    {
        let mut trace = round.trace.clone();
        trace.sort_by_key(|step| step.sequence);
        let Some(entry_index) = trace
            .iter()
            .position(|step| step.node_id == entry_step.node_id)
        else {
            continue;
        };
        let mut candidate = Vec::new();
        for step in trace.iter().take(entry_index) {
            if !candidate.contains(&step.node_id) {
                candidate.push(step.node_id.clone());
            }
        }
        if candidate.len() >= best.len() {
            best = candidate;
        }
    }
    best
}

fn scoped_predecessor_trace_refs(
    rounds: &[RoundState],
    current_round: &RoundState,
    current_node_id: &str,
    current_attempt_id: &str,
    retry_edges: &[&str],
) -> Vec<TraceRef> {
    let current_round_refs =
        trace_refs_before_current_attempt(current_round, current_node_id, current_attempt_id);
    let current_round_node_ids = current_round_refs
        .iter()
        .map(|trace_ref| trace_ref.step.node_id.clone())
        .collect::<HashSet<_>>();
    let prefix_node_ids = if entry_lineage_through(
        current_round,
        current_node_id,
        current_attempt_id,
        retry_edges,
    ) {
        stable_prefix_node_ids(rounds, current_round)
    } else {
        Vec::new()
    };
    let mut scoped = Vec::new();

    for node_id in prefix_node_ids {
        if current_round_node_ids.contains(&node_id) {
            continue;
        }
        let latest = rounds
            .iter()
            .filter(|round| round.index < current_round.index)
            .flat_map(|round| {
                let mut trace = round.trace.clone();
                trace.sort_by_key(|step| step.sequence);
                trace
                    .into_iter()
                    .filter(|step| step.node_id == node_id)
                    .map(|step| TraceRef {
                        round_id: round.id.clone(),
                        step,
                    })
                    .collect::<Vec<_>>()
            })
            .last();
        if let Some(trace_ref) = latest {
            scoped.push(trace_ref);
        }
    }

    scoped.extend(current_round_refs);
    scoped
}

fn new_round_trigger_trace_ref(
    rounds: &[RoundState],
    current_round: &RoundState,
) -> Option<TraceRef> {
    if current_round.trigger != crate::domain::RoundTrigger::NewRound {
        return None;
    }
    let previous_round = rounds
        .iter()
        .filter(|round| round.index < current_round.index)
        .max_by_key(|round| round.index)?;
    let step = previous_round
        .trace
        .iter()
        .max_by_key(|step| step.sequence)?
        .clone();
    Some(TraceRef {
        round_id: previous_round.id.clone(),
        step,
    })
}

fn branch_kind_for_node(node: &NodeDsl) -> String {
    if node.manual_check_enabled() {
        return "人工check".to_string();
    }
    match node {
        NodeDsl::Worker(worker)
            if worker.output.is_some() || worker.success_condition.is_some() =>
        {
            "节点输出检查".to_string()
        }
        _ => "普通".to_string(),
    }
}

fn output_contract_reason(_worker: &WorkerNode) -> Option<String> {
    None
}

fn artifact_preview(path: &Utf8PathBuf) -> Option<String> {
    use std::io::Read;
    const PREVIEW_BYTES: usize = 2048;
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take((PREVIEW_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() <= PREVIEW_BYTES {
        return String::from_utf8(buf).ok();
    }
    let prefix = &buf[..PREVIEW_BYTES];
    let text = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&prefix[..err.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    Some(format!(
        "{text}\n... preview omitted; read the file if needed"
    ))
}

fn output_artifact_for_predecessor(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    trace: &RoundTraceStep,
    node_dsl: &NodeDsl,
) -> Option<PromptArtifactRef> {
    let artifact = match node_dsl {
        NodeDsl::Worker(worker) => worker
            .output
            .as_ref()
            .map(|output| output.artifact.as_str()),
        NodeDsl::AiDynamic(_) => Some(AI_DYNAMIC_RESULT_ARTIFACT),
        NodeDsl::ParallelGroup(_) => Some(crate::dsl::PARALLEL_GROUP_RESULT),
    }?;
    let path = app.paths.artifact_file(
        task_id,
        run_id,
        round_id,
        &trace.node_id,
        &trace.attempt_id,
        artifact,
    );
    Some(PromptArtifactRef {
        name: artifact.to_string(),
        preview: path.exists().then(|| artifact_preview(&path)).flatten(),
        path,
    })
}

fn predecessor_attachments(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    trace: &RoundTraceStep,
    cross_run: bool,
) -> (
    Vec<PromptAttachmentRef>,
    Option<crate::provider::PromptPredecessorSource>,
) {
    // Fan-out repeats this projection per branch; excess files remain available via the directory.
    const BRANCH_ATTACHMENT_ENTRIES: usize = 10;
    let dir =
        app.paths
            .attachments_dir(task_id, run_id, round_id, &trace.node_id, &trace.attempt_id);
    let mut refs = Vec::new();
    let mut truncated = false;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for (index, entry) in entries.enumerate() {
            if cross_run && index == BRANCH_ATTACHMENT_ENTRIES {
                truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.starts_with('.') && entry.file_type().is_ok_and(|t| t.is_file()) {
                refs.push(PromptAttachmentRef { name });
            }
        }
    }
    refs.sort_by(|a, b| a.name.cmp(&b.name));
    let source = cross_run.then(|| crate::provider::PromptPredecessorSource {
        run_id: run_id.to_owned(),
        attachments_dir: dir,
        attachments_truncated: truncated,
    });
    (refs, source)
}

fn predecessor_context_from_trace_ref(
    app: &App,
    task_id: &str,
    run_id: &str,
    trace_ref: &TraceRef,
    node_dsl: &NodeDsl,
    branch_direction: Option<String>,
) -> PromptPredecessorContext {
    let node = read_json::<NodeState>(&app.paths.node_file(
        task_id,
        run_id,
        &trace_ref.round_id,
        &trace_ref.step.node_id,
        &trace_ref.step.attempt_id,
    ))
    .ok();
    let branch_reason = match node_dsl {
        NodeDsl::Worker(worker) => output_contract_reason(worker),
        NodeDsl::AiDynamic(_) | NodeDsl::ParallelGroup(_) => None,
    };
    PromptPredecessorContext {
        source: None,
        round_id: trace_ref.round_id.clone(),
        node_id: trace_ref.step.node_id.clone(),
        attempt_id: trace_ref.step.attempt_id.clone(),
        node_type: format!("{:?}", node_dsl.node_type()).to_ascii_lowercase(),
        branch_kind: branch_kind_for_node(node_dsl),
        outcome: node
            .and_then(|node| node.outcome)
            .map(|outcome| format!("{:?}", outcome).to_ascii_lowercase()),
        branch_direction,
        output_artifact: output_artifact_for_predecessor(
            app,
            task_id,
            run_id,
            &trace_ref.round_id,
            &trace_ref.step,
            node_dsl,
        ),
        branch_reason,
        attachments: predecessor_attachments(
            app,
            task_id,
            run_id,
            &trace_ref.round_id,
            &trace_ref.step,
            false,
        )
        .0,
    }
}

fn recorded_predecessor_context(
    app: &App,
    task_id: &str,
    run_id: &str,
    trace_ref: &TraceRef,
    branch_direction: Option<String>,
    cross_run: bool,
) -> Result<PromptPredecessorContext> {
    let node: NodeState = read_json(&app.paths.node_file(
        task_id,
        run_id,
        &trace_ref.round_id,
        &trace_ref.step.node_id,
        &trace_ref.step.attempt_id,
    ))?;
    let artifact = node
        .resolved_config
        .get("outputArtifact")
        .and_then(|value| value.as_str())
        .or_else(|| {
            (node.node_type == crate::domain::NodeType::AiDynamic)
                .then_some(AI_DYNAMIC_RESULT_ARTIFACT)
        });
    let output_artifact = artifact.map(|name| {
        let path = app.paths.artifact_file(
            task_id,
            run_id,
            &trace_ref.round_id,
            &trace_ref.step.node_id,
            &trace_ref.step.attempt_id,
            name,
        );
        PromptArtifactRef {
            name: name.to_string(),
            preview: artifact_preview(&path),
            path,
        }
    });
    let (attachments, source) = predecessor_attachments(
        app,
        task_id,
        run_id,
        &trace_ref.round_id,
        &trace_ref.step,
        cross_run,
    );
    Ok(PromptPredecessorContext {
        source,
        round_id: trace_ref.round_id.clone(),
        node_id: node.node_id.clone(),
        attempt_id: node.attempt_id.clone(),
        node_type: format!("{:?}", node.node_type).to_ascii_lowercase(),
        branch_kind: if node
            .resolved_config
            .get("manualCheck")
            .and_then(|value| value.as_bool())
            == Some(true)
        {
            "人工check"
        } else if artifact.is_some() {
            "节点输出检查"
        } else {
            "普通"
        }
        .to_string(),
        outcome: node
            .outcome
            .map(|outcome| format!("{outcome:?}").to_ascii_lowercase()),
        branch_direction,
        output_artifact,
        branch_reason: None,
        attachments,
    })
}

// Select exactly the same incoming edges for ordinary workers and static group boundaries.
fn predecessor_edges(
    rounds: &[RoundState],
    round: &RoundState,
    node: &str,
    attempt: &str,
    retry_edges: &[&str],
) -> Vec<(TraceRef, Option<String>)> {
    let traces = scoped_predecessor_trace_refs(rounds, round, node, attempt, retry_edges);
    let current = round
        .trace
        .iter()
        .find(|s| s.node_id == node && s.attempt_id == attempt);
    let mut traces = traces.into_iter().peekable();
    let mut edges = Vec::new();
    while let Some(trace) = traces.next() {
        let direction = traces
            .peek()
            .and_then(|next| next.step.edge_outcome.clone())
            .or_else(|| {
                current
                    .filter(|s| {
                        trace.round_id == round.id
                            && s.from_node_id.as_deref() == Some(&trace.step.node_id)
                    })
                    .and_then(|s| s.edge_outcome.clone())
            });
        edges.push((trace, direction));
    }
    edges
}

fn build_predecessor_contexts(
    app: &App,
    task_id: &str,
    run: &crate::runtime::RunState,
    current_round: &RoundState,
    current_node_id: &str,
    current_attempt_id: &str,
    workflow: &ValidatedWorkflow,
) -> Vec<PromptPredecessorContext> {
    let run_id = run.id.as_str();
    let rounds = load_rounds_through_current(app, task_id, run_id, current_round);
    predecessor_edges(
        &rounds,
        current_round,
        current_node_id,
        current_attempt_id,
        WORKER_ENTRY_EDGES,
    )
    .into_iter()
    .filter_map(|(trace_ref, branch_direction)| {
        let trace_ref = &trace_ref;
        if rounds
            .iter()
            .find(|round| round.id == trace_ref.round_id)
            .is_some_and(|round| run.is_inherited_step(round, &trace_ref.step))
        {
            return recorded_predecessor_context(
                app,
                task_id,
                run_id,
                trace_ref,
                branch_direction,
                false,
            )
            .ok();
        }
        let node_dsl = workflow.get_node(&trace_ref.step.node_id)?;
        Some(predecessor_context_from_trace_ref(
            app,
            task_id,
            run_id,
            trace_ref,
            node_dsl,
            branch_direction,
        ))
    })
    .collect()
}

/// The owning group attempt is an immutable boundary in its parent's append-only trace.
/// No graph scan, task authoring lookup, or latest-attempt lookup participates in recovery.
fn branch_entry_inputs(
    app: &App,
    task_id: &str,
    owner: &crate::runtime::BranchWorkspaceOwner,
) -> Result<(
    Vec<PromptPredecessorContext>,
    Option<PromptPredecessorContext>,
)> {
    let round: RoundState = read_json(&app.paths.round_file(
        task_id,
        &owner.run_id,
        &owner.round_id,
    ))?;
    ensure!(
        round.run_id == owner.run_id
            && round.id == owner.round_id
            && round
                .trace
                .iter()
                .any(|s| s.node_id == owner.group_id && s.attempt_id == owner.group_attempt_id),
        "missing owning parallel group attempt"
    );
    let new_round_entry = round.trigger == crate::domain::RoundTrigger::NewRound
        && entry_lineage_through(
            &round,
            &owner.group_id,
            &owner.group_attempt_id,
            PARALLEL_ENTRY_EDGES,
        );
    // A new-round entry needs its stable prefix and the immediately preceding round's
    // feedback. Do not use the ordinary reader's best-effort directory scan: a missing
    // round would silently substitute older feedback. Other group visits need no history.
    let mut rounds = Vec::new();
    if new_round_entry {
        ensure!(round.index > 1, "parallel.invalid-new-round-entry");
        for index in 1..round.index {
            let id = super::ids::round_id_for_index(index);
            let prior: RoundState = read_json(&app.paths.round_file(task_id, &owner.run_id, &id))?;
            crate::runtime::validate_round_state(&prior)?;
            ensure!(
                prior.id == id
                    && prior.index == index
                    && prior.run_id == owner.run_id
                    && prior.status == RunStatus::Completed
                    && !prior.trace.is_empty(),
                "parallel.invalid-predecessor-round"
            );
            rounds.push(prior);
        }
    }
    let project = |trace: &TraceRef, direction| {
        recorded_predecessor_context(app, task_id, &owner.run_id, trace, direction, true)
    };
    let inputs = predecessor_edges(
        &rounds,
        &round,
        &owner.group_id,
        &owner.group_attempt_id,
        PARALLEL_ENTRY_EDGES,
    )
    .into_iter()
    .map(|(trace, direction)| project(&trace, direction))
    .collect::<Result<_>>()?;
    let trigger = if new_round_entry {
        new_round_trigger_trace_ref(&rounds, &round)
            .map(|trace| project(&trace, Some("$new-round".into())))
            .transpose()?
    } else {
        None
    };
    Ok((inputs, trigger))
}

pub(super) fn build_new_round_trigger_context(
    app: &App,
    task_id: &str,
    run_id: &str,
    current_round: &RoundState,
    current_node_id: &str,
    current_attempt_id: &str,
    workflow: &ValidatedWorkflow,
) -> Option<PromptPredecessorContext> {
    if !is_current_round_entry_attempt(current_round, current_node_id, current_attempt_id) {
        return None;
    }
    let rounds = load_rounds_through_current(app, task_id, run_id, current_round);
    let trigger = new_round_trigger_trace_ref(&rounds, current_round)?;
    if app.run_status(task_id, run_id).ok().is_some_and(|run| {
        rounds
            .iter()
            .find(|round| round.id == trigger.round_id)
            .is_some_and(|round| run.is_inherited_step(round, &trigger.step))
    }) {
        return recorded_predecessor_context(
            app,
            task_id,
            run_id,
            &trigger,
            Some("$new-round".to_string()),
            false,
        )
        .ok();
    }
    let node_dsl = workflow.get_node(&trigger.step.node_id)?;
    Some(predecessor_context_from_trace_ref(
        app,
        task_id,
        run_id,
        &trigger,
        node_dsl,
        Some("$new-round".to_string()),
    ))
}

pub(crate) fn build_worker_invocation(
    app: &App,
    task_id: &str,
    run: &crate::runtime::RunState,
    round: &RoundState,
    attempt_id: &str,
    workflow: &ValidatedWorkflow,
    node_id: &str,
    session_mode: SessionMode,
    continue_ref: Option<serde_json::Value>,
    resume_prompt: Option<String>,
    resume_prompt_id: Option<String>,
    prompt_display: Option<ConversationPromptInput>,
    resume_prompt_visibility: PromptVisibility,
    user_prompt_render_mode: UserPromptRenderMode,
    resume_input_attachment_paths: Vec<String>,
    model_override: Option<String>,
    permission_mode_override: Option<String>,
) -> Result<WorkerInvocation> {
    let invocation_started_at = Instant::now();
    let run_id = run.id.as_str();
    let round_id = round.id.as_str();
    let node_dsl = workflow.get_node(node_id).expect("validated node exists");
    let (
        profile,
        permission_mode,
        auto_accept,
        configured_model,
        output_contract,
        task_instruction,
        invocation_kind,
        cold_artifacts,
        cold_attachments,
        prompt_envelope,
        configured_options,
        configured_provider,
    ) = match node_dsl {
        NodeDsl::Worker(worker) => (
            worker.profile.clone(),
            worker.permission_mode.clone(),
            worker.auto_accept,
            worker.model.clone(),
            worker_output_contract(worker),
            worker_task_instruction(worker),
            InvocationKind::WorkerGeneric,
            Vec::new(),
            Vec::new(),
            worker.prompt_envelope,
            worker.config_options.clone(),
            worker.provider.clone(),
        ),
        NodeDsl::AiDynamic(_) | NodeDsl::ParallelGroup(_) => {
            bail!("graph nodes must be executed by the orchestrator")
        }
    };
    let profile_entry = profile
        .as_deref()
        .map(|id| app.profile_show(id))
        .transpose()?;
    let profile_content = profile_entry
        .as_ref()
        .map(|profile| profile.content.clone());
    let profile_dynamic_template = profile_entry
        .as_ref()
        .is_some_and(|profile| profile.dynamic_template);

    // 上游交付引用（M5-cf）：goal / 角色正文携带 `$upstream.completion-output` 令牌 → 节点
    // 启动前解析（桌面壳 multica 域解析器：父 issue 寻址 + 有限退避轮询，run 专用线程同步
    // 等待）。解析器缺席 / 失败 → 结构化错误上抛，节点按执行失败处理（failure 边 / attempt
    // 重试契约与其他节点执行错误同路）。解析结果注入首条 prompt 的隐式隐藏区段（「上游交付
    // 说明」，随隐藏运行上下文可见可审计），正文中的令牌移除——按 AGENTS.md system/user
    // prompt 划分，随执行变化的交付数据属 user prompt 区，不内联进 system prompt 的角色正文。
    // 加载策略与首条隐藏区段一致：仅 `SessionMode::New` 解析（快照语义 = 节点启动时的值）；
    // Continue 回合只移除令牌不重新解析（快照已随 session 首条 prompt 存在）。
    let mut task_instruction = task_instruction;
    let mut profile_content = profile_content;
    let mut extra_hidden_sections = first_prompt_hidden_sections(app, task_id, session_mode);
    // Forge 铸造会话（RawAgent worker 节点）：当前基线 Spec 随**每条**消息注入。角色是会话内
    // 不变的 system prompt，只承载协议规则；逐轮变化的基线属 user prompt 区，不内联进角色。
    extra_hidden_sections.extend(super::forge_service::forge_invocation_baseline(
        app,
        task_id,
        resume_prompt_id.as_deref(),
        run_id,
        round_id,
        node_id,
        attempt_id,
    )?);
    // M5-cg 产出侧门禁：completion-output 块的产出资格在装配时按节点身份判定（sink > 标记
    // 声明 > 禁止），判定数据 = 模型所见的同一份 goal / 角色正文 + 手头的工作流结构，零反查
    // （喂给模型的正文含标记 ⇔ 判定为 Staged）。经桌面壳解析器渲染按节点协议变体注入，仅
    // `SessionMode::New`（与首条区段加载策略一致，Continue 回合不重放）。注入先于上游拉取段：
    // 冻结区段嗅探（旧任务冻结段已含协议正文则跳过，防两套产出规则并存）只看任务级冻结区段。
    if session_mode == SessionMode::New {
        let designation = super::upstream::workflow_node_designation(
            workflow,
            node_id,
            task_instruction.as_deref(),
            profile_content.as_deref(),
        );
        if let Some(section) = super::upstream::completion_protocol_designation_section(
            app,
            task_id,
            node_id,
            designation,
            &extra_hidden_sections,
        ) {
            extra_hidden_sections.push(section);
        }
    }
    if super::upstream::needs_upstream_resolution([
        task_instruction.as_deref(),
        profile_content.as_deref(),
    ]) {
        if session_mode == SessionMode::New {
            let section = super::upstream::upstream_hidden_section(
                app.resolve_upstream_output(task_id, node_id)?,
            );
            extra_hidden_sections.push(section);
        }
        task_instruction =
            task_instruction.map(|text| super::upstream::strip_upstream_references(&text));
        profile_content =
            profile_content.map(|text| super::upstream::strip_upstream_references(&text));
    }

    let runtime_context =
        runtime_prompt_context(app, task_id, run_id, round_id, node_id, attempt_id);
    let diagnostics = app.provider_diagnostics();
    let capabilities = configured_provider
        .as_deref()
        .and_then(|provider| diagnostics.get(provider))
        .and_then(|snapshot| snapshot.capabilities.as_ref());
    let crate::acp::session_config::InvocationSessionConfig {
        model,
        permission_mode,
        config_options,
    } = crate::acp::session_config::invocation_session_config(
        session_mode == SessionMode::Continue,
        crate::acp::session_config::InvocationSessionConfig {
            model: configured_model,
            permission_mode,
            config_options: configured_options,
        },
        crate::acp::events::read_continued_session_config(continue_ref.as_ref()),
        model_override,
        permission_mode_override,
        capabilities,
    );
    // Validate child-to-graph ownership before following its cross-run input locator.
    // Workflow-generation sessions work in an app-owned directory so the agent cannot load the
    // project's CLAUDE.md, .claude/ or .mcp.json; everything the host resolves on its behalf
    // (quoted workspace files, 〔✦skill〕 references) stays rooted at the project.
    let forge_generation = super::orchestrator::is_forge_generation_task(app, task_id)?;
    let workspace_dir = super::orchestrator::workspace_dir_for_run(
        app,
        task_id,
        run_id,
        run.worktree.as_ref(),
        forge_generation,
    )?;
    let workspace_resolution_dir = if forge_generation && run.worktree.is_none() {
        app.paths.repo_root.clone()
    } else {
        workspace_dir.clone()
    };
    let local = build_predecessor_contexts(app, task_id, run, round, node_id, attempt_id, workflow);
    let owner = run
        .worktree
        .as_ref()
        .and_then(|ws| ws.graph_owner.as_ref())
        .filter(|_| {
            // An authored branch retry is a failure self-edge, while a runtime retry
            // is tagged retry. Both still execute the same branch entry assignment.
            round.trigger == crate::domain::RoundTrigger::Initial
                && entry_lineage_through(round, node_id, attempt_id, PARALLEL_ENTRY_EDGES)
        });
    let (predecessors, new_round_trigger) = if let Some(owner) = owner {
        let (mut parent, trigger) = branch_entry_inputs(app, task_id, owner)?;
        parent.extend(local);
        (parent, trigger)
    } else {
        (
            local,
            build_new_round_trigger_context(
                app, task_id, run_id, round, node_id, attempt_id, workflow,
            ),
        )
    };
    let (task_input_attachment_paths, task_prompt_input, user_input_attachment_paths) =
        match session_mode {
            SessionMode::New => (
                super::task_input_attachment_paths(app, task_id),
                super::task_prompt_input(app, task_id),
                Vec::new(),
            ),
            SessionMode::Continue => (
                Vec::new(),
                Default::default(),
                resume_input_attachment_paths,
            ),
        };

    // Connections are mutable across turns; resolve them on the current durable run.
    // Task policy, by contrast, must be bound to the generation admitted by the caller.
    let current_run = app.run_status(task_id, run_id)?;
    let commit_origin_enabled =
        app.task_commit_origin_enabled(task_id, run.task_uuid.as_deref())?;

    let mcp_resolution_started_at = Instant::now();
    let mcp_mgr = crate::mcp::McpManager::new(app.paths.user_settings_file());
    // A tool the host itself calls must not also reach the model as an ambient
    // server, including a replacement granted during launch. Withhold exactly the
    // servers the host took over, matched by stable id; every other enabled server
    // stays available.
    let host_managed_mcp = match node_dsl {
        NodeDsl::Worker(worker) => {
            crate::workflow_dependency::runner::host_managed_mcp_server_ids(app, worker)
        }
        _ => Default::default(),
    };
    let mut mcp_servers = mcp_mgr
        .configured_acp_mcp_servers_except(&host_managed_mcp)
        .unwrap_or_else(|e| {
            warn!(%e, "failed to load MCP servers for ACP session, falling back to empty list");
            Vec::new()
        });
    mcp_servers.extend(app.connection_mcp_server_for_run(task_id, run_id));
    if forge_generation {
        // Generation turns only ever produce the spec; the profile forbids invoking external
        // capabilities, and ambient servers (memory, connections) would widen the context beyond
        // the user's selected materials. Generated workflows run with the full set as before.
        mcp_servers.clear();
    }
    info!(
        target: "gold_band::perf",
        task_id,
        run_id,
        round_id,
        node_id,
        attempt_id,
        server_count = mcp_servers.len(),
        elapsed_ms = mcp_resolution_started_at.elapsed().as_millis(),
        "ACP MCP configuration resolved"
    );

    info!(
        target: "gold_band::perf",
        task_id,
        run_id,
        round_id,
        node_id,
        attempt_id,
        elapsed_ms = invocation_started_at.elapsed().as_millis(),
        "worker invocation built"
    );

    let workspace_file_roots = if !task_prompt_input.workspace_files.is_empty()
        || prompt_display
            .as_ref()
            .is_some_and(|input| !input.workspace_files.is_empty())
    {
        app.prompt_workspace_roots(&workspace_resolution_dir)
    } else {
        Vec::new()
    };

    extra_hidden_sections.extend(crate::acp::commands::turn_skill_sections(
        user_prompt_render_mode,
        &task_prompt_input,
        prompt_display.as_ref(),
        configured_provider.as_deref(),
        &workspace_resolution_dir,
        &app.config.agents,
    )?);
    Ok(WorkerInvocation {
        commit_origin_enabled,
        invocation_kind,
        turn_control_mode: if prompt_envelope == crate::dsl::PromptEnvelopeMode::RawAgent {
            TurnControlMode::NonRuntimeControlled
        } else {
            TurnControlMode::RuntimeControlled
        },
        runtime_control_intent: RuntimeControlIntent::Unchanged,
        prompt_envelope,
        execution_surface: PromptExecutionSurface::Workflow,
        profile,
        profile_content,
        profile_dynamic_template,
        requirement_path: Some(app.paths.requirement_file(task_id)),
        requirement_text: None,
        adapter_workspace_dir: app.paths.repo_root.clone(),
        workspace_dir,
        workspace_resolution_dir,
        attempt_dir: runtime_context.attempt_dir.clone(),
        output_contract,
        runtime_context,
        predecessors,
        new_round_trigger,
        extra_system_sections: Vec::new(),
        // 首条 prompt 的隐式隐藏区段（multica 远程任务上下文等，改动四十八）：策略见
        // [`first_prompt_hidden_sections`]——仅首次执行 / 自动重试加载，追问与续跑不重放。
        // 上游交付说明区段（M5-cf）在同一策略下追加（见上方装配注释）。
        // 连接绑定区段（连接→对话 阶段4）：每回合按 run.connection_specs 现拼，连接
        // 变更在续跑/追问回合即时生效，与首条加载策略不同。
        extra_hidden_sections: {
            let mut sections = extra_hidden_sections;
            sections.extend(crate::provider::connection_hidden_sections(
                &current_run.connection_specs,
                app.config.desktop_language,
            ));
            sections
        },
        task_instruction,
        user_tips_instruction: None,
        resume_task_instruction: None,
        session_mode,
        user_prompt_render_mode,
        permission_mode,
        auto_accept,
        model,
        config_options,
        continue_ref,
        resume_prompt,
        resume_prompt_id,
        prompt_display,
        resume_prompt_visibility,
        stream_mode: StreamMode::StreamJson,
        log_prompts: app.config.log_prompts,
        log_provider_command: app.config.log_provider_command,
        attachments_dir: matches!(node_dsl, NodeDsl::Worker(_)).then(|| {
            app.paths
                .attachments_dir(task_id, run_id, round_id, node_id, attempt_id)
        }),
        cold_artifacts,
        cold_attachments,
        task_input_attachment_paths,
        task_prompt_input,
        user_input_attachment_paths,
        attachment_projection_policy: crate::provider::AttachmentProjectionPolicy::from(
            &app.config,
        ),
        mcp_servers,
        scheduled_context: app.scheduled_task_context().cloned(),
        workspace_file_roots,
    })
}

/// 任务级首条 prompt 隐式区段（远程任务上下文等，改动四十八）。
///
/// 所有执行面（workflow worker / AI-DYNAMIC）共用本策略：`SessionMode::New` 才加载——首次执行
/// 与自动重试（新 ACP session + `RequirementTask`）命中；追问 / 续跑（`Continue`，session 已有
/// 首条 prompt 的历史）不重放。策略收在此处，避免两个 invocation 构造点各写一份而分叉。
pub(crate) fn first_prompt_hidden_sections(
    app: &App,
    task_id: &str,
    session_mode: SessionMode,
) -> Vec<crate::provider::PromptHiddenSection> {
    if session_mode != SessionMode::New {
        return Vec::new();
    }
    load_first_prompt_hidden_sections(app, task_id)
}

/// 首条 prompt 的隐式隐藏区段加载（改动四十八）：任务创建时随 authoring 落盘
/// （`first-prompt-hidden-sections.json`）。fail-open：
/// 文件缺失（非远程任务 / 旧任务）→ 空区段；损坏或不可读 → `warn!` + 空区段，不阻断执行
/// ——区段是附加上下文而非执行前提，坏文件不应让任务无法启动。
fn load_first_prompt_hidden_sections(
    app: &App,
    task_id: &str,
) -> Vec<crate::provider::PromptHiddenSection> {
    let path = app.paths.first_prompt_hidden_sections_file(task_id);
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(sections) => sections,
            Err(e) => {
                warn!(task_id, path = %path, %e, "first prompt hidden sections file corrupt, skipping");
                Vec::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            warn!(task_id, path = %path, %e, "first prompt hidden sections file unreadable, skipping");
            Vec::new()
        }
    }
}

pub(crate) fn execute_ai_node(
    app: &App,
    task_id: &str,
    run: &crate::runtime::RunState,
    dispatch: &mut crate::workflow_dependency::execution::Dispatch,
    round: &RoundState,
    attempt_id: &str,
    workflow: &ValidatedWorkflow,
    node_id: &str,
    node: NodeState,
    session_mode: SessionMode,
    continue_ref: Option<serde_json::Value>,
    resume_prompt: Option<String>,
    resume_prompt_id: Option<String>,
    prompt_display: Option<ConversationPromptInput>,
    resume_prompt_visibility: PromptVisibility,
    user_prompt_render_mode: UserPromptRenderMode,
    resume_input_attachment_paths: Vec<String>,
    runtime_control_intent: RuntimeControlIntent,
    model_override: Option<String>,
    permission_mode_override: Option<String>,
) -> Result<NodeState> {
    let round_id = round.id.as_str();
    let run_id = run.id.as_str();
    let mut invocation = build_worker_invocation(
        app,
        task_id,
        run,
        round,
        attempt_id,
        workflow,
        node_id,
        session_mode,
        continue_ref,
        resume_prompt,
        resume_prompt_id,
        prompt_display,
        resume_prompt_visibility,
        user_prompt_render_mode,
        resume_input_attachment_paths,
        model_override,
        permission_mode_override,
    )?;
    invocation.runtime_control_intent = runtime_control_intent;

    progress(&format!(
        "calling provider for {}/{}/{}",
        round_id, node_id, attempt_id
    ));
    progress(&format!(
        "raw stream file: {}",
        app.paths
            .raw_stream_file(task_id, run_id, round_id, node_id, attempt_id)
    ));
    let provider_id = node
        .resolved_config
        .get("provider")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("node `{node_id}` is missing resolved provider"))?;
    tracing::debug!(task_id, run_id, round_id, node_id, attempt_id, provider_id, stage = ?ProgressStage::CallingProvider, "calling provider");
    let live_update_context = AcpLiveEventContext {
        task_id: task_id.to_string(),
        task_uuid: run.task_uuid.clone(),
        run_id: run_id.to_string(),
        round_id: round_id.to_string(),
        node_id: node_id.to_string(),
        attempt_id: attempt_id.to_string(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let attempt_dir_for_index = invocation.attempt_dir.clone();
    let live_update = app.acp_live_update_for(live_update_context.clone());
    let session_update = app.acp_session_update_for(live_update_context.clone());
    let prompt_accepted = app.acp_prompt_accepted_for(live_update_context);
    let runtime_prompt_accepted = |prompt_id: &str, native_operation_seq| {
        app.transition_runtime_execution_phase(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            crate::runtime::RuntimeExecutionPhase::RunningNode,
        )?;
        if let Some(callback) = prompt_accepted.as_ref() {
            callback(prompt_id, native_operation_seq)?;
        }
        Ok(())
    };
    let runtime_phase_update = |phase| {
        let phase = match phase {
            crate::provider::ProviderRuntimePhase::FinalizingArtifact => {
                crate::runtime::RuntimeExecutionPhase::FinalizingArtifact
            }
        };
        let state_lock =
            super::attempt_runtime_state_lock(app, task_id, run_id, round_id, node_id, attempt_id);
        let _guard = state_lock
            .lock()
            .map_err(|_| anyhow!("attempt runtime state lock poisoned"))?;
        let run_path = app.paths.run_file(task_id, run_id);
        let mut durable_run: crate::runtime::RunState = read_json(&run_path)?;
        if durable_run.status != RunStatus::Running
            || durable_run.current_round.as_deref() != Some(round_id)
            || durable_run.current_node.as_deref() != Some(node_id)
            || durable_run.current_attempt.as_deref() != Some(attempt_id)
        {
            return Ok(());
        }
        durable_run.updated_at = super::ids::now_rfc3339_like();
        durable_run.transition_current_execution(phase, durable_run.updated_at.clone())?;
        crate::runtime::validate_run_state(&durable_run)?;
        write_json(&run_path, &durable_run)
    };
    let provider = app.provider_for_id(provider_id)?;
    dispatch.attach(app, workflow, run, round, &node, &mut invocation)?;
    let result = provider.run_worker_with_runtime_callbacks(
        invocation,
        live_update.as_ref().map(|callback| callback as _),
        session_update.as_ref().map(|callback| callback as _),
        Some(&runtime_prompt_accepted),
        Some(&runtime_phase_update),
    )?;

    if !attempt_is_still_current_running(app, task_id, run_id, round_id, node_id, attempt_id)? {
        return Ok(read_json(
            &app.paths
                .node_file(task_id, run_id, round_id, node_id, attempt_id),
        )
        .unwrap_or(node));
    }

    // Fire-and-forget: index this attempt for cross-session search
    let ctx = AttemptIndexContext {
        task_id: task_id.to_string(),
        run_id: run_id.to_string(),
        round_id: round_id.to_string(),
        node_id: node_id.to_string(),
        attempt_id: attempt_id.to_string(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    std::thread::spawn(move || {
        index_attempt_with_retry(&attempt_dir_for_index, &ctx);
    });

    progress(&format!(
        "normalizing artifact for {}/{}/{}",
        round_id, node_id, attempt_id
    ));
    tracing::debug!(task_id, run_id, round_id, node_id, attempt_id, stage = ?ProgressStage::NormalizingArtifact, "normalizing provider result");
    let node = finalize_ai_attempt(
        app, task_id, run_id, round_id, attempt_id, node_id, node, result,
    )?;
    if node.outcome == Some(NodeOutcome::Success) {
        crate::workflow_dependency::execution::verify(app, workflow, run, round, &node)?;
    }
    Ok(node)
}

fn evaluate_json_success_condition(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    node: &NodeState,
    artifact_name: &str,
) -> Result<Option<NodeOutcome>> {
    let artifact_path = app.paths.artifact_file(
        task_id,
        run_id,
        round_id,
        &node.node_id,
        &node.attempt_id,
        artifact_name,
    );
    let content = std::fs::read_to_string(artifact_path.as_std_path())?;
    let Ok(value) = parse_json_artifact(&content) else {
        return Ok(Some(NodeOutcome::Invalid));
    };

    if let Some(schema) = node.resolved_config.get("outputSchema") {
        if !matches_simple_schema(&value, schema)? {
            return Ok(Some(NodeOutcome::Invalid));
        }
    }

    if let Some(expression) = node
        .resolved_config
        .get("successConditionExpression")
        .and_then(|value| value.as_str())
    {
        return evaluate_json_expression(&value, expression).map(|success| {
            Some(if success {
                NodeOutcome::Success
            } else {
                NodeOutcome::Failure
            })
        });
    }

    let Some(path) = node
        .resolved_config
        .get("successConditionPath")
        .and_then(|value| value.as_str())
    else {
        return Ok(None);
    };
    let Some(expected) = node.resolved_config.get("successConditionEquals") else {
        return Ok(Some(NodeOutcome::Invalid));
    };
    let Some(cursor) = select_json_path(&value, path) else {
        return Ok(Some(NodeOutcome::Invalid));
    };
    Ok(Some(if json_values_equal(cursor, expected) {
        NodeOutcome::Success
    } else {
        NodeOutcome::Failure
    }))
}

fn select_json_path<'a>(value: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let segments = parse_json_path(path).ok()?;
    let mut cursor = value;
    for segment in segments {
        cursor = match segment {
            JsonPathSegment::Key(key) => cursor.get(key)?,
            JsonPathSegment::Index(index) => cursor.as_array()?.get(index)?,
        };
    }
    Some(cursor)
}

fn evaluate_json_expression(value: &serde_json::Value, expression: &str) -> Result<bool> {
    const OPERATORS: [&str; 6] = [">=", "<=", "!=", "==", ">", "<"];
    let trimmed = expression.trim();
    let (operator, left, right) = OPERATORS
        .iter()
        .find_map(|operator| {
            trimmed
                .split_once(operator)
                .map(|(left, right)| (*operator, left.trim(), right.trim()))
        })
        .ok_or_else(|| anyhow!("unsupported success expression: {expression}"))?;
    ensure!(
        left.starts_with('$'),
        "success expression left side must start with `$`: {expression}"
    );
    let Some(actual) = select_json_path(value, left) else {
        return Ok(false);
    };
    let expected = parse_expression_value(right)?;
    compare_json_values(actual, &expected, operator)
}

fn parse_expression_value(value: &str) -> Result<serde_json::Value> {
    serde_json::from_str(value)
        .or_else(|_| serde_json::from_str(&format!("\"{}\"", value.trim_matches('"'))))
        .map_err(|error| anyhow!("invalid success expression value `{value}`: {error}"))
}

fn compare_json_values(
    actual: &serde_json::Value,
    expected: &serde_json::Value,
    operator: &str,
) -> Result<bool> {
    Ok(match operator {
        "==" => json_values_equal(actual, expected),
        "!=" => !json_values_equal(actual, expected),
        ">" => json_number(actual)? > json_number(expected)?,
        ">=" => json_number(actual)? >= json_number(expected)?,
        "<" => json_number(actual)? < json_number(expected)?,
        "<=" => json_number(actual)? <= json_number(expected)?,
        _ => bail!("unsupported success expression operator: {operator}"),
    })
}

fn json_values_equal(actual: &serde_json::Value, expected: &serde_json::Value) -> bool {
    if actual == expected {
        return true;
    }
    match (actual, expected) {
        (serde_json::Value::Bool(left), serde_json::Value::String(right))
        | (serde_json::Value::String(right), serde_json::Value::Bool(left)) => {
            right.eq_ignore_ascii_case(&left.to_string())
        }
        (serde_json::Value::Number(_), serde_json::Value::String(_))
        | (serde_json::Value::String(_), serde_json::Value::Number(_)) => json_number(actual)
            .and_then(|left| json_number(expected).map(|right| left == right))
            .unwrap_or(false),
        (serde_json::Value::Null, serde_json::Value::String(right))
        | (serde_json::Value::String(right), serde_json::Value::Null) => {
            right.eq_ignore_ascii_case("null")
        }
        _ => false,
    }
}

fn json_number(value: &serde_json::Value) -> Result<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|value| value.parse::<f64>().ok()))
        .ok_or_else(|| anyhow!("success expression comparison requires numbers"))
}

fn matches_simple_schema(value: &serde_json::Value, schema: &serde_json::Value) -> Result<bool> {
    match schema {
        serde_json::Value::String(type_name) => Ok(matches_simple_type(value, type_name)),
        serde_json::Value::Object(schema_object) => {
            let Some(value_object) = value.as_object() else {
                return Ok(false);
            };
            for (key, field_schema) in schema_object {
                let Some(field_value) = value_object.get(key) else {
                    return Ok(false);
                };
                if !matches_simple_schema(field_value, field_schema)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        serde_json::Value::Array(items) => {
            let Some(value_array) = value.as_array() else {
                return Ok(false);
            };
            let Some(item_schema) = items.first() else {
                return Ok(true);
            };
            for item in value_array {
                if !matches_simple_schema(item, item_schema)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        serde_json::Value::Null => Ok(true),
        _ => Ok(true),
    }
}

fn matches_simple_type(value: &serde_json::Value, type_name: &str) -> bool {
    crate::dsl::simple_type_check(type_name).is_none_or(|check| check(value))
}

pub(crate) fn finalize_ai_attempt(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    attempt_id: &str,
    node_id: &str,
    mut node: NodeState,
    result: ProviderRunResult,
) -> Result<NodeState> {
    node.finished_at = Some(now_rfc3339_like());
    if let Some(seed) = result.worker_ref_seed.clone() {
        let worker_ref = WorkerRefState {
            version: VERSION.to_string(),
            provider: seed.provider,
            mode: seed.mode,
            supports_open_session: seed.supports_open_session,
            supports_continue_session: seed.supports_continue_session,
            continue_ref: seed.continue_ref,
            open_command: seed.open_command,
        };
        validate_worker_ref_state(&worker_ref)?;
        write_json(
            &app.paths
                .worker_ref_file(task_id, run_id, round_id, node_id, attempt_id),
            &worker_ref,
        )?;
    }

    if let Some(info) = result.runtime_error {
        return Err(runtime_error(info));
    }
    if let Some(control_output) = result.runtime_control_output.as_ref() {
        annotate_runtime_control_output_best_effort(
            app,
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            control_output,
            "workflow-output",
        );
    }

    match result.status {
        ProviderRunStatus::Success => {
            if let Some(payload) = result.result_payload {
                if let Some(output_artifact) = payload.output_artifact {
                    if !output_artifact.content.trim().is_empty() {
                        let artifact_path = app.paths.artifact_file(
                            task_id,
                            run_id,
                            round_id,
                            node_id,
                            attempt_id,
                            &output_artifact.name,
                        );
                        std::fs::create_dir_all(
                            app.paths
                                .artifacts_dir(task_id, run_id, round_id, node_id, attempt_id)
                                .as_std_path(),
                        )?;
                        std::fs::write(artifact_path.as_std_path(), output_artifact.content)?;
                    }
                }
            }

            let needs_output_artifact = node.resolved_config.contains_key("outputArtifact");
            let expected_artifact = node
                .resolved_config
                .get("outputArtifact")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            let has_artifact = expected_artifact.as_ref().is_some_and(|artifact| {
                app.paths
                    .artifact_file(task_id, run_id, round_id, node_id, attempt_id, artifact)
                    .exists()
            });
            node.status = RunStatus::Completed;
            node.outcome = Some(if needs_output_artifact && !has_artifact {
                NodeOutcome::Invalid
            } else {
                expected_artifact
                    .as_deref()
                    .map(|artifact| {
                        evaluate_json_success_condition(
                            app, task_id, run_id, round_id, &node, artifact,
                        )
                    })
                    .transpose()?
                    .flatten()
                    .unwrap_or(NodeOutcome::Success)
            });
        }
        ProviderRunStatus::Failure => {
            node.status = RunStatus::Completed;
            node.outcome = Some(NodeOutcome::Failure);
        }
        ProviderRunStatus::Interrupted
        | ProviderRunStatus::WaitingForUserInput
        | ProviderRunStatus::PermissionRequested => {
            node.status = RunStatus::Paused;
            node.outcome = None;
        }
    }
    validate_node_state(&node)?;
    Ok(node)
}

fn annotate_runtime_control_output_best_effort(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    node_id: &str,
    attempt_id: &str,
    control_output: &RuntimeControlOutput,
    kind: &str,
) {
    let attempt_dir = app
        .paths
        .attempt_dir(task_id, run_id, round_id, node_id, attempt_id);
    let path =
        crate::acp::branches::branch_timeline_path(&attempt_dir, &control_output.source.branch_id);
    if let Err(error) = annotate_runtime_control_output(
        &path,
        &control_output.source.item_id,
        &control_output.artifact_name,
        kind,
        &control_output.span,
    ) {
        warn!(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            artifact_name = control_output.artifact_name,
            branch_id = control_output.source.branch_id,
            item_id = control_output.source.item_id,
            error = %error,
            "failed to annotate runtime control output display"
        );
    }
}

pub(crate) fn re_evaluate_attempt(
    app: &App,
    workflow: &ValidatedWorkflow,
    run: &crate::runtime::RunState,
    round: &RoundState,
    mut node: NodeState,
) -> Result<NodeState> {
    crate::workflow_dependency::execution::verify(app, workflow, run, round, &node)?;
    let task_id = run.task_id.as_str();
    let run_id = run.id.as_str();
    let round_id = round.id.as_str();
    let artifact_name = node
        .resolved_config
        .get("outputArtifact")
        .and_then(|value| value.as_str())
        .map(str::to_string);

    if let Some(artifact_name) = artifact_name {
        let path = app.paths.artifact_file(
            task_id,
            run_id,
            round_id,
            &node.node_id,
            &node.attempt_id,
            &artifact_name,
        );
        if !path.exists() {
            node.status = RunStatus::Completed;
            node.outcome = Some(NodeOutcome::Invalid);
            validate_node_state(&node)?;
            write_node_state(
                &app.paths
                    .node_file(task_id, run_id, round_id, &node.node_id, &node.attempt_id),
                &node,
            )?;
            return Ok(node);
        }

        node.outcome = Some(
            evaluate_json_success_condition(app, task_id, run_id, round_id, &node, &artifact_name)?
                .unwrap_or(NodeOutcome::Success),
        );
    }

    node.status = RunStatus::Completed;
    node.finished_at = Some(now_rfc3339_like());
    validate_node_state(&node)?;
    write_node_state(
        &app.paths
            .node_file(task_id, run_id, round_id, &node.node_id, &node.attempt_id),
        &node,
    )?;
    Ok(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{OutputContractDsl, OutputKind};
    use crate::provider::OutputEmissionMode;
    use crate::runtime_error::{RuntimeErrorDomain, manual_runtime_error_info};

    #[test]
    fn workflow_output_contract_uses_post_turn_projection() {
        let mut worker = WorkerNode {
            dependencies: Vec::new(),
            id: "review".to_string(),
            execution_slot_id: None,
            provider: Some("claude-acp".to_string()),
            model: None,
            profile: None,
            goal: Some("Review the implementation".to_string()),
            output: Some(OutputContractDsl {
                kind: OutputKind::Json,
                artifact: "review-result".to_string(),
                schema: Some(serde_json::json!({ "result": "boolean" })),
            }),
            success_condition: None,
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            manual_check: None,
            prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
        };

        let contract = worker_output_contract(&worker).unwrap();

        assert_eq!(
            contract.emission_mode,
            OutputEmissionMode::PostTurnProjection
        );
        worker.output = None;
        assert!(worker_output_contract(&worker).is_none());
        worker.manual_check = Some(true);
        assert!(worker_output_contract(&worker).is_none());
    }

    #[test]
    fn selects_nested_array_json_path() {
        let value = serde_json::json!({ "xx": { "yy": [{ "zz": true }] } });
        assert_eq!(
            select_json_path(&value, "$.xx.yy[0].zz"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[test]
    fn evaluates_no_space_and_quoted_boolean_expressions() {
        let value = serde_json::json!({ "result": true });
        assert!(
            evaluate_json_expression(&value, "$.result==true").expect("expression should evaluate")
        );
        assert!(
            evaluate_json_expression(&value, "$.result == \"true\"")
                .expect("expression should evaluate")
        );
    }

    #[test]
    fn matches_simplified_schema() {
        let value = serde_json::json!({ "reason": "ok", "result": true, "extra": 1 });
        let schema = serde_json::json!({ "reason": "String", "result": "boolean" });
        assert!(matches_simple_schema(&value, &schema).expect("schema should match"));
    }

    #[test]
    fn rejects_missing_simplified_schema_field() {
        let value = serde_json::json!({ "reason": "ok" });
        let schema = serde_json::json!({ "reason": "String", "result": "boolean" });
        assert!(!matches_simple_schema(&value, &schema).expect("schema should not match"));
    }

    #[test]
    fn provider_runtime_error_does_not_become_business_failure() {
        let temp = tempfile::tempdir().expect("tempdir");
        let app = App::with_config(
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path"),
            crate::config::RuntimeConfig::default(),
        );
        let node = NodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            node_id: "node-001".to_string(),
            node_type: crate::domain::NodeType::Worker,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            status: RunStatus::Running,
            outcome: None,
            started_at: "2026-07-01T00:00:00Z".to_string(),
            finished_at: None,
            manual_check_pending: false,
            runtime_execution_id: None,
            resolved_config: Default::default(),
            uuid: None,
        };
        let result = ProviderRunResult {
            status: ProviderRunStatus::Failure,
            exit_code: None,
            result_payload: None,
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: Some(manual_runtime_error_info(
                RuntimeErrorDomain::Provider,
                "provider.execution-error",
                "provider failed before business result",
                serde_json::json!({}),
            )),
            runtime_control_output: None,
        };

        let error = finalize_ai_attempt(
            &app,
            "task-001",
            "run-001",
            "round-001",
            "attempt-001",
            "node-001",
            node,
            result,
        )
        .expect_err("runtime error should bubble to orchestrator");

        assert!(
            error
                .to_string()
                .contains("provider failed before business result")
        );
    }

    #[test]
    fn finalize_ai_attempt_marks_invalid_runtime_control_output() {
        let temp = tempfile::tempdir().expect("tempdir");
        let app = App::with_config(
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path"),
            crate::config::RuntimeConfig::default(),
        );
        let content = "好的\n```json\n{\"reason\":\"unterminated,\"result\":true}\n```";
        let timeline_path = app.paths.acp_timeline_file(
            "task-001",
            "run-001",
            "round-001",
            "node-001",
            "attempt-001",
        );
        crate::acp::events::write_timeline_items(
            &timeline_path,
            &[crate::acp::events::AcpUiEvent {
                id: "assistant-message-1".to_string(),
                seq: 10,
                timestamp: "10Z".to_string(),
                kind: "textDelta".to_string(),
                session_id: Some("session-1".to_string()),
                content: Some(content.to_string()),
                title: None,
                tool_call_id: None,
                status: None,
                started_seq: Some(10),
                ended_seq: Some(10),
                started_at: Some("10Z".to_string()),
                ended_at: Some("10Z".to_string()),
                timing: None,
                raw: None,
            }],
        )
        .unwrap();
        let mut resolved_config = crate::domain::ResolvedConfig::new();
        resolved_config.insert(
            "outputArtifact".to_string(),
            serde_json::Value::String("node-result".to_string()),
        );
        let node = NodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            node_id: "node-001".to_string(),
            node_type: crate::domain::NodeType::Worker,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            status: RunStatus::Running,
            outcome: None,
            started_at: "2026-07-01T00:00:00Z".to_string(),
            finished_at: None,
            manual_check_pending: false,
            runtime_execution_id: None,
            resolved_config,
            uuid: None,
        };
        let result = ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: None,
            result_payload: Some(crate::provider::ProviderResultPayload {
                output_artifact: Some(crate::provider::OutputArtifactPayload {
                    name: "node-result".to_string(),
                    content: content.to_string(),
                }),
            }),
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: None,
            runtime_control_output: Some(crate::provider::RuntimeControlOutput {
                artifact_name: "node-result".to_string(),
                source: crate::acp::client::AcpPromptMessageSource {
                    branch_id: "root".to_string(),
                    item_id: "assistant-message-1".to_string(),
                },
                span: crate::artifacts::json_artifact_display_span(content).unwrap(),
            }),
        };

        let node = finalize_ai_attempt(
            &app,
            "task-001",
            "run-001",
            "round-001",
            "attempt-001",
            "node-001",
            node,
            result,
        )
        .expect("attempt should finalize as invalid business output");

        assert_eq!(node.outcome, Some(NodeOutcome::Invalid));
        let items = crate::acp::events::load_timeline_items(&timeline_path).unwrap();
        let display = items[0]
            .raw
            .as_ref()
            .and_then(|raw| raw.get("runtimeControlOutputDisplay"))
            .unwrap();
        assert_eq!(
            display
                .get("artifactName")
                .and_then(serde_json::Value::as_str),
            Some("node-result")
        );
        assert_eq!(
            display
                .get("parseStatus")
                .and_then(serde_json::Value::as_str),
            Some("invalid")
        );
    }

    fn attachment_test_workflow() -> ValidatedWorkflow {
        configured_test_workflow(None, None)
    }

    fn configured_test_workflow(
        model: Option<&str>,
        permission_mode: Option<&str>,
    ) -> ValidatedWorkflow {
        crate::dsl::validate_workflow(crate::dsl::WorkflowDsl {
            version: VERSION.to_string(),
            id: "workflow-001".to_string(),
            entry: "dev".to_string(),
            control: Default::default(),
            nodes: vec![NodeDsl::Worker(WorkerNode {
                dependencies: Vec::new(),
                id: "dev".to_string(),
                execution_slot_id: None,
                provider: Some("claude-acp".to_string()),
                model: model.map(str::to_string),
                profile: None,
                goal: Some("Do the work".to_string()),
                output: None,
                success_condition: None,
                permission_mode: permission_mode.map(str::to_string),
                auto_accept: false,
                config_options: Default::default(),
                manual_check: None,
                prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
            })],
            edges: vec![crate::dsl::EdgeDsl {
                from: "dev".to_string(),
                to: crate::dsl::END_NODE.to_string(),
                on: crate::dsl::EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            }],
        })
        .expect("workflow should validate")
    }

    fn attachment_test_round() -> RoundState {
        RoundState {
            version: VERSION.to_string(),
            id: "round-001".to_string(),
            run_id: "run-001".to_string(),
            index: 1,
            status: RunStatus::Running,
            outcome: None,
            trigger: crate::domain::RoundTrigger::Initial,
            started_at: "2026-07-01T00:00:00Z".to_string(),
            trace: Vec::new(),
            uuid: None,
        }
    }

    fn write_attachment_test_run(app: &App) {
        let task = crate::runtime::TaskState::new("task-001");
        crate::storage::write_json(&app.paths.task_file(&task.id), &task).unwrap();
        let run = crate::runtime::RunState {
            connection_specs: Vec::new(),
            version: VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            status: RunStatus::Running,
            outcome: None,
            started_at: "2026-07-01T00:00:00Z".to_string(),
            updated_at: "2026-07-01T00:00:00Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("dev".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
        };
        crate::storage::write_json(&app.paths.run_file("task-001", "run-001"), &run).unwrap();
    }

    fn trace_step(sequence: u32, node_id: &str, from_node_id: Option<&str>) -> RoundTraceStep {
        RoundTraceStep {
            sequence,
            node_id: node_id.to_string(),
            attempt_id: "attempt-001".to_string(),
            from_node_id: from_node_id.map(str::to_string),
            edge_outcome: from_node_id.map(|_| "success".to_string()),
            entered_at: format!("2026-07-01T00:00:0{sequence}Z"),
        }
    }

    fn traced_round(
        id: &str,
        index: u32,
        trigger: crate::domain::RoundTrigger,
        trace: Vec<RoundTraceStep>,
    ) -> RoundState {
        RoundState {
            version: VERSION.to_string(),
            id: id.to_string(),
            run_id: "run-001".to_string(),
            index,
            status: RunStatus::Running,
            outcome: None,
            trigger,
            started_at: "2026-07-01T00:00:00Z".to_string(),
            trace,
            uuid: None,
        }
    }

    #[test]
    fn new_round_predecessors_use_stable_prefix_and_current_round_only() {
        let round1 = traced_round(
            "round-001",
            1,
            crate::domain::RoundTrigger::Initial,
            vec![
                trace_step(1, "plan", None),
                trace_step(2, "dev", Some("plan")),
                trace_step(3, "accept", Some("dev")),
            ],
        );
        let round2 = traced_round(
            "round-002",
            2,
            crate::domain::RoundTrigger::NewRound,
            vec![
                trace_step(1, "dev", None),
                trace_step(2, "accept", Some("dev")),
            ],
        );
        let rounds = vec![round1, round2.clone()];

        let dev_predecessors = scoped_predecessor_trace_refs(
            &rounds,
            &round2,
            "dev",
            "attempt-001",
            WORKER_ENTRY_EDGES,
        );
        assert_eq!(dev_predecessors.len(), 1);
        assert_eq!(dev_predecessors[0].round_id, "round-001");
        assert_eq!(dev_predecessors[0].step.node_id, "plan");

        let accept_predecessors = scoped_predecessor_trace_refs(
            &rounds,
            &round2,
            "accept",
            "attempt-001",
            WORKER_ENTRY_EDGES,
        );
        let locators = accept_predecessors
            .iter()
            .map(|trace_ref| format!("{}/{}", trace_ref.round_id, trace_ref.step.node_id))
            .collect::<Vec<_>>();
        assert_eq!(locators, vec!["round-002/dev"]);
    }

    #[test]
    fn group_input_boundary_stops_at_the_owning_attempt_not_the_latest_visit() {
        let mut later_plan = trace_step(3, "plan", Some("group"));
        later_plan.attempt_id = "attempt-002".into();
        let mut later_group = trace_step(4, "group", Some("plan"));
        later_group.attempt_id = "attempt-002".into();
        let round = traced_round(
            "round-001",
            1,
            crate::domain::RoundTrigger::Initial,
            vec![
                trace_step(1, "plan", None),
                trace_step(2, "group", Some("plan")),
                later_plan,
                later_group,
            ],
        );
        let anchored = predecessor_edges(
            std::slice::from_ref(&round),
            &round,
            "group",
            "attempt-001",
            PARALLEL_ENTRY_EDGES,
        );
        assert_eq!(anchored.len(), 1);
        assert_eq!(
            (
                &*anchored[0].0.step.node_id,
                &*anchored[0].0.step.attempt_id,
                anchored[0].1.as_deref()
            ),
            ("plan", "attempt-001", Some("success"))
        );
    }

    #[test]
    fn new_round_entry_context_follows_retries_but_not_workflow_reentry() {
        let previous = traced_round(
            "round-001",
            1,
            crate::domain::RoundTrigger::Initial,
            vec![
                trace_step(1, "plan", None),
                trace_step(2, "dev", Some("plan")),
            ],
        );
        let mut retry = trace_step(2, "dev", Some("dev"));
        retry.attempt_id = "attempt-002".to_string();
        retry.edge_outcome = Some("retry".to_string());
        let mut another_retry = retry.clone();
        another_retry.sequence = 3;
        another_retry.attempt_id = "attempt-003".to_string();
        let mut reentry = trace_step(5, "dev", Some("accept"));
        reentry.attempt_id = "attempt-004".to_string();
        reentry.edge_outcome = Some("failure".to_string());
        let mut reentry_retry = retry.clone();
        reentry_retry.sequence = 6;
        reentry_retry.attempt_id = "attempt-005".to_string();
        let current = traced_round(
            "round-002",
            2,
            crate::domain::RoundTrigger::NewRound,
            // Sequence is authoritative even if the stored array is unordered.
            vec![
                another_retry,
                trace_step(1, "dev", None),
                retry,
                trace_step(4, "accept", Some("dev")),
                reentry,
                reentry_retry,
            ],
        );
        let rounds = vec![previous, current.clone()];
        for attempt in ["attempt-001", "attempt-002", "attempt-003"] {
            let contexts = scoped_predecessor_trace_refs(
                &rounds,
                &current,
                "dev",
                attempt,
                WORKER_ENTRY_EDGES,
            );
            assert_eq!(contexts[0].round_id, "round-001", "{attempt}");
            assert_eq!(contexts[0].step.node_id, "plan", "{attempt}");
        }
        for (node, attempt) in [
            ("accept", "attempt-001"),
            ("dev", "attempt-004"),
            ("dev", "attempt-005"),
            ("dev", "missing-attempt"),
        ] {
            let contexts =
                scoped_predecessor_trace_refs(&rounds, &current, node, attempt, WORKER_ENTRY_EDGES);
            assert!(
                contexts
                    .iter()
                    .all(|context| context.round_id == current.id)
            );
        }
        for (outcome, from) in [("failure", "dev"), ("retry", "other")] {
            let mut same_node_edge = current.clone();
            same_node_edge.trace.retain(|step| step.sequence <= 2);
            let step = same_node_edge
                .trace
                .iter_mut()
                .find(|step| step.sequence == 2)
                .unwrap();
            step.edge_outcome = Some(outcome.to_string());
            step.from_node_id = Some(from.to_string());
            let contexts = scoped_predecessor_trace_refs(
                &rounds,
                &same_node_edge,
                "dev",
                "attempt-002",
                WORKER_ENTRY_EDGES,
            );
            assert!(
                contexts
                    .iter()
                    .all(|context| context.round_id == current.id)
            );
        }
    }

    fn write_task_prompt_input(app: &App, task_id: &str) -> crate::provider::TaskPromptInput {
        let input = crate::provider::TaskPromptInput {
            inline_skills: Vec::new(),
            quotes: vec![crate::provider::UserPromptQuote {
                id: "quote-1".to_string(),
                text: "引用内容".to_string(),
                source: crate::provider::UserPromptQuoteSource::AgentMessage {
                    message_key: "answer-1".to_string(),
                },
            }],
            role: None,
            workspace_files: vec![crate::provider::PromptWorkspaceFileRef::Workspace {
                project_id: app.paths.project_id.clone(),
                relative_path: "src/lib.rs".to_string(),
            }],
        };
        crate::storage::write_json(&app.paths.task_prompt_input_file(task_id), &input).unwrap();
        input
    }

    #[test]
    fn continue_worker_invocation_uses_only_resume_attachments() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        write_attachment_test_run(&app);
        let task_id = "task-001";
        let task_input_dir = crate::app::task_inputs_dir(&app, task_id);
        std::fs::create_dir_all(task_input_dir.as_std_path()).unwrap();
        let original_input = task_input_dir.join("original.txt");
        std::fs::write(original_input.as_std_path(), "original").unwrap();
        let resume_input = temp.path().join("resume.txt");
        std::fs::write(&resume_input, "resume").unwrap();
        let resume_input = resume_input.to_string_lossy().to_string();
        write_task_prompt_input(&app, task_id);

        let invocation = build_worker_invocation(
            &app,
            task_id,
            &app.run_status(task_id, "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::Continue,
            Some(serde_json::json!({ "acpSessionId": "session-001" })),
            Some("continue".to_string()),
            Some("prompt-001".to_string()),
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            vec![resume_input.clone()],
            None,
            None,
        )
        .expect("invocation should build");

        assert_eq!(invocation.user_input_attachment_paths, vec![resume_input]);
        assert!(
            !invocation
                .user_input_attachment_paths
                .iter()
                .any(|path| path.ends_with("original.txt"))
        );
        assert!(invocation.task_input_attachment_paths.is_empty());
        assert!(invocation.task_prompt_input.is_empty());
        assert!(invocation.workspace_file_roots.is_empty());
    }

    #[test]
    fn continue_worker_invocation_takes_session_snapshot_after_new_session_rollback() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root.clone(), crate::config::RuntimeConfig::default());
        write_attachment_test_run(&app);
        let snapshot = repo_root.join("source-attempt").join("acp.snapshot.json");
        crate::storage::write_json(
            &snapshot,
            &serde_json::json!({
                "adapterId": "npx",
                "adapterDisplayName": "Codex",
                "cwd": repo_root.as_str(),
                "sessionId": "session-001",
                "createdAt": "1792113902Z",
                "updatedAt": "1792113940Z",
                "restored": false,
                "stopReason": "end_turn",
                "capabilities": {},
                "configOptionOverrides": { "effort": "high" },
            }),
        )
        .unwrap();
        let workflow = configured_test_workflow(Some("deepseek-flash"), Some("bypassPermissions"));
        let build = |session_id: &str| {
            build_worker_invocation(
                &app,
                "task-001",
                &app.run_status("task-001", "run-001").unwrap(),
                &attachment_test_round(),
                "attempt-001",
                &workflow,
                "dev",
                SessionMode::Continue,
                Some(serde_json::json!({
                    "acpSessionId": session_id,
                    "snapshotFile": snapshot.as_str(),
                })),
                Some("continue".to_string()),
                Some("prompt-001".to_string()),
                None,
                PromptVisibility::Visible,
                UserPromptRenderMode::UserMessage,
                Vec::new(),
                None,
                None,
            )
            .expect("invocation should build")
        };

        let resumed = build("session-001");
        assert_eq!(resumed.model, None);
        assert_eq!(resumed.permission_mode, None);
        assert_eq!(
            resumed.config_options,
            std::collections::BTreeMap::from([("effort".to_string(), "high".to_string())])
        );

        // A snapshot that belongs to another session is not this session's fact.
        let foreign = build("session-other");
        assert_eq!(foreign.model, None);
        assert!(foreign.config_options.is_empty());
    }

    #[test]
    fn new_worker_invocation_uses_task_input_attachments() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        write_attachment_test_run(&app);
        let task_id = "task-001";
        let task_input_dir = crate::app::task_inputs_dir(&app, task_id);
        std::fs::create_dir_all(task_input_dir.as_std_path()).unwrap();
        let original_input = task_input_dir.join("original.txt");
        std::fs::write(original_input.as_std_path(), "original").unwrap();
        let task_prompt_input = write_task_prompt_input(&app, task_id);

        let invocation = build_worker_invocation(
            &app,
            task_id,
            &app.run_status(task_id, "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::RequirementTask,
            vec!["ignored-on-new.txt".to_string()],
            None,
            None,
        )
        .expect("invocation should build");

        assert_eq!(
            invocation.task_input_attachment_paths,
            vec![original_input.to_string()]
        );
        assert!(invocation.user_input_attachment_paths.is_empty());
        // Quotes and workspace files travel with the task inputs to every new session.
        assert_eq!(invocation.task_prompt_input, task_prompt_input);
        assert!(!invocation.workspace_file_roots.is_empty());
        assert_eq!(
            invocation.turn_control_mode,
            TurnControlMode::RuntimeControlled
        );
    }

    #[test]
    fn upstream_token_resolution_appends_hidden_section_and_strips_token() {
        use std::sync::Mutex;

        struct RecordingResolver {
            replacement: &'static str,
            calls: Mutex<Vec<(String, String)>>,
        }
        impl crate::app::upstream::UpstreamOutputResolver for RecordingResolver {
            fn resolve_upstream_output(
                &self,
                task_id: &str,
                node_id: &str,
            ) -> Result<String, crate::app::upstream::UpstreamResolveError> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((task_id.to_string(), node_id.to_string()));
                Ok(self.replacement.to_string())
            }
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let resolver = std::sync::Arc::new(RecordingResolver {
            replacement: "「上游交付说明：部署地址 https://t.example.com（父 issue in_progress）」",
            calls: Mutex::new(Vec::new()),
        });
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default())
            .with_upstream_output_resolver(resolver.clone());
        write_attachment_test_run(&app);
        let mut workflow = attachment_test_workflow();
        let NodeDsl::Worker(worker) = &mut workflow.raw.nodes[0] else {
            panic!("expected worker node");
        };
        worker.goal = Some(
            "基于 $upstream.completion-output 开始回归测试，再次参考 $upstream.completion-output"
                .to_string(),
        );
        workflow
            .nodes_by_id
            .insert("dev".to_string(), workflow.raw.nodes[0].clone());

        let invocation = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &workflow,
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");

        // 正文令牌全部移除（多处出现一并清除，不留残余）。
        assert_eq!(
            invocation.task_instruction.as_deref(),
            Some("基于  开始回归测试，再次参考 ")
        );
        // 解析结果作为「上游交付说明」隐式隐藏区段追加（随首条 prompt 隐藏运行上下文下发，
        // 会话内可展开审计——不再内联进 system prompt 的角色正文）。
        let section = invocation
            .extra_hidden_sections
            .iter()
            .find(|section| section.title == crate::app::upstream::UPSTREAM_HIDDEN_SECTION_TITLE)
            .expect("upstream hidden section appended");
        assert_eq!(
            section.content,
            "「上游交付说明：部署地址 https://t.example.com（父 issue in_progress）」"
        );
        assert_eq!(
            resolver.calls.lock().unwrap().as_slice(),
            [("task-001".to_string(), "dev".to_string())]
        );
    }

    #[test]
    fn upstream_token_on_continue_session_strips_without_resolving() {
        use std::sync::Mutex;

        struct RefusingResolver {
            calls: Mutex<Vec<(String, String)>>,
        }
        impl crate::app::upstream::UpstreamOutputResolver for RefusingResolver {
            fn resolve_upstream_output(
                &self,
                task_id: &str,
                node_id: &str,
            ) -> Result<String, crate::app::upstream::UpstreamResolveError> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((task_id.to_string(), node_id.to_string()));
                Err(crate::app::upstream::UpstreamResolveError::Timeout)
            }
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let resolver = std::sync::Arc::new(RefusingResolver {
            calls: Mutex::new(Vec::new()),
        });
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default())
            .with_upstream_output_resolver(resolver.clone());
        write_attachment_test_run(&app);
        let mut workflow = attachment_test_workflow();
        let NodeDsl::Worker(worker) = &mut workflow.raw.nodes[0] else {
            panic!("expected worker node");
        };
        worker.goal = Some("参考 $upstream.completion-output 继续执行".into());
        workflow
            .nodes_by_id
            .insert("dev".to_string(), workflow.raw.nodes[0].clone());

        // Continue 回合：快照已随 session 首条 prompt 存在，不重新解析（解析器不可达也不报错），
        // 令牌仍要移除（避免字面令牌泄漏进 prompt）。
        let invocation = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &workflow,
            "dev",
            SessionMode::Continue,
            Some(serde_json::json!({ "acpSessionId": "session-001" })),
            Some("continue".to_string()),
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");

        assert_eq!(
            invocation.task_instruction.as_deref(),
            Some("参考  继续执行")
        );
        assert!(invocation
            .extra_hidden_sections
            .iter()
            .all(|section| section.title != crate::app::upstream::UPSTREAM_HIDDEN_SECTION_TITLE));
        assert!(resolver.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn upstream_token_without_resolver_fails_structured() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        write_attachment_test_run(&app);
        let mut workflow = attachment_test_workflow();
        let NodeDsl::Worker(worker) = &mut workflow.raw.nodes[0] else {
            panic!("expected worker node");
        };
        worker.goal = Some("等待 $upstream.completion-output 注入".into());
        workflow
            .nodes_by_id
            .insert("dev".to_string(), workflow.raw.nodes[0].clone());

        let error = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &workflow,
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )
        .expect_err("build must fail without a resolver");

        assert!(
            error.to_string().contains("resolver is not installed"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn upstream_resolver_never_invoked_without_token() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingResolver(AtomicUsize);
        impl crate::app::upstream::UpstreamOutputResolver for CountingResolver {
            fn resolve_upstream_output(
                &self,
                _task_id: &str,
                _node_id: &str,
            ) -> Result<String, crate::app::upstream::UpstreamResolveError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok("unused".to_string())
            }
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let resolver = std::sync::Arc::new(CountingResolver(AtomicUsize::new(0)));
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default())
            .with_upstream_output_resolver(resolver.clone());
        write_attachment_test_run(&app);

        let invocation = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");

        assert_eq!(invocation.task_instruction.as_deref(), Some("Do the work"));
        assert_eq!(resolver.0.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn direct_raw_agent_first_turn_is_non_runtime_controlled() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        write_attachment_test_run(&app);
        let mut workflow = attachment_test_workflow();
        let NodeDsl::Worker(worker) = &mut workflow.raw.nodes[0] else {
            panic!("expected worker node");
        };
        worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
        workflow
            .nodes_by_id
            .insert("dev".to_string(), workflow.raw.nodes[0].clone());

        let invocation = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &workflow,
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::RequirementTask,
            Vec::new(),
            None,
            None,
        )
        .expect("direct invocation should build");

        assert_eq!(
            invocation.turn_control_mode,
            TurnControlMode::NonRuntimeControlled
        );
    }

    #[test]
    fn first_prompt_hidden_sections_load_on_new_only() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        write_attachment_test_run(&app);
        let task_id = "task-001";
        let sections = vec![crate::provider::PromptHiddenSection {
            title: "Gold Band remote task context".to_string(),
            content: "completion protocol".to_string(),
        }];
        let sections_file = app.paths.first_prompt_hidden_sections_file(task_id);
        std::fs::create_dir_all(sections_file.parent().unwrap().as_std_path()).unwrap();
        crate::storage::write_json(&sections_file, &sections).unwrap();

        let invocation_new = build_worker_invocation(
            &app,
            task_id,
            &app.run_status(task_id, "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::RequirementTask,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");
        assert_eq!(invocation_new.extra_hidden_sections.len(), 1);
        assert_eq!(
            invocation_new.extra_hidden_sections[0].title,
            "Gold Band remote task context"
        );
        assert!(
            invocation_new.extra_hidden_sections[0]
                .content
                .contains("completion protocol")
        );

        // Continue（追问 / 续跑）不重放首条区段。
        let invocation_continue = build_worker_invocation(
            &app,
            task_id,
            &app.run_status(task_id, "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::Continue,
            Some(serde_json::json!({ "acpSessionId": "session-001" })),
            Some("continue".to_string()),
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");
        assert!(invocation_continue.extra_hidden_sections.is_empty());

        // 策略层直接断言：该策略是 workflow 面与 AI-DYNAMIC 面的共同入口
        //（`build_dynamic_worker_invocation` 同样调用它），因此 New/Continue 的语义在此固化。
        assert_eq!(
            first_prompt_hidden_sections(&app, task_id, SessionMode::New).len(),
            1
        );
        assert!(first_prompt_hidden_sections(&app, task_id, SessionMode::Continue).is_empty());

        // fail-open：文件损坏 → 空区段，不阻断执行。
        std::fs::write(sections_file.as_std_path(), "not json").unwrap();
        assert!(load_first_prompt_hidden_sections(&app, task_id).is_empty());
    }

    #[test]
    fn forge_sessions_carry_the_baseline_spec_on_every_turn() {
        use crate::app::forge_service::{CreateForgeTaskInput, FORGE_BASELINE_SECTION_TITLE};
        use crate::forge::spec::{
            ForgeSpec, ForgeStage, ForgeWorkflow, OnFailure, SPEC_VERSION, StageOutputKind,
            StageRole,
        };

        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        let baseline = ForgeSpec {
            revision: 0,
            spec_version: SPEC_VERSION.to_string(),
            name: Some("接口开发".to_string()),
            intent: "从会话到工作流".to_string(),
            source_skills: vec![],
            workflows: vec![ForgeWorkflow {
                id: String::new(),
                parallel_groups: vec![],
                name: "接口开发".to_string(),
                stages: vec![ForgeStage {
                    dependencies: Vec::new(),
                    id: Some("s1".to_string()),
                    role: StageRole::Dev,
                    role_definition: None,
                    profile_id: None,
                    goal: "<输入>会话上下文\n<产出>结构化产物\n<边界>不做部署\n<验收>产物过 schema"
                        .into(),
                    artifact: Some("result".to_string()),
                    output_kind: StageOutputKind::Json,
                    schema_hint: None,
                    success_condition: Some("$.ok == true".to_string()),
                    on_failure: OnFailure::Retry,
                    manual_check: false,
                }],
            }],
            open_questions: vec![],
        };
        let forge_task = |initial_spec: Option<ForgeSpec>, title: &str| {
            app.create_forge_task(CreateForgeTaskInput {
                title: Some(title.to_string()),
                requirement_content: "把这个流程铸造成工作流".to_string(),
                agent_type: "claude-acp".to_string(),
                workflow: None,
                initial_spec,
            })
            .expect("forge task")
            .task
            .id
        };
        let with_baseline = forge_task(Some(baseline), "有基线的铸造会话");
        let without_baseline = forge_task(None, "尚无基线的铸造会话");
        // 普通任务：与铸造会话同构，只是不带 Forge 来源标记。
        let mut ordinary_state = app.task_show(&with_baseline).expect("forge task state");
        ordinary_state.id = "task-ordinary".to_string();
        ordinary_state.origin = None;
        crate::storage::write_json(&app.paths.task_file(&ordinary_state.id), &ordinary_state)
            .unwrap();
        let ordinary = ordinary_state.id;
        for task_id in [&with_baseline, &without_baseline, &ordinary] {
            let run = run_state_for(task_id);
            std::fs::create_dir_all(app.paths.task_dir(task_id).as_std_path()).unwrap();
            crate::storage::write_json(&app.paths.run_file(task_id, "run-001"), &run).unwrap();
        }

        let baseline_sections = |task_id: &str, mode: SessionMode| {
            build_worker_invocation(
                &app,
                task_id,
                &app.run_status(task_id, "run-001").unwrap(),
                &attachment_test_round(),
                "attempt-001",
                &attachment_test_workflow(),
                "dev",
                mode,
                mode_session(mode),
                Some("继续".to_string()),
                None,
                None,
                PromptVisibility::Visible,
                if mode == SessionMode::New {
                    UserPromptRenderMode::RequirementTask
                } else {
                    UserPromptRenderMode::UserMessage
                },
                Vec::new(),
                None,
                None,
            )
            .expect("invocation should build")
            .extra_hidden_sections
            .into_iter()
            .filter(|section| section.title == FORGE_BASELINE_SECTION_TITLE)
            .collect::<Vec<_>>()
        };

        // 有存档的铸造会话：首条消息与追问都带基线（修改存量工作流的会话首轮就要看到它）。
        for mode in [SessionMode::New, SessionMode::Continue] {
            let sections = baseline_sections(&with_baseline, mode);
            assert_eq!(sections.len(), 1, "baseline missing on {mode:?}");
            let content = &sections[0].content;
            assert!(content.contains("当前基线 Spec"), "{content}");
            assert!(content.contains("\"id\":\"s1\""), "{content}");
            assert!(content.contains("<边界>不做部署"), "{content}");
        }
        // 尚无存档、非 Forge 任务：不注入。
        for (task_id, mode) in [
            (&without_baseline, SessionMode::New),
            (&without_baseline, SessionMode::Continue),
            (&ordinary, SessionMode::New),
            (&ordinary, SessionMode::Continue),
        ] {
            assert!(
                baseline_sections(task_id, mode).is_empty(),
                "unexpected baseline for {task_id} on {mode:?}"
            );
        }
    }

    /// 为一次已启动的 attempt 落齐运行态文件（run / 工作流快照 / round / node），
    /// 供直接走 `prepare_acp_prompt_for_attempt` 的测试使用。
    fn seed_started_attempt(app: &App, task_id: &str) {
        let workflow = attachment_test_workflow();
        std::fs::create_dir_all(app.paths.task_dir(task_id).as_std_path()).unwrap();
        crate::storage::write_json(
            &app.paths.run_file(task_id, "run-001"),
            &run_state_for(task_id),
        )
        .unwrap();
        crate::storage::write_json(
            &app.paths.workflow_snapshot_file(task_id, "run-001"),
            &workflow.raw,
        )
        .unwrap();
        crate::storage::write_json(
            &app.paths.round_file(task_id, "run-001", "round-001"),
            &attachment_test_round(),
        )
        .unwrap();
        crate::storage::write_json(
            &app.paths
                .node_file(task_id, "run-001", "round-001", "dev", "attempt-001"),
            &NodeState {
                version: VERSION.to_string(),
                acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
                node_id: "dev".to_string(),
                node_type: crate::domain::NodeType::Worker,
                run_id: "run-001".to_string(),
                round_id: "round-001".to_string(),
                attempt_id: "attempt-001".to_string(),
                status: RunStatus::Running,
                outcome: None,
                started_at: "2026-07-01T00:00:00Z".to_string(),
                finished_at: None,
                manual_check_pending: false,
                runtime_execution_id: None,
                resolved_config: std::collections::BTreeMap::from([(
                    "provider".to_string(),
                    serde_json::json!("claude-acp"),
                )]),
                uuid: None,
            },
        )
        .unwrap();
    }

    #[test]
    fn forge_follow_up_prompts_carry_the_baseline_through_the_direct_entry() {
        use crate::app::forge_service::CreateForgeTaskInput;
        use crate::forge::spec::{
            ForgeSpec, ForgeStage, ForgeWorkflow, OnFailure, SPEC_VERSION, StageOutputKind,
            StageRole,
        };

        // 真机回归：Direct 会话的追问不走首次执行的装配路径，而是
        // `prepare_acp_prompt_for_attempt`——它在装配后会清空任务级隐藏区段，基线 Spec
        // 曾因此只在首条消息上送达，模型在修正轮里看不到「当前基线 Spec」。
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        let baseline = ForgeSpec {
            revision: 0,
            spec_version: SPEC_VERSION.to_string(),
            name: Some("接口开发".to_string()),
            intent: "从会话到工作流".to_string(),
            source_skills: vec![],
            workflows: vec![ForgeWorkflow {
                id: String::new(),
                parallel_groups: vec![],
                name: "接口开发".to_string(),
                stages: vec![ForgeStage {
                    dependencies: Vec::new(),
                    id: Some("s1".to_string()),
                    role: StageRole::Dev,
                    role_definition: None,
                    profile_id: None,
                    goal: "<输入>会话上下文\n<产出>结构化产物\n<边界>不做部署\n<验收>产物过 schema"
                        .into(),
                    artifact: Some("result".to_string()),
                    output_kind: StageOutputKind::Json,
                    schema_hint: None,
                    success_condition: Some("$.ok == true".to_string()),
                    on_failure: OnFailure::Retry,
                    manual_check: false,
                }],
            }],
            open_questions: vec![],
        };
        let forge_task = |initial_spec: Option<ForgeSpec>, title: &str| {
            app.create_forge_task(CreateForgeTaskInput {
                title: Some(title.to_string()),
                requirement_content: "把这个流程铸造成工作流".to_string(),
                agent_type: "claude-acp".to_string(),
                workflow: None,
                initial_spec,
            })
            .expect("forge task")
            .task
            .id
        };
        let with_baseline = forge_task(Some(baseline), "有基线的铸造会话");
        let without_baseline = forge_task(None, "尚无基线的铸造会话");
        let mut ordinary_state = app.task_show(&with_baseline).expect("forge task state");
        ordinary_state.id = "task-ordinary".to_string();
        ordinary_state.origin = None;
        crate::storage::write_json(&app.paths.task_file(&ordinary_state.id), &ordinary_state)
            .unwrap();
        for task_id in [&with_baseline, &without_baseline, &ordinary_state.id] {
            seed_started_attempt(&app, task_id);
        }

        let follow_up = |task_id: &str| {
            app.prepare_acp_prompt_for_attempt(
                task_id,
                "run-001",
                "round-001",
                "dev",
                "attempt-001",
                "把第一阶段的边界改一下".to_string(),
                None,
                None,
            )
            .expect("follow-up prompt should build")
            .prompt
            .user_prompt
        };

        let prompt = follow_up(&with_baseline);
        assert!(prompt.contains("把第一阶段的边界改一下"));
        // 基线在追问里以隐藏区段送达：引导语 + 当前存档（含 stage id 与目标）。
        assert!(prompt.contains("当前基线 Spec"), "{prompt}");
        assert!(prompt.contains("\"id\":\"s1\""), "{prompt}");
        assert!(prompt.contains("<边界>不做部署"), "{prompt}");
        // 尚无存档的铸造会话、普通会话：不注入。
        assert!(!follow_up(&without_baseline).contains("当前基线 Spec"));
        assert!(!follow_up(&ordinary_state.id).contains("当前基线 Spec"));

        // A legacy oversized draft is still readable, but no follow-up may reach the
        // model with a missing or truncated baseline. An ordinary task never uses it.
        let archive = crate::forge::archive::spec_archive_path(&app.paths.task_dir(&with_baseline));
        let mut large: serde_json::Value = crate::storage::read_json(&archive).unwrap();
        large["intent"] = "x".repeat(128 * 1024).into();
        crate::storage::write_json(&archive, &large).unwrap();
        assert!(app.forge_spec(&with_baseline).unwrap().is_some());
        let result = app.prepare_acp_prompt_for_attempt(
            &with_baseline,
            "run-001",
            "round-001",
            "dev",
            "attempt-001",
            "go".to_string(),
            None,
            None,
        );
        assert_eq!(
            result
                .err()
                .unwrap()
                .downcast_ref::<crate::forge::ForgeError>()
                .unwrap()
                .code(),
            "forge/baseline-too-large"
        );
        let unrelated =
            crate::forge::archive::spec_archive_path(&app.paths.task_dir(&ordinary_state.id));
        crate::storage::write_json(&unrelated, &large).unwrap();
        assert!(!follow_up(&ordinary_state.id).contains("当前基线 Spec"));
    }

    #[test]
    fn forge_sessions_work_in_an_app_owned_workspace_while_the_project_stays_the_resolution_root() {
        use crate::app::forge_service::CreateForgeTaskInput;

        // The generation agent must not run inside the project: there it would auto-load the
        // project's CLAUDE.md, .claude/ and .mcp.json. Its session cwd is an app-owned directory
        // holding nothing but a README; everything the host resolves for it (quoted workspace
        // files, skills) still resolves against the project, and no ambient MCP server reaches it.
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default());
        let forge = app
            .create_forge_task(CreateForgeTaskInput {
                title: Some("铸造会话".to_string()),
                requirement_content: "把这个流程铸造成工作流".to_string(),
                agent_type: "claude-acp".to_string(),
                workflow: None,
                initial_spec: None,
            })
            .expect("forge task")
            .task
            .id;
        // Same shape, different origin: an ordinary task and a trial of a generated workflow
        // both keep working in the project with the ordinary MCP set.
        let mut trial_state = app.task_show(&forge).expect("forge task state");
        trial_state.id = "task-trial".to_string();
        trial_state.origin = Some(crate::runtime::TaskOrigin::ForgeTrial);
        let trial = trial_state.id.clone();
        crate::storage::write_json(&app.paths.task_file(&trial), &trial_state).unwrap();
        let mut ordinary_state = app.task_show(&forge).expect("forge task state");
        ordinary_state.id = "task-ordinary".to_string();
        ordinary_state.origin = None;
        let ordinary = ordinary_state.id.clone();
        crate::storage::write_json(&app.paths.task_file(&ordinary), &ordinary_state).unwrap();
        for task_id in [&forge, &trial, &ordinary] {
            seed_started_attempt(&app, task_id);
        }

        let prepared = app
            .prepare_acp_prompt_for_attempt(
                &forge,
                "run-001",
                "round-001",
                "dev",
                "attempt-001",
                "继续".to_string(),
                None,
                None,
            )
            .expect("forge follow-up prompt should build");
        let forge_workspace = app.paths.forge_workspace_dir();
        assert_eq!(prepared.session_workspace_dir, forge_workspace);
        assert!(
            forge_workspace.is_dir(),
            "the workspace is created on first use"
        );
        assert!(
            forge_workspace.join("README.md").is_file(),
            "a README is the workspace's only content"
        );
        assert!(!forge_workspace.join(".claude").exists());
        assert_eq!(prepared.adapter_workspace_dir, app.paths.repo_root);
        assert_eq!(prepared.workspace_resolution_dir, app.paths.repo_root);
        assert!(
            prepared.mcp_servers.is_empty(),
            "generation turns carry no MCP servers"
        );

        for task_id in [&trial, &ordinary] {
            let prepared = app
                .prepare_acp_prompt_for_attempt(
                    task_id,
                    "run-001",
                    "round-001",
                    "dev",
                    "attempt-001",
                    "继续".to_string(),
                    None,
                    None,
                )
                .expect("follow-up prompt should build");
            assert_eq!(
                prepared.session_workspace_dir, app.paths.repo_root,
                "{task_id}"
            );
            assert_eq!(
                prepared.workspace_resolution_dir, app.paths.repo_root,
                "{task_id}"
            );
        }
    }

    fn mode_session(mode: SessionMode) -> Option<serde_json::Value> {
        (mode == SessionMode::Continue)
            .then(|| serde_json::json!({ "acpSessionId": "session-001" }))
    }

    fn run_state_for(task_id: &str) -> crate::runtime::RunState {
        crate::runtime::RunState {
            connection_specs: Vec::new(),
            version: VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: task_id.to_string(),
            task_uuid: None,
            status: RunStatus::Running,
            outcome: None,
            started_at: "2026-07-01T00:00:00Z".to_string(),
            updated_at: "2026-07-01T00:00:00Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("dev".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
        }
    }

    /// 桩协议解析器：恒返回指定身份区段（记录调用，验证注入路径与加载策略）。
    struct StubProtocolResolver {
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl crate::app::upstream::CompletionProtocolSectionResolver for StubProtocolResolver {
        fn completion_protocol_section(
            &self,
            _task_id: &str,
            _node_id: &str,
            designation: crate::app::upstream::CompletionProtocolDesignation,
        ) -> Option<crate::provider::PromptHiddenSection> {
            self.calls
                .lock()
                .unwrap()
                .push(designation.as_str().to_string());
            Some(crate::provider::PromptHiddenSection {
                title: "Gold Band remote task protocol".to_string(),
                content: format!("stub {}", designation.as_str()),
            })
        }
    }

    #[test]
    fn completion_protocol_designation_injected_on_new_only() {
        // M5-cg 产出侧门禁（workflow 面）：fixture 工作流的 "dev" 节点出边指向 $end（sink）→
        // Final 指定；装配 New 时经解析器注入按节点协议区段，Continue 回合不重放。
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 temp path");
        let app = App::with_config(repo_root, crate::config::RuntimeConfig::default())
            .with_completion_protocol_section_resolver(std::sync::Arc::new(StubProtocolResolver {
                calls: std::sync::Mutex::new(Vec::new()),
            }));
        write_attachment_test_run(&app);

        let invocation_new = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::New,
            None,
            None,
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::RequirementTask,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");
        assert!(
            invocation_new
                .extra_hidden_sections
                .iter()
                .any(|section| section.content == "stub final")
        );

        // Continue（追问 / 续跑）不注入按节点协议区段（与首条冻结区段策略一致）。
        let invocation_continue = build_worker_invocation(
            &app,
            "task-001",
            &app.run_status("task-001", "run-001").unwrap(),
            &attachment_test_round(),
            "attempt-001",
            &attachment_test_workflow(),
            "dev",
            SessionMode::Continue,
            Some(serde_json::json!({ "acpSessionId": "session-001" })),
            Some("continue".to_string()),
            None,
            None,
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )
        .expect("invocation should build");
        assert!(
            invocation_continue
                .extra_hidden_sections
                .iter()
                .all(|section| !section.content.starts_with("stub "))
        );
    }
}
