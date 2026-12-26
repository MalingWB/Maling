//! A refused write may request one pass over an already confirmed maintenance
//! operation. It cannot supply a path from the record or replay the write.
use super::{AttemptLease, pending_bit, read_local, scope_digest};
use crate::acp::timeline::maintenance::{self, LogKind, LogTarget, MaintenanceError};
use crate::domain::RunStatus;
use crate::runtime::{self, NodeState, RoundState, RunState, TaskState};
use crate::storage::{GoldBandPaths, ProjectManifest};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;

// A worker may reread a large log. Limit concurrent work and never queue
// retries. A busy target remains pending until re-entry or a subsequent write.
const MAX_WORKERS: usize = 4;
static RUNNING: LazyLock<Mutex<HashMap<Utf8PathBuf, u8>>> = LazyLock::new(Mutex::default);

struct Job {
    dir: Utf8PathBuf,
    registered: bool,
}

impl Job {
    fn register(dir: &Utf8Path, mask: u8) -> Option<Self> {
        let mut running = RUNNING.lock();
        if let Some(kinds) = running.get_mut(dir) {
            *kinds |= mask;
            return None;
        }
        if running.len() >= MAX_WORKERS {
            return None;
        }
        running.insert(dir.to_owned(), mask);
        Some(Self {
            dir: dir.to_owned(),
            registered: true,
        })
    }

    // An independent writer can finish after the previous pass released its
    // lease. Consume its request or unregister atomically. Never retry a bit
    // solely because acquiring the lease or completing publication failed.
    fn take_request(&mut self) -> Option<u8> {
        let mut running = RUNNING.lock();
        let mask = std::mem::take(running.get_mut(&self.dir)?);
        if mask != 0 {
            return Some(mask);
        }
        running.remove(&self.dir);
        self.registered = false;
        None
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.registered {
            RUNNING.lock().remove(&self.dir);
        }
    }
}

pub(super) fn schedule(dir: &Utf8Path, mask: u8) {
    let Some(mut job) = Job::register(dir, mask) else {
        return;
    };
    // No writer or registry lock may be held by the follow-up. Do not put
    // verification or replacement work on the thread dropping the lease.
    if std::thread::Builder::new()
        .name("acp-confirmed-recovery".into())
        .spawn(move || {
            while let Some(mask) = job.take_request() {
                let Ok(lease) = AttemptLease::try_maintenance(&job.dir) else {
                    continue;
                };
                for kind in [LogKind::Timeline, LogKind::Raw] {
                    if mask & pending_bit(kind) != 0
                        && let Err(err) = resume_confirmed(&lease, kind)
                    {
                        let code = err
                            .downcast_ref::<MaintenanceError>()
                            .unwrap_or(&MaintenanceError::IoFailed)
                            .code();
                        tracing::warn!(code, ?kind, "ACP maintenance remains pending");
                    }
                }
                drop(lease);
            }
        })
        .is_err()
    {
        tracing::warn!("ACP deferred maintenance worker unavailable");
    }
}

#[cfg(test)]
pub(crate) fn running(dir: &Utf8Path) -> bool {
    RUNNING.lock().contains_key(dir)
}

#[test]
fn acp_maintenance_request_at_lease_release_cannot_be_lost_or_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = Utf8Path::from_path(tmp.path())
        .unwrap()
        .canonicalize_utf8()
        .unwrap();
    let timeline = pending_bit(LogKind::Timeline);
    let raw = pending_bit(LogKind::Raw);
    let mut job = Job::register(&dir, timeline).unwrap();
    assert_eq!(job.take_request(), Some(timeline));
    let lease = AttemptLease::try_maintenance(&dir).unwrap();
    drop(lease);
    // Force the second request into the interval between release and teardown.
    let next_writer = AttemptLease::try_write(&dir).unwrap();
    next_writer.mark_pending(LogKind::Raw);
    drop(next_writer);
    assert_eq!(job.take_request(), Some(raw));
    assert_eq!(job.take_request(), None);
    let mut successor = Job::register(&dir, timeline).unwrap();
    drop(job);
    assert_eq!(successor.take_request(), Some(timeline));
    assert_eq!(successor.take_request(), None);
    assert!(!running(&dir));
}

