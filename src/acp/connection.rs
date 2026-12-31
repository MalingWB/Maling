use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::ChildStdin;
use std::sync::{
    Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use camino::{Utf8Path, Utf8PathBuf};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::acp::adapter::{AdapterLaunchMode, ResolvedAcpAdapter, spawn_adapter_for_provider};
use crate::acp::elicitation::cancel_pending_elicitation_requests_if;
use crate::acp::events::{
    AcpLatestTurnStatus, AcpLifecycleHeader, append_raw_frame, current_timestamp,
    persist_session_terminal_if_current, read_lifecycle_header_snapshot,
};
mod shutdown;
use crate::acp::interaction::AcpPromptInteractionIdentity;
use crate::acp::permission::cancel_pending_permission_requests_if;
use crate::config::AcpAdapterConfig;
use crate::process::{ManagedProcessGroup, PROCESS_GROUP_TERMINATION_GRACE};
pub use shutdown::ConnectionCloseOutcome;

const CLOSE_RAW_MAX_SIZE: u64 = 5 * 1024 * 1024;
const CLOSE_RAW_TARGET_SIZE: u64 = 4 * 1024 * 1024;
const SESSION_ROUTE_MAX_BYTES: usize = 4 * 1024 * 1024;
const SESSION_ROUTE_MAX_FRAMES: usize = 256;
const SESSION_ROUTE_INGRESS_HARD_MAX_BYTES: usize = 64 * 1024 * 1024;
const SESSION_ROUTE_INGRESS_HARD_MAX_FRAMES: usize = 16_384;
const UNROUTED_WARNING_INTERVAL: Duration = Duration::from_secs(60);
const EARLY_SESSION_FRAME_TTL: Duration = Duration::from_secs(5);
pub(super) const EARLY_SESSION_FRAME_MAX_BYTES: usize = 1024 * 1024;
pub(super) const EARLY_SESSION_FRAME_MAX_FRAMES: usize = 64;
const SUBAGENT_ROUTE_MAX_CHILDREN: usize = 1_024;
const STDERR_READ_BUFFER_SIZE: usize = 4096;
const STDERR_LINE_MAX_BYTES: usize = 16 * 1024;
const STDERR_RAW_PREVIEW_BYTES: usize = 256;
const STDERR_FAILURE_MAX_CHARS: usize = 2_000;
pub(crate) const STDERR_FAILURE_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const CONNECTION_DIAGNOSTIC_REQUEST_LIMIT: usize = 8;
static NEXT_CONNECTION_GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_SESSION_ROUTE_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRouteWatermark {
    route_generation: u64,
    sequence: u64,
    closed: bool,
}

impl SessionRouteWatermark {
    pub fn route_generation(self) -> u64 {
        self.route_generation
    }

    pub fn sequence(self) -> u64 {
        self.sequence
    }

    pub fn is_closed(self) -> bool {
        self.closed
    }
}

#[derive(Debug)]
struct SessionRouteFrame {
    value: Value,
    bytes: usize,
    sequence: u64,
    received_at: Instant,
}

#[derive(Debug)]
pub(crate) struct SessionObservedFrame {
    pub(crate) value: Value,
    pub(crate) bytes: usize,
    pub(crate) sequence: u64,
    pub(crate) received_at: Instant,
}

impl From<SessionRouteFrame> for SessionObservedFrame {
    fn from(frame: SessionRouteFrame) -> Self {
        Self {
            value: frame.value,
            bytes: frame.bytes,
            sequence: frame.sequence,
            received_at: frame.received_at,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionQueueHighWatermarks {
    pub(crate) ingress_frames: usize,
    pub(crate) ingress_bytes: usize,
    pub(crate) pump_frames: usize,
    pub(crate) pump_bytes: usize,
}

#[derive(Debug)]
struct EarlySessionFrame {
    value: Value,
    bytes: usize,
    received_at: Instant,
}

#[derive(Debug, Default)]
struct EarlySessionFrames {
    by_session: HashMap<String, VecDeque<EarlySessionFrame>>,
    // One entry per in-flight restore on this connection. Activity is sticky
    // even when the corresponding payload is rejected, expires or is evicted.
    restore_activity: HashMap<String, bool>,
    total_bytes: usize,
    total_frames: usize,
}

impl EarlySessionFrames {
    fn mark_restore_activity(&mut self, session_id: &str) {
        if let Some(observed) = self.restore_activity.get_mut(session_id) {
            *observed = true;
        }
    }

    fn push(&mut self, session_id: &str, value: Value, bytes: usize, now: Instant) -> bool {
        self.mark_restore_activity(session_id);
        self.purge_expired(now);
        if bytes > EARLY_SESSION_FRAME_MAX_BYTES {
            return false;
        }
        while self.total_frames >= EARLY_SESSION_FRAME_MAX_FRAMES
            || self.total_bytes.saturating_add(bytes) > EARLY_SESSION_FRAME_MAX_BYTES
        {
            if !self.evict_oldest() {
                break;
            }
        }
        self.by_session
            .entry(session_id.to_string())
            .or_default()
            .push_back(EarlySessionFrame {
                value,
                bytes,
                received_at: now,
            });
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.total_frames = self.total_frames.saturating_add(1);
        true
    }

    fn take(&mut self, session_id: &str, now: Instant) -> Vec<EarlySessionFrame> {
        // A route (including a child alias) may take ownership and disappear
        // again before the failed RPC is observed by its caller.
        self.mark_restore_activity(session_id);
        self.purge_expired(now);
        let Some(frames) = self.by_session.remove(session_id) else {
            return Vec::new();
        };
        let mut drained = Vec::with_capacity(frames.len());
        for frame in frames {
            self.total_bytes = self.total_bytes.saturating_sub(frame.bytes);
            self.total_frames = self.total_frames.saturating_sub(1);
            drained.push(frame);
        }
        drained
    }

    fn remove(&mut self, session_id: &str) {
        let _ = self.take(session_id, Instant::now());
    }

    fn purge_expired(&mut self, now: Instant) {
        let session_ids = self.by_session.keys().cloned().collect::<Vec<_>>();
        for session_id in session_ids {
            let mut remove_session = false;
            if let Some(frames) = self.by_session.get_mut(&session_id) {
                while frames.front().is_some_and(|frame| {
                    now.duration_since(frame.received_at) >= EARLY_SESSION_FRAME_TTL
                }) {
                    if let Some(expired) = frames.pop_front() {
                        self.total_bytes = self.total_bytes.saturating_sub(expired.bytes);
                        self.total_frames = self.total_frames.saturating_sub(1);
                    }
                }
                remove_session = frames.is_empty();
            }
            if remove_session {
                self.by_session.remove(&session_id);
            }
        }
    }

    fn evict_oldest(&mut self) -> bool {
        let oldest_session = self
            .by_session
            .iter()
            .filter_map(|(session_id, frames)| {
                frames
                    .front()
                    .map(|frame| (session_id.clone(), frame.received_at))
            })
            .min_by_key(|(_, received_at)| *received_at)
            .map(|(session_id, _)| session_id);
        let Some(session_id) = oldest_session else {
            return false;
        };
        let mut remove_session = false;
        if let Some(frames) = self.by_session.get_mut(&session_id) {
            if let Some(frame) = frames.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(frame.bytes);
                self.total_frames = self.total_frames.saturating_sub(1);
            }
            remove_session = frames.is_empty();
        }
        if remove_session {
            self.by_session.remove(&session_id);
        }
        true
    }
}

#[derive(Debug, Default)]
struct SessionRouteState {
    queue: VecDeque<SessionRouteFrame>,
    pending_model_options: Option<Value>,
    queued_bytes: usize,
    last_enqueued_sequence: u64,
    high_water_bytes: usize,
    high_water_frames: usize,
    closed: bool,
    receiver_alive: bool,
}

#[derive(Debug)]
struct SessionRouteInner {
    generation: u64,
    session_cwd: OnceLock<Utf8PathBuf>,
    state: Mutex<SessionRouteState>,
    not_full: Condvar,
    not_empty: Condvar,
}

impl SessionRouteInner {
    fn new() -> Self {
        Self {
            generation: NEXT_SESSION_ROUTE_GENERATION.fetch_add(1, Ordering::Relaxed),
            session_cwd: OnceLock::new(),
            state: Mutex::new(SessionRouteState {
                receiver_alive: true,
                ..SessionRouteState::default()
            }),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
        }
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
        }
        self.not_full.notify_all();
        self.not_empty.notify_all();
    }
}

#[derive(Clone)]
struct SessionRouteSender {
    inner: Arc<SessionRouteInner>,
    adapter_id: String,
    session_id: String,
}

impl SessionRouteSender {
    #[cfg(test)]
    fn send(&self, value: Value, bytes: usize) -> bool {
        self.send_at(value, bytes, Instant::now())
    }

    fn send_at(&self, value: Value, bytes: usize, received_at: Instant) -> bool {
        let Ok(mut state) = self.inner.state.lock() else {
            return false;
        };
        if state.closed || !state.receiver_alive {
            return false;
        }
        let exceeds_hard_limit = !state.queue.is_empty()
            && (state.queue.len() >= SESSION_ROUTE_INGRESS_HARD_MAX_FRAMES
                || state.queued_bytes.saturating_add(bytes) > SESSION_ROUTE_INGRESS_HARD_MAX_BYTES);
        if exceeds_hard_limit {
            state.closed = true;
            let queued_bytes = state.queued_bytes;
            let queued_frames = state.queue.len();
            drop(state);
            self.inner.not_empty.notify_all();
            warn!(
                adapter = %self.adapter_id,
                session_id = %self.session_id,
                queued_bytes,
                queued_frames,
                "ACP session route exceeded isolated ingress limit"
            );
            return false;
        }
        state.last_enqueued_sequence = state.last_enqueued_sequence.saturating_add(1);
        let sequence = state.last_enqueued_sequence;
        state.queued_bytes = state.queued_bytes.saturating_add(bytes);
        state.queue.push_back(SessionRouteFrame {
            value,
            bytes,
            sequence,
            received_at,
        });
        state.high_water_bytes = state.high_water_bytes.max(state.queued_bytes);
        state.high_water_frames = state.high_water_frames.max(state.queue.len());
        drop(state);
        self.inner.not_empty.notify_one();
        true
    }

    fn watermark(&self) -> Option<SessionRouteWatermark> {
        let state = self.inner.state.lock().ok()?;
        Some(SessionRouteWatermark {
            route_generation: self.inner.generation,
            sequence: state.last_enqueued_sequence,
            closed: state.closed || !state.receiver_alive,
        })
    }

    fn close(&self) {
        self.inner.close();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRouteTryRecvError {
    Empty,
    Disconnected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SessionRouteAcknowledgeError {
    #[error("ACP session route acknowledgement state is unavailable")]
    StateUnavailable,
    #[error(
        "ACP session route acknowledgement is out of order: expected sequence {expected_sequence}, got {actual_sequence}"
    )]
    OutOfOrder {
        expected_sequence: u64,
        actual_sequence: u64,
    },
}

pub struct SessionRouteReceiver {
    inner: Arc<SessionRouteInner>,
}

impl SessionRouteReceiver {
    pub fn try_recv(&self) -> std::result::Result<Value, SessionRouteTryRecvError> {
        self.try_recv_observed().map(|frame| frame.value)
    }

    pub(crate) fn try_recv_observed(
        &self,
    ) -> std::result::Result<SessionObservedFrame, SessionRouteTryRecvError> {
        let Ok(mut state) = self.inner.state.lock() else {
            return Err(SessionRouteTryRecvError::Disconnected);
        };
        if let Some(frame) = state.queue.pop_front() {
            state.queued_bytes = state.queued_bytes.saturating_sub(frame.bytes);
            drop(state);
            self.inner.not_full.notify_all();
            return Ok(frame.into());
        }
        if state.closed || !state.receiver_alive {
            Err(SessionRouteTryRecvError::Disconnected)
        } else {
            Err(SessionRouteTryRecvError::Empty)
        }
    }

    fn recv_frame_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<SessionRouteFrame, mpsc::RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let Ok(mut state) = self.inner.state.lock() else {
            return Err(mpsc::RecvTimeoutError::Disconnected);
        };
        loop {
            if let Some(frame) = state.queue.pop_front() {
                state.queued_bytes = state.queued_bytes.saturating_sub(frame.bytes);
                drop(state);
                self.inner.not_full.notify_all();
                return Ok(frame);
            }
            if state.closed || !state.receiver_alive {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(mpsc::RecvTimeoutError::Timeout);
            };
            let Ok((next, wait)) = self.inner.not_empty.wait_timeout(state, remaining) else {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            };
            state = next;
            if wait.timed_out() && state.queue.is_empty() {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
        }
    }
}

impl Drop for SessionRouteReceiver {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock() {
            state.receiver_alive = false;
            state.queue.clear();
            state.queued_bytes = 0;
        }
        self.inner.not_full.notify_all();
        self.inner.not_empty.notify_all();
    }
}

#[derive(Debug, Default)]
struct SessionEventPumpState {
    queue: VecDeque<SessionRouteFrame>,
    queued_bytes: usize,
    high_water_bytes: usize,
    high_water_frames: usize,
    last_consumed_sequence: u64,
    closed: bool,
}

#[derive(Debug)]
struct SessionEventPumpInner {
    state: Mutex<SessionEventPumpState>,
    not_empty: Condvar,
    not_full: Condvar,
}

pub struct SessionEventPump {
    inner: Arc<SessionEventPumpInner>,
    route_inner: Arc<SessionRouteInner>,
    shutdown: Arc<AtomicBool>,
    route_generation: u64,
}

impl SessionEventPump {
    pub(crate) fn bind_session_cwd(&self, cwd: &Utf8Path) {
        self.route_inner.session_cwd.get_or_init(|| cwd.to_owned());
    }

    pub(crate) fn session_cwd(&self) -> Option<&Utf8Path> {
        self.route_inner.session_cwd.get().map(Utf8PathBuf::as_path)
    }

    // Keep one fresh server response until the next session notification. A
    // metadata read or a locally projected model selection cannot manufacture it.
    pub(crate) fn observe_model_options(&self, options: Value) {
        if crate::acp::session_config::live_catalog_model_id(Some(&options)).is_none() {
            return;
        }
        if let Ok(mut state) = self.route_inner.state.lock()
            && !state.closed
            && state.receiver_alive
        {
            state.pending_model_options = Some(options);
        }
    }

    fn start(receiver: SessionRouteReceiver) -> Arc<Self> {
        let inner = Arc::new(SessionEventPumpInner {
            state: Mutex::new(SessionEventPumpState::default()),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let route_generation = receiver.inner.generation;
        let route_inner = Arc::clone(&receiver.inner);
        let pump = Arc::new(Self {
            inner: Arc::clone(&inner),
            route_inner,
            shutdown: Arc::clone(&shutdown),
            route_generation,
        });
        thread::spawn(move || {
            while !shutdown.load(Ordering::Acquire) {
                match receiver.recv_frame_timeout(Duration::from_millis(100)) {
                    Ok(frame) => {
                        let bytes = frame.bytes;
                        let Ok(mut state) = inner.state.lock() else {
                            break;
                        };
                        while !state.closed
                            && (state.queue.len() >= SESSION_ROUTE_MAX_FRAMES
                                || (!state.queue.is_empty()
                                    && state.queued_bytes.saturating_add(bytes)
                                        > SESSION_ROUTE_MAX_BYTES))
                        {
                            let Ok(next) = inner.not_full.wait(state) else {
                                return;
                            };
                            state = next;
                        }
                        if state.closed {
                            break;
                        }
                        state.queued_bytes = state.queued_bytes.saturating_add(bytes);
                        state.queue.push_back(frame);
                        state.high_water_bytes = state.high_water_bytes.max(state.queued_bytes);
                        state.high_water_frames = state.high_water_frames.max(state.queue.len());
                        drop(state);
                        inner.not_empty.notify_one();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            if let Ok(mut state) = inner.state.lock() {
                state.closed = true;
            }
            inner.not_empty.notify_all();
            inner.not_full.notify_all();
        });
        pump
    }

    pub fn try_recv(&self) -> std::result::Result<Value, SessionRouteTryRecvError> {
        let frame = self.try_recv_observed()?;
        self.acknowledge_consumed(frame.sequence)
            .map_err(|_| SessionRouteTryRecvError::Disconnected)?;
        Ok(frame.value)
    }

    pub(crate) fn try_recv_observed(
        &self,
    ) -> std::result::Result<SessionObservedFrame, SessionRouteTryRecvError> {
        let Ok(mut state) = self.inner.state.lock() else {
            return Err(SessionRouteTryRecvError::Disconnected);
        };
        if let Some(frame) = state.queue.pop_front() {
            state.queued_bytes = state.queued_bytes.saturating_sub(frame.bytes);
            return Ok(frame.into());
        }
        if state.closed {
            Err(SessionRouteTryRecvError::Disconnected)
        } else {
            Err(SessionRouteTryRecvError::Empty)
        }
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<Value, mpsc::RecvTimeoutError> {
        let frame = self.recv_timeout_observed(timeout)?;
        self.acknowledge_consumed(frame.sequence)
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?;
        Ok(frame.value)
    }

    pub(crate) fn recv_timeout_observed(
        &self,
        timeout: Duration,
    ) -> std::result::Result<SessionObservedFrame, mpsc::RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let Ok(mut state) = self.inner.state.lock() else {
            return Err(mpsc::RecvTimeoutError::Disconnected);
        };
        loop {
            if let Some(frame) = state.queue.pop_front() {
                state.queued_bytes = state.queued_bytes.saturating_sub(frame.bytes);
                return Ok(frame.into());
            }
            if state.closed {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(mpsc::RecvTimeoutError::Timeout);
            };
            let Ok((next, wait)) = self.inner.not_empty.wait_timeout(state, remaining) else {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            };
            state = next;
            if wait.timed_out() && state.queue.is_empty() {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
        }
    }

    pub fn has_consumed(&self, watermark: SessionRouteWatermark) -> bool {
        if self.route_generation != watermark.route_generation {
            return false;
        }
        self.inner
            .state
            .lock()
            .map(|state| state.last_consumed_sequence >= watermark.sequence)
            .unwrap_or(false)
    }

    pub fn route_generation(&self) -> u64 {
        self.route_generation
    }

    pub(crate) fn take_queue_high_watermarks(&self) -> SessionQueueHighWatermarks {
        let (ingress_frames, ingress_bytes) = self
            .route_inner
            .state
            .lock()
            .map(|mut state| {
                let high_water = (state.high_water_frames, state.high_water_bytes);
                state.high_water_frames = state.queue.len();
                state.high_water_bytes = state.queued_bytes;
                high_water
            })
            .unwrap_or_default();
        let (pump_frames, pump_bytes) = self
            .inner
            .state
            .lock()
            .map(|mut state| {
                let high_water = (state.high_water_frames, state.high_water_bytes);
                state.high_water_frames = state.queue.len();
                state.high_water_bytes = state.queued_bytes;
                high_water
            })
            .unwrap_or_default();
        SessionQueueHighWatermarks {
            ingress_frames,
            ingress_bytes,
            pump_frames,
            pump_bytes,
        }
    }

    pub(crate) fn acknowledge_consumed(
        &self,
        sequence: u64,
    ) -> std::result::Result<(), SessionRouteAcknowledgeError> {
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| SessionRouteAcknowledgeError::StateUnavailable)?;
        if sequence <= state.last_consumed_sequence {
            return Ok(());
        }
        let expected_sequence = state.last_consumed_sequence.saturating_add(1);
        if sequence != expected_sequence {
            return Err(SessionRouteAcknowledgeError::OutOfOrder {
                expected_sequence,
                actual_sequence: sequence,
            });
        }
        state.last_consumed_sequence = sequence;
        drop(state);
        self.inner.not_full.notify_all();
        Ok(())
    }

    pub fn close(&self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut state) = self.inner.state.lock() {
            state.closed = true;
        }
        self.inner.not_empty.notify_all();
        self.inner.not_full.notify_all();
    }
}

fn session_route_pair(
    adapter_id: impl Into<String>,
    session_id: impl Into<String>,
) -> (SessionRouteSender, SessionRouteReceiver) {
    let inner = Arc::new(SessionRouteInner::new());
    (
        SessionRouteSender {
            inner: Arc::clone(&inner),
            adapter_id: adapter_id.into(),
            session_id: session_id.into(),
        },
        SessionRouteReceiver { inner },
    )
}

#[derive(Debug)]
struct UnroutedWarningState {
    last_logged_at: Instant,
    suppressed: u64,
}

fn record_unrouted_warning(
    warnings: &mut HashMap<String, UnroutedWarningState>,
    warning_key: String,
    now: Instant,
) -> Option<u64> {
    if let Some(state) = warnings.get_mut(&warning_key) {
        if now.duration_since(state.last_logged_at) < UNROUTED_WARNING_INTERVAL {
            state.suppressed = state.suppressed.saturating_add(1);
            return None;
        }
        let suppressed = state.suppressed;
        state.last_logged_at = now;
        state.suppressed = 0;
        return Some(suppressed);
    }
    warnings.insert(
        warning_key,
        UnroutedWarningState {
            last_logged_at: now,
            suppressed: 0,
        },
    );
    Some(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AdapterConnectionKey {
    pub provider_id: String,
    pub workspace_root: Utf8PathBuf,
}

impl AdapterConnectionKey {
    pub fn new(provider_id: impl Into<String>, workspace_root: Utf8PathBuf) -> Self {
        Self {
            provider_id: provider_id.into(),
            workspace_root,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AdapterConfigSignature {
    // Resolution accounts for configured environment and executable selections.
    // The expanded child PATH can also contain unrelated inherited directories.
    Versioned {
        fingerprint: String,
        generation: u64,
    },
    Unversioned {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        mode: AdapterLaunchMode,
    },
}

impl AdapterConfigSignature {
    fn new(
        config: &AcpAdapterConfig,
        mode: AdapterLaunchMode,
        version: Option<crate::config::AgentLaunchVersion>,
    ) -> Self {
        match version {
            Some(version) => Self::Versioned {
                fingerprint: version.digest.to_hex().to_string(),
                generation: version.generation,
            },
            None => Self::Unversioned {
                command: config.command.clone(),
                args: config.args.clone(),
                env: config.env.clone(),
                mode,
            },
        }
    }

    fn launch_version(&self) -> Option<(&str, u64)> {
        match self {
            Self::Versioned {
                fingerprint,
                generation,
            } => Some((fingerprint, *generation)),
            Self::Unversioned { .. } => None,
        }
    }

    fn ensure_current(&self, provider: &str) -> Result<()> {
        if let Some((fingerprint, generation)) = self.launch_version() {
            let id = provider.parse()?;
            if !crate::config::agent_launch_is_current(&id, fingerprint, generation) {
                return Err(anyhow!("ACP launch configuration changed"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAcpSession {
    pub key: AdapterConnectionKey,
    pub connection_generation: u64,
    pub session_id: String,
    pub route_generation: u64,
}

impl LiveAcpSession {
    fn same_provider_session(&self, other: &Self) -> bool {
        self.key == other.key
            && self.connection_generation == other.connection_generation
            && self.session_id == other.session_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveCatalogStamp {
    pub(crate) connection_generation: u64,
    pub(crate) route_generation: u64,
}

/// A catalog writer may outlive the callback, but must not retain the transport.
pub struct LiveCatalogSource {
    pub provider_id: String,
    pub cwd: Utf8PathBuf,
    pub launch_fingerprint: String,
    pub launch_generation: u64,
    pub valid: Arc<dyn Fn() -> bool + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptSessionUnregisterOutcome {
    NotRegistered,
    ProviderSessionStillReferenced,
    LastProviderSessionReference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterConnectionOutcome {
    Reused,
    Spawned,
    ReplacedStale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdapterConnectionState {
    Open,
    Draining,
    Closed,
}

#[derive(Debug, Clone, Copy)]
pub enum AdapterShutdownReason {
    IdleTtl,
    IdleCapacity,
    ConfigChanged,
    ProcessExited,
    TransportUnavailable,
    InitializationFailed,
    WorkspaceClose,
    ProviderClose,
    AllConnectionsClose,
    StandaloneRelease,
}

impl AdapterShutdownReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::IdleTtl => "idle-ttl",
            Self::IdleCapacity => "idle-capacity",
            Self::ConfigChanged => "config-changed",
            Self::ProcessExited => "process-exited",
            Self::TransportUnavailable => "transport-unavailable",
            Self::InitializationFailed => "initialization-failed",
            Self::WorkspaceClose => "workspace-close",
            Self::ProviderClose => "provider-close",
            Self::AllConnectionsClose => "all-connections-close",
            Self::StandaloneRelease => "standalone-release",
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum TransportCloseReason {
    Shutdown(AdapterShutdownReason),
    StdoutEof,
    StdoutReadError,
    StdinWriteError,
}

impl TransportCloseReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Shutdown(reason) => reason.as_str(),
            Self::StdoutEof => "stdout-eof",
            Self::StdoutReadError => "stdout-read-error",
            Self::StdinWriteError => "stdin-write-error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpConnectionUnavailable {
    Draining,
    Closed,
}

impl std::fmt::Display for AcpConnectionUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Draining => "ACP adapter connection is draining",
            Self::Closed => "ACP adapter transport is closed",
        })
    }
}

impl std::error::Error for AcpConnectionUnavailable {}

fn request_unavailability(
    state: AdapterConnectionState,
    allow_draining: bool,
) -> Option<AcpConnectionUnavailable> {
    match state {
        AdapterConnectionState::Open => None,
        AdapterConnectionState::Draining if allow_draining => None,
        AdapterConnectionState::Draining => Some(AcpConnectionUnavailable::Draining),
        AdapterConnectionState::Closed => Some(AcpConnectionUnavailable::Closed),
    }
}

#[derive(Debug, Default)]
struct ActivePromptTracker {
    counts: Mutex<HashMap<String, usize>>,
    drained: Condvar,
}

impl ActivePromptTracker {
    fn mark_active(&self, session_id: &str) {
        if let Ok(mut counts) = self.counts.lock() {
            let count = counts.entry(session_id.to_string()).or_default();
            *count = count.saturating_add(1);
        }
    }

    fn mark_inactive(&self, session_id: &str) {
        if let Ok(mut counts) = self.counts.lock() {
            if let Some(count) = counts.get_mut(session_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    counts.remove(session_id);
                }
            }
        }
        self.drained.notify_all();
    }

    fn count(&self) -> usize {
        self.counts
            .lock()
            .map(|counts| counts.values().copied().sum())
            .unwrap_or(0)
    }

    fn count_for_session(&self, session_id: &str) -> usize {
        self.counts
            .lock()
            .ok()
            .and_then(|counts| counts.get(session_id).copied())
            .unwrap_or(0)
    }

    fn wait_for_sessions(&self, session_ids: &[String], timeout: Duration) -> Result<bool> {
        let counts = self
            .counts
            .lock()
            .map_err(|_| anyhow!("ACP active prompt lock poisoned"))?;
        let (counts, _) = self
            .drained
            .wait_timeout_while(counts, timeout, |counts| {
                session_ids
                    .iter()
                    .any(|session_id| counts.get(session_id).copied().unwrap_or(0) > 0)
            })
            .map_err(|_| anyhow!("ACP active prompt lock poisoned"))?;
        Ok(!session_ids
            .iter()
            .any(|session_id| counts.get(session_id).copied().unwrap_or(0) > 0))
    }
}

impl AdapterConnectionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reused => "reused",
            Self::Spawned => "spawned",
            Self::ReplacedStale => "replaced-stale",
        }
    }
}

pub struct AdapterConnectionResolution {
    pub connection: AdapterConnectionUse,
    pub outcome: AdapterConnectionOutcome,
}

/// Scoped use, separate from session-specific prompt cancellation/draining.
#[must_use]
pub struct AdapterConnectionUse {
    connection: Arc<AdapterConnection>,
    retained: bool,
    // A new adapter has a single owner until it is published to the pool.
    // Reader Arcs are deliberately not counted as business owners.
    release: Option<AdapterShutdownReason>,
}

impl AdapterConnectionUse {
    // Managed connections must acquire this under the manager map lock, or
    // before publication. A bare Arc held by readers/caches is not usage.
    fn new(connection: Arc<AdapterConnection>) -> Self {
        connection.active_users.fetch_add(1, Ordering::AcqRel);
        Self {
            connection,
            retained: false,
            release: None,
        }
    }

    // A retained Direct reader protects against idle eviction. Unlike a
    // foreground turn it can be stopped by an explicit provider change.
    pub(crate) fn retained(connection: Arc<AdapterConnection>) -> Self {
        connection.retained_readers.fetch_add(1, Ordering::AcqRel);
        Self {
            connection,
            retained: true,
            release: None,
        }
    }

    pub(crate) fn release_exclusive(&mut self) {
        if let Some(reason) = self.release.take() {
            self.connection.shutdown(reason);
        }
    }

    pub(crate) fn release_exclusive_until(&mut self, deadline: Instant) -> std::io::Result<()> {
        match self.release.take() {
            Some(reason) => self.connection.shutdown_until(reason, deadline),
            None => Ok(()),
        }
    }
}

impl std::ops::Deref for AdapterConnectionUse {
    type Target = Arc<AdapterConnection>;

    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

impl Drop for AdapterConnectionUse {
    fn drop(&mut self) {
        self.release_exclusive();
        let counter = if self.retained {
            &self.connection.retained_readers
        } else {
            &self.connection.active_users
        };
        counter.fetch_sub(1, Ordering::AcqRel);
    }
}

fn is_same_connection_generation<T>(
    current: &Arc<T>,
    expected: &Arc<T>,
    current_generation: u64,
    expected_generation: u64,
) -> bool {
    Arc::ptr_eq(current, expected) && current_generation == expected_generation
}

#[derive(Debug, Clone)]
pub struct AdapterInitializationData {
    pub capabilities: Value,
    pub auth_methods: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct AdapterInitializationOutcome {
    pub data: AdapterInitializationData,
    pub performed: bool,
}

#[derive(Debug)]
pub struct PendingRequest {
    pub id: u64,
    pub frame: Value,
    rx: mpsc::Receiver<PendingRequestResponse>,
}

#[derive(Debug)]
pub struct PendingRequestResponse {
    pub frame: Value,
    pub session_route_watermark: Option<SessionRouteWatermark>,
}

impl PendingRequest {
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<Value, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout).map(|response| response.frame)
    }

    pub fn recv_timeout_with_session_route_watermark(
        &self,
        timeout: Duration,
    ) -> std::result::Result<PendingRequestResponse, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

struct PendingRequestSender {
    tx: mpsc::Sender<PendingRequestResponse>,
    route_session_id: Option<String>,
    method: String,
}

pub struct AdapterConnection {
    key: Option<AdapterConnectionKey>,
    provider_id: String,
    adapter: ResolvedAcpAdapter,
    signature: AdapterConfigSignature,
    child: Mutex<ManagedProcessGroup>,
    pid: u32,
    stdin: parking_lot::Mutex<Option<ChildStdin>>,
    stdin_available: parking_lot::Condvar,
    #[cfg(test)]
    next_control_frame_padding: Mutex<Option<String>>,
    write_owner: std::sync::Weak<Self>,
    next_id: Mutex<u64>,
    pending: Mutex<HashMap<u64, PendingRequestSender>>,
    session_routes: Mutex<HashMap<String, SessionRouteSender>>,
    early_session_frames: Mutex<EarlySessionFrames>,
    unrouted_warnings: Mutex<HashMap<String, UnroutedWarningState>>,
    initialization: ConnectionInitialization,
    active_prompts: ActivePromptTracker,
    active_users: AtomicUsize,
    retained_readers: AtomicUsize,
    generation: u64,
    last_activity_at: Mutex<Instant>,
    session_config_transaction: SessionConfigTransaction,
    authentication_transaction: AuthenticationTransaction,
    state: Mutex<AdapterConnectionState>,
    exit_status_logged: AtomicBool,
    stderr_noise_counts: Mutex<BTreeMap<&'static str, u64>>,
    model_provider_warnings: Mutex<Vec<crate::config::DiagnosticError>>,
    stderr_failures: Mutex<StderrFailureLog>,
    stderr_failures_changed: Condvar,
}

#[derive(Default)]
struct StderrFailureLog {
    text: String,
    finished: bool,
}

pub struct ActivePromptGuard {
    connection: Arc<AdapterConnection>,
    session_id: String,
}

impl Drop for ActivePromptGuard {
    fn drop(&mut self) {
        self.connection
            .active_prompts
            .mark_inactive(&self.session_id);
    }
}

/// Covers both RPC attempts through route binding. No lock spans an RPC.
pub(super) struct SessionRestoreGuard<'a> {
    early: &'a Mutex<EarlySessionFrames>,
    pub(super) session_id: &'a str,
}

impl SessionRestoreGuard<'_> {
    pub(super) fn can_retry(&self) -> bool {
        self.early
            .lock()
            .is_ok_and(|early| early.restore_activity.get(self.session_id) == Some(&false))
    }
}

impl Drop for SessionRestoreGuard<'_> {
    fn drop(&mut self) {
        // Successful binding has already taken the buffered frames. On any
        // other exit discard only this unbound session, never a live route.
        if let Ok(mut early) = self.early.lock()
            && early.restore_activity.remove(self.session_id).is_some()
            && early.by_session.contains_key(self.session_id)
        {
            early.remove(self.session_id);
        }
    }
}

fn prompt_session_busy() -> anyhow::Error {
    use crate::runtime_error::{RuntimeErrorDomain, manual_runtime_error_info, runtime_error};
    const BUSY: &str = "acp.prompt-session-busy";
    runtime_error(manual_runtime_error_info(
        RuntimeErrorDomain::RuntimeIo,
        BUSY,
        BUSY,
        json!({}),
    ))
}

#[derive(Debug, Default)]
struct SessionConfigTransaction {
    lock: Mutex<()>,
}

#[derive(Debug, Default)]
struct AuthenticationTransaction {
    state: Mutex<AuthenticationTransactionState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct AuthenticationTransactionState {
    revision: u64,
    phase: AuthenticationTransactionPhase,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum AuthenticationTransactionPhase {
    #[default]
    Idle,
    InProgress,
    Complete,
}

struct AuthenticationAttempt<'a> {
    transaction: &'a AuthenticationTransaction,
    settled: bool,
}

impl Drop for AuthenticationAttempt<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Ok(mut state) = self.transaction.state.lock()
            && state.phase == AuthenticationTransactionPhase::InProgress
        {
            state.phase = AuthenticationTransactionPhase::Idle;
        }
        self.transaction.changed.notify_all();
    }
}

impl AuthenticationTransaction {
    fn revision(&self) -> Result<u64> {
        self.state
            .lock()
            .map(|state| state.revision)
            .map_err(|_| anyhow!("ACP authentication transaction lock poisoned"))
    }

    /// Runs one connection-scoped authentication at a time. A caller whose
    /// session/new began before another caller finished a successful
    /// authentication skips its duplicate request and retries session/new.
    fn authenticate_once(
        &self,
        observed_revision: u64,
        authenticate: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("ACP authentication transaction lock poisoned"))?;
        loop {
            match state.phase {
                AuthenticationTransactionPhase::Complete if state.revision > observed_revision => {
                    return Ok(false);
                }
                AuthenticationTransactionPhase::InProgress => {
                    state = self
                        .changed
                        .wait(state)
                        .map_err(|_| anyhow!("ACP authentication transaction lock poisoned"))?;
                }
                AuthenticationTransactionPhase::Idle | AuthenticationTransactionPhase::Complete => {
                    state.revision = state.revision.saturating_add(1);
                    state.phase = AuthenticationTransactionPhase::InProgress;
                    break;
                }
            }
        }
        drop(state);

        let mut attempt = AuthenticationAttempt {
            transaction: self,
            settled: false,
        };
        let result = authenticate();
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("ACP authentication transaction lock poisoned"))?;
        state.phase = if result.is_ok() {
            AuthenticationTransactionPhase::Complete
        } else {
            AuthenticationTransactionPhase::Idle
        };
        attempt.settled = true;
        drop(state);
        self.changed.notify_all();
        result.map(|()| true)
    }
}

#[derive(Debug, Default)]
struct ConnectionInitialization {
    state: Mutex<ConnectionInitializationState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
enum ConnectionInitializationState {
    #[default]
    Uninitialized,
    Initializing,
    Initialized(AdapterInitializationData),
    Failed,
}

struct ConnectionInitializationAttempt<'a> {
    initialization: &'a ConnectionInitialization,
    settled: bool,
}

impl Drop for ConnectionInitializationAttempt<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Ok(mut state) = self.initialization.state.lock() {
            if matches!(*state, ConnectionInitializationState::Initializing) {
                *state = ConnectionInitializationState::Failed;
            }
        }
        self.initialization.changed.notify_all();
    }
}

impl ConnectionInitialization {
    fn capabilities(&self) -> Option<Value> {
        self.state.lock().ok().and_then(|state| match &*state {
            ConnectionInitializationState::Initialized(data) => Some(data.capabilities.clone()),
            ConnectionInitializationState::Uninitialized
            | ConnectionInitializationState::Initializing
            | ConnectionInitializationState::Failed => None,
        })
    }

    fn initialize_once(
        &self,
        initialize: impl FnOnce() -> Result<AdapterInitializationData>,
    ) -> Result<AdapterInitializationOutcome> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("ACP connection initialization lock poisoned"))?;
        loop {
            match &*state {
                ConnectionInitializationState::Initialized(data) => {
                    return Ok(AdapterInitializationOutcome {
                        data: data.clone(),
                        performed: false,
                    });
                }
                ConnectionInitializationState::Failed => {
                    bail!("ACP connection initialization previously failed");
                }
                ConnectionInitializationState::Initializing => {
                    state = self
                        .changed
                        .wait(state)
                        .map_err(|_| anyhow!("ACP connection initialization lock poisoned"))?;
                }
                ConnectionInitializationState::Uninitialized => {
                    *state = ConnectionInitializationState::Initializing;
                    break;
                }
            }
        }
        drop(state);

        let mut attempt = ConnectionInitializationAttempt {
            initialization: self,
            settled: false,
        };
        match initialize() {
            Ok(data) => {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| anyhow!("ACP connection initialization lock poisoned"))?;
                *state = ConnectionInitializationState::Initialized(data.clone());
                attempt.settled = true;
                drop(state);
                self.changed.notify_all();
                Ok(AdapterInitializationOutcome {
                    data,
                    performed: true,
                })
            }
            Err(error) => {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| anyhow!("ACP connection initialization lock poisoned"))?;
                *state = ConnectionInitializationState::Failed;
                attempt.settled = true;
                drop(state);
                self.changed.notify_all();
                Err(error)
            }
        }
    }
}

impl SessionConfigTransaction {
    fn lock(&self) -> Result<MutexGuard<'_, ()>> {
        self.lock
            .lock()
            .map_err(|_| anyhow!("ACP session config transaction lock poisoned"))
    }
}

impl AdapterConnection {
    pub fn launch_fingerprint(&self) -> Option<&str> {
        self.signature
            .launch_version()
            .map(|(fingerprint, _)| fingerprint)
    }

    pub fn launch_generation(&self) -> u64 {
        self.signature
            .launch_version()
            .map_or(0, |(_, generation)| generation)
    }

    pub fn spawn_standalone(
        provider_id: &str,
        config: &AcpAdapterConfig,
        cwd: &Utf8Path,
        use_local_claude: bool,
        require_local_claude_executable: bool,
    ) -> Result<AdapterConnectionUse> {
        Self::spawn_standalone_with_mode(
            provider_id,
            config,
            cwd,
            AdapterLaunchMode::Raw {
                use_local_claude,
                require_local_claude_executable,
            },
        )
    }

    pub(super) fn spawn_standalone_with_mode(
        provider_id: &str,
        config: &AcpAdapterConfig,
        cwd: &Utf8Path,
        mode: AdapterLaunchMode,
    ) -> Result<AdapterConnectionUse> {
        let gate = &AdapterConnectionManager::shared().creation_gate;
        gate.ensure_open()?;
        let mut connection = Self::spawn(None, provider_id, config, cwd, mode, None)?;
        gate.ensure_open()?;
        connection.release = Some(AdapterShutdownReason::StandaloneRelease);
        Ok(connection)
    }

    fn spawn(
        key: Option<AdapterConnectionKey>,
        provider_id: &str,
        config: &AcpAdapterConfig,
        cwd: &Utf8Path,
        mode: AdapterLaunchMode,
        version: Option<crate::config::AgentLaunchVersion>,
    ) -> Result<AdapterConnectionUse> {
        let (adapter, mut child) =
            spawn_adapter_for_provider(provider_id, config, cwd.as_std_path(), mode)?;
        let stdin = child
            .take_stdin()
            .ok_or_else(|| anyhow!("failed to capture ACP adapter stdin"))?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| anyhow!("failed to capture ACP adapter stdout"))?;
        let stderr = child
            .take_stderr()
            .ok_or_else(|| anyhow!("failed to capture ACP adapter stderr"))?;
        let provider_id = if provider_id.trim().is_empty() {
            key.as_ref()
                .map(|key| key.provider_id.clone())
                .unwrap_or_else(|| adapter.adapter_id.clone())
        } else {
            provider_id.to_string()
        };
        let connection = Arc::new_cyclic(|owner| Self {
            key,
            provider_id,
            adapter,
            signature: AdapterConfigSignature::new(config, mode, version),
            pid: child.id(),
            child: Mutex::new(child),
            stdin: parking_lot::Mutex::new(Some(stdin)),
            stdin_available: parking_lot::Condvar::new(),
            #[cfg(test)]
            next_control_frame_padding: Mutex::new(None),
            write_owner: owner.clone(),
            next_id: Mutex::new(1),
            pending: Mutex::new(HashMap::new()),
            session_routes: Mutex::new(HashMap::new()),
            early_session_frames: Mutex::new(EarlySessionFrames::default()),
            unrouted_warnings: Mutex::new(HashMap::new()),
            initialization: ConnectionInitialization::default(),
            active_prompts: ActivePromptTracker::default(),
            active_users: AtomicUsize::new(0),
            retained_readers: AtomicUsize::new(0),
            generation: NEXT_CONNECTION_GENERATION.fetch_add(1, Ordering::Relaxed),
            last_activity_at: Mutex::new(Instant::now()),
            session_config_transaction: SessionConfigTransaction::default(),
            authentication_transaction: AuthenticationTransaction::default(),
            state: Mutex::new(AdapterConnectionState::Open),
            exit_status_logged: AtomicBool::new(false),
            stderr_noise_counts: Mutex::new(BTreeMap::new()),
            model_provider_warnings: Mutex::default(),
            stderr_failures: Mutex::new(StderrFailureLog::default()),
            stderr_failures_changed: Condvar::new(),
        });

        let mut connection = AdapterConnectionUse::new(connection);
        connection.release = Some(AdapterShutdownReason::InitializationFailed);
        let stdout_connection = Arc::clone(&connection);
        thread::Builder::new().spawn(move || read_stdout(stdout_connection, stdout))?;

        #[cfg(test)]
        lifecycle_tests::before_stderr(&connection)?;
        let stderr_connection = Arc::clone(&connection);
        thread::Builder::new().spawn(move || {
            let read_result = read_stderr(stderr, |line| {
                log_stderr_line(&stderr_connection, line);
            });
            stderr_connection.finish_failure_stderr();
            if let Err(error) = read_result {
                warn!(
                    provider = %stderr_connection.provider_id,
                    adapter = %stderr_connection.adapter.adapter_id,
                    command = %stderr_connection.adapter.command,
                    %error,
                    "failed reading ACP adapter stderr"
                );
            }
        })?;

        #[cfg(test)]
        lifecycle_tests::observe_handoff(&connection);
        Ok(connection)
    }

    pub fn adapter(&self) -> &ResolvedAcpAdapter {
        &self.adapter
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn touch(&self) {
        if let Ok(mut last_activity_at) = self.last_activity_at.lock() {
            *last_activity_at = Instant::now();
        }
    }

    fn last_activity_at(&self) -> Instant {
        self.last_activity_at
            .lock()
            .map(|value| *value)
            .unwrap_or_else(|_| Instant::now())
    }

    pub(crate) fn lock_session_config_transaction(&self) -> Result<MutexGuard<'_, ()>> {
        self.session_config_transaction.lock()
    }

    pub(crate) fn authentication_revision(&self) -> Result<u64> {
        self.authentication_transaction.revision()
    }

    pub(crate) fn authenticate_once(
        &self,
        observed_revision: u64,
        authenticate: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        self.authentication_transaction
            .authenticate_once(observed_revision, authenticate)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_exited(&self) -> bool {
        self.child
            .lock()
            .ok()
            .and_then(|mut child| child.try_wait().ok().flatten())
            .is_some()
    }

    pub fn try_wait(&self) -> Result<Option<std::process::ExitStatus>> {
        self.child
            .lock()
            .map_err(|_| anyhow!("ACP adapter child lock poisoned"))?
            .try_wait()
            .map_err(Into::into)
    }

    pub fn model_provider_warnings(&self) -> Vec<crate::config::DiagnosticError> {
        self.model_provider_warnings
            .lock()
            .map(|warnings| warnings.clone())
            .unwrap_or_default()
    }

    pub fn wait_for_failure_stderr(&self, timeout: Duration) -> String {
        let Ok(mut log) = self.stderr_failures.lock() else {
            return String::new();
        };
        let deadline = Instant::now() + timeout;
        while !log.finished {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match self.stderr_failures_changed.wait_timeout(log, remaining) {
                Ok((guard, wait)) => {
                    log = guard;
                    if wait.timed_out() {
                        break;
                    }
                }
                Err(error) => {
                    log = error.into_inner().0;
                    break;
                }
            }
        }
        log.text.clone()
    }

    fn record_failure_stderr(&self, line: &str) {
        let Ok(mut log) = self.stderr_failures.lock() else {
            return;
        };
        append_failure_stderr_text(&mut log.text, line);
        self.stderr_failures_changed.notify_all();
    }

    fn finish_failure_stderr(&self) {
        if let Ok(mut log) = self.stderr_failures.lock() {
            log.finished = true;
        }
        self.stderr_failures_changed.notify_all();
    }

    pub fn initialized_capabilities(&self) -> Option<Value> {
        self.initialization.capabilities()
    }

    pub fn initialize_once(
        &self,
        initialize: impl FnOnce() -> Result<AdapterInitializationData>,
    ) -> Result<AdapterInitializationOutcome> {
        self.initialization.initialize_once(initialize)
    }

    pub fn begin_request(&self, method: &str, params: Value) -> Result<PendingRequest> {
        self.begin_request_with_policy(method, params, false, false, None)
    }

    pub(crate) fn begin_direct_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<PendingRequest> {
        self.begin_request_with_policy(method, params, false, true, None)
    }

    /// The retained reader must drain the close watermark before the caller
    /// can unregister this route. Bound the write without closing its peers.
    pub(crate) fn begin_retained_close(
        &self,
        session_id: &str,
        generation: u64,
        deadline: Instant,
    ) -> Result<PendingRequest> {
        self.begin_request_with_policy(
            "session/close",
            json!({"sessionId": session_id}),
            false,
            true,
            Some(SessionControl {
                session_id,
                generation: Some(generation),
                deadline,
                group_watchdog: false,
            }),
        )
    }

    fn begin_request_with_policy(
        &self,
        method: &str,
        mut params: Value,
        allow_draining: bool,
        allow_background: bool,
        control: Option<SessionControl<'_>>,
    ) -> Result<PendingRequest> {
        self.touch();
        if let Err(error) = self.ensure_request_allowed(allow_draining) {
            warn!(
                event = "acp_connection_request_rejected",
                provider = %self.provider_id,
                pid = self.pid,
                connection_generation = self.generation,
                method,
                %error,
                "ACP request rejected before transport write"
            );
            return Err(error);
        }
        if super::adapter::is_session_options_method(method) {
            if allow_background {
                super::adapter::apply_session_execution_policy_for_surface(
                    self.initialized_capabilities().as_ref(),
                    method,
                    &mut params,
                    true,
                )?;
            } else {
                super::adapter::apply_session_execution_policy(
                    self.initialized_capabilities().as_ref(),
                    method,
                    &mut params,
                )?;
            }
        }
        let id = {
            let mut next_id = self
                .next_id
                .lock()
                .map_err(|_| anyhow!("ACP adapter request id lock poisoned"))?;
            let id = *next_id;
            *next_id = next_id.saturating_add(1);
            id
        };
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let route_session_id = frame
            .pointer("/params/sessionId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .map_err(|_| anyhow!("ACP pending request lock poisoned"))?
            .insert(
                id,
                PendingRequestSender {
                    tx,
                    route_session_id,
                    method: method.to_string(),
                },
            );
        if let Err(error) = self.write_frame(&frame, control) {
            self.cancel_pending(id);
            return Err(error);
        }
        Ok(PendingRequest { id, frame, rx })
    }

    fn ensure_request_allowed(&self, allow_draining: bool) -> Result<()> {
        let state = *self
            .state
            .lock()
            .map_err(|_| anyhow!("ACP adapter connection state lock poisoned"))?;
        match request_unavailability(state, allow_draining) {
            Some(error) => Err(anyhow!(error)),
            None => Ok(()),
        }
    }

    pub fn cancel_pending(&self, id: u64) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&id);
        }
    }

    pub fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        self.touch();
        self.send_raw_frame(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    pub fn send_response(&self, id: Value, result: Value) -> Result<()> {
        self.touch();
        self.send_raw_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))
    }

    pub fn send_raw_frame(&self, frame: &Value) -> Result<()> {
        self.write_frame(frame, None)
    }

    fn write_frame(&self, frame: &Value, control: Option<SessionControl<'_>>) -> Result<()> {
        if self.is_transport_closed() {
            return Err(anyhow!(AcpConnectionUnavailable::Closed));
        }
        let mut slot = self.stdin.lock();
        if let Some(control) = control {
            self.stdin_available
                .wait_while_until(&mut slot, |s| s.is_none(), control.deadline);
        } else {
            self.stdin_available.wait_while(&mut slot, |s| s.is_none());
        }
        let writer = StdinWriter {
            owner: self.write_owner.clone(),
            stream: Some(
                slot.take()
                    .ok_or_else(|| anyhow!("ACP session control expired waiting for stdin"))?,
            ),
        };
        drop(slot);
        let line = serde_json::to_string(frame)?;
        #[cfg(test)]
        let line = if control.is_some() {
            lifecycle_tests::pad_next_control_frame(self, line)
        } else {
            line
        };
        let Some(control) = control else {
            return writer.write(&line, None);
        };
        // A control frame may itself fill the pipe. Hand off the only writer
        // before entering blocking I/O. No worker is queued behind another one.
        control.validate(self)?;
        if control.group_watchdog {
            return writer.write(&line, Some(control));
        }
        let SessionControl {
            session_id,
            generation,
            deadline,
            ..
        } = control;
        let session_id = session_id.to_owned();
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new().spawn(move || {
            let control = SessionControl {
                session_id: &session_id,
                generation,
                deadline,
                group_watchdog: false,
            };
            let _ = tx.send(writer.write(&line, Some(control)));
        })?;
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| anyhow!("ACP session control write unconfirmed: {error}"))?
    }

    pub(super) fn begin_session_restore<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Result<SessionRestoreGuard<'a>> {
        // Same lock order as routing. An existing route or buffered frame
        // makes a subsequent automatic retry ambiguous from the start.
        let routes = self
            .session_routes
            .lock()
            .map_err(|_| anyhow!("ACP routes lock poisoned"))?;
        let mut early = self
            .early_session_frames
            .lock()
            .map_err(|_| anyhow!("ACP early frames lock poisoned"))?;
        let active = routes.contains_key(session_id) || early.by_session.contains_key(session_id);
        let std::collections::hash_map::Entry::Vacant(entry) =
            early.restore_activity.entry(session_id.to_owned())
        else {
            return Err(prompt_session_busy());
        };
        entry.insert(active);
        Ok(SessionRestoreGuard {
            early: &self.early_session_frames,
            session_id,
        })
    }

    pub fn register_session_route(&self, session_id: &str) -> SessionRouteReceiver {
        register_session_route_state(
            &self.adapter.adapter_id,
            session_id,
            &self.session_routes,
            &self.early_session_frames,
        )
    }

    pub fn register_session_event_pump(&self, session_id: &str) -> Arc<SessionEventPump> {
        SessionEventPump::start(self.register_session_route(session_id))
    }

    pub fn unregister_session_route(&self, session_id: &str) {
        unregister_session_route_state(
            session_id,
            None,
            &self.session_routes,
            &self.early_session_frames,
        );
    }

    pub fn unregister_session_route_if_generation(
        &self,
        session_id: &str,
        route_generation: u64,
    ) -> bool {
        unregister_session_route_state(
            session_id,
            Some(route_generation),
            &self.session_routes,
            &self.early_session_frames,
        )
    }

    pub fn begin_prompt(self: &Arc<Self>, session_id: &str) -> Result<ActivePromptGuard> {
        let state = *self
            .state
            .lock()
            .map_err(|_| anyhow!("ACP adapter connection state lock poisoned"))?;
        match request_unavailability(state, false) {
            None => {
                self.active_prompts.mark_active(session_id);
                Ok(ActivePromptGuard {
                    connection: Arc::clone(self),
                    session_id: session_id.to_string(),
                })
            }
            Some(error) => Err(anyhow!(error)),
        }
    }

    fn user_count(&self) -> usize {
        self.active_users.load(Ordering::Acquire) + self.retained_readers.load(Ordering::Acquire)
    }

    pub fn active_prompt_count(&self) -> usize {
        self.active_prompts.count()
    }

    pub fn active_prompt_count_for_session(&self, session_id: &str) -> usize {
        self.active_prompts.count_for_session(session_id)
    }

    pub fn wait_for_prompt_drain(&self, session_ids: &[String], timeout: Duration) -> Result<bool> {
        self.active_prompts.wait_for_sessions(session_ids, timeout)
    }

    fn begin_draining(&self) -> Result<bool> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("ACP adapter connection state lock poisoned"))?;
        match *state {
            AdapterConnectionState::Open => {
                *state = AdapterConnectionState::Draining;
                Ok(true)
            }
            AdapterConnectionState::Draining => Ok(true),
            AdapterConnectionState::Closed => Ok(false),
        }
    }

    pub fn is_transport_closed(&self) -> bool {
        self.state
            .lock()
            .map(|state| *state == AdapterConnectionState::Closed)
            .unwrap_or(true)
    }

    fn mark_transport_closed(&self, reason: TransportCloseReason) {
        let first_close = if let Ok(mut state) = self.state.lock() {
            let first_close = *state != AdapterConnectionState::Closed;
            *state = AdapterConnectionState::Closed;
            Some(first_close)
        } else {
            None
        };
        self.log_lifecycle(
            if first_close == Some(true) {
                "acp_connection_closed"
            } else {
                "acp_connection_close_observed"
            },
            reason.as_str(),
        );
        if first_close == Some(true) {
            self.flush_stderr_noise_summary();
        }
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
        if let Ok(mut routes) = self.session_routes.lock() {
            for route in routes.drain().map(|(_, route)| route) {
                route.close();
            }
            if let Ok(mut early_frames) = self.early_session_frames.lock() {
                *early_frames = EarlySessionFrames::default();
            }
        }
    }

    fn logs_lifecycle_at_info(&self) -> bool {
        connection_lifecycle_uses_info(self.key.is_some())
    }

    fn log_lifecycle(&self, event: &'static str, reason: &'static str) {
        // Diagnostic snapshots must not wait for cleanup locks or copy RPC payloads.
        let pending = self.pending.try_lock().ok().map(|pending| {
            (
                pending.len(),
                pending
                    .iter()
                    .take(CONNECTION_DIAGNOSTIC_REQUEST_LIMIT)
                    .map(|(id, request)| (*id, request.method.clone()))
                    .collect::<Vec<_>>(),
            )
        });
        let session_routes = self
            .session_routes
            .try_lock()
            .ok()
            .map(|routes| routes.len());
        let active_prompts = self
            .active_prompts
            .counts
            .try_lock()
            .ok()
            .map(|counts| counts.values().copied().sum::<usize>());
        let idle_ms = self
            .last_activity_at
            .try_lock()
            .ok()
            .map(|last| last.elapsed().as_millis() as u64);
        if self.logs_lifecycle_at_info() {
            info!(
                event,
                reason,
                provider = %self.provider_id,
                adapter = %self.adapter.adapter_id,
                command = %self.adapter.command,
                workspace = self.key.as_ref().map(|key| key.workspace_root.as_str()),
                pid = self.pid,
                connection_generation = self.generation,
                state = ?self.state.try_lock().ok().map(|state| *state),
                active_prompts,
                active_connection_users = self.user_count(),
                pending_requests = pending.as_ref().map(|(count, _)| *count),
                pending_methods = ?pending.as_ref().map(|(_, methods)| methods),
                pending_methods_truncated = pending.as_ref().map(|(count, _)| *count > CONNECTION_DIAGNOSTIC_REQUEST_LIMIT),
                session_routes,
                idle_ms,
                "ACP connection lifecycle"
            );
        } else {
            debug!(
                event,
                reason,
                provider = %self.provider_id,
                adapter = %self.adapter.adapter_id,
                command = %self.adapter.command,
                workspace = self.key.as_ref().map(|key| key.workspace_root.as_str()),
                pid = self.pid,
                connection_generation = self.generation,
                state = ?self.state.try_lock().ok().map(|state| *state),
                active_prompts,
                active_connection_users = self.user_count(),
                pending_requests = pending.as_ref().map(|(count, _)| *count),
                pending_methods = ?pending.as_ref().map(|(_, methods)| methods),
                pending_methods_truncated = pending.as_ref().map(|(count, _)| *count > CONNECTION_DIAGNOSTIC_REQUEST_LIMIT),
                session_routes,
                idle_ms,
                "ACP connection lifecycle"
            );
        }
    }

    fn flush_stderr_noise_summary(&self) {
        let counts = match self.stderr_noise_counts.lock() {
            Ok(mut counts) => std::mem::take(&mut *counts),
            Err(_) => return,
        };
        if counts.is_empty() {
            return;
        }
        let suppressed_noise_lines: u64 = counts.values().copied().sum();
        let kinds: Vec<&'static str> = counts.keys().copied().collect();
        debug!(
            provider = %self.provider_id,
            adapter = %self.adapter.adapter_id,
            command = %self.adapter.command,
            pid = self.pid,
            connection_generation = self.generation,
            suppressed_noise_lines,
            kinds = ?kinds,
            "ACP adapter stderr noise suppressed"
        );
    }

    fn warn_unrouted_frame(&self, value: &Value, frame_bytes: usize) {
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let session_id = session_id_from_frame(value).unwrap_or("unknown");
        let session_update = value
            .pointer("/params/update/sessionUpdate")
            .or_else(|| value.pointer("/params/sessionUpdate"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if is_expected_unrouted_notification(method, session_id) {
            return;
        }
        let warning_key = format!("{method}:{session_update}");
        let now = Instant::now();
        let suppressed = match self.unrouted_warnings.lock() {
            Ok(mut warnings) => {
                let Some(suppressed) = record_unrouted_warning(&mut warnings, warning_key, now)
                else {
                    return;
                };
                suppressed
            }
            Err(_) => 0,
        };
        warn!(
            adapter = %self.adapter.adapter_id,
            session_id,
            method,
            session_update,
            frame_bytes,
            suppressed,
            "ACP inbound frame had no registered session route"
        );
    }

    #[track_caller]
    pub fn close_session_bounded(&self, session_id: &str, timeout: Duration) -> Result<()> {
        self.close_session_bounded_with_raw_log(session_id, timeout, None)
    }

    #[track_caller]
    pub fn close_session_bounded_with_raw_log(
        &self,
        session_id: &str,
        timeout: Duration,
        raw_path: Option<&Utf8Path>,
    ) -> Result<()> {
        let generation = self
            .session_route_watermark(session_id)
            .map(SessionRouteWatermark::route_generation);
        self.close_session_until(session_id, generation, Instant::now() + timeout, raw_path)
    }

    #[track_caller]
    pub(crate) fn close_session_until(
        &self,
        session_id: &str,
        generation: Option<u64>,
        deadline: Instant,
        raw_path: Option<&Utf8Path>,
    ) -> Result<()> {
        self.close_controlled(
            SessionControl {
                session_id,
                generation,
                deadline,
                group_watchdog: false,
            },
            raw_path,
        )
    }

    #[track_caller]
    fn close_controlled(
        &self,
        control: SessionControl<'_>,
        raw_path: Option<&Utf8Path>,
    ) -> Result<()> {
        let SessionControl {
            session_id,
            generation,
            deadline,
            ..
        } = control;
        control.validate(self)?;
        info!(
            event = "acp_session_close_requested",
            provider = %self.provider_id,
            pid = self.pid,
            connection_generation = self.generation,
            session_id,
            caller = %std::panic::Location::caller(),
            "ACP provider session close requested"
        );
        let request = self.begin_request_with_policy(
            "session/close",
            json!({
                "sessionId": session_id,
            }),
            true,
            false,
            Some(control),
        )?;
        if let Some(raw_path) = raw_path
            && control.validate(self).is_ok()
        {
            let _ = append_raw_frame(
                raw_path,
                "outbound",
                request.frame.clone(),
                CLOSE_RAW_MAX_SIZE,
                CLOSE_RAW_TARGET_SIZE,
            );
        }
        match request.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(value) => {
                if let Some(raw_path) = raw_path
                    && control.validate(self).is_ok()
                {
                    let _ = append_raw_frame(
                        raw_path,
                        "inbound",
                        value.clone(),
                        CLOSE_RAW_MAX_SIZE,
                        CLOSE_RAW_TARGET_SIZE,
                    );
                }
                if let Some(error) = value.get("error") {
                    bail!("ACP `session/close` failed: {error}");
                }
                if let Some(generation) = generation {
                    self.unregister_session_route_if_generation(session_id, generation);
                }
                Ok(())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.cancel_pending(request.id);
                bail!("ACP `session/close` timed out")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.cancel_pending(request.id);
                bail!("ACP adapter closed before `session/close` response")
            }
        }
    }

    pub fn delete_session_bounded(&self, session_id: &str, timeout: Duration) -> Result<()> {
        let route = self.session_route_watermark(session_id);
        let control = SessionControl {
            group_watchdog: false,
            session_id,
            generation: route.map(SessionRouteWatermark::route_generation),
            deadline: Instant::now() + timeout,
        };
        self.request_bounded(
            "session/delete",
            json!({
                "sessionId": session_id,
            }),
            control,
        )?;
        if let Some(route) = route {
            self.unregister_session_route_if_generation(session_id, route.route_generation());
        }
        Ok(())
    }

    pub fn send_cancel_notification(&self, session_id: &str) -> Result<Value> {
        let generation = self
            .session_route_watermark(session_id)
            .map(SessionRouteWatermark::route_generation);
        self.cancel_route(
            session_id,
            generation,
            Instant::now() + super::client::SESSION_CLOSE_TIMEOUT,
        )
    }

    pub(crate) fn cancel_route(
        &self,
        session_id: &str,
        generation: Option<u64>,
        deadline: Instant,
    ) -> Result<Value> {
        self.cancel_controlled(SessionControl {
            session_id,
            generation,
            deadline,
            group_watchdog: false,
        })
    }

    fn cancel_controlled(&self, control: SessionControl<'_>) -> Result<Value> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": control.session_id },
        });
        self.touch();
        self.write_frame(&frame, Some(control))?;
        Ok(frame)
    }

    fn request_bounded(
        &self,
        method: &str,
        params: Value,
        control: SessionControl<'_>,
    ) -> Result<Value> {
        let request =
            self.begin_request_with_policy(method, params, false, false, Some(control))?;
        match request.recv_timeout(control.deadline.saturating_duration_since(Instant::now())) {
            Ok(value) => {
                if let Some(error) = value.get("error") {
                    bail!("ACP `{method}` failed: {error}");
                }
                Ok(value.get("result").cloned().unwrap_or_else(|| json!({})))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.cancel_pending(request.id);
                bail!("ACP `{method}` timed out")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.cancel_pending(request.id);
                bail!("ACP adapter closed before `{method}` response")
            }
        }
    }

    #[track_caller]
    fn close_transport(&self, reason: AdapterShutdownReason) {
        if self.logs_lifecycle_at_info() {
            info!(
                event = "acp_connection_shutdown_requested",
                reason = reason.as_str(),
                caller = %std::panic::Location::caller(),
                pid = self.pid,
                connection_generation = self.generation,
                "ACP connection shutdown requested"
            );
        } else {
            debug!(
                event = "acp_connection_shutdown_requested",
                reason = reason.as_str(),
                caller = %std::panic::Location::caller(),
                pid = self.pid,
                connection_generation = self.generation,
                "ACP connection shutdown requested"
            );
        }
        self.mark_transport_closed(TransportCloseReason::Shutdown(reason));
    }

    #[track_caller]
    pub fn shutdown(&self, reason: AdapterShutdownReason) {
        let _ = self.shutdown_until(reason, Instant::now() + PROCESS_GROUP_TERMINATION_GRACE);
    }

    #[track_caller]
    pub(super) fn shutdown_until(
        &self,
        reason: AdapterShutdownReason,
        deadline: Instant,
    ) -> std::io::Result<()> {
        let deadline = deadline.min(Instant::now() + PROCESS_GROUP_TERMINATION_GRACE);
        self.close_transport(reason);
        // A peer can stop reading mid-frame. Killing the owned group releases
        // blocked writes. Never take stdin or renew the caller's budget here.
        let termination = self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .terminate_until(deadline);
        if let Err(error) = &termination {
            warn!(
                event = "acp_connection_termination_failed",
                pid = self.pid,
                connection_generation = self.generation,
                %error,
                "ACP adapter process termination failed"
            );
        }
        log_adapter_exit(self, true);
        termination
    }
}

