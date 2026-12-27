//! Explicit local delivery: review, save, defect confirmation, submission and manual check.
//!
//! Every write is a compare-and-set on the draft revision inside the core store, which
//! rechecks the claim through the injected `Gateway`. Nothing here carries authority.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gold_band::app::multica_task::{Gateway, Target};
use gold_band::multica_delivery::local::{
    DeliveryRecord, DeliveryStore, DraftConclusion, DraftInput, FileError, PendingScope,
    ReviewAttachment, StoreError, SubmissionAuthority,
};
use gold_band::multica_delivery::{
    BlockCategory, DefectSeverity, FieldValue, FoundStage, NewDefect, NodeRules,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use super::{Access, MulticaError, board::RemoteQueueLocator, bridge, pending, with_registration};
use crate::{
    commands::{CommandErrorVm, CommandResult},
    multica::{
        client::RUNTIME_TASK_DELIVERY_V1,
        state::{RuntimeRegistration, SharedMulticaState},
        task::pending::LocalDeliveryDraftVm,
    },
    state::DesktopState,
    view_models::ContentVm,
    view_models_conversation::MAX_ATTACHMENT_PER_FILE,
};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalDeliveryRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
}

/// One frozen file of a draft, as the caller's revision shows it.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalDeliveryFileRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub field: String,
}

/// The same frozen file, copied to a path the user chose in a save dialog.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExportLocalDeliveryFileRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub field: String,
    pub destination: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveLocalDeliveryRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub draft: DraftInputVm,
}

