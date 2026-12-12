//! Wire adapter for runtime-assets Skill. Directory identity and the physical library are
//! owned by SkillManager; the independent local-skills text bundle is not used here.

#[cfg(test)]
mod tests;

use super::{RuntimeAssetLease, WORK_EXPIRED};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gold_band::skill::{
    RUNTIME_SKILL_MAX_BUNDLE_BYTES, RUNTIME_SKILL_MAX_FILE_BYTES, RUNTIME_SKILL_MAX_FILES,
    RuntimeSkillBundle, RuntimeSkillFile, SkillManager,
};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{IgnoredAny, SeqAccess, Visitor},
};
use tauri::{AppHandle, Manager, Runtime};

use super::{
    ASSET_TYPE_SKILL, completed_uninstall_report, emit_runtime_asset_installed,
    emit_runtime_asset_uninstalled, failed_install_report, home_app, report_install,
};
use crate::multica::client::{
    MulticaClient, RuntimeAssetPayload, RuntimeAssetSummary, RuntimeAssetsInstallReport,
    RuntimeAssetsReportResult, RuntimeAssetsRequest,
};
use crate::state::DesktopState;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ConflictStrategy {
    #[default]
    Skip,
    Overwrite,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyOnly {
    asset_key: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct WireSkillBundle {
    name: String,
    description: String,
    content: String,
    #[serde(default, deserialize_with = "bounded_files")]
    files: Vec<WireSkillFile>,
    #[serde(default, skip_serializing)]
    asset_key: Option<String>,
    #[serde(default, skip_serializing)]
    conflict_strategy: ConflictStrategy,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireSkillFile {
    path: String,
    #[serde(
        default,
        deserialize_with = "non_null_string",
        skip_serializing_if = "Option::is_none"
    )]
    content: Option<String>,
    #[serde(
        default,
        deserialize_with = "non_null_string",
        skip_serializing_if = "Option::is_none"
    )]
    content_base64: Option<String>,
}

fn non_null_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn bounded_files<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<WireSkillFile>, D::Error> {
    struct Files;
    impl<'de> Visitor<'de> for Files {
        type Value = Vec<WireSkillFile>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("runtime Skill attachments")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut files = Vec::new();
            // The root SKILL.md is also one file.
            while files.len() < RUNTIME_SKILL_MAX_FILES - 1 {
                match seq.next_element()? {
                    Some(file) => files.push(file),
                    None => return Ok(files),
                }
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom("too many runtime Skill files"));
            }
            Ok(files)
        }
    }
    d.deserialize_seq(Files)
}

fn account_bytes(total: &mut usize, bytes: usize) -> Result<()> {
    ensure!(
        bytes <= RUNTIME_SKILL_MAX_FILE_BYTES,
        "runtime Skill file exceeds limit"
    );
    ensure!(
        bytes <= RUNTIME_SKILL_MAX_BUNDLE_BYTES - *total,
        "runtime Skill bundle exceeds limit"
    );
    *total += bytes;
    Ok(())
}

impl WireSkillBundle {
    fn into_bundle(self) -> Result<RuntimeSkillBundle> {
        ensure!(
            !self.name.trim().is_empty()
                && !self.description.trim().is_empty()
                && !self.content.trim().is_empty(),
            "incomplete runtime Skill bundle"
        );
        let mut total = 0;
        account_bytes(&mut total, self.content.len())?;
        let mut files = Vec::with_capacity(self.files.len());
        for file in self.files {
            let bytes = match (file.content, file.content_base64) {
                (Some(text), None) => text.into_bytes(),
                (None, Some(encoded)) => {
                    let remaining =
                        RUNTIME_SKILL_MAX_FILE_BYTES.min(RUNTIME_SKILL_MAX_BUNDLE_BYTES - total);
                    // Reject before the codec allocates its output buffer. Recheck exact decoded
                    // bytes below since a padded block can represent one to three input bytes.
                    ensure!(
                        encoded.len() <= remaining.div_ceil(3) * 4,
                        "runtime Skill base64 exceeds limit"
                    );
                    STANDARD.decode(encoded)?
                }
                _ => anyhow::bail!(
                    "runtime Skill file needs exactly one of content / content_base64"
                ),
            };
            account_bytes(&mut total, bytes.len())?;
            files.push(RuntimeSkillFile {
                path: file.path,
                bytes,
            });
        }
        Ok(RuntimeSkillBundle {
            name: self.name,
            description: self.description,
            content: self.content,
            files,
        })
    }