// Transferring the actual stream bounds the connection to one in-flight
// writer. Dropping the closure on thread creation failure returns it as well.
// A blocked write never keeps the process owner alive.
struct StdinWriter {
    owner: std::sync::Weak<AdapterConnection>,
    stream: Option<ChildStdin>,
}

impl StdinWriter {
    fn write(mut self, line: &str, control: Option<SessionControl<'_>>) -> Result<()> {
        {
            let connection = self
                .owner
                .upgrade()
                .ok_or(AcpConnectionUnavailable::Closed)?;
            if connection.is_transport_closed() {
                return Err(anyhow!(AcpConnectionUnavailable::Closed));
            }
            if let Some(control) = control {
                control.validate(&connection)?;
            }
        }
        let stdin = self.stream.as_mut().expect("leased stdin");
        let result = stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush());
        if let Err(error) = result {
            if let Some(connection) = self.owner.upgrade() {
                warn!(
                    event = "acp_connection_write_failed",
                    provider = %connection.provider_id,
                    pid = connection.pid,
                    connection_generation = connection.generation,
                    error_kind = ?error.kind(),
                    os_error = error.raw_os_error(),
                    "ACP transport write failed"
                );
                connection.mark_transport_closed(TransportCloseReason::StdinWriteError);
            }
            return Err(anyhow!(AcpConnectionUnavailable::Closed)
                .context(format!("failed to write ACP adapter frame: {error}")));
        }
        Ok(())
    }
}

