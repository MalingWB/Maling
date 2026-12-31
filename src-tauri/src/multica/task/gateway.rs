//! Production `Gateway` backed by the Multica daemon/task-token HTTP contract
//! (2026-12-22 contract reply sections 1.2-1.4).
//!
//! The gateway never caches the user PAT: every operation reads the current
//! desktop configuration. Task tokens (`mat_`) are only kept in memory in a
//! bounded, expiring table keyed by the full remote execution scope and are
//! never logged, printed in errors or copied into claims/VM models.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt, io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use gold_band::{
    app::multica_task::{Claim, Gateway, InputFile, LaunchError, Target},
    config::RuntimeConfig,
    multica_delivery::{
        BlockCategory, DefectSeverity, Delivery, DeliveryFields, FieldValue, FoundStage,
        MAX_INPUT_FILE_BYTES, MAX_INPUT_FILES, MAX_INPUT_TOTAL_BYTES, NewDefect, NodeRules,
        local::{
            CreateDefectReply, CreateDefectRequest, DefectConfirmation, DeliveryTask, EvidenceRef,
            InputDir, InputsError, NodeState, ResourceBinding, ResourceRef, SubmissionReply,
            SubmissionRequest, UploadConfirmation, UploadReply, UploadRequest, VerificationError,
            VerificationEvidence, VerificationRequest,
        },
    },
    runtime::RunState,
};
use tauri::{AppHandle, Manager, Runtime};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    multica::{
        MulticaError, bridge,
        client::{
            BlockIssueBody, CreateBugBody, CreateBugOutcome, DaemonIssueAttachment,
            DaemonIssueChild, DaemonIssueDetail, DaemonIssueNode, DaemonTask, DaemonWriteOutcome,
            FlowCompleteBody, FlowRoundFailBody, MulticaClient, RUNTIME_FLOW_FILE_DELIVERY_V1,
            RUNTIME_TASK_DELIVERY_V1, UploadFileOutcome,
        },
        config::{get_pat, multica_base_url, multica_settings},
        state::RuntimeRegistration,
        transcript::safe_component,
    },
    state::DesktopState,
};

/// Server-side `mat_` task-token lifetime (contract reply 1.2.3: 24h).
pub(super) const CLAIM_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Contract reply 一.7.2: claim gives a 45s prepare lease; renew every ~30s
/// until start is confirmed so a slow local prepare is not swept and re-queued.
pub(super) const LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(30);
/// In-memory upper bound for claimed-but-not-yet-finalized tasks.
pub(super) const CLAIM_CAPACITY: usize = 256;
/// T4：结论结果不明时先读需求核实；两次读取之间留出的短窗口，给在途结论落库的时间。
pub(super) const SETTLEMENT_PAUSE: Duration = Duration::from_secs(1);
/// 附件上传流式桥接：生产者线程按块读取本地快照，队列有界避免整体载入内存。
const UPLOAD_STREAM_CHUNK_BYTES: usize = 64 * 1024;
const UPLOAD_STREAM_QUEUE_CHUNKS: usize = 2;

/// Bridges a bounded channel from the blocking snapshot reader into the async
/// multipart body without buffering the whole attachment or blocking the IO
/// runtime on file reads.
struct ChannelReader {
    rx: tokio::sync::mpsc::Receiver<Result<Vec<u8>, io::Error>>,
    pending: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    fn new(rx: tokio::sync::mpsc::Receiver<Result<Vec<u8>, io::Error>>) -> Self {
        Self {
            rx,
            pending: Vec::new(),
            offset: 0,
        }
    }
}

impl tokio::io::AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let this = &mut *self;
        if this.offset < this.pending.len() {
            let n = buf.remaining().min(this.pending.len() - this.offset);
            buf.put_slice(&this.pending[this.offset..this.offset + n]);
            this.offset += n;
            if this.offset == this.pending.len() {
                this.pending.clear();
                this.offset = 0;
            }
            return Poll::Ready(Ok(()));
        }
        loop {
            match this.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Ok(chunk))) if chunk.is_empty() => continue,
                Poll::Ready(Some(Ok(chunk))) => {
                    let n = buf.remaining().min(chunk.len());
                    buf.put_slice(&chunk[..n]);
                    if n < chunk.len() {
                        this.pending = chunk;
                        this.offset = n;
                    }
                    return Poll::Ready(Ok(()));
                }
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error)),
            }
        }
    }
}

/// Full edge identity for one claimed remote task. Different workspace,
/// runtime, registration generation, account/server or task never collide.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct TokenKey {
    server: String,
    account: String,
    workspace_id: String,
    runtime_id: String,
    generation: u64,
    remote_task_id: String,
}

impl TokenKey {
    fn target(&self) -> Target {
        Target {
            scope: gold_band::multica_delivery::local::PendingScope {
                origin: gold_band::config::RemoteTranscriptOrigin {
                    server: self.server.clone(),
                    account: self.account.clone(),
                },
                workspace_id: self.workspace_id.clone(),
                runtime_id: self.runtime_id.clone(),
            },
            generation: self.generation,
            remote_task_id: self.remote_task_id.clone(),
        }
    }

    pub(super) fn from_target(target: &Target) -> Self {
        let scope = &target.scope;
        Self {
            server: scope.origin.server.clone(),
            account: scope.origin.account.clone(),
            workspace_id: scope.workspace_id.clone(),
            runtime_id: scope.runtime_id.clone(),
            generation: target.generation,
            remote_task_id: target.remote_task_id.clone(),
        }
    }
}

/// Local execution identity registered by `Gateway::register` before `start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RegisteredMapping {
    pub(super) project_id: String,
    pub(super) task_uuid: String,
    pub(super) run_uuid: String,
}

/// One in-memory claim record. The token value is redacted from `Debug`.
pub(super) struct StoredClaim {
    pub(super) token: String,
    /// Registration instance that issued this claim; a replacement instance
    /// (same runtime_id or not) invalidates the retained in-memory authority.
    pub(super) registration_id: String,
    pub(super) issue_id: String,
    pub(super) agent_id: String,
    pub(super) flow_run_id: String,
    pub(super) flow_node_id: String,
    pub(super) flow_round: u32,
    pub(super) schema: Option<Vec<u8>>,
    pub(super) node_rules: NodeRules,
    pub(super) registered: Option<RegisteredMapping>,
    pub(super) expires_at: Instant,
    pub(super) lease_stop: Arc<AtomicBool>,
    pub(super) reporting_stop: CancellationToken,
}

impl StoredClaim {
    // While still in the table, only a confirmed /start ends the prepare lease.
    fn started(&self) -> bool {
        self.registered.is_some() && self.lease_stop.load(Ordering::SeqCst)
    }

    fn stop_lease(&self) {
        self.lease_stop.store(true, Ordering::SeqCst);
    }

    fn retire(&self) {
        self.stop_lease();
        self.reporting_stop.cancel();
    }
}

impl fmt::Debug for StoredClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredClaim")
            .field("token", &"<redacted>")
            .field("registration_id", &self.registration_id)
            .field("issue_id", &self.issue_id)
            .field("agent_id", &self.agent_id)
            .field("flow_run_id", &self.flow_run_id)
            .field("flow_node_id", &self.flow_node_id)
            .field("flow_round", &self.flow_round)
            .field("schema_len", &self.schema.as_ref().map(Vec::len))
            .field("registered", &self.registered)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Bounded, expiring claim table. Every lookup prunes expired entries; an
/// insertion over capacity evicts the earliest-expiring entry.
pub(super) struct TokenTable {
    entries: HashMap<TokenKey, StoredClaim>,
    capacity: usize,
}

impl TokenTable {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|_, claim| {
            if now < claim.expires_at {
                true
            } else {
                claim.retire();
                false
            }
        });
    }

    pub(super) fn insert(&mut self, key: TokenKey, claim: StoredClaim, now: Instant) {
        if self.capacity == 0 {
            return;
        }
        self.prune_expired(now);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, claim)| claim.expires_at)
                .map(|(key, _)| key.clone());
            if let Some(victim) = victim
                && let Some(evicted) = self.entries.remove(&victim)
            {
                evicted.retire();
            }
        }
        if let Some(replaced) = self.entries.insert(key, claim) {
            replaced.retire();
        }
    }

    pub(super) fn get(&mut self, key: &TokenKey, now: Instant) -> Option<&StoredClaim> {
        self.prune_expired(now);
        self.entries.get(key)
    }

    pub(super) fn get_mut(&mut self, key: &TokenKey, now: Instant) -> Option<&mut StoredClaim> {
        self.prune_expired(now);
        self.entries.get_mut(key)
    }

    pub(super) fn remove(&mut self, key: &TokenKey) -> Option<StoredClaim> {
        let removed = self.entries.remove(key);
        if let Some(claim) = &removed {
            claim.retire();
        }
        removed
    }

    pub(super) fn stop_lease(&mut self, key: &TokenKey) {
        if let Some(claim) = self.entries.get(key) {
            claim.stop_lease();
        }
    }
}