    fn export(bundle: RuntimeSkillBundle) -> Result<Self> {
        ensure!(
            bundle.files.len() < RUNTIME_SKILL_MAX_FILES,
            "too many runtime Skill files"
        );
        let mut total = 0;
        account_bytes(&mut total, bundle.content.len())?;
        let mut files = Vec::with_capacity(bundle.files.len());
        for file in bundle.files {
            account_bytes(&mut total, file.bytes.len())?;
            let (content, content_base64) = match String::from_utf8(file.bytes) {
                Ok(text)
                    if !text
                        .bytes()
                        .any(|b| b.is_ascii_control() && !matches!(b, b'\t' | b'\r' | b'\n')) =>
                {
                    (Some(text), None)
                }
                Ok(binary) => (None, Some(STANDARD.encode(binary.as_bytes()))),
                Err(binary) => (None, Some(STANDARD.encode(binary.as_bytes()))),
            };
            files.push(WireSkillFile {
                path: file.path,
                content,
                content_base64,
            });
        }
        Ok(Self {
            name: bundle.name,
            description: bundle.description,
            content: bundle.content,
            files,
            asset_key: None,
            conflict_strategy: ConflictStrategy::Skip,
        })
    }
}

enum Order {
    Export(String),
    Install {
        key: String,
        bundle: RuntimeSkillBundle,
        overwrite: bool,
    },
    Uninstall(String),
}

fn classify(detail: RuntimeAssetsRequest) -> Result<Order> {
    let payload = detail
        .payload
        .ok_or_else(|| anyhow!("missing runtime Skill payload"))?;
    let raw = payload.get();
    let market = !detail.item_id.is_empty();
    let key_only = || -> Result<String> {
        let KeyOnly { asset_key } = serde_json::from_str(raw)
            .map_err(|_| anyhow!("expected runtime Skill payload containing only asset_key"))?;
        ensure!(
            !asset_key.trim().is_empty(),
            "missing runtime Skill asset_key"
        );
        Ok(asset_key)
    };
    match detail.action.as_str() {
        "uninstall" if !market => return Ok(Order::Uninstall(key_only()?)),
        "export" if !market => return Ok(Order::Export(key_only()?)),
        "install" => (),
        _ => anyhow::bail!("invalid runtime Skill action"),
    }
    if !market && let Ok(key) = key_only() {
        return Ok(Order::Export(key));
    }
    let mut wire: WireSkillBundle = serde_json::from_str(raw).map_err(|e| {
        anyhow!(
            "invalid runtime Skill bundle at {}:{}",
            e.line(),
            e.column()
        )
    })?;
    let key = if market {
        detail.slug
    } else {
        wire.asset_key.take()
    }
    .filter(|s| !s.trim().is_empty())
    .ok_or_else(|| anyhow!("missing runtime Skill target key"))?;
    let overwrite = matches!(wire.conflict_strategy, ConflictStrategy::Overwrite);
    Ok(Order::Install {
        key,
        bundle: wire.into_bundle()?,
        overwrite,
    })
}

pub(super) fn summaries(manager: &SkillManager) -> Result<Vec<RuntimeAssetSummary>, String> {
    Ok(manager
        .runtime_skill_list()
        .map_err(|e| format!("runtime Skill list failed: {e}"))?
        .into_iter()
        .map(|s| RuntimeAssetSummary {
            key: s.key,
            r#type: ASSET_TYPE_SKILL,
            name: s.name,
            description: s.description,
            is_builtin: false,
            updated_at: None,
        })
        .collect())
}

enum Change {
    Installed(String),
    Uninstalled(String),
}

