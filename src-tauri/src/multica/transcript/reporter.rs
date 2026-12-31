//! 单个远程任务的执行记录上报器：有界缓冲 + 500ms 批 flush + seq 分配 + 终态排空 + 用量上报。
//!
//! 生命周期与连接代次及 `(project_id, local_task_id, local_run_id)` 绑定（= 一个 remote task 的一次执行）。服务端
//! 侧 seq 作用域是 `task_id`，claim 产生的每个新 task（含 retry/rerun 子任务）从 1 开始；
//! 用量按 `(task_id, provider, model)` 整体替换。旧水位不包含运行时绑定，不据此续报。
//!
//! 失败批次不重试（重发同 seq 会产生重复行）；失权、任务消失或归属变更时停止本次上报。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use camino::Utf8Path;
use gold_band::acp::usage::{AcpUsageJournalCursor, read_prompt_usage_delta_through};
use gold_band::config::{
    RemoteCompletedTask, RemoteTranscriptContinuity, RemoteTranscriptUsageRow, StateConfig,
};
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::{Notify, oneshot};
use tracing::warn;

use crate::multica::client::MulticaClient;
#[cfg(test)]
use crate::multica::error::MulticaError;

use super::git_report::GitChanges;
use super::model::{
    DRAIN_TIMEOUT, FLUSH_INTERVAL, MAX_GIT_REPOSITORIES, MAX_REPORT_BYTES, MAX_USAGE_ROWS,
    TaskReport, UsageRow,
};
use super::projector::Projector;

/// 只返回注册时捕获的 client；换连接时显式取消 reporter，绝不读取新账号的凭据。
pub(crate) type ClientProvider = Arc<dyn Fn() -> Option<MulticaClient> + Send + Sync>;

/// 终态任务的追问续报基线（finish_run 排空后捕获，追问 run 懒挂载时消费）。
///
/// `last_seq` = 该任务已分配的最后一个 seq；`usage_seed` = 已上报的累计用量行（追问 run
/// 在其之上继续累计——服务端整体替换语义要求每次上报都是任务级累计总量）。
#[derive(Debug, Clone, Default)]
pub(crate) struct FinishedContinuation {
    pub(crate) remote_task_id: String,
    pub(crate) last_seq: u64,
    pub(crate) usage_seed: Vec<UsageRow>,
    pub(crate) usage_scope: RemoteUsageScope,
    pub(crate) usage_pending: BTreeSet<String>,
    pub(crate) usage_cursors: HashMap<String, AcpUsageJournalCursor>,
}

use super::registry::{HISTORY_LIMIT, Link, RunKey, TranscriptRegistry};
use gold_band::app::observability::TranscriptDelivery;
use gold_band::config::{RemoteTranscriptOrigin, RemoteUsageScope};

pub(super) type UsageCeiling = Arc<HashMap<String, AcpUsageJournalCursor>>;

#[cfg(test)]
pub(crate) enum UsageClaim {
    Fresh,
    Reused(Option<HashMap<String, AcpUsageJournalCursor>>),
}
use tokio_util::sync::CancellationToken;

pub(crate) struct Reporter {
    pub(super) remote_task_id: String,
    pub(super) followup: bool,
    runtime_id: String,
    client: ClientProvider,
    run_root: camino::Utf8PathBuf,
    state: Mutex<ReporterState>,
    pub(super) notify: Notify,
    pub(super) cancel: CancellationToken,
    // Revocation fences journal reads and continuation writes without aborting a buffered batch.
    pub(super) continuation: CancellationToken,
    pub(super) closing: CancellationToken,
    pub(super) done: CancellationToken,
}

pub(super) struct ReporterState {
    pub(super) project: Projector,
    next_seq: u64,
    usage: UsageAccumulator,
    /// 待刷新用量的 attempt 目录（节点/turn 边界登记，由 worker 统一做文件读取）。
    pub(super) usage_pending: BTreeSet<String>,
    usage_inflight: BTreeSet<String>,
    pub(super) usage_ceiling: Option<UsageCeiling>,
    usage_dirty: bool,
    git_changes: Option<GitChanges>,
    /// 收到终态信号：做完最后一次 flush + 用量上报后退出。
    pub(super) closing: bool,
    /// 受管任务与该次领取下的追问共享；不影响交付或下一次领取。
    pub(super) reporting_stop: CancellationToken,
    pub(super) settled: bool,
    done: Option<oneshot::Sender<()>>,
    pub(super) deadline: Option<tokio::time::Instant>,
}

impl ReporterState {
    pub(super) fn stopped(&self) -> bool {
        self.reporting_stop.is_cancelled()
    }

    pub(super) fn install_native_fence(&mut self, key: String, cursor: AcpUsageJournalCursor) {
        if self.usage.scope == RemoteUsageScope::Reused {
            self.usage.cursors.entry(key).or_insert(cursor);
        }
    }
}

fn valid_locator(key: &str) -> bool {
    key.split('/').all(safe_component)
}
fn attempt_key(root: &Utf8Path, dir: &Utf8Path) -> Option<String> {
    let path = dir.strip_prefix(root).ok()?;
    let key = path.iter().collect::<Vec<_>>().join("/");
    valid_locator(&key).then_some(key)
}

impl Reporter {
    #[cfg(test)]
    fn new(
        remote_task_id: String,
        client: ClientProvider,
        initial_user_text: Option<&str>,
        continuation: Option<&FinishedContinuation>,
    ) -> Self {
        Self::with_run_root(
            remote_task_id,
            "runtime",
            client,
            initial_user_text,
            continuation,
            camino::Utf8PathBuf::from_path_buf(std::env::temp_dir()).unwrap(),
        )
    }

