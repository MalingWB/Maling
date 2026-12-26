use super::*;
use gold_band::config::DiagnosticError;
use std::sync::atomic::AtomicU8;
use std::time::Duration;
use tokio::{sync::oneshot, time::Instant};

const CAPACITY: usize = 256;
const REQUEST_ID_LIMIT: usize = 128;
const SUCCESS_TTL: Duration = Duration::from_secs(3600);
const COOLDOWN: Duration = Duration::from_secs(300);

pub(super) fn reusable(value: &ProviderDiagnosticSnapshot, now: u64) -> bool {
    let ttl = if value.available {
        SUCCESS_TTL
    } else {
        COOLDOWN
    };
    value
        .checked_at
        .strip_suffix('Z')
        .and_then(|ts| ts.parse::<u64>().ok())
        .and_then(|at| now.checked_sub(at))
        .is_some_and(|age| age < ttl.as_secs())
}

#[derive(Clone, Debug, Eq)]
pub(crate) struct Scope {
    pub project: String,
    pub cwd: Utf8PathBuf,
    // A normalized UNC key can start with "unc/" and is not a filesystem path.
    pub(super) cwd_key: String,
}

impl Ord for Scope {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&self.project, &self.cwd_key).cmp(&(&other.project, &other.cwd_key))
    }
}
impl PartialOrd for Scope {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Scope {
    pub fn new(project: &str, cwd: &Utf8Path) -> Self {
        Self {
            project: project.to_owned(),
            cwd: cwd.to_owned(),
            cwd_key: gold_band::storage::normalize_workspace_path(cwd),
        }
    }
    pub(super) fn catalog_key(&self, id: &ManagedAgentId) -> String {
        Self::catalog_key_for(id, &self.project, &self.cwd_key)
    }
    pub(super) fn catalog_key_for(id: &ManagedAgentId, project: &str, cwd_key: &str) -> String {
        format!("{}\n{}", catalog_key(id.as_str(), project), cwd_key)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Target {
    Health,
    Commands(Scope),
    Model(String),
}
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Key {
    pub agent: ManagedAgentId,
    pub generation: u64,
    pub target: Target,
}
impl Key {
    fn commands(&self, scope: &Scope) -> Key {
        Key {
            agent: self.agent.clone(),
            generation: self.generation,
            target: Target::Commands(scope.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Reason {
    Startup,
    Save,
    Management,
    Selection,
    Menu,
    Retry,
    Manual,
    Model,
    Setup,
}
impl Reason {
    pub fn manual(self) -> bool {
        matches!(self, Self::Retry | Self::Manual | Self::Model)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(crate) enum Outcome {
    Updated,
    Unchanged,
    Missing,
    Skipped,
    Superseded,
    Cancelled,
    Failed { error: DiagnosticError },
}
impl Outcome {
    fn diagnostic_label(&self) -> &str {
        match self {
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::Missing => "missing",
            Self::Skipped => "skipped",
            Self::Superseded => "superseded",
            Self::Cancelled => "cancelled",
            Self::Failed { error } => &error.code,
        }
    }

    pub(crate) fn failed(code: &str) -> Self {
        Self::error_with(code, serde_json::json!({}))
    }
    pub(crate) fn error_with(code: &str, params: serde_json::Value) -> Self {
        Self::Failed {
            error: DiagnosticError {
                code: code.into(),
                params,
                raw: None,
            },
        }
    }
}
pub(super) struct Report {
    pub primary: Outcome,
    pub commands: Outcome,
}
impl Report {
    pub fn both(primary: Outcome) -> Self {
        Self {
            commands: primary.clone(),
            primary,
        }
    }
}

#[derive(Default)]
pub(super) struct Control {
    execution: AtomicU8,
    displaced: AtomicBool,
    demand: AtomicU8,
}
impl Control {
    const PREPARING: u8 = 0;
    const EXECUTING: u8 = 1;
    const CANCELLED: u8 = 2;
    const MANUAL: u8 = 1;
    const COMMANDS_ONLY: u8 = 2;

    // A dispatched worker may still be waiting for workspace validation.
    // Only the winner of this race can enter the provider or expire its demand.
    pub(super) fn begin_execution(&self) -> bool {
        self.execution
            .compare_exchange(
                Self::PREPARING,
                Self::EXECUTING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn cancel_preparing(&self) -> bool {
        self.execution
            .compare_exchange(
                Self::PREPARING,
                Self::CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn cancel(&self) -> bool {
        self.execution.swap(Self::CANCELLED, Ordering::AcqRel) == Self::EXECUTING
    }

    pub fn current(&self) -> bool {
        self.execution.load(Ordering::Acquire) != Self::CANCELLED
    }
    pub fn commands_current(&self) -> bool {
        self.current() && !self.displaced.load(Ordering::Acquire)
    }
    pub fn manual(&self) -> bool {
        self.demand.load(Ordering::Acquire) & Self::MANUAL != 0
    }
    pub fn primary_current(&self) -> bool {
        self.current() && self.demand.load(Ordering::Acquire) & Self::COMMANDS_ONLY == 0
    }
    fn set_demand(&self, manual: bool, commands_only: bool) {
        let priority = if manual { Self::MANUAL } else { 0 };
        let target = if commands_only {
            Self::COMMANDS_ONLY
        } else {
            0
        };
        self.demand.store(priority | target, Ordering::Release);
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Intent {
    pub reason: Reason,
    pub model: Option<String>,
    pub project: Option<String>,
    pub workspace: Option<String>,
}
struct Preparation {
    agent: ManagedAgentId,
    leader: Arc<str>,
    intent: Option<Intent>,
    tx: oneshot::Sender<Outcome>,
}
struct Waiter {
    id: Arc<str>,
    commands: bool,
    manual: bool,
    tx: oneshot::Sender<Outcome>,
}
// A worker runs in a specific workspace or an isolated setup. Its result
// can satisfy another waiter only within that same scope.
#[derive(PartialEq, Eq)]
pub(super) enum ProbeScope {
    Workspace(Scope),
    Setup(String),
}
impl From<Scope> for ProbeScope {
    fn from(scope: Scope) -> Self {
        Self::Workspace(scope)
    }
}
impl ProbeScope {
    fn workspace(&self) -> Option<&Scope> {
        match self {
            Self::Workspace(s) => Some(s),
            Self::Setup(_) => None,
        }
    }
}

struct Job {
    key: Key,
    reason: Reason,
    scope: ProbeScope,
    control: Arc<Control>,
    waiters: Vec<Waiter>,
    execute: Option<Box<dyn FnOnce(Arc<Control>) -> Report + Send>>,
}

impl Job {
    fn refresh_demand(&self) {
        let manual = self.waiters.iter().any(|w| w.manual);
        let commands_only = self.waiters.iter().all(|w| w.commands);
        self.control.set_demand(manual, commands_only);
    }

    fn refresh_remaining_demand(&mut self, cooldowns: &BTreeMap<Key, Instant>) {
        self.refresh_demand();
        // Queued jobs recheck when dispatched. A worker already validating
        // its workspace will not pass through dispatch again.
        if self.execute.is_none() {
            self.skip_cooling_waiters(cooldowns);
        }
    }

    // An earlier probe can cool this target while the job is queued. A live
    // manual request permits the shared probe. Once it leaves, check
    // health and menu demand separately, even for a job created as Health.
    fn skip_cooling_waiters(&mut self, cooldowns: &BTreeMap<Key, Instant>) {
        if self.control.manual()
            || cooldowns.is_empty()
            || self.control.execution.load(Ordering::Acquire) != Control::PREPARING
        {
            return;
        }
        let Some(scope) = self.scope.workspace() else {
            return;
        };
        let cooling = |key: &Key| cooldowns.get(key).is_some_and(|at| at.elapsed() < COOLDOWN);
        let primary = cooling(&self.key);
        let commands = match self.key.target {
            Target::Health => {
                self.waiters.iter().any(|w| w.commands) && cooling(&self.key.commands(scope))
            }
            Target::Commands(_) => primary,
            Target::Model(_) => return,
        };
        if primary || commands {
            let cooled = |w: &Waiter| if w.commands { commands } else { primary };
            // A dispatched worker may have finished validation while the
            // manual request was withdrawing. Preserve a probe already started.
            if self.execute.is_none()
                && self.waiters.iter().all(cooled)
                && !self.control.cancel_preparing()
            {
                return;
            }
            for w in self.waiters.extract_if(.., |w| cooled(w)) {
                let _ = w.tx.send(Outcome::Skipped);
            }
            self.refresh_demand();
        }
    }
}

#[derive(Default)]
pub(super) struct Book {
    jobs: Vec<Job>,
    preparing: BTreeMap<Arc<str>, Preparation>,
    // An async IPC can be polled after the synchronous release of its last
    // consumer. Retain only those unmatched external releases for one deadline.
    early_releases: std::collections::VecDeque<(String, Instant)>,
    cooldowns: BTreeMap<Key, Instant>,
    pub(super) closed: bool,
    pub(super) active: BTreeSet<ManagedAgentId>,
}
impl Book {
    fn release_before_poll(&mut self, id: &str) {
        if id.is_empty() || id.len() > REQUEST_ID_LIMIT {
            return;
        }
        self.early_releases.retain(|(previous, _)| previous != id);
        if self.early_releases.len() == CAPACITY {
            self.early_releases.pop_front();
        }
        self.early_releases
            .push_back((id.to_owned(), Instant::now()));
    }

    fn take_release(&mut self, id: &str) -> bool {
        while self.early_releases.front().is_some_and(|(_, time)| {
            time.elapsed() >= gold_band::acp::client::DOCTOR_REQUEST_TIMEOUT
        }) {
            self.early_releases.pop_front();
        }
        let Some(pos) = self.early_releases.iter().position(|(old, _)| old == id) else {
            return false;
        };
        self.early_releases.remove(pos);
        true
    }

    fn cool(&mut self, key: Key) {
        if self.cooldowns.contains_key(&key) || self.cooldown_slots(&key.target) < CAPACITY {
            self.cooldowns.insert(key, Instant::now());
        }
    }

    // Reserve one bounded slot for each scheduled workspace target that
    // could lose its last waiter before publishing a result.
    fn cooldown_slots(&self, target: &Target) -> usize {
        // Many workspaces can have commands on cooldown at once. Keep them
        // from consuming the slots needed for global Agent health checks.
        let same_kind = |key: &Key| {
            matches!(
                (target, &key.target),
                (Target::Health, Target::Health) | (Target::Commands(_), Target::Commands(_))
            )
        };
        self.cooldowns.keys().filter(|key| same_kind(key)).count()
            + self
                .jobs
                .iter()
                .filter(|j| {
                    j.scope.workspace().is_some()
                        && same_kind(&j.key)
                        && (j.key.target != Target::Health || j.control.primary_current())
                        && !self.cooldowns.contains_key(&j.key)
                })
                .count()
    }
}
pub(super) struct Ticket {
    runs: Arc<AgentDiagnosticRuns>,
    id: Option<Arc<str>>,
    rx: oneshot::Receiver<Outcome>,
    deadline: tokio::time::Instant,
}
impl Ticket {
    pub(super) fn reservation(&self) -> Arc<str> {
        self.id.as_ref().unwrap().clone()
    }
    pub async fn wait(mut self) -> Outcome {
        match tokio::time::timeout_at(self.deadline, &mut self.rx).await {
            Ok(result) => {
                self.id = None;
                result.unwrap_or_else(|_| Outcome::failed("agent.probe-failed"))
            }
            Err(_) => {
                if let Some(id) = self.id.take() {
                    self.runs.cancel_matching(&id, Some(&id), true);
                }
                Outcome::error_with("acp.doctor-timeout", serde_json::json!({"method":"doctor"}))
            }
        }
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.runs.cancel_matching(&id, Some(&id), false);
        }
    }
}

impl DesktopState {
    pub(crate) async fn request_setup_candidate(
        &self,
        agent: ManagedAgentId,
        generation: u64,
        setup: &str,
        execute: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> Outcome + Send + 'static,
    ) -> Outcome {
        self.agent_diagnostic_runs
            .request_setup_probe(agent, generation, setup, Target::Health, execute)
            .await
    }

    pub(crate) async fn request_setup_model(
        &self,
        agent: ManagedAgentId,
        generation: u64,
        setup: &str,
        model: &str,
        execute: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> Outcome + Send + 'static,
    ) -> Outcome {
        self.agent_diagnostic_runs
            .request_setup_model(agent, generation, setup, model, execute)
            .await
    }
}

impl AgentDiagnosticRuns {
    async fn request_setup_model(
        self: &Arc<Self>,
        agent: ManagedAgentId,
        generation: u64,
        setup: &str,
        model: &str,
        execute: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> Outcome + Send + 'static,
    ) -> Outcome {
        self.request_setup_probe(
            agent,
            generation,
            setup,
            Target::Model(model.into()),
            execute,
        )
        .await
    }

    async fn request_setup_probe(
        self: &Arc<Self>,
        agent: ManagedAgentId,
        generation: u64,
        setup: &str,
        target: Target,
        execute: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> Outcome + Send + 'static,
    ) -> Outcome {
        // A setup candidate needs an explicit failure when full, but it does
        // not take priority over an interactive model selection.
        let reason = match target {
            Target::Health => Reason::Setup,
            Target::Model(_) => Reason::Model,
            Target::Commands(_) => return Outcome::failed("agent.invalid-request"),
        };
        let ticket = match self.reserve(&agent, uuid::Uuid::new_v4().to_string(), true) {
            Ok(ticket) => ticket,
            Err(outcome) => return outcome,
        };
        self.submit(
            Key {
                agent,
                generation,
                target,
            },
            ProbeScope::Setup(setup.into()),
            ticket.reservation(),
            reason,
            move |control| {
                if !control.begin_execution() {
                    return Report::both(Outcome::Cancelled);
                }
                Report::both(execute(&|| control.current()))
            },
        );
        ticket.wait().await
    }

    pub(super) fn begin_shutdown(&self) {
        let (preparing, jobs) = {
            let mut book = self.book.lock().unwrap_or_else(|e| e.into_inner());
            book.closed = true;
            book.early_releases.clear();
            for job in &book.jobs {
                job.control.cancel();
            }
            (
                std::mem::take(&mut book.preparing),
                std::mem::take(&mut book.jobs),
            )
        };
        self.available.notify_all();
        for p in preparing.into_values() {
            let _ = p.tx.send(Outcome::Cancelled);
        }
        for waiter in jobs.into_iter().flat_map(|j| j.waiters) {
            let _ = waiter.tx.send(Outcome::Cancelled);
        }
    }

    pub(super) fn reserve_intent(
        self: &Arc<Self>,
        agent: &ManagedAgentId,
        id: String,
        intent: Intent,
    ) -> std::result::Result<(Ticket, bool), Outcome> {
        self.admit(agent, id, intent.reason.manual(), Some(intent))
    }
    pub(super) fn reserve(
        self: &Arc<Self>,
        agent: &ManagedAgentId,
        id: String,
        manual: bool,
    ) -> std::result::Result<Ticket, Outcome> {
        self.admit(agent, id, manual, None)
            .map(|(ticket, _)| ticket)
    }
    fn admit(
        self: &Arc<Self>,
        agent: &ManagedAgentId,
        id: String,
        manual: bool,
        intent: Option<Intent>,
    ) -> std::result::Result<(Ticket, bool), Outcome> {
        let mut book = self.book.lock().unwrap();
        if book.closed || book.take_release(&id) {
            return Err(Outcome::Cancelled);
        }
        if id.is_empty()
            || id.len() > REQUEST_ID_LIMIT
            || book.preparing.contains_key(id.as_str())
            || book.preparing.len() + book.jobs.iter().map(|j| j.waiters.len()).sum::<usize>()
                >= CAPACITY
            || book
                .jobs
                .iter()
                .flat_map(|j| &j.waiters)
                .any(|w| w.id.as_ref() == id)
        {
            return Err(if manual {
                Outcome::failed("agent.probe-busy")
            } else {
                Outcome::Skipped
            });
        }
        let (tx, rx) = oneshot::channel();
        let id: Arc<str> = id.into();
        let existing = intent.as_ref().and_then(|wanted| {
            book.preparing
                .values()
                .find(|p| &p.agent == agent && p.intent.as_ref() == Some(wanted))
                .map(|p| p.leader.clone())
        });
        let first = existing.is_none();
        let leader = existing.unwrap_or_else(|| id.clone());
        book.preparing.insert(
            id.clone(),
            Preparation {
                agent: agent.clone(),
                leader,
                intent,
                tx,
            },
        );
        Ok((
            Ticket {
                runs: self.clone(),
                id: Some(id),
                rx,
                deadline: tokio::time::Instant::now()
                    + gold_band::acp::client::DOCTOR_REQUEST_TIMEOUT,
            },
            first,
        ))
    }

    pub(super) fn preparing(&self, id: &Arc<str>) -> bool {
        self.book
            .lock()
            .unwrap()
            .preparing
            .values()
            .any(|p| Arc::ptr_eq(&p.leader, id))
    }
    fn take_prepared(book: &mut Book, id: &Arc<str>) -> Vec<(Arc<str>, Preparation)> {
        book.preparing
            .extract_if(.., |_, p| Arc::ptr_eq(&p.leader, id))
            .collect()
    }
    pub(super) fn finish_preparation(&self, id: &Arc<str>, outcome: Outcome) -> bool {
        let completed = Self::take_prepared(&mut self.book.lock().unwrap(), id);
        let notify = !completed.is_empty();
        for (_, p) in completed {
            let _ = p.tx.send(outcome.clone());
        }
        notify
    }

    #[cfg(test)]
    pub(super) fn request(
        self: &Arc<Self>,
        key: Key,
        scope: Scope,
        id: String,
        manual: bool,
        execute: impl FnOnce(Arc<Control>) -> Report + Send + 'static,
    ) -> Ticket {
        let ticket = self.reserve(&key.agent, id.clone(), manual).unwrap();
        let reason = if manual {
            Reason::Manual
        } else {
            Reason::Selection
        };
        self.submit(key, scope, ticket.reservation(), reason, execute);
        ticket
    }

    pub(super) fn submit(
        self: &Arc<Self>,
        key: Key,
        scope: impl Into<ProbeScope>,
        id: Arc<str>,
        reason: Reason,
        execute: impl FnOnce(Arc<Control>) -> Report + Send + 'static,
    ) {
        let manual = reason.manual();
        let scope = scope.into();
        let mut book = self.book.lock().unwrap();
        let prepared = Self::take_prepared(&mut book, &id);
        if prepared.is_empty() {
            return;
        }
        if book.closed || prepared.iter().any(|(_, p)| p.agent != key.agent) {
            for (_, p) in prepared {
                let _ = p.tx.send(Outcome::Cancelled);
            }
            return;
        }
        book.cooldowns.retain(|_, t| t.elapsed() < COOLDOWN);
        let commands = matches!(key.target, Target::Commands(_));
        let waiters = prepared
            .into_iter()
            .map(|(id, p)| Waiter {
                id,
                commands,
                manual,
                tx: p.tx,
            })
            .collect::<Vec<_>>();
        if let Some(job) = book.jobs.iter_mut().find(|j| {
            j.control.current()
                // When the last health waiter leaves, its command consumers
                // retain the worker. A new health check needs its own admission.
                && ((j.key == key && j.scope == scope
                    && (commands || j.control.primary_current()))
                    || (commands
                        && j.key.target == Target::Health
                        && j.key.agent == key.agent
                        && j.key.generation == key.generation
                        && j.scope == scope
                        && j.control.commands_current()))
        }) {
            if manual {
                job.control
                    .demand
                    .fetch_or(Control::MANUAL, Ordering::AcqRel);
            }
            job.waiters.extend(waiters);
            drop(book);
            debug!(
                agent_type = key.agent.as_str(),
                ?reason,
                "agent probe joined"
            );
            return;
        }
        let coolable = scope.workspace().is_some() && !matches!(key.target, Target::Model(_));
        let cooling = coolable && book.cooldowns.contains_key(&key);
        let full = coolable && !cooling && book.cooldown_slots(&key.target) >= CAPACITY;
        if (!manual && cooling) || full {
            let outcome = if manual {
                Outcome::failed("agent.probe-busy")
            } else {
                Outcome::Skipped
            };
            for w in waiters {
                let _ = w.tx.send(outcome.clone());
            }
            return;
        }
        let control = Arc::new(Control::default());
        control.set_demand(manual, commands);
        book.jobs.push(Job {
            key,
            reason,
            scope,
            control,
            waiters,
            execute: Some(Box::new(execute)),
        });
        drop(book);
        self.dispatch();
    }

    // Only jobs eligible to spawn an adapter enter the blocking pool. Onboarding
    // shares the same permit set. Holding a ticket never consumes a permit.
    pub(super) fn dispatch(self: &Arc<Self>) {
        loop {
            let mut book = self.book.lock().unwrap();
            if book.closed {
                return;
            }
            let Book {
                active,
                jobs,
                cooldowns,
                ..
            } = &mut *book;
            if active.len() >= MAX_CONCURRENT_AGENT_DIAGNOSTICS {
                return;
            }
            let Some((index, job)) = jobs
                .iter_mut()
                .enumerate()
                .filter(|(_, j)| j.execute.is_some() && !active.contains(&j.key.agent))
                .min_by_key(|(_, j)| !j.control.manual())
            else {
                return;
            };
            job.skip_cooling_waiters(cooldowns);
            if job.waiters.is_empty() {
                let skipped = jobs.remove(index);
                drop(book);
                drop(skipped);
                continue;
            }
            let key = job.key.clone();
            let reason = job.reason;
            let control = job.control.clone();
            let execute = job.execute.take().unwrap();
            active.insert(key.agent.clone());
            drop(book);
            let runs = self.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let start = Instant::now();
                let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute(control.clone())
                }))
                .unwrap_or_else(|_| Report::both(Outcome::failed("agent.probe-failed")));
                debug!(
                    agent_type = key.agent.as_str(),
                    ?reason,
                    elapsed_ms = start.elapsed().as_millis(),
                    failed = matches!(report.primary, Outcome::Failed { .. }),
                    primary = report.primary.diagnostic_label(),
                    commands_failed = matches!(report.commands, Outcome::Failed { .. }),
                    commands = report.commands.diagnostic_label(),
                    "agent probe ended"
                );
                runs.complete(key, control, report);
            });
        }
    }

    fn complete(self: &Arc<Self>, key: Key, control: Arc<Control>, report: Report) {
        let mut book = self.book.lock().unwrap();
        if let Some(pos) = book
            .jobs
            .iter()
            .position(|j| Arc::ptr_eq(&j.control, &control))
        {
            let job = book.jobs.remove(pos);
            if key.target == Target::Health
                && job.scope.workspace().is_some()
                && control.primary_current()
            {
                match &report.primary {
                    Outcome::Updated | Outcome::Unchanged => {
                        book.cooldowns.remove(&key);
                    }
                    Outcome::Failed { error }
                        if error.code == "acp.doctor-timeout"
                            && control.execution.load(Ordering::Acquire) == Control::EXECUTING =>
                    {
                        book.cool(key.clone());
                    }
                    _ => {}
                }
            }
            if control.commands_current()
                && !matches!(key.target, Target::Model(_))
                && let Some(scope) = job.scope.workspace()
            {
                let target = key.commands(scope);
                match report.commands {
                    Outcome::Missing | Outcome::Failed { .. } => book.cool(target),
                    Outcome::Updated | Outcome::Unchanged => {
                        book.cooldowns.remove(&target);
                    }
                    _ => {}
                }
            }
            for w in job.waiters {
                let _ = w.tx.send(if w.commands {
                    report.commands.clone()
                } else {
                    report.primary.clone()
                });
            }
        }
        book.active.remove(&key.agent);
        self.available.notify_all();
        drop(book);
        self.dispatch();
    }

    pub(super) fn cancel(&self, id: &str) {
        self.cancel_matching(id, None, false);
    }
    fn cancel_matching(&self, id: &str, owner: Option<&Arc<str>>, timed_out: bool) {
        let mut book = self.book.lock().unwrap_or_else(|e| e.into_inner());
        let matches = |token: &Arc<str>| {
            token.as_ref() == id && owner.is_none_or(|old| Arc::ptr_eq(old, token))
        };
        if book
            .preparing
            .get_key_value(id)
            .is_some_and(|(token, _)| matches(token))
            && let Some(p) = book.preparing.remove(id)
        {
            let _ = p.tx.send(Outcome::Cancelled);
            return;
        }
        let mut expired = None;
        let mut found = false;
        let Book {
            jobs, cooldowns, ..
        } = &mut *book;
        jobs.retain_mut(|j| {
            let Some(pos) = j.waiters.iter().position(|w| matches(&w.id)) else {
                return true;
            };
            found = true;
            let waiter = j.waiters.remove(pos);
            let _ = waiter.tx.send(Outcome::Cancelled);
            if !j.waiters.is_empty() {
                j.refresh_remaining_demand(cooldowns);
                if j.waiters.is_empty() {
                    return false;
                }
                // A command waiter keeps the worker alive but no longer
                // authorizes the worker to publish the expired health result.
                if timed_out
                    && !waiter.commands
                    && j.key.target == Target::Health
                    && !j.control.primary_current()
                    && j.scope.workspace().is_some()
                    && j.control.execution.load(Ordering::Acquire) == Control::EXECUTING
                {
                    expired = Some(j.key.clone());
                }
                return true;
            }
            // A menu can be the last waiter on a shared health probe. Keep the
            // timeout on that menu's scope, independent of the original target.
            if j.control.cancel()
                && timed_out
                && let Some(scope) = j.scope.workspace()
            {
                if waiter.commands {
                    expired = Some(j.key.commands(scope));
                } else if j.key.target == Target::Health {
                    expired = Some(j.key.clone());
                }
            }
            false
        });
        if !found && !book.closed && owner.is_none() {
            book.release_before_poll(id);
        }
        if let Some(key) = expired {
            book.cool(key);
        }
    }

    pub(super) fn revoke_pending(&self, id: &ManagedAgentId) {
        let mut book = self.book.lock().unwrap();
        let obsolete = book
            .preparing
            .iter()
            .filter(|(_, p)| &p.agent == id)
            .map(|(request, _)| request.clone())
            .collect::<Vec<_>>();
        for request in obsolete {
            if let Some(p) = book.preparing.remove(&request) {
                let _ = p.tx.send(Outcome::Superseded);
            }
        }
    }
    pub(super) fn revoke(&self, id: &ManagedAgentId) {
        let mut book = self.book.lock().unwrap();
        book.cooldowns.retain(|k, _| k.agent != *id);
        book.jobs.retain_mut(|j| {
            if j.key.agent != *id {
                return true;
            }
            j.control.cancel();
            for w in j.waiters.drain(..) {
                let _ = w.tx.send(Outcome::Superseded);
            }
            false
        });
    }

    pub(super) fn supersede(&self, id: &ManagedAgentId, generation: u64, scope: &Scope) {
        let mut book = self.book.lock().unwrap();
        book.cooldowns.remove(&Key {
            agent: id.clone(),
            generation,
            target: Target::Commands(scope.clone()),
        });
        let Book {
            jobs, cooldowns, ..
        } = &mut *book;
        jobs.retain_mut(|j| {
            if j.key.agent != *id
                || j.scope.workspace() != Some(scope)
                || j.key.generation != generation
            {
                return true;
            }
            j.control.displaced.store(true, Ordering::Release);
            let mut keep = Vec::new();
            for w in j.waiters.drain(..) {
                if w.commands {
                    let _ = w.tx.send(Outcome::Superseded);
                } else {
                    keep.push(w);
                }
            }
            j.waiters = keep;
            if j.waiters.is_empty() {
                j.control.cancel();
                return false;
            }
            j.refresh_remaining_demand(cooldowns);
            !j.waiters.is_empty()
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot::error::TryRecvError;

    fn key(name: &str, target: Target) -> Key {
        Key {
            agent: name.parse().unwrap(),
            generation: 1,
            target,
        }
    }
    fn scope() -> Scope {
        Scope::new("project", Utf8Path::new("D:/workspace"))
    }

    #[cfg(windows)]
    #[test]
    fn selection_scope_preserves_absolute_unc_paths_and_deduplicates_aliases() {
        let cwd = Utf8Path::new(r"\\?\UNC\localhost\synthetic\Project");
        let alias = Utf8Path::new(r"\\?\UNC\LOCALHOST\SYNTHETIC\project");
        let first = Scope::new("project", cwd);
        let second = Scope::new("project", alias);
        assert_eq!(first, second);
        assert_eq!(BTreeSet::from([first.clone(), second]).len(), 1);
        assert_eq!(first.cwd, cwd);
        assert!(first.cwd.is_absolute());
    }

    fn done() -> Report {
        Report::both(Outcome::Unchanged)
    }

    #[tokio::test]
    async fn batch4_health_does_not_join_another_workspace() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let target = key("scoped", Target::Health);
        let guard = runs.acquire(&target.agent).unwrap();
        let other = Scope::new("other", Utf8Path::new("D:/other"));
        let a = runs.request(target.clone(), scope(), "first".into(), false, |_| done());
        let b = runs.request(target, other, "second".into(), false, |_| {
            Report::both(Outcome::Updated)
        });
        drop(guard);
        assert!(matches!(a.wait().await, Outcome::Unchanged));
        assert!(matches!(b.wait().await, Outcome::Updated));
    }

    #[tokio::test]
    async fn lifecycle_tests_shutdown_cancels_preparation_queue_and_dispatched_work() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let blocked = key("held", Target::Health);
        let guard = runs.acquire(&blocked.agent).unwrap();
        let preparing = runs
            .reserve(&blocked.agent, "preparing".into(), false)
            .unwrap();
        let queued = runs.request(blocked, scope(), "queued".into(), false, |_| {
            panic!("started during exit")
        });
        let (tx, rx) = oneshot::channel();
        let (release, finish) = std::sync::mpsc::channel();
        let running = runs.request(
            key("working", Target::Health),
            scope(),
            "running".into(),
            true,
            move |c| {
                assert!(c.begin_execution());
                tx.send(c).ok().unwrap();
                let _ = finish.recv();
                done()
            },
        );
        let control = rx.await.unwrap();
        runs.begin_shutdown();
        drop(guard);
        assert!(!control.current());
        for ticket in [preparing, queued, running] {
            assert!(matches!(ticket.wait().await, Outcome::Cancelled));
        }
        let other = "other".parse().unwrap();
        assert!(matches!(
            runs.reserve(&other, "late".into(), true),
            Err(Outcome::Cancelled)
        ));
        assert!(
            runs.acquire_cancellable(&other, &AtomicBool::new(false))
                .is_err()
        );
        assert!(runs.acquire(&other).is_err());
        let book = runs.book.lock().unwrap();
        assert!(book.preparing.is_empty() && book.jobs.is_empty());
        assert_eq!(book.active.len(), 1);
        drop(book);
        release.send(()).unwrap();
    }

    #[tokio::test]
    async fn resolved_save_keeps_its_reason_and_command_errors_log_only_a_code() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let key = key("a", Target::Health);
        let _held = runs.acquire(&key.agent).unwrap();
        let ticket = runs.reserve(&key.agent, "save".into(), false).unwrap();
        runs.submit(key, scope(), ticket.reservation(), Reason::Save, |_| done());
        assert_eq!(runs.book.lock().unwrap().jobs[0].reason, Reason::Save);
        let report = Report {
            primary: Outcome::Updated,
            commands: Outcome::error_with(
                "agent.observation-write-failed",
                serde_json::json!({"private": "hidden"}),
            ),
        };
        assert_eq!(report.primary.diagnostic_label(), "updated");
        assert_eq!(
            report.commands.diagnostic_label(),
            "agent.observation-write-failed"
        );
    }

    #[tokio::test]
    async fn hundred_callers_join_before_taking_an_execution_slot() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let count = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release = Arc::new(Mutex::new(release_rx));
        let mut tickets = vec![];
        for i in 0..100 {
            let count = count.clone();
            let release = release.clone();
            tickets.push(runs.request(
                key("a", Target::Health),
                scope(),
                i.to_string(),
                true,
                move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                    release.lock().unwrap().recv().unwrap();
                    done()
                },
            ));
        }
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 1);
        release_tx.send(()).unwrap();
        drop(release_tx);
        for ticket in tickets {
            assert!(matches!(ticket.wait().await, Outcome::Unchanged));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(runs.book.lock().unwrap().jobs.is_empty());
    }

    #[tokio::test]
    async fn manual_admission_is_prioritized_and_skips_busy_agents() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let mut held = Vec::new();
        for name in ["a", "b", "c", "d"] {
            held.push(runs.acquire(&name.parse().unwrap()).unwrap());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut tickets = vec![];
        for (name, manual) in [("a", true), ("e", false), ("f", true)] {
            let tx = tx.clone();
            tickets.push(runs.request(
                key(name, Target::Health),
                scope(),
                name.into(),
                manual,
                move |_| {
                    tx.send(name).unwrap();
                    done()
                },
            ));
        }
        assert_eq!(runs.book.lock().unwrap().active.len(), 4);
        held.pop();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "f");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "e");
        drop(held);
        for ticket in tickets {
            assert!(matches!(ticket.wait().await, Outcome::Unchanged));
        }
    }

    #[tokio::test]
    async fn withdrawn_manual_interest_restores_automatic_order_and_policy() {
        for live_commands in [false, true] {
            let runs = Arc::new(AgentDiagnosticRuns::default());
            let mut held = Vec::new();
            for name in ["a", "b", "c", "d"] {
                held.push(runs.acquire(&name.parse().unwrap()).unwrap());
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let mut tickets = Vec::new();
            for name in ["first", "second"] {
                let tx = tx.clone();
                tickets.push(runs.request(
                    key(name, Target::Health),
                    scope(),
                    name.into(),
                    false,
                    move |control| {
                        tx.send((name, control.manual())).unwrap();
                        done()
                    },
                ));
            }
            let target = if live_commands {
                Target::Commands(scope())
            } else {
                Target::Health
            };
            let manual = runs.request(
                key("second", target),
                scope(),
                "manual".into(),
                true,
                |_| panic!("manual request must join the existing health check"),
            );
            if live_commands {
                runs.supersede(&"second".parse().unwrap(), 1, &scope());
                assert!(matches!(manual.wait().await, Outcome::Superseded));
            } else {
                runs.cancel("manual");
                assert!(matches!(manual.wait().await, Outcome::Cancelled));
            }
            // One open slot forces the workers to start in actual dequeue order.
            held.pop();
            let order = [(); 2].map(|_| rx.recv_timeout(Duration::from_secs(2)).unwrap());
            assert_eq!(order, [("first", false), ("second", false)]);
            for ticket in tickets {
                assert!(matches!(ticket.wait().await, Outcome::Unchanged));
            }
        }
    }

    #[tokio::test]
    async fn last_subscriber_cancels_only_its_own_interest() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let guard = runs.acquire(&"a".parse().unwrap()).unwrap();
        let health = runs.request(
            key("a", Target::Health),
            scope(),
            "health".into(),
            true,
            |_| done(),
        );
        let mut command = runs.request(
            key("a", Target::Commands(scope())),
            scope(),
            "menu".into(),
            false,
            |_| unreachable!(),
        );
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 1);
        assert_eq!(command.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        runs.cancel("menu");
        assert!(matches!(command.wait().await, Outcome::Cancelled));
        drop(guard);
        assert!(matches!(health.wait().await, Outcome::Unchanged));
    }

    #[tokio::test(start_paused = true)]
    async fn waiter_deadline_releases_pending_demand() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let _held = runs.acquire(&"a".parse().unwrap()).unwrap();
        let ticket = runs.request(
            key("a", Target::Health),
            scope(),
            "a".into(),
            true,
            |_| unreachable!(),
        );
        assert!(
            matches!(ticket.wait().await,Outcome::Failed {error} if error.code=="acp.doctor-timeout")
        );
        assert!(runs.book.lock().unwrap().jobs.is_empty());
    }

    #[tokio::test]
    async fn a_menu_left_on_its_own_cannot_accept_a_later_health_request() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let held = runs.acquire(&"a".parse().unwrap()).unwrap();
        let check = runs.request(
            key("a", Target::Health),
            scope(),
            "check".into(),
            true,
            |control| {
                assert!(!control.primary_current() && !control.manual());
                assert!(control.commands_current());
                Report::both(Outcome::Updated)
            },
        );
        let menu = runs.request(
            key("a", Target::Commands(scope())),
            scope(),
            "menu".into(),
            false,
            |_| unreachable!(),
        );
        runs.cancel("check");
        assert!(matches!(check.wait().await, Outcome::Cancelled));
        let next = runs.request(
            key("a", Target::Health),
            scope(),
            "next".into(),
            true,
            |control| {
                assert!(control.primary_current() && control.manual());
                done()
            },
        );
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 2);
        drop(held);
        assert!(matches!(next.wait().await, Outcome::Unchanged));
        assert!(matches!(menu.wait().await, Outcome::Updated));
    }

    fn hold_before_provider(
        runs: &Arc<AgentDiagnosticRuns>,
    ) -> (Ticket, Arc<Control>, std::sync::mpsc::Sender<()>) {
        hold_target(runs, Target::Commands(scope()))
    }

    fn hold_target(
        runs: &Arc<AgentDiagnosticRuns>,
        target: Target,
    ) -> (Ticket, Arc<Control>, std::sync::mpsc::Sender<()>) {
        let (started, ready) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let first = runs.request(
            key("a", target),
            scope(),
            "first".into(),
            false,
            move |control| {
                started.send(control).unwrap();
                let _ = blocked.recv();
                done()
            },
        );
        let control = ready.recv_timeout(Duration::from_secs(2)).unwrap();
        (first, control, release)
    }

    fn open_menu(runs: &Arc<AgentDiagnosticRuns>, id: &str) -> Ticket {
        runs.request(
            key("a", Target::Commands(scope())),
            scope(),
            id.into(),
            false,
            |_| done(),
        )
    }

    #[tokio::test]
    async fn dispatch_cooldown_rechecks_queued_commands_after_priority_health() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let mut held = ["one", "two", "three", "four"]
            .map(|name| runs.acquire(&name.parse().unwrap()).unwrap())
            .into_iter()
            .collect::<Vec<_>>();
        let calls = Arc::new(AtomicUsize::new(0));
        let started = calls.clone();
        let target = key("a", Target::Commands(scope()));
        let menu = runs.request(target.clone(), scope(), "menu".into(), false, move |c| {
            assert!(c.begin_execution());
            started.fetch_add(1, Ordering::SeqCst);
            done()
        });
        let other_project = Scope {
            project: "other".into(),
            ..scope()
        };
        let other_cwd = Scope::new("project", Utf8Path::new("D:/second"));
        let mut fresh = target.clone();
        fresh.generation += 1;
        let independent = [
            (target.commands(&other_project), other_project),
            (target.commands(&other_cwd), other_cwd),
            (fresh, scope()),
            (key("b", Target::Commands(scope())), scope()),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (k, s))| runs.request(k, s, format!("other-{i}"), false, |_| done()))
        .collect::<Vec<_>>();
        let health = runs.request(
            key("a", Target::Health),
            scope(),
            "health".into(),
            true,
            |c| {
                assert!(c.begin_execution());
                Report {
                    primary: Outcome::Updated,
                    commands: Outcome::Missing,
                }
            },
        );
        // Only one permit is free. Health runs first and cools the earlier menu.
        held.pop();
        assert!(matches!(health.wait().await, Outcome::Updated));
        let outcome = menu.wait().await;
        for ticket in independent {
            assert!(matches!(ticket.wait().await, Outcome::Unchanged));
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "extra Doctor after missing commands"
        );
        assert!(matches!(outcome, Outcome::Skipped));
        let book = runs.book.lock().unwrap();
        assert!(book.jobs.is_empty());
        assert!(book.cooldowns.contains_key(&target));
    }

