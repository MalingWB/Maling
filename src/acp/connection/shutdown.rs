use super::*;

const MAX_PARALLEL_CLOSE: usize = 4;
const TERMINATION_RESERVE: Duration = Duration::from_secs(2);
type Bindings = Arc<Mutex<HashMap<String, LiveAcpSession>>>;

/// A zero budget requests submission only. Keep the original group owner live
/// until the OS confirms exit, and never equate submission with confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionCloseOutcome {
    Confirmed,
    Submitted { pending_groups: usize },
}

impl ConnectionCloseOutcome {
    pub(crate) fn require_confirmation(self) -> Result<()> {
        match self {
            Self::Confirmed => Ok(()),
            Self::Submitted { pending_groups } => bail!("unconfirmed ACP groups: {pending_groups}"),
        }
    }
}

fn confirmation_deadline(timeout: Duration) -> Option<Instant> {
    (!timeout.is_zero()).then(|| Instant::now() + timeout)
}

struct ClosingGroup {
    connection: Arc<AdapterConnection>,
    sessions: HashMap<String, Vec<(Utf8PathBuf, LiveAcpSession)>>,
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn live_route(connection: &AdapterConnection, session: &LiveAcpSession) -> bool {
    connection.generation() == session.connection_generation
        && connection
            .session_route_watermark(&session.session_id)
            .is_some_and(|route| {
                !route.is_closed() && route.route_generation() == session.route_generation
            })
}

// A successful close removes its own route. Provider draining also detaches
// the pump before the pool owner sends close. Neither permits a newer route.
fn not_replaced(connection: &AdapterConnection, session: &LiveAcpSession) -> bool {
    connection.generation() == session.connection_generation
        && connection
            .session_route_watermark(&session.session_id)
            .is_none_or(|route| route.route_generation() == session.route_generation)
}

fn still_bound(bindings: &Bindings, path: &Utf8Path, session: &LiveAcpSession) -> bool {
    bindings
        .lock()
        .is_ok_and(|map| map.get(path.as_str()) == Some(session))
}

impl AdapterConnectionManager {
    fn current_session(
        &self,
        path: &Utf8Path,
    ) -> Result<Option<(Arc<AdapterConnection>, LiveAcpSession)>> {
        let Some(session) = self.attempt_session(path) else {
            return Ok(None);
        };
        let connection = self
            .connections
            .lock()
            .map_err(|_| anyhow!("ACP connection manager lock poisoned"))?
            .get(&session.key)
            .cloned();
        if let Some(connection) = connection
            && live_route(&connection, &session)
            && still_bound(&self.attempt_sessions, path, &session)
        {
            return Ok(Some((connection, session)));
        }
        self.unregister_attempt_session_if_matches(path, &session);
        Ok(None)
    }

    pub fn cancel_attempt_prompt(&self, path: &Utf8Path) -> Result<bool> {
        let Some((connection, session)) = self.current_session(path)? else {
            return Ok(false);
        };
        let frame = connection.cancel_route(
            &session.session_id,
            Some(session.route_generation),
            Instant::now() + super::super::client::SESSION_CLOSE_TIMEOUT,
        )?;
        if still_bound(&self.attempt_sessions, path, &session) {
            // The frame has already been delivered. Raw appends diagnose
            // failure centrally without changing the control outcome.
            let _ = append_raw_frame(
                &path.join("acp.raw.jsonl"),
                "outbound",
                frame,
                CLOSE_RAW_MAX_SIZE,
                CLOSE_RAW_TARGET_SIZE,
            );
        }
        Ok(true)
    }