    pub(super) fn with_run_root(
        remote_task_id: String,
        runtime_id: &str,
        client: ClientProvider,
        initial_user_text: Option<&str>,
        continuation: Option<&FinishedContinuation>,
        run_root: camino::Utf8PathBuf,
    ) -> Self {
        let usage_pending = continuation
            .into_iter()
            .flat_map(|c| c.usage_pending.iter())
            .filter(|k| valid_locator(k))
            .map(|k| run_root.join(k).to_string())
            .collect();
        Self {
            run_root,
            remote_task_id,
            followup: continuation.is_some(),
            runtime_id: runtime_id.into(),
            client,
            state: Mutex::new(ReporterState {
                // 初始需求原话在构造期即占据 outbox 最前部 → 首批 drain 分到 seq=1，
                // 保证「任务开始执行前，初始输入是第一条消息」（multica 回放时序要求）。
                project: Projector::new(initial_user_text),
                // seq 作用域 = task_id：claim 的新 task 从 1 开始；终态后追问 run（M5-de）
                // 接续上一 run 水位（服务端 task_id 不变，重叠 seq 会产生交错/重复行）。
                next_seq: continuation.map_or(1, |c| c.last_seq.saturating_add(1)),
                // 用量种子 = 已上报的任务级累计（服务端按三元组整体替换，追问必须报累计总量）。
                usage: UsageAccumulator::seeded(continuation),
                usage_pending,
                usage_inflight: Default::default(),
                usage_ceiling: None,
                usage_dirty: false,
                git_changes: None,
                closing: false,
                reporting_stop: Default::default(),
                settled: false,
                done: None,
                deadline: None,
            }),
            notify: Notify::new(),
            cancel: Default::default(),
            continuation: Default::default(),
            closing: Default::default(),
            done: Default::default(),
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, ReporterState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn capture_native_start(
        &self,
        dir: impl FnOnce() -> camino::Utf8PathBuf,
        seq: u64,
    ) -> Option<(String, AcpUsageJournalCursor)> {
        {
            let s = self.lock();
            if s.stopped() || s.usage.scope != RemoteUsageScope::Reused {
                return None;
            }
        }
        let dir = dir();
        let key = attempt_key(&self.run_root, &dir)?;
        if self.lock().usage.cursors.contains_key(&key) {
            return None;
        }
        // Acceptance is synchronous: this operation cannot complete while we capture EOF.
        Some((key, AcpUsageJournalCursor::at_native_start(&dir, seq)))
    }

    #[cfg(test)]
    pub(super) fn outstanding_usage_dirs(&self) -> BTreeSet<String> {
        let s = self.lock();
        s.usage_pending.union(&s.usage_inflight).cloned().collect()
    }

    // Reuse the child's boundary for shared attempts. Only parent-pending attempts
    // omitted from that boundary need an extra EOF/anchor read, outside routing locks.
    #[cfg(test)]
    pub(super) fn handoff_ceiling(
        &self,
        dirs: BTreeSet<String>,
        known: &HashMap<String, AcpUsageJournalCursor>,
    ) -> UsageCeiling {
        Arc::new(
            dirs.into_iter()
                .filter_map(|dir| {
                    let dir = Utf8Path::new(&dir);
                    let key = attempt_key(&self.run_root, dir)?;
                    let end = known
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| AcpUsageJournalCursor::before_owner_change(dir));
                    Some((key, end))
                })
                .collect(),
        )
    }

    /// 读取待刷新的 attempt 用量日志（worker 独占，不在 lifecycle 热路径上）。
    ///
    /// The single worker consumes only newly committed bytes. File I/O stays
    /// outside the state lock; cursor and task totals are published together.
    async fn refresh_usage(self: &Arc<Self>, attempt_dirs: &[String]) {
        let dirs = attempt_dirs.to_vec();
        let reporter = self.clone();
        let read = tauri::async_runtime::handle()
            .inner()
            .spawn_blocking(move || {
                for dir in dirs {
                    reporter.refresh_attempt_usage(&dir);
                }
            });
        if let Err(error) = read.await {
            warn!(task = %self.remote_task_id, %error, "multica usage refresh failed");
        }
    }

    fn refresh_attempt_usage(&self, physical: &str) {
        loop {
            let dir = Utf8Path::new(physical);
            let previous = {
                let mut state = self.lock();
                if state.settled || state.stopped() || self.continuation.is_cancelled() {
                    return;
                }
                let Some(key) = attempt_key(&self.run_root, dir)
                    .filter(|_| state.usage.scope != RemoteUsageScope::Unattributed)
                else {
                    state.usage_inflight.remove(physical);
                    return;
                };
                let previous = state.usage.cursors.get(&key).cloned();
                if previous.is_none() && state.usage.scope == RemoteUsageScope::Reused {
                    state.usage_inflight.remove(physical);
                    return;
                }
                (key, previous, state.usage_ceiling.clone())
            };
            let (key, cursor, ceiling) = previous;
            let result = match ceiling.as_ref() {
                Some(ends) if !ends.contains_key(&key) => Ok(None),
                _ => read_prompt_usage_delta_through(
                    dir,
                    cursor.as_ref(),
                    ceiling.as_ref().and_then(|ends| ends.get(&key)),
                ),
            }
            .map(|progress| {
                progress.map(|(cursor, segments)| {
                    let mut delta = UsageAccumulator::default();
                    delta.merge(segments);
                    (cursor, delta.rows())
                })
            });
            let mut state = self.lock();
            if state.settled || state.stopped() || self.continuation.is_cancelled() {
                return;
            }
            // A read already in flight at cutover must not publish an unbounded suffix.
            if ceiling.as_ref().map(Arc::as_ptr) != state.usage_ceiling.as_ref().map(Arc::as_ptr) {
                continue;
            }
            match result {
                Ok(progress) => {
                    if let Some((cursor, rows)) = progress {
                        state.usage_dirty |= !rows.is_empty();
                        state.usage.apply_seed(&rows);
                        state.usage.cursors.insert(key, cursor);
                    }
                    state.usage_inflight.remove(physical);
                }
                Err(error) => {
                    warn!(task = %self.remote_task_id, %error, "multica usage journal unavailable")
                }
            }
            return;
        }
    }

    pub(super) fn close(&self, timeout: Duration) {
        let mut s = self.lock();
        if s.closing {
            return;
        }
        s.closing = true;
        s.deadline = Some(tokio::time::Instant::now() + timeout);
        drop(s);
        self.closing.cancel();
        self.notify.notify_one();
    }
    #[cfg(test)]
    fn request_finish(&self) {
        self.close(DRAIN_TIMEOUT);
    }
}

pub(crate) fn origin(config: &gold_band::config::RuntimeConfig) -> Option<RemoteTranscriptOrigin> {
    let server = crate::multica::config::multica_base_url(config)?;
    let url = url::Url::parse(&server).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let account = config
        .desktop_multica_account
        .as_ref()?
        .email
        .as_deref()?
        .trim()
        .to_ascii_lowercase();
    (!account.is_empty()).then_some(RemoteTranscriptOrigin { server, account })
}

/// Snapshot credentials under the claim/restore generation; never resolve against
/// whichever account happens to be selected at send time.
fn link<R: Runtime>(
    app: &AppHandle<R>,
    generation: u64,
    context: &crate::state::DesktopContext,
    runtime_id: Option<&str>,
) -> Option<Link> {
    app.state::<TranscriptRegistry>().connection(generation)?;
    let client = runtime_id.and_then(|_| crate::multica::bridge::multica_client(context));
    let app = app.clone();
    let origin = origin(&context.config);
    let projects = gold_band::storage::GoldBandPaths::new(context.repo_root.clone()).projects_dir();
    Some(Link {
        runtime_id: runtime_id.map(str::to_owned),
        run_root: Arc::new(move |key| {
            projects
                .join(&key.0)
                .join("tasks")
                .join(&key.1)
                .join("runs")
                .join(&key.2)
        }),
        client: Arc::new(move || client.clone()),
        persist: Arc::new(move |fence, key, seed| {
            let Some(origin) = origin.as_ref() else {
                return;
            };
            persist_continuation(&app, fence, origin, key, seed);
        }),
    })
}

/// Snapshot only the known attempts and only their journal ends, before starting the
/// child writer. Unavailable scope suppresses usage, not messages or local execution.
#[cfg(test)]
fn resume_with_usage_boundary<T>(
    root: &Utf8Path,
    attempts: anyhow::Result<Vec<camino::Utf8PathBuf>>,
    launch: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<(T, Option<HashMap<String, AcpUsageJournalCursor>>)> {
    let cursors = resume_usage_boundary(root, attempts);
    Ok((launch()?, cursors))
}

#[cfg(test)]
fn resume_usage_boundary(
    root: &Utf8Path,
    attempts: anyhow::Result<Vec<camino::Utf8PathBuf>>,
) -> Option<HashMap<String, AcpUsageJournalCursor>> {
    attempts.ok().and_then(|dirs| {
        let mut cursors = HashMap::new();
        for dir in dirs {
            cursors
                .entry(attempt_key(root, &dir)?)
                .or_insert_with(|| AcpUsageJournalCursor::before_owner_change(&dir));
        }
        Some(cursors)
    })
}

#[cfg(test)]
pub(crate) fn launch_pending_start<T>(
    admission: Option<super::registry::ClaimAdmission>,
    launch: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<(T, Option<super::registry::ClaimAdmission>)> {
    // Local execution can publish synchronously, but only the remote start result owns the sender.
    let result = launch()?;
    Ok((result, admission))
}

#[cfg(test)]
pub(crate) fn launch_with_admission<T>(
    admission: Option<super::registry::ClaimAdmission>,
    launch: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let result = launch()?;
    if let Some(guard) = admission {
        guard.commit();
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) fn admit_run<R: Runtime>(
    app: &AppHandle<R>,
    session: u64,
    project: &str,
    remote: &str,
    task: &str,
    run: &str,
    initial: Option<&str>,
    claim: UsageClaim,
    parent: Option<&str>,
    require_seed: bool,
) -> Result<Option<super::registry::ClaimAdmission>, MulticaError> {
    let sync = app.state::<crate::multica::loop_::WorkspaceSync>();
    let context = {
        let _binding = sync.current_binding(session)?;
        crate::multica::bridge::desktop_context(app)
    };
    let Some(link) = context.and_then(|context| link(app, session, &context, Some("runtime")))
    else {
        return Ok(None);
    };
    app.state::<TranscriptRegistry>().try_admit_claim(
        session,
        RunKey::new(project, task, run),
        remote,
        link,
        initial,
        claim,
        parent,
        require_seed,
    )
}

pub(crate) fn native_prompt_started<R: Runtime>(
    app: &AppHandle<R>,
    project: &str,
    task: &str,
    run: &str,
    dir: impl FnOnce() -> camino::Utf8PathBuf,
    seq: u64,
) {
    app.state::<TranscriptRegistry>()
        .native_started(&RunKey::new(project, task, run), dir, seq);
}

/// The foreground worker owns the drain deadline, not an ACP callback clone.
/// No task token enters this reporter or the global, display-ID based router.
pub(crate) struct ManagedTranscript(pub(super) Arc<Reporter>);

impl ManagedTranscript {
    pub(crate) fn attach(
        self,
        app: gold_band::app::App,
        run: &gold_band::runtime::RunState,
        observe: impl Fn(&gold_band::app::AcpLiveEventContext, &gold_band::acp::events::AcpUiEvent)
        + Send
        + Sync
        + 'static,
    ) -> (gold_band::app::App, Option<Self>) {
        use gold_band::app::{RuntimeLifecycleEvent as Event, observability::RuntimeLifecycleBus};
        let project = app.paths.project_id.clone();
        let task = run.task_id.clone();
        let uuid = run.task_uuid.clone();
        let id = run.id.clone();
        let reporter = Arc::downgrade(&self.0);
        let owns =
            move |project_id: &str, task_id: &str, task_uuid: &Option<String>, run_id: &str| {
                project_id == project && task_id == task && task_uuid == &uuid && run_id == id
            };
        let changes = GitChanges::new(&app, run);
        self.0.lock().git_changes = Some(changes.clone());
        let live = owns.clone();
        let project = app.paths.project_id.clone();
        let app = app.with_acp_live_update(Arc::new(move |context, event, _| {
            observe(&context, &event);
            if live(
                &project,
                &context.task_id,
                &context.task_uuid,
                &context.run_id,
            ) && let Some(reporter) = reporter.upgrade()
            {
                {
                    let mut state = reporter.lock();
                    if state.closing || state.stopped() || state.settled {
                        return Ok(());
                    }
                    if is_reported_event(&event)
                        && gold_band::acp::branches::event_branch_id(&event)
                            == gold_band::acp::branches::ROOT_BRANCH_ID
                    {
                        state.project.observe_for(&context, &event);
                    }
                }
                changes.observe(&context, &event);
            }
            Ok(())
        }));
        // This producer is now authorized to write exportable usage segments.
        // Only the private subscription handles these; the desktop bridge still
        // receives local-only events and cannot borrow a route by display IDs.
        let bus = RuntimeLifecycleBus::new();
        let paths = app.paths.clone();
        let desktop = app.lifecycle_bus.local_only_producer();
        let reporter = Arc::downgrade(&self.0);
        bus.subscribe_inline(Arc::new(move |event| {
            if let Some(reporter) = reporter.upgrade() {
                match &event {
                    Event::NodeCompleted {
                        project_id,
                        task_id,
                        task_uuid,
                        run_id,
                        attempt_dir,
                        ..
                    } if owns(project_id, task_id, task_uuid, run_id) => {
                        reporter.lock().usage_pending.insert(attempt_dir.clone());
                    }
                    Event::RunPaused {
                        project_id,
                        task_id,
                        task_uuid,
                        run_id,
                        round_id,
                        node_id,
                        attempt_id,
                        pause_reason,
                        node_label,
                        ..
                    } if owns(project_id, task_id, task_uuid, run_id) => {
                        // A paused worker may resume on the same run. Preserve
                        // the usage boundary without reporting a terminal failure.
                        let dir = paths.attempt_dir(task_id, run_id, round_id, node_id, attempt_id);
                        let mut state = reporter.lock();
                        state.usage_pending.insert(dir.into_string());
                        use gold_band::domain::PauseReason;
                        if !matches!(
                            pause_reason,
                            PauseReason::ProcessInterrupted | PauseReason::RuntimeAbnormal
                        ) {
                            state.project.push_error(node_label);
                        }
                    }
                    Event::RunCompleted {
                        project_id,
                        task_id,
                        task_uuid,
                        run_id,
                        outcome,
                        node_label,
                        attempt_dir,
                        ..
                    } if owns(project_id, task_id, task_uuid, run_id) => {
                        let mut state = reporter.lock();
                        state.usage_pending.extend(attempt_dir.iter().cloned());
                        if *outcome != gold_band::domain::RunOutcome::Success {
                            state.project.push_error(node_label);
                        }
                    }
                    _ => {}
                }
            }
            desktop.emit(event);
        }));
        (app.with_lifecycle_bus(bus), Some(self))
    }
}

impl Drop for ManagedTranscript {
    fn drop(&mut self) {
        let reporter = &self.0;
        reporter.close(DRAIN_TIMEOUT);
        // This guard is confined to the blocking execution worker. Never wait
        // in an IPC callback, under the claim lock or in a SQLite transaction.
        tauri::async_runtime::block_on(async {
            if tokio::time::timeout(DRAIN_TIMEOUT, reporter.done.cancelled())
                .await
                .is_err()
            {
                reporter.cancel.cancel();
            }
        });
    }
}

pub(crate) fn observe<R: Runtime>(
    delivery: TranscriptDelivery,
    app: &AppHandle<R>,
    project: &str,
    context: &gold_band::app::AcpLiveEventContext,
    event: &gold_band::acp::events::AcpUiEvent,
) {
    if delivery == TranscriptDelivery::LocalOnly {
        return;
    }
    if !is_reported_event(event)
        || gold_band::acp::branches::event_branch_id(event)
            != gold_band::acp::branches::ROOT_BRANCH_ID
    {
        return;
    }
    app.state::<TranscriptRegistry>()
        .observe_for(project, context, event);
}

/// Taken from the state already read by desktop bootstrap (or by explicit login), before
/// ACP events are admitted. No candidate buffer, filesystem lookup or negative cache.
pub(crate) struct StartupTranscripts {
    origin: Option<RemoteTranscriptOrigin>,
    baselines: Vec<(RunKey, FinishedContinuation)>,
}
impl StartupTranscripts {
    pub(crate) fn new(config: &gold_band::config::RuntimeConfig, state: &StateConfig) -> Self {
        let origin = origin(config);
        let baselines = origin
            .as_ref()
            .map(|o| restore_baselines(state, o))
            .unwrap_or_default();
        Self { origin, baselines }
    }
    pub(crate) fn reauthenticate(
        config: &gold_band::config::RuntimeConfig,
        state: &mut StateConfig,
        same_identity: bool,
        completed: &HashMap<String, RemoteTranscriptContinuity>,
    ) -> (bool, Self) {
        let dirty = if !same_identity {
            let origin = state.remote_transcript_origin.take();
            let continuity = state.remote_transcript_continuity.take();
            origin.is_some() || continuity.is_some()
        } else if let Some(map) = state.remote_transcript_continuity.as_mut() {
            // Disk may lag a failed write even for the exact same owner and remote ID.
            let previous = map.len();
            map.retain(|remote, disk| completed.get(remote) == Some(disk));
            previous != map.len()
        } else {
            false
        };
        (dirty, Self::new(config, state))
    }

    pub(crate) fn stager<R: Runtime>(
        app: &AppHandle<R>,
        generation: u64,
        ctx: &crate::state::DesktopContext,
    ) -> impl FnOnce(Self, Option<&CancellationToken>) + use<R> {
        let registry = app.state::<TranscriptRegistry>().inner().clone();
        let expected = origin(&ctx.config);
        // A historical watermark has neither a claim-bound Runtime nor a live registration.
        let link = link(app, generation, ctx, None);
        move |image, fence| {
            if expected == image.origin {
                registry.restore_fenced(generation, image.baselines, link, fence);
            }
        }
    }
    pub(crate) fn install<R: Runtime>(self, app: &AppHandle<R>, generation: u64) {
        if !self.baselines.is_empty()
            && let Some(ctx) = crate::multica::bridge::desktop_context(app)
        {
            Self::stager(app, generation, &ctx)(self, None);
        }
    }
}

pub(crate) fn safe_component(id: &str) -> bool {
    !id.is_empty()
        && !id.ends_with(['.', ' '])
        && !id.contains(['/', '\\', ':'])
        && !id.chars().any(char::is_control)
}

fn restore_baselines(
    state: &StateConfig,
    origin: &RemoteTranscriptOrigin,
) -> Vec<(RunKey, FinishedContinuation)> {
    if state.remote_transcript_origin.as_ref() != Some(origin) {
        return Vec::new();
    }
    let mut newest = HashSet::new();
    state
        .remote_completed_tasks
        .iter()
        .take(HISTORY_LIMIT)
        .filter_map(|c| {
            if !newest.insert((&c.local_project_id, &c.local_task_id)) {
                return None;
            }
            Some((
                RunKey::new(&c.local_project_id, &c.local_task_id, &c.local_run_id),
                resolve_followup_baseline(state, c)?,
            ))
        })
        .collect()
}
/// 纯函数：从 StateConfig 解析追问续报基线。
///
/// 只认该 local task 的**最新** completed 条目（历史最新在前；旧 remote 已被 rerun 顶替，
/// 向其续报会写错任务）。最新条目无持久水位（旧版本收尾的任务）→ None：seq 基线未知，
/// 盲目续报会与服务端既有行交错，宁可不报（与升级前行为一致）。
fn resolve_followup_baseline(
    state: &StateConfig,
    newest: &RemoteCompletedTask,
) -> Option<FinishedContinuation> {
    let continuity = state
        .remote_transcript_continuity
        .as_ref()?
        .get(&newest.remote_task_id)?;
    let owner = continuity.owner.as_ref()?;
    // These IDs are used as directory components when replaying pending local usage.
    if ![&owner.project_id, &owner.task_id, &owner.run_id]
        .into_iter()
        .all(|id| safe_component(id))
        || owner.project_id != newest.local_project_id
        || owner.task_id != newest.local_task_id
        || owner.run_id != newest.local_run_id
    {
        return None;
    }
    Some(FinishedContinuation {
        remote_task_id: newest.remote_task_id.clone(),
        last_seq: continuity.last_seq,
        usage_scope: continuity.usage_scope,
        usage_pending: continuity.usage_pending.clone(),
        usage_cursors: continuity.usage_cursors.clone(),
        usage_seed: continuity
            .usage_rows
            .iter()
            .map(|row| UsageRow {
                provider: row.provider.clone(),
                model: row.model.clone(),
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                cache_read_tokens: row.cache_read_tokens,
                cache_write_tokens: row.cache_write_tokens,
                // 恒 0：无权威费用，服务端按费率估算（协议约定）。
                cost_usd_ticks: 0,
            })
            .collect(),
    })
}

impl FinishedContinuation {
    pub(super) fn durable(&self, key: &RunKey) -> RemoteTranscriptContinuity {
        RemoteTranscriptContinuity {
            owner: Some(key.owner()),
            last_seq: self.last_seq,
            usage_scope: self.usage_scope,
            usage_pending: self.usage_pending.clone(),
            usage_cursors: self.usage_cursors.clone(),
            usage_rows: self
                .usage_seed
                .iter()
                .map(|row| RemoteTranscriptUsageRow {
                    provider: row.provider.clone(),
                    model: row.model.clone(),
                    input_tokens: row.input_tokens,
                    output_tokens: row.output_tokens,
                    cache_read_tokens: row.cache_read_tokens,
                    cache_write_tokens: row.cache_write_tokens,
                })
                .collect(),
        }
    }
}

fn apply_continuation_write(state: &mut StateConfig, key: &RunKey, seed: &FinishedContinuation) {
    state
        .remote_transcript_continuity
        .get_or_insert_with(HashMap::new)
        .insert(seed.remote_task_id.clone(), seed.durable(key));
}

/// Protect first-run closes until the same state transaction publishes their completed history.
/// The live set comes from current runtime claim owners, not orphanable disk checkpoints.
fn prune_continuity(state: &mut StateConfig, current: &str, live: &[String]) {
    let Some(map) = state.remote_transcript_continuity.as_mut() else {
        return;
    };
    let keep: HashSet<_> = live
        .iter()
        .map(String::as_str)
        .chain(
            state
                .remote_completed_tasks
                .iter()
                .map(|c| c.remote_task_id.as_str()),
        )
        .collect();
    map.retain(|key, _| key == current || keep.contains(key.as_str()));
}

fn is_reported_event(event: &gold_band::acp::events::AcpUiEvent) -> bool {
    match event.kind.as_str() {
        "textDelta" | "toolCall" | "toolCallUpdate" | "userTextDelta" => true,
        "thoughtDelta" => super::model::REPORT_THINKING,
        _ => false,
    }
}

pub(crate) fn report_error<R: Runtime>(
    delivery: TranscriptDelivery,
    app: &AppHandle<R>,
    project: &str,
    task: &str,
    run: &str,
    message: &str,
) {
    if delivery == TranscriptDelivery::LocalOnly {
        return;
    }
    if let Some(reg) = app.try_state::<TranscriptRegistry>() {
        reg.error(&RunKey::new(project, task, run), message);
    }
}
pub(crate) fn accumulate_usage<R: Runtime>(
    delivery: TranscriptDelivery,
    app: &AppHandle<R>,
    project: &str,
    task: &str,
    run: &str,
    dir: &str,
) {
    if delivery == TranscriptDelivery::LocalOnly {
        return;
    }
    if let Some(reg) = app.try_state::<TranscriptRegistry>() {
        reg.usage(&RunKey::new(project, task, run), dir);
    }
}
pub(crate) async fn finish_run<R: Runtime>(
    delivery: TranscriptDelivery,
    app: &AppHandle<R>,
    project: &str,
    task: &str,
    run: &str,
    timeout: Duration,
) {
    if delivery == TranscriptDelivery::LocalOnly {
        return;
    }
    if let Some(done) = app
        .try_state::<TranscriptRegistry>()
        .and_then(|r| r.close(&RunKey::new(project, task, run), timeout))
    {
        let _ = tokio::time::timeout(timeout, done.cancelled()).await;
    }
}

/// 捕获续报基线（纯读取）：`last_seq` = 已分配的最后一个 seq（`next_seq - 1`），
/// 用量 = 该任务截至当前的累计行。
pub(super) fn capture_continuation(reporter: &Reporter) -> FinishedContinuation {
    let state = reporter.lock();
    FinishedContinuation {
        remote_task_id: reporter.remote_task_id.clone(),
        last_seq: state.next_seq.saturating_sub(1),
        usage_seed: state.usage.rows(),
        usage_scope: state.usage.scope,
        usage_pending: state
            .usage_pending
            .union(&state.usage_inflight)
            .filter_map(|dir| attempt_key(&reporter.run_root, Utf8Path::new(dir)))
            .collect(),
        usage_cursors: state.usage.cursors.clone(),
    }
}

/// 持久化续报基线（with_state 原子 RMW；失败仅 warn——内存快路径仍然生效，降级为本会话内续报）。
fn persist_continuation<R: Runtime>(
    app: &AppHandle<R>,
    connection: &CancellationToken,
    origin: &RemoteTranscriptOrigin,
    key: &RunKey,
    continuation: &FinishedContinuation,
) {
    let Some(context) = app
        .try_state::<crate::state::DesktopState>()
        .and_then(|desktop| desktop.context().ok())
    else {
        return;
    };
    if let Err(error) = context.app().with_state(|state| {
        let dirty = write_if_connected(state, connection, origin, key, continuation, || {
            crate::multica::loop_::active_run_remote_ids(app)
        });
        (dirty, ())
    }) {
        warn!(
            task = %continuation.remote_task_id,
            %error,
            "multica transcript continuity persist failed"
        );
    }
}

/// Called inside state.json's serialized RMW. A boundary cancels before taking that
/// same RMW: accepted writes precede the clear; delayed writes cannot resurrect it.
fn write_if_connected(
    state: &mut StateConfig,
    connection: &CancellationToken,
    origin: &RemoteTranscriptOrigin,
    key: &RunKey,
    seed: &FinishedContinuation,
    live: impl FnOnce() -> Vec<String>,
) -> bool {
    if connection.is_cancelled() {
        return false;
    }
    if state.remote_transcript_origin.as_ref() != Some(origin) {
        state.remote_transcript_continuity = None;
        state.remote_transcript_origin = Some(origin.clone());
    }
    apply_continuation_write(state, key, seed);
    prune_continuity(state, &seed.remote_task_id, &live());
    true
}

pub(super) async fn run_worker(reporter: Arc<Reporter>) {
    let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut closing_usage_attempted = false;
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = reporter.notify.notified() => {}
        }

        let (batch, pending_usage, closing, stopped) = {
            let mut guard = reporter.lock();
            let state = &mut *guard;
            if state.closing {
                // 收尾拍：兜底补出始终没等到实质输入/终态的工具行，再排空。
                state.project.finalize();
            } else {
                // 文本按 flush 节奏成段：不跨批次累积成一个巨块。
                state.project.close_segment();
            }
            let batch = state
                .project
                .drain(&mut state.next_seq, &reporter.runtime_id);
            let pending_usage: Vec<String> = state.usage_pending.iter().cloned().collect();
            state
                .usage_inflight
                .extend(std::mem::take(&mut state.usage_pending));
            (batch, pending_usage, state.closing, state.stopped())
        };

        if !pending_usage.is_empty() && !stopped {
            reporter.refresh_usage(&pending_usage).await;
        }

        if stopped {
            return;
        }
        if !batch.is_empty()
            && !reporter
                .send(TaskReport {
                    messages: &batch,
                    ..Default::default()
                })
                .await
        {
            return;
        }

        // Close may have started during the message send. Count this usage attempt
        // toward the final snapshot, but still finalize messages on a closing tick.
        let (dirty, closing_now) = {
            let mut state = reporter.lock();
            (std::mem::take(&mut state.usage_dirty), state.closing)
        };
        if dirty || (closing && batch.is_empty() && !closing_usage_attempted) {
            closing_usage_attempted = closing_now;
            if !report_usage(&reporter).await {
                return;
            }
        }
        if closing && !batch.is_empty() {
            reporter.notify.notify_one();
            continue;
        }
        if closing {
            let changes = reporter.lock().git_changes.take();
            if let Some(changes) = changes
                && reporter.current_client().is_some()
            {
                let repositories = changes.collect().await;
                for git_repositories in repositories.chunks(MAX_GIT_REPOSITORIES) {
                    if !reporter
                        .send(TaskReport {
                            git_repositories,
                            ..Default::default()
                        })
                        .await
                    {
                        return;
                    }
                }
            }
            let done = reporter.lock().done.take();
            if let Some(done) = done {
                let _ = done.send(());
            }
            return;
        }
    }
}

impl Reporter {
    fn current_client(&self) -> Option<MulticaClient> {
        if self.cancel.is_cancelled() || self.lock().stopped() {
            return None;
        }
        (self.client)()
    }

    /// Recheck the captured claim before every batch, including after async Git collection.
    /// A lost grant ends the whole worker. Other errors discard only the current batch.
    async fn send(&self, report: TaskReport<'_>) -> bool {
        let Some(client) = self.current_client() else {
            return !self.cancel.is_cancelled() && !self.lock().stopped();
        };
        if let Err(error) = client
            .post_task_report(&self.remote_task_id, &self.runtime_id, report)
            .await
        {
            let stop = error.stops_reporting();
            warn!(task = %self.remote_task_id, stop, %error, "multica task report dropped");
            if stop {
                self.lock().reporting_stop.cancel();
                return false;
            }
        }
        true
    }
}

async fn report_usage(reporter: &Reporter) -> bool {
    let rows = {
        let state = reporter.lock();
        if state.stopped() || reporter.continuation.is_cancelled() {
            return false;
        }
        state.usage.rows()
    };
    // Count the real envelope once per batch and only the JSON row plus a comma thereafter.
    // An oversized model/provider cannot be truncated without changing its aggregation key.
    let mut pending = rows.as_slice();
    while let Some(first) = pending.first() {
        let mut bytes = TaskReport {
            usage: std::slice::from_ref(first),
            ..Default::default()
        }
        .body_len(&reporter.runtime_id);
        if bytes > MAX_REPORT_BYTES {
            warn!(task = %reporter.remote_task_id, bytes, "multica oversized usage row dropped");
            pending = &pending[1..];
            continue;
        }
        let mut count = 1;
        for row in pending.iter().take(MAX_USAGE_ROWS).skip(1) {
            bytes = bytes
                .saturating_add(1)
                .saturating_add(super::tool_input::serialized_len(row));
            if bytes > MAX_REPORT_BYTES {
                break;
            }
            count += 1;
        }
        let (usage, rest) = pending.split_at(count);
        if !reporter
            .send(TaskReport {
                usage,
                ..Default::default()
            })
            .await
        {
            return false;
        }
        pending = rest;
    }
    true
}

/// token 用量累计器：按 `(provider, model)` 汇总，按 `(attempt_dir, turn_seq)` 去重。
#[derive(Default)]
struct UsageAccumulator {
    cursors: HashMap<String, AcpUsageJournalCursor>,
    scope: RemoteUsageScope,
    totals: BTreeMap<(String, String), TokenSums>,
}

impl UsageAccumulator {
    /// 以历史累计行为种子构造（追问 run，M5-de）：服务端按 `(task_id, provider, model)`
    /// 整体替换，追问 run 的新增用量必须在旧累计之上继续加，否则历史用量被覆盖丢失。
    fn seeded(continuation: Option<&FinishedContinuation>) -> Self {
        let mut accumulator = Self::default();
        if let Some(c) = continuation {
            let portable = c.usage_cursors.keys().all(|key| valid_locator(key));
            if portable {
                accumulator.cursors.clone_from(&c.usage_cursors);
            }
            // Totals belong to the remote task. An explicitly fresh local run may
            // inherit them without inheriting any old local journal locators.
            accumulator.scope = if portable {
                c.usage_scope
            } else {
                RemoteUsageScope::Unattributed
            };
            accumulator.apply_seed(&c.usage_seed);
        }
        accumulator
    }

    fn apply_seed(&mut self, seed: &[UsageRow]) {
        for row in seed {
            let key = (row.provider.clone(), row.model.clone());
            let totals = self.totals.entry(key).or_default();
            totals.add(
                row.input_tokens,
                row.output_tokens,
                row.cache_read_tokens,
                row.cache_write_tokens,
            );
        }
    }
}

#[derive(Default, Clone, Copy)]
struct TokenSums {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl TokenSums {
    fn add(&mut self, input: u64, output: u64, cache_read: u64, cache_write: u64) {
        self.input = self.input.saturating_add(input);
        self.output = self.output.saturating_add(output);
        self.cache_read = self.cache_read.saturating_add(cache_read);
        self.cache_write = self.cache_write.saturating_add(cache_write);
    }
}

impl UsageAccumulator {
    /// 返回是否有新片段被累计。
    fn merge(&mut self, segments: Vec<gold_band::acp::usage::AcpPromptUsageSegment>) -> bool {
        let mut merged = false;
        for segment in segments {
            // provider 归一化为 trim+小写：服务端按 (task_id, provider, model) UPSERT 且自动小写
            // provider，若本端按原始大小写分桶，"Anthropic"/"anthropic" 会在服务端落到同一行
            // 先后覆盖 → 少算 token。聚合键必须与服务端归一化一致；model 服务端不归一化，保持原样。
            // provider 为空串 → 服务端从任务 runtime 回填（协议约定），无需本端兜底。
            let key = (
                segment
                    .provider
                    .map(|provider| provider.trim().to_ascii_lowercase())
                    .unwrap_or_default(),
                segment.model.unwrap_or_default(),
            );
            let totals = self.totals.entry(key).or_default();
            totals.add(
                segment.usage.input_tokens.unwrap_or(0),
                segment.usage.output_tokens.unwrap_or(0),
                segment.usage.cached_read_tokens.unwrap_or(0),
                segment.usage.cached_write_tokens.unwrap_or(0),
            );
            merged = true;
        }
        merged
    }

    fn rows(&self) -> Vec<UsageRow> {
        self.totals
            .iter()
            .filter(|(_, totals)| {
                totals.input > 0
                    || totals.output > 0
                    || totals.cache_read > 0
                    || totals.cache_write > 0
            })
            .map(|((provider, model), totals)| UsageRow {
                provider: provider.clone(),
                model: model.clone(),
                input_tokens: totals.input,
                output_tokens: totals.output,
                cache_read_tokens: totals.cache_read,
                cache_write_tokens: totals.cache_write,
                // 无权威费用：0 让服务端按费率估算（协议约定）。
                cost_usd_ticks: 0,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::REPORT_OK;
    use super::*;

    fn reporter() -> Arc<Reporter> {
        Arc::new(Reporter::new(
            "task-1".to_string(),
            Arc::new(|| None),
            None,
            None,
        ))
    }

    fn key() -> RunKey {
        RunKey::new("proj-1", "task", "run-1")
    }
    fn test_origin() -> RemoteTranscriptOrigin {
        RemoteTranscriptOrigin {
            server: "https://one.test".into(),
            account: "one@test".into(),
        }
    }
    fn test_link() -> Link {
        Link {
            runtime_id: Some("runtime".into()),
            run_root: Arc::new(|_| {
                camino::Utf8PathBuf::from_path_buf(std::env::temp_dir()).unwrap()
            }),
            client: Arc::new(|| None),
            persist: Arc::new(|_, _, _| {}),
        }
    }
    fn turn_finished() -> gold_band::app::RuntimeLifecycleEvent {
        use gold_band::app::{AcpTurnBatchProgress, AcpTurnOutcome, RuntimeLifecycleEvent};
        RuntimeLifecycleEvent::AcpTurnFinished {
            event_id: "event".into(),
            occurred_at: String::new(),
            scheduled_occurrence_id: None,
            project_id: key().0,
            task_id: key().1,
            run_id: key().2,
            task_uuid: None,
            round_id: "r".into(),
            node_id: "n".into(),
            attempt_id: "a".into(),
            outer_node_id: None,
            outer_attempt_id: None,
            turn_id: "turn".into(),
            agent_label: String::new(),
            outcome: AcpTurnOutcome::Completed,
            batch_progress: AcpTurnBatchProgress::terminal(1),
            task_title: None,
            attempt_dir: None,
        }
    }
    fn node_completed(dir: &Utf8Path) -> gold_band::app::RuntimeLifecycleEvent {
        gold_band::app::RuntimeLifecycleEvent::NodeCompleted {
            project_id: key().0,
            task_id: key().1,
            run_id: key().2,
            task_uuid: None,
            run_uuid: None,
            round_id: "r".into(),
            round_uuid: None,
            round_index: None,
            node_id: "n".into(),
            node_uuid: None,
            attempt_id: "a".into(),
            repo_root: String::new(),
            seq: None,
            node_name: String::new(),
            agent_type: None,
            resolved_model: None,
            started_at: String::new(),
            finished_at: None,
            outcome: "SUCCESS".into(),
            attempt_dir: dir.to_string(),
            suppress_sentinel: false,
            metrics_unit_kind: None,
            child_run_id: None,
        }
    }
    fn text(content: &str) -> gold_band::acp::events::AcpUiEvent {
        let mut e = gold_band::acp::events::normalize_session_update(
            1,
            None,
            &serde_json::json!({"sessionUpdate":"user_message_chunk"}),
        );
        e.kind = "userTextDelta".into();
        e.content = Some(content.to_owned());
        e.raw = Some(serde_json::json!({"source":"goldBandPrompt","originalUserText":true}));
        e
    }
    fn persisted(
        state: &StateConfig,
        project: &str,
        task: &str,
        run: &str,
    ) -> Option<FinishedContinuation> {
        restore_baselines(state, &test_origin())
            .into_iter()
            .find(|(k, _)| k == &RunKey::new(project, task, run))
            .map(|(_, s)| s)
    }
    #[test]
    fn live_route_rejects_foreign_project_with_identical_labels() {
        let reg = TranscriptRegistry::default();
        reg.restore(0, vec![], None);
        reg.register(0, key(), "remote", test_link(), None);
        assert!(reg.active(&key()).is_some());
        for foreign in [
            RunKey::new("proj-2", "task", "run-1"),
            RunKey::new("proj-1", "task", "run-2"),
        ] {
            reg.observe(foreign.clone(), &text("foreign"));
            assert!(reg.active(&foreign).is_none());
            assert!(reg.close(&foreign, DRAIN_TIMEOUT).is_none());
        }
        reg.reset(1);
    }
    #[test]
    fn restart_lookup_requires_both_owning_project_and_completed_run() {
        let mut state = StateConfig::default();
        state
            .remote_completed_tasks
            .push(completed_entry("remote", "task"));
        state.remote_transcript_continuity =
            Some(HashMap::from([("remote".into(), Default::default())]));
        assert!(
            persisted(&state, "proj-1", "task", "run-1").is_none(),
            "unproven legacy origin"
        );
        state.remote_transcript_origin = Some(test_origin());
        assert!(
            persisted(&state, "proj-1", "task", "run-1").is_none(),
            "no claim locator"
        );
        let watermark = state
            .remote_transcript_continuity
            .as_mut()
            .unwrap()
            .get_mut("remote")
            .unwrap();
        watermark.owner = Some(RunKey::new("prior-project", "task", "run-1").owner());
        assert!(
            persisted(&state, "proj-1", "task", "run-1").is_none(),
            "reused remote ID must not join an unrelated completed row"
        );
        state
            .remote_transcript_continuity
            .as_mut()
            .unwrap()
            .get_mut("remote")
            .unwrap()
            .owner = Some(key().owner());
        assert!(persisted(&state, "proj-1", "task", "run-1").is_some());
        assert!(persisted(&state, "proj-2", "task", "run-1").is_none());
        assert!(persisted(&state, "proj-1", "task", "run-2").is_none());
        for origin in [
            RemoteTranscriptOrigin {
                account: "other".into(),
                ..test_origin()
            },
            RemoteTranscriptOrigin {
                server: "https://other.test".into(),
                ..test_origin()
            },
        ] {
            assert!(restore_baselines(&state, &origin).is_empty());
        }
    }
    #[test]
    fn matching_but_nonlocal_owner_components_cannot_restore_journals() {
        for id in ["", ".", "..", "a/b", "a\\b", "C:run"] {
            let mut state = StateConfig::default();
            let mut row = completed_entry("remote", "task");
            row.local_run_id = id.into();
            state.remote_transcript_origin = Some(test_origin());
            state.remote_transcript_continuity = Some(HashMap::from([(
                "remote".into(),
                RemoteTranscriptContinuity {
                    owner: Some(RunKey::new("proj-1", "task", id).owner()),
                    ..Default::default()
                },
            )]));
            state.remote_completed_tasks.push(row);
            assert!(
                restore_baselines(&state, &test_origin()).is_empty(),
                "invalid run {id:?}"
            );
        }
    }

    #[test]
    fn disconnect_clears_durable_transcript_scope() {
        let mut state = StateConfig::default();
        state.remote_transcript_continuity =
            Some(HashMap::from([("remote".into(), Default::default())]));
        crate::multica::config::clear_multica_state_indices(&mut state);
        assert!(
            state.remote_transcript_continuity.is_none(),
            "old connection left resumable watermark"
        );
    }
    #[test]
    fn same_account_reconnect_fences_delayed_watermark_write() {
        let reg = TranscriptRegistry::default();
        let origin = test_origin();
        let mut state = StateConfig::default();
        let old = reg.connection(0).unwrap();
        let accepted = cont("remote", 8, vec![]);
        assert!(write_if_connected(
            &mut state,
            &old,
            &origin,
            &key(),
            &accepted,
            Vec::new
        ));
        reg.reset(1);
        crate::multica::config::clear_multica_state_indices(&mut state);
        reg.reset(2); // Same server AND account. Origin comparison alone cannot fence this write.
        let current = reg.connection(2).unwrap();
        let fresh = cont("remote", 2, vec![]);
        assert!(write_if_connected(
            &mut state,
            &current,
            &origin,
            &key(),
            &fresh,
            Vec::new
        ));
        assert!(!write_if_connected(
            &mut state,
            &old,
            &origin,
            &key(),
            &accepted,
            || panic!("stale writer touched runtime state")
        ));
        assert_eq!(
            state.remote_transcript_continuity.unwrap()["remote"].last_seq,
            2
        );
    }

    #[test]
    fn same_account_reauth_restores_only_exact_completed_mirror() {
        let config = gold_band::config::RuntimeConfig {
            desktop_multica_base_url: Some(test_origin().server),
            desktop_multica_account: Some(gold_band::config::MulticaAccountRef {
                name: None,
                email: Some(test_origin().account),
            }),
            ..Default::default()
        };
        for (disk_seq, disk_tokens, expected) in [(7, 10, false), (8, 9, false), (8, 10, true)] {
            let registry = TranscriptRegistry::default();
            let seed = cont("remote", 8, vec![seed_row("p", "m", 10)]);
            registry.restore(0, vec![(key(), seed)], Some(test_link()));
            let (_, mirror) = registry.begin_login(1);
            let mut cfg = StateConfig::default();
            cfg.remote_transcript_origin = origin(&config);
            cfg.remote_completed_tasks
                .push(completed_entry("remote", "task"));
            let disk = cont("remote", disk_seq, vec![seed_row("p", "m", disk_tokens)]);
            cfg.remote_transcript_continuity =
                Some(HashMap::from([("remote".into(), disk.durable(&key()))]));
            let (dirty, restored) =
                StartupTranscripts::reauthenticate(&config, &mut cfg, true, &mirror);
            assert_eq!(dirty, !expected);
            assert_eq!(restored.baselines.len(), usize::from(expected));
            assert_eq!(
                cfg.remote_transcript_continuity
                    .unwrap()
                    .contains_key("remote"),
                expected
            );
        }
    }

    #[test]
    fn retirement_during_staged_login_and_history_rollover_cannot_reactivate_owner() {
        use crate::multica::bridge::{
            MAX_MULTICA_COMPLETED_HISTORY, record_completed_task, remove_completed_task_entry,
        };
        let registry = TranscriptRegistry::default();
        let seed = cont("remote", 4, vec![]);
        let (fence, _) = registry.begin_login(1);
        registry.restore_fenced(
            1,
            vec![(key(), seed.clone())],
            Some(test_link()),
            Some(&fence),
        );
        registry.observe(key(), &text("before commit"));
        assert!(registry.active(&key()).is_none());
        let mut state = StateConfig::default();
        state
            .remote_completed_tasks
            .push(completed_entry("remote", "task"));
        assert!(remove_completed_task_entry(
            &mut state,
            "ws-1",
            "remote",
            ("proj-1", "task", "run-1"),
            Some(&registry)
        ));
        registry.publish_login(1);
        registry.observe(key(), &text("retired"));
        assert!(registry.active(&key()).is_none());
        registry.restore(1, vec![(key(), seed.clone())], Some(test_link()));
        state
            .remote_completed_tasks
            .push(completed_entry("remote", "task"));
        state.remote_transcript_continuity =
            Some(HashMap::from([("remote".into(), seed.durable(&key()))]));
        for i in 0..MAX_MULTICA_COMPLETED_HISTORY {
            record_completed_task(
                &mut state,
                completed_entry(&format!("r-{i}"), "other"),
                Some(&registry),
            );
        }
        assert_eq!(
            state.remote_completed_tasks.len(),
            MAX_MULTICA_COMPLETED_HISTORY
        );
        assert!(
            !state
                .remote_transcript_continuity
                .unwrap()
                .contains_key("remote")
        );
        registry.observe(key(), &text("evicted"));
        assert!(registry.active(&key()).is_none());
        let (revoked, _) = registry.begin_login(2);
        registry.reset(2); // A simultaneous disconnect advanced the still-visible generation to 2.
        registry.restore_fenced(2, vec![(key(), seed)], Some(test_link()), Some(&revoked));
        assert!(registry.baseline(&key()).is_none());
    }
    #[tokio::test]
    async fn explicit_removal_revokes_only_the_observed_owner_and_fences_dispatched_write() {
        use crate::multica::bridge::remove_completed_task_entry;
        let locator = ("proj-1", "task", "run-1");
        let registry = TranscriptRegistry::default();
        let state = Arc::new(Mutex::new(StateConfig::default()));
        let (started, waiting) = tokio::sync::oneshot::channel();
        let started = Mutex::new(Some(started));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let state_for_write = state.clone();
        let link = Link {
            persist: Arc::new(move |fence, key, seed| {
                started.lock().unwrap().take().unwrap().send(()).unwrap();
                if gate
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .is_err()
                {
                    return;
                }
                assert!(!write_if_connected(
                    &mut state_for_write.lock().unwrap(),
                    fence,
                    &test_origin(),
                    key,
                    seed,
                    Vec::new
                ));
            }),
            ..test_link()
        };
        let seed = cont("remote", 8, vec![]);
        registry.restore(0, vec![(key(), seed.clone())], Some(link));
        {
            let mut cfg = state.lock().unwrap();
            cfg.remote_transcript_continuity =
                Some(HashMap::from([("remote".into(), seed.durable(&key()))]));
            cfg.remote_completed_tasks
                .push(completed_entry("remote", "different-owner"));
            // Same remote id, different observed execution: the replacement and both
            // the durable watermark and registry baseline must survive a stale click.
            assert!(!remove_completed_task_entry(
                &mut cfg,
                "ws-1",
                "remote",
                locator,
                Some(&registry)
            ));
            assert_eq!(cfg.remote_completed_tasks.len(), 1);
            assert!(registry.baseline(&key()).is_some());
            assert!(
                cfg.remote_transcript_continuity
                    .as_ref()
                    .unwrap()
                    .contains_key("remote")
            );
            assert!(remove_completed_task_entry(
                &mut cfg,
                "ws-1",
                "remote",
                ("proj-1", "different-owner", "run-1"),
                Some(&registry)
            ));
            assert!(registry.baseline(&key()).is_some());
            assert!(
                cfg.remote_transcript_continuity
                    .as_ref()
                    .unwrap()
                    .contains_key("remote")
            );
            cfg.remote_completed_tasks
                .push(completed_entry("remote", "task"));
        }
        registry.observe(key(), &text("followup"));
        let worker = registry.active(&key()).unwrap();
        registry.close_turn(&key());
        tokio::time::timeout(Duration::from_secs(3), waiting)
            .await
            .unwrap()
            .unwrap();
        registry.observe(key(), &text("pending"));
        assert!(remove_completed_task_entry(
            &mut state.lock().unwrap(),
            "ws-1",
            "remote",
            locator,
            Some(&registry)
        ));
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), worker.done.cancelled())
            .await
            .unwrap();
        assert!(
            !state
                .lock()
                .unwrap()
                .remote_transcript_continuity
                .as_ref()
                .unwrap()
                .contains_key("remote")
        );
        registry.observe(key(), &text("retired"));
        assert!(registry.active(&key()).is_none() && registry.baseline(&key()).is_none());
    }

    #[tokio::test]
    async fn close_drains_more_than_one_row_and_byte_limited_batch() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        for (size, batches) in [(2, 3), (2000, 4)] {
            let (url, requests) = mock_http_responses(vec![(200, REPORT_OK); batches]);
            let client = test_client(url);
            let reporter = Arc::new(Reporter::new(
                "task".into(),
                Arc::new(move || Some(client.clone())),
                None,
                None,
            ));
            for _ in 0..450 {
                reporter.lock().project.push_error(&"x".repeat(size));
            }
            reporter.request_finish();
            run_worker(reporter.clone()).await;
            assert_eq!(reporter.lock().next_seq, 451);
            let mut seqs = vec![];
            for request in requests.join().unwrap() {
                let body = request.split_once("\r\n\r\n").unwrap().1;
                assert!(body.len() <= super::super::model::MAX_BATCH_BYTES);
                let json: serde_json::Value = serde_json::from_str(body).unwrap();
                let batch = json["messages"].as_array().unwrap();
                assert!(batch.len() <= 200);
                seqs.extend(batch.iter().map(|m| m["seq"].as_u64().unwrap()));
            }
            assert_eq!(seqs, (1..=450).collect::<Vec<_>>());
        }
    }
    #[tokio::test]
    async fn close_reports_new_usage_once_between_message_batches() {
        use super::super::model::MAX_BATCH_MESSAGES;
        use crate::multica::client::{test_client, tests::mock_http_responses};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
        let dir = root.join("rounds/r/nodes/n/attempt-1");
        write_usage_turn(&dir, 1, 10);
        write_usage_turn(&dir, 2, 32);
        for close_during_send in [false, true] {
            let (url, requests) = mock_http_responses(vec![(200, REPORT_OK); 3]);
            let client = test_client(url);
            let calls = Arc::new(AtomicUsize::new(0));
            let checked = calls.clone();
            let reporter = Arc::new_cyclic(|worker: &std::sync::Weak<Reporter>| {
                let worker = worker.clone();
                Reporter::with_run_root(
                    "task".into(),
                    "runtime",
                    Arc::new(move || {
                        if checked.fetch_add(1, Ordering::SeqCst) == 0 && close_during_send {
                            worker.upgrade().unwrap().request_finish();
                        }
                        Some(client.clone())
                    }),
                    Some("first"),
                    None,
                    root.clone(),
                )
            });
            for _ in 0..MAX_BATCH_MESSAGES {
                reporter.lock().project.push_error("more");
            }
            reporter.lock().usage_pending.insert(dir.to_string());
            if !close_during_send {
                reporter.request_finish();
            }
            run_worker(reporter).await;
            let reports: Vec<serde_json::Value> = requests
                .join()
                .unwrap()
                .iter()
                .map(|r| serde_json::from_str(r.split_once("\r\n\r\n").unwrap().1).unwrap())
                .collect();
            assert_eq!(reports[0]["messages"][0]["seq"], 1);
            assert_eq!(reports[1]["usage"][0]["input_tokens"], 42);
            assert_eq!(reports[2]["messages"][0]["seq"], MAX_BATCH_MESSAGES + 1);
            assert_eq!(
                calls.load(Ordering::SeqCst),
                3,
                "close during send: {close_during_send}"
            );
        }
    }

    #[tokio::test]
    async fn usage_reports_split_at_row_and_encoded_body_limits_without_losing_neighbors() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        let (url, requests) = mock_http_responses(vec![(200, REPORT_OK); 4]);
        let client = test_client(url);
        let reporter = Arc::new(Reporter::new(
            "remote".into(),
            Arc::new(move || Some(client.clone())),
            None,
            None,
        ));
        let mut rows: Vec<_> = (0..=MAX_USAGE_ROWS)
            .map(|i| seed_row("a", &format!("m{i:02}"), 1))
            .collect();
        let mut exact = seed_row("b", "模型\"", 2);
        let used = TaskReport {
            usage: std::slice::from_ref(&exact),
            ..Default::default()
        }
        .body_len(&reporter.runtime_id);
        exact.model.push_str(&"x".repeat(MAX_REPORT_BYTES - used));
        let mut oversized = exact.clone();
        oversized.model.push('x');
        rows.extend([exact, oversized, seed_row("c", "last", 3)]);
        reporter.lock().usage.apply_seed(&rows);
        reporter.request_finish();
        run_worker(reporter).await;
        let batches: Vec<_> = requests
            .join()
            .unwrap()
            .iter()
            .map(|request| {
                assert!(request.starts_with("POST /api/daemon/tasks/remote/report "));
                let raw = request.split_once("\r\n\r\n").unwrap().1;
                assert!(raw.len() <= MAX_REPORT_BYTES);
                let body: serde_json::Value = serde_json::from_str(raw).unwrap();
                assert_eq!(body["runtime_id"], "runtime");
                let usage = body["usage"].as_array().unwrap();
                if usage[0]["provider"] == "b" {
                    assert_eq!(raw.len(), MAX_REPORT_BYTES);
                }
                (usage.len(), usage[0]["input_tokens"].as_u64().unwrap())
            })
            .collect();
        assert_eq!(batches, [(MAX_USAGE_ROWS, 1), (1, 1), (1, 2), (1, 3)]);
    }

    #[tokio::test]
    async fn authority_loss_stops_same_tick_usage_and_remaining_batches() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        use std::sync::atomic::{AtomicUsize, Ordering};
        for status in [401, 403, 404, 409] {
            for initial in [Some("first"), None] {
                let (url, requests) = mock_http_responses(vec![(status, "{}")]);
                let client = test_client(url);
                let calls = Arc::new(AtomicUsize::new(0));
                let checked = calls.clone();
                let reporter = Arc::new(Reporter::new(
                    "remote".into(),
                    Arc::new(move || {
                        checked.fetch_add(1, Ordering::SeqCst);
                        Some(client.clone())
                    }),
                    initial,
                    None,
                ));
                let rows: Vec<_> = (0..=MAX_USAGE_ROWS)
                    .map(|i| seed_row("p", &i.to_string(), 1))
                    .collect();
                reporter.lock().usage.apply_seed(&rows);
                reporter.lock().usage_dirty = true;
                reporter.request_finish();
                run_worker(reporter.clone()).await;
                let request = requests.join().unwrap().pop().unwrap();
                let body: serde_json::Value =
                    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(body["messages"].is_array(), initial.is_some());
                assert_eq!(body["usage"].is_array(), initial.is_none());
                assert!(reporter.lock().stopped(), "status={status}");
                assert_eq!(calls.load(Ordering::SeqCst), 1);
            }
        }
    }

    #[test]
    fn managed_transient_client_unavailability_skips_one_batch_and_rechecks_the_next() {
        use super::super::model::MAX_BATCH_MESSAGES;
        use crate::multica::client::{test_client, tests::mock_http_responses};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let checked = calls.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let reporter = TranscriptRegistry::default()
            .managed(
                0,
                "remote",
                "claimed-runtime",
                Arc::new(move || {
                    if checked.fetch_add(1, Ordering::SeqCst) == 0 {
                        return None; // Registration read would block for this batch only.
                    }
                    let (url, requests) = mock_http_responses(vec![(200, REPORT_OK)]);
                    send.send(requests).unwrap();
                    Some(test_client(url))
                }),
                Default::default(),
                "",
                camino::Utf8PathBuf::new(),
            )
            .unwrap();
        {
            let mut state = reporter.0.lock();
            for _ in 0..MAX_BATCH_MESSAGES {
                state.project.push_error("skipped");
            }
            state.project.push_error("recovered");
        }
        drop(reporter);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "must recheck the next batch"
        );
        let request = receive.try_recv().unwrap().join().unwrap().pop().unwrap();
        assert!(request.starts_with("POST /api/daemon/tasks/remote/report "));
        let body: serde_json::Value =
            serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["runtime_id"], "claimed-runtime");
        let batch = body["messages"].as_array().unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0]["seq"], MAX_BATCH_MESSAGES + 1);
        assert_eq!(batch[0]["content"], "recovered");
    }

    #[test]
    fn managed_drain_rechecks_registration_before_each_batch_and_stops_on_replacement() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (url, requests) =
            mock_http_responses(vec![(200, REPORT_OK), (200, r#"{"status":"running"}"#)]);
        let client = test_client(url);
        let sender = client.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let checked = calls.clone();
        let reporting_stop = CancellationToken::new();
        let retired = reporting_stop.clone();
        let reporter = TranscriptRegistry::default()
            .managed(
                0,
                "remote",
                "claimed-runtime",
                Arc::new(move || {
                    if checked.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Some(sender.clone());
                    }
                    retired.cancel(); // The old claim was removed, not merely unreadable.
                    None
                }),
                reporting_stop,
                &"x".repeat(super::super::model::MAX_BATCH_BYTES * 2 + 1),
                camino::Utf8PathBuf::new(),
            )
            .unwrap();
        drop(reporter);
        // Keep the server listening until the worker drains: no second POST may reach it.
        tauri::async_runtime::block_on(client.daemon_task_status("remote")).unwrap();
        let requests = requests.join().unwrap();
        assert!(requests[0].starts_with("POST /api/daemon/tasks/remote/report "));
        assert!(requests[1].starts_with("GET /api/daemon/tasks/remote/status "));
        let body: serde_json::Value =
            serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["runtime_id"], "claimed-runtime");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn transient_batch_failure_drops_only_that_batch() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        let (url, requests) = mock_http_responses(vec![(500, "{}"), (200, REPORT_OK)]);
        let client = test_client(url);
        let reporter = Arc::new(Reporter::new(
            "remote".into(),
            Arc::new(move || Some(client.clone())),
            None,
            None,
        ));
        for _ in 0..201 {
            reporter.lock().project.push_error("item");
        }
        reporter.request_finish();
        run_worker(reporter.clone()).await;
        let req = requests.join().unwrap();
        assert_eq!(req.len(), 2);
        assert!(!reporter.lock().stopped());
        let second: serde_json::Value =
            serde_json::from_str(req[1].split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(second["messages"][0]["seq"], 201);
    }

    #[tokio::test]
    async fn close_deadline_hands_off_after_allocated_but_unacknowledged_seq() {
        use crate::multica::client::test_client;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = test_client(format!("http://{}", listener.local_addr().unwrap()));
        let registry = TranscriptRegistry::default();
        let mut link = test_link();
        link.client = Arc::new(move || Some(client.clone()));
        registry.register(0, key(), "remote", link, Some("first"));
        let (mut hung, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut buf = [0u8; 4096];
        let n = hung.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("/remote/report"));
        let done = registry.close(&key(), Duration::from_millis(100)).unwrap();
        registry.observe(key(), &text("next"));
        registry.close_turn(&key());
        tokio::time::timeout(Duration::from_secs(2), done.cancelled())
            .await
            .unwrap();
        let (mut next, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut raw = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let n = next.read(&mut buf).await.unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&buf[..n]);
                if raw.windows(6).any(|s| s == b"\"next\"") {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(String::from_utf8_lossy(&raw).contains(r#""seq":2"#));
        next.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{REPORT_OK}",
                REPORT_OK.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        drop(hung);
    }
    #[tokio::test]
    async fn producer_launch_rolls_back_without_sending_then_routes_first_event_in_remote_seq_space()
     {
        use crate::multica::client::tests::mock_http_responses;
        use crate::state::{DesktopContext, DesktopState};
        for (remote, expected) in [("same-remote", 8), ("retry-child", 1)] {
            let (url, requests) = mock_http_responses(vec![(200, REPORT_OK)]);
            let temp = tempfile::tempdir().unwrap();
            let app = tauri::test::mock_app();
            let registry = TranscriptRegistry::default();
            app.manage(registry.clone());
            app.manage(crate::multica::loop_::WorkspaceSync::default());
            app.manage(DesktopState::new(DesktopContext {
                config: gold_band::config::RuntimeConfig {
                    desktop_multica_base_url: Some(url),
                    desktop_multica_pat: Some("mock".into()),
                    ..Default::default()
                },
                repo_root: Utf8Path::from_path(temp.path()).unwrap().to_owned(),
                recent_workspaces: vec![],
                needs_workspace: false,
                connection_mcp_endpoint: None,
            }));
            registry.restore(
                0,
                vec![(key(), cont("same-remote", 7, vec![]))],
                Some(test_link()),
            );
            let k = RunKey::new("proj-1", "new-task", "new-run");
            let event = gold_band::app::AcpLiveEventContext {
                task_id: k.1.clone(),
                run_id: k.2.clone(),
                task_uuid: None,
                round_id: "r".into(),
                node_id: "n".into(),
                attempt_id: "a".into(),
                outer_node_id: None,
                outer_attempt_id: None,
            };
            let prepare = || {
                admit_run(
                    app.handle(),
                    0,
                    &k.0,
                    remote,
                    &k.1,
                    &k.2,
                    None,
                    UsageClaim::Fresh,
                    None,
                    false,
                )
                .unwrap()
            };
            let failed: anyhow::Result<()> = launch_with_admission(prepare(), || {
                observe(
                    TranscriptDelivery::Routed,
                    app.handle(),
                    &k.0,
                    &event,
                    &text("aborted"),
                );
                anyhow::bail!("launch rejected")
            });
            assert!(failed.is_err() && registry.active(&k).is_none());
            assert_eq!(registry.baseline(&key()).unwrap().last_seq, 7);
            launch_with_admission(prepare(), || {
                // Simulates a writer that synchronously emits before returning a VM/launch result.
                observe(
                    TranscriptDelivery::Routed,
                    app.handle(),
                    &k.0,
                    &event,
                    &text("first accepted"),
                );
                assert_eq!(
                    capture_continuation(&registry.active(&k).unwrap()).last_seq,
                    expected - 1
                );
                Ok(())
            })
            .unwrap();
            let raw = tokio::task::spawn_blocking(move || requests.join().unwrap())
                .await
                .unwrap();
            registry.reset(1);
            let body: serde_json::Value =
                serde_json::from_str(raw[0].split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["messages"][0]["seq"], expected);
            assert_eq!(body["messages"][0]["content"], "first accepted");
            assert!(!raw[0].contains("aborted"));
        }
    }

    #[tokio::test]
    async fn local_only_producer_cannot_borrow_active_or_ready_reporter() {
        use crate::multica::client::tests::mock_http_responses;
        use std::sync::atomic::{AtomicUsize, Ordering};
        for active in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
            let mut local = gold_band::app::App::with_config(root.clone(), Default::default());
            local.paths.project_id = key().0;
            let app = tauri::test::mock_app();
            let reg = TranscriptRegistry::default();
            app.manage(reg.clone());
            reg.subscribe_boundaries(&local.lifecycle_bus);
            let (url, requests) = mock_http_responses(vec![(200, REPORT_OK)]);
            let writes = Arc::new(AtomicUsize::new(0));
            let recorded = writes.clone();
            let mut link = test_link();
            link.client = Arc::new(move || Some(crate::multica::client::test_client(url.clone())));
            link.persist = Arc::new(move |_, _, _| {
                recorded.fetch_add(1, Ordering::SeqCst);
            });
            if active {
                reg.register(0, key(), "remote-B", link, None);
            } else {
                reg.restore(0, vec![(key(), cont("remote-B", 7, vec![]))], Some(link));
            }
            let denied = local
                .clone_for_background()
                .with_lifecycle_bus(local.lifecycle_bus.local_only_producer());
            assert_eq!(denied.paths.project_id, local.paths.project_id);
            let event = gold_band::app::AcpLiveEventContext {
                task_id: key().1,
                run_id: key().2,
                task_uuid: None,
                round_id: "r".into(),
                node_id: "n".into(),
                attempt_id: "a".into(),
                outer_node_id: None,
                outer_attempt_id: None,
            };
            let live = |producer: &gold_band::app::App| {
                crate::commands::transcript_live_observer(
                    app.handle(),
                    Some(producer),
                    None,
                    Some(&producer.lifecycle_bus),
                )
            };
            live(&denied)(&event, &text("foreign"));
            let delivery = denied.lifecycle_bus.transcript_delivery();
            let accepted = crate::commands::remote_usage_lifecycle_callback(
                app.handle().clone(),
                denied.paths.clone(),
                delivery,
            );
            accepted(
                event.clone(),
                gold_band::app::AcpPromptLifecycleEvent::Accepted {
                    prompt_id: "foreign".into(),
                    native_operation_seq: Some(11),
                },
            )
            .unwrap();
            denied.emit_lifecycle_event(node_completed(&root));
            denied.emit_lifecycle_event(turn_finished());
            report_error(
                delivery,
                app.handle(),
                &key().0,
                &key().1,
                &key().2,
                "foreign failure",
            );
            accumulate_usage(
                delivery,
                app.handle(),
                &key().0,
                &key().1,
                &key().2,
                root.as_str(),
            );
            finish_run(
                delivery,
                app.handle(),
                &key().0,
                &key().1,
                &key().2,
                DRAIN_TIMEOUT,
            )
            .await;
            assert_eq!(
                reg.active(&key()).is_some(),
                active,
                "mismatched producer mounted B's ready reporter"
            );
            assert_eq!(writes.load(Ordering::SeqCst), 0);
            live(&local)(&event, &text("legitimate"));
            reg.close(&key(), DRAIN_TIMEOUT).unwrap().cancelled().await;
            let raw = requests.join().unwrap();
            let body: serde_json::Value =
                serde_json::from_str(raw[0].split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["messages"].as_array().unwrap().len(), 1);
            assert_eq!(body["messages"][0]["content"], "legitimate");
            assert_eq!(body["messages"][0]["seq"], if active { 1 } else { 8 });
            assert_eq!(writes.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn startup_watermark_without_runtime_never_activates_a_sender() {
        use crate::state::{DesktopContext, DesktopState};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let temp = tempfile::tempdir().unwrap();
        let config = gold_band::config::RuntimeConfig {
            desktop_multica_base_url: Some(url),
            desktop_multica_pat: Some("mock".into()),
            desktop_multica_account: Some(gold_band::config::MulticaAccountRef {
                name: None,
                email: Some("one@test".into()),
            }),
            ..Default::default()
        };
        let mut state = StateConfig::default();
        state.remote_transcript_origin = origin(&config);
        state
            .remote_completed_tasks
            .push(completed_entry("remote", "task"));
        state.remote_transcript_continuity = Some(HashMap::from([(
            "remote".into(),
            RemoteTranscriptContinuity {
                owner: Some(key().owner()),
                last_seq: 8,
                ..Default::default()
            },
        )]));
        let startup = StartupTranscripts::new(&config, &state);
        drop(state);
        let app = tauri::test::mock_app();
        let reg = TranscriptRegistry::default();
        app.manage(reg.clone());
        app.manage(DesktopState::new(DesktopContext {
            config,
            repo_root: Utf8Path::from_path(temp.path()).unwrap().to_owned(),
            recent_workspaces: vec![],
            needs_workspace: false,
            connection_mcp_endpoint: None,
        }));
        startup.install(app.handle(), 0);
        let other = RunKey::new("proj-2", "task", "run-1");
        for n in 0..(HISTORY_LIMIT + 1) {
            reg.observe(
                RunKey::new(&format!("foreign-{n}"), "task", "run-1"),
                &text("never"),
            );
        }
        reg.observe(key(), &text("first"));
        reg.usage(&key(), "attempt");
        assert!(reg.close(&key(), DRAIN_TIMEOUT).is_none());
        assert_eq!(reg.baseline(&key()).unwrap().last_seq, 8);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(reg.active(&other).is_none());
    }
    #[tokio::test]
    async fn closing_reporter_keeps_its_seq_space_until_handoff() {
        let reg = TranscriptRegistry::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let link = Link {
            runtime_id: Some("runtime".into()),
            run_root: Arc::new(|_| {
                camino::Utf8PathBuf::from_path_buf(std::env::temp_dir()).unwrap()
            }),
            client: Arc::new(|| None),
            persist: Arc::new(move |_, _, seed| {
                tx.send(seed.last_seq).unwrap();
                if seed.last_seq == 5 {
                    wait.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
            }),
        };
        reg.restore(0, vec![(key(), cont("remote", 4, vec![]))], Some(link));
        reg.observe(key(), &text("first"));
        let old = reg.active(&key()).unwrap();
        let bus = gold_band::app::observability::RuntimeLifecycleBus::new();
        reg.subscribe_boundaries(&bus);
        bus.emit(turn_finished());
        assert!(
            old.lock().closing,
            "turn A must close before the producer starts B"
        );
        reg.observe(key(), &text("next"));
        bus.emit(turn_finished());
        assert_eq!(rx.recv().await, Some(5));
        let old = old.done.clone();
        assert!(!old.is_cancelled());
        release.send(()).unwrap();
        assert_eq!(rx.recv().await, Some(6));
        old.cancelled().await;
    }

    fn seed_row(provider: &str, model: &str, input: u64) -> UsageRow {
        UsageRow {
            provider: provider.to_string(),
            model: model.to_string(),
            input_tokens: input,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd_ticks: 0,
        }
    }

    fn cont(remote: &str, last_seq: u64, seed: Vec<UsageRow>) -> FinishedContinuation {
        FinishedContinuation {
            remote_task_id: remote.to_string(),
            last_seq,
            usage_scope: if seed.is_empty() {
                RemoteUsageScope::Fresh
            } else {
                RemoteUsageScope::Unattributed
            },
            usage_seed: seed,
            usage_pending: Default::default(),
            usage_cursors: HashMap::new(),
        }
    }

    fn usage_segment(turn_seq: u64, input: u64) -> gold_band::acp::usage::AcpPromptUsageSegment {
        gold_band::acp::usage::AcpPromptUsageSegment {
            turn_id: format!("turn-{turn_seq}"),
            turn_seq,
            elapsed_ms: None,
            provider: Some("anthropic".to_string()),
            model: Some("claude-sonnet-5-5".to_string()),
            usage: gold_band::acp::usage::AcpPromptTokenUsage {
                input_tokens: Some(input),
                output_tokens: None,
                cached_read_tokens: None,
                cached_write_tokens: None,
                total_tokens: None,
            },
        }
    }

    fn completed_entry(remote: &str, local: &str) -> RemoteCompletedTask {
        RemoteCompletedTask {
            remote_task_id: remote.to_string(),
            local_task_id: local.to_string(),
            local_run_id: "run-1".to_string(),
            workspace_id: "ws-1".to_string(),
            local_project_id: "proj-1".to_string(),
            issue_ref: None,
            kind: None,
            status: "completed".to_string(),
            title: "t".to_string(),
            completed_at: "2026-11-18T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn finish_is_idempotent_for_missing_run() {
        let reg = TranscriptRegistry::default();
        assert!(reg.close(&key(), DRAIN_TIMEOUT).is_none());
    }

    fn write_usage_turn(dir: &Utf8Path, seq: u64, input: u64) {
        write_usage_group(dir, seq, input, "anthropic", "claude-sonnet-5-5");
    }
    fn write_usage_group(dir: &Utf8Path, seq: u64, input: u64, provider: &str, model: &str) {
        let mut segment = usage_segment(seq, input);
        segment.provider = Some(provider.into());
        segment.model = Some(model.into());
        segment.usage.output_tokens = Some(input * 2);
        segment.usage.cached_read_tokens = Some(input * 3);
        segment.usage.cached_write_tokens = Some(input * 4);
        gold_band::acp::usage::append_prompt_completed(
            &dir.join("acp.prompt-usage.jsonl"),
            &segment.turn_id,
            seq,
            "1Z",
            None,
            &segment.usage,
            segment.provider.as_deref(),
            segment.model.as_deref(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn unreadable_usage_stays_in_watermark_without_spawning_another_worker() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
        let locator = "rounds/r/nodes/n/attempt-1";
        let dir = root.join(locator);
        // A directory in place of the journal fails both open/read variants on Windows/Unix.
        std::fs::create_dir_all(dir.join("acp.prompt-usage.jsonl")).unwrap();
        let registry = TranscriptRegistry::default();
        let link = Link {
            run_root: Arc::new(move |_| root.clone()),
            ..test_link()
        };
        registry.register(0, key(), "remote", link, None);
        registry.usage(&key(), dir.as_str());
        let done = registry.close(&key(), DRAIN_TIMEOUT).unwrap();
        tokio::time::timeout(Duration::from_secs(3), done.cancelled())
            .await
            .unwrap();
        // done is signalled *after* settling. There is no active successor or timer;
        // a future genuine event, not the unreadable entry, can activate one.
        assert!(registry.active(&key()).is_none());
        assert_eq!(
            registry.baseline(&key()).unwrap().usage_pending,
            BTreeSet::from([locator.to_owned()])
        );
    }

    #[tokio::test]
    async fn closing_claim_accepts_late_usage_even_without_a_new_message() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
        let dir = root.join("rounds/r/nodes/n/attempt-1");
        write_usage_turn(&dir, 1, 42);
        let reg = TranscriptRegistry::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let link = Link {
            runtime_id: Some("runtime".into()),
            run_root: Arc::new(move |_| root.clone()),
            client: Arc::new(|| None),
            persist: Arc::new(move |_, _, seed| {
                let total = seed.usage_seed.first().map_or(0, |r| r.input_tokens);
                tx.send(total).unwrap();
                if total == 0 {
                    let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(3));
                }
            }),
        };
        reg.register(0, key(), "remote", link, None);
        reg.close(&key(), DRAIN_TIMEOUT);
        assert_eq!(rx.recv().await, Some(0));
        let bus = gold_band::app::observability::RuntimeLifecycleBus::new();
        reg.subscribe_boundaries(&bus);
        bus.emit(node_completed(&dir)); // No SharedMulticaState or active remote claim remains.
        release.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("late usage boundary lost"),
            Some(42)
        );
    }

    #[tokio::test]
    async fn same_attempt_followup_reports_task_total_not_replayed_segments() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(temp.path()).unwrap();
        let dirs = [dir.to_string()];
        let first = reporter();
        write_usage_turn(dir, 1, 100);
        first.refresh_usage(&dirs).await;
        let baseline = capture_continuation(&first);
        assert_eq!(baseline.usage_seed[0].input_tokens, 100);
        let next = Arc::new(Reporter::new(
            "task-1".into(),
            Arc::new(|| None),
            None,
            Some(&baseline),
        ));
        write_usage_turn(dir, 2, 20);
        next.refresh_usage(&dirs).await;
        assert_eq!(capture_continuation(&next).usage_seed[0].input_tokens, 120);
    }

    #[tokio::test]
    async fn usage_audit_relocated_attempt_is_not_a_new_charge() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let old = root.join("old");
        let new = root.join("new");
        let locator = "rounds/r/nodes/n/attempt-1";
        let a = old.join(locator);
        let b = new.join(locator);
        let first = Arc::new(Reporter::with_run_root(
            "task-1".into(),
            "runtime",
            Arc::new(|| None),
            None,
            None,
            old.clone(),
        ));
        write_usage_turn(&a, 1, 100);
        first.refresh_usage(&[a.to_string()]).await;
        let seed = capture_continuation(&first);
        std::fs::rename(&old, &new).unwrap();
        assert!(seed.usage_cursors.contains_key(locator));
        let next = Arc::new(Reporter::with_run_root(
            "task-1".into(),
            "runtime",
            Arc::new(|| None),
            None,
            Some(&seed),
            new.clone(),
        ));
        write_usage_turn(&b, 2, 20);
        next.refresh_usage(&[b.to_string()]).await;
        assert_eq!(capture_continuation(&next).usage_seed[0].input_tokens, 120);
    }

    #[test]
    fn usage_locators_exclude_nonportable_windows_aliases() {
        for invalid in [
            "../A", ".. /A", "node./A", "node /A", "C:/A", "a\\b", "a//b", "/A", "a/\tb",
        ] {
            assert!(!valid_locator(invalid), "{invalid:?}");
        }
        assert!(valid_locator("rounds/一/nodes/alpha.v2/attempt-001"));
    }

    #[tokio::test]
    async fn retry_handoff_parent_pending_usage_excludes_child_append() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
        let dir = root.join("attempt");
        write_usage_turn(&dir, 1, 100);
        let (frozen, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let gate = Mutex::new(Some((frozen, gate)));
        let (result, totals) = oneshot::channel();
        let result = Mutex::new(Some(result));
        let link = Link {
            run_root: Arc::new(move |_| root.clone()),
            persist: Arc::new(move |_, _, seed| {
                if seed.remote_task_id != "parent" {
                    return;
                }
                if let Some((tx, gate)) = gate.lock().unwrap().take() {
                    tx.send(()).unwrap();
                    gate.recv_timeout(Duration::from_secs(10)).unwrap();
                } else if let Some(tx) = result.lock().unwrap().take() {
                    tx.send(
                        seed.usage_seed
                            .iter()
                            .map(|row| row.input_tokens)
                            .sum::<u64>(),
                    )
                    .unwrap();
                }
            }),
            ..test_link()
        };
        let reg = TranscriptRegistry::default();
        reg.register(0, key(), "parent", link.clone(), None);
        reg.close(&key(), DRAIN_TIMEOUT).unwrap();
        tokio::time::timeout(DRAIN_TIMEOUT, wait)
            .await
            .unwrap()
            .unwrap();
        reg.usage(&key(), dir.as_str());
        let child = reg
            .admit_claim(
                0,
                key(),
                "child",
                link,
                None,
                UsageClaim::Reused(Some(HashMap::from([(
                    "attempt".to_owned(),
                    AcpUsageJournalCursor::before_owner_change(&dir),
                )]))),
                Some("parent"),
            )
            .unwrap();
        write_usage_turn(&dir, 2, 20);
        let child_reporter = reg.active(&key()).unwrap();
        reg.usage(&key(), dir.as_str());
        child.commit();
        reg.close(&key(), DRAIN_TIMEOUT).unwrap().cancelled().await;
        release.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(DRAIN_TIMEOUT, totals)
                .await
                .unwrap()
                .unwrap(),
            100
        );
        assert_eq!(
            capture_continuation(&child_reporter).usage_seed[0].input_tokens,
            20
        );
        reg.reset(1);
    }

    #[test]
    fn retiring_usage_never_follows_an_unproven_or_replaced_journal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(temp.path()).unwrap();
        let missing = AcpUsageJournalCursor::before_owner_change(dir);
        write_usage_turn(dir, 1, 100);
        let end = AcpUsageJournalCursor::before_owner_change(dir);
        assert!(
            read_prompt_usage_delta_through(dir, None, Some(&missing))
                .unwrap()
                .is_none()
        );
        let path = dir.join("acp.prompt-usage.jsonl");
        std::fs::write(&path, b"{}\n").unwrap();
        assert!(
            read_prompt_usage_delta_through(dir, None, Some(&end))
                .unwrap()
                .is_none()
        );
        write_usage_turn(dir, 2, 2000);
        assert!(
            read_prompt_usage_delta_through(dir, None, Some(&end))
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn usage_audit_retry_child_excludes_parent_work() {
        let temp = tempfile::tempdir().unwrap();
        let local = Utf8Path::from_path(temp.path()).unwrap();
        let mut paths = gold_band::storage::GoldBandPaths::new(local);
        paths.runtime_root = local.into();
        paths.project_id = key().0;
        let run_root = paths.run_dir(&key().1, &key().2);
        let root = run_root.as_path();
        let dir = paths.attempt_dir(&key().1, &key().2, "r", "C", "a");
        let missing = root.join("missing");
        let bad = root.join("unreadable");
        let fresh =
            paths.dynamic_node_attempt_dir(&key().1, &key().2, "r", "outer", "a", "leaf", "a");
        let omitted = paths.attempt_dir(&key().1, &key().2, "r", "A", "a");
        write_usage_turn(&omitted, 1, 100);
        std::fs::create_dir_all(bad.join("acp.prompt-usage.jsonl")).unwrap();
        write_usage_turn(&dir, 1, 100);
        let parent = reporter();
        parent.refresh_usage(&[dir.to_string()]).await;
        let (_, boundary) = resume_with_usage_boundary(
            root,
            Ok(vec![dir.clone(), missing.clone(), bad.clone()]),
            || {
                write_usage_turn(&dir, 2, 20);
                write_usage_turn(&missing, 1, 900);
                std::fs::remove_dir(bad.join("acp.prompt-usage.jsonl")).unwrap();
                write_usage_turn(&bad, 1, 800);
                Ok(())
            },
        )
        .unwrap();
        let reg = TranscriptRegistry::default();
        let mut link = test_link();
        let run_root = root.to_owned();
        link.run_root = Arc::new(move |_| run_root.clone());
        reg.register_with_cursors(
            0,
            key(),
            "child",
            link.clone(),
            None,
            UsageClaim::Reused(boundary),
        );
        let child = reg.active(&key()).unwrap();
        child
            .refresh_usage(&[dir.to_string(), missing.to_string(), bad.to_string()])
            .await;
        let p = capture_continuation(&parent);
        let c = capture_continuation(&child);
        assert_eq!(
            (p.usage_seed[0].input_tokens, p.usage_seed[0].output_tokens),
            (100, 200)
        );
        assert_eq!(
            (c.usage_seed[0].input_tokens, c.usage_seed[0].output_tokens),
            (20, 40)
        );
        let restored = Arc::new(Reporter::with_run_root(
            "child".into(),
            "runtime",
            Arc::new(|| None),
            None,
            Some(&serialized_seed(&c)),
            root.into(),
        ));
        write_usage_turn(&omitted, 2, 20);
        restored.refresh_usage(&[omitted.to_string()]).await;
        assert_eq!(
            capture_continuation(&restored).usage_seed[0].input_tokens,
            20,
            "an unseen historical A must not rebill 100 + 20 after restart"
        );
        reg.reset(1);
        reg.restore(1, vec![(key(), serialized_seed(&c))], Some(link));
        // A later native acceptance is a positive boundary even for old A. The
        // missing acceptance above remains uncharged; only the proven suffix counts.
        let app = tauri::test::mock_app();
        app.manage(reg.clone());
        let accepted = crate::commands::remote_usage_lifecycle_callback(
            app.handle().clone(),
            paths,
            TranscriptDelivery::Routed,
        );
        for (attempt, seq, tokens, node, nested) in
            [(&omitted, 3, 20, "A", false), (&fresh, 1, 7, "leaf", true)]
        {
            gold_band::acp::usage::append_prompt_started(
                &attempt.join("acp.prompt-usage.jsonl"),
                &format!("turn-{seq}"),
                seq,
                "1Z",
                Some("anthropic"),
                None,
            )
            .unwrap();
            accepted(
                gold_band::app::AcpLiveEventContext {
                    task_id: key().1,
                    task_uuid: None,
                    run_id: key().2,
                    round_id: "r".into(),
                    node_id: node.into(),
                    attempt_id: "a".into(),
                    outer_node_id: nested.then(|| "outer".into()),
                    outer_attempt_id: nested.then(|| "a".into()),
                },
                gold_band::app::AcpPromptLifecycleEvent::Accepted {
                    prompt_id: "logical-user-turn".into(),
                    native_operation_seq: Some(seq),
                },
            )
            .unwrap();
            write_usage_turn(attempt, seq, tokens);
        }
        let resumed = reg.active(&key()).unwrap();
        resumed
            .refresh_usage(&[omitted.to_string(), fresh.to_string()])
            .await;
        assert_eq!(
            capture_continuation(&resumed).usage_seed[0].input_tokens,
            47
        );
        reg.reset(2);
    }

    #[tokio::test]
    async fn usage_same_remote_fresh_local_run_resumes_totals_without_old_cursors() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
        let dir = root.join("attempt");
        let reg = TranscriptRegistry::default();
        let link = Link {
            run_root: Arc::new({
                let root = root.clone();
                move |_| root.clone()
            }),
            ..test_link()
        };
        let prior = cont(
            "same",
            8,
            vec![seed_row("anthropic", "claude-sonnet-5-5", 100)],
        );
        reg.restore(0, vec![(key(), prior)], Some(link.clone()));
        let next = RunKey::new("proj", "task", "new-run");
        reg.register_with_cursors(0, next.clone(), "same", link, None, UsageClaim::Fresh);
        let seed = serialized_seed(&capture_continuation(&reg.active(&next).unwrap()));
        assert!(seed.usage_cursors.is_empty());
        assert_eq!(seed.usage_scope, RemoteUsageScope::Fresh);
        let restarted = Arc::new(Reporter::with_run_root(
            "same".into(),
            "runtime",
            Arc::new(|| None),
            None,
            Some(&seed),
            root,
        ));
        write_usage_turn(&dir, 1, 20);
        restarted.refresh_usage(&[dir.to_string()]).await;
        assert_eq!(
            capture_continuation(&restarted).usage_seed[0].input_tokens,
            120
        );
        reg.reset(1);
    }

    #[tokio::test]
    async fn usage_native_start_crossing_settlement_is_never_transferred_to_another_owner() {
        for replace in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = Utf8Path::from_path(temp.path()).unwrap().to_owned();
            let dir = root.join("omitted");
            write_usage_turn(&dir, 1, 100);
            gold_band::acp::usage::append_prompt_started(
                &dir.join("acp.prompt-usage.jsonl"),
                "turn-2",
                2,
                "1Z",
                None,
                None,
            )
            .unwrap();
            let reg = TranscriptRegistry::default();
            let link = Link {
                run_root: Arc::new(move |_| root.clone()),
                ..test_link()
            };
            reg.register_with_cursors(
                0,
                key(),
                "child",
                link.clone(),
                None,
                UsageClaim::Reused(Some(Default::default())),
            );
            let (entered, wait) = oneshot::channel();
            let (release, go) = std::sync::mpsc::channel();
            let observer = reg.clone();
            let reading = std::thread::spawn(move || {
                observer.native_started(
                    &key(),
                    || {
                        entered.send(()).unwrap();
                        go.recv_timeout(Duration::from_secs(5)).unwrap();
                        dir
                    },
                    2,
                )
            });
            wait.await.unwrap();
            reg.close(&key(), DRAIN_TIMEOUT).unwrap().cancelled().await;
            if replace {
                reg.register_with_cursors(
                    0,
                    key(),
                    "other",
                    link,
                    None,
                    UsageClaim::Reused(Some(Default::default())),
                );
            }
            release.send(()).unwrap();
            reading.join().unwrap();
            if replace {
                assert!(
                    capture_continuation(&reg.active(&key()).unwrap())
                        .usage_cursors
                        .is_empty()
                );
            } else {
                assert!(
                    reg.baseline(&key())
                        .unwrap()
                        .usage_cursors
                        .contains_key("omitted")
                );
            }
            reg.reset(1);
        }
    }

    fn serialized_seed(seed: &FinishedContinuation) -> FinishedContinuation {
        let mut state = StateConfig::default();
        state
            .remote_completed_tasks
            .push(completed_entry(&seed.remote_task_id, "local-1"));
        assert!(write_if_connected(
            &mut state,
            &CancellationToken::new(),
            &test_origin(),
            &RunKey::new("proj-1", "local-1", "run-1"),
            seed,
            Vec::new
        ));
        let state = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        persisted(&state, "proj-1", "local-1", "run-1").unwrap()
    }

    #[tokio::test]
    async fn usage_unknown_claim_scope_remains_frozen_on_restart_without_blocking_launch() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let dir = root.join("attempt");
        let (ran, boundary) =
            resume_with_usage_boundary(root, Err(anyhow::anyhow!("unavailable locator")), || {
                Ok(true)
            })
            .unwrap();
        assert!(ran && boundary.is_none());
        let reg = TranscriptRegistry::default();
        reg.register_with_cursors(
            0,
            key(),
            "child",
            test_link(),
            None,
            UsageClaim::Reused(boundary),
        );
        let seed = serialized_seed(&capture_continuation(&reg.active(&key()).unwrap()));
        let restored = Arc::new(Reporter::with_run_root(
            "child".into(),
            "runtime",
            Arc::new(|| None),
            None,
            Some(&seed),
            root.into(),
        ));
        write_usage_turn(&dir, 1, 100);
        restored.refresh_usage(&[dir.to_string()]).await;
        assert!(capture_continuation(&restored).usage_seed.is_empty());
        reg.reset(1);
    }

    #[tokio::test]
    async fn usage_timeout_retains_all_uncommitted_dirs_after_restart() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        let reporter = Arc::new(Reporter::with_run_root(
            "child".into(),
            "runtime",
            Arc::new(|| None),
            None,
            None,
            root.into(),
        ));
        write_usage_turn(&a, 1, 100);
        reporter.refresh_usage(&[a.to_string()]).await;
        write_usage_turn(&a, 2, 20);
        write_usage_turn(&b, 1, 7);
        let path = a.join("acp.prompt-usage.jsonl");
        let (hold, held) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let locker = std::thread::spawn(move || {
            gold_band::storage::with_jsonl_file_lock(&path, || {
                hold.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
            .unwrap()
        });
        held.await.unwrap();
        reporter
            .lock()
            .usage_pending
            .extend([a.to_string(), b.to_string()]);
        let worker = tokio::spawn(run_worker(reporter.clone()));
        tokio::time::timeout(Duration::from_secs(2), async {
            while reporter.lock().usage_inflight.len() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        reporter.lock().settled = true;
        worker.abort();
        let seed = serialized_seed(&capture_continuation(&reporter));
        assert_eq!(seed.usage_pending, BTreeSet::from(["a".into(), "b".into()]));
        assert_eq!(seed.usage_seed[0].input_tokens, 100);
        release.send(()).unwrap();
        locker.join().unwrap();
        let restored = Arc::new(Reporter::with_run_root(
            "child".into(),
            "runtime",
            Arc::new(|| None),
            None,
            Some(&seed),
            root.into(),
        ));
        restored.request_finish();
        run_worker(restored.clone()).await;
        let done = capture_continuation(&restored);
        assert!(done.usage_pending.is_empty());
        assert_eq!(done.usage_seed[0].input_tokens, 127);
        assert_eq!(
            capture_continuation(&reporter).usage_seed[0].input_tokens,
            100
        );
        assert!(attempt_key(root, &a.join("..").join("b")).is_none());
    }

    #[tokio::test]
    async fn usage_restart_posts_cumulative_rows_and_counts_distinct_attempts() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let a = root.join("attempt-a");
        let b = root.join("attempt-b");
        let first = reporter();
        write_usage_turn(&a, 1, 100);
        first.refresh_usage(&[a.to_string()]).await;
        let baseline = capture_continuation(&first);
        let mut state = StateConfig::default();
        state.remote_transcript_origin = Some(test_origin());
        state
            .remote_completed_tasks
            .push(completed_entry("task-1", "local-1"));
        apply_continuation_write(
            &mut state,
            &RunKey::new("proj-1", "local-1", "run-1"),
            &baseline,
        );
        let encoded = serde_json::to_vec(&state).unwrap();
        let restored: StateConfig = serde_json::from_slice(&encoded).unwrap();
        let seed = persisted(&restored, "proj-1", "local-1", "run-1").unwrap();
        let (url, requests) = mock_http_responses(vec![(200, REPORT_OK)]);
        let client = test_client(url);
        let next = Arc::new(Reporter::new(
            "task-1".into(),
            Arc::new(move || Some(client.clone())),
            None,
            Some(&seed),
        ));
        write_usage_turn(&a, 2, 20);
        write_usage_turn(&b, 1, 7);
        write_usage_group(&b, 2, 11, " Other ", "m2");
        write_usage_group(&a, 3, 5, "anthropic", "m3");
        for _ in 0..2 {
            next.refresh_usage(&[a.to_string(), b.to_string()]).await;
        }
        report_usage(&next).await;
        let wire = requests.join().unwrap();
        assert!(wire[0].starts_with("POST /api/daemon/tasks/task-1/report"));
        let body: serde_json::Value =
            serde_json::from_str(wire[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        let expected = [("anthropic","claude-sonnet-5-5",127),("anthropic","m3",5),("other","m2",11)].map(|(p,m,n)|serde_json::json!({"provider":p,"model":m,"input_tokens":n,"output_tokens":2*n,"cache_read_tokens":3*n,"cache_write_tokens":4*n,"cost_usd_ticks":0}));
        assert_eq!(
            body,
            serde_json::json!({"runtime_id":"runtime", "usage":expected})
        );
    }

    #[tokio::test]
    async fn usage_preserves_unattributed_seed_and_does_not_invent_absent_usage() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(temp.path()).unwrap();
        let dirs = [dir.to_string()];
        let fresh = reporter();
        fresh.refresh_usage(&dirs).await;
        gold_band::acp::usage::append_prompt_started(
            &dir.join("acp.prompt-usage.jsonl"),
            "turn",
            1,
            "0Z",
            None,
            None,
        )
        .unwrap();
        fresh.refresh_usage(&dirs).await;
        assert!(capture_continuation(&fresh).usage_seed.is_empty());
        let seed = cont(
            "task-1",
            8,
            vec![seed_row("anthropic", "claude-sonnet-5-5", 100)],
        );
        let legacy = Arc::new(Reporter::new(
            "task-1".into(),
            Arc::new(|| None),
            None,
            Some(&seed),
        ));
        write_usage_turn(dir, 1, 100);
        write_usage_turn(dir, 2, 20);
        legacy.refresh_usage(&dirs).await;
        let finished = capture_continuation(&legacy);
        assert_eq!(finished.usage_seed[0].input_tokens, 100);
        assert!(finished.usage_cursors.is_empty());
    }

    #[test]
    fn usage_accumulates_distinct_prompt_segments() {
        let mut accumulator = UsageAccumulator::default();
        let segment =
            |turn_seq: u64, input: u64, output: u64| gold_band::acp::usage::AcpPromptUsageSegment {
                turn_id: format!("turn-{turn_seq}"),
                turn_seq,
                elapsed_ms: None,
                provider: Some("anthropic".to_string()),
                model: Some("claude-sonnet-5-5".to_string()),
                usage: gold_band::acp::usage::AcpPromptTokenUsage {
                    input_tokens: Some(input),
                    output_tokens: Some(output),
                    cached_read_tokens: Some(0),
                    cached_write_tokens: Some(0),
                    total_tokens: None,
                },
            };
        accumulator.merge(vec![segment(1, 10, 5), segment(2, 20, 7)]);
        let rows = accumulator.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "anthropic");
        assert_eq!(rows[0].input_tokens, 30);
        assert_eq!(rows[0].output_tokens, 12);
        assert_eq!(rows[0].cost_usd_ticks, 0);
    }

    #[test]
    fn usage_rows_split_by_provider_and_model() {
        let mut accumulator = UsageAccumulator::default();
        let segment = |provider: &str, model: &str, input: u64| {
            gold_band::acp::usage::AcpPromptUsageSegment {
                turn_id: "turn".to_string(),
                turn_seq: input,
                elapsed_ms: None,
                provider: Some(provider.to_string()),
                model: Some(model.to_string()),
                usage: gold_band::acp::usage::AcpPromptTokenUsage {
                    input_tokens: Some(input),
                    output_tokens: None,
                    cached_read_tokens: None,
                    cached_write_tokens: None,
                    total_tokens: None,
                },
            }
        };
        accumulator.merge(vec![segment("a", "m1", 1)]);
        accumulator.merge(vec![segment("b", "m2", 2)]);
        let rows = accumulator.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].provider, "a");
        assert_eq!(rows[1].provider, "b");
    }

    /// 服务端按 `(task_id, provider, model)` UPSERT 且自动小写 provider：本端聚合键必须先
    /// 归一化，否则大小写/空白漂移会被拆成多条 entry，服务端同 key 后写胜 → 少算 token。
    #[test]
    fn usage_provider_case_and_space_drift_collapses_into_one_row() {
        let mut accumulator = UsageAccumulator::default();
        let segment = |turn_seq: u64, provider: &str, input: u64| {
            gold_band::acp::usage::AcpPromptUsageSegment {
                turn_id: format!("turn-{turn_seq}"),
                turn_seq,
                elapsed_ms: None,
                provider: Some(provider.to_string()),
                model: Some("claude-sonnet-5-5".to_string()),
                usage: gold_band::acp::usage::AcpPromptTokenUsage {
                    input_tokens: Some(input),
                    output_tokens: None,
                    cached_read_tokens: None,
                    cached_write_tokens: None,
                    total_tokens: None,
                },
            }
        };
        accumulator.merge(vec![segment(1, "Anthropic ", 10)]);
        accumulator.merge(vec![segment(2, "ANTHROPIC", 20)]);
        accumulator.merge(vec![segment(3, "anthropic", 30)]);
        let rows = accumulator.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "anthropic");
        assert_eq!(rows[0].input_tokens, 60);
    }

    /// provider 缺失 → 空串上报，服务端从任务 runtime 回填（协议约定，本端不做兜底猜测）。
    #[test]
    fn usage_without_provider_is_reported_empty_for_server_backfill() {
        let mut accumulator = UsageAccumulator::default();
        let segment = gold_band::acp::usage::AcpPromptUsageSegment {
            turn_id: "turn".to_string(),
            turn_seq: 1,
            elapsed_ms: None,
            provider: None,
            model: Some("claude-sonnet-5-5".to_string()),
            usage: gold_band::acp::usage::AcpPromptTokenUsage {
                input_tokens: Some(5),
                output_tokens: None,
                cached_read_tokens: None,
                cached_write_tokens: None,
                total_tokens: None,
            },
        };
        assert!(accumulator.merge(vec![segment]));
        let rows = accumulator.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "");
        assert_eq!(rows[0].input_tokens, 5);
    }

    /// finish 协议：closing 后 worker 必须排空退出并回 done 信号（客户端不可用时也不许卡住）。
    #[tokio::test]
    async fn worker_signals_done_after_closing_tick() {
        let reporter = reporter();
        reporter.lock().project.push_error("boom");
        reporter
            .lock()
            .usage_pending
            .insert("attempt-1".to_string());
        let worker = tokio::spawn(run_worker(reporter.clone()));

        let (done_tx, done_rx) = oneshot::channel();
        {
            let mut state = reporter.lock();
            state.done = Some(done_tx);
            state.closing = true;
        }
        reporter.notify.notify_one();

        tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .expect("worker must signal done")
            .expect("done sender must fire");
        worker.await.expect("worker task must not panic");
        // 错误消息占用了 seq 1，排空后水位前进。
        assert_eq!(reporter.lock().next_seq, 2);
    }

    /// 收尾拍必须兜底补出「只有占位、始终没到终态」的工具行，否则该工具在 multica
    /// 执行记录里静默消失。
    #[tokio::test]
    async fn closing_tick_finalizes_placeholder_only_tool_rows() {
        let reporter = reporter();
        {
            let mut state = reporter.lock();
            let event = gold_band::acp::events::normalize_session_update(
                1,
                None,
                &serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-1",
                    "title": "Bash",
                    "status": "in_progress",
                    "rawInput": {},
                }),
            );
            state.project.observe(&event);
        }
        let worker = tokio::spawn(run_worker(reporter.clone()));

        let (done_tx, done_rx) = oneshot::channel();
        {
            let mut state = reporter.lock();
            state.done = Some(done_tx);
            state.closing = true;
        }
        reporter.notify.notify_one();

        tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .expect("worker must signal done")
            .expect("done sender must fire");
        worker.await.expect("worker task must not panic");
        // 补出的 tool_use 占用 seq 1。
        assert_eq!(reporter.lock().next_seq, 2);
    }

    // ── M5-de：终态后追问 run 续报 ─────────────────────────────────────────────

    /// 核心不变量：追问 run 挂载后 seq 接续上一 run 水位、用量以历史累计为种子继续累加。
    #[test]
    fn followup_run_attaches_with_seq_and_usage_continuity() {
        let registry = TranscriptRegistry::default();
        registry.restore(
            0,
            vec![(
                key(),
                cont(
                    "remote-1",
                    3,
                    vec![seed_row("anthropic", "claude-sonnet-5-5", 30)],
                ),
            )],
            Some(test_link()),
        );
        registry.observe(key(), &text("first"));
        let reporter = registry.active(&key()).unwrap();
        let rows = reporter.lock().usage.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].input_tokens, 30, "用量带历史种子");
        // This historical seed has no journal attribution. Only proven new-format
        // checkpoints resume accounting (covered by the wire-level restart test).
        assert_eq!(reporter.lock().usage.scope, RemoteUsageScope::Unattributed);
        registry.reset(1);
    }

    /// M5-de 修复回归：无在飞映射的追问 turn 边界（`AcpTurnFinished`）必须收尾 reporter
    /// 并推进续报水位。Direct 追问不产生新的 RunCompleted——若边界不收尾，追问后重启会用
    /// 首 run 的过期水位 attach，服务端 seq 与用量整体回退；reporter 也会泄漏（worker
    /// 永不退出、收尾兜底拍缺失）。
    #[tokio::test]
    async fn followup_turn_boundary_finalizes_reporter_and_watermark() {
        let app = tauri::test::mock_app();
        let reg = TranscriptRegistry::default();
        app.manage(reg.clone());
        reg.restore(
            0,
            vec![(key(), cont("remote", 2, vec![]))],
            Some(test_link()),
        );
        reg.observe(key(), &text("reply"));
        let old = reg.active(&key()).unwrap();
        let bus = gold_band::app::observability::RuntimeLifecycleBus::new();
        reg.subscribe_boundaries(&bus);
        bus.emit(turn_finished());
        old.done.cancelled().await;
        assert!(reg.active(&key()).is_none());
        assert_eq!(reg.baseline(&key()).unwrap().last_seq, 3);
    }
    #[test]
    fn followup_attach_refuses_while_same_remote_reporter_active() {
        let reg = TranscriptRegistry::default();
        let other = RunKey::new("other", "other", "run");
        reg.register(0, other.clone(), "remote", test_link(), None);
        reg.restore(
            0,
            vec![(key(), cont("remote", 2, vec![]))],
            Some(test_link()),
        );
        reg.observe(key(), &text("never"));
        assert!(reg.active(&key()).is_none());
        reg.reset(1);
    }
    #[test]
    fn switching_connection_rejects_stale_registration_and_resolution() {
        let reg = TranscriptRegistry::default();
        let gen_id = 0;
        reg.register(0, key(), "remote", test_link(), None);
        let old = reg.active(&key()).unwrap();
        reg.reset(1);
        assert!(old.cancel.is_cancelled());
        reg.register(0, key(), "remote", test_link(), None);
        reg.restore(
            gen_id,
            vec![(key(), cont("remote", 10, vec![]))],
            Some(test_link()),
        );
        assert!(reg.active(&key()).is_none());
        assert!(reg.baseline(&key()).is_none());
        reg.observe(key(), &text("late"));
        assert!(reg.active(&key()).is_none());
        reg.restore(1, vec![], None);
    }
    /// 水位捕获：排空后 next_seq-1 = 已分配 seq 高水位（超时路径同一捕获逻辑，空洞允许）。
    #[test]
    fn continuation_capture_reports_allocated_seq_watermark() {
        let reporter = reporter();
        {
            let mut guard = reporter.lock();
            let state = &mut *guard;
            state.project.push_error("boom");
            let batch = state
                .project
                .drain(&mut state.next_seq, &reporter.runtime_id);
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].seq, 1);
        }
        let continuation = capture_continuation(&reporter);
        assert_eq!(continuation.remote_task_id, "task-1");
        assert_eq!(continuation.last_seq, 1);
    }

    #[tokio::test]
    async fn start_authority_local_finish_never_sends_or_persists_before_remote_confirmation() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let registry = TranscriptRegistry::default();
        let sends = Arc::new(AtomicUsize::new(0));
        let called = sends.clone();
        let disk = Arc::new(Mutex::new(StateConfig {
            remote_transcript_origin: Some(test_origin()),
            ..Default::default()
        }));
        let written = disk.clone();
        let link = Link {
            runtime_id: Some("runtime".into()),
            run_root: test_link().run_root,
            client: Arc::new(move || {
                called.fetch_add(1, Ordering::SeqCst);
                None
            }),
            persist: Arc::new(move |_, k, seed| {
                apply_continuation_write(&mut written.lock().unwrap(), k, seed)
            }),
        };
        let claim = registry
            .admit_claim(
                0,
                key(),
                "remote",
                link,
                Some("unconfirmed"),
                UsageClaim::Fresh,
                None,
            )
            .unwrap();
        let (_, pending) = launch_pending_start(Some(claim), || Ok(())).unwrap();
        let done = registry.close(&key(), DRAIN_TIMEOUT).unwrap();
        let _ = tokio::time::timeout(DRAIN_TIMEOUT, done.cancelled()).await;
        drop(pending); // No disk cleanup: even a failed write must not resurrect an unconfirmed claim.
        let mut disk = disk.lock().unwrap();
        disk.remote_completed_tasks
            .push(completed_entry("remote", &key().1));
        assert_eq!(
            (
                sends.load(Ordering::SeqCst),
                restore_baselines(&disk, &test_origin()).len()
            ),
            (0, 0)
        );
        assert!(registry.baseline(&key()).is_none());
    }

    #[tokio::test]
    async fn start_authority_confirmed_cancel_discards_only_matching_saved_owner() {
        let registry = TranscriptRegistry::default();
        let state = Arc::new(Mutex::new(StateConfig {
            remote_transcript_origin: Some(test_origin()),
            ..Default::default()
        }));
        let mut link = test_link();
        let disk = state.clone();
        link.persist = Arc::new(move |_, k, seed| {
            apply_continuation_write(&mut disk.lock().unwrap(), k, seed)
        });
        let claim = registry
            .admit_claim(
                0,
                key(),
                "remote",
                link,
                Some("first"),
                UsageClaim::Fresh,
                None,
            )
            .unwrap();
        claim.commit();
        registry
            .close(&key(), DRAIN_TIMEOUT)
            .unwrap()
            .cancelled()
            .await;
        let mut disk = state.lock().unwrap();
        disk.remote_completed_tasks
            .push(completed_entry("remote", &key().1));
        assert_eq!(restore_baselines(&disk, &test_origin()).len(), 1);
        let key = key();
        let locator = (key.0.as_str(), key.1.as_str(), key.2.as_str());
        registry.remote_invalidated(0, "remote", locator, None);
        let config = gold_band::config::RuntimeConfig {
            desktop_multica_base_url: Some(test_origin().server),
            desktop_multica_account: Some(gold_band::config::MulticaAccountRef {
                name: None,
                email: Some(test_origin().account),
            }),
            ..Default::default()
        };
        assert!(!registry.discard_invalidated(&mut disk, &config, 1, "remote", locator));
        assert!(!registry.discard_invalidated(
            &mut disk,
            &config,
            0,
            "remote",
            (locator.0, locator.1, "replacement")
        ));
        assert!(registry.discard_invalidated(&mut disk, &config, 0, "remote", locator));
        assert!(
            restore_baselines(&disk, &test_origin()).is_empty(),
            "cancelled owner restored after restart"
        );
        assert_eq!(disk.remote_completed_tasks.len(), 1);
    }

    #[tokio::test]
    async fn start_authority_explicit_reclaim_after_release_sends_only_its_own_observations() {
        for next in [key(), RunKey::new("proj-1", "other", "other-run")] {
            let registry = TranscriptRegistry::default();
            let claim = registry
                .admit_claim(
                    0,
                    key(),
                    "remote",
                    test_link(),
                    Some("unconfirmed"),
                    UsageClaim::Fresh,
                    None,
                )
                .unwrap();
            let (_, pending) = launch_pending_start(Some(claim), || Ok(())).unwrap();
            pending.as_ref().unwrap().reject_start();
            drop(pending);
            registry.observe(key(), &text("must not reactivate"));
            assert!(registry.active(&key()).is_none());
            assert!(
                registry
                    .try_admit_claim(
                        0,
                        next.clone(),
                        "missing",
                        test_link(),
                        None,
                        UsageClaim::Fresh,
                        None,
                        true
                    )
                    .unwrap()
                    .is_none()
            );
            let (url, server) =
                crate::multica::client::tests::mock_http_responses(vec![(200, REPORT_OK)]);
            let client = crate::multica::client::test_client(url);
            let mut link = test_link();
            link.client = Arc::new(move || Some(client.clone()));
            let claim = registry
                .admit_claim(
                    0,
                    next.clone(),
                    "remote",
                    link,
                    None,
                    UsageClaim::Fresh,
                    None,
                )
                .unwrap();
            let (_, pending) = launch_pending_start(Some(claim), || Ok(())).unwrap();
            registry.error(&next, "claimed again");
            pending.unwrap().commit();
            registry
                .close(&next, DRAIN_TIMEOUT)
                .unwrap()
                .cancelled()
                .await;
            let requests = tokio::task::spawn_blocking(move || server.join().unwrap())
                .await
                .unwrap();
            let wire: Vec<serde_json::Value> = requests
                .iter()
                .map(|r| serde_json::from_str(r.split_once("\r\n\r\n").unwrap().1).unwrap())
                .collect();
            assert_eq!(wire[0]["messages"].as_array().unwrap().len(), 1);
            assert_eq!(wire[0]["messages"][0]["seq"], 1);
            assert_eq!(wire[0]["messages"][0]["content"], "claimed again");
            registry.reset(1);
        }
    }

    /// 重启恢复解析：只认最新 completed 条目（旧 remote 已被 rerun 顶替，续报会写错任务）；
    /// 最新条目无持久水位（旧版本收尾）→ 不续报（seq 基线未知，宁可少报不可交错）。
    #[test]
    fn resolve_followup_baseline_reads_newest_completed_with_watermark() {
        let mut state = StateConfig::default();
        state.remote_transcript_origin = Some(test_origin());
        state.remote_completed_tasks = vec![
            completed_entry("remote-2", "local-9"),
            completed_entry("remote-1", "local-9"),
        ];
        state.remote_transcript_continuity = Some(HashMap::from([(
            "remote-1".to_string(),
            RemoteTranscriptContinuity {
                owner: Some(RunKey::new("proj-1", "local-9", "run-1").owner()),
                last_seq: 7,
                usage_rows: vec![],
                usage_scope: Default::default(),
                usage_pending: Default::default(),
                usage_cursors: Default::default(),
            },
        )]));
        assert!(
            persisted(&state, "proj-1", "local-9", "run-1").is_none(),
            "最新条目无水位 → 不续报（不得回退旧 remote）"
        );
        let continuity = state.remote_transcript_continuity.as_mut().unwrap();
        continuity.insert(
            "remote-2".to_string(),
            RemoteTranscriptContinuity {
                owner: Some(RunKey::new("proj-1", "local-9", "run-1").owner()),
                last_seq: 9,
                usage_scope: Default::default(),
                usage_pending: Default::default(),
                usage_cursors: Default::default(),
                usage_rows: vec![RemoteTranscriptUsageRow {
                    provider: "anthropic".to_string(),
                    model: "claude-sonnet-5-5".to_string(),
                    input_tokens: 25,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                }],
            },
        );
        let baseline =
            persisted(&state, "proj-1", "local-9", "run-1").expect("最新条目有水位 → 可续报");
        assert_eq!(baseline.remote_task_id, "remote-2");
        assert_eq!(baseline.last_seq, 9);
        assert_eq!(baseline.usage_seed[0].input_tokens, 25);
        assert_eq!(baseline.usage_seed[0].cost_usd_ticks, 0);
        assert!(
            persisted(&state, "proj-1", "local-x", "run-1").is_none(),
            "非 multica 任务 → None"
        );
    }

    #[test]
    fn simultaneous_closes_keep_both_watermarks_until_history_publication() {
        let mut state = StateConfig::default();
        state.remote_transcript_origin = Some(test_origin());
        for id in ["a", "b"] {
            apply_continuation_write(
                &mut state,
                &RunKey::new(
                    "proj-1",
                    if id == "a" { "first" } else { "second" },
                    "run-1",
                ),
                &cont(id, 3, vec![]),
            );
            prune_continuity(&mut state, id, &["a".into(), "b".into()]);
        }
        state.remote_completed_tasks = vec![
            completed_entry("a", "first"),
            completed_entry("b", "second"),
        ];
        assert!(
            persisted(&state, "proj-1", "first", "run-1").is_some(),
            "first completion lost while second closed"
        );
        assert!(persisted(&state, "proj-1", "second", "run-1").is_some());
    }

    /// 持久化写入：当前键无条件保留（首 run 排空先于 finalize 落历史），
    /// completed 历史外的旧水位清理（历史有界 → 水位有界）。
    #[test]
    fn apply_continuation_write_prunes_stale_keys() {
        let mut state = StateConfig::default();
        state.remote_completed_tasks = vec![completed_entry("remote-keep", "local-a")];
        state.remote_transcript_continuity = Some(HashMap::from([
            (
                "remote-keep".to_string(),
                RemoteTranscriptContinuity {
                    owner: Some(RunKey::new("proj-1", "local-9", "run-1").owner()),
                    last_seq: 2,
                    usage_rows: vec![],
                    usage_scope: Default::default(),
                    usage_pending: Default::default(),
                    usage_cursors: Default::default(),
                },
            ),
            (
                "remote-old".to_string(),
                RemoteTranscriptContinuity {
                    owner: Some(RunKey::new("proj-1", "local-9", "run-1").owner()),
                    last_seq: 1,
                    usage_rows: vec![],
                    usage_scope: Default::default(),
                    usage_pending: Default::default(),
                    usage_cursors: Default::default(),
                },
            ),
        ]));
        apply_continuation_write(
            &mut state,
            &key(),
            &cont(
                "remote-cur",
                5,
                vec![seed_row("anthropic", "claude-sonnet-5-5", 10)],
            ),
        );
        prune_continuity(&mut state, "remote-cur", &[]);
        let map = state.remote_transcript_continuity.as_ref().unwrap();
        let current = map.get("remote-cur").unwrap();
        assert_eq!(current.last_seq, 5);
        assert_eq!(current.usage_rows.len(), 1);
        assert_eq!(current.usage_rows[0].input_tokens, 10);
        assert!(map.contains_key("remote-keep"), "历史内水位保留");
        assert!(!map.contains_key("remote-old"), "历史外旧水位清理");
    }
}
