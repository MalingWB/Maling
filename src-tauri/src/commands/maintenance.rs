//! Targeted ACP maintenance. No caller supplies a filesystem path or a byte range.
use super::*;
use camino::Utf8Path;
use gold_band::acp::{
    branches::{self, ROOT_BRANCH_ID},
    events::{self, AcpLifecycleOwner, AcpLiveTurnActivity},
    ownership::AttemptLease,
    prompt_queue,
    timeline::maintenance::{self as logs, LogKind, MaintenanceError},
};
use gold_band::runtime::{self, RoundState, TaskState};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::Manager;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input<T> {
    project_id: String,
    task_uuid: Option<String>,
    branch_id: String,
    #[serde(flatten)]
    locator: AttemptLocator,
    #[serde(flatten)]
    operation: T,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reentry {
    expected: Option<AcpLifecycleOwner>,
    #[serde(default)]
    refresh_lifecycle: bool,
}

type ReentryInput = Input<Reentry>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReentryResult {
    not_ready: bool,
    changed: bool,
    raw_changed: bool,
    raw_warning: Option<String>,
    raw_maintenance_pending: bool,
    history_only: bool,
    maintenance_pending: bool,
    warning: Option<String>,
    lifecycle: Option<ConversationAttemptLifecycleVm>,
}

fn error(code: &str) -> CommandErrorVm {
    CommandErrorVm::new(code, serde_json::json!({}))
}

fn invalid() -> CommandErrorVm {
    error(MaintenanceError::InvalidScope.code())
}

fn maintenance_error(cause: anyhow::Error) -> CommandErrorVm {
    if let Some(known) = cause.downcast_ref::<MaintenanceError>() {
        return error(known.code());
    }
    if let Some(known) = cause.downcast_ref::<gold_band::runtime_error::RuntimeError>() {
        return error(known.info.code_str());
    }
    error(MaintenanceError::IoFailed.code())
}

impl AttemptLocator {
    pub(super) fn valid_storage_components(&self) -> bool {
        self.outer_node_id.is_some() == self.outer_attempt_id.is_some()
            && [
                self.task_id.as_str(),
                self.run_id.as_str(),
                self.round_id.as_str(),
                self.node_id.as_str(),
                self.attempt_id.as_str(),
                self.runtime_node_id(),
                self.runtime_attempt_id(),
            ]
            .into_iter()
            .all(gold_band::acp::ownership::valid_component)
    }
}

// Walk only the selected path. Do not resolve a redirected component and
// then accept its new destination as the storage authority.
fn local_path_exists(root: &Utf8Path, path: &Utf8Path) -> CommandResult<bool> {
    let mut current = root.to_owned();
    for part in path.strip_prefix(root).map_err(|_| invalid())?.iter() {
        current.push(part);
        let meta = match std::fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(invalid()),
        };
        if meta.is_symlink() {
            return Err(invalid());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(invalid());
            }
        }
    }
    Ok(true)
}

// The attempt path has already been checked up to its root. Read each
// locator fact from the same handle whose type and link count were verified.
fn read_state<T: serde::de::DeserializeOwned>(path: &Utf8Path) -> CommandResult<T> {
    let root = path.parent().ok_or_else(invalid)?;
    gold_band::acp::ownership::read_local(root, path).map_err(|_| invalid())
}

struct Scope {
    dir: Utf8PathBuf,
    task_uuid: Option<String>,
    controlled: bool,
    has_queue: bool,
}

impl<T> Input<T> {
    fn resolve(&self, app: &App) -> CommandResult<Scope> {
        self.resolve_storage(app, false)?.ok_or_else(invalid)
    }