/// Display is a closed list of safe wire paths, never a server-supplied value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum ClaimRejection {
    #[error("task.id")]
    IdentityMismatch,
    #[error("task.runtime_id")]
    RuntimeMismatch,
    #[error("task.workspace_id")]
    WorkspaceMismatch,
    #[error("task.agent_id")]
    MissingAgent,
    #[error("task.issue_id")]
    MissingIssue,
    #[error("task.auth_token")]
    MissingToken,
    #[error("task.flow")]
    MissingFlow,
    /// The server negotiated `runtime-flow-file-delivery-v1` and still answered without `flow.inputs`.
    #[error("task.flow.inputs")]
    MissingInputs,
    #[error("task.flow.run.id")]
    MissingFlowRun,
    #[error("task.flow.node.id")]
    MissingFlowNode,
    #[error("task.flow.round")]
    InvalidRound,
    #[error("task.flow.output_schema")]
    InvalidSchema,
}

impl ClaimRejection {
    pub(super) const CODE: &'static str = "multica.claim-invalid-field";
}

/// E1 and E2 are inseparable for a given registration, even on a claim with no inputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Negotiated {
    pub(super) file_delivery: bool,
}

impl Negotiated {
    pub(super) fn of(registration: &RuntimeRegistration) -> Self {
        Self {
            file_delivery: registration.has_capability(RUNTIME_FLOW_FILE_DELIVERY_V1),
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

/// Strictly map a claimed `AgentTaskResponse` into the local claim and token
/// record. Any malformed/incomplete response is rejected instead of being
/// executed with guessed identity.
pub(super) fn map_claim(
    target: &Target,
    task: DaemonTask,
    now: Instant,
    ttl: Duration,
    negotiated: Negotiated,
) -> Result<(Claim, StoredClaim), ClaimRejection> {
    let DaemonTask {
        id,
        runtime_id,
        workspace_id,
        issue_id,
        issue_description,
        agent_id,
        auth_token,
        flow,
        flow_round,
        flow_node_run_id,
        project_id,
        auto_execute,
        ..
    } = task;
    if id.as_deref() != Some(target.remote_task_id.as_str()) {
        return Err(ClaimRejection::IdentityMismatch);
    }
    if runtime_id.as_deref() != Some(target.scope.runtime_id.as_str()) {
        return Err(ClaimRejection::RuntimeMismatch);
    }
    if workspace_id.as_deref() != Some(target.scope.workspace_id.as_str()) {
        return Err(ClaimRejection::WorkspaceMismatch);
    }
    let agent_id = non_empty(agent_id).ok_or(ClaimRejection::MissingAgent)?;
    let issue_id = non_empty(issue_id).ok_or(ClaimRejection::MissingIssue)?;
    let token = non_empty(auth_token).ok_or(ClaimRejection::MissingToken)?;
    let flow = flow.ok_or(ClaimRejection::MissingFlow)?;
    // E2: only an explicit list says what the upstream produced. A server that negotiated the
    // capability and omits it has not loaded the inputs, so nothing may drive the Agent.
    let inputs = match flow.inputs {
        Some(inputs) => inputs,
        None if negotiated.file_delivery => return Err(ClaimRejection::MissingInputs),
        None => Vec::new(),
    };
    // Omission means one round. Only explicit zero means unlimited.
    let node_rules = NodeRules {
        can_fail: flow.rounds_max.unwrap_or(1) != 1,
        require_output: flow.require_output.unwrap_or(false),
        output_note: flow.output_note.unwrap_or(true),
        attachment_list: negotiated.file_delivery,
    };
    let flow_run_id =
        non_empty(flow.run.and_then(|run| run.id)).ok_or(ClaimRejection::MissingFlowRun)?;
    let flow_node_id =
        non_empty(flow.node.and_then(|node| node.id)).ok_or(ClaimRejection::MissingFlowNode)?;
    let round = flow
        .round
        .or(flow_round)
        .filter(|round| *round > 0)
        .ok_or(ClaimRejection::InvalidRound)?;
    // The server checks require_output first: a free-output node never accepts fields.
    let schema = match flow.output_schema {
        Some(value) if !node_rules.require_output && !value.is_null() => {
            Some(serde_json::to_vec(&value).map_err(|_| ClaimRejection::InvalidSchema)?)
        }
        _ => Some(b"[]".to_vec()),
    };
    // Every upstream node's files in the server's order; the node they came from stays on the
    // server's flow record.
    let inputs = inputs
        .iter()
        .flat_map(|input| input.attachments.iter())
        .map(|attachment| InputFile {
            id: attachment.id.clone(),
            name: attachment.filename.clone(),
            bytes: attachment.size_bytes,
        })
        .collect();
    let claim = Claim {
        target: target.clone(),
        agent_id: agent_id.clone(),
        issue_id: issue_id.clone(),
        flow_run_id: flow_run_id.clone(),
        flow_node_id: flow_node_id.clone(),
        flow_round: round,
        flow_node_run_id,
        content: issue_description.unwrap_or_default(),
        output_schema: schema.clone(),
        node_rules,
        inputs,
        inputs_required: negotiated.file_delivery,
        auto_execute,
        project_id,
    };
    let stored = StoredClaim {
        token,
        registration_id: String::new(),
        issue_id,
        agent_id,
        flow_run_id,
        flow_node_id,
        flow_round: round,
        schema,
        node_rules,
        registered: None,
        expires_at: now + ttl,
        lease_stop: Arc::new(AtomicBool::new(false)),
        reporting_stop: CancellationToken::new(),
    };
    Ok((claim, stored))
}

/// Claim identity must match the selected target and the delivered task row.
fn claim_matches_task(claim: &StoredClaim, target: &Target, task: &DeliveryTask) -> bool {
    let owner = &task.owner;
    owner.origin == target.scope.origin
        && owner.workspace_id == target.scope.workspace_id
        && owner.runtime_id == target.scope.runtime_id
        && task.remote_task_id == target.remote_task_id
        && task.flow_run_id == claim.flow_run_id
        && task.flow_node_id == claim.flow_node_id
        && task.flow_round == claim.flow_round
        && owner.agent_id == claim.agent_id
        && owner.issue_id.as_deref() == Some(claim.issue_id.as_str())
}

fn task_local_mapping_valid(task: &DeliveryTask) -> bool {
    [
        &task.owner.project_id,
        &task.owner.task_uuid,
        &task.owner.run_uuid,
    ]
    .into_iter()
    .all(|value| !value.trim().is_empty())
}

fn mapping_matches_task(claim: &StoredClaim, task: &DeliveryTask) -> bool {
    claim.registered.as_ref().is_some_and(|mapping| {
        mapping.project_id == task.owner.project_id
            && mapping.task_uuid == task.owner.task_uuid
            && mapping.run_uuid == task.owner.run_uuid
    })
}

/// Record the local project/task/run mapping for a validated claim.
pub(super) fn apply_registration(
    claim: &mut StoredClaim,
    target: &Target,
    task: &DeliveryTask,
) -> bool {
    if !claim_matches_task(claim, target, task) || !task_local_mapping_valid(task) {
        return false;
    }
    let mapping = RegisteredMapping {
        project_id: task.owner.project_id.clone(),
        task_uuid: task.owner.task_uuid.clone(),
        run_uuid: task.owner.run_uuid.clone(),
    };
    match &claim.registered {
        Some(existing) if existing != &mapping => false,
        _ => {
            claim.registered = Some(mapping);
            true
        }
    }
}

/// Shared validation for `live`, `start` and `send`: the task must match the
/// claim and the registered local mapping must already be recorded.
pub(super) fn started_task_matches(
    claim: &StoredClaim,
    target: &Target,
    task: &DeliveryTask,
) -> bool {
    claim_matches_task(claim, target, task) && mapping_matches_task(claim, task)
}

fn field_to_json(value: &FieldValue) -> serde_json::Value {
    match value {
        FieldValue::Number(number) => serde_json::Value::Number(number.clone()),
        FieldValue::Text(text) | FieldValue::File(text) => serde_json::Value::String(text.clone()),
    }
}

pub(super) fn fields_to_json(fields: &DeliveryFields) -> BTreeMap<String, serde_json::Value> {
    fields
        .iter()
        .map(|(name, value)| (name.clone(), field_to_json(value)))
        .collect()
}

pub(super) enum SubmissionBody {
    Complete(FlowCompleteBody),
    RoundFail(FlowRoundFailBody),
    Blocked(BlockIssueBody),
}

impl SubmissionBody {
    /// Names the claimed node in every conclusion form (2026-12-25 reference 3.5).
    pub(super) fn set_node_id(&mut self, node_id: &str) {
        let target = match self {
            Self::Complete(body) => &mut body.node_id,
            Self::RoundFail(body) => &mut body.node_id,
            Self::Blocked(body) => &mut body.node_id,
        };
        target.clear();
        target.push_str(node_id);
    }

    /// The node this conclusion names.
    pub(super) fn node_id(&self) -> &str {
        match self {
            Self::Complete(body) => &body.node_id,
            Self::RoundFail(body) => &body.node_id,
            Self::Blocked(body) => &body.node_id,
        }
    }

    /// E1: the attachments a pass or a fail binds to this node and round. A block carries none.
    pub(super) fn set_attachment_ids(&mut self, attachment_ids: Vec<String>) {
        match self {
            Self::Complete(body) => body.attachment_ids = attachment_ids,
            Self::RoundFail(body) => body.attachment_ids = attachment_ids,
            Self::Blocked(_) => {}
        }
    }
}

/// Pure delivery → conclusion body mapping. A fail with unregistered local
/// defects must never be submitted (the store clears defects before sending).
pub(super) fn map_submission(delivery: &Delivery) -> Option<SubmissionBody> {
    match delivery {
        Delivery::Pass { fields, note } => Some(SubmissionBody::Complete(FlowCompleteBody {
            node_id: String::new(),
            fields: fields_to_json(fields),
            note: note.clone().unwrap_or_default(),
            attachment_ids: Vec::new(),
        })),
        Delivery::Fail {
            fields,
            note,
            reason,
            defects,
            bug_ids,
        } => {
            if !defects.is_empty() {
                return None;
            }
            Some(SubmissionBody::RoundFail(FlowRoundFailBody {
                node_id: String::new(),
                reason: reason.clone(),
                bug_ids: bug_ids.iter().map(|id| id.to_string()).collect(),
                fields: fields_to_json(fields),
                note: note.clone().unwrap_or_default(),
                attachment_ids: Vec::new(),
            }))
        }
        Delivery::Blocked { category, reason } => {
            // Contract reply 1.1/1.4.5: status category `blocked` plus
            // block_category / block_reason / block_issue_id. The exact status
            // literal is pending confirmation during internal integration.
            Some(SubmissionBody::Blocked(BlockIssueBody {
                node_id: String::new(),
                status: "blocked".to_owned(),
                block_category: match category {
                    BlockCategory::Upstream => "upstream",
                    BlockCategory::Issue(_) => "issue",
                    BlockCategory::Other => "other",
                }
                .to_owned(),
                block_reason: reason.clone(),
                block_issue_id: match category {
                    BlockCategory::Issue(id) => Some(id.to_string()),
                    _ => None,
                },
            }))
        }
    }
}

pub(super) fn submission_reply(outcome: DaemonWriteOutcome) -> SubmissionReply {
    match outcome {
        DaemonWriteOutcome::Accepted => SubmissionReply::Accepted,
        DaemonWriteOutcome::ConclusionRejected {
            http, server_code, ..
        } => SubmissionReply::ConclusionRejected { http, server_code },
        DaemonWriteOutcome::Rejected
        | DaemonWriteOutcome::LockTimeout
        | DaemonWriteOutcome::AnchorMismatch => SubmissionReply::Rejected,
        DaemonWriteOutcome::Unknown => SubmissionReply::Unknown,
    }
}

/// Direction 1: retain the in-memory claim after a send unless the transport
/// definitively accepted the submission, so same-process manual follow-up
/// (defect creation, retry, conclusion) can still use the task token. Claims
/// are memory-only (24h TTL, 256-entry cap) and never survive a restart.
pub(super) fn retain_claim_after_send(reply: SubmissionReply) -> bool {
    !matches!(reply, SubmissionReply::Accepted)
}

// ---- resource verification, upload and defect creation (contract reply 一.3-一.5) ----

/// Pinned `mat_` task token and issue id for one retained claim that `matches`. Returns
/// `None` when the claim is missing, expired, or does not match. The table lock is released
/// before returning and the token is never logged.
fn task_credentials(
    claims: &Mutex<TokenTable>,
    target: &Target,
    matches: impl FnOnce(&StoredClaim) -> bool,
) -> Option<(String, String, String)> {
    let key = TokenKey::from_target(target);
    let mut table = claims.lock().ok()?;
    let stored = table.get_mut(&key, Instant::now())?;
    if !matches(stored) {
        return None;
    }
    Some((
        stored.token.clone(),
        stored.issue_id.clone(),
        stored.registration_id.clone(),
    ))
}

fn task_issue_id(task: &DeliveryTask) -> Option<&str> {
    task.owner
        .issue_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
}

/// Authoritative attachment UUIDs of the task issue; entries without a usable
/// id are ignored because they cannot be referenced.
pub(super) fn attachment_ids(attachments: &[DaemonIssueAttachment]) -> BTreeSet<Uuid> {
    attachments
        .iter()
        .filter_map(|attachment| Uuid::parse_str(attachment.id.as_deref()?).ok())
        .collect()
}

/// Open defect UUIDs of the task issue. `done` is closed, `cancelled` is not an
/// active defect, and a missing category can never be confirmed as open.
pub(super) fn open_defect_ids(children: &[DaemonIssueChild]) -> BTreeSet<Uuid> {
    children
        .iter()
        .filter_map(|child| {
            let id = Uuid::parse_str(child.id.as_deref()?).ok()?;
            let category = child.status_category.as_deref()?;
            (!matches!(category, "done" | "cancelled")).then_some(id)
        })
        .collect()
}

/// Pure verification decision over the three authoritative read surfaces:
/// attachments belong to the task issue, defects are open children of it, and
/// blocking issues exist. Bindings follow `references` order with the task
/// issue as owner, matching `VerificationEvidence::check`.
pub(super) fn evaluate_verification(
    references: &BTreeSet<ResourceRef>,
    issue_id: &str,
    attachments: &BTreeSet<Uuid>,
    open_defects: &BTreeSet<Uuid>,
    blocking_issues: &BTreeMap<Uuid, bool>,
) -> Result<Vec<ResourceBinding>, VerificationError> {
    let mut bindings = Vec::with_capacity(references.len());
    for reference in references {
        let verified = match reference {
            ResourceRef::Attachment(id) => attachments.contains(id),
            ResourceRef::Defect(id) => open_defects.contains(id),
            ResourceRef::BlockingIssue(id) => blocking_issues.get(id).copied().unwrap_or(false),
        };
        if !verified {
            return Err(VerificationError::Unverified);
        }
        bindings.push(ResourceBinding {
            reference: *reference,
            issue_id: issue_id.to_owned(),
        });
    }
    Ok(bindings)
}

pub(super) fn severity_wire(severity: DefectSeverity) -> &'static str {
    match severity {
        DefectSeverity::Blocker => "blocker",
        DefectSeverity::Critical => "critical",
        DefectSeverity::Major => "major",
        DefectSeverity::Minor => "minor",
        DefectSeverity::Trivial => "trivial",
    }
}

pub(super) fn found_stage_wire(stage: FoundStage) -> &'static str {
    match stage {
        FoundStage::Dev => "dev",
        FoundStage::Test => "test",
        FoundStage::Regression => "regression",
        FoundStage::Production => "production",
    }
}

/// Contract reply 一.4: bug fields are top-level, parent is the task issue
/// UUID, and same-name defects stay independent entries via `allow_duplicate`.
///
/// F6: `description` carries the defect's own text followed by its evidence. The
/// server does not check the references, and the attachments stay bound to the task
/// issue, so `attachment_ids` is not sent.
pub(super) fn create_bug_body(
    issue_id: &str,
    defect: &NewDefect,
    evidence: &[EvidenceRef<'_>],
) -> CreateBugBody {
    CreateBugBody {
        kind: "bug".to_owned(),
        title: defect.title.clone(),
        description: defect_description(defect, evidence),
        severity: severity_wire(defect.severity).to_owned(),
        found_stage: found_stage_wire(defect.found_stage).to_owned(),
        parent_issue_id: issue_id.to_owned(),
        attachment_ids: Vec::new(),
        allow_duplicate: true,
    }
}

/// The defect's own description, a blank line, then `证据：` and one line per
/// evidence file: `` - `文件名`（附件 `<id>`） ``, followed by its link when the
/// server gave one. Nothing is sent when there is neither.
fn defect_description(defect: &NewDefect, evidence: &[EvidenceRef<'_>]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    if let Some(description) = defect
        .description
        .as_deref()
        .filter(|description| !description.trim().is_empty())
    {
        lines.push(description.to_owned());
    }
    if !evidence.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("证据：".to_owned());
        lines.extend(evidence.iter().map(|evidence| {
            let mut line = format!("- `{}`（附件 `{}`）", evidence.name, evidence.attachment_id);
            // A space keeps the link recognisable to Markdown autolinking.
            if let Some(url) = evidence.markdown_url {
                line.push(' ');
                line.push_str(url);
            }
            line
        }));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Which conclusion a submission sent; a blocked round is not checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Conclusion {
    Pass,
    Fail,
}

impl Conclusion {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

/// What the issue snapshot answered to an accepted conclusion shows (F5). It is
/// diagnostic unless E1 actually sent files, when only a matching receipt proves binding.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConclusionCheck {
    /// The claimed node and its task are in the state the server documents for acceptance.
    Consistent,
    /// The snapshot shows something else.
    Mismatch(&'static str),
    /// Nothing could be compared.
    Unverified(&'static str),
}

impl ConclusionCheck {
    pub(super) fn is_consistent(&self) -> bool {
        matches!(self, Self::Consistent)
    }

    pub(super) fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Consistent => None,
            Self::Mismatch(reason) | Self::Unverified(reason) => Some(reason),
        }
    }
}

/// Compare the snapshot a conclusion was accepted with against the claimed node
/// and round (F5). The claimed `flow_node_id` is the node's `id` or its `key`.
///
/// A pass needs `state == "done"` at the claimed round; a fail needs the node to
/// have moved past the claimed round or to carry `conclusion == "failed"`. Both need
/// the node's task `completed`. The snapshot lists each node's latest round only, so
/// the result is a point-in-time observation, not a proof of history.
pub(super) fn check_conclusion(
    snapshot: Option<&[u8]>,
    task: &DeliveryTask,
    conclusion: Conclusion,
    expected_ids: &[String],
) -> ConclusionCheck {
    let Some(snapshot) = snapshot else {
        return ConclusionCheck::Unverified("no_snapshot");
    };
    let Ok(detail) = serde_json::from_slice::<DaemonIssueDetail>(snapshot) else {
        return ConclusionCheck::Unverified("unreadable_snapshot");
    };
    let Some(flow) = &detail.flow else {
        return ConclusionCheck::Unverified("no_nodes");
    };
    let Some(node) = issue_node(&detail, &task.flow_node_id) else {
        return ConclusionCheck::Unverified("node_not_found");
    };
    let round = task.flow_round;
    let node_matches = match conclusion {
        Conclusion::Pass => node.state == "done",
        Conclusion::Fail => {
            node.round.is_some_and(|actual| actual > round)
                || node.conclusion.as_deref() == Some("failed")
        }
    };
    if !node_matches {
        return ConclusionCheck::Mismatch("node_state");
    }
    if (conclusion == Conclusion::Pass || !expected_ids.is_empty()) && node.round != Some(round) {
        return ConclusionCheck::Mismatch("round_changed");
    }
    if node.task.as_ref().and_then(|task| task.status.as_deref()) != Some("completed") {
        return ConclusionCheck::Mismatch("task_not_completed");
    }
    if !expected_ids.is_empty() {
        if flow.run.as_ref().and_then(|run| run.id.as_ref()) != Some(&task.flow_run_id)
            || node.task.as_ref().and_then(|task| task.id.as_ref()) != Some(&task.remote_task_id)
        {
            return ConclusionCheck::Mismatch("execution_changed");
        }
        let Some(ids) = formal_attachment_ids(node) else {
            return ConclusionCheck::Unverified("no_attachments");
        };
        if ids.into_iter().collect::<BTreeSet<_>>() != expected_ids.iter().collect() {
            return ConclusionCheck::Mismatch("attachment_ids");
        }
    }
    ConclusionCheck::Consistent
}

/// Whether the server still holds this task for this runtime (T2). A terminal status, or a task
/// the server no longer knows (404: deleted, invisible or replaced), ends it; any other status
/// is inconclusive unless it explicitly confirms a running execution.
pub(super) fn task_live_from_status(status: Option<&str>) -> Option<bool> {
    match status {
        None => Some(false),
        Some("completed" | "failed" | "cancelled") => Some(false),
        Some("running") => Some(true),
        Some(_) => None,
    }
}

fn issue_node<'a>(
    detail: &'a DaemonIssueDetail,
    flow_node_id: &str,
) -> Option<&'a DaemonIssueNode> {
    detail.flow.as_ref()?.nodes.iter().find(|node| {
        [&node.id, &node.key]
            .into_iter()
            .any(|value| value.as_deref() == Some(flow_node_id))
    })
}

fn formal_attachment_ids(node: &DaemonIssueNode) -> Option<Vec<&String>> {
    node.output
        .as_ref()?
        .attachments
        .as_ref()?
        .iter()
        .map(|file| file.id.as_ref().filter(|id| !id.trim().is_empty()))
        .collect()
}

/// The claimed node's latest round as the issue detail lists it (F5).
pub(super) fn node_state_from_issue(
    detail: &DaemonIssueDetail,
    rules: Option<NodeRules>,
    flow_node_id: &str,
) -> Option<NodeState> {
    let node = issue_node(detail, flow_node_id)?;
    // A structured node may submit just a note. Without the claim, only infer the
    // submitted note from an unambiguous wire shape, never a mixed output.
    let note = match &node.output {
        None => None,
        Some(output) if rules.map_or(output.text.is_some(), |rules| rules.require_output) => {
            if output.note.is_some() || output.fields.is_some() {
                return None;
            }
            output.text.clone()
        }
        Some(output) => {
            if output.text.is_some()
                || (output.note.is_some() && rules.is_some_and(|rules| !rules.output_note))
            {
                return None;
            }
            output.note.clone()
        }
    };
    Some(NodeState {
        task_id: node.task.as_ref().and_then(|task| task.id.clone()),
        attachment_ids: formal_attachment_ids(node).map(|ids| ids.into_iter().cloned().collect()),
        state: node.state.clone(),
        round: node.round,
        conclusion: node.conclusion.clone(),
        fields: node
            .output
            .as_ref()
            .and_then(|output| output.fields.clone()),
        note,
    })
}

/// The name an input file is written under (E2): the server's filename, or the attachment id
/// when that is not usable as a single path component (blank, padded, with a separator, a
/// drive colon or a control character).
pub(super) fn input_file_name(input: &InputFile) -> &str {
    if input.name.trim() == input.name && safe_component(&input.name) {
        &input.name
    } else {
        &input.id
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ResourceReply<T> {
    Confirmed(T),
    Rejected,
    Unknown,
}

/// The attachment id with the persistent link the server answered, if any.
pub(super) type UploadReceipt = (Uuid, Option<String>);

pub(super) fn parse_upload_reply(outcome: UploadFileOutcome) -> ResourceReply<UploadReceipt> {
    match outcome {
        UploadFileOutcome::Confirmed(uploaded) => match Uuid::parse_str(&uploaded.id) {
            Ok(attachment_id) => ResourceReply::Confirmed((attachment_id, uploaded.markdown_url)),
            // Success was reported but the id cannot be registered: outcome unknown.
            Err(_) => ResourceReply::Unknown,
        },
        UploadFileOutcome::Rejected => ResourceReply::Rejected,
        UploadFileOutcome::Unknown => ResourceReply::Unknown,
    }
}

pub(super) fn parse_defect_reply(outcome: CreateBugOutcome) -> ResourceReply<Uuid> {
    match outcome {
        CreateBugOutcome::Created(id) => match Uuid::parse_str(&id) {
            Ok(defect_id) => ResourceReply::Confirmed(defect_id),
            // Created remotely but the id cannot be registered: outcome unknown.
            Err(_) => ResourceReply::Unknown,
        },
        // `allow_duplicate: true` skips the duplicate check and returns 201, so a
        // duplicate reply must never be registered as this task's new defect.
        CreateBugOutcome::Duplicate(_) => ResourceReply::Rejected,
        CreateBugOutcome::Rejected => ResourceReply::Rejected,
        CreateBugOutcome::Unknown => ResourceReply::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartAction {
    Confirmed,
    Release,
    Fail,
}

/// Converge an ambiguous start reply via the task-status truth without ever
/// replaying start. `Err` means the status could not be confirmed: only the
/// local claim is dropped, never a remote release.
pub(super) fn start_action(
    outcome: DaemonWriteOutcome,
    status: Result<Option<&str>, ()>,
) -> StartAction {
    if outcome == DaemonWriteOutcome::Accepted {
        return StartAction::Confirmed;
    }
    match status {
        Ok(Some("running")) => StartAction::Confirmed,
        Ok(Some("dispatched")) => StartAction::Release,
        _ => StartAction::Fail,
    }
}

pub(super) fn registration_execution_enabled(
    registration: Option<&RuntimeRegistration>,
    registration_id: &str,
) -> bool {
    registration.is_some_and(|registration| {
        registration.registration_id == registration_id
            && registration.has_capability(RUNTIME_TASK_DELIVERY_V1)
    })
}

/// Local capability gate for UI execution affordances and the start command.
pub(crate) fn execution_enabled<R: Runtime>(
    app: &AppHandle<R>,
    workspace_id: &str,
    registration_id: &str,
) -> bool {
    if app.try_state::<Arc<dyn Gateway>>().is_none() {
        return false;
    }
    let Some(shared) = bridge::shared_multica_state(app) else {
        return false;
    };
    let Ok(state) = shared.try_lock() else {
        return false;
    };
    let registration = state
        .runtime_ids
        .get(workspace_id)
        .map(|registration| registration.as_ref());
    registration_execution_enabled(registration, registration_id)
}

/// Same config admission as `task::source::client_from_config`; read fresh on
/// every call and never cached.
fn client_from_config(config: &RuntimeConfig) -> Option<MulticaClient> {
    let settings = multica_settings(config);
    if !settings.enabled || !settings.connected {
        return None;
    }
    let base_url = multica_base_url(config)?;
    let pat = get_pat(config)?;
    MulticaClient::new(base_url, Some(pat)).ok()
}

enum RegistrationStatus {
    Active(Arc<RuntimeRegistration>),
    Mismatch,
    Unavailable(MulticaError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegistrationError {
    Mismatch,
    Unavailable,
}

pub(crate) struct HttpGateway<R: Runtime> {
    app: AppHandle<R>,
    pub(super) claims: Mutex<TokenTable>,
}

impl<R: Runtime> HttpGateway<R> {
    pub(super) fn claim_registration(
        &self,
        target: &Target,
    ) -> Result<Arc<RuntimeRegistration>, MulticaError> {
        match self.registration_status(target) {
            RegistrationStatus::Active(registration) => Ok(registration),
            RegistrationStatus::Mismatch => Err(MulticaError::RuntimeOffline),
            RegistrationStatus::Unavailable(error) => Err(error),
        }
    }

    fn claim(
        &self,
        target: &Target,
        automatic: bool,
        expected_registration: Option<&str>,
    ) -> anyhow::Result<Claim> {
        // Capture credentials first, then fence this client against the preview's
        // account, generation and registration. Never re-read a client after the fence.
        let (client, registration) = self.member_client(target)?;
        let registration_id = registration.registration_id.clone();
        anyhow::ensure!(
            registration.has_capability(RUNTIME_TASK_DELIVERY_V1),
            MulticaError::RuntimeOffline
        );
        if automatic {
            anyhow::ensure!(
                super::auto::claim_allowed(&self.app, target, &registration),
                LaunchError::NotClaimable
            );
        } else {
            anyhow::ensure!(
                expected_registration == Some(registration_id.as_str()),
                MulticaError::RuntimeOffline
            );
        }
        let task = tauri::async_runtime::block_on(async {
            if automatic {
                client
                    .daemon_claim_task_auto(&target.scope.runtime_id, &target.remote_task_id)
                    .await
            } else {
                client
                    .daemon_claim_task(&target.scope.runtime_id, &target.remote_task_id)
                    .await
            }
        })
        .map_err(|error| match error {
            MulticaError::AuthFailed(_) => MulticaError::ClaimForbidden,
            MulticaError::NetworkFailed(_) => MulticaError::ClaimUnconfirmed,
            other => other,
        })?
        .ok_or(LaunchError::NotClaimable)?;
        let now = Instant::now();
        // A confirmed claim rejected before handoff is released once with the
        // original client. Never release an unknown transport/decode outcome.
        let release = || {
            let _ = tauri::async_runtime::block_on(
                client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
            );
        };
        let (claim, mut stored) =
            map_claim(target, task, now, CLAIM_TTL, Negotiated::of(&registration))
                .inspect_err(|_| release())?;
        match self.registration_status(target) {
            RegistrationStatus::Active(current) if current.registration_id == registration_id => {}
            RegistrationStatus::Mismatch | RegistrationStatus::Active(_) => {
                release();
                return Err(MulticaError::RuntimeOffline.into());
            }
            // Keep the original pin on transient contention. Desktop rechecks it
            // before handoff; a later registration cannot adopt this token.
            RegistrationStatus::Unavailable(_) => {}
        }
        stored.registration_id = registration_id;
        let key = TokenKey::from_target(target);
        let lease_stop = stored.lease_stop.clone();
        let inserted = match self.claims.lock() {
            Ok(mut table) => {
                table.insert(key, stored, now);
                true
            }
            Err(_) => false,
        };
        if inserted {
            Self::spawn_lease_renewal(
                client.clone(),
                target.scope.runtime_id.clone(),
                target.remote_task_id.clone(),
                lease_stop,
                now + CLAIM_TTL,
            );
            Ok(claim)
        } else {
            release();
            Err(MulticaError::RuntimeOffline.into())
        }
    }

    pub(crate) fn new(app: AppHandle<R>) -> Self {
        Self {
            app,
            claims: Mutex::new(TokenTable::new(CLAIM_CAPACITY)),
        }
    }

    fn client(&self) -> Result<MulticaClient, MulticaError> {
        let desktop = self
            .app
            .try_state::<DesktopState>()
            .ok_or(MulticaError::RuntimeOffline)?;
        desktop
            .try_read_config(client_from_config)
            .map_err(|_| MulticaError::RuntimeOffline)?
            .ok_or(MulticaError::RuntimeBusy)?
            .ok_or(MulticaError::RuntimeOffline)
    }

    // Member reads may outlive the task token, but not the account/workspace binding.
    fn member_client(
        &self,
        target: &Target,
    ) -> Result<(MulticaClient, Arc<RuntimeRegistration>), MulticaError> {
        let shared = bridge::shared_multica_state(&self.app).ok_or(MulticaError::RuntimeOffline)?;
        let scope = &target.scope;
        let client = self.client()?;
        super::with_registration(
            &self.app,
            &shared,
            &scope.workspace_id,
            target.generation,
            super::Access::Admission,
            |origin, registration, _| {
                (origin == scope.origin && registration.runtime_id == scope.runtime_id)
                    .then_some((client, registration))
            },
        )?
        .ok_or(MulticaError::RuntimeOffline)
    }

    // A retained claim stops its prepare lease only after a confirmed start. The same
    // lease handle must still own this slot after the status read (no lock over I/O).
    fn complete_running(&self, target: &Target, output: Option<&str>) -> bool {
        let key = TokenKey::from_target(target);
        let (registration, lease) = {
            let Ok(mut table) = self.claims.lock() else {
                return false;
            };
            let Some(claim) = table.get(&key, Instant::now()) else {
                return false;
            };
            if !claim.started() {
                return false;
            }
            (claim.registration_id.clone(), Arc::clone(&claim.lease_stop))
        };
        if self.registration_check(target, &registration).is_err()
            || self.task_live(target) != Some(true)
        {
            return false;
        }
        let Ok((client, _)) = self.member_client(target) else {
            return false;
        };
        let same_claim = |table: &mut TokenTable| {
            table
                .get(&key, Instant::now())
                .is_some_and(|claim| Arc::ptr_eq(&lease, &claim.lease_stop))
        };
        if self.registration_check(target, &registration).is_err()
            || !self
                .claims
                .lock()
                .is_ok_and(|mut table| same_claim(&mut table))
        {
            return false;
        }
        let outcome = tauri::async_runtime::block_on(
            client.daemon_complete_task(&target.remote_task_id, output),
        );
        if outcome != DaemonWriteOutcome::Accepted {
            tracing::warn!(code = "multica.task_release_unconfirmed", task = %target.remote_task_id,
                ?outcome, "multica task release was not confirmed");
            return false;
        }
        if let Ok(mut table) = self.claims.lock()
            && same_claim(&mut table)
        {
            table.remove(&key);
        }
        true
    }

    /// Current registration instance for the target workspace/runtime and
    /// negotiated capability. Distinguishes an observed mismatch from a
    /// transient inability to read shared state (lock contention/auth loss);
    /// only the former may discard a claim. Called without holding the claim
    /// table lock. The instance carries the id and the capabilities together.
    fn registration_status(&self, target: &Target) -> RegistrationStatus {
        let Some(shared) = bridge::shared_multica_state(&self.app) else {
            return RegistrationStatus::Unavailable(MulticaError::RuntimeOffline);
        };
        let state = match shared.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => {
                return RegistrationStatus::Unavailable(MulticaError::RuntimeBusy);
            }
            Err(_) => return RegistrationStatus::Unavailable(MulticaError::RuntimeOffline),
        };
        if state.auth_invalidated {
            return RegistrationStatus::Unavailable(MulticaError::TokenInvalid(String::new()));
        }
        match state.runtime_ids.get(&target.scope.workspace_id) {
            Some(registration)
                if registration.runtime_id == target.scope.runtime_id
                    && registration.has_capability(RUNTIME_TASK_DELIVERY_V1) =>
            {
                RegistrationStatus::Active(Arc::clone(registration))
            }
            _ => RegistrationStatus::Mismatch,
        }
    }

    /// The current registration instance, when it is exactly the one a claim was bound to.
    fn registration_check(
        &self,
        target: &Target,
        registration_id: &str,
    ) -> Result<Arc<RuntimeRegistration>, RegistrationError> {
        if registration_id.is_empty() {
            return Err(RegistrationError::Mismatch);
        }
        match self.registration_status(target) {
            RegistrationStatus::Active(current) if current.registration_id == registration_id => {
                Ok(current)
            }
            RegistrationStatus::Active(_) | RegistrationStatus::Mismatch => {
                Err(RegistrationError::Mismatch)
            }
            RegistrationStatus::Unavailable(_) => Err(RegistrationError::Unavailable),
        }
    }

    fn remove_claim(&self, target: &Target) {
        if let Ok(mut table) = self.claims.lock() {
            table.remove(&TokenKey::from_target(target));
        }
    }

    fn stop_lease(&self, target: &Target) {
        if let Ok(mut table) = self.claims.lock() {
            table.stop_lease(&TokenKey::from_target(target));
        }
    }

    /// Renew the 45s prepare lease every ~30s until start is confirmed or the
    /// claim is released/expired. A rejected renewal means the task left the
    /// prepare gate and stops the loop; transient failures retry next tick.
    fn spawn_lease_renewal(
        client: MulticaClient,
        runtime_id: String,
        task_id: String,
        stop: Arc<AtomicBool>,
        expires_at: Instant,
    ) {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(LEASE_RENEW_INTERVAL).await;
                if stop.load(Ordering::SeqCst) || Instant::now() >= expires_at {
                    break;
                }
                match client.daemon_prepare_lease(&runtime_id, &task_id).await {
                    DaemonWriteOutcome::Accepted | DaemonWriteOutcome::Unknown => {}
                    DaemonWriteOutcome::Rejected
                    | DaemonWriteOutcome::ConclusionRejected { .. }
                    | DaemonWriteOutcome::LockTimeout
                    | DaemonWriteOutcome::AnchorMismatch => break,
                }
            }
        });
    }

    /// Pinned task-token client and issue id for one started task. The claim
    /// table lock is never held across network I/O.
    fn started_task_client(
        &self,
        target: &Target,
        task: &DeliveryTask,
    ) -> Option<(MulticaClient, String)> {
        let (client, issue, _) =
            self.task_client(target, |stored| started_task_matches(stored, target, task))?;
        Some((client, issue))
    }

    /// The task-token client and issue id of any claim that `matches`. A replaced registration
    /// instance discards the stale claim; transient contention keeps it and only refuses now.
    fn task_client(
        &self,
        target: &Target,
        matches: impl FnOnce(&StoredClaim) -> bool,
    ) -> Option<(MulticaClient, String, Arc<RuntimeRegistration>)> {
        let (token, issue_id, registration_id) = task_credentials(&self.claims, target, matches)?;
        let registration = match self.registration_check(target, &registration_id) {
            Ok(registration) => registration,
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                return None;
            }
            Err(RegistrationError::Unavailable) => return None,
        };
        Some((
            self.client().ok()?.with_token(token),
            issue_id,
            registration,
        ))
    }
}

impl<R: Runtime> Gateway for HttpGateway<R> {
    fn registered_task(&self, project_id: &str, task_uuid: &str, run_uuid: &str) -> Option<Target> {
        // The claim table (at most CLAIM_CAPACITY entries) already records both UUIDs.
        // Do not keep a second run index or read the delivery history to resolve a notice.
        let target = {
            let table = self.claims.lock().ok()?;
            let now = Instant::now();
            let mut matches = table.entries.iter().filter(|(_, claim)| {
                claim.expires_at > now
                    && claim.registered.as_ref().is_some_and(|mapping| {
                        mapping.project_id == project_id
                            && mapping.task_uuid == task_uuid
                            && mapping.run_uuid == run_uuid
                    })
            });
            let (key, _) = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            key.target()
        };
        self.holds_claim(&target).then_some(target)
    }

    fn claim_lost(&self, target: &Target) -> bool {
        self.claims.lock().is_ok_and(|table| {
            table
                .entries
                .get(&TokenKey::from_target(target))
                .is_none_or(|claim| claim.expires_at <= Instant::now() || !claim.started())
        })
    }

    fn started_claims(&self) -> Vec<Target> {
        let candidates = {
            let Ok(mut table) = self.claims.lock() else {
                return Vec::new();
            };
            table.prune_expired(Instant::now());
            table
                .entries
                .iter()
                .filter(|(_, claim)| claim.started())
                .map(|(key, claim)| (key.target(), claim.registration_id.clone()))
                .collect::<Vec<_>>()
        };
        // Do not acquire the runtime-state lock while holding the claim table.
        candidates
            .into_iter()
            .filter_map(|(target, registration)| {
                self.registration_check(&target, &registration)
                    .ok()
                    .map(|_| target)
            })
            .collect()
    }

    fn node_rules(&self, target: &Target) -> Option<NodeRules> {
        let (registration, rules) = {
            let table = self.claims.lock().ok()?;
            let claim = table.entries.get(&TokenKey::from_target(target))?;
            if claim.expires_at <= Instant::now() || claim.registered.is_none() {
                return None;
            }
            (claim.registration_id.clone(), claim.node_rules)
        };
        self.registration_check(target, &registration).ok()?;
        Some(rules)
    }

    fn ready(&self, target: &Target) -> anyhow::Result<()> {
        self.client()?;
        self.claim_registration(target)?;
        Ok(())
    }

    fn claim_queued(
        &self,
        target: &Target,
        expected_registration: Option<&str>,
    ) -> anyhow::Result<Claim> {
        self.claim(target, false, expected_registration)
    }

    fn claim_queued_auto(&self, target: &Target) -> anyhow::Result<Claim> {
        self.claim(target, true, None)
    }

    fn forget_claim(&self, target: &Target) {
        self.remove_claim(target);
    }

    fn abandon_unstarted(&self, target: &Target, registration_id: &str) {
        let key = TokenKey::from_target(target);
        if let Ok(mut table) = self.claims.lock()
            && table
                .entries
                .get(&key)
                .is_some_and(|claim| claim.registration_id == registration_id && !claim.started())
        {
            table.remove(&key);
        }
    }

    fn register(&self, target: &Target, task: &DeliveryTask, _run: &RunState) -> bool {
        let key = TokenKey::from_target(target);
        let registration_id = {
            let Ok(mut table) = self.claims.lock() else {
                return false;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return false;
            };
            if !apply_registration(stored, target, task) {
                return false;
            }
            stored.registration_id.clone()
        };
        match self.registration_check(target, &registration_id) {
            Ok(_) => true,
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                false
            }
            Err(RegistrationError::Unavailable) => false,
        }
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        let key = TokenKey::from_target(target);
        let registration_id = {
            let Ok(mut table) = self.claims.lock() else {
                return false;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return false;
            };
            if !started_task_matches(stored, target, task) {
                drop(table);
                self.remove_claim(target);
                return false;
            }
            stored.registration_id.clone()
        };
        match self.registration_check(target, &registration_id) {
            Ok(_) => {}
            Err(RegistrationError::Mismatch) => {
                self.abandon_unstarted(target, &registration_id);
                return false;
            }
            Err(RegistrationError::Unavailable) => return false,
        }
        let Ok(client) = self.client() else {
            self.abandon_unstarted(target, &registration_id);
            return false;
        };
        let outcome =
            tauri::async_runtime::block_on(client.daemon_start_task(&target.remote_task_id));
        let action = match outcome {
            DaemonWriteOutcome::Accepted => StartAction::Confirmed,
            _ => {
                let status = tauri::async_runtime::block_on(
                    client.daemon_task_status(&target.remote_task_id),
                );
                match status {
                    Ok(status) => start_action(outcome, Ok(status.as_deref())),
                    Err(_) => start_action(outcome, Err(())),
                }
            }
        };
        match action {
            StartAction::Confirmed => {
                self.stop_lease(target);
                true
            }
            StartAction::Release => {
                let _ = tauri::async_runtime::block_on(
                    client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
                );
                self.remove_claim(target);
                false
            }
            StartAction::Fail => {
                self.remove_claim(target);
                false
            }
        }
    }

    fn fail(&self, target: &Target, task: &DeliveryTask, error: &str, reason: &str) -> bool {
        let key = TokenKey::from_target(target);
        let registration_id = {
            let Ok(mut table) = self.claims.lock() else {
                return false;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return false;
            };
            // Only a confirmed start is reported; a task claimed but not started is released.
            if !started_task_matches(stored, target, task) {
                drop(table);
                self.remove_claim(target);
                return false;
            }
            stored.registration_id.clone()
        };
        match self.registration_check(target, &registration_id) {
            Ok(_) => {}
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                return false;
            }
            // Nothing was sent; the shared state could not be read, so the claim stays.
            Err(RegistrationError::Unavailable) => return false,
        }
        // The execution has ended, so its claim has no further use whatever the
        // server answers. The request is made once, with the daemon token.
        self.remove_claim(target);
        let Ok(client) = self.client() else {
            return false;
        };
        tauri::async_runtime::block_on(client.daemon_fail_task(
            &target.remote_task_id,
            error,
            reason,
        )) == DaemonWriteOutcome::Accepted
    }

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        let key = TokenKey::from_target(target);
        let (matches, registration_id) = {
            let Ok(mut table) = self.claims.lock() else {
                return false;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return false;
            };
            (
                started_task_matches(stored, target, task) && stored.schema.as_deref() == schema,
                stored.registration_id.clone(),
            )
        };
        matches && self.registration_check(target, &registration_id).is_ok()
    }

