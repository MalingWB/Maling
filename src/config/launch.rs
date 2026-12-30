//! One launch identity for execution, capability observations and the ACP pool.
use std::{collections::BTreeMap, path::Path, sync::Mutex};

use super::{AcpAdapterConfig, ManagedAgentConfig, ManagedAgentId};
use crate::acp::adapter::{
    AcpAdapterStartFailed, local_claude_executable_for_env, platform_adapter_command,
    resolve_adapter, resolve_command_with_path, resolved_adapter_env,
    should_require_local_claude_resolution,
};
use anyhow::Result;

/// Process-local: equal fingerprints separated by an edit or deletion must
/// still produce distinct versions. The desktop activates under its commit lock.
#[derive(Default)]
struct ActiveLaunches {
    last_generation: u64,
    last_resolution: u64,
    desktop: bool,
    agents: BTreeMap<ManagedAgentId, LaunchSlot>,
}

struct LaunchSlot {
    generation: u64,
    // Order by the original executable lookup, not by response arrival.
    // This watermark never changes the generation or pool key.
    healthy_resolution: u64,
    // A pending probe for a new candidate cannot grant execution rights.
    configured: bool,
    fingerprint: Option<String>,
}

impl LaunchSlot {
    // A request that started before first activation can join the winner
    // only for the same target. A fresh resolution after activation can
    // legitimately discover that PATH now selects another executable, unless
    // a subsequent lookup already confirmed the active target is healthy.
    fn accepts(
        &self,
        generation: u64,
        active_resolution: Option<u64>,
        resolved: Option<&str>,
    ) -> bool {
        self.generation == generation
            && match resolved {
                None => match active_resolution {
                    None => self.fingerprint.is_none(),
                    Some(order) => order > self.healthy_resolution,
                },
                Some(f) => {
                    self.fingerprint
                        .as_deref()
                        .is_none_or(|current| current == f)
                        || active_resolution.is_some_and(|order| order > self.healthy_resolution)
                }
            }
    }
}

impl ActiveLaunches {
    fn begin_resolution(&mut self, id: &ManagedAgentId) -> Option<(u64, Option<u64>)> {
        let Some(slot) = self.agents.get(id) else {
            return Some((0, None));
        };
        if slot.fingerprint.is_none() {
            return Some((slot.generation, None));
        }
        self.last_resolution = self.last_resolution.checked_add(1)?;
        Some((slot.generation, Some(self.last_resolution)))
    }

    fn replace(
        &mut self,
        id: &ManagedAgentId,
        configured: bool,
        fingerprint: Option<String>,
    ) -> Option<u64> {
        self.agents.remove(id);
        self.last_generation = self.last_generation.checked_add(1)?;
        self.agents.insert(
            id.clone(),
            LaunchSlot {
                generation: self.last_generation,
                healthy_resolution: 0,
                configured,
                fingerprint,
            },
        );
        Some(self.last_generation)
    }
}

/// Install the desktop's configured identities before publishing the first App.
/// This does no path resolution, and grants no access to cached observations.
/// A standalone CLI has no concurrent configuration publisher in its process.
pub fn register_desktop_launches<'a>(
    ids: impl IntoIterator<Item = &'a ManagedAgentId>,
) -> Result<()> {
    let mut active = ACTIVE
        .lock()
        .map_err(|_| anyhow::anyhow!("agent.probe-failed"))?;
    active.desktop = true;
    for id in ids {
        if let Some(slot) = active.agents.get_mut(id) {
            slot.configured = true;
        } else {
            active
                .replace(id, true, None)
                .ok_or_else(|| anyhow::anyhow!("agent.probe-failed"))?;
        }
    }
    Ok(())
}

/// Captured with the configuration snapshot. Failed resolutions also need
/// an identity so that a late failure cannot clear a newer success.
pub struct AgentLaunchProbe<'a> {
    id: &'a ManagedAgentId,
    generation: u64,
    active_resolution: Option<u64>,
}