fn install_result(
    key: String,
    display: &str,
    changed: bool,
) -> (RuntimeAssetsReportResult, Option<Change>) {
    // A skipped bundle need not have the same display name as the local entry.
    let display_name = changed.then(|| display.to_owned());
    let change = display_name.clone().map(Change::Installed);
    (
        RuntimeAssetsReportResult::SkillInstall {
            installed_key: key,
            installed_display_name: display_name,
            outcome: (!changed).then_some("reused-existing"),
        },
        change,
    )
}

/// Binding writers (including same-generation membership, 404 and auth invalidation)
/// serialize on WorkspaceSync. The returned guard pins all three facts through the rename.
fn write_authority<'a, R: Runtime>(
    app: &'a AppHandle<R>,
    claim: &super::RuntimeAssetBinding,
    until: std::time::Instant,
) -> Result<std::sync::MutexGuard<'a, u64>> {
    use crate::multica::{loop_::WorkspaceSync, state::SharedMulticaState};
    let stale = || anyhow!("runtime Skill claim no longer authorized");
    use std::sync::TryLockError;
    let sync = app.try_state::<WorkspaceSync>().ok_or_else(stale)?.inner();
    let try_authorize = || -> Result<Option<_>> {
        let binding = match sync.try_binding() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => return Err(stale()),
        };
        ensure!(*binding == claim.session, stale());
        let desktop = app.try_state::<DesktopState>().ok_or_else(stale)?;
        let Some(member) = desktop.try_multica_workspace_member(&claim.workspace_id)? else {
            return Ok(None);
        };
        ensure!(member, stale());
        let shared = app.try_state::<SharedMulticaState>().ok_or_else(stale)?;
        let state = match shared.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => return Err(stale()),
        };
        ensure!(
            !state.auth_invalidated
                && state.runtime_id(&claim.workspace_id) == Some(claim.runtime_id.as_str()),
            stale()
        );
        Ok(Some(binding))
    };
    // This runs on a blocking worker. Never wait for a competing lock while holding another.
    loop {
        ensure!(std::time::Instant::now() < until, WORK_EXPIRED);
        if let Some(binding) = try_authorize()? {
            return Ok(binding);
        }
        std::thread::sleep(
            until
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_millis(10)),
        );
    }
}

fn execute<G>(
    manager: &SkillManager,
    order: Order,
    until: std::time::Instant,
    authorize: impl Fn() -> Result<G>,
) -> Result<(RuntimeAssetsInstallReport, Option<Change>)> {
    ensure!(std::time::Instant::now() < until, WORK_EXPIRED);
    let (payload, result, change) = match order {
        Order::Export(key) => (
            Some(RuntimeAssetPayload::Skill(WireSkillBundle::export(
                manager.runtime_skill_export(&key)?,
            )?)),
            None,
            None,
        ),
        Order::Install {
            key,
            bundle,
            overwrite,
        } => {
            // The editor can change SKILL.md without updating the informational envelope name.
            let display = gold_band::frontmatter::parse_frontmatter_document(&bundle.content)?
                .fields
                .remove("name")
                .ok_or_else(|| anyhow!("missing SKILL.md frontmatter name"))?;
            let changed =
                manager.runtime_skill_install_before(&key, &bundle, overwrite, until, authorize)?;
            let (result, change) = install_result(key, display.trim(), changed);
            (None, Some(result), change)
        }
        Order::Uninstall(key) => {
            let changed = manager.runtime_skill_uninstall_before(&key, until, authorize)?;
            return Ok((
                completed_uninstall_report(&key),
                changed.then_some(Change::Uninstalled(key)),
            ));
        }
    };
    Ok((
        RuntimeAssetsInstallReport {
            status: "completed",
            payload,
            result,
            error: None,
        },
        change,
    ))
}