    fn reporting_stop(&self, target: &Target, task: &DeliveryTask) -> Option<CancellationToken> {
        let mut table = self.claims.lock().ok()?;
        let stored = table.get(&TokenKey::from_target(target), Instant::now())?;
        (stored.started() && started_task_matches(stored, target, task))
            .then(|| stored.reporting_stop.clone())
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        let key = TokenKey::from_target(target);
        let (token, issue_id, registration_id, attachment_list, lease) = {
            let Ok(mut table) = self.claims.lock() else {
                return SubmissionReply::Rejected;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return SubmissionReply::Rejected;
            };
            if !started_task_matches(stored, target, request.task) {
                table.remove(&key);
                return SubmissionReply::Rejected;
            }
            // The claim's rules were fixed against the same registration instance checked below.
            let attachment_list = stored.node_rules.attachment_list;
            (
                stored.token.clone(),
                stored.issue_id.clone(),
                stored.registration_id.clone(),
                attachment_list,
                Arc::clone(&stored.lease_stop),
            )
        };
        match self.registration_check(target, &registration_id) {
            Ok(_) => {}
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                return SubmissionReply::Rejected;
            }
            // Transient inability to observe the current registration must not
            // discard a still-valid claim; nothing was sent.
            Err(RegistrationError::Unavailable) => return SubmissionReply::Rejected,
        }
        // Local preflight refusals and non-Accepted replies keep the in-memory
        // claim (direction 1) so a same-process manual continuation can retry.
        let Some(mut body) = map_submission(request.delivery) else {
            return SubmissionReply::Rejected;
        };
        // An empty node id would rely on the caller having exactly one active node.
        body.set_node_id(&request.task.flow_node_id);
        // E1 through E0: the list binds the files to this node and round, and only goes to a
        // server that negotiated the key. Any other server would ignore it silently.
        if attachment_list {
            body.set_attachment_ids(request.attachment_ids);
        }
        let Ok(client) = self.client() else {
            return SubmissionReply::Rejected;
        };
        let task_client = client.with_token(token);
        let workspace_id = &request.task.owner.workspace_id;
        // A copied task client grants no authority after cancellation or replacement.
        if self.registration_check(target, &registration_id).is_err()
            || !self.claims.lock().is_ok_and(|mut table| {
                table
                    .get(&key, Instant::now())
                    .is_some_and(|claim| Arc::ptr_eq(&lease, &claim.lease_stop))
            })
        {
            return SubmissionReply::Rejected;
        }
        let written = match &body {
            SubmissionBody::Complete(body) => tauri::async_runtime::block_on(
                task_client.flow_complete(workspace_id, &issue_id, body),
            ),
            SubmissionBody::RoundFail(body) => tauri::async_runtime::block_on(
                task_client.flow_round_conclusion(workspace_id, &issue_id, body),
            ),
            SubmissionBody::Blocked(body) => tauri::async_runtime::block_on(
                task_client.update_issue_blocked(workspace_id, &issue_id, body),
            )
            .into(),
        };
        let outcome = written.outcome;
        // F5 remains diagnostic unless E1 actually sent a list. Only a matching
        // receipt then permits the store to discard its frozen files.
        if outcome == DaemonWriteOutcome::Accepted {
            let conclusion = match &body {
                SubmissionBody::Complete(body) => Some((Conclusion::Pass, &body.attachment_ids)),
                SubmissionBody::RoundFail(body) => Some((Conclusion::Fail, &body.attachment_ids)),
                // A blocked round stays with its executor; there is nothing to compare.
                SubmissionBody::Blocked(_) => None,
            };
            if let Some((conclusion, ids)) = conclusion {
                let check =
                    check_conclusion(written.body.as_deref(), request.task, conclusion, ids);
                if !ids.is_empty() && !check.is_consistent() {
                    tracing::warn!(code = "multica.conclusion_unverified", task = %target.remote_task_id,
                        reason = check.reason(), "multica attachment binding unconfirmed");
                    return SubmissionReply::Unknown;
                }
                tracing::info!(
                    code = "multica.conclusion_accepted",
                    task = %target.remote_task_id,
                    node = %request.task.flow_node_id,
                    round = request.task.flow_round,
                    conclusion = conclusion.as_str(),
                    consistent = check.is_consistent(),
                    reason = check.reason(),
                    "multica conclusion accepted",
                );
            }
        }
        if matches!(
            outcome,
            DaemonWriteOutcome::AnchorMismatch
                | DaemonWriteOutcome::ConclusionRejected {
                    anchor_mismatch: true,
                    ..
                }
        ) {
            // The server replaced the task. Its old token no longer authorizes follow-up.
            self.remove_claim(target);
            return submission_reply(outcome);
        }
        let reply = submission_reply(outcome);
        if reply == SubmissionReply::Accepted && matches!(body, SubmissionBody::Blocked(_)) {
            // Only release the original running task, never a replacement or a terminal one.
            self.complete_running(target, None);
        } else if !retain_claim_after_send(reply) {
            self.remove_claim(target);
        }
        reply
    }

    fn verify(
        &self,
        target: &Target,
        request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        let (task_client, issue_id) = match self.started_task_client(target, request.task) {
            Some(value) => value,
            None => return Err(VerificationError::Unavailable),
        };
        let Some(task_issue_id) = task_issue_id(request.task) else {
            return Err(VerificationError::Unavailable);
        };
        if task_issue_id != issue_id.as_str() {
            return Err(VerificationError::Unavailable);
        }
        if request.references.is_empty() {
            return Ok(VerificationEvidence {
                task: request.task.clone(),
                revision: request.revision,
                bindings: Vec::new(),
            });
        }
        let mut needs_attachments = false;
        let mut needs_defects = false;
        let mut blocking_ids = BTreeSet::new();
        for reference in request.references {
            match reference {
                ResourceRef::Attachment(_) => needs_attachments = true,
                ResourceRef::Defect(_) => needs_defects = true,
                ResourceRef::BlockingIssue(id) => {
                    blocking_ids.insert(*id);
                }
            }
        }
        // Contract reply 一.5.2: these read surfaces are authoritative; any read
        // failure leaves the references unconfirmed (Unavailable), not unverified.
        let attachments = if needs_attachments {
            match tauri::async_runtime::block_on(
                task_client.get_issue_detail(&target.scope.workspace_id, task_issue_id),
            ) {
                Ok(Some(detail)) => attachment_ids(&detail.attachments),
                Ok(None) | Err(_) => return Err(VerificationError::Unavailable),
            }
        } else {
            BTreeSet::new()
        };
        let open_defects = if needs_defects {
            match tauri::async_runtime::block_on(
                task_client.list_issue_children(&target.scope.workspace_id, task_issue_id),
            ) {
                Ok(children) => open_defect_ids(&children),
                Err(_) => return Err(VerificationError::Unavailable),
            }
        } else {
            BTreeSet::new()
        };
        let mut blocking_issues = BTreeMap::new();
        for id in blocking_ids {
            match tauri::async_runtime::block_on(
                task_client.get_issue_detail(&target.scope.workspace_id, &id.to_string()),
            ) {
                Ok(Some(_)) => {
                    blocking_issues.insert(id, true);
                }
                Ok(None) => {
                    blocking_issues.insert(id, false);
                }
                Err(_) => return Err(VerificationError::Unavailable),
            }
        }
        let bindings = evaluate_verification(
            request.references,
            task_issue_id,
            &attachments,
            &open_defects,
            &blocking_issues,
        )?;
        Ok(VerificationEvidence {
            task: request.task.clone(),
            revision: request.revision,
            bindings,
        })
    }

    fn upload(&self, target: &Target, request: UploadRequest<'_>) -> UploadReply {
        let (task_client, issue_id) = match self.started_task_client(target, request.task) {
            Some(value) => value,
            None => return UploadReply::Rejected,
        };
        let response_task = request.task.clone();
        let revision = request.revision;
        let operation_id = request.operation_id;
        let field = request.field.to_owned();
        let name = request.name.to_owned();
        let length = request.bytes;
        let reader = request.reader;
        // Stream the frozen file in bounded chunks instead of loading up to
        // 100 MiB into memory. Local read failures before or during transport
        // surface as a failed request (Unknown), which is never replayed.
        let (tx, rx) =
            tokio::sync::mpsc::channel::<Result<Vec<u8>, io::Error>>(UPLOAD_STREAM_QUEUE_CHUNKS);
        let cancelled = Arc::new(AtomicBool::new(false));
        let outcome = std::thread::scope(|scope| {
            let producer_cancelled = Arc::clone(&cancelled);
            scope.spawn(move || {
                let send = |mut item: Result<Vec<u8>, io::Error>| -> bool {
                    loop {
                        if producer_cancelled.load(Ordering::SeqCst) {
                            return false;
                        }
                        match tx.try_send(item) {
                            Ok(()) => return true,
                            Err(tokio::sync::mpsc::error::TrySendError::Full(returned)) => {
                                item = returned;
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                                return false;
                            }
                        }
                    }
                };
                let mut buffer = vec![0_u8; UPLOAD_STREAM_CHUNK_BYTES];
                let mut remaining = length;
                while remaining > 0 {
                    let want = buffer
                        .len()
                        .min(usize::try_from(remaining).unwrap_or(usize::MAX));
                    match reader.read(&mut buffer[..want]) {
                        Ok(0) => {
                            let _ = send(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "upload snapshot ended before declared length",
                            )));
                            return;
                        }
                        Ok(n) => {
                            remaining -= n as u64;
                            if !send(Ok(buffer[..n].to_vec())) {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = send(Err(error));
                            return;
                        }
                    }
                }
            });
            let outcome = tauri::async_runtime::block_on(task_client.upload_attachment_stream(
                &target.scope.workspace_id,
                &issue_id,
                &name,
                length,
                ChannelReader::new(rx),
            ));
            // A response may arrive before the request body drains. Stop the
            // producer promptly so the scoped join cannot wait on backpressure.
            cancelled.store(true, Ordering::SeqCst);
            outcome
        });
        // Never log links: a response can contain a signed URL or a private origin.
        if let UploadFileOutcome::Confirmed(uploaded) = &outcome {
            tracing::debug!(
                code = "multica.upload_confirmed",
                task = %target.remote_task_id,
                field = %field,
                attachment = %uploaded.id,
                "multica attachment uploaded",
            );
        }
        match parse_upload_reply(outcome) {
            ResourceReply::Confirmed((attachment_id, markdown_url)) => {
                UploadReply::Confirmed(UploadConfirmation {
                    task: response_task,
                    revision,
                    operation_id,
                    field,
                    attachment_id,
                    markdown_url,
                })
            }
            ResourceReply::Rejected => UploadReply::Rejected,
            ResourceReply::Unknown => UploadReply::Unknown,
        }
    }

    fn create_defect(
        &self,
        target: &Target,
        request: CreateDefectRequest<'_>,
    ) -> CreateDefectReply {
        let (task_client, issue_id) = match self.started_task_client(target, request.task) {
            Some(value) => value,
            None => return CreateDefectReply::Rejected,
        };
        let Some(task_issue_id) = task_issue_id(request.task) else {
            return CreateDefectReply::Rejected;
        };
        if task_issue_id != issue_id.as_str() {
            return CreateDefectReply::Rejected;
        }
        let body = create_bug_body(&issue_id, request.defect, request.evidence);
        let outcome = tauri::async_runtime::block_on(
            task_client.create_issue_bug(&target.scope.workspace_id, &body),
        );
        match parse_defect_reply(outcome) {
            ResourceReply::Confirmed(defect_id) => {
                CreateDefectReply::Confirmed(DefectConfirmation {
                    task: request.task.clone(),
                    revision: request.revision,
                    operation_id: request.operation_id,
                    ordinal: request.ordinal,
                    defect_id,
                })
            }
            ResourceReply::Rejected => CreateDefectReply::Rejected,
            ResourceReply::Unknown => CreateDefectReply::Unknown,
        }
    }

    /// A task claimed but never started goes back to the queue; the in-memory claim ends with it.
    fn release(&self, target: &Target) -> bool {
        let key = TokenKey::from_target(target);
        let Some(registration) = self.claims.lock().ok().and_then(|mut table| {
            if table.get(&key, Instant::now())?.started() {
                return None;
            }
            Some(table.remove(&key)?.registration_id)
        }) else {
            return false;
        };
        let Ok((client, _)) = self.member_client(target) else {
            return false;
        };
        if self.registration_check(target, &registration).is_err() {
            return false;
        }
        let outcome = tauri::async_runtime::block_on(
            client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
        );
        matches!(outcome, DaemonWriteOutcome::Accepted)
    }

    /// T2: whether the server still holds this task for this runtime, read with the daemon
    /// credential. `None` when the status could not be read.
    fn task_live(&self, target: &Target) -> Option<bool> {
        let (client, _) = self.member_client(target).ok()?;
        let status =
            tauri::async_runtime::block_on(client.daemon_task_status(&target.remote_task_id));
        task_live_from_status(status.ok()?.as_deref())
    }

    /// T4: the claimed node's latest round, read with the daemon (member) credential: an
    /// accepted conclusion revokes the task token, which is exactly the case this read decides.
    /// `None` when the issue could not be read; `Some(None)` when it lists no such node.
    fn node_state(&self, target: &Target, task: &DeliveryTask) -> Option<Option<NodeState>> {
        if task.remote_task_id != target.remote_task_id
            || task.owner.workspace_id != target.scope.workspace_id
            || task.owner.runtime_id != target.scope.runtime_id
            || task.owner.origin != target.scope.origin
        {
            return None;
        }
        let issue_id = task_issue_id(task)?;
        let (client, _) = self.member_client(target).ok()?;
        let detail = tauri::async_runtime::block_on(
            client.get_issue_detail(&target.scope.workspace_id, issue_id),
        );
        let detail = detail.ok()??;
        if detail.flow.as_ref()?.run.as_ref()?.id.as_ref()? != &task.flow_run_id {
            return None;
        }
        let rules = self.node_rules(target);
        let mut node = node_state_from_issue(&detail, rules, &task.flow_node_id);
        if let Some(node) = &mut node
            && rules.is_some_and(|rules| rules.attachment_list)
        {
            // E1: no list means no confirmed attachment, not a field-only receipt.
            node.attachment_ids.get_or_insert_with(Vec::new);
        }
        Some(node)
    }

    /// T4: a member-credential release is not a second attempt at the node conclusion.
    fn release_with_output(&self, target: &Target, output: &str) -> bool {
        self.complete_running(target, Some(output))
    }

    /// T4: the short window between two reads of the issue, on the calling (blocking) thread.
    fn pause(&self) {
        std::thread::sleep(SETTLEMENT_PAUSE);
    }

    /// E2: fetches every input file into the task's input directory with the claimed task
    /// token, one at a time and streamed. The first file that fails stops the preparation; the
    /// directory's own count and size limits apply unchanged.
    fn prepare_inputs(
        &self,
        target: &Target,
        dir: &InputDir,
        inputs: &[InputFile],
    ) -> Result<(), InputsError> {
        let (task_client, _, registration) = self
            .task_client(target, |_| true)
            .ok_or(InputsError::Unavailable)?;
        if !Negotiated::of(&registration).file_delivery {
            return Err(InputsError::Unavailable);
        }
        // Count only distinct attachments. Reserve UUID names for fallbacks, so even a
        // server filename equal to another attachment's ID cannot collide on Windows.
        let mut files = Vec::new();
        let mut ids = BTreeSet::new();
        let mut names = BTreeMap::new();
        let mut total = 0;
        for input in inputs {
            let id = Uuid::parse_str(&input.id).map_err(|_| InputsError::UnsafeName)?;
            if !ids.insert(id) {
                continue;
            }
            let bytes = input.bytes.unwrap_or(0);
            if ids.len() > MAX_INPUT_FILES
                || bytes > MAX_INPUT_FILE_BYTES
                || total + bytes > MAX_INPUT_TOTAL_BYTES
            {
                return Err(InputsError::TooLarge);
            }
            total += bytes;
            let key = input_file_name(input).to_lowercase();
            *names.entry(key.clone()).or_insert(0usize) += 1;
            files.push((input, key));
        }
        for (input, key) in files {
            let name = if names[&key] > 1 || Uuid::parse_str(&key).is_ok() {
                &input.id
            } else {
                input_file_name(input)
            };
            let mut download = tauri::async_runtime::block_on(
                task_client.attachment_download(&target.scope.workspace_id, &input.id),
            )
            .map_err(|_| InputsError::Unavailable)?;
            dir.write(name, input.bytes, &mut download)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod stream_tests {
    use super::ChannelReader;
    use std::io;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn channel_reader_preserves_pending_skips_empty_and_surfaces_errors() {
        let (tx, rx) = tokio::sync::mpsc::channel(3);
        tx.send(Ok(vec![b'a'; 5000])).await.unwrap();
        tx.send(Ok(Vec::new())).await.unwrap();
        tx.send(Err(io::Error::new(io::ErrorKind::BrokenPipe, "boom")))
            .await
            .unwrap();
        drop(tx);
        let mut reader = ChannelReader::new(rx);
        let mut empty = [];
        assert_eq!(reader.read(&mut empty).await.unwrap(), 0);
        let mut first = vec![0_u8; 4096];
        assert_eq!(reader.read(&mut first).await.unwrap(), 4096);
        assert!(first.iter().all(|byte| *byte == b'a'));
        let mut rest = vec![0_u8; 4096];
        assert_eq!(reader.read(&mut rest).await.unwrap(), 904);
        assert!(rest[..904].iter().all(|byte| *byte == b'a'));
        let error = reader.read(&mut rest).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[tokio::test]
    async fn channel_reader_reports_eof_after_clean_close() {
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, io::Error>>(1);
        drop(tx);
        let mut reader = ChannelReader::new(rx);
        let mut buf = [0_u8; 8];
        assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
    }
}