    pub fn close_attempt_session_bounded(
        &self,
        path: &Utf8Path,
        timeout: Duration,
    ) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        let Some((connection, session)) = self.current_session(path)? else {
            return Ok(false);
        };
        let header = read_lifecycle_header_snapshot(&path.join("acp.snapshot.json"))?;
        match self.begin_attempt_session_detach_if_matches(path, &session) {
            AttemptSessionUnregisterOutcome::NotRegistered => return Ok(false),
            AttemptSessionUnregisterOutcome::ProviderSessionStillReferenced => {
                // Shared detach has already released this attempt. A new
                // binding on the same path invalidates outstanding cleanup.
                let current = || {
                    !remaining(deadline).is_zero()
                        && not_replaced(&connection, &session)
                        && self
                            .attempt_sessions
                            .lock()
                            .is_ok_and(|bindings| !bindings.contains_key(path.as_str()))
                };
                settle_attempt_for_session_close(
                    path,
                    &session.session_id,
                    header.as_ref(),
                    current,
                );
                if current() {
                    persist_cancelled_session_snapshot(path, header.as_ref())?;
                }
                return Ok(true);
            }
            AttemptSessionUnregisterOutcome::LastProviderSessionReference => {}
        }
        if !live_route(&connection, &session) || remaining(deadline).is_zero() {
            return Ok(false);
        }
        let id = &session.session_id;
        if connection.active_prompt_count_for_session(id) > 0 {
            connection.cancel_route(id, Some(session.route_generation), deadline)?;
        }
        settle_attempt_for_session_close(path, id, header.as_ref(), || {
            !remaining(deadline).is_zero()
                && not_replaced(&connection, &session)
                && still_bound(&self.attempt_sessions, path, &session)
        });
        if !connection.wait_for_prompt_drain(std::slice::from_ref(id), remaining(deadline))? {
            bail!("ACP prompt drain timed out");
        }
        if !still_bound(&self.attempt_sessions, path, &session) {
            return Ok(false);
        }
        connection.close_session_until(id, Some(session.route_generation), deadline, None)?;
        let current = not_replaced(&connection, &session)
            && still_bound(&self.attempt_sessions, path, &session);
        self.unregister_attempt_session_if_matches(path, &session);
        if current && !remaining(deadline).is_zero() {
            persist_cancelled_session_snapshot(path, header.as_ref())?;
        }
        Ok(true)
    }

    pub fn begin_shutdown(&self) {
        let gate = &self.creation_gate;
        let mut entries = gate.state.lock().unwrap_or_else(|e| e.into_inner());
        gate.stopped.store(true, Ordering::Release);
        for active in entries.in_flight.values_mut() {
            *active = false;
        }
        gate.changed.notify_all();
    }

    pub fn close_workspace_connections_bounded(
        &self,
        root: &Utf8Path,
        timeout: Duration,
    ) -> Result<ConnectionCloseOutcome> {
        self.close_matching(
            |key| key.workspace_root == root,
            confirmation_deadline(timeout),
            AdapterShutdownReason::WorkspaceClose,
        )
    }

    pub fn close_provider_connections_bounded(
        &self,
        provider: &str,
        timeout: Duration,
    ) -> Result<ConnectionCloseOutcome> {
        self.close_matching(
            |key| key.provider_id == provider,
            confirmation_deadline(timeout),
            AdapterShutdownReason::ProviderClose,
        )
    }

    pub fn close_all_connections_bounded(
        &self,
        timeout: Duration,
    ) -> Result<ConnectionCloseOutcome> {
        self.close_matching(
            |_| true,
            confirmation_deadline(timeout),
            AdapterShutdownReason::AllConnectionsClose,
        )
    }

    pub fn close_all_connections_until(&self, deadline: Instant) -> Result<()> {
        self.close_matching(
            |_| true,
            Some(deadline),
            AdapterShutdownReason::AllConnectionsClose,
        )
        .and_then(ConnectionCloseOutcome::require_confirmation)
    }