impl Drop for StdinWriter {
    fn drop(&mut self) {
        if let Some(connection) = self.owner.upgrade() {
            *connection.stdin.lock() = self.stream.take();
            connection.stdin_available.notify_all();
        }
    }
}

#[derive(Clone, Copy)]
struct SessionControl<'a> {
    group_watchdog: bool,
    session_id: &'a str,
    generation: Option<u64>,
    deadline: Instant,
}

impl SessionControl<'_> {
    fn validate(self, connection: &AdapterConnection) -> Result<()> {
        let routes = connection
            .session_routes
            .lock()
            .map_err(|_| anyhow!("ACP route lock poisoned"))?;
        let generation = routes
            .get(self.session_id)
            .map(|route| route.inner.generation);
        if generation != self.generation || Instant::now() >= self.deadline {
            bail!("ACP session control expired or route replaced");
        }
        Ok(())
    }
}

fn read_stdout(connection: Arc<AdapterConnection>, stdout: impl Read + Send + 'static) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let close_reason = loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break TransportCloseReason::StdoutEof,
            Ok(_) if line.iter().all(u8::is_ascii_whitespace) => {}
            Ok(frame_bytes) => {
                let received_at = Instant::now();
                match serde_json::from_slice::<Value>(&line) {
                    Ok(value) => route_inbound_frame(&connection, value, frame_bytes, received_at),
                    Err(error) => warn!(
                        provider = %connection.provider_id,
                        adapter = %connection.adapter.adapter_id,
                        command = %connection.adapter.command,
                        %error,
                        frame_bytes,
                        "invalid ACP stdout frame"
                    ),
                }
            }
            Err(error) => {
                warn!(
                    provider = %connection.provider_id,
                    adapter = %connection.adapter.adapter_id,
                    command = %connection.adapter.command,
                    pid = connection.pid,
                    connection_generation = connection.generation,
                    %error,
                    "failed reading ACP stdout"
                );
                break TransportCloseReason::StdoutReadError;
            }
        }
    };
    let transport_was_already_closed = connection.is_transport_closed();
    connection.mark_transport_closed(close_reason);
    log_adapter_exit(&connection, transport_was_already_closed);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StderrLine {
    text: String,
    byte_len: usize,
    encoding: &'static str,
    raw_bytes_hex: Option<String>,
    truncated: bool,
}

