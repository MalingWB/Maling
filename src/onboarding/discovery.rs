use super::{
    environment::EnvironmentTool,
    model::{SetupError, fingerprint},
};
use crate::{
    config::{
        AcpAdapterConfig, DiagnosticError, ManagedAgentConfig, ManagedAgentId,
        ProviderDiagnosticSnapshot, ResolvedAgentLaunch, SettingsConfig,
    },
    platform::DesktopPlatform,
    process::find_executable_in_paths,
    storage::{
        configuration::with_configuration, load_settings_file, read_json, save_settings_file,
        write_json,
    },
};
use anyhow::Result;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub const CUSTOM_AGENT_BATCH_SIZE: usize = 50;

#[derive(Debug, Clone)]
pub struct SetupCandidate {
    pub id: ManagedAgentId,
    pub config: ManagedAgentConfig,
    pub expected_fingerprint: Option<String>,
}

pub enum CandidateDetection<'a> {
    Reuse(&'a ProviderDiagnosticSnapshot),
    Probe,
    Unavailable(Option<&'a ProviderDiagnosticSnapshot>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SetupLaunchKind {
    Npx,
    Local,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SetupUnavailableReason {
    NotInstalled,
    RuntimeRequired {
        tool: EnvironmentTool,
    },
    DoctorFailed {
        launch: SetupLaunchKind,
        error: Option<DiagnosticError>,
    },
}

pub enum PreparedAdapter {
    Ready(AcpAdapterConfig),
    Unavailable(SetupUnavailableReason),
}

pub fn launch_kind(candidate: &SetupCandidate) -> Result<SetupLaunchKind> {
    Ok(
        if crate::npx_cache::is_npx(&candidate.config.executable_adapter(&candidate.id)?) {
            SetupLaunchKind::Npx
        } else {
            SetupLaunchKind::Local
        },
    )
}

/// Only an observation of this exact launch can supply the setup choices.
/// A stale success may be refreshed without overwriting it on probe failure.
pub fn candidate_detection<'a>(
    candidate: &SetupCandidate,
    launch: Option<&ResolvedAgentLaunch>,
    diagnostic: Option<&'a ProviderDiagnosticSnapshot>,
) -> CandidateDetection<'a> {
    if candidate.expected_fingerprint.is_none() {
        return CandidateDetection::Probe;
    }
    match diagnostic {
        Some(snapshot) if snapshot.available => {
            if launch.is_some_and(|l| l.agent_id == candidate.id && l.owns_diagnostic(snapshot)) {
                CandidateDetection::Reuse(snapshot)
            } else {
                CandidateDetection::Probe
            }
        }
        diagnostic => CandidateDetection::Unavailable(diagnostic),
    }
}

pub fn candidates(
    settings: &SettingsConfig,
    after: Option<&str>,
) -> Result<(Vec<SetupCandidate>, Option<String>)> {
    let empty = BTreeMap::new();
    let configured = settings.agents.as_ref().unwrap_or(&empty);
    let mut candidates = Vec::new();
    if after.is_none() {
        let platform = DesktopPlatform::current();
        for entry in &crate::agent_catalog::builtin_agent_catalog().agents {
            if !entry.supports_platform(platform) {
                continue;
            }
            let id: ManagedAgentId = entry.id.parse()?;
            let existing = configured.get(&id);
            candidates.push(SetupCandidate {
                id,
                config: existing
                    .cloned()
                    .unwrap_or_else(|| ManagedAgentConfig::from_catalog(entry)),
                expected_fingerprint: existing.map(fingerprint).transpose()?,
            });
        }
    }
    let custom: Vec<_> = configured
        .iter()
        .filter(|(id, _)| {
            crate::agent_catalog::builtin_agent(id.as_str()).is_none()
                && after.is_none_or(|after| id.as_str() > after)
        })
        .take(CUSTOM_AGENT_BATCH_SIZE + 1)
        .collect();
    let next = (custom.len() > CUSTOM_AGENT_BATCH_SIZE)
        .then(|| custom[CUSTOM_AGENT_BATCH_SIZE - 1].0.as_str().to_string());
    for (id, config) in custom.into_iter().take(CUSTOM_AGENT_BATCH_SIZE) {
        candidates.push(SetupCandidate {
            id: id.clone(),
            config: config.clone(),
            expected_fingerprint: Some(fingerprint(config)?),
        });
    }
    Ok((candidates, next))
}

/// Discovers local ACP executables and prepared packages independently of saved instances.
/// A locally installed Agent CLI can use its catalog adapter; an npx launcher alone cannot.
pub fn prepared_adapter(
    candidate: &SetupCandidate,
    cwd: &Path,
    npx_launchable: bool,
) -> Result<PreparedAdapter> {
    let mut adapter = candidate.config.executable_adapter(&candidate.id)?;
    adapter.env = crate::acp::adapter::resolved_adapter_env(&adapter.env);
    #[cfg(windows)]
    crate::acp::adapter::pin_zcode_backend(candidate.id.as_str(), cwd, &mut adapter.env)?;
    prepare_adapter(candidate, adapter, cwd, npx_launchable)
}