    #[tokio::test]
    async fn dispatch_cooldown_uses_only_manual_retries_still_waiting() {
        for cancel_retry in [false, true] {
            let runs = Arc::new(AgentDiagnosticRuns::default());
            let target = key("a", Target::Commands(scope()));
            let held = runs.acquire(&target.agent).unwrap();
            let menu = open_menu(&runs, "menu");
            let (entered, running) = std::sync::mpsc::channel();
            let (resume, blocked) = std::sync::mpsc::channel();
            let health = runs.request(
                key("a", Target::Health),
                scope(),
                "health".into(),
                true,
                move |c| {
                    assert!(c.begin_execution());
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                    Report {
                        primary: Outcome::Unchanged,
                        commands: Outcome::failed("agent.probe-failed"),
                    }
                },
            );
            drop(held);
            running.recv_timeout(Duration::from_secs(5)).unwrap();
            let retry = runs.reserve(&target.agent, "retry".into(), true).unwrap();
            runs.submit(target, scope(), retry.reservation(), Reason::Retry, |_| {
                panic!("retry must join the queued menu")
            });
            if cancel_retry {
                runs.cancel("retry");
            }
            resume.send(()).unwrap();
            assert!(matches!(health.wait().await, Outcome::Unchanged));
            if cancel_retry {
                assert!(matches!(retry.wait().await, Outcome::Cancelled));
                assert!(matches!(menu.wait().await, Outcome::Skipped));
            } else {
                assert!(matches!(retry.wait().await, Outcome::Unchanged));
                assert!(matches!(menu.wait().await, Outcome::Unchanged));
            }
        }
    }

