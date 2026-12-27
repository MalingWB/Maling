use gold_band::{
    config::{
        ManagedAgentId, ProviderDiagnosticSnapshot, ResolvedAgentLaunch,
        current_agent_launch_generation,
    },
    npx_cache::{self, RepairGuard, RepairItem},
};
use serde::Serialize;

use crate::{
    commands::{CommandResult, command_error},
    state::DesktopState,
};
use std::{path::PathBuf, str::FromStr};
use tauri::{AppHandle, Manager};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheRepairPreview {
    pub token: String,
    pub paths: Vec<String>,
}

fn repair_generation(
    id: &ManagedAgentId,
    launch: &ResolvedAgentLaunch,
    diagnostic: &ProviderDiagnosticSnapshot,
) -> anyhow::Result<u64> {
    current_agent_launch_generation(id, &launch.fingerprint)
        .filter(|_| !diagnostic.available && launch.owns_diagnostic(diagnostic))
        .ok_or_else(|| npx_cache::error("npx-cache.changed"))
}

fn prepare(
    state: &DesktopState,
    id: &ManagedAgentId,
) -> anyhow::Result<(CacheRepairPreview, PathBuf, Vec<PathBuf>)> {
    let app = state.app()?;
    let launch = app
        .resolve_agent_launch(id.as_str())
        .map_err(|_| npx_cache::error("npx-cache.changed"))?;
    let Some((_, Some(diagnostic))) = state.agent_observation(id)? else {
        return Err(npx_cache::error("npx-cache.changed"));
    };
    let generation = repair_generation(id, &launch, &diagnostic)?;
    let reason = diagnostic
        .error
        .as_ref()
        .and_then(|e| e.params.get("reason"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let manifests = npx_cache::missing_manifests(reason);
    if manifests.is_empty() {
        return Err(npx_cache::error("npx-cache.unavailable"));
    }
    let cache = npx_cache::resolve_cache(&launch.adapter, app.paths.repo_root.as_std_path())?;
    let targets = npx_cache::validate_targets(&cache, &manifests)?;
    let paths = targets
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    // Resolving npm's cache can block. Never authorize an older preview
    // after a replacement or A -> B -> A change during that call.
    if current_agent_launch_generation(id, &launch.fingerprint) != Some(generation) {
        return Err(npx_cache::error("npx-cache.changed"));
    }
    let input = serde_json::to_vec(&(
        id,
        generation,
        &launch.fingerprint,
        diagnostic,
        &app.paths.repo_root,
        &paths,
    ))?;
    let token = blake3::hash(&input).to_hex().to_string();
    Ok((CacheRepairPreview { token, paths }, cache, targets))
}

#[tauri::command]
pub async fn preview_agent_cache_repair(
    app_handle: AppHandle,
    agent_type: String,
) -> CommandResult<CacheRepairPreview> {
    tauri::async_runtime::spawn_blocking(move || {
        let id = ManagedAgentId::from_str(&agent_type).map_err(command_error)?;
        prepare(&app_handle.state::<DesktopState>(), &id)
            .map(|p| p.0)
            .map_err(command_error)
    })
    .await
    .map_err(|_| command_error(npx_cache::error("npx-cache.unavailable")))?
}

#[tauri::command]
pub async fn repair_agent_cache(
    app_handle: AppHandle,
    agent_type: String,
    token: String,
) -> CommandResult<Vec<RepairItem>> {
    tauri::async_runtime::spawn_blocking(move || {
        let id = ManagedAgentId::from_str(&agent_type).map_err(command_error)?;
        let state = app_handle.state::<DesktopState>();
        let guard = RepairGuard::acquire().map_err(command_error)?;
        // Serialize only this Agent’s diagnostics; running adapters remain untouched.
        let _diagnostic_guard = state.agent_diagnostic_guard(&id).map_err(command_error)?;
        let (preview, cache, targets) = prepare(&state, &id).map_err(command_error)?;
        if preview.token != token {
            return Err(command_error(npx_cache::error("npx-cache.changed")));
        }
        Ok(npx_cache::remove_targets(&cache, &targets, &guard))
    })
    .await
    .map_err(|_| command_error(npx_cache::error("npx-cache.cleanup-failed")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::config::{AcpAdapterConfig, ManagedAgentConfig, activate_agent_launch};

    #[test]
    fn demand_cache_repair_requires_a_current_failure_and_rejects_an_aba_preview() {
        let id = "fixture-cache-observation".parse().unwrap();
        let mut config = ManagedAgentConfig::new(AcpAdapterConfig::default(), ".test", vec![]);
        config.executable_path = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let launch = config.resolve_launch(&id, false, false).unwrap();
        let mut diagnostic = ProviderDiagnosticSnapshot {
            checked_at: "100Z".into(),
            available: false,
            config_fingerprint: None,
            capabilities: None,
            error: None,
        };
        let first = activate_agent_launch(&id, Some(&launch.fingerprint));
        assert!(repair_generation(&id, &launch, &diagnostic).is_err());
        diagnostic.config_fingerprint = Some("old".into());
        assert!(repair_generation(&id, &launch, &diagnostic).is_err());
        diagnostic.config_fingerprint = Some(launch.fingerprint.clone());
        assert_eq!(repair_generation(&id, &launch, &diagnostic).unwrap(), first);
        activate_agent_launch(&id, Some("other"));
        assert!(repair_generation(&id, &launch, &diagnostic).is_err());
        activate_agent_launch(&id, Some(&launch.fingerprint));
        assert_ne!(repair_generation(&id, &launch, &diagnostic).unwrap(), first);
        diagnostic.available = true;
        assert!(repair_generation(&id, &launch, &diagnostic).is_err());
        activate_agent_launch(&id, None);
    }
}
