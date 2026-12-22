//! Production `Gateway` backed by the Multica daemon/task-token HTTP contract
//! (2026-12-22 contract reply sections 1.2-1.4).
//!
//! The gateway never caches the user PAT: every operation reads the current
//! desktop configuration. Task tokens (`mat_`) are only kept in memory in a
//! bounded, expiring table keyed by the full remote execution scope and are
//! never logged, printed in errors or copied into claims/VM models.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gold_band::{
    app::multica_task::{Claim, Gateway, Target},
    config::RuntimeConfig,
    multica_delivery::{
        BlockCategory, Delivery, DeliveryFields, FieldValue,
        local::{DeliveryTask, SubmissionReply, SubmissionRequest},
    },
    runtime::RunState,
};
use tauri::{AppHandle, Manager, Runtime};

use crate::{
    multica::{
        bridge,
        client::{
            BlockIssueBody, DaemonTask, DaemonWriteOutcome, FlowCompleteBody, FlowRoundFailBody,
            MulticaClient, RUNTIME_TASK_DELIVERY_V1,
        },
        config::{get_pat, multica_base_url, multica_settings},
        state::RuntimeRegistration,
    },
    state::DesktopState,
};

/// Server-side `mat_` task-token lifetime (contract reply 1.2.3: 24h).
pub(super) const CLAIM_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// In-memory upper bound for claimed-but-not-yet-finalized tasks.
pub(super) const CLAIM_CAPACITY: usize = 256;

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
    pub(super) issue_id: String,
    pub(super) agent_id: String,
    pub(super) flow_run_id: String,
    pub(super) flow_node_id: String,
    pub(super) flow_round: u32,
    pub(super) schema: Option<Vec<u8>>,
    pub(super) registered: Option<RegisteredMapping>,
    pub(super) expires_at: Instant,
}

impl fmt::Debug for StoredClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredClaim")
            .field("token", &"<redacted>")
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
        self.entries.retain(|_, claim| now < claim.expires_at);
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
            if let Some(victim) = victim {
                self.entries.remove(&victim);
            }
        }
        self.entries.insert(key, claim);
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
        self.entries.remove(key)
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
    };
    let stored = StoredClaim {
        token,
        issue_id,
        agent_id,
        flow_run_id,
        flow_node_id,
        flow_round: round,
        schema,
        registered: None,
        expires_at: now + ttl,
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
        FieldValue::Text(text) | FieldValue::File(text) | FieldValue::Material(text) => {
            serde_json::Value::String(text.clone())
        }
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

/// Pure delivery → conclusion body mapping. A fail with unregistered local
/// defects must never be submitted (the store clears defects before sending).
pub(super) fn map_submission(delivery: &Delivery) -> Option<SubmissionBody> {
    match delivery {
        Delivery::Pass { fields, note } => Some(SubmissionBody::Complete(FlowCompleteBody {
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
        DaemonWriteOutcome::Rejected => SubmissionReply::Rejected,
        DaemonWriteOutcome::Unknown => SubmissionReply::Unknown,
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
}

impl<R: Runtime> Gateway for HttpGateway<R> {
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
        let client = self.client()?;
        let task = match tauri::async_runtime::block_on(
            client.daemon_claim_task(&target.scope.runtime_id, &target.remote_task_id),
        ) {
            Ok(Some(task)) => task,
            Ok(None) | Err(_) => return None,
        };
        let now = Instant::now();
        let (claim, stored) = match map_claim(target, task, now, CLAIM_TTL) {
            Ok(mapped) => mapped,
            Err(_) => {
                let _ = tauri::async_runtime::block_on(
                    client.daemon_release_task(&target.scope.runtime_id, &target.remote_task_id),
                );
                return None;
            }
        };
        let key = TokenKey::from_target(target);
        let inserted = match self.claims.lock() {
            Ok(mut table) => {
                table.insert(key, stored, now);
                true
            }
            Err(_) => false,
        };
        if inserted {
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
        let Ok(mut table) = self.claims.lock() else {
            return false;
        };
        let Some(stored) = table.get_mut(&key, Instant::now()) else {
            return false;
        };
        apply_registration(stored, target, task)
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        let key = TokenKey::from_target(target);
        {
            let Ok(mut table) = self.claims.lock() else {
                return false;
            };
            let Some(stored) = table.get_mut(&key, Instant::now()) else {
                return false;
            };
            if !started_task_matches(stored, target, task) {
                return false;
            }
        }
        let Some(client) = self.client() else {
            self.remove_claim(target);
            return false;
        };
        let outcome = tauri::async_runtime::block_on(
            client.daemon_start_task(&target.scope.runtime_id, &target.remote_task_id),
        );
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
            StartAction::Confirmed => true,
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

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        let key = TokenKey::from_target(target);
        let Ok(mut table) = self.claims.lock() else {
            return false;
        };
        let Some(stored) = table.get_mut(&key, Instant::now()) else {
            return false;
        };
        started_task_matches(stored, target, task) && stored.schema.as_deref() == schema
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        let key = TokenKey::from_target(target);
        let (token, issue_id) = {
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
            (stored.token.clone(), stored.issue_id.clone())
        };
        let Some(body) = map_submission(request.delivery) else {
            self.remove_claim(target);
            return SubmissionReply::Unknown;
        };
        let Some(client) = self.client() else {
            self.remove_claim(target);
            return SubmissionReply::Unknown;
        };
        let task_client = client.with_token(token);
        let outcome = match body {
            SubmissionBody::Complete(body) => {
                tauri::async_runtime::block_on(task_client.flow_complete(&issue_id, &body))
            }
            SubmissionBody::RoundFail(body) => {
                tauri::async_runtime::block_on(task_client.flow_round_conclusion(&issue_id, &body))
            }
            SubmissionBody::Blocked(body) => {
                tauri::async_runtime::block_on(task_client.update_issue_blocked(&issue_id, &body))
            }
        };
        self.remove_claim(target);
        submission_reply(outcome)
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