fn read_stderr<R, Emit>(mut reader: R, mut emit: Emit) -> std::io::Result<()>
where
    R: Read,
    Emit: FnMut(StderrLine),
{
    let mut buffer = [0_u8; STDERR_READ_BUFFER_SIZE];
    let mut line = Vec::with_capacity(STDERR_LINE_MAX_BYTES.min(1024));
    let mut byte_len = 0_usize;
    let mut truncated = false;

    let mut flush_line = |line: &mut Vec<u8>, byte_len: &mut usize, truncated: &mut bool| {
        if *byte_len == 0 {
            line.clear();
            *truncated = false;
            return;
        }
        let content = line.strip_suffix(b"\r").unwrap_or(line);
        if !content.is_empty() {
            let encoding = if std::str::from_utf8(content).is_ok() {
                "utf-8"
            } else {
                "non-utf8"
            };
            let raw_bytes_hex = (encoding == "non-utf8").then(|| {
                content
                    .iter()
                    .take(STDERR_RAW_PREVIEW_BYTES)
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            });
            emit(StderrLine {
                text: String::from_utf8_lossy(content).into_owned(),
                byte_len: *byte_len,
                encoding,
                raw_bytes_hex,
                truncated: *truncated,
            });
        }
        line.clear();
        *byte_len = 0;
        *truncated = false;
    };

    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            flush_line(&mut line, &mut byte_len, &mut truncated);
            return Ok(());
        }
        for byte in &buffer[..read] {
            if *byte == b'\n' {
                flush_line(&mut line, &mut byte_len, &mut truncated);
            } else {
                byte_len = byte_len.saturating_add(1);
                if line.len() < STDERR_LINE_MAX_BYTES {
                    line.push(*byte);
                } else {
                    truncated = true;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdapterStderrKind {
    Noise(&'static str),
    Failure,
    Diagnostic,
}

fn classify_adapter_stderr(text: &str) -> AdapterStderrKind {
    let trimmed = text.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("npm warn unknown user config") {
        return AdapterStderrKind::Noise("npm-unknown-user-config");
    }
    if lower.starts_with("[session/query]") {
        return AdapterStderrKind::Noise("session-query");
    }
    if lower.contains("npm error")
        || lower.contains("npm err!")
        || lower.contains("enospc")
        || lower.contains("enoent")
        || lower.contains("eacces")
        || lower.contains("eperm")
    {
        return AdapterStderrKind::Failure;
    }
    AdapterStderrKind::Diagnostic
}

fn is_expected_unrouted_notification(method: &str, session_id: &str) -> bool {
    method == "_auth/status_update" && (session_id.is_empty() || session_id == "unknown")
}

fn should_emit_adapter_exit_status(already_logged: bool) -> bool {
    !already_logged
}

fn connection_lifecycle_uses_info(pooled: bool) -> bool {
    pooled
}

fn append_failure_stderr_text(target: &mut String, line: &str) {
    let line = line.trim_end();
    if line.is_empty() || target.chars().count() >= STDERR_FAILURE_MAX_CHARS {
        return;
    }
    if !target.is_empty() {
        target.push('\n');
    }
    target.push_str(line);
    if target.chars().count() > STDERR_FAILURE_MAX_CHARS {
        *target = target.chars().take(STDERR_FAILURE_MAX_CHARS).collect();
    }
}

fn log_stderr_line(connection: &AdapterConnection, line: StderrLine) {
    if connection.provider_id == super::dsh::AGENT
        && let Some(warning) = super::dsh::warning(line.text.trim())
    {
        warn!(agent = %connection.provider_id, code = %warning.code, params = %warning.params, "DSH model configuration");
        if let Ok(mut warnings) = connection.model_provider_warnings.lock()
            && warnings.len() < 64
            && !warnings.contains(&warning)
        {
            warnings.push(warning);
        }
        return;
    }
    match classify_adapter_stderr(&line.text) {
        AdapterStderrKind::Noise(kind) => {
            if let Ok(mut counts) = connection.stderr_noise_counts.lock() {
                *counts.entry(kind).or_insert(0) += 1;
            }
            return;
        }
        AdapterStderrKind::Failure => connection.record_failure_stderr(&line.text),
        AdapterStderrKind::Diagnostic => {}
    }
    let raw_bytes_hex = line.raw_bytes_hex.as_deref().unwrap_or("");
    if line.encoding == "non-utf8" {
        debug!(
            provider = %connection.provider_id,
            adapter = %connection.adapter.adapter_id,
            command = %connection.adapter.command,
            stderr_bytes = line.byte_len,
            stderr_encoding = line.encoding,
            stderr_truncated = line.truncated,
            "ACP adapter stderr used non-UTF-8 bytes; decoded output is available when detailed logs are enabled"
        );
    }
    debug!(
        provider = %connection.provider_id,
        adapter = %connection.adapter.adapter_id,
        command = %connection.adapter.command,
        stderr = %line.text,
        stderr_bytes = line.byte_len,
        stderr_encoding = line.encoding,
        stderr_bytes_hex_prefix = raw_bytes_hex,
        stderr_truncated = line.truncated,
        "ACP adapter stderr"
    );
}

fn log_adapter_exit(connection: &AdapterConnection, transport_was_already_closed: bool) {
    // Explicit shutdown owns confirmation. Its logger and the resulting EOF
    // must not trigger a second group scan or wait behind the child lock.
    let result = if transport_was_already_closed {
        Ok(connection
            .child
            .try_lock()
            .ok()
            .and_then(|child| child.confirmed_status()))
    } else {
        connection.try_wait()
    };
    let event = if result.as_ref().is_ok_and(Option::is_none) {
        if connection.exit_status_logged.load(Ordering::Acquire) {
            return;
        }
        "acp_adapter_exit_status_pending"
    } else {
        let already_logged = connection.exit_status_logged.swap(true, Ordering::AcqRel);
        if !should_emit_adapter_exit_status(already_logged) {
            return;
        }
        "acp_adapter_exit_status"
    };
    if connection.logs_lifecycle_at_info() {
        info!(
            event,
            provider = %connection.provider_id,
            adapter = %connection.adapter.adapter_id,
            command = %connection.adapter.command,
            pid = connection.pid,
            connection_generation = connection.generation,
            transport_was_already_closed,
            status_available = result.as_ref().is_ok_and(|status| status.is_some()),
            exit_code = result.as_ref().ok().and_then(|status| status.as_ref()).and_then(|status| status.code()),
            "ACP adapter exit status observed"
        );
    } else {
        debug!(
            event,
            provider = %connection.provider_id,
            adapter = %connection.adapter.adapter_id,
            command = %connection.adapter.command,
            pid = connection.pid,
            connection_generation = connection.generation,
            transport_was_already_closed,
            status_available = result.as_ref().is_ok_and(|status| status.is_some()),
            exit_code = result.as_ref().ok().and_then(|status| status.as_ref()).and_then(|status| status.code()),
            "ACP adapter exit status observed"
        );
    }
    match result {
        Ok(Some(status)) => {
            if !transport_was_already_closed {
                warn!(
                    provider = %connection.provider_id,
                    adapter = %connection.adapter.adapter_id,
                    command = %connection.adapter.command,
                    exit_code = status.code(),
                    status = %status,
                    "ACP adapter process exited after stdout closed"
                );
            } else {
                debug!(
                    provider = %connection.provider_id,
                    adapter = %connection.adapter.adapter_id,
                    command = %connection.adapter.command,
                    exit_code = status.code(),
                    status = %status,
                    "ACP adapter process exited"
                );
            }
        }
        Ok(None) if !transport_was_already_closed => warn!(
            provider = %connection.provider_id,
            adapter = %connection.adapter.adapter_id,
            command = %connection.adapter.command,
            "ACP adapter stdout closed before process exit status was available"
        ),
        Ok(None) => {}
        Err(error) => warn!(
            provider = %connection.provider_id,
            adapter = %connection.adapter.adapter_id,
            command = %connection.adapter.command,
            %error,
            "failed to read ACP adapter exit status"
        ),
    }
}

fn route_inbound_frame(
    connection: &AdapterConnection,
    value: Value,
    frame_bytes: usize,
    received_at: Instant,
) {
    if value.get("method").is_none() {
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            if let Some(pending) = connection
                .pending
                .lock()
                .ok()
                .and_then(|mut pending| pending.remove(&id))
            {
                let session_route_watermark = pending
                    .route_session_id
                    .as_deref()
                    .and_then(|session_id| connection.session_route_watermark(session_id));
                let _ = pending.tx.send(PendingRequestResponse {
                    frame: value,
                    session_route_watermark,
                });
                return;
            }
        }
        return;
    }

    if let Some(session_id) = session_id_from_frame(&value) {
        if route_or_buffer_session_frame(
            &connection.session_routes,
            &connection.early_session_frames,
            session_id,
            value.clone(),
            frame_bytes,
            received_at,
        ) {
            return;
        }
    }

    if let Some(reply) = unsupported_client_inbound_reply(&value) {
        let _ = connection.send_raw_frame(&reply);
    }
    connection.warn_unrouted_frame(&value, frame_bytes);
}

impl AdapterConnection {
    pub(crate) fn session_route_watermark(
        &self,
        session_id: &str,
    ) -> Option<SessionRouteWatermark> {
        self.session_routes
            .lock()
            .ok()
            .and_then(|routes| routes.get(session_id).cloned())
            .and_then(|route| route.watermark())
    }
}

fn register_session_route_state(
    adapter_id: &str,
    session_id: &str,
    session_routes: &Mutex<HashMap<String, SessionRouteSender>>,
    early_session_frames: &Mutex<EarlySessionFrames>,
) -> SessionRouteReceiver {
    let (tx, rx) = session_route_pair(adapter_id.to_string(), session_id.to_string());
    let (previous, buffered) = match session_routes.lock() {
        Ok(mut routes) => {
            // Native children share their owner's pump, never a second consumer.
            if routes
                .get(session_id)
                .is_some_and(|route| route.session_id != session_id)
            {
                tx.close();
                return rx;
            }
            let previous = routes.insert(session_id.to_string(), tx.clone());
            if let Some(previous) = &previous {
                routes.retain(|_, route| route.inner.generation != previous.inner.generation);
            }
            let buffered = early_session_frames
                .lock()
                .map(|mut frames| frames.take(session_id, Instant::now()))
                .unwrap_or_default();
            (previous, buffered)
        }
        Err(_) => {
            tx.close();
            return rx;
        }
    };
    if let Some(previous) = previous {
        previous.close();
    }
    for frame in buffered {
        if !route_or_buffer_session_frame(
            session_routes,
            early_session_frames,
            session_id,
            frame.value,
            frame.bytes,
            frame.received_at,
        ) {
            break;
        }
    }
    rx
}

fn unregister_session_route_state(
    session_id: &str,
    expected_generation: Option<u64>,
    session_routes: &Mutex<HashMap<String, SessionRouteSender>>,
    early_session_frames: &Mutex<EarlySessionFrames>,
) -> bool {
    let route = if let Ok(mut routes) = session_routes.lock() {
        let generation_matches = routes.get(session_id).is_some_and(|route| {
            expected_generation.is_none_or(|expected| route.inner.generation == expected)
        });
        if !generation_matches {
            return false;
        }
        let route = routes.remove(session_id);
        if let Some(owner) = &route {
            if owner.session_id != session_id {
                if let Ok(mut early_frames) = early_session_frames.lock() {
                    early_frames.remove(session_id);
                }
                return true;
            }
            routes.retain(|_, child| child.inner.generation != owner.inner.generation);
        }
        if let Ok(mut early_frames) = early_session_frames.lock() {
            early_frames.remove(session_id);
        }
        route
    } else {
        None
    };
    if let Some(route) = route {
        route.close();
        true
    } else {
        false
    }
}

fn route_or_buffer_session_frame(
    session_routes: &Mutex<HashMap<String, SessionRouteSender>>,
    early_session_frames: &Mutex<EarlySessionFrames>,
    session_id: &str,
    value: Value,
    frame_bytes: usize,
    now: Instant,
) -> bool {
    let Ok(mut routes) = session_routes.lock() else {
        return false;
    };
    if let Some(route) = routes.get(session_id).cloned() {
        let mut early_child = None;
        if value.get("method").and_then(Value::as_str) == Some("session/update")
            && value
                .pointer("/params/update/sessionUpdate")
                .and_then(Value::as_str)
                == Some("subagent_update")
        {
            if let Some(child_id) = value
                .pointer("/params/update/sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && *id != session_id)
            {
                if let Some(existing) = routes.get(child_id) {
                    if existing.inner.generation != route.inner.generation {
                        warn!(
                            session_id,
                            child_id, "ACP subagent announcement conflicts with an existing route"
                        );
                    }
                } else if routes
                    .values()
                    .filter(|entry| entry.inner.generation == route.inner.generation)
                    .count()
                    > SUBAGENT_ROUTE_MAX_CHILDREN
                {
                    warn!(session_id, child_id, "ACP subagent route limit exceeded");
                } else {
                    routes.insert(child_id.to_string(), route.clone());
                    let frames = early_session_frames
                        .lock()
                        .map(|mut frames| frames.take(child_id, now))
                        .unwrap_or_default();
                    early_child = Some((child_id.to_string(), frames));
                }
            }
        }
        drop(routes);
        if !route.send_at(value, frame_bytes, now) {
            return false;
        }
        if let Some((child_id, frames)) = early_child {
            for frame in frames {
                if !route_or_buffer_session_frame(
                    session_routes,
                    early_session_frames,
                    &child_id,
                    frame.value,
                    frame.bytes,
                    frame.received_at,
                ) {
                    return false;
                }
            }
        }
        return true;
    }
    let buffered = early_session_frames
        .lock()
        .map(|mut frames| frames.push(session_id, value, frame_bytes, now))
        .unwrap_or(false);
    drop(routes);
    buffered
}

pub(crate) const JSONRPC_METHOD_NOT_FOUND_CODE: i64 = -32601;
const JSONRPC_METHOD_NOT_FOUND_MESSAGE: &str = "Method not found";

fn is_handled_client_inbound_method(method: &str) -> bool {
    matches!(
        method,
        "session/update" | "session/request_permission" | "elicitation/create"
    )
}

fn jsonrpc_error_frame(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

pub(crate) fn unsupported_client_inbound_reply(value: &Value) -> Option<Value> {
    let method = value.get("method").and_then(Value::as_str)?;
    if is_handled_client_inbound_method(method) {
        return None;
    }
    let id = value.as_object()?.get("id")?.clone();
    Some(jsonrpc_error_frame(
        id,
        JSONRPC_METHOD_NOT_FOUND_CODE,
        JSONRPC_METHOD_NOT_FOUND_MESSAGE,
    ))
}

fn session_id_from_frame(value: &Value) -> Option<&str> {
    let params = value.get("params")?;
    params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("update")
                .and_then(|update| update.get("sessionId").or_else(|| update.get("session_id")))
                .and_then(Value::as_str)
        })
}

#[derive(Default)]
struct ConnectionCreationState {
    // Only the guard can remove its key. A concurrent drain revokes the
    // right to publish without releasing the single-flight slot early.
    in_flight: HashMap<AdapterConnectionKey, bool>,
    changing_providers: HashSet<String>,
}

#[derive(Default)]
struct ConnectionCreationGate {
    state: Mutex<ConnectionCreationState>,
    stopped: AtomicBool,
    changed: Condvar,
}

/// Keeps just this provider closed to business acquisitions across the
/// settings transaction. No mutex is held while closing processes or writing.
#[must_use]
pub struct ProviderChangeGuard<'a> {
    gate: &'a ConnectionCreationGate,
    provider: &'a str,
}

impl Drop for ProviderChangeGuard<'_> {
    fn drop(&mut self) {
        self.gate
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .changing_providers
            .remove(self.provider);
    }
}

struct ConnectionCreationGuard<'a> {
    gate: &'a ConnectionCreationGate,
    key: AdapterConnectionKey,
}

