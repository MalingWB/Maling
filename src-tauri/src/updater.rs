use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::Engine;
use camino::{Utf8Path, Utf8PathBuf};
use gold_band::config::{DesktopAvailableUpdate, DesktopLanguage, RuntimeConfig};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};
use tracing::warn;
use url::Url;

use crate::{channel::current_channel_config, state::DesktopState};

const POLL_INTERVAL_MINUTES: u64 = 240;
/// Lets startup restore and Agent diagnostics settle before the first background check.
const INITIAL_POLL_DELAY: Duration = Duration::from_secs(20);
const UPDATE_STATUS_EVENT: &str = "gold-band://update-status";
const UPDATE_PROGRESS_EVENT: &str = "gold-band://update-download-progress";
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterSettingsVm {
    pub channel: String,
    pub built_in_url: String,
    pub override_url: Option<String>,
    pub effective_url: String,
    pub poll_interval_minutes: u64,
}

/// Ready identifies the staged package. Before that, failed checks retain
/// the most recently known remote release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateCheckStatus {
    Idle,
    Checking,
    Available,
    NotAvailable,
    Downloading,
    Ready,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdatePhase {
    Check,
    Download,
    Install,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfoVm {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateErrorVm {
    pub code: String,
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatusVm {
    /// One process-local sequence for events, IPC replies and bootstrap snapshots.
    pub revision: u64,
    pub status: UpdateCheckStatus,
    pub checked_at: Option<String>,
    pub update: Option<UpdateInfoVm>,
    pub error: Option<UpdateErrorVm>,
    pub background: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdaterError {
    #[error("updater.invalid-url")]
    InvalidUrl,
    #[error("updater.context-unavailable")]
    ContextUnavailable,
    #[error("updater.installation-deferred")]
    InstallationDeferred,
    #[error("updater.no-update")]
    NoUpdate,
    #[error("update package signature is invalid")]
    InvalidSignature,
    #[error("update package is not newer than the running version")]
    StalePackage,
    #[error("updater {phase:?} failed")]
    Plugin {
        phase: UpdatePhase,
        #[source]
        source: tauri_plugin_updater::Error,
    },
    #[error("updater {phase:?} io failed")]
    Io {
        phase: UpdatePhase,
        #[source]
        source: std::io::Error,
    },
}

impl UpdaterError {
    fn plugin(phase: UpdatePhase) -> impl FnOnce(tauri_plugin_updater::Error) -> Self {
        move |source| Self::Plugin { phase, source }
    }

    fn io(phase: UpdatePhase) -> impl FnOnce(std::io::Error) -> Self {
        move |source| Self::Io { phase, source }
    }

    pub fn phase(&self) -> UpdatePhase {
        match self {
            Self::InvalidUrl | Self::ContextUnavailable | Self::NoUpdate => UpdatePhase::Check,
            Self::InvalidSignature | Self::StalePackage | Self::InstallationDeferred => {
                UpdatePhase::Install
            }
            Self::Plugin { phase, .. } | Self::Io { phase, .. } => *phase,
        }
    }

    pub fn code(&self) -> &'static str {
        use tauri_plugin_updater::Error as PluginError;
        match self {
            Self::InvalidUrl => "updater.invalid-url",
            Self::ContextUnavailable => "updater.context-unavailable",
            Self::NoUpdate => "updater.no-update",
            Self::InstallationDeferred => "updater.installation-deferred",
            Self::InvalidSignature => "updater.signature-invalid",
            Self::StalePackage => "updater.stale-package",
            Self::Io { .. } => "updater.io",
            Self::Plugin { phase, source } => match source {
                PluginError::Reqwest(_) | PluginError::Network(_) => "updater.network",
                PluginError::Minisign(_)
                | PluginError::Base64(_)
                | PluginError::SignatureUtf8(_) => "updater.signature-invalid",
                PluginError::ReleaseNotFound
                | PluginError::Serialization(_)
                | PluginError::Semver(_)
                | PluginError::UrlParse(_)
                | PluginError::TargetNotFound(_)
                | PluginError::TargetsNotFound(_) => "updater.manifest-invalid",
                PluginError::Io(_) => "updater.io",
                _ => match phase {
                    UpdatePhase::Check => "updater.check-failed",
                    UpdatePhase::Download => "updater.download-failed",
                    UpdatePhase::Install => "updater.install-failed",
                },
            },
        }
    }

    /// Structured params only: the phase for UI copy and the technical cause chain for diagnostics.
    pub fn params(&self) -> serde_json::Value {
        serde_json::json!({ "phase": self.phase(), "detail": error_chain(self) })
    }

    pub fn vm(&self) -> UpdateErrorVm {
        UpdateErrorVm {
            code: self.code().to_string(),
            params: self.params(),
        }
    }
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut detail = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        detail.push_str(": ");
        detail.push_str(&cause.to_string());
        source = cause.source();
    }
    detail
}

/// A verified-at-download package waiting for the exit lifecycle to install it. The package and
/// its signature are persisted so a crash cannot lose a critical update. The running
/// process resolves the installer on download or during startup verification.
#[derive(Clone)]
pub struct PendingUpdate {
    pub version: String,
    pub package: Utf8PathBuf,
    pub signature: String,
    pub update: Option<Update>,
}

pub(crate) enum PendingUpdateSource {
    Startup(u64),
    Download,
}

impl PendingUpdateSource {
    pub(crate) fn permits(&self, current: &UpdateStatusVm) -> bool {
        match self {
            Self::Download => current.status == UpdateCheckStatus::Downloading,
            Self::Startup(revision) => {
                // An in-flight check has no release decision yet. Do not
                // cross a completed check, even if another check has begun.
                !matches!(
                    current.status,
                    UpdateCheckStatus::Downloading | UpdateCheckStatus::Ready
                ) && (current.revision == *revision
                    || (current.status == UpdateCheckStatus::Checking
                        && revision.checked_add(1) == Some(current.revision)))
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingUpdateManifest {
    version: String,
    signature: String,
    slot: PackageSlot,
    #[serde(default)]
    startup_restart_requested: bool,
}

// A successor can inspect a deferred download while another task stages a
// replacement. Keep the lock outside both slots and the committed manifest.
// Never wait for a writer during the final exit decision.
fn try_pending_commit(dir: &Utf8Path) -> std::io::Result<std::fs::File> {
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(format!("{dir}.lock"))?;
    lock.try_lock().map_err(std::io::Error::from)?;
    Ok(lock)
}

#[derive(Clone)]
pub(crate) struct UpdateCheckOutcome {
    status: UpdateStatusVm,
    update: Option<Update>,
}

pub fn initial_update_status(checked_at: Option<String>) -> UpdateStatusVm {
    UpdateStatusVm {
        revision: 0,
        status: UpdateCheckStatus::Idle,
        checked_at,
        update: None,
        error: None,
        background: false,
    }
}

impl UpdateStatusVm {
    /// Only the initial status may inherit a persisted release. An empty result
    /// after a check is authoritative, even if a workspace captured older settings.
    pub(crate) fn with_initial_release(
        mut self,
        running_version: &str,
        load: impl FnOnce() -> Option<DesktopAvailableUpdate>,
    ) -> Self {
        if self.status == UpdateCheckStatus::Idle
            && self.update.is_none()
            && let Some(update) = load().filter(|update| update.current_version == running_version)
        {
            self.update = Some(UpdateInfoVm {
                version: update.version,
                current_version: update.current_version,
                notes: update.notes,
                pub_date: update.pub_date,
            });
        }
        self
    }
}

pub fn updater_settings(config: &RuntimeConfig) -> UpdaterSettingsVm {
    let channel_config = current_channel_config();
    let built_in_url = channel_config.updater_endpoint.to_string();
    let override_url = config.desktop_updater_url_override.clone();
    let effective_url = override_url.clone().unwrap_or_else(|| built_in_url.clone());
    UpdaterSettingsVm {
        channel: channel_config.channel.to_string(),
        built_in_url,
        override_url,
        effective_url,
        poll_interval_minutes: POLL_INTERVAL_MINUTES,
    }
}

pub fn normalize_updater_url_override(value: Option<String>) -> Result<Option<String>> {
    let Some(value) = value
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
    else {
        return Ok(None);
    };
    validate_updater_url(&value)?;
    Ok(Some(value))
}

pub fn validate_updater_url(value: &str) -> Result<(), UpdaterError> {
    parse_updater_url(value, current_channel_config().allow_http_updater).map(drop)
}

fn parse_updater_url(value: &str, allow_http: bool) -> Result<Url, UpdaterError> {
    let parsed = Url::parse(value).map_err(|_| UpdaterError::InvalidUrl)?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_http || cfg!(debug_assertions) => Ok(parsed),
        _ => Err(UpdaterError::InvalidUrl),
    }
}

pub fn start_update_polling<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(INITIAL_POLL_DELAY).await;
        loop {
            poll_update_once(&app, current_channel_config().silent_update_enabled).await;
            tokio::time::sleep(Duration::from_secs(POLL_INTERVAL_MINUTES * 60)).await;
        }
    });
}

pub async fn check_update<R: Runtime>(app: &AppHandle<R>, background: bool) -> UpdateStatusVm {
    perform_update_check(app, background).await.status
}

async fn poll_update_once<R: Runtime>(app: &AppHandle<R>, silent_update_enabled: bool) {
    let outcome = perform_update_check(app, true).await;
    if silent_update_enabled
        && let Some(update) = outcome.update
        && is_critical(&update)
        && begin_download(app, Some(outcome.status.revision)).is_some()
    {
        finish_download(app, download_pending_update(app, Some(update)).await);
    }
}

fn is_critical(update: &Update) -> bool {
    update
        .raw_json
        .get("critical")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

async fn perform_update_check<R: Runtime>(
    app: &AppHandle<R>,
    background: bool,
) -> UpdateCheckOutcome {
    let Some(state) = app.try_state::<DesktopState>() else {
        return UpdateCheckOutcome {
            status: initial_update_status(None),
            update: None,
        };
    };
    let current_outcome = || UpdateCheckOutcome {
        status: state
            .update_status()
            .unwrap_or_else(|_| initial_update_status(None)),
        update: None,
    };
    let known_update = known_update(app);
    let mut joined = None;
    let started = state.transition_update_check(|current, poll| {
        if current.status == UpdateCheckStatus::Checking {
            if background && !current.background && poll.is_none() {
                let (send, receive) = tokio::sync::oneshot::channel();
                *poll = Some(send);
                joined = Some(receive);
            }
            return None;
        }
        if current.status == UpdateCheckStatus::Downloading {
            return None;
        }
        Some(UpdateStatusVm {
            revision: current.revision,
            status: UpdateCheckStatus::Checking,
            checked_at: current.checked_at.clone(),
            update: known_update.clone(),
            error: None,
            background,
        })
    });
    let Some(checking) = started else {
        if let Some(joined) = joined {
            return joined.await.unwrap_or_else(|_| current_outcome());
        }
        return current_outcome();
    };
    let _ = app.emit(UPDATE_STATUS_EVENT, checking.as_ref());

    let checked_at = Some(current_timestamp());
    let result = check_remote_update(app).await;
    let update = result.as_ref().ok().and_then(|update| update.clone());
    let status = checked_status(result, known_update, checked_at.clone(), background);
    // Recovery or a user download may have won while the request was in flight.
    // A superseded check must neither persist its result nor trigger a download.
    let mut waiting_poll = None;
    let Some(status) = state.transition_update_check(|current, poll| {
        if !Arc::ptr_eq(current, &checking) {
            return None;
        }
        waiting_poll = poll.take();
        Some(status)
    }) else {
        return current_outcome();
    };
    let _ = state.persist_updater_last_checked_at(checked_at);
    if !matches!(status.status, UpdateCheckStatus::Error) && status.error.is_none() {
        let _ = state.persist_available_update(status.update.clone());
    }
    if !state
        .update_snapshot()
        .is_ok_and(|latest| Arc::ptr_eq(&latest, &status))
    {
        return current_outcome();
    }
    let _ = app.emit(UPDATE_STATUS_EVENT, status.as_ref());
    let outcome = UpdateCheckOutcome {
        status: status.as_ref().clone(),
        update,
    };
    if let Some(waiter) = waiting_poll {
        let _ = waiter.send(outcome.clone());
    }
    outcome
}

/// Version comparison is the only source of truth: a failed check keeps the last known release.
fn checked_status(
    result: Result<Option<Update>, UpdaterError>,
    known_update: Option<UpdateInfoVm>,
    checked_at: Option<String>,
    background: bool,
) -> UpdateStatusVm {
    let (status, update, error) = match result {
        Ok(Some(update)) => (
            UpdateCheckStatus::Available,
            Some(update_info(&update)),
            None,
        ),
        Ok(None) => (UpdateCheckStatus::NotAvailable, None, None),
        Err(error) => {
            let status = if known_update.is_some() {
                UpdateCheckStatus::Available
            } else {
                UpdateCheckStatus::Error
            };
            (status, known_update, Some(error.vm()))
        }
    };
    UpdateStatusVm {
        revision: 0,
        status,
        checked_at,
        update,
        error,
        background,
    }
}

fn known_update<R: Runtime>(app: &AppHandle<R>) -> Option<UpdateInfoVm> {
    let state = app.try_state::<DesktopState>()?;
    state
        .update_status()
        .ok()?
        .with_initial_release(&app.package_info().version.to_string(), || {
            state.context().ok()?.config.desktop_available_update
        })
        .update
}

/// Starts the one app-wide install: an already downloaded package goes straight to the exit
/// lifecycle, otherwise a single download runs in the background and every entry point observes
/// it through status events.
pub fn start_update_install(app: &AppHandle) -> Result<UpdateStatusVm, UpdaterError> {
    let state = app.state::<DesktopState>();
    let Some(status) = begin_download(app, None) else {
        if state.has_pending_update() {
            request_install_restart(app);
        }
        return state
            .update_status()
            .map_err(|_| UpdaterError::ContextUnavailable);
    };
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = download_pending_update(&handle, None).await;
        if finish_download(&handle, result) {
            request_install_restart(&handle);
        }
    });
    Ok(status)
}

fn request_install_restart(app: &AppHandle) {
    if let Err(error) = crate::desktop_lifecycle::request_app_restart(app) {
        warn!(code = %error.code, "update install restart was not started");
    }
}

fn begin_download<R: Runtime>(
    app: &AppHandle<R>,
    poll_revision: Option<u64>,
) -> Option<UpdateStatusVm> {
    let state = app.try_state::<DesktopState>()?;
    let known_update = known_update(app);
    let status = state.transition_update_status(|current| {
        if current.status == UpdateCheckStatus::Downloading
            || poll_revision.is_some_and(|revision| revision != current.revision)
        {
            return None;
        }
        Some(UpdateStatusVm {
            revision: current.revision,
            status: UpdateCheckStatus::Downloading,
            checked_at: current.checked_at.clone(),
            update: current.update.clone().or(known_update),
            error: None,
            background: poll_revision.is_some(),
        })
    })?;
    let _ = app.emit(UPDATE_STATUS_EVENT, status.as_ref());
    Some(status.as_ref().clone())
}

fn finish_download<R: Runtime>(
    app: &AppHandle<R>,
    result: Result<PendingUpdate, UpdaterError>,
) -> bool {
    let Some(state) = app.try_state::<DesktopState>() else {
        return false;
    };
    let next = match result {
        Ok(pending) => state
            .commit_pending_update(
                pending,
                &app.package_info().version.to_string(),
                PendingUpdateSource::Download,
            )
            .ok()
            .flatten(),
        Err(error) => {
            if !matches!(error, UpdaterError::NoUpdate) {
                warn!(code = error.code(), detail = %error_chain(&error), "update download failed");
            }
            state.transition_update_status(|current| {
                if current.status != UpdateCheckStatus::Downloading {
                    return None;
                }
                let mut next = current.as_ref().clone();
                if matches!(error, UpdaterError::NoUpdate) {
                    next.status = UpdateCheckStatus::NotAvailable;
                    next.update = None;
                    next.error = None;
                } else {
                    next.status = if next.update.is_some() {
                        UpdateCheckStatus::Available
                    } else {
                        UpdateCheckStatus::Error
                    };
                    next.error = Some(error.vm());
                }
                Some(next)
            })
        }
    };
    let Some(next) = next else { return false };
    if next.error.is_none() {
        let _ = state.persist_available_update(next.update.clone());
    }
    if state
        .update_snapshot()
        .is_ok_and(|latest| Arc::ptr_eq(&latest, &next))
    {
        let _ = app.emit(UPDATE_STATUS_EVENT, next.as_ref());
    }
    next.status == UpdateCheckStatus::Ready
}

async fn download_pending_update<R: Runtime>(
    app: &AppHandle<R>,
    update: Option<Update>,
) -> Result<PendingUpdate, UpdaterError> {
    let update = match update {
        Some(update) => update,
        None => check_remote_update(app)
            .await?
            .ok_or(UpdaterError::NoUpdate)?,
    };
    #[cfg(not(test))]
    let dir = pending_update_dir();
    #[cfg(test)]
    let dir = app.state::<tests::TestUpdateDir>().0.clone();
    if !is_newer_version(&update.version, &app.package_info().version.to_string()) {
        return Err(UpdaterError::StalePackage);
    }
    let public_key = updater_channel(app).updater_public_key;
    let reusable = tokio::task::spawn_blocking({
        let dir = dir.clone();
        let version = update.version.clone();
        let signature = update.signature.clone();
        move || {
            let Some(pending) = read_pending_update(&dir) else {
                return Ok(None);
            };
            if pending.version != version || pending.signature != signature {
                return Ok(None);
            }
            match read_verified_package(
                &pending.package,
                &signature,
                public_key,
                UpdatePhase::Download,
            ) {
                Ok(_) => {
                    let (_commit, dir, manifest) = pending.current_manifest()?;
                    manifest.slot.other().reclaim(dir);
                    Ok(Some(pending))
                }
                Err(UpdaterError::InvalidSignature) => Ok(None),
                Err(error) => Err(error),
            }
        }
    })
    .await
    .map_err(|error| UpdaterError::Io {
        phase: UpdatePhase::Download,
        source: std::io::Error::other(error),
    })??;
    if let Some(mut pending) = reusable {
        pending.update = Some(update);
        return Ok(pending);
    }
    let progress_app = app.clone();
    let mut progress = DownloadProgress::default();
    let bytes = update
        .download(
            move |chunk, total| {
                if let Some(payload) = progress.record(chunk, total, Instant::now()) {
                    let _ = progress_app.emit(UPDATE_PROGRESS_EVENT, payload);
                }
            },
            || {},
        )
        .await
        .map_err(UpdaterError::plugin(UpdatePhase::Download))?;

    let version = update.version.clone();
    let signature = update.signature.clone();
    let package = tokio::task::spawn_blocking(move || {
        write_pending_update(&dir, &version, &signature, &bytes)
    })
    .await
    .map_err(|error| UpdaterError::Io {
        phase: UpdatePhase::Download,
        source: std::io::Error::other(error),
    })?
    .map_err(UpdaterError::io(UpdatePhase::Download))?;

    Ok(PendingUpdate {
        version: update.version.clone(),
        package,
        signature: update.signature.clone(),
        update: Some(update),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateDownloadProgress {
    downloaded: u64,
    total: Option<u64>,
}

/// Coalesces per-chunk callbacks so the UI receives at most one progress event per interval,
/// plus the first and the completing chunk.
#[derive(Default)]
struct DownloadProgress {
    downloaded: u64,
    last_emit: Option<Instant>,
}

impl DownloadProgress {
    fn record(
        &mut self,
        chunk: usize,
        total: Option<u64>,
        now: Instant,
    ) -> Option<UpdateDownloadProgress> {
        self.downloaded += chunk as u64;
        let complete = total.is_some_and(|total| self.downloaded >= total);
        let due = self
            .last_emit
            .is_none_or(|last| now.duration_since(last) >= PROGRESS_EMIT_INTERVAL);
        if !complete && !due {
            return None;
        }
        self.last_emit = Some(now);
        Some(UpdateDownloadProgress {
            downloaded: self.downloaded,
            total,
        })
    }
}

async fn check_remote_update<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<Option<Update>, UpdaterError> {
    build_updater(app)?
        .check()
        .await
        .map_err(UpdaterError::plugin(UpdatePhase::Check))
}

fn update_info(update: &Update) -> UpdateInfoVm {
    UpdateInfoVm {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        notes: update.body.clone(),
        pub_date: update.date.map(|date| date.to_string()),
    }
}

fn updater_channel<R: Runtime>(_app: &AppHandle<R>) -> crate::channel::DesktopChannelConfig {
    #[cfg(test)]
    if let Some(channel) = _app.try_state::<crate::channel::DesktopChannelConfig>() {
        return *channel;
    }
    current_channel_config()
}

fn build_updater<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<tauri_plugin_updater::Updater, UpdaterError> {
    let state = app
        .try_state::<DesktopState>()
        .ok_or(UpdaterError::ContextUnavailable)?;
    let config = state
        .context()
        .map_err(|_| UpdaterError::ContextUnavailable)?
        .config;
    let channel_config = updater_channel(app);
    let endpoints = updater_endpoint_strings(
        channel_config.channel,
        channel_config.updater_endpoint,
        config.desktop_updater_url_override.as_deref(),
        config.desktop_language,
    )
    .into_iter()
    .map(|endpoint| parse_updater_url(&endpoint, channel_config.allow_http_updater))
    .collect::<Result<Vec<_>, _>>()?;
    let builder = app.updater_builder();
    #[cfg(test)]
    let builder = if app
        .try_state::<crate::channel::DesktopChannelConfig>()
        .is_some()
    {
        builder.no_proxy()
    } else {
        builder
    };
    builder
        .pubkey(channel_config.updater_public_key)
        .endpoints(endpoints)
        .map_err(|_| UpdaterError::InvalidUrl)?
        .build()
        .map_err(UpdaterError::plugin(UpdatePhase::Check))
}

fn updater_endpoint_strings(
    channel: &str,
    built_in_endpoint: &str,
    override_url: Option<&str>,
    language: DesktopLanguage,
) -> Vec<String> {
    if let Some(override_url) = override_url {
        return vec![override_url.to_string()];
    }

    let localized = localized_default_updater_endpoint(channel, built_in_endpoint, language);
    if localized == built_in_endpoint {
        vec![localized]
    } else {
        vec![localized, built_in_endpoint.to_string()]
    }
}

fn localized_default_updater_endpoint(
    channel: &str,
    endpoint: &str,
    language: DesktopLanguage,
) -> String {
    if channel != "default" {
        return endpoint.to_string();
    }
    let Ok(mut url) = Url::parse(endpoint) else {
        return endpoint.to_string();
    };
    if url.path_segments().and_then(Iterator::last) != Some("latest.json") {
        return endpoint.to_string();
    }
    let filename = format!("latest.{}.json", release_notes_locale(language));
    {
        let Ok(mut segments) = url.path_segments_mut() else {
            return endpoint.to_string();
        };
        segments.pop().push(&filename);
    }
    url.into()
}

fn release_notes_locale(language: DesktopLanguage) -> &'static str {
    match language {
        DesktopLanguage::ZhCn => "zh-CN",
        DesktopLanguage::ZhTw => "zh-TW",
        DesktopLanguage::En => "en",
        DesktopLanguage::JaJp => "ja-JP",
        DesktopLanguage::KoKr => "ko-KR",
        DesktopLanguage::PtBr => "pt-BR",
        DesktopLanguage::Es => "es",
    }
}

fn current_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// ── Pending package: download → persist → install from the exit lifecycle ──

fn pending_update_dir() -> Utf8PathBuf {
    let dir = std::env::temp_dir().join(format!("{}-update", current_channel_config().app_key));
    Utf8PathBuf::from_path_buf(dir)
        .unwrap_or_else(|dir| Utf8PathBuf::from(dir.to_string_lossy().as_ref()))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum PackageSlot {
    A,
    B,
}

impl PackageSlot {
    fn path(self, dir: &Utf8Path) -> Utf8PathBuf {
        dir.join(match self {
            Self::A => "update-a.pkg",
            Self::B => "update-b.pkg",
        })
    }

    fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    fn reclaim(self, dir: &Utf8Path) {
        if let Err(error) = remove_if_present(&self.path(dir)) {
            warn!(%error, "inactive update package cleanup deferred");
        }
    }
}

fn remove_if_present(path: &Utf8Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

const STAGED_MANIFEST: &str = "pending.json.next";

fn pending_manifest_path(dir: &Utf8Path) -> Utf8PathBuf {
    dir.join("pending.json")
}

/// Only pending.json publishes a package. A crash while staging leaves at
/// most one unreferenced package, even when the next version is unchanged.
fn write_pending_update(
    dir: &Utf8Path,
    version: &str,
    signature: &str,
    bytes: &[u8],
) -> std::io::Result<Utf8PathBuf> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _commit = try_pending_commit(dir)?;
    let previous = match read_manifest(dir) {
        Ok(manifest) => Some(manifest),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    let slot = previous
        .as_ref()
        .map_or(PackageSlot::A, |old| old.slot.other());
    let startup_restart_requested = previous.is_some_and(|old| {
        old.version == version && old.signature == signature && old.startup_restart_requested
    });
    std::fs::create_dir_all(dir.as_std_path())?;
    // Avoid an extra, randomly named installer-sized file on abrupt exit.
    // Never truncate an existing path, which could also be a hard link.
    let package = slot.path(dir);
    remove_if_present(&package)?;
    {
        let mut file = std::fs::File::create_new(&package)?;
        #[cfg(test)]
        tests::recovery::interrupt(dir, tests::recovery::Step::WritePackage)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(test)]
    tests::recovery::interrupt(dir, tests::recovery::Step::BeforeManifest)?;
    write_manifest(
        dir,
        &PendingUpdateManifest {
            version: version.to_string(),
            signature: signature.to_string(),
            slot,
            startup_restart_requested,
        },
    )?;
    #[cfg(test)]
    tests::recovery::interrupt(dir, tests::recovery::Step::AfterManifest)?;
    slot.other().reclaim(dir);
    Ok(package)
}

fn write_manifest(dir: &Utf8Path, value: &PendingUpdateManifest) -> std::io::Result<()> {
    let manifest = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    // All writers own the same package lock. Reclaim only its unpublished
    // candidate after a crash. persist() returns the file for cleanup on error.
    remove_if_present(&dir.join(STAGED_MANIFEST))?;
    let mut file = tempfile::Builder::new()
        .prefix(STAGED_MANIFEST)
        .rand_bytes(0)
        .tempfile_in(dir)?;
    file.write_all(&manifest)?;
    file.as_file().sync_all()?;
    file.persist(pending_manifest_path(dir))
        .map(|_| ())
        .map_err(|error| error.error)
}

fn read_manifest(dir: &Utf8Path) -> std::io::Result<PendingUpdateManifest> {
    let manifest = std::fs::read(pending_manifest_path(dir))?;
    serde_json::from_slice(&manifest)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

fn read_pending_update(dir: &Utf8Path) -> Option<PendingUpdate> {
    let manifest = read_manifest(dir).ok()?;
    semver::Version::parse(&manifest.version).ok()?;
    let package = manifest.slot.path(dir);
    std::fs::symlink_metadata(&package)
        .ok()?
        .is_file()
        .then_some(PendingUpdate {
            version: manifest.version,
            package,
            signature: manifest.signature,
            update: None,
        })
}

// The caller owns the nonblocking package lock. Unpublish before unlinking
// either package so a failed manifest removal still leaves a usable pair.
fn unpublish_pending_update(dir: &Utf8Path) -> Result<(), UpdaterError> {
    std::fs::remove_file(pending_manifest_path(dir)).map_err(UpdaterError::io(UpdatePhase::Install))
}

fn reclaim_packages(dir: &Utf8Path) {
    PackageSlot::A.reclaim(dir);
    PackageSlot::B.reclaim(dir);
}

fn clear_pending_update(dir: &Utf8Path) -> Result<(), UpdaterError> {
    unpublish_pending_update(dir)?;
    reclaim_packages(dir);
    Ok(())
}

impl PendingUpdate {
    pub(crate) fn info(&self, running_version: &str) -> UpdateInfoVm {
        let release = self.update.as_ref();
        UpdateInfoVm {
            version: self.version.clone(),
            current_version: running_version.to_owned(),
            notes: release.and_then(|update| update.body.clone()),
            pub_date: release.and_then(|update| update.date.map(|date| date.to_string())),
        }
    }

    fn current_manifest(
        &self,
    ) -> Result<(std::fs::File, &Utf8Path, PendingUpdateManifest), UpdaterError> {
        let dir = self.package.parent().ok_or(UpdaterError::StalePackage)?;
        let commit = try_pending_commit(dir).map_err(UpdaterError::io(UpdatePhase::Install))?;
        let current = read_manifest(dir).map_err(|_| UpdaterError::StalePackage)?;
        if current.version != self.version
            || current.signature != self.signature
            || current.slot.path(dir) != self.package
            || !std::fs::symlink_metadata(&self.package).is_ok_and(|meta| meta.is_file())
        {
            return Err(UpdaterError::StalePackage);
        }
        Ok((commit, dir, current))
    }

    fn clear_current(&self, deadline: Option<tokio::time::Instant>) -> Result<(), UpdaterError> {
        let (_commit, dir, _) = self.current_manifest()?;
        if deadline.is_some_and(|at| tokio::time::Instant::now() >= at) {
            return Err(UpdaterError::InstallationDeferred);
        }
        clear_pending_update(dir)
    }

    fn discard_for<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        request: UpdatePreparation,
    ) -> Result<(), UpdaterError> {
        match request {
            UpdatePreparation::Exit(deadline) => self.clear_current(Some(deadline)),
            UpdatePreparation::Startup(revision) => {
                // Use the same lock order as Ready publication. Only the
                // manifest unlink needs to exclude admission of a new download.
                let (_commit, dir, _) = self.current_manifest()?;
                if app
                    .state::<DesktopState>()
                    .unpublish_startup_update(revision, || unpublish_pending_update(dir))?
                {
                    reclaim_packages(dir);
                }
                Ok(())
            }
        }
    }
}

fn read_verified_package(
    package: &Utf8Path,
    signature: &str,
    public_key: &str,
    phase: UpdatePhase,
) -> Result<Vec<u8>, UpdaterError> {
    let bytes = std::fs::read(package).map_err(UpdaterError::io(phase))?;
    verify_package_signature(&bytes, signature, public_key)?;
    Ok(bytes)
}

fn verify_package_signature(
    bytes: &[u8],
    signature: &str,
    public_key: &str,
) -> Result<(), UpdaterError> {
    let decode = |value: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(value)
            .ok()
            .and_then(|decoded| String::from_utf8(decoded).ok())
            .ok_or(UpdaterError::InvalidSignature)
    };
    let public_key = minisign_verify::PublicKey::decode(&decode(public_key)?)
        .map_err(|_| UpdaterError::InvalidSignature)?;
    let signature = minisign_verify::Signature::decode(&decode(signature)?)
        .map_err(|_| UpdaterError::InvalidSignature)?;
    public_key
        .verify(bytes, &signature, true)
        .map_err(|_| UpdaterError::InvalidSignature)
}

fn is_newer_version(candidate: &str, running: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(running),
    ) {
        (Ok(candidate), Ok(running)) => candidate > running,
        _ => false,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum UpdatePreparation {
    Startup(u64),
    Exit(tokio::time::Instant),
}

impl UpdatePreparation {
    fn expired(self) -> bool {
        matches!(self, Self::Exit(deadline) if tokio::time::Instant::now() >= deadline)
    }
}

/// The exit owner may drop a late result. Until it consumes this value the
/// verified package remains staged and the installer has no side effects.
pub(crate) struct PreparedUpdate {
    request: UpdatePreparation,
    pending: PendingUpdate,
    install: Box<dyn FnOnce() -> Result<(), UpdaterError> + Send>,
}

pub(crate) async fn prepare_pending_update<R: Runtime>(
    app: &AppHandle<R>,
    mut pending: PendingUpdate,
    request: UpdatePreparation,
) -> Result<PreparedUpdate, UpdaterError> {
    // The staged package survives a deferred installation. Startup does not
    // share the shutdown deadline.
    let deferred = || request.expired();
    if deferred() {
        return Err(UpdaterError::InstallationDeferred);
    }
    let running_version = app.package_info().version.to_string();
    if !is_newer_version(&pending.version, &running_version) {
        pending.discard_for(app, request)?;
        return Err(UpdaterError::StalePackage);
    }
    // File I/O and signature verification can outlive the cleanup future.
    // The blocking worker cannot remove the package or start an installation.
    let package = pending.package.clone();
    let signature = pending.signature.clone();
    let public_key = updater_channel(app).updater_public_key;
    let verification = tokio::task::spawn_blocking(move || {
        read_verified_package(&package, &signature, public_key, UpdatePhase::Install)
    })
    .await
    .map_err(|error| UpdaterError::Io {
        phase: UpdatePhase::Install,
        source: std::io::Error::other(error),
    })?;
    if deferred() {
        return Err(UpdaterError::InstallationDeferred);
    }
    let bytes = verification.inspect_err(|error| {
        if matches!(error, UpdaterError::InvalidSignature)
            && let Err(err) = pending.discard_for(app, request)
        {
            warn!(
                code = err.code(),
                "obsolete pending package cleanup deferred"
            );
        }
    })?;
    let update = match pending.update.clone() {
        Some(update) => update,
        None => match check_remote_update(app).await? {
            _ if deferred() => return Err(UpdaterError::InstallationDeferred),
            Some(update)
                if update.version == pending.version && update.signature == pending.signature =>
            {
                pending.update = Some(update.clone());
                update
            }
            // A different remote release cannot authorize this package or
            // displace it on disk before the replacement has committed.
            Some(_) => return Err(UpdaterError::StalePackage),
            None => {
                pending.discard_for(app, request)?;
                return Err(UpdaterError::StalePackage);
            }
        },
    };
    if deferred() {
        tracing::warn!("pending installation deferred until startup");
        return Err(UpdaterError::InstallationDeferred);
    }
    Ok(PreparedUpdate {
        request,
        pending,
        install: Box::new(move || {
            update
                .install(bytes)
                .map_err(UpdaterError::plugin(UpdatePhase::Install))
        }),
    })
}

pub(crate) fn install_prepared_update(prepared: PreparedUpdate) -> Result<(), UpdaterError> {
    if prepared.request.expired() {
        return Err(UpdaterError::InstallationDeferred);
    }
    // Windows can exit inside install(), including when the installer never
    // starts. Keep the verified bytes until success is known, but never let a
    // failed handoff initiate an automatic restart loop on the next launch.
    // Keep exclusive ownership through the side effect. A second exit
    // owner must fail immediately, even after the restart flag was set.
    let (_commit, dir, mut manifest) = prepared.pending.current_manifest()?;
    if !manifest.startup_restart_requested {
        manifest.startup_restart_requested = true;
        write_manifest(dir, &manifest).map_err(UpdaterError::io(UpdatePhase::Install))?;
    }
    if prepared.request.expired() {
        return Err(UpdaterError::InstallationDeferred);
    }
    (prepared.install)()?;
    // On Windows a successful upgrade is detected by version on the next startup.
    if let Err(error) = clear_pending_update(dir) {
        warn!(code = error.code(), "installed package cleanup deferred");
    }
    Ok(())
}

/// Retry a package left by a crash or deferred during orderly shutdown.
pub fn retry_pending_startup_install(app: &AppHandle) {
    let Ok(status) = app.state::<DesktopState>().update_snapshot() else {
        warn!("update status unavailable at startup");
        return;
    };
    let request = UpdatePreparation::Startup(status.revision);
    let Some(pending) = read_pending_update(&pending_update_dir()) else {
        return;
    };
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = finish_startup_retry(
            &handle,
            prepare_pending_update(&handle, pending, request),
            || request_install_restart(&handle),
        )
        .await
        {
            warn!(code = error.code(), detail = %error_chain(&error), "pending update was not installed");
        }
    });
}

async fn finish_startup_retry<R: Runtime>(
    app: &AppHandle<R>,
    prepare: impl std::future::Future<Output = Result<PreparedUpdate, UpdaterError>>,
    request_exit: impl FnOnce(),
) -> Result<(), UpdaterError> {
    // Keep only the resolved release. Never retain an installer or a whole
    // package if saving work is cancelled. Cleanup verifies the bytes again.
    let PreparedUpdate {
        pending, request, ..
    } = prepare.await?;
    let UpdatePreparation::Startup(revision) = request else {
        return Err(UpdaterError::ContextUnavailable);
    };
    let (ready, restart) = {
        let (_commit, dir, mut manifest) = pending.current_manifest()?;
        let Some(ready) = app
            .state::<DesktopState>()
            .commit_pending_update(
                pending.clone(),
                &app.package_info().version.to_string(),
                PendingUpdateSource::Startup(revision),
            )
            .map_err(|_| UpdaterError::ContextUnavailable)?
        else {
            return Ok(());
        };
        manifest.slot.other().reclaim(dir);
        // The successor still installs on a later normal exit. It must not
        // reissue an automatic restart when the previous cleanup was deferred.
        let restart = if manifest.startup_restart_requested {
            Ok(false)
        } else {
            manifest.startup_restart_requested = true;
            write_manifest(dir, &manifest).map(|()| true)
        };
        (ready, restart)
    };
    // The package is already committed even if recording the auto-restart
    // failed. Publish it on every restoration, outside both locks.
    let _ = app.emit(UPDATE_STATUS_EVENT, ready.as_ref());
    if restart.map_err(UpdaterError::io(UpdatePhase::Install))? {
        request_exit();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    pub(super) mod recovery;

    #[test]
    fn workspace_bootstrap_only_inherits_a_persisted_release_while_idle() {
        crate::state::tests::with_isolated_home(|_| {
            let (app, _root) = mock_app("https://unused.invalid".into());
            let state = app.state::<DesktopState>();
            let running = app.package_info().version.to_string();
            state
                .persist_available_update(Some(UpdateInfoVm {
                    current_version: running.clone(),
                    ..known_update()
                }))
                .unwrap();
            // A workspace request can capture its context before the latest check finishes.
            let workspace = state.context().unwrap().app();
            let snapshot = || {
                crate::view_models::bootstrap_vm(
                    &workspace,
                    vec![],
                    state.update_status().unwrap(),
                    &running,
                    false,
                )
                .update_status
            };
            assert!(snapshot().update.is_some());
            state
                .transition_update_status(|_| Some(checked_status(Ok(None), None, None, false)))
                .unwrap();
            let current = snapshot();
            assert_eq!(current.status, UpdateCheckStatus::NotAvailable);
            assert!(
                current.update.is_none(),
                "workspace restored a superseded version"
            );
            assert!(super::known_update(app.handle()).is_none());
        });
    }

    pub(super) struct TestUpdateDir(pub(super) camino::Utf8PathBuf);

    #[test]
    fn polling_during_a_manual_check_downloads_critical_update_once() {
        overlapping_critical_update(false, None);
    }

    #[test]
    fn polling_during_a_manual_check_stages_a_signed_critical_package() {
        overlapping_critical_update(true, None);
    }

    #[test]
    fn batch6_poll_redownloads_tampered_bytes_despite_matching_manifest() {
        overlapping_critical_update(true, Some(b"tampered"));
    }

    fn overlapping_critical_update(success: bool, existing: Option<&[u8]>) {
        crate::state::tests::with_isolated_home(|_| {
            tauri::async_runtime::block_on(async {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let origin = format!("http://{}", listener.local_addr().unwrap());
                let (app, _root) = mock_app(format!("{origin}/latest.json"));
                if let Some(bytes) = existing {
                    write_pending_update(
                        &app.state::<TestUpdateDir>().0,
                        "999.0.0",
                        FIXTURE_SIGNATURE,
                        bytes,
                    )
                    .unwrap();
                }
                let manifest = serde_json::json!({
                    "version": "999.0.0",
                    "url": format!("{origin}/package"),
                    "signature": FIXTURE_SIGNATURE,
                    "critical": true,
                })
                .to_string();
                let mut requests = Vec::new();
                let server = async {
                    loop {
                        let (mut stream, _) = listener.accept().await.unwrap();
                        let mut headers = BufReader::new(&mut stream).lines();
                        let path = headers.next_line().await.unwrap().unwrap();
                        while !headers.next_line().await.unwrap().unwrap().is_empty() {}
                        let (status, body) = if path.starts_with("GET /latest.json ") {
                            ("200 OK", manifest.as_bytes())
                        } else if success {
                            ("200 OK", FIXTURE_PACKAGE)
                        } else {
                            ("503 Service Unavailable", &[][..])
                        };
                        requests.push(path);
                        let reply = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        stream.write_all(reply.as_bytes()).await.unwrap();
                        stream.write_all(body).await.unwrap();
                    }
                };
                let check = super::check_update(app.handle(), false);
                tokio::pin!(check);
                tokio::select! {
                    biased;
                    _ = &mut check => panic!("manifest not served yet"),
                    _ = std::future::ready(()) => {}
                }
                let state = app.state::<DesktopState>();
                assert_eq!(
                    state.update_status().unwrap().status,
                    UpdateCheckStatus::Checking
                );
                let checks = async { tokio::join!(check, poll_update_once(app.handle(), true)) };
                let (manual, ()) = tokio::select! {
                    biased;
                    result = checks => result,
                    () = server => unreachable!(),
                };
                assert_eq!(
                    requests,
                    ["GET /latest.json HTTP/1.1", "GET /package HTTP/1.1"]
                );
                let status = state.update_status().unwrap();
                assert_eq!(manual.status, UpdateCheckStatus::Available);
                assert!(manual.revision < status.revision);
                assert_eq!(status.update.unwrap().version, "999.0.0");
                assert!(super::begin_download(app.handle(), Some(manual.revision)).is_none());
                if success {
                    assert_eq!(status.status, UpdateCheckStatus::Ready);
                    let pending = state.take_pending_update().unwrap();
                    assert!(pending.package.starts_with(&app.state::<TestUpdateDir>().0));
                    assert_eq!(std::fs::read(pending.package).unwrap(), FIXTURE_PACKAGE);
                } else {
                    assert_eq!(status.status, UpdateCheckStatus::Available);
                    assert!(status.error.is_some());
                    assert!(!state.has_pending_update());
                }
            });
        });
    }

    #[test]
    fn failed_installer_preserves_the_package_without_automatic_restart_loop() {
        let root = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
        let mut prepared = staged_retry(&dir);
        prepared.install = Box::new(|| Err(UpdaterError::ContextUnavailable));
        assert!(matches!(
            super::install_prepared_update(prepared),
            Err(UpdaterError::ContextUnavailable)
        ));
        let pending = read_pending_update(&dir).expect("installer failure must be retryable");
        assert_eq!(std::fs::read(pending.package).unwrap(), FIXTURE_PACKAGE);
        assert!(
            super::read_manifest(&dir)
                .unwrap()
                .startup_restart_requested
        );
    }

    fn startup_request() -> UpdatePreparation {
        UpdatePreparation::Startup(super::initial_update_status(None).revision)
    }

    fn staged_retry(dir: &camino::Utf8Path) -> super::PreparedUpdate {
        write_pending_update(dir, "998.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
        super::PreparedUpdate {
            pending: read_pending_update(dir).unwrap(),
            request: startup_request(),
            install: Box::new(|| panic!("startup must defer installation")),
        }
    }

    #[tokio::test]
    async fn startup_recovery_publishes_the_staged_release_before_restart_and_blocks_redownload() {
        use tauri::Listener;
        let (app, root) = mock_app("https://unused.invalid".into());
        let state = app.state::<DesktopState>();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = events.clone();
        app.listen(super::UPDATE_STATUS_EVENT, move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str::<serde_json::Value>(event.payload()).unwrap());
        });
        let prepared = staged_retry(&dir);
        super::finish_startup_retry(app.handle(), async { Ok(prepared) }, || {
            let status = state.update_status().unwrap();
            assert_eq!(status.status, UpdateCheckStatus::Ready);
            assert_eq!(status.update.as_ref().unwrap().version, "998.0.0");
            assert_eq!(
                *events.lock().unwrap(),
                [serde_json::to_value(status).unwrap()]
            );
        })
        .await
        .unwrap();
        assert!(super::begin_download(app.handle(), None).is_none());
        assert!(
            super::begin_download(app.handle(), Some(state.update_status().unwrap().revision))
                .is_none()
        );
        assert_eq!(state.take_pending_update().unwrap().version, "998.0.0");
    }

    #[tokio::test]
    async fn startup_recovery_cannot_claim_a_package_during_a_new_download() {
        let (app, root) = mock_app("https://unused.invalid".into());
        let state = app.state::<DesktopState>();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
        let prepared = staged_retry(&dir);
        super::begin_download(app.handle(), None).unwrap();
        super::finish_startup_retry(app.handle(), async { Ok(prepared) }, || {
            panic!("unexpected restart")
        })
        .await
        .unwrap();
        assert!(!state.has_pending_update());
        assert_eq!(
            state.update_status().unwrap().status,
            UpdateCheckStatus::Downloading
        );
        assert!(
            !super::read_manifest(&dir)
                .unwrap()
                .startup_restart_requested
        );
    }

    #[test]
    fn download_publishes_ready_only_for_the_active_download() {
        crate::state::tests::with_isolated_home(|_| {
            let (app, root) = mock_app("https://unused.invalid".into());
            let state = app.state::<DesktopState>();
            let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
            let pending = staged_retry(&dir).pending;
            assert!(!super::finish_download(app.handle(), Ok(pending.clone())));
            assert!(!state.has_pending_update());
            super::begin_download(app.handle(), None).unwrap();
            assert!(super::finish_download(app.handle(), Ok(pending.clone())));
            assert!(!super::finish_download(app.handle(), Ok(pending)));
            let status = state.update_status().unwrap();
            assert_eq!(status.status, UpdateCheckStatus::Ready);
            assert!(!status.background);
            assert_eq!(status.update.unwrap().version, "998.0.0");
            assert_eq!(state.take_pending_update().unwrap().version, "998.0.0");
        });
    }

    #[test]
    fn startup_recovery_wins_over_a_late_remote_check() {
        crate::state::tests::with_isolated_home(|_| {
            tauri::async_runtime::block_on(async {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let origin = format!("http://{}", listener.local_addr().unwrap());
                let (app, root) = mock_app(format!("{origin}/latest.json"));
                let state = app.state::<DesktopState>();
                let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
                let prepared = staged_retry(&dir);
                let check = super::check_update(app.handle(), false);
                tokio::pin!(check);
                tokio::select! {
                    biased;
                    _ = &mut check => panic!("manifest not served yet"),
                    _ = std::future::ready(()) => {}
                }
                assert_eq!(
                    state.update_status().unwrap().status,
                    UpdateCheckStatus::Checking
                );
                super::finish_startup_retry(app.handle(), async { Ok(prepared) }, || {})
                    .await
                    .unwrap();
                let response = serde_json::json!({
                    "version": "999.0.0",
                    "url": format!("{origin}/package"),
                    "signature": "new-signature",
                })
                .to_string();
                let mut requests = 0;
                let checked = tokio::select! {
                    status = check => status,
                    () = serve_manifest(listener, response, &mut requests) => unreachable!(),
                };
                assert_eq!(requests, 1);
                for status in [checked, state.update_status().unwrap()] {
                    assert_eq!(status.status, UpdateCheckStatus::Ready);
                    assert_eq!(status.update.unwrap().version, "998.0.0");
                }
                assert!(
                    state
                        .context()
                        .unwrap()
                        .config
                        .desktop_available_update
                        .is_none()
                );
                assert_eq!(state.take_pending_update().unwrap().version, "998.0.0");
            })
        });
    }

    #[tokio::test]
    async fn lifecycle_tests_startup_retry_never_installs_before_exit_decision() {
        let (app, root) = mock_app("https://unused.invalid".into());
        let state = app.state::<DesktopState>();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
        let package =
            write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
        let pending = read_pending_update(&dir).unwrap();
        let installed = Arc::new(AtomicUsize::new(0));
        let calls = installed.clone();
        let requested = AtomicUsize::new(0);
        let (ready, check) = tokio::sync::oneshot::channel();
        let retry =
            super::finish_startup_retry(app.handle(), async { check.await.unwrap() }, || {
                assert!(state.has_pending_update());
                requested.fetch_add(1, Ordering::SeqCst);
            });
        tokio::pin!(retry);
        tokio::select! {
            biased;
            _ = &mut retry => panic!("installation decision before verification"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(requested.load(Ordering::SeqCst), 0);
        ready
            .send(Ok(super::PreparedUpdate {
                request: startup_request(),
                pending,
                install: Box::new(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            }))
            .ok()
            .unwrap();
        retry.await.unwrap();
        assert_eq!(
            installed.load(Ordering::SeqCst),
            0,
            "startup installed while application is still active"
        );
        assert_eq!(requested.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&package).unwrap(), FIXTURE_PACKAGE);
        assert_eq!(state.take_pending_update().unwrap().package, package);
        assert!(state.take_pending_update().is_none());
    }
    #[test]
    fn lifecycle_tests_staging_lock_preserves_verified_package_and_restart_intent() {
        let root = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staging").join("package"))
            .unwrap();
        let path =
            write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
        let pending = read_pending_update(&dir).unwrap();
        {
            let (_lock, _, mut manifest) = pending.current_manifest().unwrap();
            manifest.startup_restart_requested = true;
            super::write_manifest(&dir, &manifest).unwrap();
            assert!(write_pending_update(&dir, "1000.0.0", "new", b"new").is_err());
            assert!(pending.clear_current(None).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), FIXTURE_PACKAGE);
        }
        write_pending_update(&dir, "999.0.0", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
        assert!(
            super::read_manifest(&dir)
                .unwrap()
                .startup_restart_requested
        );
        let replacement = write_pending_update(&dir, "999.0.0", "different", b"new").unwrap();
        assert!(
            !super::read_manifest(&dir)
                .unwrap()
                .startup_restart_requested
        );
        assert!(pending.clear_current(None).is_err());
        assert_eq!(read_pending_update(&dir).unwrap().package, replacement);
        // The same physical slot was reused for a different signature.
        assert_eq!(replacement, path);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[tokio::test(start_paused = true)]
    async fn lifecycle_tests_startup_retry_does_not_restart_forever_after_an_unconfirmed_exit() {
        let root = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
        let requests = AtomicUsize::new(0);
        for (i, version) in ["998.0.0", "999.0.0"].into_iter().enumerate() {
            let package =
                write_pending_update(&dir, version, FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
            for _ in 0..2 {
                let (app, _home) = mock_app("https://unused.invalid".into());
                let state = app.state::<DesktopState>();
                let pending = read_pending_update(&dir).unwrap();
                super::finish_startup_retry(
                    app.handle(),
                    async {
                        Ok(super::PreparedUpdate {
                            request: startup_request(),
                            pending,
                            install: Box::new(|| panic!("startup cannot install")),
                        })
                    },
                    || {
                        requests.fetch_add(1, Ordering::SeqCst);
                    },
                )
                .await
                .unwrap();
                // The exit owner consumes the in-memory slot, but an unconfirmed
                // cleanup leaves the package on disk for the successor.
                let ready = state.update_status().unwrap();
                assert_eq!(ready.status, UpdateCheckStatus::Ready);
                assert_eq!(ready.update.unwrap().version, version);
                assert_eq!(state.take_pending_update().unwrap().package, package);
                assert_eq!(std::fs::read(&package).unwrap(), FIXTURE_PACKAGE);
                assert_eq!(requests.load(Ordering::SeqCst), i + 1, "restart loop");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn lifecycle_tests_startup_retry_drops_replaced_and_duplicate_candidates() {
        let (app, root) = mock_app("https://unused.invalid".into());
        let state = app.state::<DesktopState>();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("staged")).unwrap();
        let prepare = |version| {
            write_pending_update(&dir, version, FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
            super::PreparedUpdate {
                request: startup_request(),
                pending: read_pending_update(&dir).unwrap(),
                install: Box::new(|| panic!("startup must never launch the installer")),
            }
        };
        let old = prepare("998.0.0");
        let current = prepare("999.0.0");
        let unexpected = || -> () { panic!("must not request exit") };
        let result = super::finish_startup_retry(app.handle(), async { Ok(old) }, unexpected).await;
        assert!(matches!(result, Err(UpdaterError::StalePackage)));
        assert!(!state.has_pending_update());
        state
            .commit_pending_update(
                current.pending.clone(),
                "0.1.0",
                super::PendingUpdateSource::Startup(state.update_status().unwrap().revision),
            )
            .unwrap()
            .unwrap();
        super::finish_startup_retry(app.handle(), async { Ok(current) }, unexpected)
            .await
            .unwrap();
        assert_eq!(state.take_pending_update().unwrap().version, "999.0.0");
        assert_eq!(read_pending_update(&dir).unwrap().version, "999.0.0");
        let result = super::finish_startup_retry(
            app.handle(),
            async { Err(UpdaterError::InvalidSignature) },
            unexpected,
        )
        .await;
        assert!(matches!(result, Err(UpdaterError::InvalidSignature)));
        assert!(!state.has_pending_update());
    }

    #[tokio::test(start_paused = true)]
    async fn lifecycle_tests_deferred_installer_never_opens_package() {
        use super::{PendingUpdate, prepare_pending_update};
        use camino::Utf8PathBuf;
        let temp = tempfile::tempdir().unwrap();
        let pending = PendingUpdate {
            version: "999.0.0".into(),
            package: Utf8PathBuf::from_path_buf(temp.path().join("absent.pkg")).unwrap(),
            signature: String::new(),
            update: None,
        };
        let app = tauri::test::mock_app();
        let result = prepare_pending_update(
            app.handle(),
            pending,
            UpdatePreparation::Exit(tokio::time::Instant::now()),
        )
        .await;
        assert!(matches!(result, Err(UpdaterError::InstallationDeferred)));
    }

    #[tokio::test(start_paused = true)]
    async fn lifecycle_tests_prepared_install_waits_for_the_exit_owner_and_keeps_late_packages() {
        use super::{PreparedUpdate, install_prepared_update};

        let root = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("app-update")).unwrap();
        let package =
            write_pending_update(&dir, "0.17.4", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let prepared = |request| {
            let calls = Arc::clone(&calls);
            PreparedUpdate {
                request,
                pending: read_pending_update(&dir).unwrap(),
                install: Box::new(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            }
        };
        let remaining = Duration::from_secs(1);
        let deadline = tokio::time::Instant::now() + remaining;
        drop(prepared(UpdatePreparation::Exit(deadline)));
        let delayed = prepared(UpdatePreparation::Exit(deadline));
        tokio::time::advance(remaining).await;
        assert!(matches!(
            install_prepared_update(delayed),
            Err(UpdaterError::InstallationDeferred)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(read_pending_update(&dir).unwrap().package, package);
        assert_eq!(std::fs::read(&package).unwrap(), FIXTURE_PACKAGE);
        install_prepared_update(prepared(startup_request())).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(read_pending_update(&dir).is_none());
    }

    use super::{
        DownloadProgress, PROGRESS_EMIT_INTERVAL, UpdateCheckStatus, UpdateInfoVm, UpdatePhase,
        UpdatePreparation, UpdaterError, checked_status, is_newer_version,
        localized_default_updater_endpoint, poll_update_once, read_pending_update,
        updater_endpoint_strings, updater_settings, validate_updater_url, verify_package_signature,
        write_pending_update,
    };
    use crate::state::{DesktopContext, DesktopState};
    use gold_band::config::DesktopLanguage;
    use gold_band::config::RuntimeConfig;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};
    use tauri::Manager;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    // Throwaway key pair generated with `tauri signer generate`; the private key was discarded.
    const FIXTURE_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEFGMDM3ODNCRDA2ODY2RUQKUldUdFptalFPM2dEcjdJc1BheDZUVHR4MHIraXU1ZTBEZTdmM0hPNXhnM2UxV0xyYS9SQ01qR2IK";
    const FIXTURE_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUdFptalFPM2dEcnlucFM4K093VUQ2aHo4ZVpCUHJXL0hpWTg2YnpxR2xueVozUi92eWoxcFpuN1RwRVNNUSt6Qit4M1N3Q2hYWU05M3BsaW9iWWNsUmdmNFF1djRyQmdVPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzkwNzA1ODk1CWZpbGU6cGtnLmJpbgpIaThjR3ByTDFSMjVYOVNJY0NNRURCWmYwVFZTWDhxU3RlSkxIdC9tZGZCWjQ1VTAvLzdERFp0aTVvajdDcG1xaHFIK0xvSlJMa2Vxa2tvbk9tdmpBUT09Cg==";
    const FIXTURE_PACKAGE: &[u8] = b"gold-band pending update fixture";

    fn mock_app(endpoint: String) -> (tauri::App<tauri::test::MockRuntime>, tempfile::TempDir) {
        mock_app_with_key(endpoint, FIXTURE_PUBLIC_KEY)
    }

    fn mock_app_with_key(
        endpoint: String,
        public_key: &'static str,
    ) -> (tauri::App<tauri::test::MockRuntime>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let fixture = url::Url::parse(&endpoint).unwrap();
        let local_http = fixture.scheme() == "http" && fixture.host_str() == Some("127.0.0.1");
        let repo_root = camino::Utf8PathBuf::from_path_buf(root.path().to_path_buf()).unwrap();
        let mut config = RuntimeConfig::default();
        config.desktop_updater_url_override = Some(endpoint);
        let context = DesktopContext {
            repo_root,
            config,
            recent_workspaces: Vec::new(),
            needs_workspace: false,
            connection_mcp_endpoint: None,
        };
        let mut tauri_context = tauri::test::mock_context(tauri::test::noop_assets());
        tauri_context.config_mut().plugins.0.insert(
            "updater".to_string(),
            serde_json::json!({
                "pubkey": crate::channel::current_channel_config().updater_public_key,
                "endpoints": [],
                "dangerousInsecureTransportProtocol": local_http,
                "windows": null,
            }),
        );
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(tauri_context)
            .unwrap();
        if local_http {
            app.manage(crate::channel::DesktopChannelConfig {
                allow_http_updater: true,
                updater_public_key: public_key,
                ..crate::channel::current_channel_config()
            });
        }
        app.manage(TestUpdateDir(context.repo_root.join("staged")));
        app.manage(DesktopState::new(context));
        (app, root)
    }

    async fn serve_manifest(listener: TcpListener, response: String, requests: &mut usize) {
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = BufReader::new(&mut stream).lines();
            let first = headers.next_line().await.unwrap().unwrap();
            assert!(first.starts_with("GET /latest.json "), "{first}");
            while !headers.next_line().await.unwrap().unwrap().is_empty() {}
            *requests += 1;
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    }

    fn known_update() -> UpdateInfoVm {
        UpdateInfoVm {
            version: "99.0.0".to_string(),
            current_version: "0.17.2".to_string(),
            notes: Some("notes".to_string()),
            pub_date: None,
        }
    }

    #[test]
    fn accepts_https_updater_url() {
        validate_updater_url(
            "https://github.com/diodeme/Gold-Band/releases/latest/download/latest.json",
        )
        .unwrap();
    }

    #[test]
    fn rejects_invalid_updater_url() {
        assert!(validate_updater_url("not a url").is_err());
    }

    #[test]
    fn default_updater_endpoint_follows_the_saved_desktop_language() {
        let endpoint = "https://github.com/diodeme/Gold-Band/releases/latest/download/latest.json";
        for (language, locale) in [
            (DesktopLanguage::ZhCn, "zh-CN"),
            (DesktopLanguage::ZhTw, "zh-TW"),
            (DesktopLanguage::En, "en"),
            (DesktopLanguage::JaJp, "ja-JP"),
            (DesktopLanguage::KoKr, "ko-KR"),
            (DesktopLanguage::PtBr, "pt-BR"),
            (DesktopLanguage::Es, "es"),
        ] {
            assert_eq!(
                localized_default_updater_endpoint("default", endpoint, language),
                format!(
                    "https://github.com/diodeme/Gold-Band/releases/latest/download/latest.{locale}.json"
                )
            );
        }
    }

    #[test]
    fn wb_and_custom_updater_urls_remain_single_manifest_endpoints() {
        let wb_endpoint = "http://example.invalid/api/file/download/latest.json";
        assert_eq!(
            updater_endpoint_strings("wb", wb_endpoint, None, DesktopLanguage::ZhCn),
            vec![wb_endpoint.to_string()]
        );

        let custom_endpoint = "https://updates.example.com/latest.json";
        assert_eq!(
            updater_endpoint_strings(
                "default",
                "https://github.com/diodeme/Gold-Band/releases/latest/download/latest.json",
                Some(custom_endpoint),
                DesktopLanguage::JaJp,
            ),
            vec![custom_endpoint.to_string()]
        );
    }

    #[test]
    fn updater_settings_show_the_configured_manifest_for_every_language() {
        let configured = crate::channel::current_channel_config().updater_endpoint;
        for language in [
            DesktopLanguage::ZhCn,
            DesktopLanguage::ZhTw,
            DesktopLanguage::En,
            DesktopLanguage::JaJp,
            DesktopLanguage::KoKr,
            DesktopLanguage::PtBr,
            DesktopLanguage::Es,
        ] {
            let config = RuntimeConfig {
                desktop_language: language,
                ..RuntimeConfig::default()
            };
            let settings = updater_settings(&config);
            assert_eq!(settings.built_in_url, configured);
            assert_eq!(settings.effective_url, configured);
        }
    }

    #[test]
    fn default_updater_uses_legacy_manifest_only_as_locale_fallback() {
        let endpoint = "https://github.com/diodeme/Gold-Band/releases/latest/download/latest.json";
        assert_eq!(
            updater_endpoint_strings("default", endpoint, None, DesktopLanguage::Es),
            vec![
                "https://github.com/diodeme/Gold-Band/releases/latest/download/latest.es.json"
                    .to_string(),
                endpoint.to_string(),
            ]
        );
    }

    #[test]
    fn failed_check_keeps_the_known_release_and_reports_the_cause() {
        let error = UpdaterError::Plugin {
            phase: UpdatePhase::Check,
            source: tauri_plugin_updater::Error::Network("connection refused".to_string()),
        };
        let status = checked_status(Err(error), Some(known_update()), None, true);

        assert_eq!(status.status, UpdateCheckStatus::Available);
        assert_eq!(status.update.unwrap().version, "99.0.0");
        let error = status.error.unwrap();
        assert_eq!(error.code, "updater.network");
        assert_eq!(error.params["phase"], "check");
        assert!(
            error.params["detail"]
                .as_str()
                .unwrap()
                .contains("connection refused")
        );
    }

    #[test]
    fn failed_check_without_a_known_release_is_an_error() {
        let status = checked_status(Err(UpdaterError::InvalidUrl), None, None, false);

        assert_eq!(status.status, UpdateCheckStatus::Error);
        assert_eq!(status.error.unwrap().code, "updater.invalid-url");
    }

    #[test]
    fn updater_errors_map_plugin_causes_to_stable_codes() {
        use tauri_plugin_updater::Error as PluginError;
        let code = |phase, source| UpdaterError::Plugin { phase, source }.code();

        assert_eq!(
            code(UpdatePhase::Download, PluginError::Network("503".into())),
            "updater.network"
        );
        assert_eq!(
            code(UpdatePhase::Check, PluginError::ReleaseNotFound),
            "updater.manifest-invalid"
        );
        assert_eq!(
            code(
                UpdatePhase::Download,
                PluginError::SignatureUtf8("sig".into())
            ),
            "updater.signature-invalid"
        );
        assert_eq!(
            code(UpdatePhase::Install, PluginError::EmptyEndpoints),
            "updater.install-failed"
        );
        assert_eq!(UpdaterError::StalePackage.code(), "updater.stale-package");
        assert_eq!(UpdaterError::InvalidSignature.params()["phase"], "install");
    }

    #[test]
    fn download_progress_emits_first_due_and_final_chunks_only() {
        let start = Instant::now();
        let mut progress = DownloadProgress::default();

        assert_eq!(
            progress.record(10, Some(100), start).unwrap().downloaded,
            10
        );
        assert!(
            progress
                .record(10, Some(100), start + Duration::from_millis(5))
                .is_none()
        );
        let due = progress
            .record(10, Some(100), start + PROGRESS_EMIT_INTERVAL)
            .unwrap();
        assert_eq!(due.downloaded, 30);
        let complete = progress
            .record(
                70,
                Some(100),
                start + PROGRESS_EMIT_INTERVAL + Duration::from_millis(1),
            )
            .unwrap();
        assert_eq!((complete.downloaded, complete.total), (100, Some(100)));
    }

    #[test]
    fn pending_package_signature_is_verified_against_the_channel_key() {
        verify_package_signature(FIXTURE_PACKAGE, FIXTURE_SIGNATURE, FIXTURE_PUBLIC_KEY).unwrap();

        let tampered =
            verify_package_signature(b"tampered package", FIXTURE_SIGNATURE, FIXTURE_PUBLIC_KEY);
        assert!(matches!(tampered, Err(UpdaterError::InvalidSignature)));
        let foreign_key = verify_package_signature(
            FIXTURE_PACKAGE,
            FIXTURE_SIGNATURE,
            crate::channel::current_channel_config().updater_public_key,
        );
        assert!(matches!(foreign_key, Err(UpdaterError::InvalidSignature)));
    }

    #[test]
    fn pending_package_must_be_newer_than_the_running_version() {
        assert!(is_newer_version("0.17.3", "0.17.2"));
        assert!(is_newer_version(
            "0.17.2-wb.202609301230+abc1234",
            "0.17.2-wb.202609301200+abc1234"
        ));
        assert!(!is_newer_version("0.17.2", "0.17.2"));
        assert!(!is_newer_version("0.17.1", "0.17.2"));
        assert!(!is_newer_version("not-a-version", "0.17.2"));
    }

    #[test]
    fn pending_package_round_trips_and_keeps_a_single_package() {
        let root = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().join("app-update")).unwrap();

        write_pending_update(&dir, "0.17.3", "old-signature", b"old").unwrap();
        let package =
            write_pending_update(&dir, "0.17.4", FIXTURE_SIGNATURE, FIXTURE_PACKAGE).unwrap();

        let pending = read_pending_update(&dir).unwrap();
        assert_eq!(pending.version, "0.17.4");
        assert_eq!(pending.package, package);
        assert_eq!(pending.signature, FIXTURE_SIGNATURE);
        assert!(pending.update.is_none());
        assert_eq!(
            std::fs::read(package.as_std_path()).unwrap(),
            FIXTURE_PACKAGE
        );
        assert_eq!(std::fs::read_dir(dir.as_std_path()).unwrap().count(), 2);
    }

    #[test]
    fn pending_package_without_a_committed_manifest_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(root.path().to_path_buf()).unwrap();
        std::fs::write(dir.join("update-0.17.3.pkg").as_std_path(), b"partial").unwrap();

        assert!(read_pending_update(&dir).is_none());
    }

    #[test]
    fn polling_reuses_one_manifest_check_for_silent_channel() {
        crate::state::tests::with_isolated_home(|paths| {
            assert!(paths.user_state_file().starts_with(&paths.repo_root));
            tauri::async_runtime::block_on(check_silent_channel());
            assert!(paths.user_state_file().is_file());
        });
    }

    async fn check_silent_channel() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let endpoint = format!("{origin}/latest.json");
        if !cfg!(debug_assertions) && !crate::channel::current_channel_config().allow_http_updater {
            assert!(matches!(
                validate_updater_url(&endpoint),
                Err(UpdaterError::InvalidUrl)
            ));
        }
        let response = serde_json::json!({
            "version": "999.0.0",
            "notes": "test",
            "pub_date": "2025-01-01T00:00:00Z",
            "url": format!("{origin}/package"),
            "signature": "test-signature",
            "critical": false,
        })
        .to_string();
        let (app, _root) = mock_app(endpoint);
        let mut requests = 0;
        // Dropping the server when polling finishes also handles preflight
        // rejection without waiting forever for a request that cannot arrive.
        tokio::select! {
            () = poll_update_once(app.handle(), true) => {}
            () = serve_manifest(listener, response, &mut requests) => unreachable!(),
        }
        assert_eq!(requests, 1);
        let status = app.state::<DesktopState>().update_status().unwrap();
        assert_eq!(status.status, UpdateCheckStatus::Available);
        assert!(status.error.is_none());
        assert_eq!(status.update.unwrap().version, "999.0.0");
    }
}
