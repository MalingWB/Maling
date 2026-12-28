use super::*;
#[cfg(not(test))]
use gold_band::storage::normalize_workspace_path;
use std::io::Write;
use tauri::{AppHandle, Manager};
use tempfile::NamedTempFile;
#[cfg(test)]
use tests::normalize_workspace_path;

#[cfg(test)]
mod tests;

const DIRECTORY_LIMIT: usize = 256;
type CatalogMap = BTreeMap<String, Arc<AcpCommandCatalog>>;
type CatalogSnapshot = Arc<CatalogMap>;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentCommandUpdate<'a> {
    pub agent_type: &'a str,
    pub project_id: &'a str,
    pub workspace_path: &'a Utf8Path,
}

pub(crate) struct ObservationReset {
    health: BTreeMap<ManagedAgentId, ProviderDiagnosticSnapshot>,
    models: BTreeMap<ManagedAgentId, AgentModelCatalogs>,
    base: CatalogSnapshot,
    health_file: Option<NamedTempFile>,
    models_file: Option<NamedTempFile>,
    commands: Option<(NamedTempFile, CatalogSnapshot)>,
}

impl ObservationReset {
    fn matches(&self, state: &DesktopState) -> bool {
        Arc::ptr_eq(&self.base, &state.agent_command_catalogs.lock().unwrap())
            && *state.agent_diagnostics.lock().unwrap() == self.health
            && *state.agent_model_catalogs.lock().unwrap() == self.models
    }
}
pub(super) type CommandCatalogs = std::sync::LazyLock<
    Mutex<CatalogSnapshot>,
    Box<dyn FnOnce() -> Mutex<CatalogSnapshot> + Send + Sync>,
>;

pub(super) fn command_catalogs(context: &DesktopContext) -> CommandCatalogs {
    let path = GoldBandPaths::new(context.repo_root.clone()).agent_command_catalogs_file();
    let configured = context
        .config
        .agents
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    std::sync::LazyLock::new(Box::new(move || {
        Mutex::new(load_persisted_agent_command_catalogs(&path, &configured))
    }))
}

fn load_persisted_agent_command_catalogs(
    path: &Utf8Path,
    configured: &BTreeSet<ManagedAgentId>,
) -> CatalogSnapshot {
    let rows = read_json::<Vec<AcpCommandCatalog>>(path).unwrap_or_default();
    Arc::new(
        rows.into_iter()
            .filter_map(|row| {
                let agent = row.agent_type.parse().ok()?;
                if row.config_fingerprint.is_empty()
                    || row.cwd_scope.is_empty()
                    || row.project_id.is_empty()
                    || !configured.contains(&agent)
                    || row.acp_commands.len() > gold_band::acp::commands::MAX_COMMANDS_PER_CATALOG
                {
                    return None;
                }
                let key = Scope::catalog_key_for(&agent, &row.project_id, &row.cwd_scope);
                Some((key, Arc::new(row)))
            })
            .take(DIRECTORY_LIMIT)
            .collect(),
    )
}

fn prepare_file(path: &Utf8Path, rows: &CatalogMap) -> Result<NamedTempFile> {
    prepare_json(path, &rows.values().map(AsRef::as_ref).collect::<Vec<_>>())
}