    fn resolve_storage(&self, app: &App, initial_lookup: bool) -> CommandResult<Option<Scope>> {
        let l = &self.locator;
        let p = &app.paths;
        if p.project_id != self.project_id
            || self.project_id.is_empty()
            || !l.valid_storage_components()
        {
            return Err(invalid());
        }
        branches::validate_conversation_branch_id(&self.branch_id).map_err(|_| invalid())?;
        let dir = l.attempt_dir(app);
        let root = &p.user_gold_band_root;
        let exists = local_path_exists(root, &dir)?;
        // For fixed nodes and Direct the attempt itself contains node.json.
        // Only a dynamic leaf has an independent parent execution record.
        if !exists
            && (!initial_lookup
                || self.branch_id != ROOT_BRANCH_ID
                || l.dynamic_workspace_locator().is_none())
        {
            return Err(invalid());
        }
        logs::open_evidence(&p.runtime_root, &p.project_manifest_file())
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        p.validate_project_manifest().map_err(|_| invalid())?;
        let task_path = p.task_file(&l.task_id);
        let run_path = p.run_file(&l.task_id, &l.run_id);
        let round_path = p.round_file(&l.task_id, &l.run_id, &l.round_id);
        let node_path = p.node_file(
            &l.task_id,
            &l.run_id,
            &l.round_id,
            l.runtime_node_id(),
            l.runtime_attempt_id(),
        );
        let task: TaskState = read_state(&task_path)?;
        let mut run: RunState = read_state(&run_path)?;
        let round: RoundState = read_state(&round_path)?;
        let node: NodeState = read_state(&node_path)?;
        run.reconcile_legacy_execution();
        runtime::validate_task_state(&task).map_err(|_| invalid())?;
        runtime::validate_run_state(&run).map_err(|_| invalid())?;
        runtime::validate_round_state(&round).map_err(|_| invalid())?;
        runtime::validate_node_state(&node).map_err(|_| invalid())?;
        if task.id != l.task_id
            || self
                .task_uuid
                .as_ref()
                .is_some_and(|id| Some(id) != task.uuid.as_ref())
            || run.id != l.run_id
            || run.task_id != task.id
            || run
                .task_uuid
                .as_ref()
                .is_some_and(|id| Some(id) != task.uuid.as_ref())
            || round.id != l.round_id
            || round.run_id != run.id
            || node.run_id != run.id
            || node.round_id != round.id
            || node.node_id != l.runtime_node_id()
            || node.attempt_id != l.runtime_attempt_id()
            || !round
                .trace
                .iter()
                .any(|step| step.node_id == node.node_id && step.attempt_id == node.attempt_id)
        {
            return Err(invalid());
        }

        let mut controlled = (run.status == RunStatus::Running && l.matches_run_current(&run))
            || app.fixed_resume_is_starting(&l.task_id, &l.run_id);
        if let Some((outer, attempt, leaf)) = l.dynamic_workspace_locator() {
            if !node.node_type.owns_branch_graph()
                || l.attempt_id != crate::view_models_conversation::default_dynamic_attempt_id()
            {
                return Err(invalid());
            }
            let path = p.dynamic_graph_file(&l.task_id, &l.run_id, &l.round_id, outer, attempt);
            if !local_path_exists(
                &p.attempt_dir(&l.task_id, &l.run_id, &l.round_id, outer, attempt),
                &path,
            )? {
                return Err(invalid());
            }
            // The load-and-migrate helper writes projections. Inspections must not.
            let graph = gold_band::dynamic_store::dynamic_graph_from_snapshot(read_state(&path)?)
                .map_err(|_| invalid())?;
            let parent = &graph.run;
            let child = graph
                .nodes
                .iter()
                .find(|n| n.id == leaf)
                .ok_or_else(invalid)?;
            if parent.parent_run_id != run.id
                || parent.parent_round_id != round.id
                || parent.parent_node_id != outer
                || parent.parent_attempt_id != attempt
                || child.dynamic_run_id != parent.id
            {
                return Err(invalid());
            }
            if !exists {
                use gold_band::dynamic::{DynamicNodeKind, DynamicRunPhase, DynamicRunStatus};
                // begin_runtime_execution advances a fresh leaf from revision 0
                // to 1. A resumed execution must never hide lost storage.
                let starting = run.status == RunStatus::Running
                    && l.matches_run_current(&run)
                    && crate::view_models_conversation::runtime_execution_applies_to_attempt(
                        &run.execution,
                        &l.round_id,
                        &l.node_id,
                        &l.attempt_id,
                        Some(outer),
                        Some(attempt),
                    )
                    && round.status == RunStatus::Running
                    && node.status == RunStatus::Running
                    && parent.status == DynamicRunStatus::Running
                    && parent.phase == DynamicRunPhase::Executing
                    && parent.current_node_ids.iter().any(|id| id == leaf)
                    && child.kind != DynamicNodeKind::WorkflowInvocation
                    && child.status == DynamicNodeStatus::Running
                    && child
                        .runtime_execution_id
                        .as_deref()
                        .is_some_and(|id| !id.trim().is_empty())
                    && child.runtime_execution_phase
                        == Some(runtime::RuntimeExecutionPhase::StartingNode)
                    && child.runtime_lifecycle_revision == 1
                    && child.started_at.is_some()
                    && child.finished_at.is_none();
                if !starting {
                    return Err(invalid());
                }
                return Ok(None);
            }
            controlled |= child.status == DynamicNodeStatus::Running
                || gold_band::dynamic::dynamic_runtime_owns_leaf_projection(&graph, child)
                || app
                    .dynamic_resume_target_is_active(
                        &l.task_id,
                        &l.run_id,
                        &l.round_id,
                        outer,
                        attempt,
                        leaf,
                        &l.attempt_id,
                    )
                    .map_err(maintenance_error)?;
        } else {
            controlled |= node.status == RunStatus::Running
                && !node.manual_check_pending
                && conversation_is_orchestrated(app, &l.task_id);
        }
        logs::open_evidence(&dir, &acp_lifecycle_path(&dir)).map_err(maintenance_error)?;
        let has_queue = logs::open_evidence(&dir, &prompt_queue::queue_path(&dir))
            .map_err(maintenance_error)?
            .is_some();
        if self.branch_id != ROOT_BRANCH_ID {
            let path = branches::branch_timeline_path(&dir, &self.branch_id);
            logs::open_evidence(&dir, &path)
                .map_err(maintenance_error)?
                .ok_or_else(invalid)?;
        }
        Ok(Some(Scope {
            dir,
            task_uuid: task.uuid,
            controlled,
            has_queue,
        }))
    }