impl ConnectionCreationGate {
    fn ensure_open(&self) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(anyhow!(AcpConnectionUnavailable::Draining));
        }
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, ConnectionCreationState>> {
        self.state
            .lock()
            .map_err(|_| anyhow!("ACP connection creation gate lock poisoned"))
    }

    fn check_provider(&self, state: &ConnectionCreationState, provider: &str) -> Result<()> {
        self.ensure_open()?;
        if state.changing_providers.contains(provider) {
            return Err(anyhow!(AcpConnectionUnavailable::Draining));
        }
        Ok(())
    }

    fn enter(&self, key: &AdapterConnectionKey) -> Result<ConnectionCreationGuard<'_>> {
        let mut state = self.lock()?;
        loop {
            self.check_provider(&state, &key.provider_id)?;
            if !state.in_flight.contains_key(key) {
                break;
            }
            state = self
                .changed
                .wait(state)
                .map_err(|_| anyhow!("ACP connection creation gate lock poisoned"))?;
        }
        state.in_flight.insert(key.clone(), true);
        Ok(ConnectionCreationGuard {
            gate: self,
            key: key.clone(),
        })
    }
}

impl ConnectionCreationGuard<'_> {
    fn permit(&self) -> Result<MutexGuard<'_, ConnectionCreationState>> {
        let entries = self.gate.lock()?;
        self.gate.check_provider(&entries, &self.key.provider_id)?;
        if entries.in_flight.get(&self.key) != Some(&true) {
            return Err(anyhow!(AcpConnectionUnavailable::Draining));
        }
        Ok(entries)
    }
}

impl Drop for ConnectionCreationGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.gate.state.lock() {
            state.in_flight.remove(&self.key);
        }
        self.gate.changed.notify_all();
    }
}

#[derive(Default)]
pub struct AdapterConnectionManager {
    connections: Mutex<HashMap<AdapterConnectionKey, Arc<AdapterConnection>>>,
    attempt_sessions: Arc<Mutex<HashMap<String, LiveAcpSession>>>,
    creation_gate: ConnectionCreationGate,
}