    fn close_matching(
        &self,
        matches: impl Fn(&AdapterConnectionKey) -> bool,
        confirmation: Option<Instant>,
        reason: AdapterShutdownReason,
    ) -> Result<ConnectionCloseOutcome> {
        let deadline = confirmation.unwrap_or_else(Instant::now);
        let mut errors = Vec::new();
        // A submitted termination still needs a signalled leader and an empty
        // process group. Small budgets cannot spend most of their time waiting
        // for an unresponsive adapter. Keep the desktop reserve capped at 2 s.
        let budget = remaining(deadline);
        let protocol_deadline = deadline - TERMINATION_RESERVE.min(budget - budget / 3);
        let groups = {
            let mut entries = self.creation_gate.lock()?;
            let mut pool = self
                .connections
                .lock()
                .map_err(|_| anyhow!("ACP connection manager lock poisoned"))?;
            let attempts = self
                .attempt_sessions
                .lock()
                .map_err(|_| anyhow!("ACP attempt session lock poisoned"))?;
            for (key, active) in entries.in_flight.iter_mut() {
                if matches(key) {
                    *active = false;
                }
            }
            let mut groups = HashMap::new();
            pool.retain(|key, conn| {
                if !matches(key) {
                    return true;
                }
                if let Err(err) = conn.begin_draining() {
                    errors.push(err.to_string());
                }
                groups.insert(
                    key.clone(),
                    ClosingGroup {
                        connection: Arc::clone(conn),
                        sessions: HashMap::new(),
                    },
                );
                false
            });
            for (path, session) in attempts.iter() {
                if let Some(group) = groups.get_mut(&session.key)
                    && group.connection.generation() == session.connection_generation
                {
                    group
                        .sessions
                        .entry(session.session_id.clone())
                        .or_default()
                        .push((path.into(), session.clone()));
                }
            }
            Arc::new(groups.into_values().collect::<Vec<_>>())
        };
        if groups.is_empty() {
            return Ok(ConnectionCloseOutcome::Confirmed);
        }
        for group in groups.iter() {
            group
                .connection
                .log_lifecycle("acp_connection_draining", reason.as_str());
        }
        // A full stdin pipe can block even the first protocol frame. Keep the
        // process handles accessible to the caller outside the protocol workers.
        if confirmation.is_some() && groups.iter().any(|g| !g.sessions.is_empty()) {
            close_protocol(
                &groups,
                &self.attempt_sessions,
                protocol_deadline,
                &mut errors,
            );
        }
        // Submit all targets first. Waiting on any individual group here can
        // otherwise spend the remaining budget before the last gets a signal.
        let mut pending = Vec::with_capacity(groups.len());
        let mut pending_groups = 0;
        for group in groups.iter() {
            let conn = &group.connection;
            conn.close_transport(reason);
            let child = conn.child.lock().unwrap_or_else(|e| e.into_inner());
            match child.submit_force(confirmation) {
                Ok(Some(handle)) => pending.push(handle),
                Ok(None) => {}
                Err(error) => {
                    pending_groups += 1;
                    errors.push(format!("group {}: {error}", conn.generation()));
                }
            }
        }
        if let Some(deadline) = confirmation {
            if let Err(error) = crate::process::confirm_process_groups(pending, deadline) {
                pending_groups = groups
                    .iter()
                    .filter(|group| {
                        group
                            .connection
                            .child
                            .try_lock()
                            .ok()
                            .is_none_or(|child| child.confirmed_status().is_none())
                    })
                    .count();
                errors.push(format!("unconfirmed ACP groups: {error}"));
            }
        } else {
            pending_groups += pending.len();
        }
        for group in groups.iter() {
            log_adapter_exit(&group.connection, true);
        }
        {
            let mut attempts = self
                .attempt_sessions
                .lock()
                .map_err(|_| anyhow!("ACP attempt session lock poisoned"))?;
            for (path, expected) in groups.iter().flat_map(|g| g.sessions.values().flatten()) {
                if attempts.get(path.as_str()) == Some(expected) {
                    attempts.remove(path.as_str());
                }
            }
        }
        info!(
            event = "acp_shutdown_summary",
            groups = groups.len(),
            errors = errors.len(),
            pending_groups,
            "ACP shutdown summary"
        );
        if errors.is_empty() {
            Ok(if pending_groups == 0 {
                ConnectionCloseOutcome::Confirmed
            } else {
                ConnectionCloseOutcome::Submitted { pending_groups }
            })
        } else {
            bail!("failed to close ACP sessions: {}", errors.join("; "))
        }
    }
}

