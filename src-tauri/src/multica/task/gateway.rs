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
    app::multica_task::{Claim, Gateway, Target},
    config::RuntimeConfig,
    multica_delivery::{
        BlockCategory, DefectSeverity, Delivery, DeliveryFields, FieldValue, FoundStage, NewDefect,
        NodeRules,
        local::{
            CreateDefectReply, CreateDefectRequest, DefectConfirmation, DeliveryTask, EvidenceRef,
            ResourceBinding, ResourceRef, SubmissionReply, SubmissionRequest, UploadConfirmation,
            UploadReply, UploadRequest, VerificationError, VerificationEvidence,
            VerificationRequest,
        },
    },
    runtime::RunState,
};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use crate::{
    multica::{
        bridge,
        client::{
            BlockIssueBody, CreateBugBody, CreateBugOutcome, DaemonIssueAttachment,
            DaemonIssueChild, DaemonTask, DaemonWriteOutcome, FlowCompleteBody, FlowRoundFailBody,
            MulticaClient, RUNTIME_TASK_DELIVERY_V1, UploadFileOutcome,
        },
        config::{get_pat, multica_base_url, multica_settings},
        state::RuntimeRegistration,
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
/// 结论提交 409 锁竞争超时零写入，可在同一发送调用内有限退避重试。
pub(super) const LOCK_TIMEOUT_MAX_RETRIES: u32 = 2;
pub(super) const LOCK_TIMEOUT_RETRY_BASE_MS: u64 = 100;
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
}

impl StoredClaim {
    fn stop_lease(&self) {
        self.lease_stop.store(true, Ordering::SeqCst);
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
                claim.stop_lease();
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
                evicted.stop_lease();
            }
        }
        if let Some(replaced) = self.entries.insert(key, claim) {
            replaced.stop_lease();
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
            claim.stop_lease();
        }
        removed
    }

    pub(super) fn stop_lease(&mut self, key: &TokenKey) {
        if let Some(claim) = self.entries.get(key) {
            claim.stop_lease();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClaimRejection {
    IdentityMismatch,
    MissingAgent,
    MissingIssue,
    MissingToken,
    MissingFlow,
    MissingFlowRun,
    MissingFlowNode,
    InvalidRound,
    InvalidSchema,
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
        ..
    } = task;
    if id.as_deref() != Some(target.remote_task_id.as_str())
        || runtime_id.as_deref() != Some(target.scope.runtime_id.as_str())
        || workspace_id.as_deref() != Some(target.scope.workspace_id.as_str())
    {
        return Err(ClaimRejection::IdentityMismatch);
    }
    let agent_id = non_empty(agent_id).ok_or(ClaimRejection::MissingAgent)?;
    let issue_id = non_empty(issue_id).ok_or(ClaimRejection::MissingIssue)?;
    let token = non_empty(auth_token).ok_or(ClaimRejection::MissingToken)?;
    let flow = flow.ok_or(ClaimRejection::MissingFlow)?;
    // Omission means one round. Only explicit zero means unlimited.
    let node_rules = NodeRules {
        can_fail: flow.rounds_max.unwrap_or(1) != 1,
        require_output: flow.require_output.unwrap_or(false),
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
    // Contract: a missing/null output_schema means the authoritative empty
    // schema `[]`; any other JSON value is preserved byte-for-byte.
    let schema = match flow.output_schema {
        Some(value) if !value.is_null() => {
            Some(serde_json::to_vec(&value).map_err(|_| ClaimRejection::InvalidSchema)?)
        }
        _ => Some(b"[]".to_vec()),
    };
    let claim = Claim {
        target: target.clone(),
        agent_id: agent_id.clone(),
        issue_id: issue_id.clone(),
        flow_run_id: flow_run_id.clone(),
        flow_node_id: flow_node_id.clone(),
        flow_round: round,
        content: issue_description.unwrap_or_default(),
        output_schema: schema.clone(),
        node_rules,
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
}

/// Pure delivery → conclusion body mapping. A fail with unregistered local
/// defects must never be submitted (the store clears defects before sending).
pub(super) fn map_submission(delivery: &Delivery) -> Option<SubmissionBody> {
    match delivery {
        Delivery::Pass { fields, note } => Some(SubmissionBody::Complete(FlowCompleteBody {
            node_id: String::new(),
            fields: fields_to_json(fields),
            note: note.clone().unwrap_or_default(),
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

/// Pinned `mat_` task token and issue id for one started claim. Returns `None`
/// when the claim is missing, expired, or no longer matches the task. The table
/// lock is released before returning and the token is never logged.
fn task_credentials(
    claims: &Mutex<TokenTable>,
    target: &Target,
    task: &DeliveryTask,
) -> Option<(String, String, String)> {
    let key = TokenKey::from_target(target);
    let mut table = claims.lock().ok()?;
    let stored = table.get_mut(&key, Instant::now())?;
    if !started_task_matches(stored, target, task) {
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
/// recorded for diagnosis only and never changes the reply or the stored draft.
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
    flow_node_id: &str,
    round: u32,
    conclusion: Conclusion,
) -> ConclusionCheck {
    let Some(snapshot) = snapshot else {
        return ConclusionCheck::Unverified("no_snapshot");
    };
    let Ok(snapshot) = serde_json::from_slice::<serde_json::Value>(snapshot) else {
        return ConclusionCheck::Unverified("unreadable_snapshot");
    };
    let Some(nodes) = snapshot
        .pointer("/flow/nodes")
        .and_then(serde_json::Value::as_array)
    else {
        return ConclusionCheck::Unverified("no_nodes");
    };
    fn text<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
        value.get(key).and_then(serde_json::Value::as_str)
    }
    let Some(node) = nodes.iter().find(|node| {
        ["id", "key"]
            .iter()
            .any(|key| text(node, key) == Some(flow_node_id))
    }) else {
        return ConclusionCheck::Unverified("node_not_found");
    };
    let node_round = node.get("round").and_then(serde_json::Value::as_u64);
    let node_matches = match conclusion {
        Conclusion::Pass => text(node, "state") == Some("done"),
        Conclusion::Fail => {
            node_round.is_some_and(|node_round| node_round > u64::from(round))
                || text(node, "conclusion") == Some("failed")
        }
    };
    if !node_matches {
        return ConclusionCheck::Mismatch("node_state");
    }
    if conclusion == Conclusion::Pass && node_round != Some(u64::from(round)) {
        return ConclusionCheck::Mismatch("round_changed");
    }
    if node
        .pointer("/task/status")
        .and_then(|status| status.as_str())
        != Some("completed")
    {
        return ConclusionCheck::Mismatch("task_not_completed");
    }
    ConclusionCheck::Consistent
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum RegistrationStatus {
    Active(String),
    Mismatch,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegistrationError {
    Mismatch,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskClientFailure {
    Unavailable,
    Refused,
}

pub(crate) struct HttpGateway<R: Runtime> {
    app: AppHandle<R>,
    pub(super) claims: Mutex<TokenTable>,
}

impl<R: Runtime> HttpGateway<R> {
    pub(crate) fn new(app: AppHandle<R>) -> Self {
        Self {
            app,
            claims: Mutex::new(TokenTable::new(CLAIM_CAPACITY)),
        }
    }

    fn client(&self) -> Option<MulticaClient> {
        let desktop = self.app.try_state::<DesktopState>()?;
        desktop
            .try_read_config(client_from_config)
            .ok()
            .flatten()
            .flatten()
    }

    fn remove_claim(&self, target: &Target) {
        if let Ok(mut table) = self.claims.lock() {
            table.remove(&TokenKey::from_target(target));
        }
    }

    /// Current registration instance for the target workspace/runtime and
    /// negotiated capability. Distinguishes an observed mismatch from a
    /// transient inability to read shared state (lock contention/auth loss);
    /// only the former may discard a claim. Called without holding the claim
    /// table lock.
    fn registration_status(&self, target: &Target) -> RegistrationStatus {
        let Some(shared) = bridge::shared_multica_state(&self.app) else {
            return RegistrationStatus::Unavailable;
        };
        let Ok(state) = shared.try_lock() else {
            return RegistrationStatus::Unavailable;
        };
        if state.auth_invalidated {
            return RegistrationStatus::Unavailable;
        }
        match state.runtime_ids.get(&target.scope.workspace_id) {
            Some(registration)
                if registration.runtime_id == target.scope.runtime_id
                    && registration.has_capability(RUNTIME_TASK_DELIVERY_V1) =>
            {
                RegistrationStatus::Active(registration.registration_id.clone())
            }
            _ => RegistrationStatus::Mismatch,
        }
    }

    fn registration_check(
        &self,
        target: &Target,
        registration_id: &str,
    ) -> Result<(), RegistrationError> {
        if registration_id.is_empty() {
            return Err(RegistrationError::Mismatch);
        }
        match self.registration_status(target) {
            RegistrationStatus::Active(current) if current == registration_id => Ok(()),
            RegistrationStatus::Active(_) | RegistrationStatus::Mismatch => {
                Err(RegistrationError::Mismatch)
            }
            RegistrationStatus::Unavailable => Err(RegistrationError::Unavailable),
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
    ) -> Result<(MulticaClient, String), TaskClientFailure> {
        let (token, issue_id, registration_id) =
            task_credentials(&self.claims, target, task).ok_or(TaskClientFailure::Refused)?;
        match self.registration_check(target, &registration_id) {
            Ok(()) => {}
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                return Err(TaskClientFailure::Refused);
            }
            Err(RegistrationError::Unavailable) => {
                return Err(TaskClientFailure::Unavailable);
            }
        }
        let client = self.client().ok_or(TaskClientFailure::Refused)?;
        Ok((client.with_token(token), issue_id))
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
            Target {
                scope: gold_band::multica_delivery::local::PendingScope {
                    origin: gold_band::config::RemoteTranscriptOrigin {
                        server: key.server.clone(),
                        account: key.account.clone(),
                    },
                    workspace_id: key.workspace_id.clone(),
                    runtime_id: key.runtime_id.clone(),
                },
                generation: key.generation,
                remote_task_id: key.remote_task_id.clone(),
            }
        };
        self.holds_claim(&target).then_some(target)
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

    fn ready(&self, target: &Target) -> bool {
        if self.client().is_none() {
            return false;
        }
        let Some(shared) = bridge::shared_multica_state(&self.app) else {
            return false;
        };
        let Ok(state) = shared.try_lock() else {
            return false;
        };
        if state.auth_invalidated {
            return false;
        }
        state
            .runtime_ids
            .get(&target.scope.workspace_id)
            .is_some_and(|registration| {
                registration.runtime_id == target.scope.runtime_id
                    && registration.has_capability(RUNTIME_TASK_DELIVERY_V1)
            })
    }

    fn claim_queued(&self, target: &Target) -> Option<Claim> {
        if !self.ready(target) {
            return None;
        }
        // Bind the claim to the registration instance that initiated the claim;
        // a confirmed replacement during the request must not adopt the old
        // instance's token. A transient lock contention keeps the pre-claim
        // binding so later checks still fail closed if the instance changed.
        let registration_id = match self.registration_status(target) {
            RegistrationStatus::Active(id) => id,
            RegistrationStatus::Mismatch | RegistrationStatus::Unavailable => return None,
        };
        let client = self.client()?;
        let task = match tauri::async_runtime::block_on(
            client.daemon_claim_task(&target.scope.runtime_id, &target.remote_task_id),
        ) {
            Ok(Some(task)) => task,
            Ok(None) | Err(_) => return None,
        };
        let now = Instant::now();
        let (claim, mut stored) = match map_claim(target, task, now, CLAIM_TTL) {
            Ok(mapped) => mapped,
            Err(_) => {
                let _ = tauri::async_runtime::block_on(
                    client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
                );
                return None;
            }
        };
        match self.registration_status(target) {
            RegistrationStatus::Active(current) if current == registration_id => {}
            RegistrationStatus::Mismatch | RegistrationStatus::Active(_) => {
                let _ = tauri::async_runtime::block_on(
                    client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
                );
                return None;
            }
            RegistrationStatus::Unavailable => {}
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
            Some(claim)
        } else {
            let _ = tauri::async_runtime::block_on(
                client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
            );
            None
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
            Ok(()) => true,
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
            Ok(()) => {}
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                return false;
            }
            Err(RegistrationError::Unavailable) => return false,
        }
        let Some(client) = self.client() else {
            self.remove_claim(target);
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
            Ok(()) => {}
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
        let Some(client) = self.client() else {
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

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        let key = TokenKey::from_target(target);
        let (token, issue_id, registration_id) = {
            let Ok(mut table) = self.claims.lock() else {
                return SubmissionReply::Unknown;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return SubmissionReply::Unknown;
            };
            if !started_task_matches(stored, target, request.task) {
                table.remove(&key);
                return SubmissionReply::Unknown;
            }
            (
                stored.token.clone(),
                stored.issue_id.clone(),
                stored.registration_id.clone(),
            )
        };
        match self.registration_check(target, &registration_id) {
            Ok(()) => {}
            Err(RegistrationError::Mismatch) => {
                self.remove_claim(target);
                return SubmissionReply::Unknown;
            }
            // Transient inability to observe the current registration must not
            // discard a still-valid claim; nothing was sent, so report Unknown.
            Err(RegistrationError::Unavailable) => return SubmissionReply::Unknown,
        }
        // Local preflight refusals and non-Accepted replies keep the in-memory
        // claim (direction 1) so a same-process manual continuation can retry.
        let Some(mut body) = map_submission(request.delivery) else {
            return SubmissionReply::Unknown;
        };
        // An empty node id would rely on the caller having exactly one active node.
        body.set_node_id(&request.task.flow_node_id);
        let Some(client) = self.client() else {
            return SubmissionReply::Unknown;
        };
        let task_client = client.with_token(token);
        let workspace_id = &request.task.owner.workspace_id;
        let mut retries = 0;
        let written = loop {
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
            if written.outcome != DaemonWriteOutcome::LockTimeout
                || retries >= LOCK_TIMEOUT_MAX_RETRIES
            {
                break written;
            }
            std::thread::sleep(Duration::from_millis(
                LOCK_TIMEOUT_RETRY_BASE_MS * (1u64 << retries),
            ));
            retries += 1;
        };
        let outcome = written.outcome;
        // F5: an accepted pass or fail is compared with the issue snapshot the server
        // answered with. Only recorded: it changes neither the reply nor a stored row.
        if outcome == DaemonWriteOutcome::Accepted {
            let conclusion = match &body {
                SubmissionBody::Complete(_) => Some(Conclusion::Pass),
                SubmissionBody::RoundFail(_) => Some(Conclusion::Fail),
                // A blocked round stays with its executor; there is nothing to compare.
                SubmissionBody::Blocked(_) => None,
            };
            if let Some(conclusion) = conclusion {
                let check = check_conclusion(
                    written.body.as_deref(),
                    &request.task.flow_node_id,
                    request.task.flow_round,
                    conclusion,
                );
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
        if outcome == DaemonWriteOutcome::AnchorMismatch {
            // T was replaced by a new task; the old task token is no longer a
            // viable same-process authority for manual follow-up.
            self.remove_claim(target);
            return SubmissionReply::Rejected;
        }
        let reply = submission_reply(outcome);
        if !retain_claim_after_send(reply) {
            self.remove_claim(target);
        }
        // A blocked round stays with its executor until the block clears. Ending the task
        // releases this runtime; the server then dispatches a new task when the round resumes.
        if outcome == DaemonWriteOutcome::Accepted && matches!(body, SubmissionBody::Blocked(_)) {
            let released =
                tauri::async_runtime::block_on(client.daemon_complete_task(&target.remote_task_id));
            tracing::info!(task = %target.remote_task_id, ?released, "multica blocked task released");
        }
        reply
    }

    fn verify(
        &self,
        target: &Target,
        request: VerificationRequest<'_>,
    ) -> Result<VerificationEvidence, VerificationError> {
        let (task_client, issue_id) = match self.started_task_client(target, request.task) {
            Ok(value) => value,
            Err(_) => return Err(VerificationError::Unavailable),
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
            Ok(value) => value,
            Err(TaskClientFailure::Unavailable) => return UploadReply::Unknown,
            Err(TaskClientFailure::Refused) => return UploadReply::Rejected,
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
        // F4: what the server answered for the filed attachment. The download link is
        // logged here only; an undeclared server answers with a short-lived signed URL.
        if let UploadFileOutcome::Confirmed(uploaded) = &outcome {
            tracing::debug!(
                code = "multica.upload_confirmed",
                task = %target.remote_task_id,
                field = %field,
                attachment = %uploaded.id,
                markdown_url = ?uploaded.markdown_url,
                download_url = ?uploaded.download_url,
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
            Ok(value) => value,
            Err(TaskClientFailure::Unavailable) => return CreateDefectReply::Unknown,
            Err(TaskClientFailure::Refused) => return CreateDefectReply::Rejected,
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

    fn release(&self, target: &Target) -> bool {
        self.remove_claim(target);
        let Some(client) = self.client() else {
            return false;
        };
        let outcome = tauri::async_runtime::block_on(
            client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
        );
        matches!(outcome, DaemonWriteOutcome::Accepted)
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
