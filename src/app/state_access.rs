use anyhow::{Result, anyhow};

use crate::dsl::WorkflowDsl;
use crate::runtime::{
    NodeState, RoundState, RunState, RuntimeAttemptLocator, canonical_trace_for_round,
    write_node_state,
};
use crate::storage::{read_json, write_json};

use super::App;
use super::attempt_runtime_state_lock;

pub(crate) fn refresh_runtime_execution_if_current(
    app: &App,
    task_id: &str,
    run: &mut RunState,
    round_id: &str,
    node_id: &str,
    attempt_id: &str,
    expected_execution_id: Option<&str>,
) -> Result<bool> {
    let state_lock =
        attempt_runtime_state_lock(app, task_id, &run.id, round_id, node_id, attempt_id);
    let _guard = state_lock
        .lock()
        .map_err(|_| anyhow!("attempt runtime state lock poisoned"))?;
    let durable_run: RunState = read_json(&app.paths.run_file(task_id, &run.id))?;
    let durable_node: NodeState = read_json(
        &app.paths
            .node_file(task_id, &run.id, round_id, node_id, attempt_id),
    )?;
    if durable_run.is_sealed()
        || durable_run.status != crate::domain::RunStatus::Running
        || durable_run.current_round.as_deref() != Some(round_id)
        || durable_run.current_node.as_deref() != Some(node_id)
        || durable_run.current_attempt.as_deref() != Some(attempt_id)
        || durable_node.runtime_execution_id.as_deref() != expected_execution_id
    {
        return Ok(false);
    }
    if durable_run.execution.revision > run.execution.revision {
        run.execution = durable_run.execution;
        run.updated_at = durable_run.updated_at;
    }
    Ok(true)
}

pub(crate) fn current_attempt_state(
    app: &App,
    task_id: &str,
    run: &RunState,
) -> Result<(RoundState, NodeState)> {
    let round_id = run
        .current_round
        .as_ref()
        .ok_or_else(|| anyhow!("run has no current round"))?;
    let node_id = run
        .current_node
        .as_ref()
        .ok_or_else(|| anyhow!("run has no current node"))?;
    let attempt_id = run
        .current_attempt
        .as_ref()
        .ok_or_else(|| anyhow!("run has no current attempt"))?;
    let mut round: RoundState = read_json(&app.paths.round_file(task_id, &run.id, round_id))?;
    round.trace = canonical_trace_for_round(run, std::slice::from_ref(&round), &round)?;
    let node: NodeState = read_json(
        &app.paths
            .node_file(task_id, &run.id, round_id, node_id, attempt_id),
    )?;
    Ok((round, node))
}

pub(crate) fn load_run_workflow(app: &App, task_id: &str, run_id: &str) -> Result<WorkflowDsl> {
    crate::execution_plan::load_workflow_projection(&app.paths, task_id, run_id)
        .map_err(|error| anyhow!(error))
}

/// True when the anyhow error wraps a std::io NotFound (the "run.json does
/// not exist yet" case, legal on a first persist from a test harness).
/// 【P3-9】Every other read failure must be observable, not silently folded
/// into the same in-memory fallback.
fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|io_error| io_error.kind() == std::io::ErrorKind::NotFound)
}

pub(crate) fn persist_runtime_state(
    app: &App,
    task_id: &str,
    run: &RunState,
    round: &RoundState,
    node: &NodeState,
) -> Result<()> {
    // Commit the node outcome before publishing any Runtime transition that
    // may point at a successor. This is the aggregate's crash-consistency
    // boundary across the three atomic JSON files.
    write_node_state(
        &app.paths
            .node_file(task_id, &run.id, &round.id, &node.node_id, &node.attempt_id),
        node,
    )?;
    write_json(&app.paths.round_file(task_id, &run.id, &round.id), round)?;
    // 【05】连接绑定不经 worker 快照管理（bind/unbind API 与 launch 前的预选都
    // 直接落盘），worker 内存里的 run 是绑定前加载的——整体回写会把用户 mid-run
    // 的绑定冲掉。磁盘上的 durable 值是权威：同一把 file lock 内现读并带入后再
    // 回写（读写同锁，bind/unbind 无法插入），绑定变更得以存活。
    //
    // 【P2-3】互斥范围边界：本保护只覆盖 persist_runtime_state 这一条整体回写
    // 路径。run.json 还有多个不参与 file lock 的生产读-改-写者（transition_execution、
    // pause/pause_attempt、run_list reconcile、orchestrator/node_executor 的状态
    // 回写等）——bind 在它们「读 run.json」与「写回」之间插入时，回写仍可能不含
    // 新 binding。窗口为毫秒级且这些写者通常基于现读磁盘（specs 大概率不丢），但
    // 并非零风险；若要彻底关闭需把全部写者收进同一把锁（后续轮次）。
    let run_path = app.paths.run_file(task_id, &run.id);
    crate::storage::with_file_lock(&run_path, || {
        // 【P3-9】「文件不存在」（全新 run 未落盘，部分测试 harness 的合法首次
        // persist）回退内存值；其他读取错误（权限/IO/损坏）不再静默吞掉——
        // 回退内存值可能把 mid-run 绑定冲掉，至少要可观测。
        let durable_specs = match read_json::<RunState>(&run_path) {
            Ok(durable) => durable.connection_specs,
            Err(error) if is_not_found(&error) => run.connection_specs.clone(),
            Err(error) => {
                tracing::warn!(
                    target: "gold_band::app::state_access",
                    run_id = %run.id,
                    "run.json unreadable while persisting runtime state; falling back to in-memory specs ({error:#})"
                );
                run.connection_specs.clone()
            }
        };
        let mut persisted = run.clone();
        persisted.connection_specs = durable_specs;
        write_json(&run_path, &persisted)
    })?;
    Ok(())
}

