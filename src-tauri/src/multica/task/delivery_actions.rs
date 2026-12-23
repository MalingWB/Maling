//! Explicit local delivery review, defect-confirmation and submission commands.
//!
//! The opaque handle only addresses an in-memory, expiring ticket bound to the
//! exact local registration and published revision it was reviewed under. The
//! store still owns every state transition and rechecks authority through the
//! injected `Gateway`; the handle never carries authority and the ticket never
//! leaves this module (nor appears in any VM or log).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gold_band::{
    app::multica_task::{Gateway, Target},
    multica_delivery::{
        BlockCategory, DefectSeverity, Delivery, FieldValue, FoundStage, NewDefect,
        local::{
            DefectReview, DefectReviewTicket, DeliveryStore, DeliveryVersion, EditCommand,
            EditPreview, MAX_MANUAL_CHECK_NOTE_BYTES, PendingScope, RevisionChanges,
            RevisionCommand, RevisionConclusion, RevisionNote, RevisionReview, RevisionTicket,
            StoreError, SubmissionAuthority, SubmissionCommand, SubmissionMode, SubmissionState,
            SupplementReview, SupplementTicket,
        },
        parse_delivery_v1,
    },
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use super::{
    Access, MulticaError, board::RemoteQueueLocator, bridge, execute, pending, with_registration,
};
use crate::{
    commands::{CommandErrorVm, CommandResult},
    multica::{
        client::RUNTIME_TASK_DELIVERY_V1,
        state::{RuntimeRegistration, SharedMulticaState},
    },
    state::DesktopState,
};

pub(crate) const TICKET_TTL: Duration = Duration::from_secs(30 * 60);
pub(crate) const TICKET_CAPACITY: usize = 256;

/// Exact authority anchor of one issued defect-review ticket. A handle is only
/// usable while every field still matches the current local identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeliveryTicketOwner {
    pub(crate) workspace_id: String,
    pub(crate) binding_generation: u64,
    pub(crate) runtime_id: String,
    pub(crate) registration_id: String,
    pub(crate) remote_task_id: String,
    pub(crate) revision: u64,
    pub(crate) edit_generation: u64,
}

pub(crate) struct TicketEntry<T> {
    pub(crate) ticket: T,
    pub(crate) owner: DeliveryTicketOwner,
    pub(crate) expires_at: Instant,
}

/// Bounded, expiring table. Every insert/read prunes expired entries; an
/// insertion over capacity evicts the earliest-expiring entry. The lock is
/// never held across store or network work.
pub(crate) struct TicketTable<T> {
    entries: HashMap<String, TicketEntry<T>>,
    capacity: usize,
    ttl: Duration,
}

impl<T> TicketTable<T> {
    pub(crate) fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            ttl,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| now < entry.expires_at);
    }

    pub(crate) fn insert(
        &mut self,
        handle: String,
        ticket: T,
        owner: DeliveryTicketOwner,
        now: Instant,
    ) {
        if self.capacity == 0 {
            return;
        }
        self.prune_expired(now);
        if !self.entries.contains_key(&handle) && self.entries.len() >= self.capacity {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(handle, _)| handle.clone());
            if let Some(victim) = victim {
                self.entries.remove(&victim);
            }
        }
        self.entries.insert(
            handle,
            TicketEntry {
                ticket,
                owner,
                expires_at: now + self.ttl,
            },
        );
    }

    pub(crate) fn get(&mut self, handle: &str, now: Instant) -> Option<&TicketEntry<T>> {
        self.prune_expired(now);
        self.entries.get(handle)
    }

    /// Replace only the exact owner still holding this handle; a missing entry
    /// or a different owner is refused.
    pub(crate) fn replace(
        &mut self,
        handle: &str,
        ticket: T,
        owner: DeliveryTicketOwner,
        now: Instant,
    ) -> bool {
        self.prune_expired(now);
        let Some(entry) = self.entries.get_mut(handle) else {
            return false;
        };
        if entry.owner != owner {
            return false;
        }
        entry.ticket = ticket;
        entry.expires_at = now + self.ttl;
        true
    }

    pub(crate) fn remove(&mut self, handle: &str, now: Instant) -> Option<TicketEntry<T>> {
        self.prune_expired(now);
        self.entries.remove(handle)
    }
}

pub(crate) struct DeliveryTicketStore {
    table: Mutex<TicketTable<DefectReviewTicket>>,
    supplements: Mutex<TicketTable<SupplementTicket>>,
    revisions: Mutex<TicketTable<RevisionTicket>>,
}

impl Default for DeliveryTicketStore {
    fn default() -> Self {
        Self {
            table: Mutex::new(TicketTable::new(TICKET_CAPACITY, TICKET_TTL)),
            supplements: Mutex::new(TicketTable::new(TICKET_CAPACITY, TICKET_TTL)),
            revisions: Mutex::new(TicketTable::new(TICKET_CAPACITY, TICKET_TTL)),
        }
    }
}

impl DeliveryTicketStore {
    fn insert(
        &self,
        handle: String,
        ticket: DefectReviewTicket,
        owner: DeliveryTicketOwner,
    ) -> Result<(), ()> {
        self.table
            .lock()
            .map_err(|_| ())?
            .insert(handle, ticket, owner, Instant::now());
        Ok(())
    }

    fn get(&self, handle: &str) -> Result<Option<(DefectReviewTicket, DeliveryTicketOwner)>, ()> {
        let mut table = self.table.lock().map_err(|_| ())?;
        Ok(table
            .get(handle, Instant::now())
            .map(|entry| (entry.ticket.clone(), entry.owner.clone())))
    }

    fn replace(
        &self,
        handle: &str,
        ticket: DefectReviewTicket,
        owner: DeliveryTicketOwner,
    ) -> Result<bool, ()> {
        let mut table = self.table.lock().map_err(|_| ())?;
        Ok(table.replace(handle, ticket, owner, Instant::now()))
    }

    fn remove(&self, handle: &str) -> Result<Option<DefectReviewTicket>, ()> {
        let mut table = self.table.lock().map_err(|_| ())?;
        Ok(table
            .remove(handle, Instant::now())
            .map(|entry| entry.ticket))
    }

    fn insert_supplement(
        &self,
        handle: String,
        ticket: SupplementTicket,
        owner: DeliveryTicketOwner,
    ) -> Result<(), ()> {
        self.supplements
            .lock()
            .map_err(|_| ())?
            .insert(handle, ticket, owner, Instant::now());
        Ok(())
    }

    fn get_supplement(
        &self,
        handle: &str,
    ) -> Result<Option<(SupplementTicket, DeliveryTicketOwner)>, ()> {
        let mut table = self.supplements.lock().map_err(|_| ())?;
        Ok(table
            .get(handle, Instant::now())
            .map(|entry| (entry.ticket.clone(), entry.owner.clone())))
    }

    fn remove_supplement(&self, handle: &str) -> Result<Option<SupplementTicket>, ()> {
        let mut table = self.supplements.lock().map_err(|_| ())?;
        Ok(table
            .remove(handle, Instant::now())
            .map(|entry| entry.ticket))
    }

