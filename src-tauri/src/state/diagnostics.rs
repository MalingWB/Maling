use super::*;
use gold_band::acp::client::{ModelConfigUnavailable, doctor_diagnostic_error};
use gold_band::config::AgentLaunchResolution;
#[cfg(test)]
use probes::Ticket;
use probes::{Control, Key, Report};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

struct Prepared {
    key: Key,
    scope: Scope,
    reason: Reason,
    launch: ResolvedAgentLaunch,
}

#[derive(Default)]
enum PreparationChange {
    #[default]
    None,
    Invalidated,
    Activated,
}

impl Prepared {
    fn current(&self) -> bool {
        current_agent_launch_generation(&self.key.agent, &self.launch.fingerprint)
            == Some(self.key.generation)
    }
}

pub(crate) fn launch_inputs_equal(a: &ManagedAgentConfig, b: &ManagedAgentConfig) -> bool {
    a.adapter.command == b.adapter.command
        && a.adapter.args == b.adapter.args
        && a.adapter.env == b.adapter.env
        && a.executable_path == b.executable_path
}

impl DesktopState {
    pub(crate) fn startup_agents(&self) -> Result<Vec<ManagedAgentId>> {
        let ctx = self.context()?;
        if self.setup_active.load(Ordering::Acquire)
            || matches!(
                ctx.config.onboarding,
                Some(gold_band::onboarding::model::OnboardingState::Pending { .. })
            )
            || self.diagnostics_started.swap(true, Ordering::AcqRel)
        {
            return Ok(vec![]);
        }
        Ok(ctx.config.agents.into_keys().collect())
    }

    pub(crate) fn cancel_agent_probe(&self, id: &str) {
        self.agent_diagnostic_runs.cancel(id)
    }