fn execution_locator_belongs_to_outer_attempt(
    locator: Option<&RuntimeAttemptLocator>,
    round_id: &str,
    node_id: &str,
    attempt_id: &str,
) -> bool {
    let Some(locator) = locator else {
        return false;
    };
    if locator.round_id != round_id {
        return false;
    }
    match (&locator.outer_node_id, &locator.outer_attempt_id) {
        (Some(outer_node_id), Some(outer_attempt_id)) => {
            outer_node_id == node_id && outer_attempt_id == attempt_id
        }
        (None, None) => locator.node_id == node_id && locator.attempt_id == attempt_id,
        _ => false,
    }
}

/// Persists a Runtime-controlled attempt only while its durable execution
/// identity is still current. The same short lock is used by stop and failure
/// convergence, making the identity comparison and state write one operation.
pub(crate) fn persist_runtime_state_if_execution_current(
    app: &App,
    task_id: &str,
    run: &mut RunState,
    round: &RoundState,
    node: &NodeState,
) -> Result<bool> {
    let expected_execution_id = node.runtime_execution_id.clone();
    persist_runtime_state_if_expected_execution_current(
        app,
        task_id,
        run,
        round,
        node,
        expected_execution_id.as_deref(),
    )
}

pub(crate) fn persist_runtime_state_if_expected_execution_current(
    app: &App,
    task_id: &str,
    run: &mut RunState,
    round: &RoundState,
    node: &NodeState,
    expected_execution_id: Option<&str>,
) -> Result<bool> {
    let state_lock = attempt_runtime_state_lock(
        app,
        task_id,
        &run.id,
        &round.id,
        &node.node_id,
        &node.attempt_id,
    );
    let _guard = state_lock
        .lock()
        .map_err(|_| anyhow!("attempt runtime state lock poisoned"))?;
    if app.run_status(task_id, &run.id)?.is_sealed() {
        return Ok(false);
    }
    let Some(execution_id) = expected_execution_id else {
        persist_runtime_state(app, task_id, run, round, node)?;
        return Ok(true);
    };
    let node_path =
        app.paths
            .node_file(task_id, &run.id, &round.id, &node.node_id, &node.attempt_id);
    let current: NodeState = read_json(&node_path)?;
    if current.runtime_execution_id.as_deref() != Some(execution_id) {
        return Ok(false);
    }
    let durable_run: RunState = read_json(&app.paths.run_file(task_id, &run.id))?;
    if durable_run.is_sealed()
        || durable_run.status != crate::domain::RunStatus::Running
        || durable_run.current_round != run.current_round
        || durable_run.current_node != run.current_node
        || durable_run.current_attempt != run.current_attempt
        || !execution_locator_belongs_to_outer_attempt(
            durable_run.execution.locator.as_ref(),
            &round.id,
            &node.node_id,
            &node.attempt_id,
        )
        || !execution_locator_belongs_to_outer_attempt(
            run.execution.locator.as_ref(),
            &round.id,
            &node.node_id,
            &node.attempt_id,
        )
    {
        return Ok(false);
    }
    // Provider callbacks advance the authoritative durable execution phase.
    // Preserve that monotonic phase/revision when the orchestrator commits the
    // node result instead of overwriting it with its older in-memory snapshot.
    if durable_run.execution.revision > run.execution.revision {
        run.execution = durable_run.execution;
        run.updated_at = durable_run.updated_at;
    }
    persist_runtime_state(app, task_id, run, round, node)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ConnectionAuthMethod;
    use crate::domain::{NodeOutcome, NodeType, RunStatus, VERSION};
    use crate::runtime::{NodeState, RuntimeExecutionState};
    use camino::Utf8PathBuf;

    fn persist_harness() -> (tempfile::TempDir, App, RunState, RoundState, NodeState) {
        let temp = tempfile::TempDir::new().unwrap();
        let repo_root =
            Utf8PathBuf::from_path_buf(temp.path().join("repo")).expect("utf8 repo root");
        let app = App::new(repo_root);
        let started_at = "2026-11-30T00:00:00Z".to_string();
        let run = RunState {
            version: VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            status: RunStatus::Running,
            outcome: None,
            started_at: started_at.clone(),
            updated_at: started_at.clone(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("dev".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: Some("run-uuid-1".to_string()),
            rerun: None,
            last_executed_node: None,
            worktree: None,
            connection_specs: Vec::new(),
            execution: RuntimeExecutionState::new(
                crate::runtime::RuntimeExecutionPhase::StartingNode,
                Some(RuntimeAttemptLocator {
                    round_id: "round-001".to_string(),
                    node_id: "dev".to_string(),
                    attempt_id: "attempt-001".to_string(),
                    outer_node_id: None,
                    outer_attempt_id: None,
                }),
                started_at.clone(),
            ),
        };
        let round = RoundState {
            version: VERSION.to_string(),
            id: "round-001".to_string(),
            run_id: "run-001".to_string(),
            index: 1,
            status: RunStatus::Running,
            outcome: None,
            trigger: crate::domain::RoundTrigger::Initial,
            started_at: started_at.clone(),
            trace: Vec::new(),
            uuid: Some("round-uuid-1".to_string()),
        };
        let node = NodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            node_id: "dev".to_string(),
            node_type: NodeType::Worker,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            status: RunStatus::Running,
            outcome: Some(NodeOutcome::Success),
            started_at: started_at.clone(),
            finished_at: Some(started_at.clone()),
            manual_check_pending: false,
            runtime_execution_id: Some("exec-1".to_string()),
            resolved_config: Default::default(),
            uuid: Some("node-uuid-1".to_string()),
        };
        (temp, app, run, round, node)
    }

    fn bound_spec(id: &str) -> crate::app::ConnectionSpec {
        crate::app::ConnectionSpec {
            id: id.to_string(),
            name: "wb".to_string(),
            host: "10.0.0.5".to_string(),
            port: 22,
            username: "ops".to_string(),
            auth_method: ConnectionAuthMethod::Password,
            env: crate::app::ConnectionEnvironment::Prod,
            jump_ref: None,
            jump_route: None,
        }
    }

    #[test]
    fn persist_runtime_state_preserves_a_binding_the_user_made_mid_run() {
        // The worker loaded its run snapshot BEFORE the user bound a connection;
        // a mid-run persist must not wipe the user's binding from run.json.
        let (_temp, app, mut run, round, node) = persist_harness();
        persist_runtime_state(&app, "task-001", &run, &round, &node).unwrap();

        // User binds while the turn is running: write the binding the way the
        // bind/unbind APIs do — straight onto the durable run.json.
        run.connection_specs.clear(); // worker's stale snapshot still has none
        let run_path = app.paths.run_file("task-001", "run-001");
        crate::storage::with_file_lock(&run_path, || {
            let mut durable: RunState = crate::storage::read_json(&run_path).unwrap();
            durable.connection_specs.push(bound_spec("conn-1"));
            crate::storage::write_json(&run_path, &durable)
        })
        .unwrap();

        // The worker persists its (still stale) snapshot; the binding survives.
        persist_runtime_state(&app, "task-001", &run, &round, &node).unwrap();
        let durable: RunState = crate::storage::read_json(&run_path).unwrap();
        assert_eq!(
            durable
                .connection_specs
                .iter()
                .map(|spec| spec.id.as_str())
                .collect::<Vec<_>>(),
            vec!["conn-1"],
            "the mid-run binding survives the worker's snapshot persist"
        );
    }

    #[test]
    fn persist_runtime_state_persists_a_launch_time_preset_binding() {
        // A binding preset before launch lives on the durable run; the worker's
        // snapshot carries it and the persist must not drop it either.
        let (_temp, app, mut run, round, node) = persist_harness();
        run.connection_specs.push(bound_spec("conn-preset"));
        persist_runtime_state(&app, "task-001", &run, &round, &node).unwrap();
        let durable: RunState =
            crate::storage::read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(
            durable
                .connection_specs
                .iter()
                .map(|spec| spec.id.as_str())
                .collect::<Vec<_>>(),
            vec!["conn-preset"],
            "the launch-time preset survives the first persist"
        );
    }
}