    #[tokio::test]
    async fn dispatch_cooldown_manual_cancellation_before_provider() {
        check_retry_withdrawal_before_provider(false).await;
    }

    #[tokio::test]
    async fn dispatch_cooldown_manual_supersession_before_provider() {
        check_retry_withdrawal_before_provider(true).await;
    }

    async fn check_retry_withdrawal_before_provider(supersede: bool) {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let target = key(
            "a",
            if supersede {
                Target::Health
            } else {
                Target::Commands(scope())
            },
        );
        let held = runs.acquire(&target.agent).unwrap();
        runs.book.lock().unwrap().cool(target.clone());
        let retry = runs.reserve(&target.agent, "retry".into(), true).unwrap();
        let (entered, ready) = std::sync::mpsc::channel();
        let (resume, blocked) = std::sync::mpsc::channel();
        let (observed, started) = std::sync::mpsc::channel();
        let worker = move |control: Arc<Control>| {
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            let admitted = control.begin_execution();
            observed.send(admitted).unwrap();
            if admitted {
                done()
            } else {
                Report::both(Outcome::Cancelled)
            }
        };
        let automatic = if supersede {
            let manual = runs.request(target.clone(), scope(), "manual".into(), true, worker);
            let health = runs.request(
                target.clone(),
                scope(),
                "health".into(),
                false,
                |_| panic!(),
            );
            runs.submit(
                target.commands(&scope()),
                scope(),
                retry.reservation(),
                Reason::Retry,
                |_| panic!(),
            );
            runs.cancel("manual");
            assert!(matches!(manual.wait().await, Outcome::Cancelled));
            health
        } else {
            runs.submit(
                target.clone(),
                scope(),
                retry.reservation(),
                Reason::Retry,
                worker,
            );
            open_menu(&runs, "menu")
        };
        assert_eq!(runs.book.lock().unwrap().jobs[0].waiters.len(), 2);
        drop(held);
        let dispatched = ready.recv_timeout(Duration::from_secs(5));
        if supersede {
            runs.supersede(&target.agent, target.generation, &scope());
        } else {
            runs.cancel("retry");
        }
        let released = resume.send(());
        dispatched.unwrap();
        released.unwrap();
        // The automatic request may finish before the worker leaves validation.
        let admitted = started.recv_timeout(Duration::from_secs(5)).unwrap();
        let manual = retry.wait().await;
        let automatic = automatic.wait().await;
        assert!(
            !admitted,
            "cooled target started the provider without retry"
        );
        if supersede {
            assert!(matches!(manual, Outcome::Superseded));
        } else {
            assert!(matches!(manual, Outcome::Cancelled));
        }
        assert!(matches!(automatic, Outcome::Skipped));
        assert!(runs.book.lock().unwrap().cooldowns.contains_key(&target));
    }