pub(super) fn prepare_json(path: &Utf8Path, rows: &impl serde::Serialize) -> Result<NamedTempFile> {
    let parent = path.parent().context("agent.catalog-path")?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    {
        let mut buf = std::io::BufWriter::new(tmp.as_file_mut());
        serde_json::to_writer(&mut buf, rows)?;
        buf.flush()?;
    }
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

type Valid = Arc<dyn Fn() -> bool + Send + Sync>;
#[derive(Clone, PartialEq, Eq, Ord, PartialOrd)]
struct LiveKey(ManagedAgentId, u64, Target);
enum Value {
    Commands(Vec<AcpCommandItem>),
    Model(serde_json::Value),
}
struct Candidate {
    fingerprint: String,
    value: Value,
    valid: Valid,
}
#[derive(Default)]
pub(super) struct LiveQueue {
    serial: u64,
    // A key stays present while its latest value is being written.
    latest: BTreeMap<LiveKey, (u64, Option<Candidate>)>,
    pending: std::collections::VecDeque<LiveKey>,
    running: bool,
}
impl LiveQueue {
    fn push(&mut self, key: LiveKey, value: Candidate) -> Result<bool> {
        anyhow::ensure!(
            self.latest.len() < DIRECTORY_LIMIT || self.latest.contains_key(&key),
            "agent.probe-busy"
        );
        self.serial = self
            .serial
            .checked_add(1)
            .context("agent.sequence-exhausted")?;
        if !matches!(
            self.latest.insert(key.clone(), (self.serial, Some(value))),
            Some((_, Some(_)))
        ) {
            self.pending.push_back(key);
        }
        Ok(!std::mem::replace(&mut self.running, true))
    }
    fn pop(&mut self) -> Option<(LiveKey, u64, Candidate)> {
        while let Some(key) = self.pending.pop_front() {
            if let Some((seq, value)) = self.latest.get_mut(&key)
                && let Some(candidate) = value.take()
            {
                return Some((key, *seq, candidate));
            }
        }
        self.running = false;
        None
    }
    fn current(&self, key: &LiveKey, seq: u64) -> bool {
        self.latest.get(key).is_some_and(|(s, _)| *s == seq)
    }

    fn revoke(&mut self, id: &ManagedAgentId) {
        // The existing worker still owns the drain loop. Removing its serial
        // also prevents a prepared observation from being published later.
        self.latest.retain(|key, _| &key.0 != id);
        self.pending.retain(|key| &key.0 != id);
    }
}

impl DesktopState {
    // Call before entering the configuration commit boundary. The first reader,
    // publisher and invalidator share one file load and the same CAS snapshot.
    pub(crate) fn ensure_agent_command_catalogs_loaded(&self) {
        std::sync::LazyLock::force(&self.agent_command_catalogs);
    }

    pub(crate) fn command_scope(&self, project: Option<&str>, cwd: &Utf8Path) -> Result<Scope> {
        Self::verify_command_scope(&self.context()?, project, cwd).map(|(scope, _)| scope)
    }

    // A secondary project needs the exact registry entry that was checked.
    // Retain the App so the final state transaction needs no workspace setup.
    pub(super) fn verify_command_scope(
        ctx: &DesktopContext,
        project: Option<&str>,
        cwd: &Utf8Path,
    ) -> Result<(Scope, Option<(App, Utf8PathBuf)>)> {
        anyhow::ensure!(
            cwd.is_absolute() && cwd.is_dir(),
            "workspace-file.workspace-unavailable"
        );
        let location = normalize_workspace_path(cwd);
        let root = GoldBandPaths::new(ctx.repo_root.clone());
        let (registered, registry) = if project == Some(&root.project_id)
            || (project.is_none() && root.normalized_repo_root == location)
        {
            (root, None)
        } else {
            let app = ctx.app();
            let state = app.load_state()?;
            let entry = match project {
                Some(p) => crate::conversation_workspace::workspace_entry_for_project(&state, p),
                None => state
                    .conversation_workspaces
                    .iter()
                    .find(|e| {
                        normalize_workspace_path(Utf8Path::new(&e.workspace_path)) == location
                    })
                    .map(|e| (e.workspace_path.clone(), e.project_id.clone())),
            };
            let (path, id) = entry.context("workspace-file.project-not-found")?;
            let path = Utf8PathBuf::from(path);
            anyhow::ensure!(
                path.is_absolute() && path.is_dir(),
                "workspace-file.workspace-outside-project"
            );
            let registered = GoldBandPaths::new(path);
            anyhow::ensure!(
                registered.project_id == id,
                "workspace-file.workspace-outside-project"
            );
            (registered, Some(app))
        };
        if registered.normalized_repo_root != location {
            let git = gold_band::git::GitSourceControlService::default();
            // Only the trusted project's inventory can establish membership.
            // A .git file in an unrelated directory can point at its common dir.
            anyhow::ensure!(
                git.worktrees(&registered.repo_root)?
                    .iter()
                    .any(|w| !w.prunable && normalize_workspace_path(&w.path) == location),
                "workspace-file.workspace-outside-project"
            );
            let actual = git.resolve_scoped_workspace(&registered.repo_root, Some(cwd))?;
            anyhow::ensure!(
                normalize_workspace_path(&actual.workspace_path) == location,
                "workspace-file.workspace-outside-project"
            );
        }
        Ok((
            Scope {
                project: registered.project_id,
                cwd: cwd.to_owned(),
                cwd_key: location,
            },
            registry.map(|app| (app, registered.repo_root)),
        ))
    }

    pub(super) fn scope_current(&self, scope: &Scope) -> bool {
        self.command_scope(Some(&scope.project), &scope.cwd)
            .as_ref()
            .ok()
            == Some(scope)
    }

    pub(crate) fn read_agent_catalog(
        &self,
        id: &ManagedAgentId,
        scope: &Scope,
        include_skills: bool,
    ) -> Result<AcpCommandCatalogVm> {
        let agents = self.context()?.config.agents;
        let config = agents.get(id).context("agent.not-configured")?;
        let cached = self
            .agent_command_catalogs
            .lock()
            .unwrap()
            .get(&scope.catalog_key(id))
            .cloned()
            .filter(|c| current_agent_launch_generation(id, &c.config_fingerprint).is_some());
        let skills = if include_skills {
            scan_native_skill_commands(&config.skill_directory_policy(), &scope.cwd, &agents)
        } else {
            vec![]
        };
        Ok(AcpCommandCatalogVm {
            agent_type: id.as_str().to_string(),
            project_id: scope.project.clone(),
            acp_commands: cached.as_ref().map(|c| c.acp_commands.clone()),
            skill_commands: skills,
            updated_at: cached.map(|c| c.updated_at.clone()),
        })
    }

    pub fn set_agent_command_update(
        &self,
        callback: impl Fn(AgentCommandUpdate<'_>) + Send + Sync + 'static,
    ) {
        *self.agent_command_update.lock().unwrap() = Some(Arc::new(callback));
    }

    // Keep DesktopState::set_workspace and App::with_state edits serialized
    // with final publication. Git membership is checked before entering this
    // boundary, never while holding the desktop locks.
    pub(super) fn publish_in_scope(
        &self,
        id: &ManagedAgentId,
        scope: &Scope,
        paths: &GoldBandPaths,
        registry: Option<(App, Utf8PathBuf)>,
        publish: impl FnOnce() -> Result<Option<Outcome>>,
    ) -> Result<Option<Outcome>> {
        let context = self.context.lock().unwrap();
        if !context.config.agents.contains_key(id) || context.repo_root != paths.repo_root {
            return Ok(Some(Outcome::Superseded));
        }
        let Some((app, checked)) = registry else {
            return publish();
        };
        app.with_state(|state| {
            let registered =
                crate::conversation_workspace::workspace_entry_for_project(state, &scope.project)
                    .is_some_and(|(path, _)| path == checked.as_str());
            (
                false,
                if registered {
                    publish()
                } else {
                    Ok(Some(Outcome::Superseded))
                },
            )
        })?
    }

    // Snapshot entries are shared. Serialization and sync never hold the commit
    // lock. A concurrent publication requires re-merging against its snapshot.
    pub(super) fn publish_commands(
        &self,
        id: &ManagedAgentId,
        scope: &Scope,
        fingerprint: &str,
        generation: u64,
        items: Vec<AcpCommandItem>,
        valid: impl Fn(&LiveQueue) -> bool,
    ) -> Result<Outcome> {
        let ctx = self.context()?;
        let paths = GoldBandPaths::new(ctx.repo_root.clone());
        let path = paths.agent_command_catalogs_file();
        let key = scope.catalog_key(id);
        let row = Arc::new(AcpCommandCatalog {
            agent_type: id.as_str().to_string(),
            project_id: scope.project.clone(),
            cwd_scope: scope.cwd_key.clone(),
            config_fingerprint: fingerprint.into(),
            acp_commands: items,
            updated_at: current_timestamp(),
        });
        loop {
            if !valid(&self.live_observations.lock().unwrap())
                || current_agent_launch_generation(id, fingerprint) != Some(generation)
            {
                return Ok(Outcome::Superseded);
            }
            let base = self.agent_command_catalogs.lock().unwrap().clone();
            let unchanged = base.get(&key).is_some_and(|old| {
                old.config_fingerprint == fingerprint && old.acp_commands == row.acp_commands
            });
            let prepared = if unchanged {
                None
            } else {
                let mut next = (*base).clone();
                if next.len() >= DIRECTORY_LIMIT
                    && !next.contains_key(&key)
                    && let Some(oldest) = next
                        .iter()
                        .min_by_key(|(_, row)| {
                            row.updated_at
                                .trim_end_matches('Z')
                                .parse::<u64>()
                                .unwrap_or_default()
                        })
                        .map(|(k, _)| k.clone())
                {
                    next.remove(&oldest);
                }
                next.insert(key.clone(), row.clone());
                Some((prepare_file(&path, &next)?, Arc::new(next)))
            };
            #[cfg(test)]
            let prepared_bytes = prepared
                .as_ref()
                .map(|(file, _)| file.as_file().metadata().unwrap().len());
            let Ok((checked, registry)) =
                Self::verify_command_scope(&ctx, Some(&scope.project), &scope.cwd)
            else {
                return Ok(Outcome::Superseded);
            };
            let primary = paths.project_id == scope.project;
            if &checked != scope || primary != registry.is_none() {
                return Ok(Outcome::Superseded);
            }
            let guard = self.agent_config_diagnostic_commit_guard()?;
            let start = std::time::Instant::now();
            let outcome = self.publish_in_scope(id, scope, &paths, registry, || {
                // Serialize acceptance (including displacement of a Doctor)
                // with the compare + atomic replacement. No Git, serialization,
                // sync or UI callbacks take place under the queue lock.
                let queue = self.live_observations.lock().unwrap();
                if !valid(&queue)
                    || current_agent_launch_generation(id, fingerprint) != Some(generation)
                {
                    return Ok(Some(Outcome::Superseded));
                }
                let mut current = self.agent_command_catalogs.lock().unwrap();
                if !Arc::ptr_eq(&current, &base) {
                    return Ok(None);
                }
                let Some((tmp, next)) = prepared else {
                    return Ok(Some(Outcome::Unchanged));
                };
                tmp.persist(&path)?;
                *current = next;
                Ok(Some(Outcome::Updated))
            })?;
            drop(guard);
            #[cfg(test)]
            if let Some(bytes) = prepared_bytes {
                eprintln!(
                    "catalog_commit_us={} prepared_bytes={bytes} conflict={}",
                    start.elapsed().as_micros(),
                    outcome.is_none()
                );
            }
            match outcome {
                None => continue,
                Some(Outcome::Updated) => {}
                Some(result) => return Ok(result),
            }
            debug!(
                hold_us = start.elapsed().as_micros(),
                "agent command catalog published"
            );
            let callback = self.agent_command_update.lock().unwrap().clone();
            if let Some(callback) = callback {
                callback(AgentCommandUpdate {
                    agent_type: id.as_str(),
                    project_id: &scope.project,
                    workspace_path: &scope.cwd,
                });
            }
            return Ok(Outcome::Updated);
        }
    }

    // File preparation may serialize every retained directory. Revalidate the
    // three bases at the commit boundary, before revoking any launch or write.
    pub(crate) fn observation_change_guard(
        &self,
        id: &ManagedAgentId,
        paths: &GoldBandPaths,
        needs_reset: impl Fn() -> bool,
    ) -> Result<(MutexGuard<'_, u64>, Option<ObservationReset>)> {
        // Allow one rebase per active diagnostic slot, then surface contention
        // as a conflict. Never retry a failed write, probe or connection close.
        for _ in 0..=MAX_CONCURRENT_AGENT_DIAGNOSTICS {
            let guard = self.agent_config_diagnostic_commit_guard()?;
            if !needs_reset() {
                return Ok((guard, None));
            }
            drop(guard);
            let reset = self.prepare_observation_reset(id, paths)?;
            let guard = self.agent_config_diagnostic_commit_guard()?;
            if reset.matches(self) && needs_reset() {
                return Ok((guard, Some(reset)));
            }
        }
        Err(
            gold_band::storage::configuration::ConfigurationError::Conflict {
                file: "settings.json".into(),
            }
            .into(),
        )
    }

    fn prepare_observation_reset(
        &self,
        id: &ManagedAgentId,
        paths: &GoldBandPaths,
    ) -> Result<ObservationReset> {
        fn without<T: serde::Serialize>(
            path: &Utf8Path,
            base: &BTreeMap<ManagedAgentId, T>,
            id: &ManagedAgentId,
        ) -> Result<Option<NamedTempFile>> {
            if !base.contains_key(id) {
                return Ok(None);
            }
            let mut next = base.iter().collect::<BTreeMap<_, _>>();
            next.remove(id);
            prepare_json(path, &next).map(Some)
        }
        let health = self.agent_diagnostics.lock().unwrap().clone();
        let models = self.agent_model_catalogs.lock().unwrap().clone();
        let base = self.agent_command_catalogs.lock().unwrap().clone();
        let commands = if base.values().any(|row| row.agent_type == id.as_str()) {
            let mut next = (*base).clone();
            next.retain(|_, row| row.agent_type != id.as_str());
            Some((
                prepare_file(&paths.agent_command_catalogs_file(), &next)?,
                Arc::new(next),
            ))
        } else {
            None
        };
        Ok(ObservationReset {
            health_file: without(&paths.agent_diagnostics_file(), &health, id)?,
            models_file: without(&paths.agent_model_catalogs_file(), &models, id)?,
            health,
            models,
            base,
            commands,
        })
    }

    #[cfg(test)]
    pub fn reset_agent_observations(&self, id: &ManagedAgentId) -> Result<()> {
        let paths = GoldBandPaths::new(self.context()?.repo_root);
        let (_guard, reset) = self.observation_change_guard(id, &paths, || true)?;
        self.commit_observation_reset(id, &paths, reset.context("agent.observation-write-failed")?)
    }

    pub(crate) fn reset_agent_observations_at(
        &self,
        id: &ManagedAgentId,
        paths: &GoldBandPaths,
        reset: ObservationReset,
    ) -> Result<()> {
        self.agent_diagnostic_runs.revoke_pending(id);
        self.commit_observation_reset(id, paths, reset)
    }

    // Caller owns the validated guard and revokes older observations only
    // after a configuration edit has passed its persistent conflict check.
    pub(crate) fn commit_observation_reset(
        &self,
        id: &ManagedAgentId,
        paths: &GoldBandPaths,
        reset: ObservationReset,
    ) -> Result<()> {
        activate_agent_launch(id, None);
        self.clear_observations(id, paths, reset)
    }

    // A failed reset must not expose superseded observations in memory,
    // even when the old files are still on a read-only volume.
    pub(super) fn discard_superseded_observations(&self, id: &ManagedAgentId) {
        self.live_observations.lock().unwrap().revoke(id);
        self.agent_diagnostic_runs.revoke(id);
        self.agent_diagnostics.lock().unwrap().remove(id);
        self.agent_model_catalogs.lock().unwrap().remove(id);
        Arc::make_mut(&mut *self.agent_command_catalogs.lock().unwrap())
            .retain(|_, row| row.agent_type != id.as_str());
    }

    pub(crate) fn clear_observations(
        &self,
        id: &ManagedAgentId,
        paths: &GoldBandPaths,
        reset: ObservationReset,
    ) -> Result<()> {
        self.live_observations.lock().unwrap().revoke(id);
        self.agent_diagnostic_runs.revoke(id);
        if let Some(file) = reset.health_file {
            file.persist(paths.agent_diagnostics_file())?;
            self.agent_diagnostics.lock().unwrap().remove(id);
        }
        if let Some(file) = reset.models_file {
            file.persist(paths.agent_model_catalogs_file())?;
            self.agent_model_catalogs.lock().unwrap().remove(id);
        }
        if let Some((file, next)) = reset.commands {
            file.persist(paths.agent_command_catalogs_file())?;
            *self.agent_command_catalogs.lock().unwrap() = next;
        }
        Ok(())
    }

    pub(crate) fn admit_live_commands(
        &self,
        handle: &AppHandle,
        id: &ManagedAgentId,
        project: &str,
        cwd: &Utf8Path,
        fingerprint: &str,
        generation: u64,
        items: Vec<AcpCommandItem>,
        valid: Valid,
    ) -> Result<()> {
        let scope = Scope::new(project, cwd);
        self.enqueue_live(
            handle,
            LiveKey(id.clone(), generation, Target::Commands(scope)),
            Candidate {
                fingerprint: fingerprint.into(),
                value: Value::Commands(items),
                valid,
            },
        )
    }

    pub(crate) fn admit_live_model(
        &self,
        handle: &AppHandle,
        id: &ManagedAgentId,
        fingerprint: &str,
        generation: u64,
        options: serde_json::Value,
        valid: Valid,
    ) -> Result<()> {
        let model = gold_band::acp::session_config::live_catalog_model_id(Some(&options))
            .context("agent.model-unavailable")?;
        self.enqueue_live(
            handle,
            LiveKey(id.clone(), generation, Target::Model(model)),
            Candidate {
                fingerprint: fingerprint.into(),
                value: Value::Model(options),
                valid,
            },
        )
    }

    fn accept_live(&self, key: LiveKey, candidate: Candidate) -> Result<bool> {
        let mut queue = self.live_observations.lock().unwrap();
        if !(candidate.valid)()
            || current_agent_launch_generation(&key.0, &candidate.fingerprint) != Some(key.1)
        {
            return Ok(false);
        }
        let start = queue.push(key.clone(), candidate)?;
        if let Target::Commands(scope) = &key.2 {
            self.agent_diagnostic_runs.supersede(&key.0, key.1, scope);
        }
        Ok(start)
    }

    fn enqueue_live(&self, handle: &AppHandle, key: LiveKey, candidate: Candidate) -> Result<()> {
        if self.accept_live(key, candidate)? {
            let handle = handle.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let state = handle.state::<DesktopState>();
                loop {
                    let item = state.live_observations.lock().unwrap().pop();
                    let Some((key, seq, candidate)) = item else {
                        break;
                    };
                    let result = state.commit_live(&key, seq, candidate);
                    let mut queue = state.live_observations.lock().unwrap();
                    if queue.current(&key, seq) {
                        queue.latest.remove(&key);
                    }
                    drop(queue);
                    match result {
                        Ok(Outcome::Updated) if matches!(key.2, Target::Model(_)) => {
                            crate::commands::emit_agent_registry_updated(&handle, &key.0)
                        }
                        Err(_) => {
                            warn!(agent_type = key.0.as_str(), "agent live observation failed")
                        }
                        _ => {}
                    }
                }
            });
        }
        Ok(())
    }

    fn commit_live(&self, key: &LiveKey, seq: u64, candidate: Candidate) -> Result<Outcome> {
        let LiveKey(id, generation, target) = key;
        let Candidate {
            fingerprint,
            value,
            valid,
        } = candidate;
        let eligible = |queue: &LiveQueue| queue.current(key, seq) && valid();
        match (target, value) {
            (Target::Commands(scope), Value::Commands(items)) => {
                self.publish_commands(id, scope, &fingerprint, *generation, items, eligible)
            }
            (Target::Model(_), Value::Model(options)) => {
                let _guard = self.agent_config_diagnostic_commit_guard()?;
                if !self.context.lock().unwrap().config.agents.contains_key(id) {
                    return Ok(Outcome::Superseded);
                }
                if !eligible(&self.live_observations.lock().unwrap())
                    || current_agent_launch_generation(id, &fingerprint) != Some(*generation)
                {
                    return Ok(Outcome::Superseded);
                }
                Ok(
                    if self.record_model_bound_observation(id, &fingerprint, &options)? {
                        Outcome::Updated
                    } else {
                        Outcome::Unchanged
                    },
                )
            }
            _ => anyhow::bail!("agent.invalid-observation"),
        }
    }
}