impl AdapterConnectionManager {
    /// Same lock order as publication and shutdown. A connection is either
    /// still being created, already borrowed, or excluded by this guard.
    pub fn try_begin_provider_change<'a>(
        &'a self,
        provider: &'a str,
    ) -> Result<Option<ProviderChangeGuard<'a>>> {
        let gate = &self.creation_gate;
        let mut state = gate.lock()?;
        gate.ensure_open()?;
        if state.changing_providers.contains(provider)
            || state
                .in_flight
                .keys()
                .any(|key| key.provider_id == provider)
        {
            return Ok(None);
        }
        let connections = self
            .connections
            .lock()
            .map_err(|_| anyhow!("ACP connection manager lock poisoned"))?;
        if connections.iter().any(|(key, connection)| {
            key.provider_id == provider
                && (connection.active_users.load(Ordering::Acquire) != 0
                    || connection.active_prompt_count() != 0)
        }) {
            return Ok(None);
        }
        state.changing_providers.insert(provider.to_owned());
        Ok(Some(ProviderChangeGuard { gate, provider }))
    }

    /// A retained Direct reader is the sole scoped user. Recheck under the
    /// acquisition lock so a concurrent session/new cannot lose its process.
    pub(crate) fn claim_unshared_retained_connection(
        &self,
        attempt: &Utf8Path,
        binding: &LiveAcpSession,
        retained_readers: usize,
    ) -> Result<bool> {
        let mut connections = self
            .connections
            .lock()
            .map_err(|_| anyhow!("ACP connection manager lock poisoned"))?;
        let Some(connection) = connections.get(&binding.key).cloned() else {
            return Ok(false);
        };
        if connection.generation() != binding.connection_generation
            || connection.active_users.load(Ordering::Acquire) != 0
            || connection.retained_readers.load(Ordering::Acquire) != retained_readers
        {
            return Ok(false);
        }
        let attempts = self
            .attempt_sessions
            .lock()
            .map_err(|_| anyhow!("ACP attempt session lock poisoned"))?;
        if attempts.get(attempt.as_str()) != Some(binding)
            || attempts.iter().any(|(path, session)| {
                path != attempt.as_str()
                    && session.key == binding.key
                    && session.connection_generation == binding.connection_generation
            })
            || connection
                .session_route_watermark(&binding.session_id)
                .is_none_or(|route| route.route_generation() != binding.route_generation)
        {
            return Ok(false);
        }
        connection.begin_draining()?;
        connections.remove(&binding.key);
        // The original reader now has exclusive release authority. It keeps
        // that exact connection until shutdown is confirmed outside the locks.
        Ok(true)
    }

    pub fn shared() -> &'static Self {
        &ADAPTER_CONNECTION_MANAGER
    }

    pub fn get_or_spawn(
        &self,
        provider_id: &str,
        config: &AcpAdapterConfig,
        workspace_root: Utf8PathBuf,
        use_local_claude: bool,
        require_local_claude_executable: bool,
    ) -> Result<AdapterConnectionUse> {
        Ok(self
            .get_or_spawn_with_outcome(
                provider_id,
                config,
                workspace_root,
                use_local_claude,
                require_local_claude_executable,
            )?
            .connection)
    }

    pub fn get_or_spawn_with_outcome(
        &self,
        provider_id: &str,
        config: &AcpAdapterConfig,
        workspace_root: Utf8PathBuf,
        use_local_claude: bool,
        require_local_claude_executable: bool,
    ) -> Result<AdapterConnectionResolution> {
        self.get_or_spawn_for_launch(
            provider_id,
            config,
            workspace_root,
            use_local_claude,
            require_local_claude_executable,
            None,
        )
    }

    pub(crate) fn get_or_spawn_for_launch(
        &self,
        provider_id: &str,
        config: &AcpAdapterConfig,
        workspace_root: Utf8PathBuf,
        use_local_claude: bool,
        require_local_claude_executable: bool,
        version: Option<crate::config::AgentLaunchVersion>,
    ) -> Result<AdapterConnectionResolution> {
        let key = AdapterConnectionKey::new(provider_id, workspace_root);
        self.creation_gate.ensure_open()?;
        let mode = if version.is_some() {
            AdapterLaunchMode::Prepared
        } else {
            AdapterLaunchMode::Raw {
                use_local_claude,
                require_local_claude_executable,
            }
        };
        let signature = AdapterConfigSignature::new(config, mode, version);
        signature.ensure_current(provider_id)?;
        if let Some(existing) = self.existing_ready_connection(&key, &signature)? {
            return Ok(AdapterConnectionResolution {
                connection: existing,
                outcome: AdapterConnectionOutcome::Reused,
            });
        }

        let creation = self.creation_gate.enter(&key)?;
        signature.ensure_current(provider_id)?;
        if let Some(existing) = self.existing_ready_connection(&key, &signature)? {
            return Ok(AdapterConnectionResolution {
                connection: existing,
                outcome: AdapterConnectionOutcome::Reused,
            });
        }

        let stale = {
            let mut connections = self
                .connections
                .lock()
                .map_err(|_| anyhow!("ACP connection manager lock poisoned"))?;
            // A changed executable can race an already admitted foreground
            // turn. Borrowing and removal share this lock. Explicit closes
            // and transport failures still own their normal teardown paths.
            if let Some(current) = connections.get(&key)
                && current.signature != signature
                && (current.user_count() != 0 || current.active_prompt_count() != 0)
                && !current.is_transport_closed()
            {
                return Err(prompt_session_busy());
            }
            connections.remove(&key)
        };
        let outcome = if let Some(stale) = stale {
            let reason = if stale.signature != signature {
                AdapterShutdownReason::ConfigChanged
            } else if stale.is_exited() {
                AdapterShutdownReason::ProcessExited
            } else {
                AdapterShutdownReason::TransportUnavailable
            };
            stale.shutdown(reason);
            AdapterConnectionOutcome::ReplacedStale
        } else {
            AdapterConnectionOutcome::Spawned
        };

        drop(creation.permit()?);
        let mut connection = AdapterConnection::spawn(
            Some(key.clone()),
            provider_id,
            config,
            &key.workspace_root,
            mode,
            version,
        )?;
        if let Err(error) = signature.ensure_current(provider_id) {
            connection.release = Some(AdapterShutdownReason::ConfigChanged);
            return Err(error);
        }
        let _permit = creation.permit()?;
        self.connections
            .lock()
            .map_err(|_| anyhow!("ACP connection manager lock poisoned"))?
            .insert(key, Arc::clone(&connection));
        connection.release = None;
        Ok(AdapterConnectionResolution {
            connection,
            outcome,
        })
    }

    pub fn evict_if_current(
        &self,
        key: &AdapterConnectionKey,
        expected: &Arc<AdapterConnection>,
        reason: AdapterShutdownReason,
    ) -> bool {
        let removed = self.connections.lock().ok().and_then(|mut connections| {
            let matches = connections.get(key).is_some_and(|current| {
                is_same_connection_generation(
                    current,
                    expected,
                    current.generation(),
                    expected.generation(),
                )
            });
            matches.then(|| connections.remove(key)).flatten()
        });
        if let Some(connection) = removed {
            connection.shutdown(reason);
            true
        } else {
            false
        }
    }

    fn existing_ready_connection(
        &self,
        key: &AdapterConnectionKey,
        signature: &AdapterConfigSignature,
    ) -> Result<Option<AdapterConnectionUse>> {
        let lock_pool = || {
            self.connections
                .lock()
                .map_err(|_| anyhow!("ACP connection manager lock poisoned"))
        };
        let Some(connection) = lock_pool()?.get(key).cloned() else {
            return Ok(None);
        };
        if connection.signature != *signature
            || connection.is_exited()
            || connection.is_transport_closed()
        {
            return Ok(None);
        }
        // Health checks may touch the child lock; do not hold the pool lock
        // across them. Revalidate membership before atomically borrowing.
        let state = self.creation_gate.lock()?;
        self.creation_gate
            .check_provider(&state, &key.provider_id)?;
        let connections = lock_pool()?;
        if !connections
            .get(key)
            .is_some_and(|c| Arc::ptr_eq(c, &connection))
        {
            return Ok(None);
        }
        Ok(Some(AdapterConnectionUse::new(connection)))
    }

    pub fn register_attempt_session(
        &self,
        attempt_dir: &Utf8Path,
        key: AdapterConnectionKey,
        connection_generation: u64,
        session_id: String,
        route_generation: u64,
    ) {
        if let Ok(mut attempts) = self.attempt_sessions.lock() {
            attempts.insert(
                attempt_dir.to_string(),
                LiveAcpSession {
                    key,
                    connection_generation,
                    session_id,
                    route_generation,
                },
            );
        }
    }

    pub fn unregister_attempt_session(
        &self,
        attempt_dir: &Utf8Path,
    ) -> AttemptSessionUnregisterOutcome {
        self.unregister_attempt_session_matching(attempt_dir, None)
    }

    pub fn unregister_attempt_session_if_matches(
        &self,
        attempt_dir: &Utf8Path,
        expected: &LiveAcpSession,
    ) -> AttemptSessionUnregisterOutcome {
        self.unregister_attempt_session_matching(attempt_dir, Some(expected))
    }

    pub fn begin_attempt_session_detach_if_matches(
        &self,
        attempt_dir: &Utf8Path,
        expected: &LiveAcpSession,
    ) -> AttemptSessionUnregisterOutcome {
        let Ok(mut attempts) = self.attempt_sessions.lock() else {
            return AttemptSessionUnregisterOutcome::NotRegistered;
        };
        let Some(current) = attempts.get(attempt_dir.as_str()) else {
            return AttemptSessionUnregisterOutcome::NotRegistered;
        };
        if current != expected {
            return AttemptSessionUnregisterOutcome::NotRegistered;
        }
        if attempts.iter().any(|(candidate_attempt, candidate)| {
            candidate_attempt != attempt_dir.as_str() && candidate.same_provider_session(expected)
        }) {
            attempts.remove(attempt_dir.as_str());
            AttemptSessionUnregisterOutcome::ProviderSessionStillReferenced
        } else {
            // Keep the last binding registered until bounded close completes so
            // connection pruning cannot race the provider session close.
            AttemptSessionUnregisterOutcome::LastProviderSessionReference
        }
    }

    fn unregister_attempt_session_matching(
        &self,
        attempt_dir: &Utf8Path,
        expected: Option<&LiveAcpSession>,
    ) -> AttemptSessionUnregisterOutcome {
        let Ok(mut attempts) = self.attempt_sessions.lock() else {
            return AttemptSessionUnregisterOutcome::NotRegistered;
        };
        let Some(current) = attempts.get(attempt_dir.as_str()) else {
            return AttemptSessionUnregisterOutcome::NotRegistered;
        };
        if expected.is_some_and(|expected| current != expected) {
            return AttemptSessionUnregisterOutcome::NotRegistered;
        }
        let detached = attempts
            .remove(attempt_dir.as_str())
            .expect("attempt session binding disappeared while locked");
        if attempts
            .values()
            .any(|candidate| candidate.same_provider_session(&detached))
        {
            AttemptSessionUnregisterOutcome::ProviderSessionStillReferenced
        } else {
            AttemptSessionUnregisterOutcome::LastProviderSessionReference
        }
    }

    pub fn prune_idle_connections(&self, idle_ttl: Duration, max_idle: usize) {
        let attached_connections = self
            .attempt_sessions
            .lock()
            .map(|attempts| {
                attempts
                    .values()
                    .map(|session| (session.key.clone(), session.connection_generation))
                    .collect::<std::collections::HashSet<_>>()
            })
            .unwrap_or_default();
        let now = Instant::now();
        let mut removed = Vec::new();
        if let Ok(mut connections) = self.connections.lock() {
            let mut idle = connections
                .iter()
                .filter(|(key, connection)| {
                    !attached_connections.contains(&((*key).clone(), connection.generation()))
                        && connection.user_count() == 0
                        && connection.active_prompt_count() == 0
                })
                .map(|(key, connection)| (key.clone(), connection.last_activity_at()))
                .collect::<Vec<_>>();
            idle.sort_by_key(|(_, last_activity_at)| *last_activity_at);
            let overflow = idle.len().saturating_sub(max_idle);
            for (index, (key, last_activity_at)) in idle.into_iter().enumerate() {
                if now.duration_since(last_activity_at) >= idle_ttl || index < overflow {
                    if let Some(connection) = connections.remove(&key) {
                        let reason = if now.duration_since(last_activity_at) >= idle_ttl {
                            AdapterShutdownReason::IdleTtl
                        } else {
                            AdapterShutdownReason::IdleCapacity
                        };
                        removed.push((connection, reason, now.duration_since(last_activity_at)));
                    }
                }
            }
        }
        for (connection, reason, idle_at_selection) in removed {
            info!(
                event = "acp_connection_idle_eviction",
                pid = connection.pid,
                connection_generation = connection.generation,
                reason = reason.as_str(),
                idle_ttl_ms = idle_ttl.as_millis() as u64,
                idle_ms_at_selection = idle_at_selection.as_millis() as u64,
                attached_in_prune_snapshot = false,
                max_idle,
                "ACP idle connection selected for eviction"
            );
            connection.shutdown(reason);
        }
    }

    pub fn attempt_session(&self, attempt_dir: &Utf8Path) -> Option<LiveAcpSession> {
        self.attempt_sessions
            .lock()
            .ok()
            .and_then(|attempts| attempts.get(attempt_dir.as_str()).cloned())
    }

    fn catalog_route(
        &self,
        attempt: &Utf8Path,
        binding: &LiveAcpSession,
    ) -> Option<(Arc<AdapterConnection>, SessionRouteSender)> {
        let connection = self.connections.lock().ok()?.get(&binding.key).cloned()?;
        if connection.generation() != binding.connection_generation
            || *connection.state.lock().ok()? != AdapterConnectionState::Open
        {
            return None;
        }
        let route = connection
            .session_routes
            .lock()
            .ok()?
            .get(&binding.session_id)
            .cloned()?;
        let watermark = route.watermark()?;
        if route.session_id != binding.session_id
            || watermark.is_closed()
            || watermark.route_generation() != binding.route_generation
            || self.attempt_session(attempt).as_ref() != Some(binding)
        {
            return None;
        }
        Some((connection, route))
    }

    fn catalog_source(
        &'static self,
        attempt: &Utf8Path,
        binding: LiveAcpSession,
        connection: &AdapterConnection,
        route: &SessionRouteSender,
    ) -> Option<LiveCatalogSource> {
        let launch_generation = connection.launch_generation();
        if launch_generation == 0 {
            return None;
        }
        let attempt = attempt.to_owned();
        Some(LiveCatalogSource {
            provider_id: binding.key.provider_id.clone(),
            cwd: route.inner.session_cwd.get()?.clone(),
            launch_fingerprint: connection.launch_fingerprint()?.to_owned(),
            launch_generation,
            valid: Arc::new(move || self.catalog_route(&attempt, &binding).is_some()),
        })
    }

    pub fn live_command_source(
        &'static self,
        attempt: &Utf8Path,
        session_id: &str,
        stamp: LiveCatalogStamp,
    ) -> Option<LiveCatalogSource> {
        let binding = self.attempt_session(attempt)?;
        if binding.session_id != session_id
            || binding.connection_generation != stamp.connection_generation
            || binding.route_generation != stamp.route_generation
        {
            return None;
        }
        let (connection, route) = self.catalog_route(attempt, &binding)?;
        self.catalog_source(attempt, binding, &connection, &route)
    }

    pub fn take_live_model(
        &'static self,
        attempt: &Utf8Path,
    ) -> Option<(LiveCatalogSource, Value)> {
        let binding = self.attempt_session(attempt)?;
        let (connection, route) = self.catalog_route(attempt, &binding)?;
        let options = route
            .inner
            .state
            .lock()
            .ok()?
            .pending_model_options
            .take()?;
        let source = self.catalog_source(attempt, binding, &connection, &route)?;
        Some((source, options))
    }

    pub fn has_active_prompts_in_workspace(&self, workspace_root: &Utf8Path) -> bool {
        self.connections
            .lock()
            .map(|connections| {
                connections.iter().any(|(key, connection)| {
                    key.workspace_root == workspace_root && connection.active_prompt_count() > 0
                })
            })
            .unwrap_or(false)
    }

    pub fn has_active_prompts_in_provider(&self, provider_id: &str) -> bool {
        self.connections
            .lock()
            .map(|connections| {
                connections.iter().any(|(key, connection)| {
                    key.provider_id == provider_id && connection.active_prompt_count() > 0
                })
            })
            .unwrap_or(false)
    }
}

#[cfg(test)]
fn select_provider_connection_keys<'a>(
    keys: impl Iterator<Item = &'a AdapterConnectionKey>,
    provider_id: &str,
) -> Vec<AdapterConnectionKey> {
    keys.filter(|key| key.provider_id == provider_id)
        .cloned()
        .collect()
}

fn settle_attempt_for_session_close(
    attempt_dir: &Utf8Path,
    session_id: &str,
    header: Option<&AcpLifecycleHeader>,
    current: impl Fn() -> bool,
) {
    // Direct requests may be scoped to a session without a turn. Check
    // every available owner key both during selection and at reservation.
    let owns = |request: &AcpPromptInteractionIdentity| {
        request
            .session_id
            .as_deref()
            .is_none_or(|id| id == session_id)
            && request
                .turn_id
                .as_ref()
                .zip(header.and_then(|h| h.turn_id.as_ref()))
                .is_none_or(|(actual, expected)| actual == expected)
            && request
                .prompt_event_id
                .as_ref()
                .zip(header.and_then(|h| h.prompt_event_id.as_ref()))
                .is_none_or(|(actual, expected)| actual == expected)
            && current()
    };
    let decided_at = current_timestamp();
    if let Err(error) =
        cancel_pending_permission_requests_if(attempt_dir, decided_at.clone(), &owns)
    {
        warn!(%attempt_dir, %error, "failed to cancel pending ACP permission requests before session close");
    }
    if let Err(error) = cancel_pending_elicitation_requests_if(attempt_dir, decided_at, &owns) {
        warn!(%attempt_dir, %error, "failed to cancel pending ACP elicitation requests before session close");
    }
}

fn persist_cancelled_session_snapshot(
    attempt_dir: &Utf8Path,
    expected: Option<&AcpLifecycleHeader>,
) -> Result<()> {
    if let Some(expected) = expected {
        persist_session_terminal_if_current(
            &attempt_dir.join("acp.snapshot.json"),
            Some(expected),
            AcpLatestTurnStatus::Cancelled,
            "cancelled",
            &current_timestamp(),
        )?;
    }
    Ok(())
}