impl<'a> AgentLaunchProbe<'a> {
    pub fn begin(id: &'a ManagedAgentId) -> Option<Self> {
        let mut active = ACTIVE.lock().ok()?;
        if !active.agents.contains_key(id) {
            active.replace(id, false, None)?;
        }
        let (generation, active_resolution) = active.begin_resolution(id)?;
        Some(Self {
            id,
            generation,
            active_resolution,
        })
    }

    pub fn is_current(&self, resolved: Option<&str>) -> bool {
        let Ok(active) = ACTIVE.lock() else {
            return false;
        };
        let Some(slot) = active.agents.get(self.id) else {
            return false;
        };
        slot.accepts(self.generation, self.active_resolution, resolved)
    }
}

static ACTIVE: std::sync::LazyLock<Mutex<ActiveLaunches>> =
    std::sync::LazyLock::new(Default::default);

pub fn activate_agent_launch(id: &ManagedAgentId, fingerprint: Option<&str>) -> u64 {
    let Ok(mut launches) = ACTIVE.lock() else {
        return 0;
    };
    let Some(fingerprint) = fingerprint.filter(|s| !s.is_empty()) else {
        launches.agents.remove(id);
        return 0;
    };
    if let Some(slot) = launches.agents.get_mut(id) {
        if slot.fingerprint.is_none() {
            slot.fingerprint = Some(fingerprint.into());
            slot.configured = true;
        }
        if slot.fingerprint.as_deref() == Some(fingerprint) {
            return slot.generation;
        }
    }
    launches
        .replace(id, true, Some(fingerprint.into()))
        .unwrap_or(0)
}

/// Discarding old observations on the first successful lookup does not revoke
/// admitted launches. A failed lookup must fence them even before activation.
pub fn invalidate_changed_agent_launch(id: &ManagedAgentId, resolved: Option<&str>) -> Result<()> {
    let mut active = ACTIVE
        .lock()
        .map_err(|_| anyhow::anyhow!("agent.probe-failed"))?;
    if let Some(slot) = active.agents.get(id)
        && (resolved.is_none()
            || (slot.fingerprint.is_some() && slot.fingerprint.as_deref() != resolved))
    {
        active
            .replace(id, false, None)
            .ok_or_else(|| anyhow::anyhow!("agent.probe-failed"))?;
    }
    Ok(())
}

/// A cleared observation needs a lower bound too. The next generation is
/// strictly newer than every revoked request, without retaining deleted IDs.
pub fn agent_launch_projection(id: &ManagedAgentId, fingerprint: Option<&str>) -> (u64, bool) {
    let Ok(active) = ACTIVE.lock() else {
        return (0, false);
    };
    match active.agents.get(id) {
        Some(slot) => (
            slot.generation,
            slot.fingerprint.is_some() && slot.fingerprint.as_deref() == fingerprint,
        ),
        None => (active.last_generation.saturating_add(1), false),
    }
}

pub fn current_agent_launch_generation(id: &ManagedAgentId, fingerprint: &str) -> Option<u64> {
    let launches = ACTIVE.lock().ok()?;
    let slot = launches.agents.get(id)?;
    (slot.fingerprint.as_deref() == Some(fingerprint)).then_some(slot.generation)
}