// Discovery can outlast the heartbeat interval. Coalesce a burst of remote writes to one
// current pass + one pending pass without blocking a result or building a queue of probes.
fn request_command_refresh<R: Runtime>(app: &AppHandle<R>) {
    use std::sync::OnceLock;
    use tokio::sync::mpsc;
    static REFRESH: OnceLock<mpsc::Sender<()>> = OnceLock::new();
    let tx = REFRESH.get_or_init(|| {
        let (tx, mut rx) = mpsc::channel(1);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            while rx.recv().await.is_some() {
                let app = app.clone();
                let result = tauri::async_runtime::spawn_blocking(move || -> Result<()> {
                    let state = app
                        .try_state::<DesktopState>()
                        .ok_or_else(|| anyhow!("app state unavailable"))?;
                    let current = state.context().and_then(|ctx| {
                        state.refresh_all_agent_command_catalogs_for_workspace(ctx.repo_root)
                    });
                    let active = state.refresh_agent_command_catalogs_for_active_workspaces();
                    current.and(active)
                })
                .await;
                if !matches!(result, Ok(Ok(()))) {
                    tracing::warn!(?result, "runtime Skill command catalog refresh failed");
                }
            }
        });
        tx
    });
    let _ = tx.try_send(()); // full = the next discovery pass is already scheduled
}

async fn run_mutation_before<T: Send + 'static>(
    until: std::time::Instant,
    mutate: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Instant;

    ensure!(Instant::now() < until, WORK_EXPIRED);
    // Exactly one party can take the queued job: the worker to execute it, or the timer to
    // expire it. Unlike JoinHandle::abort alone, this tells us whether failure is reportable.
    let taken = Arc::new(AtomicBool::new(false));
    let worker = Arc::clone(&taken);
    let mut job = tokio::task::spawn_blocking(move || {
        ensure!(
            Instant::now() < until && !worker.swap(true, Ordering::AcqRel),
            WORK_EXPIRED
        );
        mutate()
    });
    match tokio::time::timeout_at(until.into(), &mut job).await {
        Ok(result) => result?,
        Err(_) if !taken.swap(true, Ordering::AcqRel) => {
            job.abort(); // best effort queue cleanup; the worker gate forbids a late write
            Err(anyhow!(WORK_EXPIRED))
        }
        Err(_) => job.await?, // worker already started: report only the real transaction result
    }
}

pub(super) async fn handle<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    binding: &super::RuntimeAssetBinding,
    request_id: &str,
    detail: RuntimeAssetsRequest,
    lease: RuntimeAssetLease,
) {
    let work: Result<_> = async {
        let home = home_app(app).ok_or_else(|| anyhow!("app state unavailable"))?;
        let parse =
            async move { tauri::async_runtime::spawn_blocking(move || classify(detail)).await? };
        let parsed = lease
            .read(parse)
            .await
            .ok_or_else(|| anyhow!(WORK_EXPIRED))?;
        let order = parsed?;
        let read_only = matches!(&order, Order::Export(_));
        let worker_app = app.clone();
        let claim = binding.clone();
        let run = move || {
            execute(&home.skill_manager(), order, lease.work_until, || {
                write_authority(&worker_app, &claim, lease.work_until)
            })
        };
        if read_only {
            let read = async move { tokio::task::spawn_blocking(run).await? };
            lease
                .read(read)
                .await
                .ok_or_else(|| anyhow!(WORK_EXPIRED))?
        } else {
            run_mutation_before(lease.work_until, run).await
        }
    }
    .await;
    let report = match work {
        Ok((report, change)) => {
            if let Some(change) = change {
                match change {
                    Change::Installed(name) => {
                        emit_runtime_asset_installed(app, request_id, ASSET_TYPE_SKILL, &name)
                    }
                    Change::Uninstalled(key) => {
                        emit_runtime_asset_uninstalled(app, request_id, ASSET_TYPE_SKILL, &key)
                    }
                }
                request_command_refresh(app);
            }
            report
        }
        // Filesystem errors can quote an untrusted key/path. Keep diagnostics useful but bounded.
        Err(error) => failed_install_report(error.to_string().chars().take(1024).collect()),
    };
    lease
        .report(
            request_id,
            report_install(client, &binding.runtime_id, request_id, report),
        )
        .await;
}