/// What the user chose. A frozen attachment is named by its stored reference.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DraftInputVm {
    conclusion: String,
    #[serde(default)]
    fields: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    bug_ids: Vec<String>,
    #[serde(default)]
    defects: Vec<DefectInput>,
    #[serde(default)]
    block_category: Option<String>,
    #[serde(default)]
    block_issue_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefectInput {
    title: String,
    severity: String,
    found_stage: String,
    /// The defect's own text; a blank one is stored as none.
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RecordLocalManualCheckRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub note: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalManualCheckVm {
    remote_task_id: String,
    revision: u64,
}

/// The registration, scope and task one command was issued for, pinned on the IPC thread.
struct Pinned<R: Runtime> {
    app: AppHandle<R>,
    shared: SharedMulticaState,
    registration: Arc<RuntimeRegistration>,
    scope: PendingScope,
    generation: u64,
    remote_task_id: String,
}

fn unavailable() -> CommandErrorVm {
    pending::ipc_error(MulticaError::NodeDeliveryUnavailable)
}

/// The generation and the registration this locator names.
fn pin<R: Runtime>(app: &AppHandle<R>, locator: &RemoteQueueLocator) -> CommandResult<Pinned<R>> {
    let shared = bridge::shared_multica_state(app).ok_or_else(unavailable)?;
    let (origin, registration) = with_registration(
        app,
        &shared,
        &locator.workspace_id,
        locator.binding_generation,
        Access::Required,
        |origin, registration, _| (origin, registration),
    )
    .map_err(pending::ipc_error)?;
    if locator.runtime_id != registration.runtime_id
        || locator.registration_id != registration.registration_id
    {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    Ok(Pinned {
        app: app.clone(),
        shared,
        registration,
        scope: PendingScope {
            origin,
            workspace_id: locator.workspace_id.clone(),
            runtime_id: locator.runtime_id.clone(),
        },
        generation: locator.binding_generation,
        remote_task_id: locator.remote_task_id.clone(),
    })
}

impl<R: Runtime> Pinned<R> {
    fn target(&self) -> Target {
        Target {
            scope: self.scope.clone(),
            generation: self.generation,
            remote_task_id: self.remote_task_id.clone(),
        }
    }

    /// The scope while the same registration is still current. Only non-blocking locks
    /// and in-memory reads, so it is safe before and after any wait.
    fn current(&self) -> impl FnMut() -> Option<PendingScope> {
        move || {
            with_registration(
                &self.app,
                &self.shared,
                &self.scope.workspace_id,
                self.generation,
                Access::Required,
                |origin, current, _| {
                    (origin == self.scope.origin && Arc::ptr_eq(&current, &self.registration))
                        .then(|| self.scope.clone())
                },
            )
            .ok()
            .flatten()
        }
    }

    /// A new turn keeps the previous result readable, not writable. Use the existing
    /// remote execution registration rather than treating the presence of a draft as idle.
    fn ensure_idle(&self) -> CommandResult<()> {
        pending::task_idle(&self.shared, &self.scope.workspace_id, &self.remote_task_id)
            .then_some(())
            .ok_or_else(pending::conflict)
    }

    /// The backend view the store compares the record against; None once the claim is lost.
    fn live(
        &self,
        gateway: &Arc<dyn Gateway>,
        record: &DeliveryRecord,
    ) -> impl FnMut() -> Option<SubmissionAuthority> {
        let mut current = self.current();
        let target = self.target();
        move || {
            current()?;
            self.ensure_idle().ok()?;
            gateway
                .live(&target, &record.task, record.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: record.task.clone(),
                    source: record.source.clone(),
                    output_schema: record.output_schema.clone(),
                    start_confirmed: true,
                })
        }
    }

    /// The draft row of this task, read through the current scope.
    fn load(&self, store: &DeliveryStore) -> CommandResult<DeliveryRecord> {
        store
            .load_scoped(self.current(), &self.remote_task_id)
            .map_err(pending::delivery_action_error)?
            .ok_or_else(pending::conflict)
    }

    /// The frozen file of one draft field at the revision the caller saw. Read-only:
    /// the task need not be idle and no live claim is consulted.
    fn open_file(
        &self,
        store: &DeliveryStore,
        revision: u64,
        field: &str,
    ) -> CommandResult<(File, ReviewAttachment)> {
        let record = self.load(store)?;
        if record.revision != revision {
            return Err(pending::conflict());
        }
        // Only a file the published draft names is opened; the caller never names a path.
        let attachment = record
            .attachments
            .iter()
            .find(|attachment| attachment.field == field)
            .cloned()
            .ok_or_else(pending::conflict)?;
        let file = store
            .open_attachment(&record.task.owner, &self.remote_task_id, revision, field)
            .map_err(frozen_file_error)?;
        Ok((file, attachment))
    }
}

/// A frozen copy that was recycled reads as stale as a replaced revision; every other
/// store error keeps its own code.
fn frozen_file_error(error: StoreError) -> CommandErrorVm {
    match error {
        StoreError::File(FileError::Io(std::io::ErrorKind::NotFound)) => pending::conflict(),
        error => pending::delivery_action_error(error),
    }
}

fn check_field(field: &str) -> CommandResult<()> {
    if field.trim().is_empty() {
        return Err(pending::invalid_request());
    }
    Ok(())
}

/// At most the conversation attachment budget, whatever the delivery limit allowed to
/// freeze; a larger file is reported by name and size, not read.
fn read_preview(file: &mut File, bytes: u64) -> CommandResult<Option<Vec<u8>>> {
    if bytes > MAX_ATTACHMENT_PER_FILE {
        return Ok(None);
    }
    let mut buffer = Vec::with_capacity(bytes as usize);
    file.take(MAX_ATTACHMENT_PER_FILE + 1)
        .read_to_end(&mut buffer)
        .map_err(|error| pending::delivery_action_error(error.into()))?;
    Ok((buffer.len() as u64 <= MAX_ATTACHMENT_PER_FILE).then_some(buffer))
}

/// The same projection as the conversation attachment viewer: an inline image becomes a
/// data URL, UTF-8 text without NUL is returned as is, and everything else (including a
/// file over the budget) is reported as binary.
fn frozen_file_vm(name: &str, size: u64, bytes: Option<&[u8]>) -> ContentVm {
    let mime_type = gold_band::provider::file_mime_type(Path::new(name));
    let (content, encoding) = match bytes {
        Some(bytes) if gold_band::provider::is_inline_image_mime_type(&mime_type) => (
            format!("data:{mime_type};base64,{}", STANDARD.encode(bytes)),
            "data-url",
        ),
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => (text.to_owned(), "text"),
            _ => (String::new(), "binary"),
        },
        None => (String::new(), "binary"),
    };
    ContentVm {
        title: name.to_owned(),
        kind: "remote-delivery-file".to_owned(),
        content,
        metadata: serde_json::json!({
            "mimeType": mime_type,
            "isImage": encoding == "data-url",
            "encoding": encoding,
            "size": size,
        }),
    }
}