pub fn prepare_adapter(
    candidate: &SetupCandidate,
    mut adapter: AcpAdapterConfig,
    cwd: &Path,
    npx_launchable: bool,
) -> Result<PreparedAdapter> {
    let not_installed = || {
        Ok(PreparedAdapter::Unavailable(
            SetupUnavailableReason::NotInstalled,
        ))
    };
    let path = adapter.env.get("PATH").map(OsStr::new);
    if crate::npx_cache::is_npx(&adapter) {
        if let Some(launch) =
            crate::npx_cache::cached_launch(&adapter, &adapter.args, cwd, &adapter.env)
        {
            adapter.command = launch.node.to_string_lossy().into_owned();
            adapter.args = std::iter::once(launch.script.to_string_lossy().into_owned())
                .chain(launch.args)
                .collect();
            return Ok(PreparedAdapter::Ready(adapter));
        }
        let installed = crate::agent_catalog::builtin_agent(candidate.id.as_str())
            .and_then(|entry| entry.installed_command.as_deref())
            .and_then(|command| find_executable_in_paths(command, path));
        if installed.is_none() {
            return not_installed();
        }
        if !npx_launchable {
            return Ok(PreparedAdapter::Unavailable(
                SetupUnavailableReason::RuntimeRequired {
                    tool: EnvironmentTool::Npx,
                },
            ));
        }
    }
    let executable = PathBuf::from(&adapter.command);
    if matches!(
        executable.file_stem().and_then(OsStr::to_str),
        Some("uv" | "uvx" | "bunx" | "pnpm" | "yarn")
    ) {
        return not_installed();
    }
    let executable = if executable.is_absolute() {
        executable.is_file().then_some(executable)
    } else {
        find_executable_in_paths(&adapter.command, path)
    };
    let Some(executable) = executable else {
        return not_installed();
    };
    adapter.command = executable.to_string_lossy().into_owned();
    Ok(PreparedAdapter::Ready(adapter))
}

/// The caller also holds the existing per-Agent/diagnostic commit guard. A failed write is never ready.
pub fn register_success(
    app: &crate::app::App,
    candidate: &SetupCandidate,
    launch: &ResolvedAgentLaunch,
    diagnostic: &ProviderDiagnosticSnapshot,
    cancelled: &AtomicBool,
) -> Result<SettingsConfig> {
    let paths = &app.paths;
    with_configuration(&paths.user_gold_band_dir(), || {
        if cancelled.load(Ordering::Acquire) {
            return Err(SetupError::new("setup.probe-cancelled").into());
        }
        let mut settings = load_settings_file(&paths.user_settings_file())?;
        let existing = settings
            .agents
            .as_ref()
            .and_then(|agents| agents.get(&candidate.id));
        let actual = existing.map(fingerprint).transpose()?;
        let candidate_fingerprint = fingerprint(&candidate.config)?;
        let current = |config: &ManagedAgentConfig| {
            launch.is_current_request(
                config,
                app.config.use_local_claude,
                app.config.require_local_claude_executable,
            )
        };
        // Rechecking a configured candidate owns only the diagnostic. A
        // concurrent rename or Skills change must survive without a rewrite.
        // A path repair, by contrast, still needs its exact saved baseline.
        let observation_only =
            candidate.expected_fingerprint.as_deref() == Some(candidate_fingerprint.as_str());
        let own_registration = candidate.expected_fingerprint.is_none()
            && actual.as_deref() == Some(candidate_fingerprint.as_str());
        let may_commit = if observation_only {
            existing.is_some_and(current)
        } else {
            actual == candidate.expected_fingerprint || own_registration
        };
        if launch.agent_id != candidate.id || !current(&candidate.config) || !may_commit {
            return Err(SetupError::new("setup.configuration-conflict").into());
        }
        if !diagnostic.available || !launch.owns_diagnostic(diagnostic) {
            return Err(SetupError::new("setup.agent-unavailable").into());
        }
        if !observation_only && !own_registration {
            settings
                .agents
                .get_or_insert_with(Default::default)
                .insert(candidate.id.clone(), candidate.config.clone());
            save_settings_file(&paths.user_settings_file(), &settings)?;
        }
        let path = paths.agent_diagnostics_file();
        let mut diagnostics: BTreeMap<String, ProviderDiagnosticSnapshot> = if path.exists() {
            read_json(&path)?
        } else {
            BTreeMap::new()
        };
        diagnostics.insert(candidate.id.as_str().to_string(), diagnostic.clone());
        write_json(&path, &diagnostics)?;
        load_settings_file(&paths.user_settings_file())
    })
    .map_err(|error| {
        if error.is::<SetupError>()
            || error.is::<crate::storage::configuration::ConfigurationError>()
        {
            error
        } else {
            SetupError::new("setup.commit-failed").into()
        }
    })
}

pub struct IsolatedProbeDirectory(pub camino::Utf8PathBuf);
impl IsolatedProbeDirectory {
    pub fn new() -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("gold-band-onboarding-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path)?;
        Ok(Self(
            camino::Utf8PathBuf::from_path_buf(path)
                .map_err(|_| SetupError::new("setup.probe-failed"))?,
        ))
    }
}
impl Drop for IsolatedProbeDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