    fn exclusive(
        &self,
        app: &App,
        scope: &Scope,
    ) -> CommandResult<(AttemptLease, gold_band::app::RunWriteAdmissionGuard)> {
        let lease = AttemptLease::try_maintenance(&scope.dir).map_err(maintenance_error)?;
        let l = &self.locator;
        let run_guard = gold_band::app::try_begin_attempt_maintenance(
            &app.paths,
            &l.task_id,
            &l.run_id,
            &l.round_id,
            l.runtime_node_id(),
            l.runtime_attempt_id(),
        )
        .map_err(|_| invalid())?;
        let current = self.resolve(app)?;
        if current.task_uuid != scope.task_uuid || !lease.covers(&current.dir) {
            return Err(invalid());
        }
        if current.controlled
            || client::prompt_activity(&scope.dir).is_some()
            || client::direct_background_control(&scope.dir).is_some()
            || prompt_queue::has_dispatch_in_progress(&scope.dir).map_err(maintenance_error)?
        {
            return Err(error("acp.attempt-busy"));
        }
        Ok((lease, run_guard))
    }

    fn notify(&self, app: &App, scope: &Scope) -> CommandResult<()> {
        let l = &self.locator;
        app.emit_acp_session_update(acp_live_event_context(
            &l.task_id,
            scope.task_uuid.clone(),
            &l.run_id,
            &l.round_id,
            &l.node_id,
            &l.attempt_id,
            l.outer_node_id.clone(),
            l.outer_attempt_id.clone(),
        ))
        .map(|_| ())
        .map_err(maintenance_error)
    }
}