/// Stream the frozen copy into a temporary file beside the destination, then move it into
/// place in one step: a failed export never leaves half a file at the chosen path.
fn export_frozen(file: &mut File, destination: &Path, bytes: u64) -> CommandResult<()> {
    gold_band::storage::atomic_write_file(destination, |output| {
        let copied = std::io::copy(file, output)?;
        if copied != bytes {
            return Err(StoreError::File(FileError::Changed));
        }
        Ok(())
    })
    .map_err(pending::delivery_action_error)
}

fn check_target(remote_task_id: &str, revision: u64) -> CommandResult<()> {
    if remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    Ok(())
}

/// A delivery-capable gateway that is ready for this task; `ready` is a local check.
fn ready_gateway<R: Runtime>(pinned: &Pinned<R>) -> CommandResult<Arc<dyn Gateway>> {
    let gateway = pinned
        .app
        .try_state::<Arc<dyn Gateway>>()
        .map(|state| state.inner().clone())
        .ok_or_else(unavailable)?;
    if !pinned.registration.has_capability(RUNTIME_TASK_DELIVERY_V1) {
        return Err(unavailable());
    }
    if !gateway.ready(&pinned.target()) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    pinned.ensure_idle()?;
    Ok(gateway)
}

/// The editor and both write paths must use the current claim's rules, never IPC values.
fn writable_rules(
    gateway: &Arc<dyn Gateway>,
    target: &Target,
    record: &DeliveryRecord,
) -> Option<NodeRules> {
    if !gateway.ready(target)
        || !gateway.live(target, &record.task, record.output_schema.as_deref())
    {
        return None;
    }
    gateway.node_rules(target)
}

/// The store opens on a blocking worker. A panicked worker surfaces as unavailable;
/// a row it left `sending` is recovered at the next start.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| unavailable())?
}

fn open_store<R: Runtime>(app: &AppHandle<R>) -> CommandResult<DeliveryStore> {
    let desktop = app.try_state::<DesktopState>().ok_or_else(unavailable)?;
    let paths = desktop.app().map_err(|_| unavailable())?.paths;
    DeliveryStore::open(&paths).map_err(pending::delivery_action_error)
}

fn non_nil_uuid(raw: &str) -> Option<Uuid> {
    Uuid::try_parse(raw).ok().filter(|id| !id.is_nil())
}

fn unique_ids(raw: Vec<String>) -> CommandResult<Vec<Uuid>> {
    let mut ids = Vec::new();
    for raw in raw {
        let id = non_nil_uuid(&raw).ok_or_else(pending::invalid_request)?;
        if ids.contains(&id) {
            return Err(pending::invalid_request());
        }
        ids.push(id);
    }
    Ok(ids)
}

/// Step 4 of a save: shape only. Content rules belong to the store.
fn parse_draft(input: DraftInputVm, node_rules: NodeRules) -> CommandResult<DraftInput> {
    let invalid = || pending::invalid_request();
    let DraftInputVm {
        conclusion,
        fields,
        reason,
        note,
        bug_ids,
        defects,
        block_category,
        block_issue_id,
    } = input;
    let fields = fields
        .into_iter()
        .map(|(key, value)| {
            Ok((
                key,
                match value {
                    serde_json::Value::Number(number) => FieldValue::Number(number),
                    serde_json::Value::String(text) => FieldValue::Text(text),
                    _ => return Err(invalid()),
                },
            ))
        })
        .collect::<CommandResult<BTreeMap<_, _>>>()?;
    let conclusion = match (conclusion.as_str(), block_category, block_issue_id) {
        ("pass", None, None) => DraftConclusion::Pass,
        ("fail", None, None) => DraftConclusion::Fail,
        ("blocked", Some(category), issue) => match (category.as_str(), issue) {
            ("upstream", None) => DraftConclusion::Blocked(BlockCategory::Upstream),
            ("other", None) => DraftConclusion::Blocked(BlockCategory::Other),
            ("issue", Some(raw)) => DraftConclusion::Blocked(BlockCategory::Issue(
                non_nil_uuid(&raw).ok_or_else(invalid)?,
            )),
            _ => return Err(invalid()),
        },
        _ => return Err(invalid()),
    };
    Ok(DraftInput {
        node_rules,
        conclusion,
        fields,
        reason,
        note,
        bug_ids: unique_ids(bug_ids)?,
        defects: defects
            .into_iter()
            .map(|defect| {
                Ok(NewDefect {
                    title: defect.title,
                    severity: match defect.severity.as_str() {
                        "blocker" => DefectSeverity::Blocker,
                        "critical" => DefectSeverity::Critical,
                        "major" => DefectSeverity::Major,
                        "minor" => DefectSeverity::Minor,
                        "trivial" => DefectSeverity::Trivial,
                        _ => return Err(invalid()),
                    },
                    found_stage: match defect.found_stage.as_str() {
                        "dev" => FoundStage::Dev,
                        "test" => FoundStage::Test,
                        "regression" => FoundStage::Regression,
                        "production" => FoundStage::Production,
                        _ => return Err(invalid()),
                    },
                    description: defect
                        .description
                        .filter(|description| !description.trim().is_empty()),
                })
            })
            .collect::<CommandResult<Vec<_>>>()?,
    })
}