pub(crate) fn agent_launch_is_current(
    id: &ManagedAgentId,
    fingerprint: &str,
    generation: u64,
) -> bool {
    let Ok(launches) = ACTIVE.lock() else {
        return false;
    };
    match launches.agents.get(id) {
        Some(slot) => {
            slot.generation == generation
                && slot.configured
                && slot
                    .fingerprint
                    .as_deref()
                    .is_none_or(|current| current == fingerprint)
        }
        None => !launches.desktop && generation == 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentLaunchVersion {
    pub(crate) digest: blake3::Hash,
    pub(crate) generation: u64,
}

/// A selection has an input identity even when no executable was resolved.
/// Keep the original error and never retry PATH resolution in the callback.
pub type AgentLaunchResolution = Result<ResolvedAgentLaunch, (AgentLaunchRequest, anyhow::Error)>;

#[derive(Clone, Copy)]
pub struct AgentLaunchRequest {
    generation: u64,
    active_resolution: Option<u64>,
    inputs: blake3::Hash,
}

impl AgentLaunchRequest {
    pub fn is_current(
        &self,
        id: &ManagedAgentId,
        config: &ManagedAgentConfig,
        use_local: bool,
        require_local: bool,
        fingerprint: Option<&str>,
    ) -> bool {
        self.resolution_is_current(id, fingerprint)
            && config
                .request_inputs(use_local, require_local)
                .is_ok_and(|digest| digest == self.inputs)
    }

    /// A plan prepared from an immutable App already owns the configuration
    /// snapshot. Only its process-local generation and lookup order can change.
    pub(crate) fn resolution_is_current(
        &self,
        id: &ManagedAgentId,
        fingerprint: Option<&str>,
    ) -> bool {
        ACTIVE
            .lock()
            .is_ok_and(|launches| match launches.agents.get(id) {
                Some(slot) => slot.accepts(self.generation, self.active_resolution, fingerprint),
                None => self.generation == 0 && !launches.desktop,
            })
    }
}

/// Never serialize this object. Its adapter includes the actual child environment.
#[derive(Clone)]
pub struct ResolvedAgentLaunch {
    pub adapter: AcpAdapterConfig,
    pub fingerprint: String,
    pub(crate) agent_id: ManagedAgentId,
    request: AgentLaunchRequest,
    digest: blake3::Hash,
}

impl ResolvedAgentLaunch {
    /// Called under the desktop publication lock, even for an unchanged healthy result.
    pub fn confirm_health(&self) -> Result<()> {
        let Some(order) = self.request.active_resolution else {
            return Ok(());
        };
        let mut launches = ACTIVE
            .lock()
            .map_err(|_| anyhow::anyhow!("agent.probe-failed"))?;
        if let Some(slot) = launches.agents.get_mut(&self.agent_id)
            && slot.generation == self.request.generation
        {
            slot.healthy_resolution = slot.healthy_resolution.max(order);
        }
        Ok(())
    }

    pub fn owns_diagnostic(&self, diagnostic: &super::ProviderDiagnosticSnapshot) -> bool {
        diagnostic.config_fingerprint.as_deref() == Some(self.fingerprint.as_str())
    }

    pub(crate) fn version(&self) -> AgentLaunchVersion {
        AgentLaunchVersion {
            digest: self.digest,
            generation: self.request.generation,
        }
    }

    /// The requested launch can still be admitted even when PATH selected a
    /// different binary. A concurrent edit, including A → B → A, supersedes it.
    pub fn is_current_request(
        &self,
        config: &ManagedAgentConfig,
        use_local_claude: bool,
        require_local_claude_executable: bool,
    ) -> bool {
        self.request.is_current(
            &self.agent_id,
            config,
            use_local_claude,
            require_local_claude_executable,
            Some(&self.fingerprint),
        )
    }

    /// Only the configuration writer which just activated this launch may
    /// move the prepared request from the old generation to its committed one.
    pub fn bind_active_generation(&mut self, generation: u64) {
        if generation != 0
            && current_agent_launch_generation(&self.agent_id, &self.fingerprint)
                == Some(generation)
        {
            self.request.generation = generation;
        }
    }
}

impl ManagedAgentConfig {
    // This is an in-memory optimistic concurrency check. The durable identity
    // below only includes options which actually alter execution.
    fn request_inputs(&self, use_local: bool, require_local: bool) -> Result<blake3::Hash> {
        Ok(blake3::hash(&serde_json::to_vec(&(
            &self.adapter.command,
            &self.adapter.args,
            &self.adapter.env,
            &self.executable_path,
            use_local,
            use_local && require_local,
        ))?))
    }

    pub fn launch_depends_on_cwd(&self, id: &ManagedAgentId) -> bool {
        #[cfg(windows)]
        return crate::acp::adapter::has_relative_zcode_backend(id.as_str(), &self.adapter.env);
        #[cfg(not(windows))]
        {
            let _ = id;
            false
        }
    }

    pub fn resolve_launch(
        &self,
        id: &ManagedAgentId,
        use_local_claude: bool,
        require_local_claude_executable: bool,
    ) -> Result<ResolvedAgentLaunch> {
        self.resolve_launch_in(
            id,
            use_local_claude,
            require_local_claude_executable,
            Path::new("."),
        )
    }

    pub fn resolve_launch_in(
        &self,
        id: &ManagedAgentId,
        use_local_claude: bool,
        require_local_claude_executable: bool,
        cwd: &Path,
    ) -> Result<ResolvedAgentLaunch> {
        self.resolve_selection_in(id, use_local_claude, require_local_claude_executable, cwd)?
            .map_err(|(_, error)| error)
    }

    /// Only a failure to capture a trustworthy request prevents reporting a
    /// selection. Adapter errors belong to that request and travel with it.
    pub(crate) fn resolve_selection_in(
        &self,
        id: &ManagedAgentId,
        use_local_claude: bool,
        require_local_claude_executable: bool,
        cwd: &Path,
    ) -> Result<AgentLaunchResolution> {
        let (generation, active_resolution) = ACTIVE
            .lock()
            .map_err(|_| anyhow::anyhow!("agent.probe-failed"))?
            .begin_resolution(id)
            .ok_or_else(|| anyhow::anyhow!("agent.probe-failed"))?;
        let request = AgentLaunchRequest {
            generation,
            active_resolution,
            inputs: self.request_inputs(use_local_claude, require_local_claude_executable)?,
        };
        Ok(self
            .resolve_request_in(
                id,
                use_local_claude,
                require_local_claude_executable,
                cwd,
                request,
            )
            .map_err(|error| (request, error)))
    }

    fn resolve_request_in(
        &self,
        id: &ManagedAgentId,
        use_local_claude: bool,
        require_local_claude_executable: bool,
        _cwd: &Path,
        request: AgentLaunchRequest,
    ) -> Result<ResolvedAgentLaunch> {
        let mut adapter = self.executable_adapter(id)?;
        resolve_adapter(&adapter)?;
        adapter.env = resolved_adapter_env(&adapter.env);
        let command = platform_adapter_command(&adapter.command);
        let executable =
            resolve_command_with_path(&command, adapter.env.get("PATH").map(String::as_str));
        let executable = Path::new(&executable);
        if !executable.is_absolute() || !executable.is_file() {
            return Err(AcpAdapterStartFailed {
                command,
                source: std::io::ErrorKind::NotFound.into(),
            }
            .into());
        }
        // Preserve the selected shim name for npx and npm package resolution.
        adapter.command = executable.to_string_lossy().into_owned();
        let required = should_require_local_claude_resolution(
            use_local_claude,
            require_local_claude_executable,
            &adapter.env,
        );
        let claude = local_claude_executable_for_env(use_local_claude, &adapter.env);
        if let Some(path) = &claude {
            adapter.env.insert(
                "CLAUDE_CODE_EXECUTABLE".into(),
                path.to_string_lossy().into_owned(),
            );
        } else if required {
            return Err(AcpAdapterStartFailed {
                command: "claude".into(),
                source: std::io::ErrorKind::NotFound.into(),
            }
            .into());
        }
        // Only configured environment entries, actual selections and effective constraints
        // are durable. Inherited PATH can contain ephemeral shell-specific directories.
        let executable = dunce::canonicalize(executable)?;
        let mut identity = blake3::Hasher::new();
        identity.update(&serde_json::to_vec(&(
            id,
            &executable,
            &adapter.args,
            &self.adapter.env,
            self.executable_path.is_some(),
            claude,
            required,
        ))?);
        if let Some(backend) = crate::acp::adapter::pin_dsh_backend(id.as_str(), &mut adapter)? {
            identity.update(&serde_json::to_vec(&backend)?);
        }
        #[cfg(windows)]
        if let Some(backend) =
            crate::acp::adapter::pin_zcode_backend(id.as_str(), _cwd, &mut adapter.env)?
        {
            identity.update(&serde_json::to_vec(&backend)?);
        }
        let digest = identity.finalize();
        Ok(ResolvedAgentLaunch {
            agent_id: id.clone(),
            adapter,
            fingerprint: digest.to_hex().to_string(),
            request,
            digest,
        })
    }
}

#[cfg(all(test, windows))]
mod zcode_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_identity_dsh_tracks_only_the_selected_node() {
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path().join("npm prefix");
        let package = prefix.join("node_modules/@deepseek-ai/dsh");
        fs::create_dir_all(package.join("lib")).unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"name":"@deepseek-ai/dsh","bin":{"dsh":"lib/bin.js"}}"#,
        )
        .unwrap();
        fs::write(package.join("lib/bin.js"), "// synthetic").unwrap();
        let shim = prefix.join("dsh.cmd");
        fs::write(
            &shim,
            r#""%dp0%\node_modules\@deepseek-ai\dsh\lib\bin.js" %*"#,
        )
        .unwrap();

        let node = if cfg!(windows) { "node.exe" } else { "node" };
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(second.join(node), b"second").unwrap();
        let id: ManagedAgentId = "deepseek-harness".parse().unwrap();
        let mut config = crate::config::catalog_agent_default_config(id.as_str()).unwrap();
        config.executable_path = Some(shim.to_str().unwrap().to_owned());
        let path = std::env::join_paths([&first, &second]).unwrap();
        config
            .adapter
            .env
            .insert("PATH".into(), path.into_string().unwrap());
        let resolve = || {
            config
                .resolve_launch(&id, false, false)
                .unwrap()
                .fingerprint
        };

        // Keep the configured PATH and shim fixed. Only PATH contents vary.
        let original = config.resolve_launch(&id, false, false).unwrap();
        let baseline = original.fingerprint;
        fs::write(first.join("unrelated-tool"), b"other").unwrap();
        assert_eq!(resolve(), baseline);
        fs::write(first.join(node), b"first").unwrap();
        let preferred = resolve();
        assert_ne!(preferred, baseline, "DSH now launches the first PATH node");
        assert_eq!(
            Path::new(&original.adapter.command),
            dunce::canonicalize(second.join(node)).unwrap()
        );
        assert_eq!(original.adapter.args.len(), 3);
        assert_eq!(
            Path::new(&original.adapter.args[0]),
            dunce::canonicalize(package.join("lib/bin.js")).unwrap()
        );
        assert_eq!(original.adapter.args[1..], ["--profile", "acp"]);

        fs::write(prefix.join(node), b"adjacent").unwrap();
        let adjacent = resolve();
        assert_ne!(adjacent, preferred);
        fs::remove_file(first.join(node)).unwrap();
        assert_eq!(resolve(), adjacent, "adjacent node still wins over PATH");
    }

    #[test]
    fn launch_identity_concurrent_bootstrap_can_join_but_late_failures_cannot_clear_success() {
        let id = "test-version-concurrent-bootstrap".parse().unwrap();
        std::thread::scope(|scope| {
            let (admitted, started) = std::sync::mpsc::channel();
            let (finish, done) = std::sync::mpsc::channel();
            let id = &id;
            let waiter = scope.spawn(move || {
                let concurrent = AgentLaunchProbe::begin(id).unwrap();
                admitted.send(()).unwrap();
                done.recv().unwrap();
                assert!(concurrent.is_current(Some("a")));
                assert!(!concurrent.is_current(Some("b")));
                assert!(!concurrent.is_current(None));
                activate_agent_launch(id, Some("a"))
            });
            started.recv().unwrap();
            assert_eq!(current_agent_launch_generation(id, "a"), None);
            let first = AgentLaunchProbe::begin(id).unwrap();
            assert!(first.is_current(Some("a")));
            let generation = activate_agent_launch(id, Some("a"));
            finish.send(()).unwrap();
            assert_eq!(waiter.join().unwrap(), generation);
        });
        activate_agent_launch(&id, None);
    }

    #[test]
    fn launch_identity_preparation_rejects_aba_for_success_and_error() {
        let id = "test-version-late-prepare".parse().unwrap();
        let pending = AgentLaunchProbe::begin(&id).unwrap();
        let first = activate_agent_launch(&id, Some("a"));
        let initial = AgentLaunchProbe::begin(&id).unwrap();
        assert!(initial.is_current(None));
        assert!(initial.is_current(Some("b")));
        activate_agent_launch(&id, Some("b"));
        let last = activate_agent_launch(&id, Some("a"));
        assert_ne!(first, last);
        for request in [pending, initial] {
            assert!(!request.is_current(Some("a")));
            assert!(!request.is_current(None));
        }
        activate_agent_launch(&id, None);
        let deleted = AgentLaunchProbe::begin(&id).unwrap();
        activate_agent_launch(&id, None);
        let replacement = AgentLaunchProbe::begin(&id).unwrap();
        assert!(replacement.is_current(None));
        assert!(!deleted.is_current(None));
        assert!(!deleted.is_current(Some("a")));
        activate_agent_launch(&id, None);
    }

    #[test]
    fn launch_identity_request_cannot_be_resigned_after_an_aba_edit() {
        let id = "test-request-aba".parse().unwrap();
        let mut config = ManagedAgentConfig::new(AcpAdapterConfig::default(), ".test", vec![]);
        config.executable_path = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let mut launch = config.resolve_launch(&id, false, false).unwrap();
        assert!(launch.is_current_request(&config, false, false));
        let first = activate_agent_launch(&id, Some(&launch.fingerprint));
        assert!(!launch.is_current_request(&config, false, false));
        launch.bind_active_generation(first);
        config.adapter.display_name = "Updated".into();
        assert!(launch.is_current_request(&config, false, true));
        config.adapter.args.push("changed".into());
        assert!(!launch.is_current_request(&config, false, false));
        config.adapter.args.pop();
        activate_agent_launch(&id, Some("other"));
        let last = activate_agent_launch(&id, Some(&launch.fingerprint));
        assert_ne!(first, last);
        assert_eq!(launch.version().generation, first);
        assert!(!launch.is_current_request(&config, false, false));
        activate_agent_launch(&id, None);
    }

    #[test]
    fn launch_identity_generation_rejects_aba_and_delete_recreate() {
        let id = "test-version-aba".parse().unwrap();
        let a = activate_agent_launch(&id, Some("a"));
        assert_ne!(a, 0);
        assert_eq!(activate_agent_launch(&id, Some("a")), a);
        let b = activate_agent_launch(&id, Some("b"));
        assert!(b > a);
        assert!(current_agent_launch_generation(&id, "a").is_none());
        let again = activate_agent_launch(&id, Some("a"));
        assert!(again > b);
        activate_agent_launch(&id, None);
        assert!(current_agent_launch_generation(&id, "a").is_none());
        assert!(activate_agent_launch(&id, Some("a")) > again);
        activate_agent_launch(&id, None);
    }

    #[test]
    fn launch_identity_ignores_display_skills_and_ineffective_options() {
        let id = "test-version-display".parse().unwrap();
        let mut config = ManagedAgentConfig::new(AcpAdapterConfig::default(), ".local", vec![]);
        config.executable_path = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let baseline = config
            .resolve_launch(&id, false, false)
            .unwrap()
            .fingerprint;
        config.adapter.display_name = "New".into();
        config.icon = "new-icon".into();
        config.primary_agent_dir = Some(".other".into());
        assert_eq!(
            config.resolve_launch(&id, false, true).unwrap().fingerprint,
            baseline
        );
        config
            .adapter
            .env
            .insert("CUSTOM".into(), "new-value".into());
        assert_ne!(config.diagnostic_fingerprint(&id).unwrap(), baseline);
        config.executable_path = Some("does-not-exist".into());
        assert!(config.resolve_launch(&id, false, false).is_err());
    }
}