// Ordinary reads never schedule maintenance. A rejected submission, however,
// is a write attempt. Recheck the pending operation under the writer lease
// only after resolving the trusted directory. Never replay this request.
pub(super) fn check_prompt_write(app: &App, locator: &AttemptLocator) -> CommandResult<()> {
    if !locator.valid_storage_components() {
        return Err(invalid());
    }
    let kind = LogKind::Timeline;
    let Err(cause) = logs::check_write(&locator.attempt_dir(app), kind) else {
        return Ok(());
    };
    if cause.downcast_ref::<MaintenanceError>() == Some(&MaintenanceError::MaintenancePending) {
        let scope = Input {
            project_id: app.paths.project_id.clone(),
            task_uuid: None,
            branch_id: ROOT_BRANCH_ID.to_owned(),
            locator: locator.clone(),
            operation: (),
        }
        .resolve(app)?;
        let lease = AttemptLease::try_write(&scope.dir).map_err(maintenance_error)?;
        logs::check_write_under_lease(&lease, kind).map_err(maintenance_error)?;
    }
    Err(maintenance_error(cause))
}

fn reconcile_idle_queue(app: &App, input: &ReentryInput, scope: &Scope) -> CommandResult<bool> {
    let Some(revision) =
        prompt_queue::idle_queue_recovery_revision(&scope.dir).map_err(maintenance_error)?
    else {
        return Ok(false);
    };
    // Both editing and dispatch retain a writer across their IPC handoffs.
    let (lease, _run_guard) = match input.exclusive(app, scope) {
        Err(e) if e.code == "acp.attempt-busy" => return Ok(false),
        result => result?,
    };
    if events::read_lifecycle_header_snapshot(&acp_lifecycle_path(&scope.dir))
        .map_err(maintenance_error)?
        .is_some_and(|header| header.live_turn_activity != AcpLiveTurnActivity::Idle)
    {
        return Ok(false);
    }
    prompt_queue::reconcile_idle_queue_under_lease(&lease, revision).map_err(maintenance_error)
}

fn reenter_inner(app: &App, input: &ReentryInput) -> CommandResult<ReentryResult> {
    let scope = input.resolve_storage(app, input.operation.expected.is_none())?;
    let mut result = ReentryResult {
        not_ready: scope.is_none(),
        changed: false,
        raw_changed: false,
        raw_warning: None,
        raw_maintenance_pending: false,
        history_only: false,
        maintenance_pending: false,
        warning: None,
        lifecycle: None,
    };
    let Some(scope) = scope else {
        return Ok(result);
    };
    let path = acp_lifecycle_path(&scope.dir);
    let mut refresh = input.operation.refresh_lifecycle;
    if let Some(expected) = &input.operation.expected {
        if input.branch_id != ROOT_BRANCH_ID {
            return Err(invalid());
        }
        let current = events::read_lifecycle_header_snapshot(&path).map_err(maintenance_error)?;
        if current.is_some_and(|h| {
            h.live_turn_activity != AcpLiveTurnActivity::Idle
                && h.turn_id.as_ref() == Some(&expected.turn_id)
                && h.operation_id.as_ref() == Some(&expected.operation_id)
                && h.revision == expected.revision
        }) {
            if !scope.controlled {
                let settled = input
                    .exclusive(app, &scope)
                    .and_then(|(lease, _run_guard)| {
                        events::reconcile_orphaned_session_turn_under_lease(&lease, &path, expected)
                            .map_err(maintenance_error)
                    });
                match settled {
                    Ok(Some(_)) => result.changed = true,
                    Ok(None) => refresh = true,
                    Err(e)
                        if e.code == "acp.attempt-busy"
                            && client::prompt_activity(&scope.dir).is_some() => {}
                    Err(e) => result.warning = Some(e.code),
                }
            }
        } else {
            refresh = true;
        }
    }
    // No lock or directory listing on an ordinary idle reentry. A damaged
    // Raw record should not change the Timeline's admission result.
    match resume_pending(app, input, &scope, LogKind::Timeline) {
        Ok(changed) => result.changed |= changed,
        Err(e) => {
            result.warning.get_or_insert(e.code);
        }
    }
    if input.branch_id == ROOT_BRANCH_ID {
        match resume_pending(app, input, &scope, LogKind::Raw) {
            Ok(changed) => result.raw_changed = changed,
            Err(e) => {
                result.raw_warning = Some(e.code);
                result.raw_maintenance_pending =
                    logs::status(&scope.dir, ROOT_BRANCH_ID, LogKind::Raw)
                        .is_ok_and(|state| state.pending);
            }
        }
    }
    match logs::status(&scope.dir, &input.branch_id, LogKind::Timeline) {
        Ok(state) => {
            result.history_only = state.history_only;
            result.maintenance_pending = state.pending;
        }
        Err(e) => {
            result.maintenance_pending = true;
            result.warning.get_or_insert(maintenance_error(e).code);
        }
    }
    if input.branch_id == ROOT_BRANCH_ID
        && scope.has_queue
        && !scope.controlled
        && !result.history_only
        && !result.maintenance_pending
        && result.warning.is_none()
        && (input.operation.expected.is_none() || result.changed)
    {
        match reconcile_idle_queue(app, input, &scope) {
            Ok(changed) => result.changed |= changed,
            Err(e) => result.warning = Some(e.code),
        }
    }
    if result.changed {
        input.notify(app, &scope)?;
    }
    if refresh || result.changed {
        let l = &input.locator;
        result.lifecycle = Some(
            conversation_attempt_lifecycle_vm(
                app,
                &l.task_id,
                &l.run_id,
                &l.round_id,
                &l.node_id,
                &l.attempt_id,
                l.outer_node_id(),
                l.outer_attempt_id(),
            )
            .map_err(maintenance_error)?,
        );
    }
    Ok(result)
}