#[cfg(test)]
impl DesktopState {
    pub(super) fn agent_command_catalog(
        &self,
        id: &ManagedAgentId,
        cwd: &Utf8Path,
    ) -> Result<Option<AcpCommandCatalogVm>> {
        self.read_agent_catalog(id, &Scope::new(&project_id(cwd), cwd), true)
            .map(Some)
    }
    pub(super) fn record_agent_commands(
        &self,
        id: &ManagedAgentId,
        cwd: &Utf8Path,
        items: Vec<AcpCommandItem>,
    ) -> Result<AcpCommandCatalog> {
        let scope = Scope::new(&project_id(cwd), cwd);
        let app = self.app()?;
        if app.paths.project_id != scope.project {
            anyhow::ensure!(
                app.paths
                    .user_state_file()
                    .starts_with(&app.paths.repo_root)
            );
            app.with_state(|state| {
                if state
                    .conversation_workspaces
                    .iter()
                    .any(|entry| entry.project_id == scope.project)
                {
                    return (false, ());
                }
                state
                    .conversation_workspaces
                    .push(gold_band::config::ConversationWorkspaceEntry {
                        project_id: scope.project.clone(),
                        workspace_path: cwd.to_string(),
                        name: "Synthetic".into(),
                        added_at: current_timestamp(),
                    });
                (true, ())
            })?;
        }
        let f = app.resolve_agent_launch(id.as_str())?.fingerprint;
        let generation = activate_agent_launch(id, Some(&f));
        let outcome = self.publish_commands(id, &scope, &f, generation, items, |_| true)?;
        anyhow::ensure!(
            matches!(outcome, Outcome::Updated | Outcome::Unchanged),
            "{outcome:?}"
        );
        Ok((*self.agent_command_catalogs.lock().unwrap()[&scope.catalog_key(id)]).clone())
    }
}
