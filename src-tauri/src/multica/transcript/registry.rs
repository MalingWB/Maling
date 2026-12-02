//! Transient routing only. A closing owner remains registered until its worker can no
//! longer allocate seq; during that interval the next turn projects without allocating seq.
use super::model::DRAIN_TIMEOUT;
use super::projector::Projector;
use super::reporter::{
    ClientProvider, FinishedContinuation, Reporter, UsageClaim, capture_continuation, run_worker,
};
use gold_band::acp::events::AcpUiEvent;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) const HISTORY_LIMIT: usize = crate::multica::bridge::MAX_MULTICA_COMPLETED_HISTORY;
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct RunKey(pub String, pub String, pub String);
impl RunKey {
    pub(super) fn owner(&self) -> gold_band::config::RemoteTranscriptOwner {
        gold_band::config::RemoteTranscriptOwner {
            project_id: self.0.clone(),
            task_id: self.1.clone(),
            run_id: self.2.clone(),
        }
    }
    pub(super) fn new(p: &str, t: &str, r: &str) -> Self {
        Self(p.into(), t.into(), r.into())
    }
}
#[derive(Clone)]
pub(super) struct Link {
    pub run_root: Arc<dyn Fn(&RunKey) -> camino::Utf8PathBuf + Send + Sync>,
    pub client: ClientProvider,
    pub persist: Arc<dyn Fn(&CancellationToken, &RunKey, &FinishedContinuation) + Send + Sync>,
}
struct Pending {
    project: Projector,
    usage: BTreeSet<String>,
    native_fences: HashMap<String, gold_band::acp::usage::AcpUsageJournalCursor>,
    closed: bool,
}
impl Default for Pending {
    fn default() -> Self {
        Self {
            project: Projector::new(None),
            usage: Default::default(),
            native_fences: Default::default(),
            closed: false,
        }
    }
}
// No negative cache: once the one bounded history image has been resolved, ordinary
// local runs never create an entry.
#[derive(Default)]
struct Entries {
    generation: u64,
    connection: CancellationToken,
    // Ready rows can be retired during login's state transaction, but cannot send until settings commit.
    login_pending: bool,
    active: HashMap<RunKey, Arc<Reporter>>,
    ready: VecDeque<(RunKey, FinishedContinuation, Link)>,
    pending: HashMap<RunKey, Pending>,
}
impl Entries {
    fn ready_for(&self, key: &RunKey) -> Option<usize> {
        self.ready.iter().position(|(k, seed, _)| {
            k == key
                && !self
                    .active
                    .values()
                    .any(|r| r.remote_task_id == seed.remote_task_id)
        })
    }
}
#[derive(Default, Clone)]
pub struct TranscriptRegistry(Arc<Mutex<Entries>>);
/// Admit synchronous producer events immediately, but do not allocate a sequence or send
/// until the launcher actually accepts the run. Dropping the guard rolls back only its owner.
#[must_use]
pub(crate) struct ClaimAdmission {
    registry: TranscriptRegistry,
    key: RunKey,
    worker: Arc<Reporter>,
    start: Option<tokio::sync::oneshot::Sender<()>>,
}
impl ClaimAdmission {
    pub(crate) fn commit(mut self) {
        let mut s = self.registry.lock();
        if s.active
            .get(&self.key)
            .is_some_and(|r| Arc::ptr_eq(r, &self.worker))
        {
            s.ready.retain(|(k, seed, _)| {
                k != &self.key && seed.remote_task_id != self.worker.remote_task_id
            });
            let _ = self.start.take().unwrap().send(());
        }
    }
}
impl Drop for ClaimAdmission {
    fn drop(&mut self) {
        if self.start.is_none() {
            return;
        }
        let mut s = self.registry.lock();
        if s.active
            .get(&self.key)
            .is_some_and(|r| Arc::ptr_eq(r, &self.worker))
        {
            s.active.remove(&self.key);
            s.pending.remove(&self.key);
        }
        self.worker.cancel.cancel();
    }
}
impl TranscriptRegistry {
    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn connection(&self, generation: u64) -> Option<CancellationToken> {
        let s = self.lock();
        (s.generation == generation).then(|| s.connection.clone())
    }
    pub(crate) fn reset(&self, generation: u64) {
        self.replace_connection(generation, false);
    }
    pub(crate) fn begin_login(
        &self,
        generation: u64,
    ) -> (
        CancellationToken,
        HashMap<String, gold_band::config::RemoteTranscriptContinuity>,
    ) {
        self.replace_connection(generation, true)
    }
    pub(crate) fn publish_login(&self, generation: u64) {
        let mut s = self.lock();
        if s.generation == generation {
            s.login_pending = false;
        }
    }
    fn replace_connection(
        &self,
        generation: u64,
        login_pending: bool,
    ) -> (
        CancellationToken,
        HashMap<String, gold_band::config::RemoteTranscriptContinuity>,
    ) {
        let mut s = self.lock();
        s.connection.cancel();
        let ready = std::mem::take(&mut s.ready);
        for r in s.active.values() {
            r.lock().settled = true;
            r.cancel.cancel();
        }
        *s = Entries {
            generation,
            login_pending,
            ..Default::default()
        };
        let fence = s.connection.clone();
        drop(s);
        (
            fence,
            ready
                .into_iter()
                .map(|(key, seed, _)| (seed.remote_task_id.clone(), seed.durable(&key)))
                .collect(),
        )
    }
    #[cfg(test)]
    pub(super) fn register(
        &self,
        generation: u64,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
    ) {
        self.register_with_cursors(generation, key, remote, link, initial, UsageClaim::Fresh);
    }
    #[cfg(test)]
    pub(super) fn register_with_cursors(
        &self,
        generation: u64,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
        claim: UsageClaim,
    ) {
        if let Some(guard) = self.admit_claim(generation, key, remote, link, initial, claim) {
            guard.commit();
        }
    }
    pub(super) fn admit_claim(
        &self,
        generation: u64,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
        claim: UsageClaim,
    ) -> Option<ClaimAdmission> {
        let mut s = self.lock();
        if generation != s.generation || s.login_pending {
            return None;
        }
        // Do not allocate a second remote sequence while the first allocator is still live.
        if s.active.values().any(|r| r.remote_task_id == remote) {
            return None;
        }
        if let Some(previous) = s.active.remove(&key) {
            previous.lock().settled = true;
            previous.cancel.cancel();
        }
        s.pending.remove(&key);
        use gold_band::config::RemoteUsageScope;
        let (usage_scope, usage_cursors) = match claim {
            UsageClaim::Fresh => (RemoteUsageScope::Fresh, HashMap::new()),
            UsageClaim::Reused(Some(c)) => (RemoteUsageScope::Reused, c),
            UsageClaim::Reused(None) => (RemoteUsageScope::Unattributed, HashMap::new()),
        };
        let mut seed = FinishedContinuation {
            remote_task_id: remote.into(),
            usage_scope,
            usage_cursors,
            ..Default::default()
        };
        if let Some((prior, known, _)) = s
            .ready
            .iter()
            .find(|(_, known, _)| known.remote_task_id == remote)
        {
            if prior == &key {
                seed = known.clone();
            } else {
                // Same remote task, new local run: totals and seq belong to the remote;
                // journal locators belong only to the old local run.
                seed.last_seq = known.last_seq;
                seed.usage_seed = known.usage_seed.clone();
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let worker = self.activate_gated(
            &mut s,
            key.clone(),
            remote,
            link,
            initial,
            &seed,
            None,
            false,
            Some(rx),
        );
        Some(ClaimAdmission {
            registry: self.clone(),
            key,
            worker,
            start: Some(tx),
        })
    }
    fn activate(
        &self,
        s: &mut Entries,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
        seed: &FinishedContinuation,
        pending: Option<Pending>,
        followup: bool,
    ) -> Arc<Reporter> {
        self.activate_gated(s, key, remote, link, initial, seed, pending, followup, None)
    }
    fn activate_gated(
        &self,
        s: &mut Entries,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
        seed: &FinishedContinuation,
        pending: Option<Pending>,
        followup: bool,
        launch: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Arc<Reporter> {
        let mut reporter = Reporter::with_run_root(
            remote.to_owned(),
            link.client.clone(),
            initial,
            Some(seed),
            (link.run_root)(&key),
        );
        reporter.followup = followup;
        reporter.cancel = s.connection.child_token();
        let reporter = Arc::new(reporter);
        if let Some(p) = pending {
            let mut st = reporter.lock();
            st.project = p.project;
            st.usage_pending.extend(p.usage);
            for (key, cursor) in p.native_fences {
                st.install_native_fence(key, cursor);
            }
            drop(st);
            if p.closed {
                reporter.close(DRAIN_TIMEOUT);
            }
        }
        s.active.insert(key.clone(), reporter.clone());
        let reg = self.clone();
        let r = reporter.clone();
        let generation = s.generation;
        tauri::async_runtime::spawn(async move {
            if let Some(launch) = launch {
                let accepted = tokio::select! { biased; _ = r.cancel.cancelled() => false, result = launch => result.is_ok() };
                if !accepted {
                    r.done.cancel();
                    return;
                }
            }
            // One future owns seq allocation, network sends and usage refresh. Dropping it
            // on timeout freezes the watermark before any successor can be activated.
            tokio::select! { biased;
                _ = r.cancel.cancelled() => {},
                _ = async {
                    r.closing.cancelled().await;
                    let deadline = r.lock().deadline.expect("close deadline");
                    tokio::time::sleep_until(deadline).await;
                } => tracing::warn!(task = %r.remote_task_id, "multica transcript drain timed out; remaining messages dropped"),
                _ = run_worker(r.clone()) => {},
            }
            if !r.cancel.is_cancelled() {
                let dropped = {
                    let mut state = r.lock();
                    state.settled = true;
                    state.project.dropped_messages()
                };
                if dropped > 0 {
                    tracing::warn!(task = %r.remote_task_id, dropped, "multica transcript dropped messages");
                }
                let seed = capture_continuation(&r);
                if !r.lock().stopped {
                    let cb = link.persist.clone();
                    let snapshot = seed.clone();
                    let owner = key.clone();
                    let fence = r.cancel.clone();
                    let _ =
                        tauri::async_runtime::spawn_blocking(move || cb(&fence, &owner, &snapshot))
                            .await;
                }
                reg.settle(generation, key, &r, seed, link);
            }
            r.done.cancel();
        });
        reporter
    }
    fn settle(
        &self,
        generation: u64,
        key: RunKey,
        old: &Arc<Reporter>,
        seed: FinishedContinuation,
        link: Link,
    ) {
        let mut s = self.lock();
        if generation != s.generation || !s.active.get(&key).is_some_and(|r| Arc::ptr_eq(r, old)) {
            return;
        }
        s.active.remove(&key);
        let pending = s.pending.remove(&key);
        if old.lock().stopped {
            return;
        }
        if let Some(p) = pending {
            self.activate(
                &mut s,
                key,
                &seed.remote_task_id,
                link,
                None,
                &seed,
                Some(p),
                true,
            );
        } else {
            Self::remember(&mut s, key, seed, link);
        }
    }
    fn remember(s: &mut Entries, key: RunKey, seed: FinishedContinuation, link: Link) {
        s.ready
            .retain(|(k, b, _)| k != &key && b.remote_task_id != seed.remote_task_id);
        s.ready.push_front((key, seed, link));
        s.ready.truncate(HISTORY_LIMIT);
    }
    #[cfg(test)]
    pub(super) fn observe(&self, key: RunKey, event: &AcpUiEvent) {
        self.observe_for(&key.0, &key.1, &key.2, event);
    }
    pub(super) fn observe_for(&self, project: &str, task: &str, run: &str, event: &AcpUiEvent) {
        let mut s = self.lock();
        if s.login_pending {
            return;
        }
        if !s.active.is_empty() {
            let key = RunKey::new(project, task, run);
            if let Some(r) = s.active.get(&key) {
                let mut st = r.lock();
                if st.stopped {
                    return;
                }
                if !st.closing {
                    st.project.observe(event);
                    return;
                }
                drop(st);
                let p = s.pending.entry(key).or_default();
                p.project.observe(event);
                p.closed = false;
                return;
            }
        }
        // No allocation for an ordinary local event when no remote worker is active.
        if let Some(i) = s.ready.iter().position(|(k, seed, _)| {
            k.0 == project
                && k.1 == task
                && k.2 == run
                && !s
                    .active
                    .values()
                    .any(|r| r.remote_task_id == seed.remote_task_id)
        }) {
            let (key, seed, link) = s.ready.remove(i).unwrap();
            let r = self.activate(
                &mut s,
                key,
                &seed.remote_task_id,
                link,
                None,
                &seed,
                None,
                true,
            );
            r.lock().project.observe(event);
        }
    }
    #[cfg(test)]
    pub(super) fn restore(
        &self,
        generation: u64,
        baselines: Vec<(RunKey, FinishedContinuation)>,
        link: Option<Link>,
    ) {
        self.restore_fenced(generation, baselines, link, None);
    }
    pub(super) fn restore_fenced(
        &self,
        generation: u64,
        baselines: Vec<(RunKey, FinishedContinuation)>,
        link: Option<Link>,
        fence: Option<&CancellationToken>,
    ) {
        let Some(link) = link else {
            return;
        };
        let mut s = self.lock();
        if generation != s.generation || fence.is_some_and(CancellationToken::is_cancelled) {
            return;
        }
        for (key, seed) in baselines.into_iter().rev() {
            if s.active
                .values()
                .any(|r| r.remote_task_id == seed.remote_task_id)
                || s.active.contains_key(&key)
                || s.ready.iter().any(|(k, _, _)| k == &key)
            {
                continue;
            }
            Self::remember(&mut s, key, seed, link.clone());
        }
    }
    /// Accepting an RPC is synchronous. Capture outside both routing and reporter locks,
    /// then install only in this remote owner's still-current continuation.
    pub(super) fn native_started(
        &self,
        key: &RunKey,
        dir: impl FnOnce() -> camino::Utf8PathBuf,
        seq: u64,
    ) {
        use gold_band::config::RemoteUsageScope;
        let reporter = {
            let mut s = self.lock();
            if s.login_pending {
                return;
            }
            if let Some(r) = s.active.get(key) {
                r.clone()
            } else if let Some(i) = s
                .ready_for(key)
                .filter(|i| s.ready[*i].1.usage_scope == RemoteUsageScope::Reused)
            {
                let (_, seed, link) = s.ready.remove(i).unwrap();
                self.activate(
                    &mut s,
                    key.clone(),
                    &seed.remote_task_id,
                    link,
                    None,
                    &seed,
                    None,
                    true,
                )
            } else {
                return;
            }
        };
        let Some((attempt, cursor)) = reporter.capture_native_start(dir, seq) else {
            return;
        };
        let mut s = self.lock();
        if s.login_pending || reporter.cancel.is_cancelled() {
            return;
        }
        if let Some(r) = s.active.get(key) {
            if r.remote_task_id != reporter.remote_task_id {
                return;
            }
            let mut st = r.lock();
            if st.stopped {
                return;
            }
            if !st.settled {
                st.install_native_fence(attempt, cursor);
            } else {
                // The old snapshot is already frozen. Hand the fence to the next turn.
                drop(st);
                s.pending
                    .entry(key.clone())
                    .or_default()
                    .native_fences
                    .entry(attempt)
                    .or_insert(cursor);
            }
        } else if let Some(i) = s.ready_for(key) {
            let seed = &mut s.ready[i].1;
            if seed.remote_task_id == reporter.remote_task_id
                && seed.usage_scope == RemoteUsageScope::Reused
            {
                seed.usage_cursors.entry(attempt).or_insert(cursor);
            }
        }
    }

    pub(super) fn usage(&self, key: &RunKey, dir: &str) {
        let mut s = self.lock();
        if s.login_pending {
            return;
        }
        if let Some(p) = s.pending.get_mut(key) {
            p.usage.insert(dir.into());
            return;
        }
        if let Some(r) = s.active.get(key) {
            let mut st = r.lock();
            if st.stopped {
                return;
            }
            if !st.closing {
                st.usage_pending.insert(dir.into());
                return;
            }
            // The closing worker could already be frozen. Reconcile in its successor
            // even when cancellation emitted no further chat message.
            drop(st);
            let p = s.pending.entry(key.clone()).or_default();
            p.usage.insert(dir.into());
            p.closed = true;
        } else if let Some(i) = s.ready_for(key) {
            let (_, seed, link) = s.ready.remove(i).unwrap();
            let mut p = Pending::default();
            p.usage.insert(dir.into());
            p.closed = true;
            self.activate(
                &mut s,
                key.clone(),
                &seed.remote_task_id,
                link,
                None,
                &seed,
                Some(p),
                true,
            );
        }
    }
    pub(super) fn error(&self, key: &RunKey, msg: &str) {
        let mut s = self.lock();
        if let Some(p) = s.pending.get_mut(key) {
            p.project.push_error(msg);
            return;
        }
        if let Some(r) = s.active.get(key) {
            let mut st = r.lock();
            if !st.closing && !st.stopped {
                st.project.push_error(msg);
                r.notify.notify_one();
            }
        }
    }
    // The task mapping may outlive its claim reporter during terminal HTTP/finalization.
    // A turn only closes its own follow-up; it never terminates a live claim reporter.
    pub(super) fn close_turn(&self, key: &RunKey) {
        self.close_turn_with_error(key, None);
    }
    fn close_turn_with_error(&self, key: &RunKey, error: Option<&str>) {
        let mut s = self.lock();
        if let Some(p) = s.pending.get_mut(key) {
            if !p.closed
                && let Some(msg) = error
            {
                p.project.push_error(msg);
            }
            p.project.finalize();
            p.closed = true;
        } else if let Some(r) = s.active.get(key) {
            if r.followup {
                if let Some(msg) = error {
                    let mut st = r.lock();
                    if !st.closing && !st.stopped {
                        st.project.push_error(msg);
                    }
                }
                r.close(DRAIN_TIMEOUT);
            }
        }
    }
    /// Subscribe at the producer boundary. Only memory admission is inline; network,
    /// journal reads and persistence remain on their worker. The normal Multica bridge is async.
    pub(crate) fn subscribe_boundaries(
        &self,
        bus: &gold_band::app::observability::RuntimeLifecycleBus,
    ) {
        use gold_band::app::{RuntimeLifecycleEvent as E, observability::SubscriberMode};
        let registry = self.clone();
        bus.subscribe_named_scoped(
            "desktop.multica-transcript",
            SubscriberMode::Inline,
            Arc::new(move |delivery, event| {
                if delivery == gold_band::app::observability::TranscriptDelivery::LocalOnly {
                    return;
                }
                match event {
                    E::NodeCompleted {
                        project_id,
                        task_id,
                        run_id,
                        attempt_dir,
                        ..
                    } => {
                        registry.usage(&RunKey(project_id, task_id, run_id), &attempt_dir);
                    }
                    E::AcpTurnFinished {
                        project_id,
                        task_id,
                        run_id,
                        attempt_dir,
                        ..
                    } => {
                        let key = RunKey(project_id, task_id, run_id);
                        if let Some(dir) = attempt_dir {
                            registry.usage(&key, &dir);
                        }
                        registry.close_turn(&key);
                    }
                    E::RunCompleted {
                        project_id,
                        task_id,
                        run_id,
                        outcome,
                        node_label,
                        ..
                    } => {
                        let error = (outcome != gold_band::domain::RunOutcome::Success)
                            .then_some(node_label.as_str());
                        registry.close_turn_with_error(&RunKey(project_id, task_id, run_id), error);
                    }
                    _ => {}
                }
            }),
        );
    }
    pub(super) fn close(&self, key: &RunKey, timeout: Duration) -> Option<CancellationToken> {
        let s = self.lock();
        let r = s.active.get(key)?;
        r.close(timeout);
        Some(r.done.clone())
    }
    pub(crate) fn forget_completed(&self, row: &gold_band::config::RemoteCompletedTask) {
        let mut s = self.lock();
        let key = RunKey::new(&row.local_project_id, &row.local_task_id, &row.local_run_id);
        s.ready
            .retain(|(k, seed, _)| !(k == &key && seed.remote_task_id == row.remote_task_id));
        if s.active.get(&key).is_some_and(|r| {
            r.remote_task_id == row.remote_task_id && (r.followup || r.lock().closing)
        }) {
            let r = s.active.remove(&key).unwrap();
            r.lock().settled = true;
            r.cancel.cancel();
            s.pending.remove(&key);
        }
    }
    #[cfg(test)]
    pub(super) fn active(&self, key: &RunKey) -> Option<Arc<Reporter>> {
        self.lock().active.get(key).cloned()
    }
    #[cfg(test)]
    pub(super) fn baseline(&self, key: &RunKey) -> Option<FinishedContinuation> {
        self.lock()
            .ready
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, s, _)| s.clone())
    }
}