type Replies<T> =
    std::collections::HashMap<String, Vec<tokio::sync::oneshot::Sender<CommandResult<T>>>>;
static REENTRIES: LazyLock<Mutex<Replies<ReentryResult>>> = LazyLock::new(Mutex::default);

#[tauri::command]
pub(crate) async fn reenter_acp_session(
    app_handle: AppHandle,
    input: ReentryInput,
) -> CommandResult<ReentryResult> {
    let key = serde_json::to_string(&input).map_err(|_| invalid())?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let first = {
        let mut pending = REENTRIES
            .lock()
            .map_err(|_| error(MaintenanceError::IoFailed.code()))?;
        if pending.values().map(Vec::len).sum::<usize>() >= MAX_INSPECTION_REQUESTS {
            return Err(error("acp.attempt-busy"));
        }
        let replies = pending.entry(key.clone()).or_default();
        replies.push(tx);
        replies.len() == 1
    };
    if first {
        // The initiating webview can disappear without abandoning the other callers.
        tauri::async_runtime::spawn(async move {
            let result = spawn_blocking_command(move || {
                let app = resolve_command_app_with_emitters(
                    &app_handle,
                    app_handle.state::<DesktopState>().inner(),
                    Some(&input.project_id),
                )?;
                reenter_inner(&app, &input)
            })
            .await;
            let waiters = REENTRIES
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key)
                .unwrap_or_default();
            for waiter in waiters {
                let _ = waiter.send(result.clone());
            }
        });
    }
    rx.await
        .map_err(|_| error(MaintenanceError::IoFailed.code()))?
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inspect {
    kind: LogKind,
    request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Confirm {
    kind: LogKind,
    token: String,
}

impl<T> Input<T> {
    fn digest(&self, scope: &Scope) -> CommandResult<String> {
        gold_band::acp::ownership::scope_digest(
            &self.project_id,
            scope.task_uuid.as_deref(),
            &scope.dir,
            &self.branch_id,
        )
        .map_err(maintenance_error)
    }

    fn log_operation<R>(
        &self,
        app: &App,
        scope: &Scope,
        kind: LogKind,
        operation: impl FnOnce(&logs::LogTarget<'_>) -> anyhow::Result<R>,
    ) -> CommandResult<R> {
        if kind == LogKind::Raw && self.branch_id != ROOT_BRANCH_ID {
            return Err(invalid());
        }
        let (lease, _run_guard) = self.exclusive(app, scope)?;
        let digest = self.digest(scope)?;
        let target = logs::LogTarget {
            lease: &lease,
            scope_digest: &digest,
            branch_id: &self.branch_id,
            kind,
        };
        if events::read_lifecycle_header_snapshot(&acp_lifecycle_path(&scope.dir))
            .map_err(maintenance_error)?
            .is_some_and(|h| h.live_turn_activity != AcpLiveTurnActivity::Idle)
        {
            return Err(error("acp.attempt-busy"));
        }
        operation(&target).map_err(maintenance_error)
    }

    fn evidence(
        &self,
        app: &App,
        target: &logs::LogTarget<'_>,
        cancel: &AtomicBool,
    ) -> anyhow::Result<logs::RepairEvidence> {
        let current = self
            .resolve(app)
            .map_err(|_| MaintenanceError::InvalidScope)?;
        anyhow::ensure!(
            !current.controlled
                && target.lease.covers(&current.dir)
                && self
                    .digest(&current)
                    .map_err(|_| MaintenanceError::InvalidScope)?
                    == target.scope_digest,
            MaintenanceError::RecheckRequired
        );
        gold_band::acp::evidence::collect(target.lease, target.kind, cancel)
    }
}

fn inspect_inner(
    app: &App,
    input: &Input<Inspect>,
    cancel: &AtomicBool,
) -> CommandResult<logs::Inspection> {
    if cancel.load(Ordering::Acquire) {
        return Err(error(MaintenanceError::Cancelled.code()));
    }
    let scope = input.resolve(app)?;
    input.log_operation(app, &scope, input.operation.kind, |target| {
        logs::inspect(target, |flag| input.evidence(app, target, flag), cancel)
    })
}

fn repair_inner(app: &App, input: &Input<Confirm>) -> CommandResult<logs::RepairResult> {
    let scope = input.resolve(app)?;
    let result = input.log_operation(app, &scope, input.operation.kind, |target| {
        logs::repair(target, &input.operation.token, |flag| {
            input.evidence(app, target, flag)
        })
    })?;
    if result.state == logs::RepairState::Repaired && input.operation.kind == LogKind::Timeline {
        input.notify(app, &scope)?;
    }
    Ok(result)
}

fn resume_pending(
    app: &App,
    input: &ReentryInput,
    scope: &Scope,
    kind: LogKind,
) -> CommandResult<bool> {
    let Some((branch_id, digest)) =
        logs::pending_target(&scope.dir, kind).map_err(maintenance_error)?
    else {
        return Ok(false);
    };
    let mut request = input.clone();
    request.branch_id = branch_id;
    // Pending state is attempt-wide. Re-resolve the recorded branch even when
    // the user came back via the root or another child.
    if request.digest(scope)? != digest {
        return Err(invalid());
    }
    let result = request.log_operation(app, scope, kind, |target| logs::resume(target))?;
    Ok(matches!(
        result.state,
        logs::RepairState::Unpublished | logs::RepairState::Repaired
    ))
}

#[tauri::command]
pub(crate) async fn repair_acp_log_tail(
    app_handle: AppHandle,
    input: Input<Confirm>,
) -> CommandResult<logs::RepairResult> {
    spawn_blocking_command(move || {
        let app = resolve_command_app_with_emitters(
            &app_handle,
            app_handle.state::<DesktopState>().inner(),
            Some(&input.project_id),
        )?;
        repair_inner(&app, &input)
    })
    .await
}

type InspectionReply = tokio::sync::oneshot::Sender<CommandResult<logs::Inspection>>;
struct Check {
    cancelled: Arc<AtomicBool>,
    replies: HashMap<String, InspectionReply>,
}
#[derive(Default)]
struct Inspections {
    active: HashMap<String, Check>,
    early: std::collections::VecDeque<String>,
}
static INSPECTIONS: LazyLock<Mutex<Inspections>> = LazyLock::new(Mutex::default);
const MAX_INSPECTION_REQUESTS: usize = 128;

impl Inspections {
    fn subscribe(
        &mut self,
        key: &str,
        id: String,
        reply: InspectionReply,
    ) -> CommandResult<Option<Arc<AtomicBool>>> {
        if id.trim().is_empty()
            || id.len() > 128
            || self.active.values().any(|c| c.replies.contains_key(&id))
        {
            return Err(invalid());
        }
        if let Some(pos) = self.early.iter().position(|prev| *prev == id) {
            self.early.remove(pos);
            return Err(error(MaintenanceError::Cancelled.code()));
        }
        if self.active.values().map(|c| c.replies.len()).sum::<usize>() >= MAX_INSPECTION_REQUESTS {
            return Err(error("acp.attempt-busy"));
        }
        let check = self.active.entry(key.to_owned()).or_insert_with(|| Check {
            cancelled: Arc::default(),
            replies: HashMap::new(),
        });
        check.replies.insert(id, reply);
        Ok((check.replies.len() == 1).then(|| check.cancelled.clone()))
    }
    fn cancel(&mut self, id: String) {
        if id.trim().is_empty() || id.len() > 128 {
            return;
        }
        let Some((key, check)) = self
            .active
            .iter_mut()
            .find(|(_, c)| c.replies.contains_key(&id))
        else {
            if self.early.len() >= MAX_INSPECTION_REQUESTS {
                self.early.pop_front();
            }
            self.early.push_back(id);
            return;
        };
        if let Some(reply) = check.replies.remove(&id) {
            let _ = reply.send(Err(error(MaintenanceError::Cancelled.code())));
        }
        if check.replies.is_empty() {
            check.cancelled.store(true, Ordering::Release);
            let key = key.clone();
            self.active.remove(&key);
        }
    }
    fn take_replies(&mut self, key: &str, flag: &Arc<AtomicBool>) -> Option<Check> {
        // The last subscriber may have cancelled and an independent check
        // may already have started on this same locator.
        if self
            .active
            .get(key)
            .is_some_and(|c| Arc::ptr_eq(&c.cancelled, flag))
        {
            return self.active.remove(key);
        }
        None
    }
}

#[tauri::command]
pub(crate) fn cancel_acp_log_inspection(request_id: String) -> CommandResult<()> {
    INSPECTIONS
        .lock()
        .map_err(|_| error(MaintenanceError::IoFailed.code()))?
        .cancel(request_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn inspect_acp_log_damage(
    app_handle: AppHandle,
    input: Input<Inspect>,
) -> CommandResult<logs::Inspection> {
    let key = serde_json::to_string(&(
        &input.project_id,
        &input.task_uuid,
        &input.locator,
        &input.branch_id,
        input.operation.kind,
    ))
    .map_err(|_| invalid())?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let first = INSPECTIONS
        .lock()
        .map_err(|_| error(MaintenanceError::IoFailed.code()))?
        .subscribe(&key, input.operation.request_id.clone(), tx)?;
    if let Some(flag) = first {
        tauri::async_runtime::spawn(async move {
            let worker_flag = flag.clone();
            let result = spawn_blocking_command(move || {
                let app = resolve_command_app_with_emitters(
                    &app_handle,
                    app_handle.state::<DesktopState>().inner(),
                    Some(&input.project_id),
                )?;
                inspect_inner(&app, &input, &worker_flag)
            })
            .await;
            let group = INSPECTIONS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take_replies(&key, &flag);
            if let Some(group) = group {
                for reply in group.replies.into_values() {
                    let _ = reply.send(result.clone());
                }
            }
        });
    }
    rx.await
        .map_err(|_| error(MaintenanceError::IoFailed.code()))?
}

#[cfg(test)]
mod tests;
