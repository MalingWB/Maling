//! Transient routing only. A closing owner remains registered until its worker can no
//! longer allocate seq; during that interval the next turn projects without allocating seq.
use super::model::DRAIN_TIMEOUT;
use super::projector::Projector;
#[cfg(test)]
use super::reporter::UsageClaim;
use super::reporter::{
    ClientProvider, FinishedContinuation, Reporter, capture_continuation, run_worker,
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
    // Disk watermarks have no claim-bound Runtime. They can mirror history, never send.
    pub runtime_id: Option<String>,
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
// Only a proved parent on the same RunKey can be displaced by a retry. While its
// child is provisional the parent remains recoverable, even if its worker settles.
enum WorkerRoute {
    Current,
    Retiring(Option<super::reporter::UsageCeiling>),
}
struct PreviousRoute {
    key: RunKey,
    worker: Arc<Reporter>,
    pending: Option<Pending>,
    settled: Option<(FinishedContinuation, Link)>,
    committed: bool,
}
#[derive(Default)]
struct Entries {
    generation: u64,
    connection: CancellationToken,
    // Ready rows can be retired during login's state transaction, but cannot send until settings commit.
    login_pending: bool,
    active: HashMap<RunKey, Arc<Reporter>>,
    previous: HashMap<String, PreviousRoute>,
    ready: VecDeque<(RunKey, FinishedContinuation, Link)>,
    pending: HashMap<RunKey, Pending>,
}
impl Entries {
    #[cfg(test)]
    fn owns_reporter(&self, key: &RunKey, worker: &Arc<Reporter>) -> bool {
        !self.login_pending
            && !self.connection.is_cancelled()
            && self.active.get(key).is_some_and(|r| Arc::ptr_eq(r, worker))
            && !worker.continuation.is_cancelled()
            && !worker.lock().stopped()
    }

    // Both routed and draining workers own their remote sequence until settle.
    fn owns_remote(&self, remote: &str) -> bool {
        self.previous.contains_key(remote)
            || self.active.values().any(|r| r.remote_task_id == remote)
    }
    fn ready_for(&self, project: &str, task: &str, run: &str) -> Option<usize> {
        self.ready.iter().position(|(key, seed, link)| {
            link.runtime_id.is_some()
                && key.0 == project
                && key.1 == task
                && key.2 == run
                && !self.owns_remote(&seed.remote_task_id)
        })
    }
}
#[derive(Default, Clone)]
pub struct TranscriptRegistry(Arc<Mutex<Entries>>);
#[cfg(test)]
/// Admit synchronous producer events immediately, but do not allocate a sequence or send
/// until the launcher actually accepts the run. Dropping the guard rolls back only its owner.
#[must_use]
pub(crate) struct ClaimAdmission {
    registry: TranscriptRegistry,
    key: RunKey,
    worker: Arc<Reporter>,
    start: Option<tokio::sync::oneshot::Sender<()>>,
    parent: Option<String>,
}
#[cfg(test)]
impl ClaimAdmission {
    pub(crate) fn reject_start(&self) {
        self.registry.revoke(
            &self.worker.remote_task_id,
            &self.key,
            DRAIN_TIMEOUT,
            None,
            |s| {
                s.active
                    .get(&self.key)
                    .is_some_and(|r| Arc::ptr_eq(r, &self.worker))
            },
        );
        // The start sender has never been released: there is no allocated batch to drain.
        self.worker.cancel.cancel();
    }

    pub(crate) fn commit(self) {
        self.try_commit();
    }

    /// A synchronous terminal event may already have requested a normal drain. Only
    /// revocation, replacement, or a lost launch receiver invalidates this handoff.
    pub(crate) fn try_commit(mut self) -> bool {
        let mut s = self.registry.lock();
        if !s.owns_reporter(&self.key, &self.worker) {
            return false;
        }
        if self.start.take().unwrap().send(()).is_err() {
            self.rollback(&mut s);
            return false;
        }
        if let Some(parent) = self.parent.as_ref()
            && let Some(previous) = s.previous.get_mut(parent)
        {
            if previous.settled.is_some() {
                s.previous.remove(parent);
            } else {
                previous.committed = true;
                previous.worker.close(DRAIN_TIMEOUT);
            }
        }
        s.ready.retain(|(k, seed, _)| {
            k != &self.key && seed.remote_task_id != self.worker.remote_task_id
        });
        true
    }

    fn rollback(&self, s: &mut Entries) {
        if s.active
            .get(&self.key)
            .is_some_and(|r| Arc::ptr_eq(r, &self.worker))
        {
            s.active.remove(&self.key);
            s.pending.remove(&self.key);
            if let Some(parent) = self.parent.as_ref()
                && s.previous
                    .get(parent)
                    .is_some_and(|p| !p.worker.continuation.is_cancelled())
                && let Some(previous) = s.previous.remove(parent)
            {
                if let Some((seed, link)) = previous.settled {
                    if !previous.worker.lock().stopped() {
                        TranscriptRegistry::remember(s, self.key.clone(), seed, link);
                    }
                } else {
                    previous.worker.lock().usage_ceiling = None;
                    s.active.insert(self.key.clone(), previous.worker);
                    if let Some(p) = previous.pending {
                        s.pending.insert(self.key.clone(), p);
                    }
                }
            }
        }
        // Revoked while launch was provisional: its gated worker will never enter settle.
        if s.previous
            .get(&self.worker.remote_task_id)
            .is_some_and(|p| Arc::ptr_eq(&p.worker, &self.worker))
        {
            s.previous.remove(&self.worker.remote_task_id);
            // A displaced parent cannot resume producing, but retains its original drain deadline.
            if let Some(id) = self.parent.as_ref()
                && let Some(parent) = s.previous.get_mut(id)
            {
                if parent.settled.is_some() {
                    s.previous.remove(id);
                } else {
                    parent.pending = None;
                    parent.committed = true;
                    parent.worker.close(DRAIN_TIMEOUT);
                }
            }
        }
        self.worker.cancel.cancel();
    }
}
#[cfg(test)]
impl Drop for ClaimAdmission {
    fn drop(&mut self) {
        if self.start.is_some() {
            self.rollback(&mut self.registry.lock());
        }
    }
}
// Called in the existing state transaction, after in-memory admission has been sealed.
#[cfg(test)]
fn discard_saved(
    state: &mut gold_band::config::StateConfig,
    config: &gold_band::config::RuntimeConfig,
    remote: &str,
    key: Option<&RunKey>,
) -> bool {
    let Some(origin) = super::reporter::origin(config) else {
        return false;
    };
    if state.remote_transcript_origin.as_ref() != Some(&origin) {
        return false;
    }
    state
        .remote_transcript_continuity
        .as_mut()
        .is_some_and(|map| {
            if key
                .is_some_and(|k| map.get(remote).and_then(|s| s.owner.as_ref()) != Some(&k.owner()))
            {
                return false;
            }
            map.remove(remote).is_some()
        })
}

// One future owns seq allocation, network sends and usage refresh. Dropping it
// on timeout freezes the watermark before any successor can be activated.
async fn drive_reporter(r: &Arc<Reporter>) {
    tokio::select! { biased;
        _ = r.cancel.cancelled() => {},
        _ = async {
            r.closing.cancelled().await;
            let deadline = r.lock().deadline.expect("close deadline");
            tokio::time::sleep_until(deadline).await;
        } => tracing::warn!(task = %r.remote_task_id, "multica transcript drain timed out; remaining messages dropped"),
        _ = run_worker(r.clone()) => {},
    }
    let dropped = {
        let mut state = r.lock();
        state.settled = true;
        state.project.dropped_messages()
    };
    if dropped > 0 {
        tracing::warn!(task = %r.remote_task_id, dropped, "multica transcript dropped messages");
    }
}

impl TranscriptRegistry {
    /// A managed task owns a fresh local Run and an exclusive claim. Give its
    /// producer a private handle, never a display-ID route or a follow-up seed.
    /// Resetting the login cancels its worker like every other producer.
    pub(in crate::multica) fn managed(
        &self,
        generation: u64,
        remote: &str,
        runtime_id: &str,
        client: ClientProvider,
        reporting_stop: CancellationToken,
        initial: &str,
        root: camino::Utf8PathBuf,
    ) -> Option<super::reporter::ManagedTranscript> {
        let cancel = {
            let state = self.lock();
            if runtime_id.trim().is_empty()
                || reporting_stop.is_cancelled()
                || state.login_pending
                || state.generation != generation
                || state.owns_remote(remote)
            {
                return None;
            }
            state.connection.child_token()
        };
        // None can mean a contended registration read. Drop that batch, then
        // recheck the same pinned provider; only an explicit stop is permanent.
        let mut reporter =
            Reporter::with_run_root(remote.into(), runtime_id, client, Some(initial), None, root);
        reporter.lock().reporting_stop = reporting_stop;
        reporter.continuation = cancel.child_token();
        reporter.cancel = cancel;
        let reporter = Arc::new(reporter);
        let worker = reporter.clone();
        tauri::async_runtime::spawn(async move {
            drive_reporter(&worker).await;
            worker.done.cancel();
        });
        Some(super::reporter::ManagedTranscript(reporter))
    }

    #[cfg(test)]
    pub(crate) fn discard_invalidated(
        &self,
        state: &mut gold_band::config::StateConfig,
        config: &gold_band::config::RuntimeConfig,
        generation: u64,
        remote: &str,
        (project, task, run): (&str, &str, &str),
    ) -> bool {
        self.connection(generation)
            .is_some_and(|fence| !fence.is_cancelled())
            && discard_saved(
                state,
                config,
                remote,
                Some(&RunKey::new(project, task, run)),
            )
    }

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
    pub(in crate::multica) fn admit_loopback_fixture(
        &self,
        client: crate::multica::client::MulticaClient,
        root: camino::Utf8PathBuf,
    ) -> ClaimAdmission {
        let link = Link {
            runtime_id: Some("runtime".into()),
            run_root: Arc::new(move |_| root.clone()),
            client: Arc::new(move || Some(client.clone())),
            persist: Arc::new(|_, _, _| {}),
        };
        self.admit_claim(
            0,
            RunKey::new("p", "t", "r"),
            "remote",
            link,
            None,
            UsageClaim::Fresh,
            None,
        )
        .unwrap()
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
        if let Ok(guard) = self.admit_claim(generation, key, remote, link, initial, claim, None) {
            guard.commit();
        }
    }
    #[cfg(test)]
    pub(super) fn admit_claim(
        &self,
        generation: u64,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
        claim: UsageClaim,
        parent: Option<&str>,
    ) -> Result<ClaimAdmission, crate::multica::error::MulticaError> {
        self.try_admit_claim(generation, key, remote, link, initial, claim, parent, false)
            .map(|claim| claim.expect("new claim has no prior baseline requirement"))
    }

    #[cfg(test)]
    pub(super) fn try_admit_claim(
        &self,
        generation: u64,
        key: RunKey,
        remote: &str,
        link: Link,
        initial: Option<&str>,
        claim: UsageClaim,
        parent: Option<&str>,
        require_seed: bool,
    ) -> Result<Option<ClaimAdmission>, crate::multica::error::MulticaError> {
        use crate::multica::error::MulticaError;
        let mut s = self.lock();
        if generation != s.generation || s.login_pending {
            return Err(MulticaError::ConnectCancelled);
        }
        if s.owns_remote(remote) {
            return Err(MulticaError::ClaimConflict);
        }
        if require_seed
            && !s
                .ready
                .iter()
                .any(|(_, seed, _)| seed.remote_task_id == remote)
        {
            return Ok(None); // Explicitly recognized redelivery; unknown sequence must not start at one.
        }
        let mut ceiling_input = None;
        let parent = if let Some(old) = s.active.get(&key).cloned() {
            if parent != Some(old.remote_task_id.as_str()) {
                return Err(MulticaError::ClaimConflict);
            }
            let id = old.remote_task_id.clone();
            let pending = s.pending.remove(&key);
            let mut dirs = old.outstanding_usage_dirs();
            if let Some(p) = pending.as_ref() {
                dirs.extend(p.usage.iter().cloned());
            }
            ceiling_input = Some((old.clone(), dirs));
            s.previous.insert(
                id.clone(),
                PreviousRoute {
                    key: key.clone(),
                    worker: old,
                    pending,
                    settled: None,
                    committed: false,
                },
            );
            Some(id)
        } else {
            None
        };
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
        let mut restored_seed = None;
        if let Some((prior, known, _)) = s
            .ready
            .iter()
            .find(|(_, known, _)| known.remote_task_id == remote)
        {
            if prior == &key {
                restored_seed = Some(known.clone());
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
            restored_seed.as_ref().unwrap_or(&seed),
            None,
            false,
            Some(rx),
            WorkerRoute::Current,
        );
        let admission = ClaimAdmission {
            registry: self.clone(),
            key,
            worker,
            start: Some(tx),
            parent,
        };
        drop(s);
        if let Some((old, dirs)) = ceiling_input {
            let ceiling = old.handoff_ceiling(dirs, &seed.usage_cursors);
            let s = self.lock();
            // A parent may have settled to its follow-up during EOF capture. Install
            // the same cutoff on that exact parent lineage before exposing the launcher.
            if s.generation == generation
                && s.active
                    .get(&admission.key)
                    .is_some_and(|r| Arc::ptr_eq(r, &admission.worker))
                && let Some(p) = s.previous.get(&old.remote_task_id)
            {
                p.worker.lock().usage_ceiling = Some(ceiling);
            }
        }
        Ok(Some(admission))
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
        self.activate_gated(
            s,
            key,
            remote,
            link,
            initial,
            seed,
            pending,
            followup,
            None,
            WorkerRoute::Current,
        )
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
        route: WorkerRoute,
    ) -> Arc<Reporter> {
        let mut reporter = Reporter::with_run_root(
            remote.to_owned(),
            link.runtime_id
                .as_deref()
                .expect("only bound routes activate"),
            link.client.clone(),
            initial,
            Some(seed),
            (link.run_root)(&key),
        );
        reporter.followup = followup;
        reporter.cancel = s.connection.child_token();
        reporter.continuation = reporter.cancel.child_token();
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
        match route {
            WorkerRoute::Current => {
                s.active.insert(key.clone(), reporter.clone());
            }
            WorkerRoute::Retiring(ceiling) => {
                reporter.lock().usage_ceiling = ceiling;
            }
        }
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
            drive_reporter(&r).await;
            if !r.cancel.is_cancelled() {
                let seed = capture_continuation(&r);
                if !r.lock().stopped() && !r.continuation.is_cancelled() {
                    let cb = link.persist.clone();
                    let snapshot = seed.clone();
                    let owner = key.clone();
                    let fence = r.continuation.clone();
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
        if generation != s.generation {
            return;
        }
        if !s.active.get(&key).is_some_and(|r| Arc::ptr_eq(r, old)) {
            if !s
                .previous
                .get(&old.remote_task_id)
                .is_some_and(|p| Arc::ptr_eq(&p.worker, old))
            {
                return;
            }
            let mut previous = s.previous.remove(&old.remote_task_id).unwrap();
            if old.continuation.is_cancelled() {
                return;
            }
            // Pre-cutover pending events belong to the parent. Its follow-up reuses the
            // parent's frozen seq/cursors and never takes the child's event route.
            if let Some(mut pending) = previous.pending.take().filter(|_| !old.lock().stopped()) {
                pending.closed |= previous.committed;
                previous.worker = self.activate_gated(
                    &mut s,
                    key,
                    &old.remote_task_id,
                    link,
                    None,
                    &seed,
                    Some(pending),
                    true,
                    None,
                    WorkerRoute::Retiring(old.lock().usage_ceiling.clone()),
                );
            } else if previous.committed {
                return;
            } else {
                previous.settled = Some((seed, link));
            }
            s.previous.insert(old.remote_task_id.clone(), previous);
            return;
        }
        s.active.remove(&key);
        let pending = s.pending.remove(&key);
        if old.lock().stopped() {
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
        let mut context = super::projector::test_context();
        context.task_id = key.1;
        context.run_id = key.2;
        self.observe_for(&key.0, &context, event);
    }
    pub(super) fn observe_for(
        &self,
        project: &str,
        context: &gold_band::app::AcpLiveEventContext,
        event: &AcpUiEvent,
    ) {
        let (task, run) = (context.task_id.as_str(), context.run_id.as_str());
        let mut s = self.lock();
        if s.login_pending {
            return;
        }
        if !s.active.is_empty() {
            let key = RunKey::new(project, task, run);
            if let Some(r) = s.active.get(&key) {
                let mut st = r.lock();
                if st.stopped() {
                    return;
                }
                if !st.closing {
                    st.project.observe_for(context, event);
                    return;
                }
                drop(st);
                let p = s.pending.entry(key).or_default();
                p.project.observe_for(context, event);
                p.closed = false;
                return;
            }
        }
        // No allocation for an ordinary local event when no remote worker is active.
        if let Some(i) = s.ready_for(project, task, run) {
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
            r.lock().project.observe_for(context, event);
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
            if s.owns_remote(&seed.remote_task_id)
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
                .ready_for(&key.0, &key.1, &key.2)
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
            if st.stopped() {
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
        } else if let Some(i) = s.ready_for(&key.0, &key.1, &key.2) {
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
            if st.stopped() {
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
        } else if let Some(i) = s.ready_for(&key.0, &key.1, &key.2) {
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
            if !st.closing && !st.stopped() {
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
                    if !st.closing && !st.stopped() {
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
    /// Unlike normal completion, invalidation seals only the verified connection and execution.
    #[cfg(test)]
    pub(crate) fn remote_invalidated(
        &self,
        generation: u64,
        remote: &str,
        (project, task, run): (&str, &str, &str),
        error: Option<&str>,
    ) {
        self.revoke(
            remote,
            &RunKey::new(project, task, run),
            DRAIN_TIMEOUT,
            error,
            |s| s.generation == generation,
        );
    }

    #[cfg(test)]
    fn revoke(
        &self,
        remote: &str,
        key: &RunKey,
        timeout: Duration,
        error: Option<&str>,
        current: impl FnOnce(&Entries) -> bool,
    ) -> Option<CancellationToken> {
        let mut s = self.lock();
        if !current(&s) {
            return None;
        }
        s.ready
            .retain(|(k, seed, _)| seed.remote_task_id != remote || k != key);
        let retiring = if let Some(p) = s.previous.get_mut(remote).filter(|p| &p.key == key) {
            if p.settled.is_some() {
                s.previous.remove(remote);
                return None;
            }
            p.pending = None;
            p.committed = true;
            p.worker.clone()
        } else {
            if s.active.get(key)?.remote_task_id != remote {
                return None;
            }
            let worker = s.active.remove(key)?;
            s.pending.remove(key);
            s.ready.retain(|(k, _, _)| k != key);
            // Keep sequence ownership until this worker exits, but remove it from all producer routes.
            s.previous.insert(
                remote.into(),
                PreviousRoute {
                    key: key.clone(),
                    worker: worker.clone(),
                    pending: None,
                    settled: None,
                    committed: true,
                },
            );
            worker
        };
        if !retiring.continuation.is_cancelled() {
            let mut st = retiring.lock();
            retiring.continuation.cancel();
            if !st.closing
                && !st.stopped()
                && let Some(message) = error
            {
                st.project.push_error(message);
            }
        }
        retiring.close(timeout);
        Some(retiring.done.clone())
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
        if s.previous
            .get(&row.remote_task_id)
            .is_some_and(|p| p.key == key && (p.worker.followup || p.worker.lock().closing))
        {
            let previous = s.previous.remove(&row.remote_task_id).unwrap();
            previous.worker.cancel.cancel();
        }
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

#[cfg(test)]
mod claim_reporter_tests {
    use super::*;

    #[tokio::test]
    async fn closing_parent_pending_keeps_its_remote_and_sequence_across_retry_decision() {
        use crate::multica::client::{test_client, tests::mock_http_responses};
        for commit in [false, true] {
            for settle_first in [false, true] {
                let reg = TranscriptRegistry::default();
                let key = RunKey::new("project", "task", "run");
                let (url, server) = mock_http_responses(vec![
                    (200, super::super::REPORT_OK);
                    if commit { 3 } else { 2 }
                ]);
                let client = test_client(url);
                // Freeze the real parent worker between its watermark snapshot and registry settle.
                let (entered, wait) = tokio::sync::oneshot::channel();
                let (release, gate) = std::sync::mpsc::channel();
                let gate = Mutex::new(Some((entered, gate)));
                let link = Link {
                    runtime_id: Some("runtime".into()),
                    run_root: Arc::new(|_| camino::Utf8PathBuf::new()),
                    client: Arc::new(move || Some(client.clone())),
                    persist: Arc::new(move |_, _, seed| {
                        if seed.remote_task_id == "parent"
                            && let Some((entered, gate)) = gate.lock().unwrap().take()
                        {
                            entered.send(()).unwrap();
                            gate.recv_timeout(Duration::from_secs(10)).unwrap();
                        }
                    }),
                };
                reg.register(0, key.clone(), "parent", link.clone(), None);
                reg.error(&key, "parent first");
                let done = reg.close(&key, DRAIN_TIMEOUT).unwrap();
                tokio::time::timeout(DRAIN_TIMEOUT, wait)
                    .await
                    .unwrap()
                    .unwrap();
                let mut event = gold_band::acp::events::normalize_session_update(
                    1,
                    None,
                    &serde_json::json!({"sessionUpdate":"user_message_chunk"}),
                );
                event.kind = "userTextDelta".into();
                event.content = Some("parent pending".into());
                event.raw =
                    Some(serde_json::json!({"source":"goldBandPrompt","originalUserText":true}));
                reg.observe(key.clone(), &event);
                assert!(
                    reg.admit_claim(
                        0,
                        key.clone(),
                        "child",
                        link.clone(),
                        None,
                        UsageClaim::Reused(None),
                        Some("unrelated")
                    )
                    .is_err()
                );
                let child = reg
                    .admit_claim(
                        0,
                        key.clone(),
                        "child",
                        link,
                        None,
                        UsageClaim::Reused(None),
                        Some("parent"),
                    )
                    .unwrap();
                reg.error(&key, "child first");
                if settle_first {
                    release.send(()).unwrap();
                    tokio::time::timeout(DRAIN_TIMEOUT, done.cancelled())
                        .await
                        .unwrap();
                }
                if commit {
                    child.commit()
                } else {
                    drop(child)
                }
                if !settle_first {
                    release.send(()).unwrap();
                    tokio::time::timeout(DRAIN_TIMEOUT, done.cancelled())
                        .await
                        .unwrap();
                }
                assert_eq!(
                    reg.active(&key).unwrap().remote_task_id,
                    if commit { "child" } else { "parent" }
                );
                let current = reg.close(&key, DRAIN_TIMEOUT).unwrap();
                tokio::time::timeout(DRAIN_TIMEOUT, current.cancelled())
                    .await
                    .unwrap();
                let requests = tokio::task::spawn_blocking(move || server.join().unwrap())
                    .await
                    .unwrap();
                let mut delivered = Vec::new();
                for request in requests {
                    let (headers, body) = request.split_once("\r\n\r\n").unwrap();
                    let path = headers.split_whitespace().nth(1).unwrap().to_owned();
                    let body: serde_json::Value = serde_json::from_str(body).unwrap();
                    assert_eq!(body["runtime_id"], "runtime");
                    for message in body["messages"].as_array().unwrap() {
                        delivered.push((
                            path.clone(),
                            message["seq"].as_i64().unwrap(),
                            message["content"].as_str().unwrap().to_owned(),
                        ));
                    }
                }
                delivered.sort();
                let mut expected = vec![
                    (
                        "/api/daemon/tasks/parent/report".to_owned(),
                        1,
                        "parent first".to_owned(),
                    ),
                    (
                        "/api/daemon/tasks/parent/report".to_owned(),
                        2,
                        "parent pending".to_owned(),
                    ),
                ];
                if commit {
                    expected.insert(
                        0,
                        (
                            "/api/daemon/tasks/child/report".to_owned(),
                            1,
                            "child first".to_owned(),
                        ),
                    );
                }
                assert_eq!(
                    delivered, expected,
                    "commit={commit} settle_first={settle_first}"
                );
                reg.reset(1);
            }
        }
    }

    #[tokio::test]
    async fn start_authority_rejected_child_does_not_abort_confirmed_parent_batch() {
        let registry = TranscriptRegistry::default();
        let key = RunKey::new("project", "task", "run");
        let link = Link {
            runtime_id: Some("runtime".into()),
            run_root: Arc::new(|_| camino::Utf8PathBuf::new()),
            client: Arc::new(|| None),
            persist: Arc::new(|_, _, _| {}),
        };
        let parent = registry
            .admit_claim(
                0,
                key.clone(),
                "parent",
                link.clone(),
                Some("accepted"),
                UsageClaim::Fresh,
                None,
            )
            .unwrap();
        let worker = parent.worker.clone();
        parent.commit();
        let child = registry
            .admit_claim(
                0,
                key.clone(),
                "child",
                link,
                Some("unconfirmed"),
                UsageClaim::Reused(None),
                Some("parent"),
            )
            .unwrap();
        child.reject_start();
        drop(child);
        assert!(registry.active(&key).is_none());
        assert!(!worker.cancel.is_cancelled());
        tokio::time::timeout(DRAIN_TIMEOUT, worker.done.cancelled())
            .await
            .unwrap();
        assert_eq!(capture_continuation(&worker).last_seq, 1);
    }

    #[tokio::test]
    async fn old_claim_drain_does_not_close_same_locator_child_reporter() {
        let registry = TranscriptRegistry::default();
        let key = RunKey::new("project", "local-task", "local-run");
        let link = Link {
            runtime_id: Some("runtime".into()),
            run_root: Arc::new(|_| camino::Utf8PathBuf::new()),
            client: Arc::new(|| None),
            persist: Arc::new(|_, _, _| {}),
        };
        let parent = registry
            .admit_claim(
                0,
                key.clone(),
                "parent",
                link.clone(),
                None,
                UsageClaim::Fresh,
                None,
            )
            .unwrap();
        let parent_worker = parent.worker.clone();
        parent.commit();
        let admit_child = || {
            registry
                .admit_claim(
                    0,
                    key.clone(),
                    "child",
                    link.clone(),
                    None,
                    UsageClaim::Reused(None),
                    Some("parent"),
                )
                .expect("a valid retry must get its own reporter while the parent is still active")
        };
        registry.error(&key, "parent before tentative handoff");
        let rejected = admit_child();
        registry.error(&key, "aborted child event");
        drop(rejected);
        assert!(Arc::ptr_eq(&registry.active(&key).unwrap(), &parent_worker));
        assert!(!parent_worker.cancel.is_cancelled());
        registry.error(&key, "parent after rollback");
        let child = admit_child();
        let child_worker = child.worker.clone();
        registry.error(&key, "child before launch returned");
        child.commit();
        let locator = (key.0.as_str(), key.1.as_str(), key.2.as_str());
        registry.remote_invalidated(0, "parent", locator, None);
        tokio::time::timeout(DRAIN_TIMEOUT, parent_worker.done.cancelled())
            .await
            .unwrap();
        assert!(parent_worker.closing.is_cancelled());
        assert!(!child_worker.closing.is_cancelled());
        assert!(Arc::ptr_eq(&registry.active(&key).unwrap(), &child_worker));
        registry.remote_invalidated(0, "child", locator, None);
        tokio::time::timeout(DRAIN_TIMEOUT, child_worker.done.cancelled())
            .await
            .unwrap();
        assert_eq!(capture_continuation(&parent_worker).last_seq, 2);
        assert_eq!(capture_continuation(&child_worker).last_seq, 1);
        registry.reset(1);
    }
}