fn close_protocol(
    groups: &Arc<Vec<ClosingGroup>>,
    bindings: &Bindings,
    deadline: Instant,
    errors: &mut Vec<String>,
) {
    let next = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    let mut workers = 0;
    for _ in 0..groups.len().min(MAX_PARALLEL_CLOSE) {
        let (tx, groups, bindings, next) = (
            tx.clone(),
            Arc::clone(groups),
            Arc::clone(bindings),
            Arc::clone(&next),
        );
        match thread::Builder::new().spawn(move || {
            while let Some(group) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                let mut failures = Vec::new();
                if remaining(deadline).is_zero() {
                    break;
                }
                group.close(&bindings, deadline, &mut failures);
                if tx.send(failures).is_err() {
                    break;
                }
            }
        }) {
            Ok(_) => workers += 1,
            Err(error) => errors.push(format!("ACP shutdown worker: {error}")),
        }
    }
    drop(tx);
    for done in 0..groups.len() {
        match rx.recv_timeout(remaining(deadline)) {
            Ok(failures) => errors.extend(failures),
            Err(error) => {
                errors.push(format!("ACP protocol shutdown incomplete ({done}/{} groups, {workers} workers): {error}", groups.len()));
                break;
            }
        }
    }
}

impl ClosingGroup {
    fn close(&self, bindings: &Bindings, deadline: Instant, failures: &mut Vec<String>) {
        let connection = &self.connection;
        let current = |path: &Utf8Path, session: &LiveAcpSession| {
            !remaining(deadline).is_zero()
                && not_replaced(connection, session)
                && still_bound(bindings, path, session)
        };
        let mut targets = HashMap::<_, Vec<_>>::new();
        for (id, attempts) in &self.sessions {
            for (path, session) in attempts {
                if !current(path, session) {
                    continue;
                }
                let header = read_lifecycle_header_snapshot(&path.join("acp.snapshot.json"));
                let can_settle = header.is_ok();
                let expected = match header {
                    Ok(header) => header,
                    Err(error) => {
                        failures.push(format!("group {}: {error}", connection.generation()));
                        None
                    }
                };
                if !current(path, session) {
                    continue;
                }
                let targets = targets.entry(id).or_default();
                let route = connection
                    .session_route_watermark(id)
                    .map(SessionRouteWatermark::route_generation);
                if route.is_some_and(|generation| generation != session.route_generation) {
                    continue;
                }
                if targets.is_empty()
                    && connection.active_prompt_count_for_session(id) > 0
                    && let Err(error) = connection.cancel_controlled(SessionControl {
                        session_id: id,
                        generation: route,
                        deadline,
                        group_watchdog: true,
                    })
                {
                    failures.push(format!("group {}: {error}", connection.generation()));
                }
                if current(path, session) {
                    if can_settle {
                        settle_attempt_for_session_close(path, id, expected.as_ref(), || {
                            current(path, session)
                        });
                    }
                    targets.push((path, session, expected));
                }
            }
        }
        let ids = targets.keys().copied().cloned().collect::<Vec<_>>();
        match connection.wait_for_prompt_drain(&ids, remaining(deadline)) {
            Ok(true) => {}
            Ok(false) => failures.push("ACP prompt drain timed out".into()),
            Err(error) => failures.push(error.to_string()),
        }
        for (id, attempts) in targets {
            let Some((path, session, _)) = attempts
                .iter()
                .find(|(path, session, _)| current(path, session))
            else {
                if remaining(deadline).is_zero() {
                    failures.push("ACP protocol deadline elapsed".into());
                }
                continue;
            };
            let raw = path.join("acp.raw.jsonl");
            let route = connection
                .session_route_watermark(id)
                .map(SessionRouteWatermark::route_generation);
            if route.is_some_and(|generation| generation != session.route_generation) {
                continue;
            }
            if let Err(error) = connection.close_controlled(
                SessionControl {
                    session_id: id,
                    generation: route,
                    deadline,
                    group_watchdog: true,
                },
                Some(&raw),
            ) {
                failures.push(format!("group {}: {error}", connection.generation()));
                continue;
            }
            for (path, session, expected) in attempts {
                if current(path, session)
                    && let Err(error) = persist_cancelled_session_snapshot(path, expected.as_ref())
                {
                    failures.push(format!("group {}: {error}", connection.generation()));
                }
            }
        }
    }
}