#[derive(Serialize)]
pub(crate) struct LocalRunDeliveryVm {
    locator: RemoteQueueLocator,
    delivery: pending::DeliveryVm,
}

/// Resolve a run of a registered local project, then ask the live gateway for its
/// remote task. A display id alone never identifies a task or grants access.
#[tauri::command]
pub(crate) async fn get_local_delivery_state<R: Runtime>(
    app: AppHandle<R>,
    run: crate::view_models_conversation::ConversationRunLocatorVm,
) -> CommandResult<Option<LocalRunDeliveryVm>> {
    use crate::multica::transcript::safe_component;
    use gold_band::domain::{RunOutcome, RunStatus};
    use gold_band::runtime::RunState;
    if !safe_component(&run.task_id) || !safe_component(&run.run_id) {
        return Ok(None);
    }
    let Some(task_uuid) = run.task_uuid.filter(|id| !id.trim().is_empty()) else {
        return Ok(None);
    };
    let Some(gateway) = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|g| g.inner().clone())
    else {
        return Ok(None);
    };
    blocking(move || {
        let desktop = app.try_state::<DesktopState>().ok_or_else(unavailable)?;
        let Ok(local) = crate::commands::resolve_command_app(&desktop, Some(&run.project_id))
        else {
            return Ok(None);
        };
        if local.paths.project_id != run.project_id
            || local.paths.validate_project_manifest().is_err()
            || crate::conversation_workspace::validate_runtime_workspace_access(
                &run.project_id,
                local.paths.repo_root.as_str(),
            )
            .is_err()
        {
            return Ok(None);
        }
        let Ok(task) = local.task_show(&run.task_id) else {
            return Ok(None);
        };
        if task.id != run.task_id || task.uuid.as_ref() != Some(&task_uuid) {
            return Ok(None);
        }
        // Do not use run_status: this is a read, not a legacy state migration.
        let Ok(snapshot) = gold_band::storage::read_json::<RunState>(
            &local.paths.run_file(&run.task_id, &run.run_id),
        ) else {
            return Ok(None);
        };
        if snapshot.id != run.run_id
            || snapshot.task_id != run.task_id
            || snapshot.task_uuid != task.uuid
            || snapshot.execution.remote_managed != Some(true)
            || snapshot.status != RunStatus::Completed
            || snapshot.outcome != Some(RunOutcome::Success)
        {
            return Ok(None);
        }
        let Some(run_uuid) = snapshot.uuid else {
            return Ok(None);
        };
        let Some(target) = gateway.registered_task(&run.project_id, &task_uuid, &run_uuid) else {
            return Ok(None);
        };
        let shared = bridge::shared_multica_state(&app).ok_or_else(unavailable)?;
        let (origin, registration) = with_registration(
            &app,
            &shared,
            &target.scope.workspace_id,
            target.generation,
            Access::Required,
            |origin, registration, _| (origin, registration),
        )
        .map_err(pending::ipc_error)?;
        if target.scope.origin != origin
            || target.scope.runtime_id != registration.runtime_id
            || !registration.has_capability(RUNTIME_TASK_DELIVERY_V1)
            || !gateway.holds_claim(&target)
        {
            return Ok(None);
        }
        let locator = RemoteQueueLocator {
            workspace_id: target.scope.workspace_id.clone(),
            binding_generation: target.generation,
            runtime_id: target.scope.runtime_id.clone(),
            registration_id: registration.registration_id.clone(),
            remote_task_id: target.remote_task_id.clone(),
        };
        let pinned = Pinned {
            app: app.clone(),
            shared,
            registration,
            scope: target.scope.clone(),
            generation: target.generation,
            remote_task_id: target.remote_task_id.clone(),
        };
        let store = DeliveryStore::open(&local.paths).map_err(pending::delivery_action_error)?;
        let Some(state) = store
            .pending_run_state(pinned.current(), &target.remote_task_id)
            .map_err(pending::delivery_action_error)?
        else {
            return Ok(None);
        };
        let owner = &state.task.owner;
        if owner.project_id != run.project_id
            || owner.task_uuid != task_uuid
            || owner.run_uuid != run_uuid
            || state.source.locator.task_id != run.task_id
            || state.source.locator.run_id != run.run_id
            || !gateway.holds_claim(&target)
        {
            return Ok(None);
        }
        let resubmittable =
            state.resubmittable && gateway.ready(&target) && pinned.ensure_idle().is_ok();
        Ok(Some(LocalRunDeliveryVm {
            locator,
            delivery: pending::delivery_vm(&state, resubmittable),
        }))
    })
    .await
}