fn resume_confirmed(lease: &AttemptLease, kind: LogKind) -> Result<()> {
    let dir = lease.attempt_dir();
    let Some((branch, expected_scope)) = maintenance::pending_target(dir, kind)? else {
        return Ok(());
    };
    let invalid = MaintenanceError::InvalidScope;
    // Work backwards only along the selected, canonical path. Reconstruct
    // it through GoldBandPaths before trusting the manifest or locator.
    let mut components = dir.iter();
    let attempt_id = components.next_back().ok_or(invalid)?;
    let node_id = components.next_back().ok_or(invalid)?;
    ensure!(components.next_back() == Some("nodes"), invalid);
    let dynamic = components.as_path().file_name() == Some("dynamic")
        && components.as_path().parent().and_then(Utf8Path::file_name) != Some("rounds");
    let (outer, attempt) = if dynamic {
        components.next_back();
        let parent_attempt = components.next_back().ok_or(invalid)?;
        let parent_node = components.next_back().ok_or(invalid)?;
        ensure!(components.next_back() == Some("nodes"), invalid);
        (parent_node, parent_attempt)
    } else {
        (node_id, attempt_id)
    };
    let round_id = components.next_back().ok_or(invalid)?;
    ensure!(components.next_back() == Some("rounds"), invalid);
    let run_id = components.next_back().ok_or(invalid)?;
    ensure!(components.next_back() == Some("runs"), invalid);
    let task_id = components.next_back().ok_or(invalid)?;
    ensure!(components.next_back() == Some("tasks"), invalid);
    let root = components.as_path();
    let project: ProjectManifest = read_local(root, &root.join("project.json"))?;
    ensure!(
        root.file_name() == Some(project.project_id.as_str()),
        invalid
    );
    let task: TaskState = read_local(root, &root.join("tasks").join(task_id).join("task.json"))?;
    runtime::validate_task_state(&task)?;
    ensure!(
        task.id == task_id
            && scope_digest(&project.project_id, task.uuid.as_deref(), dir, &branch)?
                == expected_scope,
        invalid
    );
    let paths = GoldBandPaths::new(project.repo_root.as_str());
    let resolved = if dynamic {
        paths.dynamic_node_attempt_dir(
            task_id, run_id, round_id, outer, attempt, node_id, attempt_id,
        )
    } else {
        paths.attempt_dir(task_id, run_id, round_id, node_id, attempt_id)
    };
    ensure!(
        paths.runtime_root.canonicalize_utf8()? == root && lease.covers(&resolved),
        invalid
    );
    paths.validate_project_manifest()?;
    let _admission = crate::app::try_begin_attempt_maintenance(
        &paths, task_id, run_id, round_id, outer, attempt,
    )?;
    let home = &paths.user_gold_band_root;
    let mut run: RunState = read_local(home, &paths.run_file(task_id, run_id))?;
    run.reconcile_legacy_execution();
    let round: RoundState = read_local(home, &paths.round_file(task_id, run_id, round_id))?;
    let node: NodeState = read_local(
        home,
        &paths.node_file(task_id, run_id, round_id, outer, attempt),
    )?;
    runtime::validate_run_state(&run)?;
    runtime::validate_round_state(&round)?;
    runtime::validate_node_state(&node)?;
    ensure!(
        run.id == run_id
            && run.task_id == task_id
            && run
                .task_uuid
                .as_ref()
                .is_none_or(|uuid| Some(uuid) == task.uuid.as_ref())
            && round.run_id == run_id
            && round.id == round_id
            && node.run_id == run_id
            && node.round_id == round_id
            && node.node_id == outer
            && node.attempt_id == attempt
            && round
                .trace
                .iter()
                .any(|s| s.node_id == outer && s.attempt_id == attempt),
        invalid
    );
    let running = run.status == RunStatus::Running
        && run.current_round.as_deref() == Some(round_id)
        && run.current_node.as_deref() == Some(outer)
        && run.current_attempt.as_deref() == Some(attempt);
    ensure!(
        !running
            && !crate::app::fixed_run_continue_is_starting(&paths.runtime_root, task_id, run_id)
            && crate::acp::client::prompt_activity(&resolved).is_none()
            && crate::acp::client::direct_background_control(&resolved).is_none()
            && !crate::acp::prompt_queue::has_dispatch_in_progress(&resolved)?,
        invalid
    );
    if dynamic {
        ensure!(node.node_type.owns_branch_graph(), invalid);
        let path = paths.dynamic_graph_file(task_id, run_id, round_id, outer, attempt);
        let graph: crate::dynamic::DynamicGraphState = read_local(home, &path)?;
        // A pending publication never migrates a graph or launches Git.
        crate::dynamic_store::validate_dynamic_graph(&graph)?;
        let child = graph
            .nodes
            .iter()
            .find(|child| child.id == node_id)
            .ok_or(invalid)?;
        let parent = &graph.run;
        ensure!(
            parent.parent_run_id == run_id
                && parent.parent_round_id == round_id
                && parent.parent_node_id == outer
                && parent.parent_attempt_id == attempt
                && child.dynamic_run_id == parent.id
                && crate::app::dynamic_attempt_id(child) == attempt_id
                && child.status != crate::dynamic::DynamicNodeStatus::Running
                && !crate::dynamic::dynamic_runtime_owns_leaf_projection(&graph, child)
                && !crate::app::dynamic_resume_target_is_active(
                    &paths.runtime_root,
                    task_id,
                    run_id,
                    round_id,
                    outer,
                    attempt,
                    node_id,
                    attempt_id
                )?,
            invalid
        );
    } else {
        ensure!(
            node.status != RunStatus::Running || node.manual_check_pending,
            invalid
        );
    }
    // resume rechecks the snapshot and side effects against the confirmed
    // operation, including the absence of an active prompt.
    maintenance::resume(&LogTarget {
        lease,
        branch_id: &branch,
        scope_digest: &expected_scope,
        kind,
    })?;
    Ok(())
}