static ADAPTER_CONNECTION_MANAGER: LazyLock<AdapterConnectionManager> =
    LazyLock::new(AdapterConnectionManager::default);

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use std::thread;
    use std::time::Duration;
    use tempfile::tempdir;

    use super::{
        AcpConnectionUnavailable, ActivePromptTracker, AdapterConnectionKey,
        AdapterConnectionManager, AdapterConnectionState, AdapterInitializationData,
        AdapterStderrKind, AttemptSessionUnregisterOutcome, AuthenticationTransaction,
        ConnectionCreationGate, ConnectionInitialization, EarlySessionFrames,
        JSONRPC_METHOD_NOT_FOUND_CODE, STDERR_FAILURE_MAX_CHARS, STDERR_LINE_MAX_BYTES,
        SessionConfigTransaction, SessionEventPump, SessionRouteTryRecvError,
        append_failure_stderr_text, classify_adapter_stderr, connection_lifecycle_uses_info,
        is_expected_unrouted_notification, is_same_connection_generation,
        persist_cancelled_session_snapshot, read_stderr, record_unrouted_warning,
        register_session_route_state, request_unavailability, route_or_buffer_session_frame,
        select_provider_connection_keys, session_id_from_frame, session_route_pair,
        settle_attempt_for_session_close, should_emit_adapter_exit_status,
        unregister_session_route_state, unsupported_client_inbound_reply,
    };

    fn write_current_attempt_node(attempt_dir: &Utf8PathBuf) {
        crate::storage::write_json(
            &attempt_dir.join("node.json"),
            &json!({
                "version": crate::domain::VERSION,
                "acp_storage_schema_version": crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
                "node_id": "worker",
                "node_type": "worker",
                "run_id": "run-001",
                "round_id": "round-001",
                "attempt_id": "attempt-001",
                "status": "running",
                "outcome": null,
                "started_at": "1Z",
                "finished_at": null,
                "manual_check_pending": false,
                "resolved_config": {}
            }),
        )
        .unwrap();
    }

    #[test]
    fn unregistering_attempt_preserves_shared_provider_session_reference() {
        let manager = AdapterConnectionManager::default();
        let key = AdapterConnectionKey::new("claude", Utf8PathBuf::from("C:/workspace"));
        let first_attempt = Utf8PathBuf::from("C:/attempt-1");
        let second_attempt = Utf8PathBuf::from("C:/attempt-2");

        manager.register_attempt_session(
            first_attempt.as_path(),
            key.clone(),
            7,
            "session-shared".to_string(),
            11,
        );
        manager.register_attempt_session(
            second_attempt.as_path(),
            key,
            7,
            "session-shared".to_string(),
            12,
        );

        assert_eq!(
            manager.unregister_attempt_session(first_attempt.as_path()),
            AttemptSessionUnregisterOutcome::ProviderSessionStillReferenced
        );
        assert_eq!(
            manager.unregister_attempt_session(second_attempt.as_path()),
            AttemptSessionUnregisterOutcome::LastProviderSessionReference
        );
    }

    #[test]
    fn last_provider_session_binding_stays_registered_during_bounded_close() {
        let manager = AdapterConnectionManager::default();
        let key = AdapterConnectionKey::new("claude", Utf8PathBuf::from("C:/workspace"));
        let first_attempt = Utf8PathBuf::from("C:/attempt-1");
        let second_attempt = Utf8PathBuf::from("C:/attempt-2");
        manager.register_attempt_session(
            first_attempt.as_path(),
            key.clone(),
            7,
            "session-shared".to_string(),
            11,
        );
        manager.register_attempt_session(
            second_attempt.as_path(),
            key,
            7,
            "session-shared".to_string(),
            12,
        );

        let first = manager.attempt_session(first_attempt.as_path()).unwrap();
        assert_eq!(
            manager.begin_attempt_session_detach_if_matches(first_attempt.as_path(), &first),
            AttemptSessionUnregisterOutcome::ProviderSessionStillReferenced
        );
        let last = manager.attempt_session(second_attempt.as_path()).unwrap();
        assert_eq!(
            manager.begin_attempt_session_detach_if_matches(second_attempt.as_path(), &last),
            AttemptSessionUnregisterOutcome::LastProviderSessionReference
        );
        assert!(manager.attempt_session(second_attempt.as_path()).is_some());
        assert_eq!(
            manager.unregister_attempt_session_if_matches(second_attempt.as_path(), &last),
            AttemptSessionUnregisterOutcome::LastProviderSessionReference
        );
    }

    #[test]
    fn provider_session_reference_identity_includes_connection_generation() {
        let manager = AdapterConnectionManager::default();
        let key = AdapterConnectionKey::new("claude", Utf8PathBuf::from("C:/workspace"));
        let old_attempt = Utf8PathBuf::from("C:/attempt-old");
        let new_attempt = Utf8PathBuf::from("C:/attempt-new");

        manager.register_attempt_session(
            old_attempt.as_path(),
            key.clone(),
            7,
            "session-shared".to_string(),
            11,
        );
        manager.register_attempt_session(
            new_attempt.as_path(),
            key,
            8,
            "session-shared".to_string(),
            12,
        );

        assert_eq!(
            manager.unregister_attempt_session(old_attempt.as_path()),
            AttemptSessionUnregisterOutcome::LastProviderSessionReference
        );
    }

    #[test]
    fn stale_binding_cannot_unregister_replacement_route() {
        let manager = AdapterConnectionManager::default();
        let attempt = Utf8PathBuf::from("C:/attempt");
        let key = AdapterConnectionKey::new("claude", Utf8PathBuf::from("C:/workspace"));
        let stale = super::LiveAcpSession {
            key: key.clone(),
            connection_generation: 7,
            session_id: "session-shared".to_string(),
            route_generation: 11,
        };
        manager.register_attempt_session(
            attempt.as_path(),
            key,
            7,
            "session-shared".to_string(),
            12,
        );

        assert_eq!(
            manager.unregister_attempt_session_if_matches(attempt.as_path(), &stale),
            AttemptSessionUnregisterOutcome::NotRegistered
        );
        assert_eq!(
            manager
                .attempt_session(attempt.as_path())
                .unwrap()
                .route_generation,
            12
        );
    }

    #[test]
    fn stale_route_cleanup_preserves_replacement_route() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let stale =
            register_session_route_state("claude", "session-shared", &routes, &early_frames);
        let current =
            register_session_route_state("claude", "session-shared", &routes, &early_frames);

        assert!(!unregister_session_route_state(
            "session-shared",
            Some(stale.inner.generation),
            &routes,
            &early_frames,
        ));
        assert!(routes.lock().unwrap().contains_key("session-shared"));
        assert!(unregister_session_route_state(
            "session-shared",
            Some(current.inner.generation),
            &routes,
            &early_frames,
        ));
        assert!(!routes.lock().unwrap().contains_key("session-shared"));
    }

    #[test]
    fn parallel_callers_share_one_connection_initialize() {
        let initialization = Arc::new(ConnectionInitialization::default());
        let started = Arc::new(Barrier::new(3));
        let calls = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let initialization = Arc::clone(&initialization);
            let started = Arc::clone(&started);
            let calls = Arc::clone(&calls);
            workers.push(thread::spawn(move || {
                started.wait();
                initialization
                    .initialize_once(|| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(30));
                        Ok(AdapterInitializationData {
                            capabilities: json!({ "loadSession": true }),
                            auth_methods: vec![json!({
                                "type": "env_var",
                                "id": "token",
                                "vars": [{"name": "ACP_AUTH_TOKEN"}]
                            })],
                        })
                    })
                    .unwrap()
            }));
        }
        started.wait();
        let outcomes = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            outcomes.iter().filter(|outcome| outcome.performed).count(),
            1
        );
        assert!(
            outcomes
                .iter()
                .all(|outcome| outcome.data.capabilities == json!({ "loadSession": true }))
        );
        for outcome in outcomes {
            assert_eq!(
                outcome.data.auth_methods,
                vec![json!({
                    "type": "env_var",
                    "id": "token",
                    "vars": [{"name": "ACP_AUTH_TOKEN"}]
                })]
            );
        }
    }

    #[test]
    fn later_callers_receive_the_complete_cached_initialization_result() {
        let initialization = ConnectionInitialization::default();
        let expected_capabilities = json!({"loadSession": true});
        let expected_methods = vec![json!({"type": "terminal", "id": "login"})];
        let first = initialization
            .initialize_once(|| {
                Ok(AdapterInitializationData {
                    capabilities: expected_capabilities.clone(),
                    auth_methods: expected_methods.clone(),
                })
            })
            .unwrap();
        let cached = initialization
            .initialize_once(|| panic!("an initialized connection must not initialize twice"))
            .unwrap();

        assert!(first.performed);
        assert!(!cached.performed);
        assert_eq!(first.data.capabilities, expected_capabilities);
        assert_eq!(cached.data.capabilities, expected_capabilities);
        assert_eq!(first.data.auth_methods, expected_methods);
        assert_eq!(cached.data.auth_methods, expected_methods);
        assert_eq!(initialization.capabilities(), Some(expected_capabilities));
    }

    #[test]
    fn adapter_stderr_classification_keeps_failures_and_drops_stable_noise() {
        assert_eq!(
            classify_adapter_stderr(
                "npm warn Unknown user config \"disturl\". This will stop working in the next major version of npm."
            ),
            AdapterStderrKind::Noise("npm-unknown-user-config")
        );
        assert_eq!(
            classify_adapter_stderr(
                "[session/query] sessionId=991b4512-926e-420d-a443-d7ffb974e0d0 resume=none apiType=native"
            ),
            AdapterStderrKind::Noise("session-query")
        );
        assert_eq!(
            classify_adapter_stderr("npm error code ENOSPC"),
            AdapterStderrKind::Failure
        );
        assert_eq!(
            classify_adapter_stderr("npm ERR! code ENOENT"),
            AdapterStderrKind::Failure
        );
        assert_eq!(
            classify_adapter_stderr("adapter ready"),
            AdapterStderrKind::Diagnostic
        );
    }

    #[test]
    fn failure_stderr_text_is_newline_joined_and_bounded() {
        let mut text = String::new();
        append_failure_stderr_text(&mut text, "npm error code ENOENT");
        append_failure_stderr_text(&mut text, "npm error path C:\\cache\\package.json");
        assert_eq!(
            text,
            "npm error code ENOENT\nnpm error path C:\\cache\\package.json"
        );

        let mut bounded = String::new();
        append_failure_stderr_text(&mut bounded, &"e".repeat(STDERR_FAILURE_MAX_CHARS + 50));
        assert_eq!(bounded.chars().count(), STDERR_FAILURE_MAX_CHARS);
        append_failure_stderr_text(&mut bounded, "npm error extra");
        assert_eq!(bounded.chars().count(), STDERR_FAILURE_MAX_CHARS);
        assert!(!bounded.contains("extra"));
    }

    #[test]
    fn expected_auth_status_update_is_not_an_unrouted_failure() {
        assert!(is_expected_unrouted_notification(
            "_auth/status_update",
            "unknown"
        ));
        assert!(is_expected_unrouted_notification("_auth/status_update", ""));
        assert!(!is_expected_unrouted_notification(
            "session/update",
            "unknown"
        ));
        assert!(!is_expected_unrouted_notification(
            "_auth/status_update",
            "01a0ad42-1c6c-7e63-a4c6-d754416403f2"
        ));
    }

    #[test]
    fn adapter_exit_status_is_emitted_once() {
        assert!(should_emit_adapter_exit_status(false));
        assert!(!should_emit_adapter_exit_status(true));
    }

    #[test]
    fn standalone_connection_lifecycle_stays_off_default_info() {
        assert!(connection_lifecycle_uses_info(true));
        assert!(!connection_lifecycle_uses_info(false));
    }

    #[test]
    fn stderr_reader_recovers_non_utf8_output_and_continues() {
        let mut input = b"npm error: ".to_vec();
        input.extend_from_slice(&[0x81, 0x40]);
        input.extend_from_slice(b"\r\nnext line\n");
        let mut lines = Vec::new();

        read_stderr(Cursor::new(input), |line| lines.push(line)).unwrap();

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].encoding, "non-utf8");
        assert!(lines[0].text.starts_with("npm error:"));
        assert_eq!(
            lines[0].raw_bytes_hex.as_deref(),
            Some("6e706d206572726f723a208140")
        );
        assert!(!lines[0].truncated);
        assert_eq!(lines[1].text, "next line");
        assert_eq!(lines[1].encoding, "utf-8");
    }

    #[test]
    fn stderr_reader_bounds_unterminated_lines_without_losing_following_output() {
        let mut input = vec![b'x'; STDERR_LINE_MAX_BYTES + 32];
        input.extend_from_slice(b"\nfinal line\n");
        let mut lines = Vec::new();

        read_stderr(Cursor::new(input), |line| lines.push(line)).unwrap();

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].byte_len, STDERR_LINE_MAX_BYTES + 32);
        assert_eq!(lines[0].text.len(), STDERR_LINE_MAX_BYTES);
        assert!(lines[0].truncated);
        assert_eq!(lines[1].text, "final line");
    }

    #[test]
    fn failed_initialize_poison_is_confined_to_the_old_connection() {
        let old_initialization = ConnectionInitialization::default();
        let first = old_initialization.initialize_once(|| anyhow::bail!("ambiguous transport"));

        assert!(first.is_err());
        let repeated = old_initialization
            .initialize_once(|| panic!("a failed connection must never initialize again"));
        assert!(repeated.is_err());

        let replacement_initialization = ConnectionInitialization::default();
        let second = replacement_initialization
            .initialize_once(|| {
                Ok(AdapterInitializationData {
                    capabilities: json!({ "resumeSession": true }),
                    auth_methods: Vec::new(),
                })
            })
            .unwrap();
        assert!(second.performed);
        assert_eq!(second.data.capabilities, json!({ "resumeSession": true }));
        assert!(second.data.auth_methods.is_empty());
    }

    #[test]
    fn panicking_initialize_wakes_waiters_and_poisons_the_connection() {
        let initialization = ConnectionInitialization::default();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = initialization.initialize_once(|| panic!("initialize panic"));
        }));

        assert!(panic.is_err());
        let repeated = initialization
            .initialize_once(|| panic!("a failed connection must never initialize again"));
        assert!(repeated.is_err());
    }

    #[test]
    fn cancelled_waiter_does_not_abort_shared_initialize_for_another_attempt() {
        let initialization = Arc::new(ConnectionInitialization::default());
        let attempt_a_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let session_new_count = Arc::new(AtomicUsize::new(0));
        let (initialize_started_tx, initialize_started_rx) = mpsc::channel();
        let (release_initialize_tx, release_initialize_rx) = mpsc::channel();

        let a_initialization = Arc::clone(&initialization);
        let a_cancelled = Arc::clone(&attempt_a_cancelled);
        let a_session_new_count = Arc::clone(&session_new_count);
        let attempt_a = thread::spawn(move || {
            let outcome = a_initialization
                .initialize_once(|| {
                    initialize_started_tx.send(()).unwrap();
                    release_initialize_rx.recv().unwrap();
                    Ok(AdapterInitializationData {
                        capabilities: json!({ "loadSession": true }),
                        auth_methods: Vec::new(),
                    })
                })
                .unwrap();
            if !a_cancelled.load(Ordering::SeqCst) {
                a_session_new_count.fetch_add(1, Ordering::SeqCst);
            }
            outcome
        });
        initialize_started_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();

        let b_initialization = Arc::clone(&initialization);
        let b_session_new_count = Arc::clone(&session_new_count);
        let attempt_b = thread::spawn(move || {
            let outcome = b_initialization
                .initialize_once(|| panic!("attempt B must consume the shared initialize result"))
                .unwrap();
            b_session_new_count.fetch_add(1, Ordering::SeqCst);
            outcome
        });
        attempt_a_cancelled.store(true, Ordering::SeqCst);
        release_initialize_tx.send(()).unwrap();

        let a_outcome = attempt_a.join().unwrap();
        let b_outcome = attempt_b.join().unwrap();
        assert!(a_outcome.performed);
        assert!(!b_outcome.performed);
        assert_eq!(session_new_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_old_generation_cannot_match_its_replacement() {
        let old = Arc::new(());
        let replacement = Arc::new(());

        assert!(!is_same_connection_generation(&replacement, &old, 2, 1));
        assert!(!is_same_connection_generation(&old, &old, 2, 1));
        assert!(is_same_connection_generation(&old, &old, 1, 1));
    }

    #[test]
    fn connection_creation_is_single_flight_per_key() {
        let gate = Arc::new(ConnectionCreationGate::default());
        let key = AdapterConnectionKey::new("codex-acp", Utf8PathBuf::from("/repo"));
        let first_gate = Arc::clone(&gate);
        let first_key = key.clone();
        let (first_entered_tx, first_entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first = thread::spawn(move || {
            let _guard = first_gate.enter(&first_key).unwrap();
            first_entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        first_entered_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();

        let second_gate = Arc::clone(&gate);
        let (second_entered_tx, second_entered_rx) = mpsc::channel();
        let second = thread::spawn(move || {
            let _guard = second_gate.enter(&key).unwrap();
            second_entered_tx.send(()).unwrap();
        });
        assert!(
            second_entered_rx
                .recv_timeout(Duration::from_millis(50))
                .is_err()
        );
        release_tx.send(()).unwrap();
        second_entered_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        first.join().unwrap();
        second.join().unwrap();
    }

    #[test]
    fn session_config_transactions_do_not_overlap() {
        let transaction = Arc::new(SessionConfigTransaction::default());
        let first_guard = transaction.lock().unwrap();
        let waiting_transaction = Arc::clone(&transaction);
        let (entered_tx, entered_rx) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let _guard = waiting_transaction.lock().unwrap();
            entered_tx.send(()).unwrap();
        });

        assert!(entered_rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(first_guard);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        waiter.join().unwrap();
    }
    #[test]
    fn shared_connection_authentication_is_single_flight() {
        let transaction = Arc::new(AuthenticationTransaction::default());
        let observed = transaction.revision().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first_transaction = Arc::clone(&transaction);
        let first = thread::spawn(move || {
            first_transaction.authenticate_once(observed, || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        });
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first authentication must start");

        let second_transaction = Arc::clone(&transaction);
        let second = thread::spawn(move || {
            second_transaction.authenticate_once(observed, || {
                panic!("a concurrent runtime must not authenticate twice");
            })
        });
        thread::sleep(Duration::from_millis(50));
        release_tx.send(()).unwrap();

        assert!(first.join().unwrap().unwrap());
        assert!(!second.join().unwrap().unwrap());
    }

    use crate::{
        acp::{
            elicitation::{
                ELICITATION_DEFAULT_TIMEOUT, ElicitationAction, pending_elicitation_state,
                wait_for_elicitation_response, write_pending_elicitation,
            },
            events::{load_timeline_items, permission_request_event, write_timeline_items},
            permission::{pending_permission_file, write_pending_permission},
        },
        storage::{read_json, write_json},
    };

    #[test]
    fn connection_key_is_provider_and_workspace_only() {
        let workspace = Utf8PathBuf::from("/repo");

        let first = AdapterConnectionKey::new("claude-acp", workspace.clone());
        let second = AdapterConnectionKey::new("claude-acp", workspace.clone());
        let other_provider = AdapterConnectionKey::new("codex-acp", workspace.clone());
        let other_workspace = AdapterConnectionKey::new("claude-acp", Utf8PathBuf::from("/other"));

        assert_eq!(first, second);
        assert_ne!(first, other_provider);
        assert_ne!(first, other_workspace);
    }

    #[test]
    fn provider_connection_selection_spans_workspaces() {
        let keys = [
            AdapterConnectionKey::new("claude-acp", Utf8PathBuf::from("/repo-a")),
            AdapterConnectionKey::new("claude-acp", Utf8PathBuf::from("/repo-b")),
            AdapterConnectionKey::new("codex-acp", Utf8PathBuf::from("/repo-a")),
        ];

        let selected = select_provider_connection_keys(keys.iter(), "claude-acp");

        assert_eq!(selected, vec![keys[0].clone(), keys[1].clone()]);
    }

    #[test]
    fn draining_rejects_new_requests_but_allows_shutdown_requests() {
        assert_eq!(
            request_unavailability(AdapterConnectionState::Open, false),
            None
        );
        assert_eq!(
            request_unavailability(AdapterConnectionState::Draining, false),
            Some(AcpConnectionUnavailable::Draining)
        );
        assert_eq!(
            request_unavailability(AdapterConnectionState::Draining, true),
            None
        );
        assert_eq!(
            request_unavailability(AdapterConnectionState::Closed, true),
            Some(AcpConnectionUnavailable::Closed)
        );
    }

    #[test]
    fn ask_user_question_close_drains_prompt_before_transport_shutdown() {
        let dir = tempdir().unwrap();
        let attempt_dir = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_current_attempt_node(&attempt_dir);
        let session_id = "session-ask".to_string();
        let elicitation_id = "elicit-close";
        write_pending_elicitation(
            &attempt_dir,
            &pending_elicitation_state(
                elicitation_id,
                "turn-1",
                "prompt-turn-1",
                json!(1),
                serde_json::from_value(json!({
                    "mode": "form",
                    "sessionId": session_id,
                    "message": "Choose",
                    "requestedSchema": { "type": "object", "properties": {} }
                }))
                .unwrap(),
                "1Z".to_string(),
            ),
        )
        .unwrap();

        let prompts = Arc::new(ActivePromptTracker::default());
        prompts.mark_active(&session_id);
        let worker_prompts = Arc::clone(&prompts);
        let worker_attempt_dir = attempt_dir.clone();
        let worker_session_id = session_id.clone();
        let worker = thread::spawn(move || {
            let response = wait_for_elicitation_response(
                &worker_attempt_dir,
                elicitation_id,
                ELICITATION_DEFAULT_TIMEOUT,
            )
            .unwrap();
            worker_prompts.mark_inactive(&worker_session_id);
            response
        });

        settle_attempt_for_session_close(&attempt_dir, &session_id, None, || true);
        assert!(
            prompts
                .wait_for_sessions(std::slice::from_ref(&session_id), Duration::from_secs(1))
                .unwrap()
        );
        let response = worker.join().unwrap();
        assert!(matches!(response.action, ElicitationAction::Cancel));
        assert_eq!(prompts.count(), 0);
    }

    #[test]
    fn prompt_drain_is_bounded_when_worker_does_not_finish() {
        let prompts = ActivePromptTracker::default();
        let session_id = "session-stuck".to_string();
        prompts.mark_active(&session_id);

        assert!(
            !prompts
                .wait_for_sessions(std::slice::from_ref(&session_id), Duration::from_millis(20))
                .unwrap()
        );
        assert_eq!(prompts.count_for_session(&session_id), 1);
    }

    #[test]
    fn settling_one_established_session_does_not_affect_another_session() {
        let prompts = ActivePromptTracker::default();
        prompts.mark_active("session-a");
        prompts.mark_active("session-b");

        prompts.mark_inactive("session-a");

        assert_eq!(prompts.count_for_session("session-a"), 0);
        assert_eq!(prompts.count_for_session("session-b"), 1);
        assert_eq!(prompts.count(), 1);
    }

    #[test]
    fn session_id_routes_direct_and_nested_updates() {
        let direct = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": "session-a" }
        });
        let nested = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "update": { "sessionId": "session-b" } }
        });

        assert_eq!(session_id_from_frame(&direct), Some("session-a"));
        assert_eq!(session_id_from_frame(&nested), Some("session-b"));
    }

    #[test]
    fn unsupported_inbound_requests_reply_jsonrpc_method_not_found() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "cursor/ask_question",
            "params": {
                "toolCallId": "call_123",
                "questions": []
            }
        });
        assert_eq!(
            unsupported_client_inbound_reply(&request),
            Some(json!({
                "jsonrpc": "2.0",
                "id": 42,
                "error": {
                    "code": JSONRPC_METHOD_NOT_FOUND_CODE,
                    "message": "Method not found",
                }
            }))
        );

        let string_id = json!({
            "jsonrpc": "2.0",
            "id": "req-1",
            "method": "fs/read_text_file",
            "params": { "path": "/tmp/x" }
        });
        assert_eq!(
            unsupported_client_inbound_reply(&string_id).unwrap()["id"],
            json!("req-1")
        );

        let null_id = json!({
            "jsonrpc": "2.0",
            "id": null,
            "method": "cursor/create_plan",
            "params": {}
        });
        assert_eq!(
            unsupported_client_inbound_reply(&null_id).unwrap()["id"],
            json!(null)
        );
    }

    #[test]
    fn handled_or_notification_inbound_frames_do_not_reply_method_not_found() {
        for method in [
            "session/update",
            "session/request_permission",
            "elicitation/create",
        ] {
            let request = json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": method,
                "params": { "sessionId": "session-1" }
            });
            assert_eq!(unsupported_client_inbound_reply(&request), None, "{method}");
        }

        let notification = json!({
            "jsonrpc": "2.0",
            "method": "cursor/update_todos",
            "params": { "todos": [] }
        });
        assert_eq!(unsupported_client_inbound_reply(&notification), None);
    }

    #[test]
    fn session_frame_arriving_before_route_registration_is_delivered() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let frame = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "session-early",
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [{ "name": "review" }]
                }
            }
        });

        assert!(route_or_buffer_session_frame(
            &routes,
            &early_frames,
            "session-early",
            frame.clone(),
            128,
            std::time::Instant::now(),
        ));
        let receiver =
            register_session_route_state("test-adapter", "session-early", &routes, &early_frames);

        assert_eq!(receiver.try_recv().unwrap(), frame);
        assert_eq!(receiver.try_recv(), Err(SessionRouteTryRecvError::Empty));
    }

    #[test]
    fn subagent_announcement_routes_child_frames_through_the_parent_queue() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let receiver =
            register_session_route_state("test-adapter", "parent", &routes, &early_frames);
        let now = std::time::Instant::now();
        let announcement = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "parent", "update": {
                "sessionUpdate": "subagent_update", "sessionId": "child",
                "state": { "state": "running" }
            }}
        });
        let prompt = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "child", "update": {
                "sessionUpdate": "session_message", "messageId": "launch-1",
                "senderSessionId": "parent", "recipientSessionId": "child",
                "content": [{ "type": "text", "text": "Inspect the files" }]
            }}
        });
        let permission = json!({
            "jsonrpc": "2.0", "id": "permission-1", "method": "session/request_permission",
            "params": { "sessionId": "child", "toolCall": { "toolCallId": "read-1" } }
        });
        for (session, frame) in [
            ("parent", &announcement),
            ("child", &prompt),
            ("child", &permission),
        ] {
            assert!(route_or_buffer_session_frame(
                &routes,
                &early_frames,
                session,
                frame.clone(),
                256,
                now,
            ));
        }

        assert_eq!(receiver.try_recv().unwrap(), announcement);
        assert_eq!(receiver.try_recv(), Ok(prompt));
        assert_eq!(receiver.try_recv(), Ok(permission));
        assert_eq!(receiver.try_recv(), Err(SessionRouteTryRecvError::Empty));
        assert_eq!(
            routes.lock().unwrap()["parent"]
                .watermark()
                .unwrap()
                .sequence(),
            3
        );
    }

    #[test]
    fn nested_subagent_routes_close_with_their_owner_without_closing_other_sessions() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let receiver =
            register_session_route_state("test-adapter", "parent", &routes, &early_frames);
        let other = register_session_route_state("test-adapter", "other", &routes, &early_frames);
        let now = std::time::Instant::now();
        for (parent, child) in [("parent", "child"), ("child", "grandchild")] {
            let frame = json!({
                "method": "session/update", "params": { "sessionId": parent, "update": {
                    "sessionUpdate": "subagent_update", "sessionId": child,
                    "state": { "state": "running" }
                }}
            });
            assert!(route_or_buffer_session_frame(
                &routes,
                &early_frames,
                parent,
                frame.clone(),
                128,
                now,
            ));
            assert_eq!(receiver.try_recv(), Ok(frame));
        }
        let generation = routes.lock().unwrap()["parent"]
            .watermark()
            .unwrap()
            .route_generation();
        assert!(unregister_session_route_state(
            "parent",
            Some(generation),
            &routes,
            &early_frames,
        ));
        assert_eq!(routes.lock().unwrap().len(), 1);
        let frame = json!({ "method": "session/update", "params": { "sessionId": "other" } });
        assert!(route_or_buffer_session_frame(
            &routes,
            &early_frames,
            "other",
            frame.clone(),
            64,
            now,
        ));
        assert_eq!(other.try_recv(), Ok(frame));
    }

    #[test]
    fn subagent_announcement_cannot_take_over_another_root_route() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let parent = register_session_route_state("test-adapter", "parent", &routes, &early_frames);
        let other = register_session_route_state("test-adapter", "other", &routes, &early_frames);
        let now = std::time::Instant::now();
        let announcement = json!({
            "method": "session/update", "params": { "sessionId": "parent", "update": {
                "sessionUpdate": "subagent_update", "sessionId": "other",
                "state": { "state": "running" }
            }}
        });
        assert!(route_or_buffer_session_frame(
            &routes,
            &early_frames,
            "parent",
            announcement.clone(),
            128,
            now,
        ));
        assert_eq!(parent.try_recv(), Ok(announcement));
        let frame = json!({ "method": "session/update", "params": { "sessionId": "other" } });
        assert!(route_or_buffer_session_frame(
            &routes,
            &early_frames,
            "other",
            frame.clone(),
            64,
            now,
        ));
        assert_eq!(other.try_recv(), Ok(frame));
        assert_eq!(parent.try_recv(), Err(SessionRouteTryRecvError::Empty));
    }

    #[test]
    fn session_route_preserves_stdout_receipt_time() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-observed");
        let received_at = std::time::Instant::now() - Duration::from_millis(75);
        assert!(sender.send_at(json!({ "kind": "observed" }), 48, received_at));

        let observed = receiver.try_recv_observed().unwrap();
        assert_eq!(observed.value, json!({ "kind": "observed" }));
        assert_eq!(observed.bytes, 48);
        assert_eq!(observed.received_at, received_at);
    }

    #[test]
    fn early_session_route_preserves_stdout_receipt_time() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let received_at = std::time::Instant::now() - Duration::from_millis(50);
        let frame = json!({
            "method": "session/update",
            "params": { "sessionId": "session-early-observed" }
        });
        assert!(route_or_buffer_session_frame(
            &routes,
            &early_frames,
            "session-early-observed",
            frame.clone(),
            96,
            received_at,
        ));

        let receiver = register_session_route_state(
            "test-adapter",
            "session-early-observed",
            &routes,
            &early_frames,
        );
        let observed = receiver.try_recv_observed().unwrap();
        assert_eq!(observed.value, frame);
        assert_eq!(observed.received_at, received_at);
    }

    #[test]
    fn session_event_pump_drains_route_while_runtime_is_idle() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-pump");
        let pump = SessionEventPump::start(receiver);
        for index in 0..32 {
            assert!(sender.send(json!({ "index": index }), 32));
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut observed = Vec::new();
        while observed.len() < 32 && std::time::Instant::now() < deadline {
            match pump.try_recv() {
                Ok(value) => observed.push(value["index"].as_u64().unwrap()),
                Err(SessionRouteTryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
                Err(SessionRouteTryRecvError::Disconnected) => break,
            }
        }
        assert_eq!(observed, (0..32).collect::<Vec<_>>());
        pump.close();
    }

    #[test]
    fn session_event_pump_waits_for_frame_arriving_after_response_queue_is_empty() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-delayed-replay");
        let pump = SessionEventPump::start(receiver);
        let producer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            assert!(sender.send(
                json!({
                    "method": "session/update",
                    "params": {
                        "sessionId": "session-delayed-replay",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "No response requested." }
                        }
                    }
                }),
                128,
            ));
        });

        let value = pump.recv_timeout(Duration::from_millis(250)).unwrap();
        assert_eq!(
            value
                .pointer("/params/update/content/text")
                .and_then(Value::as_str),
            Some("No response requested.")
        );
        producer.join().unwrap();
        pump.close();
    }

    #[test]
    fn session_event_pump_consumes_route_watermarks_in_order() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-watermark");
        let pump = SessionEventPump::start(receiver);
        let empty_watermark = sender.watermark().expect("empty route watermark");
        assert_eq!(empty_watermark.sequence(), 0);
        assert!(!empty_watermark.is_closed());
        assert!(pump.has_consumed(empty_watermark));

        assert!(sender.send(json!({ "kind": "systemError" }), 32));
        let terminal_watermark = sender.watermark().expect("terminal watermark");
        assert!(sender.send(json!({ "kind": "response-adjacent" }), 32));
        let response_watermark = sender.watermark().expect("response watermark");

        assert_eq!(
            terminal_watermark.route_generation(),
            response_watermark.route_generation()
        );
        assert_eq!(terminal_watermark.sequence(), 1);
        assert_eq!(response_watermark.sequence(), 2);
        assert!(!pump.has_consumed(terminal_watermark));

        assert_eq!(
            pump.recv_timeout(Duration::from_secs(1)).unwrap()["kind"],
            json!("systemError")
        );
        assert!(pump.has_consumed(terminal_watermark));
        assert!(!pump.has_consumed(response_watermark));

        assert_eq!(
            pump.recv_timeout(Duration::from_secs(1)).unwrap()["kind"],
            json!("response-adjacent")
        );
        assert!(pump.has_consumed(response_watermark));
        pump.close();
    }

    #[test]
    fn session_event_pump_does_not_consume_prefetched_frames_before_processing() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-prefetched");
        let pump = SessionEventPump::start(receiver);
        assert!(sender.send(json!({ "index": 1 }), 32));
        let first_watermark = sender.watermark().expect("first watermark");
        assert!(sender.send(json!({ "index": 2 }), 32));
        let second_watermark = sender.watermark().expect("second watermark");

        let first = pump.recv_timeout_observed(Duration::from_secs(1)).unwrap();
        let second = pump.recv_timeout_observed(Duration::from_secs(1)).unwrap();
        assert_eq!(first.sequence, first_watermark.sequence());
        assert_eq!(second.sequence, second_watermark.sequence());

        assert!(!pump.has_consumed(first_watermark));
        assert!(!pump.has_consumed(second_watermark));

        pump.acknowledge_consumed(first.sequence).unwrap();
        assert!(pump.has_consumed(first_watermark));
        assert!(!pump.has_consumed(second_watermark));

        pump.acknowledge_consumed(second.sequence).unwrap();
        assert!(pump.has_consumed(second_watermark));
        pump.close();
    }

    #[test]
    fn session_event_pump_rejects_watermark_from_replaced_route() {
        let (first_sender, first_receiver) = session_route_pair("test-adapter", "session-replaced");
        let first_pump = SessionEventPump::start(first_receiver);
        assert!(first_sender.send(json!({ "route": "first" }), 16));
        let first_watermark = first_sender.watermark().unwrap();
        let _ = first_pump.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(first_pump.has_consumed(first_watermark));

        let (second_sender, second_receiver) =
            session_route_pair("test-adapter", "session-replaced");
        let second_pump = SessionEventPump::start(second_receiver);
        assert!(second_sender.send(json!({ "route": "second" }), 16));
        let second_watermark = second_sender.watermark().unwrap();
        let _ = second_pump.recv_timeout(Duration::from_secs(1)).unwrap();

        assert!(!second_pump.has_consumed(first_watermark));
        assert!(second_pump.has_consumed(second_watermark));
        first_pump.close();
        second_pump.close();
    }

    #[test]
    fn unrouted_warning_rate_limit_summarizes_repeated_frames() {
        let mut warnings = std::collections::HashMap::new();
        let started = std::time::Instant::now();

        assert_eq!(
            record_unrouted_warning(
                &mut warnings,
                "session/update:agent_message_chunk".to_string(),
                started,
            ),
            Some(0)
        );
        for _ in 0..9_999 {
            assert_eq!(
                record_unrouted_warning(
                    &mut warnings,
                    "session/update:agent_message_chunk".to_string(),
                    started + Duration::from_secs(1),
                ),
                None
            );
        }
        assert_eq!(
            record_unrouted_warning(
                &mut warnings,
                "session/update:agent_message_chunk".to_string(),
                started + Duration::from_secs(60),
            ),
            Some(9_999)
        );
    }

    #[test]
    fn session_route_preserves_order_under_sustained_load() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-1");
        let producer = thread::spawn(move || {
            for index in 0..10_000_u64 {
                let value = json!({
                    "index": index,
                    "payload": format!("frame-{index:05}-abcdefghijklmnopqrstuvwxyz")
                });
                let frame_bytes = serde_json::to_vec(&value).unwrap().len();
                assert!(sender.send(value, frame_bytes));
            }
        });

        for expected in 0..10_000_u64 {
            loop {
                match receiver.try_recv() {
                    Ok(value) => {
                        let expected_value = json!({
                            "index": expected,
                            "payload": format!("frame-{expected:05}-abcdefghijklmnopqrstuvwxyz")
                        });
                        assert_eq!(
                            serde_json::to_vec(&value).unwrap(),
                            serde_json::to_vec(&expected_value).unwrap()
                        );
                        break;
                    }
                    Err(SessionRouteTryRecvError::Empty) => thread::yield_now(),
                    Err(SessionRouteTryRecvError::Disconnected) => {
                        panic!("session route disconnected before all frames were received")
                    }
                }
            }
        }
        producer.join().unwrap();
    }

    #[test]
    fn session_route_does_not_block_shared_reader_at_pump_frame_limit() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-1");
        for index in 0..256_u64 {
            assert!(sender.send(json!({ "index": index }), 1));
        }
        let started = std::time::Instant::now();
        assert!(sender.send(json!({ "index": 256 }), 1));
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(receiver.try_recv().is_ok());
    }

    #[test]
    fn session_route_does_not_block_shared_reader_at_pump_byte_limit() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-1");
        assert!(sender.send(json!({ "index": 0 }), 4 * 1024 * 1024));
        let started = std::time::Instant::now();
        assert!(sender.send(json!({ "index": 1 }), 1));
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(receiver.try_recv().is_ok());
    }

    #[test]
    fn session_route_allows_one_oversized_frame_when_empty() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-1");
        assert!(sender.send(json!({ "large": true }), 8 * 1024 * 1024));
        assert_eq!(receiver.try_recv().unwrap()["large"], json!(true));
    }

    #[test]
    fn dropping_receiver_rejects_subsequent_send() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-1");
        drop(receiver);
        assert!(!sender.send(json!({ "afterDrop": true }), 1));
    }

    #[test]
    fn closing_route_rejects_new_frames_and_allows_receiver_to_drain() {
        let (sender, receiver) = session_route_pair("test-adapter", "session-1");
        for index in 0..256_u64 {
            assert!(sender.send(json!({ "index": index }), 1));
        }
        let closing_sender = sender.clone();
        closing_sender.close();
        assert!(!sender.send(json!({ "afterClose": true }), 1));
        for expected in 0..256_u64 {
            assert_eq!(
                receiver.try_recv().unwrap()["index"].as_u64(),
                Some(expected)
            );
        }
        assert_eq!(
            receiver.try_recv(),
            Err(SessionRouteTryRecvError::Disconnected)
        );
    }

    #[test]
    fn saturated_session_route_does_not_delay_another_session() {
        let routes = Mutex::new(HashMap::new());
        let early_frames = Mutex::new(EarlySessionFrames::default());
        let receiver_a =
            register_session_route_state("test-adapter", "session-a", &routes, &early_frames);
        let receiver_b =
            register_session_route_state("test-adapter", "session-b", &routes, &early_frames);
        for index in 0..1_024_u64 {
            assert!(route_or_buffer_session_frame(
                &routes,
                &early_frames,
                "session-a",
                json!({ "index": index }),
                16 * 1024,
                std::time::Instant::now(),
            ));
        }

        let started = std::time::Instant::now();
        assert!(route_or_buffer_session_frame(
            &routes,
            &early_frames,
            "session-b",
            json!({ "response": "ready" }),
            32,
            std::time::Instant::now(),
        ));
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(receiver_b.try_recv().unwrap()["response"], json!("ready"));
        drop(receiver_a);
    }

    #[test]
    fn session_close_settles_pending_permission_and_snapshot() {
        let dir = tempdir().unwrap();
        let attempt_dir = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        write_current_attempt_node(&attempt_dir);
        let request_id = "close";
        write_pending_permission(
            &attempt_dir,
            request_id,
            "turn-1",
            "prompt-event-1",
            json!({
                "sessionId": "session-1",
                "toolCall": {
                    "toolCallId": "tool-1",
                    "title": "Read file"
                },
                "options": [{ "optionId": "allow", "name": "Allow" }]
            }),
            "1Z".to_string(),
        )
        .unwrap();
        let mut pending = permission_request_event(
            1,
            request_id.to_string(),
            json!({
                "sessionId": "session-1",
                "toolCall": {
                    "toolCallId": "tool-1",
                    "title": "Read file"
                },
                "options": [{ "optionId": "allow", "name": "Allow" }]
            }),
        );
        pending.id = format!("permission-{request_id}");
        write_timeline_items(&attempt_dir.join("acp.timeline.jsonl"), &[pending]).unwrap();
        write_json(
            &attempt_dir.join("acp.snapshot.json"),
            &json!({
                "sessionId": "session-1",
                "status": "running",
                "stopReason": null,
                "createdAt": "1Z"
            }),
        )
        .unwrap();

        settle_attempt_for_session_close(&attempt_dir, "session-1", None, || true);
        let header = crate::acp::events::read_lifecycle_header_snapshot(
            &attempt_dir.join("acp.snapshot.json"),
        )
        .unwrap();
        persist_cancelled_session_snapshot(&attempt_dir, header.as_ref()).unwrap();

        assert!(!pending_permission_file(&attempt_dir, request_id).exists());
        let items = load_timeline_items(&attempt_dir.join("acp.timeline.jsonl")).unwrap();
        let permission = items
            .iter()
            .find(|item| item.id == "permission-close")
            .unwrap();
        assert_eq!(permission.status.as_deref(), Some("cancelled"));
        let snapshot: serde_json::Value =
            read_json(&attempt_dir.join("acp.snapshot.json")).unwrap();
        assert_eq!(
            snapshot
                .get("latestTurnStatus")
                .and_then(|value| value.as_str()),
            Some("cancelled")
        );
        assert_eq!(
            snapshot.get("stopReason").and_then(|value| value.as_str()),
            Some("cancelled")
        );
        assert!(!attempt_dir.join("acp.session.json").exists());
    }
}