#[tauri::command]
pub(crate) async fn review_local_delivery<R: Runtime>(
    app: AppHandle<R>,
    request: LocalDeliveryRequest,
) -> CommandResult<LocalDeliveryDraftVm> {
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    blocking(move || {
        let store = open_store(&pinned.app)?;
        let record = pinned.load(&store)?;
        if record.revision != request.revision {
            return Err(pending::conflict());
        }
        // Read-only: the gateway only decides whether the draft can be written now.
        let target = pinned.target();
        Ok(pending::draft_vm(
            &record,
            ready_gateway(&pinned)
                .ok()
                .and_then(|gateway| writable_rules(&gateway, &target, &record)),
        )?)
    })
    .await
}

#[tauri::command]
pub(crate) async fn save_local_delivery<R: Runtime>(
    app: AppHandle<R>,
    request: SaveLocalDeliveryRequest,
) -> CommandResult<LocalDeliveryDraftVm> {
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    let gateway = ready_gateway(&pinned)?;
    blocking(move || {
        let store = open_store(&pinned.app)?;
        let record = pinned.load(&store)?;
        let rules = writable_rules(&gateway, &pinned.target(), &record)
            .ok_or_else(|| pending::delivery_action_error(StoreError::InvalidClaim))?;
        let draft = parse_draft(request.draft, rules)?;
        store
            .save(
                &record.task,
                request.revision,
                draft,
                pinned.live(&gateway, &record),
            )
            .map_err(pending::delivery_action_error)?;
        let saved = pinned.load(&store)?;
        Ok(pending::draft_vm(
            &saved,
            writable_rules(&gateway, &pinned.target(), &saved),
        )?)
    })
    .await
}

async fn change_defects<R: Runtime>(
    app: AppHandle<R>,
    request: LocalDeliveryRequest,
    confirm: bool,
) -> CommandResult<LocalDeliveryDraftVm> {
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    let gateway = ready_gateway(&pinned)?;
    blocking(move || {
        let store = open_store(&pinned.app)?;
        let record = pinned.load(&store)?;
        let live = pinned.live(&gateway, &record);
        let changed = if confirm {
            store.confirm_defects(&record.task, request.revision, live)
        } else {
            store.revoke_defect_confirmation(&record.task, request.revision, live)
        };
        changed.map_err(pending::delivery_action_error)?;
        let saved = pinned.load(&store)?;
        Ok(pending::draft_vm(
            &saved,
            writable_rules(&gateway, &pinned.target(), &saved),
        )?)
    })
    .await
}

#[tauri::command]
pub(crate) async fn confirm_local_delivery_defects<R: Runtime>(
    app: AppHandle<R>,
    request: LocalDeliveryRequest,
) -> CommandResult<LocalDeliveryDraftVm> {
    change_defects(app, request, true).await
}