    pub(crate) async fn probe<R: tauri::Runtime>(
        handle: AppHandle<R>,
        id: ManagedAgentId,
        reason: Reason,
        request: String,
        model: Option<String>,
        project: Option<String>,
        workspace: Option<String>,
        resolved: Option<AgentLaunchResolution>,
    ) -> Outcome {
        let started = tokio::time::Instant::now();
        // An executable selected by a task is inseparable from its original
        // project and raw working directory. Unresolved desktop probes can
        // still use the active workspace.
        let resolved = match (resolved, project.as_ref(), workspace.as_ref()) {
            (Some(result), Some(project), Some(cwd)) => {
                Some((result, project.clone(), cwd.clone()))
            }
            (Some(_), _, _) => return Outcome::failed("workspace-file.workspace-unavailable"),
            (None, _, _) => None,
        };
        // Resolution has already failed. Publishing that fact requires no
        // Doctor slot and cannot be dropped when the probe queue is full.
        if matches!(resolved, Some((Err(_), _, _))) {
            return tauri::async_runtime::spawn_blocking(move || {
                let state = handle.state::<DesktopState>();
                let mut change = PreparationChange::None;
                let result =
                    state.prepare_probe(&id, reason, Target::Health, resolved, None, &mut change);
                if matches!(change, PreparationChange::Invalidated) {
                    crate::commands::emit_agent_observations_invalidated(&handle, &id);
                }
                result
                    .err()
                    .unwrap_or_else(|| Outcome::failed("agent.probe-failed"))
            })
            .await
            .unwrap_or_else(|_| Outcome::failed("agent.probe-failed"));
        }
        let runs = handle.state::<DesktopState>().agent_diagnostic_runs.clone();
        let reservation = if resolved.is_some() {
            // Already-resolved callers carry a specific effective version.
            runs.reserve(&id, request, reason.manual())
                .map(|value| (value, true))
        } else {
            runs.reserve_intent(
                &id,
                request,
                probes::Intent {
                    reason,
                    model: model.clone(),
                    project: project.clone(),
                    workspace: workspace.clone(),
                },
            )
        };
        let finish = |result: Outcome, joined: bool| {
            debug!(
                agent_type = id.as_str(),
                ?reason,
                joined,
                elapsed_ms = started.elapsed().as_millis(),
                failed = matches!(result, Outcome::Failed { .. }),
                skipped = matches!(result, Outcome::Skipped),
                cancelled = matches!(result, Outcome::Cancelled | Outcome::Superseded),
                "agent probe request completed"
            );
            result
        };
        let ticket = match reservation {
            Ok((value, true)) => value,
            Ok((value, false)) => return finish(value.wait().await, true),
            Err(outcome) => return finish(outcome, false),
        };
        let request = ticket.reservation();
        let worker = handle.clone();
        let agent = id.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let state = worker.state::<DesktopState>();
            let mut change = PreparationChange::None;
            let prepare = || {
                if !runs.preparing(&request) {
                    return Err(Outcome::Cancelled);
                }
                let target = if let Some(model) = model {
                    Target::Model(model)
                } else if matches!(reason, Reason::Menu | Reason::Retry) {
                    let Some(path) = workspace else {
                        return Err(Outcome::failed("workspace-file.workspace-unavailable"));
                    };
                    let Ok(scope) = state.command_scope(project.as_deref(), Utf8Path::new(&path))
                    else {
                        return Err(Outcome::failed("workspace-file.workspace-outside-project"));
                    };
                    Target::Commands(scope)
                } else {
                    Target::Health
                };
                if !runs.preparing(&request) {
                    return Err(Outcome::Cancelled);
                }
                state.prepare_probe(
                    &agent,
                    reason,
                    target,
                    resolved,
                    Some(&request),
                    &mut change,
                )
            };
            let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(prepare))
                .unwrap_or_else(|_| Err(Outcome::failed("agent.probe-failed")));
            match change {
                PreparationChange::Invalidated => {
                    crate::commands::emit_agent_observations_invalidated(&worker, &agent);
                }
                PreparationChange::Activated => {
                    crate::commands::emit_agent_registry_updated(&worker, &agent);
                }
                PreparationChange::None => {}
            }
            match prepared {
                Ok(job) => {
                    let runner = worker.clone();
                    runs.submit(
                        job.key.clone(),
                        job.scope.clone(),
                        request,
                        reason,
                        move |control| {
                            let state = runner.state::<DesktopState>();
                            // A failed request can persist an unhealthy Doctor or
                            // publish only one domain. Notify only committed changes.
                            let mut published = false;
                            let report = state.execute_probe(&job, &control, &mut published);
                            if published && job.current() {
                                crate::commands::emit_agent_registry_updated(
                                    &runner,
                                    &job.key.agent,
                                );
                            }
                            report
                        },
                    );
                }
                Err(outcome) => {
                    runs.finish_preparation(&request, outcome);
                }
            }
        });
        finish(ticket.wait().await, false)
    }

    fn prepare_probe(
        &self,
        id: &ManagedAgentId,
        reason: Reason,
        target: Target,
        resolved: Option<(AgentLaunchResolution, String, String)>,
        request: Option<&Arc<str>>,
        change: &mut PreparationChange,
    ) -> std::result::Result<Prepared, Outcome> {
        let (ctx, probe) = {
            let _guard = self
                .agent_config_diagnostic_commit_guard()
                .map_err(|_| Outcome::failed("agent.probe-failed"))?;
            let ctx = self
                .context()
                .map_err(|_| Outcome::failed("agent.probe-failed"))?;
            if !ctx.config.agents.contains_key(id) {
                return Err(Outcome::error_with(
                    "agent.not-configured",
                    serde_json::json!({"agentType":id.as_str()}),
                ));
            }
            let probe = if resolved.is_none() {
                Some(gold_band::config::AgentLaunchProbe::begin(id).ok_or(Outcome::Superseded)?)
            } else {
                None
            };
            (ctx, probe)
        };
        let old = &ctx.config.agents[id];
        let (resolved, scope) = match resolved {
            Some((result, project, cwd)) => {
                let scope = self
                    .command_scope(Some(&project), Utf8Path::new(&cwd))
                    .map_err(|_| Outcome::Superseded)?;
                (Some(result), scope)
            }
            None => (
                None,
                match &target {
                    Target::Commands(scope) => scope.clone(),
                    _ => Scope::new(&project_id(&ctx.repo_root), &ctx.repo_root),
                },
            ),
        };

        let (launch, failed_selection) = match resolved {
            Some(Err((selection, error))) => (Err(error), Some(selection)),
            Some(Ok(launch)) => (Ok(launch), None),
            None => (
                old.resolve_launch_in(
                    id,
                    ctx.config.use_local_claude,
                    ctx.config.require_local_claude_executable,
                    scope.cwd.as_std_path(),
                ),
                None,
            ),
        };
        let failure_is_current = || {
            failed_selection.is_none_or(|selection| {
                selection.is_current(
                    id,
                    old,
                    ctx.config.use_local_claude,
                    ctx.config.require_local_claude_executable,
                    None,
                )
            })
        };
        if !failure_is_current() {
            return Err(Outcome::Superseded);
        }
        self.ensure_agent_command_catalogs_loaded();
        let paths = GoldBandPaths::new(ctx.repo_root.clone());
        let needs_reset = || {
            let Ok(launch) = &launch else {
                if !failure_is_current() {
                    return false;
                }
                return reason.manual()
                    || !self
                        .agent_diagnostics
                        .lock()
                        .unwrap()
                        .get(id)
                        .is_some_and(|d| {
                            d.config_fingerprint.is_none()
                                && !d.available
                                && probes::reusable(d, now_secs())
                        });
            };
            let fingerprint = launch.fingerprint.as_str();
            self.agent_diagnostics
                .lock()
                .unwrap()
                .get(id)
                .is_some_and(|d| d.config_fingerprint.as_deref() != Some(fingerprint))
                || self
                    .agent_model_catalogs
                    .lock()
                    .unwrap()
                    .get(id)
                    .is_some_and(|m| m.config_fingerprint != fingerprint)
                || self
                    .agent_command_catalogs
                    .lock()
                    .unwrap()
                    .values()
                    .any(|c| c.agent_type == id.as_str() && c.config_fingerprint != fingerprint)
        };
        // Staging can fail after another request won publication. Recheck
        // both the selection and the need for a reset under the same guard.
        let failed_lookup = launch.is_err();
        let (_guard, reset) = match self.observation_change_guard(id, &paths, needs_reset) {
            Ok((guard, reset)) => (guard, reset.map(Ok)),
            Err(error) => {
                let guard = self
                    .agent_config_diagnostic_commit_guard()
                    .map_err(|_| Outcome::failed("agent.probe-failed"))?;
                (guard, needs_reset().then_some(Err(error)))
            }
        };
        if request.is_some_and(|r| !self.agent_diagnostic_runs.preparing(r)) {
            return Err(Outcome::Cancelled);
        }
        let now = self
            .context()
            .map_err(|_| Outcome::failed("agent.probe-failed"))?;
        if !now
            .config
            .agents
            .get(id)
            .is_some_and(|agent| launch_inputs_equal(old, agent))
            || ctx.config.use_local_claude != now.config.use_local_claude
            || (ctx.config.use_local_claude
                && ctx.config.require_local_claude_executable
                    != now.config.require_local_claude_executable)
        {
            return Err(Outcome::Superseded);
        }
        if let Some(probe) = &probe
            && !probe.is_current(
                launch
                    .as_ref()
                    .ok()
                    .map(|candidate| candidate.fingerprint.as_str()),
            )
        {
            return Err(Outcome::Superseded);
        }
        if !failure_is_current() {
            return Err(Outcome::Superseded);
        }
        if let Ok(launch) = &launch
            && probe.is_none()
            && !launch.is_current_request(
                old,
                ctx.config.use_local_claude,
                ctx.config.require_local_claude_executable,
            )
        {
            return Err(Outcome::Superseded);
        }
        // A cached failure can suppress a redundant disk write, but cannot
        // preserve requests admitted before this process observed the failure.
        if reset.is_some() || failed_lookup {
            gold_band::config::invalidate_changed_agent_launch(
                id,
                launch
                    .as_ref()
                    .ok()
                    .map(|resolved| resolved.fingerprint.as_str()),
            )
            .map_err(|_| Outcome::failed("agent.probe-failed"))?;
        }
        if let Some(reset) = reset {
            *change = PreparationChange::Invalidated;
            if let Err(error) = reset.and_then(|value| self.clear_observations(id, &paths, value)) {
                tracing::warn!(agent_type=id.as_str(), %error, "agent observation reset failed");
                self.discard_superseded_observations(id);
                return Err(Outcome::failed("agent.observation-write-failed"));
            }
        } else if failed_lookup {
            return Err(Outcome::Skipped);
        }
        let mut launch = match launch {
            Ok(launch) => launch,
            Err(err) => {
                let error = doctor_diagnostic_error(&err);
                if matches!(target, Target::Health) {
                    let mut next = self.agent_diagnostics.lock().unwrap().clone();
                    next.insert(
                        id.clone(),
                        diagnostic_state_from_result(DoctorResult::from_anyhow(&err)),
                    );
                    self.persist_agent_diagnostics(&next)
                        .map_err(|_| Outcome::failed("agent.observation-write-failed"))?;
                    *self.agent_diagnostics.lock().unwrap() = next;
                }
                return Err(Outcome::Failed { error });
            }
        };
        let fingerprint = launch.fingerprint.as_str();
        // A matching persisted snapshot becomes usable once per activation,
        // even when freshness skips the Doctor.
        if matches!(change, PreparationChange::None)
            && current_agent_launch_generation(id, fingerprint).is_none()
            && self.agent_diagnostics.lock().unwrap().contains_key(id)
        {
            *change = PreparationChange::Activated;
        }
        let generation = activate_agent_launch(id, Some(fingerprint));
        if generation == 0 {
            return Err(Outcome::Superseded);
        }
        launch.bind_active_generation(generation);
        let job = Prepared {
            key: Key {
                agent: id.clone(),
                generation,
                target,
            },
            reason,
            scope,
            launch,
        };
        self.probe_needed(&job, None)?;
        Ok(job)
    }

    fn probe_needed(
        &self,
        job: &Prepared,
        control: Option<&Control>,
    ) -> std::result::Result<(), Outcome> {
        if !job.current() {
            return Err(Outcome::Superseded);
        }
        let manual = control.map_or_else(|| job.reason.manual(), Control::manual);
        let id = &job.key.agent;
        let f = job.launch.fingerprint.as_str();
        let health = self.agent_diagnostics.lock().unwrap();
        let known = health
            .get(id)
            .filter(|d| d.config_fingerprint.as_deref() == Some(f));
        match &job.key.target {
            Target::Health if control.is_none_or(Control::primary_current) => {
                if !manual
                    && known.is_some_and(|d| {
                        matches!(job.reason, Reason::Startup | Reason::Save)
                            || probes::reusable(d, now_secs())
                    })
                {
                    return Err(Outcome::Skipped);
                }
            }
            // A shared health job can outlive the request that created it.
            // Its remaining menu waiters are scoped to the same workspace.
            Target::Commands(_) | Target::Health => {
                if !known.is_some_and(|v| v.available) {
                    return Err(Outcome::Skipped);
                }
                if !manual
                    && self
                        .agent_command_catalogs
                        .lock()
                        .unwrap()
                        .get(&job.scope.catalog_key(id))
                        .is_some_and(|c| c.config_fingerprint == f)
                {
                    return Err(Outcome::Unchanged);
                }
            }
            Target::Model(model) => {
                if !known.is_some_and(|v| v.available) {
                    return Err(Outcome::failed(ModelConfigUnavailable::CODE));
                }
                if self.model_known(id, f, model) {
                    return Err(Outcome::Unchanged);
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn schedule_probe(
        &self,
        id: String,
        job: Prepared,
        run: impl FnOnce(Prepared, Arc<Control>) -> Report + Send + 'static,
    ) -> Ticket {
        self.agent_diagnostic_runs.request(
            job.key.clone(),
            job.scope.clone(),
            id,
            job.reason.manual(),
            move |control| run(job, control),
        )
    }

    fn execute_probe(&self, job: &Prepared, control: &Control, published: &mut bool) -> Report {
        if !control.current() {
            return Report::both(Outcome::Cancelled);
        }
        if let Err(result) = self.probe_needed(job, Some(control)) {
            return Report::both(result);
        }
        if !self.scope_current(&job.scope) {
            return Report::both(Outcome::Superseded);
        }
        let Ok(mut ctx) = self.context() else {
            return Report::both(Outcome::failed("agent.probe-failed"));
        };
        ctx.repo_root = job.scope.cwd.clone();
        let app = ctx.app();
        // Workspace validation may block on Git. Recheck admission after it.
        if !control.current() {
            return Report::both(Outcome::Cancelled);
        }
        if !job.current() {
            return Report::both(Outcome::Superseded);
        }
        let id = &job.key.agent;
        let f = job.launch.fingerprint.as_str();
        if !control.begin_execution() {
            return Report::both(Outcome::Cancelled);
        }
        debug!(agent_type=id.as_str(),reason=?job.reason,"agent probe started");
        if let Target::Model(model) = &job.key.target {
            let result = app.provider_model_config_resolved(
                id.as_str(),
                &job.launch,
                model,
                Some(&|| !control.current()),
            );
            let options = match result {
                Ok(value) => value,
                Err(err) => {
                    return Report::both(Outcome::Failed {
                        error: doctor_diagnostic_error(&err),
                    });
                }
            };
            if !self.scope_current(&job.scope) {
                return Report::both(Outcome::Superseded);
            }
            let Ok(_guard) = self.agent_config_diagnostic_commit_guard() else {
                return Report::both(Outcome::failed("agent.probe-failed"));
            };
            if !job.current() || !control.current() {
                return Report::both(Outcome::Superseded);
            }
            if self.model_known(id, f, model) {
                return Report::both(Outcome::Unchanged);
            }
            return Report::both(
                match self.publish_model_bound_observation(id, f, &options, published) {
                    Ok(_) if self.model_known(id, f, model) => Outcome::Updated,
                    Ok(_) => Outcome::failed(ModelConfigUnavailable::CODE),
                    Err(_) => Outcome::failed("agent.observation-write-failed"),
                },
            );
        }
        match app.provider_doctor_probe_resolved(
            id.as_str(),
            &job.launch,
            DoctorDeadline::default(),
            Some(&|| !control.current()),
        ) {
            Ok(probe) => self.commit_probe(job, control, probe, published),
            Err(err) => Report::both(Outcome::Failed {
                error: doctor_diagnostic_error(&err),
            }),
        }
    }

    fn commit_probe(
        &self,
        job: &Prepared,
        control: &Control,
        probe: ProviderDoctorProbe,
        published: &mut bool,
    ) -> Report {
        let id = &job.key.agent;
        let f = job.launch.fingerprint.as_str();
        if probe.config_fingerprint.as_deref() != Some(f) || !control.current() || !job.current() {
            return Report::both(Outcome::Superseded);
        }
        let primary = if job.key.target == Target::Health && control.primary_current() {
            self.save_doctor(job, control, probe.doctor, published)
                .unwrap_or_else(|_| Outcome::failed("agent.observation-write-failed"))
        } else {
            Outcome::Unchanged
        };
        let commands = if !control.commands_current() {
            Outcome::Superseded
        } else {
            match probe.commands {
                Ok(None) => Outcome::Missing,
                Ok(Some(items)) => self
                    .publish_commands(id, &job.scope, f, job.key.generation, items, |_| {
                        control.commands_current()
                    })
                    .unwrap_or_else(|_| Outcome::failed("agent.observation-write-failed")),
                Err(error) => Outcome::Failed { error },
            }
        };
        Report { primary, commands }
    }

    fn save_doctor(
        &self,
        job: &Prepared,
        control: &Control,
        doctor: DoctorResult,
        published: &mut bool,
    ) -> Result<Outcome> {
        // Borrow all unchanged rows while serializing, retaining a single base
        // snapshot for the compare at publication.
        fn prepare_row<T: serde::Serialize>(
            path: &Utf8Path,
            base: &BTreeMap<ManagedAgentId, T>,
            id: &ManagedAgentId,
            row: &T,
        ) -> Result<tempfile::NamedTempFile> {
            let mut rows = base.iter().collect::<BTreeMap<_, _>>();
            rows.insert(id, row);
            observations::prepare_json(path, &rows)
        }
        let id = &job.key.agent;
        let f = job.launch.fingerprint.as_str();
        let mut diagnostic = diagnostic_state_from_result(doctor);
        diagnostic.config_fingerprint = Some(f.into());
        let error = diagnostic.error.clone();
        let ctx = self.context()?;
        let paths = GoldBandPaths::new(ctx.repo_root.clone());
        let health_path = paths.agent_diagnostics_file();
        let model_path = paths.agent_model_catalogs_file();
        loop {
            if !job.current() || !control.primary_current() {
                return Ok(Outcome::Superseded);
            }
            let base = self.agent_diagnostics.lock().unwrap().clone();
            let health = (base.get(id) != Some(&diagnostic))
                .then(|| prepare_row(&health_path, &base, id, &diagnostic))
                .transpose()?;
            let models = diagnostic
                .capabilities
                .as_ref()
                .filter(|_| diagnostic.available)
                .and_then(|cap| {
                    let previous = self.agent_model_catalogs.lock().unwrap().clone();
                    let row = Self::updated_models(&previous, id, f, |old| {
                        merge_doctor_model_bound_catalogs(old, cap)
                    })?;
                    // A failed model write must not invalidate a successful health update.
                    let temp = prepare_row(&model_path, &previous, id, &row);
                    Some((previous, row, temp))
                });
            let Ok((checked, registry)) =
                Self::verify_command_scope(&ctx, Some(&job.scope.project), &job.scope.cwd)
            else {
                return Ok(Outcome::Superseded);
            };
            if checked != job.scope {
                return Ok(Outcome::Superseded);
            }
            let _guard = self.agent_config_diagnostic_commit_guard()?;
            let start = std::time::Instant::now();
            let outcome = self.publish_in_scope(id, &job.scope, &paths, registry, || {
                let mut current = self.agent_diagnostics.lock().unwrap();
                if *current != base
                    || models.as_ref().is_some_and(|(old, _, _)| {
                        &*self.agent_model_catalogs.lock().unwrap() != old
                    })
                {
                    return Ok(None);
                }
                if !job.current() || !control.primary_current() {
                    return Ok(Some(Outcome::Superseded));
                }
                let changed = health.is_some() || models.is_some();
                let healthy = diagnostic.available;
                if let Some(temp) = health {
                    temp.persist(&health_path)?;
                    current.insert(id.clone(), diagnostic.clone());
                    *published = true;
                }
                if healthy {
                    job.launch.confirm_health()?;
                }
                if let Some((_, row, temp)) = models {
                    temp?.persist(&model_path)?;
                    self.agent_model_catalogs
                        .lock()
                        .unwrap()
                        .insert(id.clone(), row);
                    *published = true;
                }
                Ok(Some(match error.clone() {
                    Some(error) => Outcome::Failed { error },
                    None if changed => Outcome::Updated,
                    None => Outcome::Unchanged,
                }))
            })?;
            drop(_guard);
            if let Some(outcome) = outcome {
                debug!(
                    hold_us = start.elapsed().as_micros(),
                    "agent health published"
                );
                return Ok(outcome);
            }
        }
    }

    pub(super) fn model_known(&self, id: &ManagedAgentId, f: &str, model: &str) -> bool {
        self.agent_model_catalogs
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|m| m.config_fingerprint == f && m.catalogs.contains_key(model))
    }
    fn updated_models(
        next: &BTreeMap<ManagedAgentId, AgentModelCatalogs>,
        id: &ManagedAgentId,
        f: &str,
        update: impl FnOnce(&ModelBoundCatalogs) -> Option<ModelBoundCatalogs>,
    ) -> Option<AgentModelCatalogs> {
        let empty = ModelBoundCatalogs::new();
        let old = next
            .get(id)
            .filter(|m| m.config_fingerprint == f)
            .map(|m| &m.catalogs)
            .unwrap_or(&empty);
        Some(AgentModelCatalogs {
            config_fingerprint: f.into(),
            catalogs: update(old)?,
        })
    }
    pub(super) fn record_model_bound_observation(
        &self,
        id: &ManagedAgentId,
        f: &str,
        options: &serde_json::Value,
    ) -> Result<bool> {
        let mut published = false;
        self.publish_model_bound_observation(id, f, options, &mut published)?;
        Ok(published)
    }

    fn publish_model_bound_observation(
        &self,
        id: &ManagedAgentId,
        f: &str,
        options: &serde_json::Value,
        published: &mut bool,
    ) -> Result<()> {
        let mut models = self.agent_model_catalogs.lock().unwrap().clone();
        if let Some(row) = Self::updated_models(&models, id, f, |old| {
            upsert_session_model_bound_catalog(old, options)
        }) {
            models.insert(id.clone(), row);
            self.persist_agent_model_catalogs(&models)?;
            *self.agent_model_catalogs.lock().unwrap() = models;
            *published = true;
        }
        let mut next = self.agent_diagnostics.lock().unwrap().clone();
        if let Some(current) = next
            .get_mut(id)
            .filter(|d| d.config_fingerprint.as_deref() == Some(f))
            && let Some(cap) =
                retarget_authoring_config_options(current.capabilities.as_ref(), options)
        {
            current.capabilities = Some(cap);
            self.persist_agent_diagnostics(&next)?;
            *self.agent_diagnostics.lock().unwrap() = next;
            *published = true;
        }
        Ok(())
    }
}
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
impl DesktopState {
    pub(super) fn refresh_agent_diagnostic_with_probe(
        &self,
        id: &ManagedAgentId,
        probe: impl FnOnce(&App, &ManagedAgentId) -> Result<ProviderDoctorProbe>,
    ) -> Result<AgentDiagnosticState> {
        let _guard = self.agent_diagnostic_guard(id)?;
        let job = self
            .prepare_probe(
                id,
                Reason::Manual,
                Target::Health,
                None,
                None,
                &mut PreparationChange::None,
            )
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let mut observed = probe(&self.app()?, id)?;
        observed
            .config_fingerprint
            .get_or_insert_with(|| job.launch.fingerprint.clone());
        let report = self.commit_probe(&job, &Control::default(), observed, &mut false);
        let saved = self
            .agent_diagnostics()?
            .remove(id)
            .context("missing probe result")?;
        anyhow::ensure!(
            matches!(report.primary, Outcome::Updated | Outcome::Unchanged)
                || matches!(report.primary,Outcome::Failed{ref error} if Some(error)==saved.error.as_ref()),
            "probe did not commit"
        );
        Ok(saved)
    }
    pub(super) fn refresh_agent_diagnostic(
        &self,
        id: &ManagedAgentId,
    ) -> Result<AgentDiagnosticState> {
        self.refresh_agent_diagnostic_with_probe(id, |app, id| {
            app.provider_doctor_probe(id.as_str())
        })
    }
    pub(super) fn start_test_probe(
        self: &Arc<Self>,
        id: &ManagedAgentId,
        reason: Reason,
        target: Target,
        request: &str,
    ) -> std::result::Result<Ticket, Outcome> {
        let job =
            self.prepare_probe(id, reason, target, None, None, &mut PreparationChange::None)?;
        let state = self.clone();
        Ok(self.schedule_probe(request.into(), job, move |job, c| {
            state.execute_probe(&job, &c, &mut false)
        }))
    }
    pub(super) async fn run_cold_start(self: &Arc<Self>) {
        let mut tickets = vec![];
        for id in self.startup_agents().unwrap() {
            match self.prepare_probe(
                &id,
                Reason::Startup,
                Target::Health,
                None,
                None,
                &mut PreparationChange::None,
            ) {
                Ok(job) => {
                    let state = self.clone();
                    tickets.push(self.schedule_probe(id.as_str().into(), job, move |job, c| {
                        state.execute_probe(&job, &c, &mut false)
                    }));
                }
                Err(Outcome::Skipped) => {}
                Err(other) => panic!("{other:?}"),
            }
        }
        for ticket in tickets {
            let outcome = ticket.wait().await;
            assert!(
                matches!(outcome, Outcome::Updated | Outcome::Failed { .. }),
                "{outcome:?}"
            );
        }
    }
}