    fn insert_revision(
        &self,
        handle: String,
        ticket: RevisionTicket,
        owner: DeliveryTicketOwner,
    ) -> Result<(), ()> {
        self.revisions
            .lock()
            .map_err(|_| ())?
            .insert(handle, ticket, owner, Instant::now());
        Ok(())
    }

    fn get_revision(
        &self,
        handle: &str,
    ) -> Result<Option<(RevisionTicket, DeliveryTicketOwner)>, ()> {
        let mut table = self.revisions.lock().map_err(|_| ())?;
        Ok(table
            .get(handle, Instant::now())
            .map(|entry| (entry.ticket.clone(), entry.owner.clone())))
    }

    fn remove_revision(&self, handle: &str) -> Result<Option<RevisionTicket>, ()> {
        let mut table = self.revisions.lock().map_err(|_| ())?;
        Ok(table
            .remove(handle, Instant::now())
            .map(|entry| entry.ticket))
    }

}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReviewLocalDeliveryDefectsRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DeliveryTicketRequest {
    pub handle: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SubmitLocalDeliveryRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub edit_generation: u64,
    pub confirmation_handle: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReviewLocalDeliverySupplementRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SupplementDefectInput {
    pub title: String,
    pub severity: String,
    pub found_stage: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SupplementDeliveryInput {
    pub conclusion: String,
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub defects: Vec<SupplementDefectInput>,
    #[serde(default, alias = "bug_ids")]
    pub bug_ids: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default, alias = "block_issue_id")]
    pub block_issue_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveLocalDeliverySupplementRequest {
    pub locator: RemoteQueueLocator,
    pub handle: String,
    pub delivery: SupplementDeliveryInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReviewLocalDeliveryRevisionRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub operation_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RevisionNoteInput {
    pub action: String,
    pub value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RevisionProposalEditInput {
    pub ordinal: usize,
    pub defect: Option<SupplementDefectInput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RevisionChangesInput {
    pub conclusion: Option<String>,
    pub block_category: Option<String>,
    pub block_issue_id: Option<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, Option<serde_json::Value>>,
    pub reason: Option<String>,
    pub note: Option<RevisionNoteInput>,
    pub bug_ids: Option<Vec<String>>,
    #[serde(default)]
    pub proposals: Vec<RevisionProposalEditInput>,
    #[serde(default)]
    pub append_proposals: Vec<SupplementDefectInput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveLocalDeliveryRevisionRequest {
    pub locator: RemoteQueueLocator,
    pub handle: String,
    pub changes: RevisionChangesInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReviewLocalDeliveryEditRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub edit_generation: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveLocalDeliveryEditRequest {
    pub locator: RemoteQueueLocator,
    pub revision: u64,
    pub edit_generation: u64,
    pub changes: RevisionChangesInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RecordLocalManualCheckRequest {
    pub locator: RemoteQueueLocator,
    pub operation_id: String,
    pub revision: u64,
    pub note: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SupplementFieldSpecVm {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    kind: &'static str,
    required: bool,
    options: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliverySupplementReviewVm {
    handle: String,
    remote_task_id: String,
    revision: u64,
    edit_generation: u64,
    fields: Vec<SupplementFieldSpecVm>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalSupplementSavedVm {
    remote_task_id: String,
    delivery: execute::DeliveryOutcomeVm,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryRevisionFieldVm {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    kind: &'static str,
    required: bool,
    options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<serde_json::Value>,
    locked: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryRevisionReviewVm {
    handle: String,
    remote_task_id: String,
    revision: u64,
    edit_generation: u64,
    conclusion: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_issue_id: Option<String>,
    fields: Vec<LocalDeliveryRevisionFieldVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    attachments: Vec<pending::PendingAttachmentVm>,
    bug_ids: Vec<String>,
    locked_bug_ids: Vec<String>,
    remaining: Vec<pending::PendingDefectVm>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalRevisionSavedVm {
    remote_task_id: String,
    delivery: execute::DeliveryOutcomeVm,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryEditFieldVm {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    kind: &'static str,
    required: bool,
    options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<serde_json::Value>,
    locked: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryEditReviewVm {
    remote_task_id: String,
    revision: u64,
    edit_generation: u64,
    conclusion: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_issue_id: Option<String>,
    fields: Vec<LocalDeliveryEditFieldVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    attachments: Vec<pending::PendingAttachmentVm>,
    bug_ids: Vec<String>,
    locked_bug_ids: Vec<String>,
    remaining: Vec<pending::PendingDefectVm>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryEditResultVm {
    remote_task_id: String,
    delivery: execute::DeliveryOutcomeVm,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryReviewVm {
    handle: String,
    remote_task_id: String,
    revision: u64,
    edit_generation: u64,
    conclusion: &'static str,
    fields: Vec<pending::PendingFieldVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_issue_id: Option<String>,
    attachments: Vec<pending::PendingAttachmentVm>,
    defects: Vec<pending::PendingDefectVm>,
    bug_ids: Vec<String>,
    bug_id_count: u64,
    confirmed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalDeliveryTicketVm {
    handle: String,
    confirmed: bool,
    revision: u64,
    edit_generation: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubmitLocalDeliveryVm {
    remote_task_id: String,
    delivery: execute::DeliveryOutcomeVm,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalManualCheckVm {
    remote_task_id: String,
    operation_id: String,
    revision: u64,
    recorded: bool,
}

struct LocatorAuthorization {
    gateway: Arc<dyn Gateway>,
    shared: SharedMulticaState,
    registration: Arc<RuntimeRegistration>,
    scope: PendingScope,
    target: Target,
}

fn operation_store_error(error: StoreError) -> CommandErrorVm {
    pending::delivery_action_error(error)
}

fn manual_check_error(error: StoreError) -> CommandErrorVm {
    match error {
        StoreError::InvalidRevision => pending::invalid_request(),
        other => operation_store_error(other),
    }
}

fn gateway_unavailable() -> CommandErrorVm {
    pending::ipc_error(MulticaError::NodeDeliveryUnavailable)
}

fn canonical_uuid(raw: &str) -> Option<Uuid> {
    let id = Uuid::try_parse(raw).ok()?;
    (id.get_variant() == uuid::Variant::RFC4122
        && id.get_version_num() == 4
        && id.to_string() == raw)
        .then_some(id)
}

fn canonical_handle(raw: &str) -> Option<String> {
    canonical_uuid(raw).map(|id| id.to_string())
}

fn parse_non_nil_uuid(raw: &str) -> Option<Uuid> {
    Uuid::try_parse(raw).ok().filter(|id| !id.is_nil())
}

fn parse_revision_defect(input: SupplementDefectInput) -> CommandResult<NewDefect> {
    let severity = match input.severity.as_str() {
        "blocker" => DefectSeverity::Blocker,
        "critical" => DefectSeverity::Critical,
        "major" => DefectSeverity::Major,
        "minor" => DefectSeverity::Minor,
        "trivial" => DefectSeverity::Trivial,
        _ => return Err(pending::invalid_request()),
    };
    let found_stage = match input.found_stage.as_str() {
        "dev" => FoundStage::Dev,
        "test" => FoundStage::Test,
        "regression" => FoundStage::Regression,
        "production" => FoundStage::Production,
        _ => return Err(pending::invalid_request()),
    };
    Ok(NewDefect {
        title: input.title,
        severity,
        found_stage,
    })
}

fn parse_revision_conclusion(
    conclusion: Option<&str>,
    block_category: Option<&str>,
    block_issue_id: Option<&str>,
) -> CommandResult<Option<RevisionConclusion>> {
    let issue_id = match block_issue_id {
        Some(raw) => Some(parse_non_nil_uuid(raw).ok_or_else(pending::invalid_request)?),
        None => None,
    };
    match conclusion {
        Some("pass") => {
            if block_category.is_some() || block_issue_id.is_some() {
                return Err(pending::invalid_request());
            }
            Ok(Some(RevisionConclusion::Pass))
        }
        Some("fail") => {
            if block_category.is_some() || block_issue_id.is_some() {
                return Err(pending::invalid_request());
            }
            Ok(Some(RevisionConclusion::Fail))
        }
        Some("blocked") => {
            let category = match block_category.ok_or_else(pending::invalid_request)? {
                "upstream" => {
                    if block_issue_id.is_some() {
                        return Err(pending::invalid_request());
                    }
                    BlockCategory::Upstream
                }
                "other" => {
                    if block_issue_id.is_some() {
                        return Err(pending::invalid_request());
                    }
                    BlockCategory::Other
                }
                "issue" => {
                    BlockCategory::Issue(issue_id.ok_or_else(pending::invalid_request)?)
                }
                _ => return Err(pending::invalid_request()),
            };
            Ok(Some(RevisionConclusion::Blocked(category)))
        }
        Some(_) => Err(pending::invalid_request()),
        None => {
            if block_category.is_some() || block_issue_id.is_some() {
                return Err(pending::invalid_request());
            }
            Ok(None)
        }
    }
}

fn parse_revision_note(input: Option<RevisionNoteInput>) -> CommandResult<RevisionNote> {
    let Some(input) = input else {
        return Ok(RevisionNote::Keep);
    };
    match input.action.as_str() {
        "keep" => {
            if input.value.is_some() {
                return Err(pending::invalid_request());
            }
            Ok(RevisionNote::Keep)
        }
        "clear" => {
            if input.value.is_some() {
                return Err(pending::invalid_request());
            }
            Ok(RevisionNote::Clear)
        }
        "set" => input
            .value
            .map(RevisionNote::Set)
            .ok_or_else(pending::invalid_request),
        _ => Err(pending::invalid_request()),
    }
}

fn parse_revision_changes(input: RevisionChangesInput) -> CommandResult<RevisionChanges> {
    let RevisionChangesInput {
        conclusion,
        block_category,
        block_issue_id,
        fields,
        reason,
        note,
        bug_ids,
        proposals,
        append_proposals,
    } = input;
    let conclusion = parse_revision_conclusion(
        conclusion.as_deref(),
        block_category.as_deref(),
        block_issue_id.as_deref(),
    )?;
    let fields = fields
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                None => None,
                Some(serde_json::Value::Number(number)) => Some(FieldValue::Number(number)),
                Some(serde_json::Value::String(text)) => Some(FieldValue::Text(text)),
                Some(_) => return Err(pending::invalid_request()),
            };
            Ok((key, value))
        })
        .collect::<CommandResult<BTreeMap<String, Option<FieldValue>>>>()?;
    let note = parse_revision_note(note)?;
    let bug_ids = match bug_ids {
        None => None,
        Some(raw_ids) => {
            let mut seen = HashSet::with_capacity(raw_ids.len());
            let mut ids = Vec::with_capacity(raw_ids.len());
            for raw in raw_ids {
                let id = parse_non_nil_uuid(&raw).ok_or_else(pending::invalid_request)?;
                if !seen.insert(id) {
                    return Err(pending::invalid_request());
                }
                ids.push(id);
            }
            Some(ids)
        }
    };
    let mut proposal_edits = BTreeMap::new();
    for proposal in proposals {
        let defect = proposal
            .defect
            .map(parse_revision_defect)
            .transpose()?;
        if proposal_edits.insert(proposal.ordinal, defect).is_some() {
            return Err(pending::invalid_request());
        }
    }
    let append_proposals = append_proposals
        .into_iter()
        .map(parse_revision_defect)
        .collect::<CommandResult<Vec<_>>>()?;
    Ok(RevisionChanges {
        conclusion,
        fields,
        reason,
        note,
        bug_ids,
        proposals: proposal_edits,
        append_proposals,
    })
}

fn supplement_delivery_value(input: &SupplementDeliveryInput) -> serde_json::Value {
    let mut root = serde_json::Map::new();
    root.insert(
        "conclusion".to_owned(),
        serde_json::Value::String(input.conclusion.clone()),
    );
    if !input.fields.is_empty() {
        let fields = input
            .fields
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        root.insert("fields".to_owned(), serde_json::Value::Object(fields));
    }
    if let Some(note) = &input.note {
        root.insert("note".to_owned(), note.clone().into());
    }
    if let Some(reason) = &input.reason {
        root.insert("reason".to_owned(), reason.clone().into());
    }
    if !input.defects.is_empty() {
        let defects = input
            .defects
            .iter()
            .map(|defect| {
                let mut entry = serde_json::Map::new();
                entry.insert("title".to_owned(), defect.title.clone().into());
                entry.insert("severity".to_owned(), defect.severity.clone().into());
                entry.insert(
                    "found_stage".to_owned(),
                    defect.found_stage.clone().into(),
                );
                serde_json::Value::Object(entry)
            })
            .collect();
        root.insert(
            "defects".to_owned(),
            serde_json::Value::Array(defects),
        );
    }
    if !input.bug_ids.is_empty() {
        let bug_ids = input
            .bug_ids
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect();
        root.insert(
            "bug_ids".to_owned(),
            serde_json::Value::Array(bug_ids),
        );
    }
    if let Some(category) = &input.category {
        root.insert("category".to_owned(), category.clone().into());
    }
    if let Some(issue_id) = &input.block_issue_id {
        root.insert("block_issue_id".to_owned(), issue_id.clone().into());
    }
    serde_json::Value::Object(root)
}

fn parse_supplement_delivery(input: SupplementDeliveryInput) -> CommandResult<Delivery> {
    let value = supplement_delivery_value(&input);
    let bytes = serde_json::to_vec(&value).map_err(|_| pending::invalid_request())?;
    parse_delivery_v1(&bytes).map_err(|_| pending::invalid_request())
}

fn supplement_schema_error() -> CommandErrorVm {
    operation_store_error(StoreError::Corrupt)
}

fn supplement_field_kind(raw: &str) -> Option<&'static str> {
    Some(match raw {
        "number" => "number",
        "text" => "text",
        "long" => "long",
        "enum" => "enum",
        "date" => "date",
        "link" => "link",
        "file" => "file",
        _ => return None,
    })
}

fn supplement_field_specs(
    output_schema: Option<&[u8]>,
) -> CommandResult<Vec<SupplementFieldSpecVm>> {
    let Some(bytes) = output_schema else {
        return Ok(Vec::new());
    };
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| supplement_schema_error())?;
    let serde_json::Value::Array(items) = value else {
        return Err(supplement_schema_error());
    };
    items
        .into_iter()
        .map(|item| {
            let serde_json::Value::Object(mut object) = item else {
                return Err(supplement_schema_error());
            };
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "key" | "name" | "type" | "required" | "options"))
            {
                return Err(supplement_schema_error());
            }
            let key = match object.remove("key") {
                Some(serde_json::Value::String(key)) => key,
                _ => return Err(supplement_schema_error()),
            };
            let name = match object.remove("name") {
                None => None,
                Some(serde_json::Value::String(name)) => Some(name),
                Some(_) => return Err(supplement_schema_error()),
            };
            let kind = object
                .remove("type")
                .and_then(|value| match value {
                    serde_json::Value::String(raw) => supplement_field_kind(&raw),
                    _ => None,
                })
                .ok_or_else(supplement_schema_error)?;
            let required = match object.remove("required") {
                None => false,
                Some(serde_json::Value::Bool(required)) => required,
                Some(_) => return Err(supplement_schema_error()),
            };
            let options = match object.remove("options") {
                None => Vec::new(),
                Some(serde_json::Value::Array(items)) => items
                    .into_iter()
                    .map(|option| match option {
                        serde_json::Value::String(option) => Ok(option),
                        _ => Err(supplement_schema_error()),
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                Some(_) => return Err(supplement_schema_error()),
            };
            Ok(SupplementFieldSpecVm {
                key,
                name,
                kind,
                required,
                options,
            })
        })
        .collect()
}

fn revision_field_vms(
    specs: Vec<SupplementFieldSpecVm>,
    current: &BTreeMap<String, FieldValue>,
) -> Vec<LocalDeliveryRevisionFieldVm> {
    specs
        .into_iter()
        .map(|spec| {
            let current = current.get(&spec.key).map(|value| match value {
                FieldValue::Number(number) => serde_json::Value::Number(number.clone()),
                FieldValue::Text(text) => serde_json::Value::String(text.clone()),
                FieldValue::File(name) => serde_json::Value::String(name.clone()),
                FieldValue::Material(id) => serde_json::Value::String(id.clone()),
            });
            let locked = spec.kind == "file";
            LocalDeliveryRevisionFieldVm {
                key: spec.key,
                name: spec.name,
                kind: spec.kind,
                required: spec.required,
                options: spec.options,
                current,
                locked,
            }
        })
        .collect()
}

/// Business-content edit fields freeze only the materialized local artifacts
/// (`File`/`Material`), while link/UUID inputs stored as text stay editable.
fn edit_field_vms(
    specs: Vec<SupplementFieldSpecVm>,
    current: &BTreeMap<String, FieldValue>,
) -> Vec<LocalDeliveryEditFieldVm> {
    specs
        .into_iter()
        .map(|spec| {
            let value = current.get(&spec.key);
            let current = value.map(|value| match value {
                FieldValue::Number(number) => serde_json::Value::Number(number.clone()),
                FieldValue::Text(text) => serde_json::Value::String(text.clone()),
                FieldValue::File(name) => serde_json::Value::String(name.clone()),
                FieldValue::Material(id) => serde_json::Value::String(id.clone()),
            });
            let locked = matches!(
                value,
                Some(FieldValue::File(_) | FieldValue::Material(_))
            );
            LocalDeliveryEditFieldVm {
                key: spec.key,
                name: spec.name,
                kind: spec.kind,
                required: spec.required,
                options: spec.options,
                current,
                locked,
            }
        })
        .collect()
}

struct EditDraftParts {
    conclusion: &'static str,
    block_category: Option<&'static str>,
    block_issue_id: Option<String>,
    fields: BTreeMap<String, FieldValue>,
    reason: Option<String>,
    note: Option<String>,
    remaining: Vec<pending::PendingDefectVm>,
    bug_ids: Vec<String>,
}

fn edit_draft_parts(draft: Delivery, locked_bug_ids: &[Uuid]) -> CommandResult<EditDraftParts> {
    let mut parts = EditDraftParts {
        conclusion: "pass",
        block_category: None,
        block_issue_id: None,
        fields: BTreeMap::new(),
        reason: None,
        note: None,
        remaining: Vec::new(),
        bug_ids: Vec::new(),
    };
    match draft {
        Delivery::Pass { fields, note } => {
            if !locked_bug_ids.is_empty() {
                return Err(operation_store_error(StoreError::Corrupt));
            }
            parts.fields = fields;
            parts.note = note;
        }
        Delivery::Fail {
            fields,
            note,
            reason,
            defects,
            bug_ids,
        } => {
            parts.conclusion = "fail";
            parts.fields = fields;
            parts.note = note;
            parts.reason = Some(reason);
            parts.remaining = defects
                .into_iter()
                .enumerate()
                .map(|(ordinal, defect)| pending::PendingDefectVm {
                    ordinal: ordinal as u64,
                    title: defect.title,
                    severity: pending::severity_str(defect.severity),
                    found_stage: pending::found_stage_str(defect.found_stage),
                })
                .collect();
            // The locked ids are the exact ordered suffix of the draft refs.
            let ordinary_len = bug_ids
                .len()
                .checked_sub(locked_bug_ids.len())
                .filter(|&ordinary_len| bug_ids.get(ordinary_len..) == Some(locked_bug_ids))
                .ok_or_else(|| operation_store_error(StoreError::Corrupt))?;
            parts.bug_ids = bug_ids
                .into_iter()
                .take(ordinary_len)
                .map(|id| id.to_string())
                .collect();
        }
        Delivery::Blocked { category, reason } => {
            if !locked_bug_ids.is_empty() {
                return Err(operation_store_error(StoreError::Corrupt));
            }
            parts.conclusion = "blocked";
            parts.reason = Some(reason);
            match category {
                BlockCategory::Upstream => parts.block_category = Some("upstream"),
                BlockCategory::Issue(id) => {
                    parts.block_category = Some("issue");
                    parts.block_issue_id = Some(id.to_string());
                }
                BlockCategory::Other => parts.block_category = Some("other"),
            }
        }
    }
    Ok(parts)
}

fn authorize_locator<R: Runtime>(
    app: &AppHandle<R>,
    locator: &RemoteQueueLocator,
) -> CommandResult<LocatorAuthorization> {
    let gateway = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|state| state.inner().clone())
        .ok_or_else(gateway_unavailable)?;
    let shared = bridge::shared_multica_state(app).ok_or_else(gateway_unavailable)?;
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
    if !registration.has_capability(RUNTIME_TASK_DELIVERY_V1) {
        return Err(gateway_unavailable());
    }
    let scope = PendingScope {
        origin,
        workspace_id: locator.workspace_id.clone(),
        runtime_id: registration.runtime_id.clone(),
    };
    let target = Target {
        scope: scope.clone(),
        generation: locator.binding_generation,
        remote_task_id: locator.remote_task_id.clone(),
    };
    Ok(LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    })
}

fn require_ticket_store<R: Runtime>(app: &AppHandle<R>) -> CommandResult<()> {
    app.try_state::<DeliveryTicketStore>()
        .map(|_| ())
        .ok_or_else(gateway_unavailable)
}

#[tauri::command]
pub(crate) async fn review_local_delivery_defects<R: Runtime>(
    app: AppHandle<R>,
    request: ReviewLocalDeliveryDefectsRequest,
) -> CommandResult<LocalDeliveryReviewVm> {
    let ReviewLocalDeliveryDefectsRequest { locator, revision } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    require_ticket_store(&app)?;
    // Same local readiness gate as execution start: do not reach the store or
    // retained claim when the source is disconnected or capability is stale.
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        // Recheck the exact registration before/after every store boundary and
        // before any transport. with_registration only takes non-blocking locks
        // and reads in-memory config; no DB or network work happens here.
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if identity.revision != revision || !identity.has_draft || identity.submission.is_some() {
            return Err(pending::conflict());
        }
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        // Only a Fail draft with proposed defects can issue a confirmation
        // ticket. Other drafts use the read-only draft review and are submitted
        // without a confirmation handle.
        let (record, attachments, ticket, confirmed) = match store.review_defects(
            &identity.task,
            revision,
            &mut live,
        ) {
            Ok(DefectReview {
                record,
                attachments,
                ticket,
                ..
            }) => {
                let confirmed = ticket.is_confirmed();
                (record, attachments, Some(ticket), confirmed)
            }
            Err(StoreError::UnsupportedSubmission) => {
                let review = store
                    .review_draft(&identity.task, revision, &mut live)
                    .map_err(operation_store_error)?;
                if review.record.is_editing() {
                    return Err(pending::conflict());
                }
                (review.record, review.attachments, None, false)
            }
            Err(error) => return Err(operation_store_error(error)),
        };
        let revision = record.revision;
        let edit_generation = record.edit_generation;
        let remote_task_id = record.task.remote_task_id.clone();
        let draft = record.draft.ok_or_else(pending::conflict)?;
        let parts = pending::draft_parts(draft);
        if ticket.is_none() && !parts.defects.is_empty() {
            // Only a proposal-free draft may use the no-ticket fallback.
            return Err(operation_store_error(StoreError::Corrupt));
        }
        let handle = match ticket {
            Some(ticket) => {
                let handle = Uuid::new_v4().to_string();
                let owner = DeliveryTicketOwner {
                    workspace_id: workspace_id.clone(),
                    binding_generation: generation,
                    runtime_id: registration.runtime_id.clone(),
                    registration_id: registration.registration_id.clone(),
                    remote_task_id: remote_task_id.clone(),
                    revision,
                    edit_generation,
                };
                tickets
                    .insert(handle.clone(), ticket, owner)
                    .map_err(|_| gateway_unavailable())?;
                handle
            }
            // No proposals: no confirmation ticket is issued or required.
            None => String::new(),
        };
        Ok::<LocalDeliveryReviewVm, CommandErrorVm>(LocalDeliveryReviewVm {
            handle,
            remote_task_id,
            revision,
            edit_generation,
            conclusion: parts.conclusion,
            fields: parts.fields,
            reason: parts.reason,
            note: parts.note,
            block_category: parts.block_category,
            block_issue_id: parts.block_issue_id,
            attachments: attachments.into_iter().map(pending::attachment_vm).collect(),
            defects: parts.defects,
            bug_ids: parts.bug_ids,
            bug_id_count: parts.bug_id_count,
            confirmed,
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

async fn change_local_delivery_defects<R: Runtime>(
    app: AppHandle<R>,
    request: DeliveryTicketRequest,
    confirm: bool,
) -> CommandResult<LocalDeliveryTicketVm> {
    let gateway = app
        .try_state::<Arc<dyn Gateway>>()
        .map(|state| state.inner().clone())
        .ok_or_else(gateway_unavailable)?;
    let shared = bridge::shared_multica_state(&app).ok_or_else(gateway_unavailable)?;
    let handle = canonical_handle(&request.handle).ok_or_else(pending::invalid_request)?;
    let (ticket, owner) = {
        let tickets = app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        tickets
            .get(&handle)
            .map_err(|_| gateway_unavailable())?
            .ok_or_else(pending::conflict)?
    };
    let (origin, registration) = with_registration(
        &app,
        &shared,
        &owner.workspace_id,
        owner.binding_generation,
        Access::Required,
        |origin, registration, _| (origin, registration),
    )
    .map_err(pending::ipc_error)?;
    if registration.runtime_id != owner.runtime_id
        || registration.registration_id != owner.registration_id
    {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    if !registration.has_capability(RUNTIME_TASK_DELIVERY_V1) {
        return Err(gateway_unavailable());
    }
    let scope = PendingScope {
        origin,
        workspace_id: owner.workspace_id.clone(),
        runtime_id: owner.runtime_id.clone(),
    };
    let target = Target {
        scope: scope.clone(),
        generation: owner.binding_generation,
        remote_task_id: owner.remote_task_id.clone(),
    };
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let ticket_owner = owner.clone();
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &owner.remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if identity.task.remote_task_id != owner.remote_task_id
            || identity.revision != owner.revision
            || identity.edit_generation != owner.edit_generation
        {
            return Err(pending::conflict());
        }
        let live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let next = if confirm {
            store.confirm_defects(&ticket, live)
        } else {
            store.revoke_defect_confirmation(&ticket, live)
        }
        .map_err(operation_store_error)?;
        let confirmed = next.is_confirmed();
        let version = next.version();
        let stored = tickets
            .replace(&handle, next, ticket_owner)
            .map_err(|_| gateway_unavailable())?;
        if !stored {
            return Err(pending::conflict());
        }
        Ok::<LocalDeliveryTicketVm, CommandErrorVm>(LocalDeliveryTicketVm {
            handle,
            confirmed,
            revision: version.revision,
            edit_generation: version.edit_generation,
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn confirm_local_delivery_defects<R: Runtime>(
    app: AppHandle<R>,
    request: DeliveryTicketRequest,
) -> CommandResult<LocalDeliveryTicketVm> {
    change_local_delivery_defects(app, request, true).await
}

#[tauri::command]
pub(crate) async fn revoke_local_delivery_defects<R: Runtime>(
    app: AppHandle<R>,
    request: DeliveryTicketRequest,
) -> CommandResult<LocalDeliveryTicketVm> {
    change_local_delivery_defects(app, request, false).await
}

#[tauri::command]
pub(crate) async fn submit_local_delivery<R: Runtime>(
    app: AppHandle<R>,
    request: SubmitLocalDeliveryRequest,
) -> CommandResult<SubmitLocalDeliveryVm> {
    let SubmitLocalDeliveryRequest {
        locator,
        revision,
        edit_generation,
        confirmation_handle,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    if confirmation_handle
        .as_deref()
        .is_some_and(|handle| canonical_handle(handle).is_none())
    {
        return Err(pending::invalid_request());
    }
    require_ticket_store(&app)?;
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    let vm = tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if identity.revision != revision
            || identity.edit_generation != edit_generation
            || !identity.has_draft
        {
            return Err(pending::conflict());
        }
        let confirmation = match confirmation_handle.as_deref() {
            Some(handle) => {
                let (ticket, owner) = tickets
                    .get(handle)
                    .map_err(|_| gateway_unavailable())?
                    .ok_or_else(pending::conflict)?;
                let matches = owner.workspace_id == workspace_id
                    && owner.binding_generation == generation
                    && owner.runtime_id == scope.runtime_id
                    && owner.registration_id == registration.registration_id
                    && owner.remote_task_id == remote_task_id
                    && owner.revision == revision
                    && owner.edit_generation == edit_generation;
                if !matches {
                    return Err(pending::conflict());
                }
                Some(ticket)
            }
            None => None,
        };
        let live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let submission = store
            .submit(
                SubmissionCommand {
                    task: &identity.task,
                    expected: DeliveryVersion {
                        revision,
                        edit_generation,
                    },
                    mode: SubmissionMode::Explicit,
                    confirmation: confirmation.as_ref(),
                },
                live,
                |request| gateway.verify(&target, request),
                |request| gateway.upload(&target, request),
                |request| gateway.create_defect(&target, request),
                |request| gateway.send(&target, request),
            )
            .map_err(operation_store_error)?;
        let record = store
            .load(&identity.task.owner, &identity.task.remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(|| operation_store_error(StoreError::Conflict))?;
        // The reload must still be the same task/version and the operation this
        // call committed. A concurrent replacement must not be reported as the
        // result of this submission, and the handle is consumed only once the
        // complete result is verified.
        if record.task != identity.task
            || record.revision != revision
            || record.edit_generation != edit_generation
            || record
                .submission
                .as_ref()
                .is_none_or(|current| current.operation_id != submission.operation_id)
        {
            return Err(operation_store_error(StoreError::Conflict));
        }
        if let Some(handle) = confirmation_handle.as_deref() {
            let _ = tickets.remove(handle);
        }
        Ok::<SubmitLocalDeliveryVm, CommandErrorVm>(SubmitLocalDeliveryVm {
            remote_task_id: identity.task.remote_task_id.clone(),
            delivery: execute::delivery_vm(&record),
        })
    })
    .await
    .map_err(|_| gateway_unavailable())??;
    bridge::emit_remote_tasks_updated(&app);
    Ok(vm)
}

#[tauri::command]
pub(crate) async fn review_local_delivery_supplement<R: Runtime>(
    app: AppHandle<R>,
    request: ReviewLocalDeliverySupplementRequest,
) -> CommandResult<LocalDeliverySupplementReviewVm> {
    let ReviewLocalDeliverySupplementRequest { locator, revision } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    require_ticket_store(&app)?;
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if identity.revision != revision
            || !identity.missing_result
            || identity.has_draft
            || identity.submission.is_some()
        {
            return Err(pending::conflict());
        }
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let SupplementReview { record, ticket } = store
            .review_supplement(
                EditCommand {
                    task: &identity.task,
                    expected_revision: revision,
                    expected_edit_generation: identity.edit_generation,
                },
                &mut live,
            )
            .map_err(operation_store_error)?;
        // Parse the borrowed schema before issuing a ticket so a malformed
        // definition can never leave an unusable handle behind.
        let fields = supplement_field_specs(record.output_schema.as_deref())?;
        let handle = Uuid::new_v4().to_string();
        let owner = DeliveryTicketOwner {
            workspace_id: workspace_id.clone(),
            binding_generation: generation,
            runtime_id: registration.runtime_id.clone(),
            registration_id: registration.registration_id.clone(),
            remote_task_id: record.task.remote_task_id.clone(),
            revision: record.revision,
            edit_generation: record.edit_generation,
        };
        tickets
            .insert_supplement(handle.clone(), ticket, owner)
            .map_err(|_| gateway_unavailable())?;
        Ok::<LocalDeliverySupplementReviewVm, CommandErrorVm>(
            LocalDeliverySupplementReviewVm {
                handle,
                remote_task_id: record.task.remote_task_id.clone(),
                revision: record.revision,
                edit_generation: record.edit_generation,
                fields,
            },
        )
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn save_local_delivery_supplement<R: Runtime>(
    app: AppHandle<R>,
    request: SaveLocalDeliverySupplementRequest,
) -> CommandResult<LocalSupplementSavedVm> {
    let SaveLocalDeliverySupplementRequest {
        locator,
        handle,
        delivery,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() {
        return Err(pending::invalid_request());
    }
    let handle = canonical_handle(&handle).ok_or_else(pending::invalid_request)?;
    require_ticket_store(&app)?;
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let delivery = parse_supplement_delivery(delivery)?;
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if !identity.missing_result || identity.has_draft || identity.submission.is_some() {
            return Err(pending::conflict());
        }
        let (ticket, owner) = tickets
            .get_supplement(&handle)
            .map_err(|_| gateway_unavailable())?
            .ok_or_else(pending::conflict)?;
        let owner_matches = owner.workspace_id == workspace_id
            && owner.binding_generation == generation
            && owner.runtime_id == scope.runtime_id
            && owner.registration_id == registration.registration_id
            && owner.remote_task_id == remote_task_id
            && owner.remote_task_id == identity.task.remote_task_id
            && owner.revision == identity.revision
            && owner.edit_generation == identity.edit_generation;
        if !owner_matches {
            return Err(pending::conflict());
        }
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let saved = store
            .save_supplement(&ticket, delivery, &mut live)
            .map_err(|error| match error {
                // Schema/content validation failures are request errors, not a
                // version conflict; a real version race is reported as Conflict.
                StoreError::InvalidRevision => pending::invalid_request(),
                other => operation_store_error(other),
            })?;
        // The publish committed a new revision; the old supplement handle can no
        // longer be used regardless of the result reload below.
        let _ = tickets.remove_supplement(&handle);
        let record = store
            .load(&identity.task.owner, &identity.task.remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if record.task != identity.task
            || record.revision != saved.revision
            || record.edit_generation != saved.edit_generation
        {
            return Err(pending::conflict());
        }
        if record.draft.is_none() || record.has_missing_result() {
            return Err(operation_store_error(StoreError::Corrupt));
        }
        Ok::<LocalSupplementSavedVm, CommandErrorVm>(LocalSupplementSavedVm {
            remote_task_id: identity.task.remote_task_id.clone(),
            delivery: execute::delivery_vm(&record),
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn review_local_delivery_revision<R: Runtime>(
    app: AppHandle<R>,
    request: ReviewLocalDeliveryRevisionRequest,
) -> CommandResult<LocalDeliveryRevisionReviewVm> {
    let ReviewLocalDeliveryRevisionRequest {
        locator,
        revision,
        operation_id,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    let operation_id = canonical_uuid(&operation_id).ok_or_else(pending::invalid_request)?;
    require_ticket_store(&app)?;
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        let refusal = identity.revision == revision
            && identity.has_draft
            && identity.submission.as_ref().is_some_and(|submission| {
                submission.operation_id == operation_id
                    && matches!(
                        submission.state,
                        SubmissionState::Rejected | SubmissionState::NotSent
                    )
            });
        if !refusal {
            return Err(pending::conflict());
        }
        let task = identity.task.clone();
        let source = identity.source.clone();
        let output_schema = identity.output_schema.clone();
        let edit_generation = identity.edit_generation;
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &task, output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: task.clone(),
                    source: source.clone(),
                    output_schema: output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let review = store
            .review_revision(
                RevisionCommand {
                    task: &task,
                    expected_revision: revision,
                    operation_id,
                },
                &mut live,
            )
            .map_err(operation_store_error)?;
        if review.task != task
            || review.revision != revision
            || review.operation.operation_id != operation_id
        {
            return Err(pending::conflict());
        }
        // Parse the borrowed schema before issuing a ticket so a malformed
        // definition can never leave an unusable handle behind.
        let specs = supplement_field_specs(output_schema.as_deref())?;
        let RevisionReview {
            task: record_task,
            revision: record_revision,
            operation: _,
            conclusion,
            fields,
            reason,
            note,
            attachments,
            bug_ids,
            locked_bug_ids,
            remaining,
            ticket,
        } = review;
        let fields = revision_field_vms(specs, &fields);
        let (conclusion, block_category, block_issue_id) = match conclusion {
            RevisionConclusion::Pass => ("pass", None, None),
            RevisionConclusion::Fail => ("fail", None, None),
            RevisionConclusion::Blocked(BlockCategory::Upstream) => {
                ("blocked", Some("upstream"), None)
            }
            RevisionConclusion::Blocked(BlockCategory::Issue(id)) => {
                ("blocked", Some("issue"), Some(id.to_string()))
            }
            RevisionConclusion::Blocked(BlockCategory::Other) => ("blocked", Some("other"), None),
        };
        let handle = Uuid::new_v4().to_string();
        let owner = DeliveryTicketOwner {
            workspace_id: workspace_id.clone(),
            binding_generation: generation,
            runtime_id: registration.runtime_id.clone(),
            registration_id: registration.registration_id.clone(),
            remote_task_id: record_task.remote_task_id.clone(),
            revision: record_revision,
            edit_generation,
        };
        tickets
            .insert_revision(handle.clone(), ticket, owner)
            .map_err(|_| gateway_unavailable())?;
        let remaining = remaining
            .into_iter()
            .map(|proposal| pending::PendingDefectVm {
                ordinal: proposal.ordinal as u64,
                title: proposal.defect.title,
                severity: pending::severity_str(proposal.defect.severity),
                found_stage: pending::found_stage_str(proposal.defect.found_stage),
            })
            .collect();
        Ok::<LocalDeliveryRevisionReviewVm, CommandErrorVm>(LocalDeliveryRevisionReviewVm {
            handle,
            remote_task_id: record_task.remote_task_id.clone(),
            revision: record_revision,
            edit_generation,
            conclusion,
            block_category,
            block_issue_id,
            fields,
            reason,
            note,
            attachments: attachments.into_iter().map(pending::attachment_vm).collect(),
            bug_ids: bug_ids.into_iter().map(|id| id.to_string()).collect(),
            locked_bug_ids: locked_bug_ids
                .into_iter()
                .map(|id| id.to_string())
                .collect(),
            remaining,
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn save_local_delivery_revision<R: Runtime>(
    app: AppHandle<R>,
    request: SaveLocalDeliveryRevisionRequest,
) -> CommandResult<LocalRevisionSavedVm> {
    let SaveLocalDeliveryRevisionRequest {
        locator,
        handle,
        changes,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() {
        return Err(pending::invalid_request());
    }
    let handle = canonical_handle(&handle).ok_or_else(pending::invalid_request)?;
    require_ticket_store(&app)?;
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let changes = parse_revision_changes(changes)?;
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let tickets = worker_app
            .try_state::<DeliveryTicketStore>()
            .ok_or_else(gateway_unavailable)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if !identity.has_draft {
            return Err(pending::conflict());
        }
        let (ticket, owner) = tickets
            .get_revision(&handle)
            .map_err(|_| gateway_unavailable())?
            .ok_or_else(pending::conflict)?;
        let owner_matches = owner.workspace_id == workspace_id
            && owner.binding_generation == generation
            && owner.runtime_id == scope.runtime_id
            && owner.registration_id == registration.registration_id
            && owner.remote_task_id == remote_task_id
            && owner.remote_task_id == identity.task.remote_task_id
            && owner.revision == identity.revision
            && owner.edit_generation == identity.edit_generation;
        if !owner_matches {
            return Err(pending::conflict());
        }
        let task = identity.task.clone();
        let source = identity.source.clone();
        let output_schema = identity.output_schema.clone();
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &task, output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: task.clone(),
                    source: source.clone(),
                    output_schema: output_schema.clone(),
                    start_confirmed: true,
                })
        };
        let new_revision = store
            .save_revision(&ticket, changes, &mut live)
            .map_err(|error| match error {
                StoreError::InvalidRevision => {
                    CommandErrorVm::new("delivery.revision_invalid", serde_json::json!({}))
                }
                other => operation_store_error(other),
            })?;
        // The publish committed a new revision; the old revision handle can no
        // longer be used regardless of the result reload below.
        let _ = tickets.remove_revision(&handle);
        let record = store
            .load(&task.owner, &task.remote_task_id)
            .map_err(operation_store_error)?;
        let Some(record) = record else {
            return Err(pending::conflict());
        };
        if record.task != task || record.revision != new_revision {
            return Err(pending::conflict());
        }
        if record.draft.is_none() || record.submission.is_some() {
            return Err(operation_store_error(StoreError::Corrupt));
        }
        Ok::<LocalRevisionSavedVm, CommandErrorVm>(LocalRevisionSavedVm {
            remote_task_id: task.remote_task_id.clone(),
            delivery: execute::delivery_vm(&record),
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn review_local_delivery_edit<R: Runtime>(
    app: AppHandle<R>,
    request: ReviewLocalDeliveryEditRequest,
) -> CommandResult<LocalDeliveryEditReviewVm> {
    let ReviewLocalDeliveryEditRequest {
        locator,
        revision,
        edit_generation,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if identity.revision != revision
            || !identity.has_draft
            || identity.submission.is_some()
            || identity.edit_generation != edit_generation
            || identity.edit_generation % 2 != 0
        {
            return Err(pending::conflict());
        }
        let specs = supplement_field_specs(identity.output_schema.as_deref())?;
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        // Read-only preview: opening the edit form must not occupy the draft,
        // revoke confirmation, or mutate edit_generation.
        let EditPreview {
            mut record,
            attachments,
            locked_bug_ids,
        } = store
            .preview_edit(
                EditCommand {
                    task: &identity.task,
                    expected_revision: revision,
                    expected_edit_generation: edit_generation,
                },
                &mut live,
            )
            .map_err(operation_store_error)?;
        if record.task != identity.task
            || record.revision != revision
            || record.submission.is_some()
            || record.edit_generation != edit_generation
            || record.is_editing()
        {
            return Err(operation_store_error(StoreError::Corrupt));
        }
        let parts = edit_draft_parts(
            record
                .draft
                .take()
                .ok_or_else(|| operation_store_error(StoreError::Corrupt))?,
            &locked_bug_ids,
        )?;
        let fields = edit_field_vms(specs, &parts.fields);
        Ok::<LocalDeliveryEditReviewVm, CommandErrorVm>(LocalDeliveryEditReviewVm {
            remote_task_id: record.task.remote_task_id.clone(),
            revision: record.revision,
            edit_generation: record.edit_generation,
            conclusion: parts.conclusion,
            block_category: parts.block_category,
            block_issue_id: parts.block_issue_id,
            fields,
            reason: parts.reason,
            note: parts.note,
            attachments: attachments.into_iter().map(pending::attachment_vm).collect(),
            bug_ids: parts.bug_ids,
            locked_bug_ids: locked_bug_ids
                .into_iter()
                .map(|id| id.to_string())
                .collect(),
            remaining: parts.remaining,
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn save_local_delivery_edit<R: Runtime>(
    app: AppHandle<R>,
    request: SaveLocalDeliveryEditRequest,
) -> CommandResult<LocalDeliveryEditResultVm> {
    let SaveLocalDeliveryEditRequest {
        locator,
        revision,
        edit_generation,
        changes,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    let changes = parse_revision_changes(changes)?;
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if !identity.has_draft
            || identity.submission.is_some()
            || identity.revision != revision
            || identity.edit_generation != edit_generation
            || identity.edit_generation % 2 != 0
        {
            return Err(pending::conflict());
        }
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &identity.task, identity.output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: identity.task.clone(),
                    source: identity.source.clone(),
                    output_schema: identity.output_schema.clone(),
                    start_confirmed: true,
                })
        };
        // The root operation validates, freezes and publishes in one writer; the
        // takeover and its release share that commit. Any failure leaves the
        // draft and its previewed identity untouched for a retry, and
        // opening/closing the sheet never persists an edit occupation.
        let new_revision = store
            .edit_and_save(
                EditCommand {
                    task: &identity.task,
                    expected_revision: revision,
                    expected_edit_generation: edit_generation,
                },
                changes,
                &mut live,
            )
            .map_err(|error| match error {
                StoreError::InvalidRevision => {
                    CommandErrorVm::new("delivery.revision_invalid", serde_json::json!({}))
                }
                other => operation_store_error(other),
            })?;
        let record = store
            .load(&identity.task.owner, &identity.task.remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if record.task != identity.task || record.revision != new_revision {
            return Err(pending::conflict());
        }
        if record.draft.is_none()
            || record.submission.is_some()
            || record.edit_generation % 2 != 0
        {
            return Err(operation_store_error(StoreError::Corrupt));
        }
        Ok::<LocalDeliveryEditResultVm, CommandErrorVm>(LocalDeliveryEditResultVm {
            remote_task_id: identity.task.remote_task_id.clone(),
            delivery: execute::delivery_vm(&record),
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}

#[tauri::command]
pub(crate) async fn record_local_manual_check<R: Runtime>(
    app: AppHandle<R>,
    request: RecordLocalManualCheckRequest,
) -> CommandResult<LocalManualCheckVm> {
    let RecordLocalManualCheckRequest {
        locator,
        operation_id,
        revision,
        note,
    } = request;
    let LocatorAuthorization {
        gateway,
        shared,
        registration,
        scope,
        target,
    } = authorize_locator(&app, &locator)?;
    if locator.remote_task_id.trim().is_empty() || revision == 0 {
        return Err(pending::invalid_request());
    }
    let operation_id = canonical_uuid(&operation_id).ok_or_else(pending::invalid_request)?;
    if note.trim().is_empty() || note.len() > MAX_MANUAL_CHECK_NOTE_BYTES {
        return Err(pending::invalid_request());
    }
    if !gateway.ready(&target) {
        return Err(pending::ipc_error(MulticaError::RuntimeOffline));
    }
    let workspace_id = scope.workspace_id.clone();
    let generation = target.generation;
    let remote_task_id = locator.remote_task_id;
    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = worker_app
            .try_state::<DesktopState>()
            .ok_or_else(gateway_unavailable)?;
        let paths = desktop
            .app()
            .map_err(|_| gateway_unavailable())?
            .paths;
        let store = DeliveryStore::open(&paths).map_err(operation_store_error)?;
        let mut current_scope = || {
            with_registration(
                &worker_app,
                &shared,
                &workspace_id,
                generation,
                Access::Required,
                |origin, current, _| {
                    (origin == scope.origin && Arc::ptr_eq(&current, &registration))
                        .then(|| scope.clone())
                },
            )
            .ok()
            .flatten()
        };
        let identity = store
            .delivery_identity(&mut current_scope, &remote_task_id)
            .map_err(operation_store_error)?
            .ok_or_else(pending::conflict)?;
        if identity.revision != revision
            || !identity.submission.as_ref().is_some_and(|submission| {
                submission.operation_id == operation_id
                    && submission.revision == revision
                    && matches!(
                        submission.state,
                        SubmissionState::Intent | SubmissionState::Unknown | SubmissionState::Ready
                    )
            })
        {
            return Err(pending::conflict());
        }
        let task = identity.task.clone();
        let source = identity.source.clone();
        let output_schema = identity.output_schema.clone();
        let mut live = || {
            current_scope()?;
            gateway
                .live(&target, &task, output_schema.as_deref())
                .then(|| SubmissionAuthority {
                    task: task.clone(),
                    source: source.clone(),
                    output_schema: output_schema.clone(),
                    start_confirmed: true,
                })
        };
        store
            .record_manual_check(&task, revision, operation_id, &note, &mut live)
            .map_err(manual_check_error)?;
        Ok::<LocalManualCheckVm, CommandErrorVm>(LocalManualCheckVm {
            remote_task_id,
            operation_id: operation_id.to_string(),
            revision,
            recorded: true,
        })
    })
    .await
    .map_err(|_| gateway_unavailable())?
}