    #[tokio::test]
    async fn dispatch_cooldown_filters_only_cooled_waiters_and_honors_full_cancellation() {
        for (cool_health, cancel_all) in [(true, false), (false, false), (false, true)] {
            let runs = Arc::new(AgentDiagnosticRuns::default());
            let health_key = key("a", Target::Health);
            let held = runs.acquire(&health_key.agent).unwrap();
            runs.book.lock().unwrap().cool(if cool_health {
                health_key.clone()
            } else {
                health_key.commands(&scope())
            });
            let manual = runs.request(
                health_key.clone(),
                scope(),
                "manual".into(),
                true,
                move |control| {
                    assert!(!control.manual());
                    assert_eq!(control.primary_current(), !cool_health);
                    assert!(control.begin_execution());
                    done()
                },
            );
            let health = runs.request(health_key, scope(), "automatic".into(), false, |_| panic!());
            let menu = open_menu(&runs, "menu");
            runs.cancel("manual");
            assert!(matches!(manual.wait().await, Outcome::Cancelled));
            if cancel_all {
                runs.cancel("automatic");
                runs.cancel("menu");
                assert!(runs.book.lock().unwrap().jobs.is_empty());
            }
            drop(held);
            if cancel_all {
                assert!(matches!(health.wait().await, Outcome::Cancelled));
                assert!(matches!(menu.wait().await, Outcome::Cancelled));
                assert!(runs.book.lock().unwrap().active.is_empty());
            } else {
                let outcomes = (health.wait().await, menu.wait().await);
                if cool_health {
                    assert!(matches!(outcomes, (Outcome::Skipped, Outcome::Unchanged)));
                } else {
                    assert!(matches!(outcomes, (Outcome::Unchanged, Outcome::Skipped)));
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dispatch_cooldown_uses_the_remaining_menu_scope_until_second_300() {
        for (i, (health, seconds)) in [(false, 300), (true, 300), (false, 299), (true, 299)]
            .into_iter()
            .enumerate()
        {
            if i != 0 {
                tokio::time::pause();
            }
            let runs = Arc::new(AgentDiagnosticRuns::default());
            let menu_key = key("a", Target::Commands(scope()));
            // Age the cooldown before reserving either ticket. Ticket deadlines
            // remain the real 180 seconds throughout this dispatch.
            runs.book.lock().unwrap().cool(menu_key.clone());
            tokio::time::advance(Duration::from_secs(299)).await;
            let held = runs.acquire(&menu_key.agent).unwrap();
            let target = if health {
                key("a", Target::Health)
            } else {
                menu_key
            };
            let manual = runs.request(target, scope(), "manual".into(), true, |c| {
                assert!(!c.manual() && !c.primary_current());
                assert!(c.begin_execution());
                done()
            });
            let menu = open_menu(&runs, "remaining");
            runs.cancel("manual");
            assert!(matches!(manual.wait().await, Outcome::Cancelled));
            if seconds == 300 {
                tokio::time::advance(Duration::from_secs(1)).await;
            }
            drop(held);
            tokio::time::resume();
            let result = menu.wait().await;
            if seconds == 299 {
                assert!(
                    matches!(result, Outcome::Skipped),
                    "health={health}: {result:?}"
                );
            } else {
                assert!(
                    matches!(result, Outcome::Unchanged),
                    "health={health}: {result:?}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn command_timeout_cools_only_executed_demand_for_five_minutes() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let (first, control, release) = hold_before_provider(&runs);
        assert!(control.begin_execution());
        assert!(
            matches!(first.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        assert!(!control.current());
        assert_eq!(runs.book.lock().unwrap().active.len(), 1);
        assert!(matches!(
            open_menu(&runs, "again").wait().await,
            Outcome::Skipped
        ));
        tokio::time::advance(Duration::from_secs(299)).await;
        assert!(matches!(
            open_menu(&runs, "early").wait().await,
            Outcome::Skipped
        ));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(runs.book.lock().unwrap().jobs.is_empty());
        let mut due = open_menu(&runs, "due");
        assert_eq!(due.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        release.send(()).unwrap();
        tokio::time::resume();
        assert!(matches!(due.wait().await, Outcome::Unchanged));
    }

    #[tokio::test(start_paused = true)]
    async fn executing_health_timeout_cools_only_that_generation_until_300_seconds() {
        for shared in [false, true] {
            if shared {
                tokio::time::pause();
            }
            let runs = Arc::new(AgentDiagnosticRuns::default());
            let (health, control, release) = hold_target(&runs, Target::Health);
            assert!(control.begin_execution());
            let menu = shared.then(|| open_menu(&runs, "attached"));
            assert!(
                matches!(health.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
            );
            assert_eq!(control.current(), shared);
            let automatic = |id: &str| {
                runs.request(
                    key("a", Target::Health),
                    scope(),
                    id.to_owned(),
                    false,
                    |_| done(),
                )
            };
            tokio::time::advance(Duration::from_secs(299)).await;
            assert!(
                matches!(automatic("early").wait().await, Outcome::Skipped),
                "shared={shared}"
            );
            let manual = runs.request(
                key("a", Target::Health),
                scope(),
                "manual".into(),
                true,
                |_| done(),
            );
            assert_eq!(
                runs.book.lock().unwrap().jobs.len(),
                1 + usize::from(shared)
            );
            drop(manual);
            let mut next = key("a", Target::Health);
            next.generation += 1;
            let mut fresh = runs.request(next, scope(), "new".into(), false, |_| done());
            assert_eq!(fresh.rx.try_recv().unwrap_err(), TryRecvError::Empty);
            drop(fresh);
            tokio::time::advance(Duration::from_secs(1)).await;
            let mut due = automatic("due");
            assert_eq!(due.rx.try_recv().unwrap_err(), TryRecvError::Empty);
            release.send(()).unwrap();
            tokio::time::resume();
            assert!(matches!(due.wait().await, Outcome::Unchanged));
            drop(menu);
        }
    }

    #[tokio::test]
    async fn health_timeout_from_the_worker_also_cools_automatic_checks() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let k = key("a", Target::Health);
        let first = runs.request(k.clone(), scope(), "worker".into(), false, |control| {
            assert!(control.begin_execution());
            Report::both(Outcome::failed("acp.doctor-timeout"))
        });
        assert!(
            matches!(first.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        let guard = runs.acquire(&k.agent).unwrap();
        let mut second = runs.request(k, scope(), "again".into(), false, |_| done());
        let outcome = second.rx.try_recv();
        drop(second);
        drop(guard);
        assert!(matches!(outcome, Ok(Outcome::Skipped)), "{outcome:?}");
    }

    #[tokio::test]
    async fn health_timeout_manual_success_clears_the_current_generation() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let k = key("a", Target::Health);
        let first = runs.request(k.clone(), scope(), "worker".into(), false, |control| {
            assert!(control.begin_execution());
            Report::both(Outcome::failed("acp.doctor-timeout"))
        });
        assert!(matches!(first.wait().await, Outcome::Failed { .. }));
        assert!(runs.book.lock().unwrap().cooldowns.contains_key(&k));
        let manual = runs.request(k.clone(), scope(), "retry".into(), true, |control| {
            assert!(control.begin_execution());
            done()
        });
        assert!(matches!(manual.wait().await, Outcome::Unchanged));
        assert!(!runs.book.lock().unwrap().cooldowns.contains_key(&k));
    }

    #[tokio::test(start_paused = true)]
    async fn health_timeout_does_not_cool_queued_cancelled_or_still_shared_health() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let k = key("a", Target::Health);
        let held = runs.acquire(&k.agent).unwrap();
        let queued = runs.request(k.clone(), scope(), "queue".into(), false, |_| panic!());
        assert!(matches!(queued.wait().await, Outcome::Failed { .. }));
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        drop(held);
        let (health, control, release) = hold_target(&runs, Target::Health);
        assert!(control.begin_execution());
        let also = runs.request(k, scope(), "also".into(), false, |_| panic!());
        assert!(matches!(health.wait().await, Outcome::Failed { .. }));
        assert!(control.primary_current());
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        drop(also);
        assert!(!control.current());
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        release.send(()).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_of_last_menu_sharing_a_health_probe_cools_the_command_scope() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let (health, control, release) = hold_target(&runs, Target::Health);
        assert!(control.begin_execution());
        let menu = open_menu(&runs, "attached");
        runs.cancel("first");
        assert!(matches!(health.wait().await, Outcome::Cancelled));
        assert!(control.commands_current());
        assert!(
            matches!(menu.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        assert!(!control.current());
        assert!(matches!(
            open_menu(&runs, "again").wait().await,
            Outcome::Skipped
        ));
        release.send(()).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn timing_out_during_workspace_validation_prevents_start_and_cooldown() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let (first, control, release) = hold_before_provider(&runs);
        assert!(
            matches!(first.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        assert!(!control.begin_execution());
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        assert_eq!(runs.book.lock().unwrap().active.len(), 1);
        let mut next = open_menu(&runs, "again");
        assert_eq!(next.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        release.send(()).unwrap();
        tokio::time::resume();
        assert!(matches!(next.wait().await, Outcome::Unchanged));
    }

    #[tokio::test]
    async fn cancelling_an_executing_command_does_not_cool_a_new_demand() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let (first, control, release) = hold_before_provider(&runs);
        assert!(control.begin_execution());
        runs.cancel("first");
        assert!(matches!(first.wait().await, Outcome::Cancelled));
        assert!(!control.current());
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        let mut next = open_menu(&runs, "again");
        assert_eq!(next.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        release.send(()).unwrap();
        assert!(matches!(next.wait().await, Outcome::Unchanged));
    }

    #[tokio::test(start_paused = true)]
    async fn manual_retry_can_queue_during_timeout_cooldown_without_stealing_the_slot() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let (first, control, release) = hold_before_provider(&runs);
        assert!(control.begin_execution());
        assert!(
            matches!(first.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        let mut retry = runs.request(
            key("a", Target::Commands(scope())),
            scope(),
            "retry".into(),
            true,
            |_| done(),
        );
        assert_eq!(retry.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        assert_eq!(runs.book.lock().unwrap().active.len(), 1);
        release.send(()).unwrap();
        tokio::time::resume();
        assert!(matches!(retry.wait().await, Outcome::Unchanged));
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_a_slot_does_not_cool_an_unexecuted_command() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let held = runs.acquire(&"a".parse().unwrap()).unwrap();
        assert!(
            matches!(open_menu(&runs, "first").wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        let mut next = open_menu(&runs, "again");
        assert_eq!(next.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        drop(held);
        tokio::time::resume();
        assert!(matches!(next.wait().await, Outcome::Unchanged));
    }

    #[tokio::test(start_paused = true)]
    async fn timing_out_one_waiter_does_not_revoke_another_or_override_a_live_observation() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let (first, control, release) = hold_before_provider(&runs);
        assert!(control.begin_execution());
        tokio::time::advance(Duration::from_secs(5)).await;
        let other = open_menu(&runs, "other");
        assert!(
            matches!(first.wait().await, Outcome::Failed { error } if error.code == "acp.doctor-timeout")
        );
        assert!(control.current());
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        runs.supersede(&"a".parse().unwrap(), 1, &scope());
        assert!(matches!(other.wait().await, Outcome::Superseded));
        assert!(!control.commands_current());
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
        let mut next = open_menu(&runs, "again");
        assert_eq!(next.rx.try_recv().unwrap_err(), TryRecvError::Empty);
        release.send(()).unwrap();
        tokio::time::resume();
        assert!(matches!(next.wait().await, Outcome::Unchanged));
        assert!(runs.book.lock().unwrap().cooldowns.is_empty());
    }

    #[test]
    fn demand_freshness_only_on_intent() {
        for (success, limit) in [(true, 3600), (false, 300)] {
            let mut value = ProviderDiagnosticSnapshot {
                checked_at: "100Z".into(),
                available: success,
                error: None,
                capabilities: None,
                config_fingerprint: Some("f".into()),
            };
            assert!(reusable(&value, 100 + limit - 1));
            assert!(!reusable(&value, 100 + limit));
            assert!(!reusable(&value, 99));
            value.checked_at.clear();
            assert!(!reusable(&value, 100));
        }
    }
}
#[cfg(test)]
mod setup_model_tests {
    use super::*;
    use std::future::Future;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Waker};

    #[tokio::test]
    async fn setup_model_requests_share_one_execution_until_the_actual_probe_returns() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-setup".parse().unwrap();
        let guard = runs.acquire(&agent).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let mut futures = Vec::new();
        for _ in 0..100 {
            let started = count.clone();
            let mut request = Box::pin(runs.request_setup_model(
                agent.clone(),
                7,
                "first",
                "m",
                move |current| {
                    assert!(current());
                    started.fetch_add(1, Ordering::SeqCst);
                    Outcome::Updated
                },
            ));
            assert!(
                request
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            futures.push(request);
        }
        assert_eq!(count.load(Ordering::SeqCst), 0);
        drop(guard);
        for request in futures {
            assert!(matches!(request.await, Outcome::Updated));
        }
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "coalesced setup model launches"
        );
        let book = runs.book.lock().unwrap();
        assert!(book.jobs.is_empty() && book.preparing.is_empty() && book.active.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn setup_model_queue_wait_counts_against_the_original_deadline() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-setup".parse().unwrap();
        let guard = runs.acquire(&agent).unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let mut request =
            Box::pin(
                runs.request_setup_model(agent.clone(), 7, "first", "m", move |_| {
                    flag.store(true, Ordering::SeqCst);
                    Outcome::Updated
                }),
            );
        assert!(
            request
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        tokio::time::advance(
            gold_band::acp::client::DOCTOR_REQUEST_TIMEOUT + Duration::from_millis(1),
        )
        .await;
        let result = request
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        drop(guard);
        assert!(
            matches!(result, std::task::Poll::Ready(Outcome::Failed { ref error }) if error.code == "acp.doctor-timeout"),
            "setup waiter after deadline: {result:?}"
        );
        assert!(!started.load(Ordering::SeqCst));
        let book = runs.book.lock().unwrap();
        assert!(book.jobs.is_empty() && book.preparing.is_empty() && book.active.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn setup_candidate_wait_expires_without_late_provider_admission() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-setup".parse().unwrap();
        let guard = runs.acquire(&agent).unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let mut candidate = Box::pin(runs.request_setup_probe(
            agent.clone(),
            7,
            "first",
            Target::Health,
            move |_| {
                flag.store(true, Ordering::SeqCst);
                Outcome::Updated
            },
        ));
        assert!(
            candidate
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        tokio::time::advance(
            gold_band::acp::client::DOCTOR_REQUEST_TIMEOUT + Duration::from_millis(1),
        )
        .await;
        let result = candidate
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        drop(guard);
        assert!(
            matches!(result, std::task::Poll::Ready(Outcome::Failed { ref error }) if error.code == "acp.doctor-timeout"),
            "setup candidate after deadline: {result:?}"
        );
        assert!(!started.load(Ordering::SeqCst));
        let book = runs.book.lock().unwrap();
        assert!(book.jobs.is_empty() && book.preparing.is_empty() && book.active.is_empty());
    }

    #[tokio::test]
    async fn setup_candidate_respects_manual_priority_and_releases_cancelled_demand() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-setup".parse().unwrap();
        let guard = runs.acquire(&agent).unwrap();
        let order = Arc::new(Mutex::new(vec![]));
        let mut candidates = vec![];
        for run in ["first", "second", "second"] {
            let order = order.clone();
            let mut candidate = Box::pin(runs.request_setup_probe(
                agent.clone(),
                7,
                run,
                Target::Health,
                move |current| {
                    assert!(current());
                    order.lock().unwrap().push(run);
                    Outcome::Updated
                },
            ));
            assert!(
                candidate
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            candidates.push(candidate);
        }
        let first = order.clone();
        let mut manual =
            Box::pin(
                runs.request_setup_model(agent.clone(), 7, "second", "m", move |current| {
                    assert!(current());
                    first.lock().unwrap().push("model");
                    Outcome::Updated
                }),
            );
        assert!(
            manual
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 3);
        drop(candidates.remove(0));
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 2);
        drop(guard);
        assert!(matches!(manual.await, Outcome::Updated));
        for candidate in candidates {
            assert!(matches!(candidate.await, Outcome::Updated));
        }
        assert_eq!(*order.lock().unwrap(), ["model", "second"]);
        let book = runs.book.lock().unwrap();
        assert!(book.jobs.is_empty() && book.preparing.is_empty() && book.active.is_empty());
    }

    #[tokio::test]
    async fn setup_model_joins_only_its_own_generation_and_accounts_for_cancelled_waiters() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-setup".parse().unwrap();
        let guard = runs.acquire(&agent).unwrap();
        let mut requests = Vec::new();
        let started = Arc::new(AtomicUsize::new(0));
        for i in 0..CAPACITY {
            let started = started.clone();
            let (generation, setup, model) = match i {
                1 => (7, "second", "m"),
                2 => (8, "first", "m"),
                3 => (7, "first", "other"),
                _ => (7, "first", "m"),
            };
            let mut request = Box::pin(runs.request_setup_model(
                agent.clone(),
                generation,
                setup,
                model,
                move |valid| {
                    assert!(valid());
                    started.fetch_add(1, Ordering::SeqCst);
                    Outcome::failed("setup.agent-preparation-required")
                },
            ));
            assert!(
                request
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            requests.push(request);
        }
        assert!(
            matches!(runs.request_setup_model(agent.clone(), 7, "first", "m", |_| panic!()).await,
            Outcome::Failed { error } if error.code == "agent.probe-busy")
        );
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 4);
        drop(requests.remove(1));
        drop(requests.remove(0));
        assert_eq!(runs.book.lock().unwrap().jobs.len(), 3);
        drop(guard);
        for request in requests {
            assert!(
                matches!(request.await, Outcome::Failed { error } if error.code == "setup.agent-preparation-required")
            );
        }
        assert_eq!(started.load(Ordering::SeqCst), 3);
        let book = runs.book.lock().unwrap();
        assert!(book.jobs.is_empty() && book.preparing.is_empty() && book.active.is_empty());
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    #[tokio::test]
    async fn cancellation_while_validating_workspace_prevents_admission() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-cancel".parse().unwrap();
        let ticket = runs.reserve(&agent, "intent".into(), false).unwrap();
        runs.cancel("intent");
        runs.submit(
            Key {
                agent,
                generation: 1,
                target: Target::Health,
            },
            Scope::new("fixture", Utf8Path::new("fixture")),
            ticket.reservation(),
            Reason::Menu,
            |_| panic!("cancelled demand ran"),
        );
        assert!(matches!(ticket.wait().await, Outcome::Cancelled));
        let book = runs.book.lock().unwrap();
        assert!(book.preparing.is_empty() && book.jobs.is_empty());
    }

    #[tokio::test]
    async fn a_dropped_waiter_cannot_cancel_its_replacement() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let id: ManagedAgentId = "fixture-reuse".parse().unwrap();
        let first = runs.reserve(&id, "intent".into(), false).unwrap();
        runs.cancel("intent");
        let replacement = runs.reserve(&id, "intent".into(), false).unwrap();
        assert!(!runs.finish_preparation(&first.reservation(), Outcome::Skipped));
        drop(first);
        assert_eq!(runs.book.lock().unwrap().preparing.len(), 1);
        drop(replacement);
        assert!(runs.book.lock().unwrap().preparing.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn early_release_is_single_use_bounded_and_expires_with_request_deadline() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let id: ManagedAgentId = "fixture-early-cancel".parse().unwrap();
        for n in 0..=CAPACITY {
            runs.cancel(&n.to_string());
        }
        runs.cancel("1");
        assert_eq!(runs.book.lock().unwrap().early_releases.len(), CAPACITY);
        assert!(matches!(
            runs.reserve(&id, "1".into(), false),
            Err(Outcome::Cancelled)
        ));
        drop(runs.reserve(&id, "1".into(), false).unwrap());
        tokio::time::advance(gold_band::acp::client::DOCTOR_REQUEST_TIMEOUT).await;
        drop(runs.reserve(&id, "2".into(), false).unwrap());
        assert!(runs.book.lock().unwrap().early_releases.is_empty());
    }

    #[tokio::test]
    async fn demand_concurrent_raw_intent_resolves_workspace_once_even_if_leader_leaves() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let agent: ManagedAgentId = "fixture-intent".parse().unwrap();
        let intent = Intent {
            reason: Reason::Menu,
            project: Some("project".into()),
            workspace: Some("scope".into()),
            model: None,
        };
        let mut holders = (0..100)
            .map(|i| {
                runs.reserve_intent(&agent, i.to_string(), intent.clone())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(holders.iter().filter(|(_, leader)| *leader).count(), 1);
        let leader = holders[0].0.reservation();
        drop(holders.remove(0));
        assert!(runs.preparing(&leader));
        assert!(runs.finish_preparation(&leader, Outcome::Skipped));
        for (ticket, _) in holders {
            assert!(matches!(ticket.wait().await, Outcome::Skipped));
        }
    }

    #[tokio::test]
    async fn admission_is_bounded_before_dispatch_and_releases_on_replacement() {
        let runs = Arc::new(AgentDiagnosticRuns::default());
        let id: ManagedAgentId = "fixture-limit".parse().unwrap();
        let tickets = (0..CAPACITY)
            .map(|n| runs.reserve(&id, n.to_string(), true).unwrap())
            .collect::<Vec<_>>();
        assert!(
            matches!(runs.reserve(&id,"extra".into(),true),Err(Outcome::Failed{error}) if error.code=="agent.probe-busy")
        );
        assert!(matches!(
            runs.reserve(&id, "extra".into(), false),
            Err(Outcome::Skipped)
        ));
        runs.revoke_pending(&id);
        for t in tickets {
            assert!(matches!(t.wait().await, Outcome::Superseded));
        }
        assert!(runs.book.lock().unwrap().preparing.is_empty());
    }
}