#[tauri::command]
pub(crate) async fn revoke_local_delivery_defects<R: Runtime>(
    app: AppHandle<R>,
    request: LocalDeliveryRequest,
) -> CommandResult<LocalDeliveryDraftVm> {
    change_defects(app, request, false).await
}

#[tauri::command]
pub(crate) async fn submit_local_delivery<R: Runtime>(
    app: AppHandle<R>,
    request: LocalDeliveryRequest,
) -> CommandResult<LocalDeliveryDraftVm> {
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    let gateway = ready_gateway(&pinned)?;
    let vm = blocking(move || {
        let store = open_store(&pinned.app)?;
        let record = pinned.load(&store)?;
        let target = pinned.target();
        if record.revision != request.revision {
            return Err(pending::conflict());
        }
        let rules = writable_rules(&gateway, &target, &record)
            .ok_or_else(|| pending::delivery_action_error(StoreError::InvalidClaim))?;
        // An old draft can predate the admission check. Refuse it before the store
        // can verify, upload a file, or create an irreversible defect.
        if let Some(draft) = &record.draft {
            rules
                .validate(draft)
                .map_err(|error| pending::delivery_action_error(StoreError::NodeRule(error)))?;
        }
        store
            .submit(
                &record.task,
                request.revision,
                pinned.live(&gateway, &record),
                |request| gateway.verify(&target, request),
                |request| gateway.upload(&target, request),
                |request| gateway.create_defect(&target, request),
                |request| gateway.send(&target, request),
            )
            .map_err(pending::delivery_action_error)?;
        // T4: what the submission left unfinished is settled with the server before the row is
        // read again, so the projection shows the real outcome: accepted late, released, the
        // remote task already ended, or still unconfirmed.
        gold_band::app::multica_task::close_unfinished(
            &store,
            &gateway,
            &target,
            &record.task,
            request.revision,
            false,
        )
        .map_err(pending::delivery_action_error)?;
        let saved = pinned.load(&store)?;
        Ok(pending::draft_vm(
            &saved,
            writable_rules(&gateway, &target, &saved),
        )?)
    })
    .await?;
    bridge::emit_remote_tasks_updated(&app);
    Ok(vm)
}

#[tauri::command]
pub(crate) async fn record_local_manual_check<R: Runtime>(
    app: AppHandle<R>,
    request: RecordLocalManualCheckRequest,
) -> CommandResult<LocalManualCheckVm> {
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    blocking(move || {
        let store = open_store(&pinned.app)?;
        let record = pinned.load(&store)?;
        store
            .record_manual_check(&record.task, request.revision, &request.note)
            .map_err(pending::delivery_action_error)?;
        Ok(LocalManualCheckVm {
            remote_task_id: pinned.remote_task_id.clone(),
            revision: request.revision,
        })
    })
    .await
}

/// One frozen delivery file for the review panel. Reading needs neither an idle task
/// nor a live claim: the file is published and never changes.
#[tauri::command]
pub(crate) async fn read_local_delivery_file<R: Runtime>(
    app: AppHandle<R>,
    request: LocalDeliveryFileRequest,
) -> CommandResult<ContentVm> {
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    check_field(&request.field)?;
    blocking(move || {
        let store = open_store(&pinned.app)?;
        let (mut file, attachment) = pinned.open_file(&store, request.revision, &request.field)?;
        let bytes = read_preview(&mut file, attachment.bytes)?;
        Ok(frozen_file_vm(
            &attachment.name,
            attachment.bytes,
            bytes.as_deref(),
        ))
    })
    .await
}

#[tauri::command]
pub(crate) async fn export_local_delivery_file<R: Runtime>(
    app: AppHandle<R>,
    request: ExportLocalDeliveryFileRequest,
) -> CommandResult<()> {
    // Only the file the user picked in a save dialog: a relative path would land wherever
    // the process directory points.
    let destination = PathBuf::from(&request.destination);
    if !destination.is_absolute() || destination.file_name().is_none() {
        return Err(pending::invalid_request());
    }
    let pinned = pin(&app, &request.locator)?;
    check_target(&pinned.remote_task_id, request.revision)?;
    check_field(&request.field)?;
    blocking(move || {
        let store = open_store(&pinned.app)?;
        let (mut file, attachment) = pinned.open_file(&store, request.revision, &request.field)?;
        export_frozen(&mut file, &destination, attachment.bytes)
    })
    .await
}
