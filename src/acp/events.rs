use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{CreateElicitationRequest, ElicitationScope};
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use crate::acp::control::AcpRuntimeControlCursor;
use crate::acp::ownership::{self, AttemptLease};
use crate::provider::{ConversationPromptInput, UserPromptQuote};
use crate::runtime_error::{
    RuntimeErrorDomain, RuntimeErrorInfo, manual_runtime_error_info, normalize_runtime_error,
};
use crate::storage::{
    append_jsonl, append_jsonl_lines_flushed_unlocked, atomic_write_file, ensure_parent_dir,
    read_json, with_jsonl_file_lock, write_json,
};

const AGENT_TRANSCRIPT_META_KEY: &str = "agentTranscript";
const CLAUDE_CODE_META_KEY: &str = "claudeCode";
const CLAUDE_AGENT_TOOL_NAMES: [&str; 2] = ["agent", "task"];
pub(crate) const ACP_TURN_EXECUTION_FAILED_CODE: &str = "acp.turn-execution-failed";

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentMeta {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub mime_type: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionMetadata {
    pub adapter_id: String,
    pub adapter_display_name: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub availability: AcpSessionAvailability,
    #[serde(default)]
    pub latest_turn_status: AcpLatestTurnStatus,
    /// Monotonic ownership generation for the ACP lifecycle facet. This is
    /// intentionally independent from timeline item, runtime and prompt-queue
    /// revisions. It only advances when lifecycle ownership changes or a turn
    /// reaches its terminal state, so an executor can use it as a CAS token.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub acp_revision: u64,
    /// Stable logical turn identity used to reject a late non-terminal update
    /// for a turn that has already reached a terminal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_event_id: Option<String>,
    #[serde(default)]
    pub live_turn_activity: AcpLiveTurnActivity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_operation_id: Option<String>,
    pub restored: bool,
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error: Option<RuntimeErrorInfo>,
    pub capabilities: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modes: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Value>,
    /// Last observed thought_level / model_config catalogs keyed by model id
    /// for this session. Used when set_config_option(model) omits configOptions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_bound_catalogs: BTreeMap<String, Value>,
    /// Time when this session last observed a model/mode/config-option catalog
    /// from the ACP provider. Catalog freshness must not be inferred from the
    /// session's general `updated_at`, which also changes for ordinary turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_catalog_observed_at: Option<String>,
    /// A newer successful Doctor catalog selected by the user must be checked
    /// against this concrete session before its override is applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_catalog_refresh_required_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode_override: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_accept: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config_option_overrides: BTreeMap<String, String>,
    /// Last applied thought_level / model_config overrides keyed by model id
    /// for this session. In-session model switches restore the leaving model's
    /// map; Mini rollback must not overwrite Grok's slot. Not Direct/home memory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_bound_overrides: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    /// Retry lifecycle of the latest logical prompt. Unlike session activity,
    /// this survives terminal session status so a rebuilt provider runtime can
    /// continue the same user turn without scanning the timeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_retry: Option<AcpPromptRetryState>,
    /// Latest invocation-level Runtime/NonRuntime transition. This lives in
    /// existing ACP session metadata so terminal snapshot rewrites preserve
    /// the one-time suspension-context cursor without a new state file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_control: Option<AcpRuntimeControlCursor>,
    /// Negative cache for legacy attempts without Runtime control metadata.
    /// Once set, ordinary conversation turns never rescan the full timeline.
    #[serde(default, skip_serializing_if = "is_false")]
    pub runtime_control_timeline_scan_complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// Cumulative token usage across every prompt turn in this ACP attempt.
    /// The legacy fields above remain the latest prompt snapshot for metrics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_cached_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_cached_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<AcpSessionTiming>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AcpSessionAvailability {
    Established,
    Restorable,
    #[default]
    Unavailable,
    Closing,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AcpLatestTurnStatus {
    #[default]
    None,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AcpLiveTurnActivity {
    #[default]
    Idle,
    Starting,
    Accepted,
    Running,
    CancelRequested,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpLifecycleHeader {
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_event_id: Option<String>,
    pub availability: AcpSessionAvailability,
    pub live_turn_activity: AcpLiveTurnActivity,
    pub latest_turn_status: AcpLatestTurnStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error: Option<RuntimeErrorInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptSubmission {
    pub turn_id: String,
    pub operation_id: String,
    pub adapter_id: String,
    pub adapter_display_name: String,
    pub cwd: String,
    pub input: ConversationPromptInput,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_paths: Vec<String>,
    pub admitted_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTurnAdmission {
    Started(AcpLifecycleHeader),
    ExistingActive(AcpLifecycleHeader),
    ExistingTerminal(AcpLifecycleHeader),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpLifecycleOwner {
    pub turn_id: String,
    pub operation_id: String,
    pub revision: u64,
}

impl AcpLifecycleOwner {
    fn matches_header(&self, current: &AcpLifecycleHeader) -> bool {
        current.turn_id.as_ref() == Some(&self.turn_id)
            && current.operation_id.as_ref() == Some(&self.operation_id)
            && current.revision == self.revision
    }
}

/// An exited execution observed in this process, not a committed lifecycle revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpExecutionError {
    pub owner: AcpLifecycleOwner,
    pub error: RuntimeErrorInfo,
}

/// A generic update can precede persistence. Only the successful settlement
/// carries the original execution claim across the worker handoff.
pub enum AcpPromptSessionUpdate {
    Changed,
    FailureCommitted(AcpLifecycleOwner),
}

/// Owns the terminal settlement fallback for one claimed provider turn.
///
/// Admission and terminal settlement use the same durable owner/CAS tuple, so
/// a late Drop from an older executor can only become a no-op after a newer
/// turn has taken over. Keeping this guard at the shared client boundary makes
/// Direct and provider-orchestrated prompts obey the same failure contract.
pub(crate) struct AcpLifecycleTerminalGuard<'a> {
    path: Utf8PathBuf,
    owner: AcpLifecycleOwner,
    armed: bool,
    notification: Option<&'a dyn Fn(AcpPromptSessionUpdate) -> Result<()>>,
}

impl<'a> AcpLifecycleTerminalGuard<'a> {
    pub(crate) fn new(path: Utf8PathBuf, owner: AcpLifecycleOwner) -> Self {
        Self {
            path,
            owner,
            armed: true,
            notification: None,
        }
    }

    pub(crate) fn with_notification(
        mut self,
        notification: Option<&'a dyn Fn(AcpPromptSessionUpdate) -> Result<()>>,
    ) -> Self {
        self.notification = notification;
        self
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }

    fn notify(&self, update: AcpPromptSessionUpdate) {
        if let Some(notify) = self.notification {
            let _ = notify(update);
        }
    }

    fn settle_failure(&mut self, info: &RuntimeErrorInfo) -> Result<()> {
        if observe_session_execution_error(&self.path, &self.owner, info) {
            self.notify(AcpPromptSessionUpdate::Changed);
        }
        let terminal =
            persist_session_turn_failure_owned(&self.path, &self.owner, info, &current_timestamp());
        self.disarm();
        release_session_execution(&self.path, &self.owner);
        // The successor may replace the snapshot as soon as the CAS returns.
        // Preserve generic notifications even when Stop won or the write failed.
        self.notify(match &terminal {
            Ok(Some(header)) if header.latest_turn_status == AcpLatestTurnStatus::Failed => {
                AcpPromptSessionUpdate::FailureCommitted(self.owner.clone())
            }
            _ => AcpPromptSessionUpdate::Changed,
        });
        terminal.map(drop)
    }

    pub(crate) fn execute<T>(&mut self, execute: impl FnOnce() -> Result<T>) -> Result<T> {
        let result = execute();
        if let Err(error) = &result {
            let mut info = normalize_runtime_error(error);
            if let Err(persistence_error) = self.settle_failure(&info) {
                tracing::error!(path = %self.path, error = %persistence_error, "ACP terminal persistence failed");
                info.diagnostic.push_str(&format!(
                    "\nACP terminal persistence failed: {persistence_error:#}"
                ));
                return Err(crate::runtime_error::runtime_error(info));
            }
        } else {
            self.disarm();
            release_session_execution(&self.path, &self.owner);
        }
        result
    }
}

impl Drop for AcpLifecycleTerminalGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let error = placeholder_turn_execution_error("");
        if let Err(error) = self.settle_failure(&error) {
            tracing::error!(path = %self.path, %error, "ACP abandoned turn settlement failed");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpStopRequestOutcome {
    pub lifecycle: AcpLifecycleHeader,
    /// Set only when this invocation durably acquired cancellation ownership.
    /// A duplicate stop or a terminal/no-op stop must not dispatch provider
    /// cancellation for the header's historical turn.
    pub owner: Option<AcpLifecycleOwner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTurnExecutionClaim {
    Claimed(AcpLifecycleOwner),
    AlreadySettled(AcpLifecycleHeader),
    Stale,
}

impl AcpTurnAdmission {
    pub fn header(&self) -> &AcpLifecycleHeader {
        match self {
            Self::Started(header)
            | Self::ExistingActive(header)
            | Self::ExistingTerminal(header) => header,
        }
    }

    pub fn into_header(self) -> AcpLifecycleHeader {
        match self {
            Self::Started(header)
            | Self::ExistingActive(header)
            | Self::ExistingTerminal(header) => header,
        }
    }

    pub fn started(&self) -> bool {
        matches!(self, Self::Started(_))
    }
}

/// Durable retry identity for the latest logical prompt turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptRetryState {
    pub prompt_id: String,
    pub retry_attempt: u32,
    /// Canonical timeline identity of this logical prompt. Provider runtime
    /// retries upsert this event instead of appending another user bubble.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_event_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_event_timestamp: Option<String>,
    /// Hidden repair prompts can reuse a visible promptId, but they are a
    /// different lifecycle and must never overwrite the visible user event.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden_from_chat: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRawFrame {
    pub timestamp: String,
    pub direction: String,
    pub frame: Value,
}

/// Preserve durable tool-call evidence across provider revisions. Providers
/// commonly send input and diff content before a terminal status-only update;
/// the terminal revision must not erase fields that it does not replace.
pub fn merge_tool_revision_raw(incoming: &mut Value, previous: &Value) {
    // Codex streams terminal output through metadata and no longer repeats the
    // complete output at completion. Materialize it in the existing detail field.
    let terminal_delta = incoming
        .pointer("/_meta/terminal_output_delta/data")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(delta) = terminal_delta {
        const MAX_TERMINAL_OUTPUT_CHARS: usize = 256_000;
        let previous_output = previous
            .pointer("/rawOutput/formatted_output")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut output: String = previous_output
            .chars()
            .take(MAX_TERMINAL_OUTPUT_CHARS)
            .collect();
        let remaining = MAX_TERMINAL_OUTPUT_CHARS.saturating_sub(output.chars().count());
        output.extend(delta.chars().take(remaining));
        if previous_output.chars().count() > MAX_TERMINAL_OUTPUT_CHARS
            || delta.chars().count() > remaining
        {
            output.push('…');
        }
        incoming["rawOutput"] = serde_json::json!({"formatted_output": output});
    }
    let (Some(incoming_object), Some(previous_object)) =
        (incoming.as_object_mut(), previous.as_object())
    else {
        return;
    };
    for key in [
        "title",
        "kind",
        "status",
        "rawInput",
        "rawOutput",
        "content",
        "locations",
    ] {
        merge_missing_json_field(incoming_object, previous_object, key);
    }
    if let Some(previous_tool_call) = previous_object.get("toolCall").and_then(Value::as_object) {
        let incoming_tool_call = incoming_object
            .entry("toolCall")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(incoming_tool_call) = incoming_tool_call.as_object_mut() {
            for key in [
                "title",
                "kind",
                "status",
                "rawInput",
                "rawOutput",
                "content",
                "locations",
            ] {
                merge_missing_json_field(incoming_tool_call, previous_tool_call, key);
            }
        }
    }
}

fn merge_missing_json_field(
    incoming: &mut serde_json::Map<String, Value>,
    previous: &serde_json::Map<String, Value>,
    key: &str,
) {
    if incoming.contains_key(key) {
        return;
    }
    if let Some(previous_value) = previous.get(key) {
        incoming.insert(key.to_string(), previous_value.clone());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDiagnostic {
    pub timestamp: String,
    pub level: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUiEvent {
    pub id: String,
    pub seq: u64,
    pub timestamp: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<AcpTimingPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTriggerPayload {
    pub project_id: String,
    pub scheduled_task_id: String,
    pub occurrence_id: String,
    pub trigger_kind: crate::scheduler::occurrence::OccurrenceTriggerKind,
    pub scheduled_at: Option<String>,
    pub accepted_at: String,
    pub instruction_summary: String,
    pub content_fingerprint: String,
    pub links: crate::scheduler::occurrence::OccurrenceLinks,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentTranscriptRelation {
    #[serde(default, skip_serializing_if = "is_false")]
    pub agent_launch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_tool_call_id: Option<String>,
}

impl AgentTranscriptRelation {
    fn is_empty(&self) -> bool {
        !self.agent_launch && self.tool_name.is_none() && self.parent_tool_call_id.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpTimingPatch {
    pub session_elapsed_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_last_activity_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_wait_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_wait_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    pub paused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Exact runtime accumulator state used to restore timing without
    /// replaying the complete timeline. Older patches omit this field and
    /// continue to use the legacy projection as a read-only fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_snapshot: Option<AcpTimingStateSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpTimingStateSnapshot {
    pub elapsed_seconds: u64,
    pub active_turn_started_at: Option<u64>,
    pub active_turn_last_activity_at: Option<u64>,
    pub revision: Option<u64>,
    pub saw_turn: bool,
    pub pending_permission_ids: Vec<String>,
    pub pending_elicitation_ids: Vec<String>,
    pub user_wait_started_at: Option<u64>,
    pub user_wait_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_last_activity_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_running_tool_ids: Vec<String>,
}

/// Silence longer than this between Agent updates delivered outside a user
/// prompt ends a background work segment, unless a tool is still running.
/// Matches the default background activity window of retained Direct sessions.
pub const BACKGROUND_TIMING_IDLE_GAP_SECS: u64 = 10;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionTiming {
    pub session_elapsed_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_last_activity_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_wait_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_wait_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    pub paused: bool,
}

#[derive(Debug, Default, Clone)]
pub struct AcpTimingState {
    elapsed_seconds: u64,
    active_turn_started_at: Option<u64>,
    active_turn_last_activity_at: Option<u64>,
    revision: Option<u64>,
    saw_turn: bool,
    pending_permission_ids: HashSet<String>,
    pending_elicitation_ids: HashSet<String>,
    user_wait_started_at: Option<u64>,
    user_wait_seconds: u64,
    /// Agent work delivered outside a user prompt (Direct background wake).
    /// It is timed as its own segment; it never extends the prompt turn.
    background_started_at: Option<u64>,
    background_last_activity_at: Option<u64>,
    background_running_tool_ids: HashSet<String>,
}

impl AcpTimingState {
    pub fn state_snapshot(&self) -> AcpTimingStateSnapshot {
        let mut pending_permission_ids = self
            .pending_permission_ids
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        pending_permission_ids.sort();
        let mut pending_elicitation_ids = self
            .pending_elicitation_ids
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        pending_elicitation_ids.sort();
        let mut background_running_tool_ids = self
            .background_running_tool_ids
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        background_running_tool_ids.sort();
        AcpTimingStateSnapshot {
            background_started_at: self.background_started_at,
            background_last_activity_at: self.background_last_activity_at,
            background_running_tool_ids,
            elapsed_seconds: self.elapsed_seconds,
            active_turn_started_at: self.active_turn_started_at,
            active_turn_last_activity_at: self.active_turn_last_activity_at,
            revision: self.revision,
            saw_turn: self.saw_turn,
            pending_permission_ids,
            pending_elicitation_ids,
            user_wait_started_at: self.user_wait_started_at,
            user_wait_seconds: self.user_wait_seconds,
        }
    }

    pub fn from_state_snapshot(snapshot: AcpTimingStateSnapshot) -> Self {
        Self {
            elapsed_seconds: snapshot.elapsed_seconds,
            active_turn_started_at: snapshot.active_turn_started_at,
            active_turn_last_activity_at: snapshot.active_turn_last_activity_at,
            revision: snapshot.revision,
            saw_turn: snapshot.saw_turn,
            pending_permission_ids: snapshot.pending_permission_ids.into_iter().collect(),
            pending_elicitation_ids: snapshot.pending_elicitation_ids.into_iter().collect(),
            user_wait_started_at: snapshot.user_wait_started_at,
            user_wait_seconds: snapshot.user_wait_seconds,
            background_started_at: snapshot.background_started_at,
            background_last_activity_at: snapshot.background_last_activity_at,
            background_running_tool_ids: snapshot.background_running_tool_ids.into_iter().collect(),
        }
    }

    pub fn from_timeline_items(items: impl IntoIterator<Item = AcpUiEvent>) -> Self {
        let mut state = Self::default();
        let mut items = items.into_iter().collect::<Vec<_>>();
        items.sort_by_key(|item| item.started_seq.unwrap_or(item.seq));
        for item in &items {
            state.observe_event(item);
        }
        state
    }

    pub fn from_timeline_item_refs<'a>(items: impl IntoIterator<Item = &'a AcpUiEvent>) -> Self {
        let mut state = Self::default();
        let mut items = items.into_iter().collect::<Vec<_>>();
        items.sort_by_key(|item| item.started_seq.unwrap_or(item.seq));
        for item in items {
            state.observe_event(item);
        }
        state
    }

    pub fn observe_event(&mut self, event: &AcpUiEvent) {
        self.revision = Some(
            self.revision
                .unwrap_or_default()
                .max(timing_revision_for_event(event)),
        );
        if is_gold_band_user_prompt_event(event) {
            self.close_background_segment();
            self.elapsed_seconds = self
                .elapsed_seconds
                .saturating_add(self.finish_current_turn(false, None));
            self.active_turn_started_at = parse_epoch_timestamp(&event.timestamp);
            self.active_turn_last_activity_at = None;
            self.pending_permission_ids.clear();
            self.pending_elicitation_ids.clear();
            self.user_wait_started_at = None;
            self.user_wait_seconds = 0;
            self.saw_turn = self.active_turn_started_at.is_some();
            return;
        }
        if is_background_cancel_marker(event) {
            self.close_background_segment();
            return;
        }
        if is_background_delivery_event(event) {
            self.observe_background_event(event);
            return;
        }
        if self.active_turn_started_at.is_none() {
            return;
        }
        let Some(timestamp) = parse_epoch_timestamp(&event.timestamp) else {
            return;
        };
        self.observe_permission_event(event, timestamp);
        self.observe_elicitation_event(event, timestamp);
        if is_session_elapsed_progress_event(event) {
            let activity_at = event_activity_epoch(event).unwrap_or(timestamp);
            self.active_turn_last_activity_at = Some(
                self.active_turn_last_activity_at
                    .map_or(activity_at, |last| last.max(activity_at)),
            );
        }
    }

    pub fn patch_at(&self, now: u64, reason: impl Into<String>) -> Option<AcpTimingPatch> {
        self.patch_at_with_revision(
            now,
            reason,
            self.revision,
            Some(format_epoch_timestamp(now)),
        )
    }

    pub fn patch_at_with_revision(
        &self,
        now: u64,
        reason: impl Into<String>,
        revision: Option<u64>,
        observed_at: Option<String>,
    ) -> Option<AcpTimingPatch> {
        self.snapshot_at_with_revision(true, Some(now), revision, observed_at)
            .map(|snapshot| AcpTimingPatch {
                session_elapsed_seconds: snapshot.session_elapsed_seconds,
                revision: snapshot.revision,
                observed_at: snapshot.observed_at,
                active_turn_started_at: snapshot.active_turn_started_at,
                active_turn_last_activity_at: snapshot.active_turn_last_activity_at,
                permission_wait_started_at: snapshot.permission_wait_started_at,
                user_wait_started_at: snapshot.user_wait_started_at,
                wait_reason: snapshot.wait_reason,
                paused: snapshot.paused,
                reason: Some(reason.into()),
                state_snapshot: Some(self.state_snapshot()),
            })
    }

    pub fn snapshot(&self, session_active: bool) -> Option<AcpSessionTiming> {
        self.snapshot_at(session_active, None)
    }

    pub fn terminal_snapshot(&self) -> Option<AcpSessionTiming> {
        self.terminal_snapshot_at(None)
    }

    pub fn snapshot_at(&self, session_active: bool, now: Option<u64>) -> Option<AcpSessionTiming> {
        self.snapshot_at_with_revision(
            session_active,
            now,
            self.revision,
            now.map(format_epoch_timestamp),
        )
    }

    pub fn snapshot_at_with_revision(
        &self,
        session_active: bool,
        now: Option<u64>,
        revision: Option<u64>,
        observed_at: Option<String>,
    ) -> Option<AcpSessionTiming> {
        if !self.saw_turn {
            return None;
        }
        let paused = self.user_wait_started_at.is_some();
        let anchor = if session_active {
            if paused {
                self.user_wait_started_at
                    .or(self.active_turn_last_activity_at)
                    .or(self.active_turn_started_at)
            } else {
                Some(now.unwrap_or_else(current_epoch_seconds))
            }
        } else {
            None
        };
        let current_turn_elapsed_seconds = if session_active {
            self.finish_current_turn(true, anchor)
        } else {
            self.finish_current_turn(false, None)
        };
        let background_elapsed_seconds =
            self.background_segment_seconds(if session_active { now } else { None });
        let session_elapsed_seconds = self
            .elapsed_seconds
            .saturating_add(current_turn_elapsed_seconds)
            .saturating_add(background_elapsed_seconds);
        Some(AcpSessionTiming {
            session_elapsed_seconds,
            revision,
            observed_at,
            active_turn_started_at: session_active
                .then_some(self.active_turn_started_at)
                .flatten()
                .map(format_epoch_timestamp),
            active_turn_last_activity_at: anchor.map(format_epoch_timestamp),
            permission_wait_started_at: self
                .user_wait_started_at
                .filter(|_| !self.pending_permission_ids.is_empty())
                .map(format_epoch_timestamp),
            user_wait_started_at: self.user_wait_started_at.map(format_epoch_timestamp),
            wait_reason: self.wait_reason().map(str::to_string),
            paused: paused || !session_active,
        })
    }

    pub fn terminal_snapshot_at(&self, now: Option<u64>) -> Option<AcpSessionTiming> {
        self.terminal_snapshot_at_with_revision(now, self.revision, now.map(format_epoch_timestamp))
    }

    pub fn terminal_snapshot_at_with_revision(
        &self,
        now: Option<u64>,
        revision: Option<u64>,
        observed_at: Option<String>,
    ) -> Option<AcpSessionTiming> {
        let mut snapshot = self.snapshot_at_with_revision(true, now, revision, observed_at)?;
        snapshot.active_turn_started_at = None;
        snapshot.active_turn_last_activity_at = None;
        snapshot.permission_wait_started_at = None;
        snapshot.user_wait_started_at = None;
        snapshot.wait_reason = None;
        snapshot.paused = true;
        Some(snapshot)
    }

    fn finish_current_turn(&self, session_active: bool, now: Option<u64>) -> u64 {
        let Some(started_at) = self.active_turn_started_at else {
            return 0;
        };
        let end_at = if session_active {
            now.unwrap_or_else(current_epoch_seconds)
        } else {
            self.active_turn_last_activity_at.unwrap_or(started_at)
        };
        let base_elapsed = end_at.saturating_sub(started_at);
        base_elapsed.saturating_sub(
            self.user_wait_seconds
                .saturating_add(self.open_user_wait(end_at)),
        )
    }

    fn open_user_wait(&self, end_at: u64) -> u64 {
        self.user_wait_started_at
            .map(|started_at| end_at.saturating_sub(started_at))
            .unwrap_or_default()
    }

    fn observe_background_event(&mut self, event: &AcpUiEvent) {
        if !self.saw_turn || !is_session_elapsed_progress_event(event) {
            return;
        }
        let Some(timestamp) = event_activity_epoch(event) else {
            return;
        };
        // Delivery outside a user prompt proves that prompt already ended at
        // its own last activity; later work must not stretch it.
        self.close_prompt_turn();
        let running_tool = !self.background_running_tool_ids.is_empty();
        match self.background_last_activity_at {
            Some(last)
                if running_tool
                    || timestamp.saturating_sub(last) <= BACKGROUND_TIMING_IDLE_GAP_SECS =>
            {
                self.background_last_activity_at = Some(last.max(timestamp));
            }
            _ => {
                self.close_background_segment();
                self.background_started_at = Some(timestamp);
                self.background_last_activity_at = Some(timestamp);
            }
        }
        if let Some(tool_call_id) = event.tool_call_id.as_deref()
            && matches!(event.kind.as_str(), "toolCall" | "toolCallUpdate")
        {
            if event.status.as_deref() == Some("in_progress") {
                self.background_running_tool_ids
                    .insert(tool_call_id.to_string());
            } else {
                self.background_running_tool_ids.remove(tool_call_id);
            }
        }
    }

    fn close_prompt_turn(&mut self) {
        if self.active_turn_started_at.is_none() {
            return;
        }
        self.elapsed_seconds = self
            .elapsed_seconds
            .saturating_add(self.finish_current_turn(false, None));
        self.active_turn_started_at = None;
        self.active_turn_last_activity_at = None;
        self.pending_permission_ids.clear();
        self.pending_elicitation_ids.clear();
        self.user_wait_started_at = None;
        self.user_wait_seconds = 0;
    }

    fn background_segment_seconds(&self, now: Option<u64>) -> u64 {
        let (Some(started_at), Some(last)) =
            (self.background_started_at, self.background_last_activity_at)
        else {
            return 0;
        };
        // A running tool is still work even when the provider is silent.
        let end_at = match now {
            Some(now) if !self.background_running_tool_ids.is_empty() => last.max(now),
            _ => last,
        };
        end_at.saturating_sub(started_at)
    }

    fn close_background_segment(&mut self) {
        self.elapsed_seconds = self
            .elapsed_seconds
            .saturating_add(self.background_segment_seconds(None));
        self.background_started_at = None;
        self.background_last_activity_at = None;
        self.background_running_tool_ids.clear();
    }

    fn observe_permission_event(&mut self, event: &AcpUiEvent, timestamp: u64) {
        if event.kind != "permissionRequest" {
            return;
        }
        let is_pending = event
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("pending"));
        let request_id = canonical_permission_request_id(event);
        if is_pending {
            let was_waiting = self.is_waiting_for_user();
            if self.pending_permission_ids.insert(request_id) && !was_waiting {
                self.user_wait_started_at = Some(timestamp);
            }
            return;
        }
        if !self.pending_permission_ids.remove(&request_id) {
            if let Some(started_at) = compacted_wait_started_at(event, timestamp) {
                self.add_closed_user_wait(started_at, timestamp);
            }
            return;
        }
        self.close_user_wait_if_idle(timestamp);
    }

    fn observe_elicitation_event(&mut self, event: &AcpUiEvent, timestamp: u64) {
        match event.kind.as_str() {
            "elicitationRequest"
                if event
                    .status
                    .as_deref()
                    .is_some_and(|status| status.eq_ignore_ascii_case("pending")) =>
            {
                let was_waiting = self.is_waiting_for_user();
                if self.pending_elicitation_ids.insert(event.id.clone()) && !was_waiting {
                    self.user_wait_started_at = Some(timestamp);
                }
            }
            "elicitationResponse" => {
                let raw_id = event
                    .raw
                    .as_ref()
                    .and_then(|raw| raw.get("elicitationId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| event.id.trim_end_matches("-response").to_string());
                if self.pending_elicitation_ids.remove(&raw_id) {
                    self.close_user_wait_if_idle(timestamp);
                } else if let Some(started_at) = compacted_wait_started_at(event, timestamp) {
                    self.add_closed_user_wait(started_at, timestamp);
                }
            }
            "elicitationRequest" => {
                if let Some(started_at) = compacted_wait_started_at(event, timestamp) {
                    self.add_closed_user_wait(started_at, timestamp);
                }
            }
            _ => {}
        }
    }

    fn is_waiting_for_user(&self) -> bool {
        !self.pending_permission_ids.is_empty() || !self.pending_elicitation_ids.is_empty()
    }

    fn close_user_wait_if_idle(&mut self, timestamp: u64) {
        if self.is_waiting_for_user() {
            return;
        }
        if let Some(started_at) = self.user_wait_started_at.take() {
            self.user_wait_seconds = self
                .user_wait_seconds
                .saturating_add(timestamp.saturating_sub(started_at));
        }
    }

    fn add_closed_user_wait(&mut self, started_at: u64, ended_at: u64) {
        if ended_at <= started_at {
            return;
        }
        let effective_end = self
            .user_wait_started_at
            .map(|open_started_at| ended_at.min(open_started_at))
            .unwrap_or(ended_at);
        if effective_end <= started_at {
            return;
        }
        self.user_wait_seconds = self
            .user_wait_seconds
            .saturating_add(effective_end.saturating_sub(started_at));
    }

    fn wait_reason(&self) -> Option<&'static str> {
        if !self.pending_permission_ids.is_empty() {
            Some("permission")
        } else if !self.pending_elicitation_ids.is_empty() {
            Some("elicitation")
        } else {
            None
        }
    }
}

fn compacted_wait_started_at(event: &AcpUiEvent, ended_at: u64) -> Option<u64> {
    let started_at = event
        .started_at
        .as_deref()
        .and_then(parse_epoch_timestamp)?;
    (started_at < ended_at).then_some(started_at)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpTimelineItem {
    pub item: AcpUiEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpTimelinePatch {
    pub patch_type: String,
    pub item_id: String,
    pub revision: u64,
    pub op: String,
    pub item: AcpUiEvent,
}

#[derive(Debug, Clone)]
pub struct AcpAttemptPaths {
    pub attempt_dir: Utf8PathBuf,
    pub session: Utf8PathBuf,
    pub snapshot: Utf8PathBuf,
    pub events: Utf8PathBuf,
    pub timeline: Utf8PathBuf,
    pub prompt_usage: Utf8PathBuf,
    pub raw: Utf8PathBuf,
    pub diagnostics: Utf8PathBuf,
    pub provider_pid: Utf8PathBuf,
}

impl AcpAttemptPaths {
    pub fn from_attempt_dir(attempt_dir: Utf8PathBuf) -> Self {
        Self {
            session: attempt_dir.join("acp.session.json"),
            snapshot: attempt_dir.join("acp.snapshot.json"),
            events: attempt_dir.join("acp.events.jsonl"),
            timeline: attempt_dir.join("acp.timeline.jsonl"),
            prompt_usage: attempt_dir.join("acp.prompt-usage.jsonl"),
            raw: attempt_dir.join("acp.raw.jsonl"),
            diagnostics: attempt_dir.join("acp.diagnostics.jsonl"),
            provider_pid: attempt_dir.join("provider.pid"),
            attempt_dir,
        }
    }
}

fn parse_epoch_timestamp(value: &str) -> Option<u64> {
    value.trim_end_matches('Z').parse::<u64>().ok()
}

fn format_epoch_timestamp(value: u64) -> String {
    format!("{value}Z")
}

fn timing_revision_for_event(event: &AcpUiEvent) -> u64 {
    event
        .ended_seq
        .or(event.started_seq)
        .unwrap_or(event.seq)
        .max(event.seq)
}

fn current_epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn is_gold_band_user_prompt_event(event: &AcpUiEvent) -> bool {
    event.kind == "userTextDelta"
        && event
            .raw
            .as_ref()
            .and_then(|raw| raw.get("source"))
            .and_then(Value::as_str)
            == Some("goldBandPrompt")
}

/// Latest activity time of a timeline item. Merged items (stream text, usage)
/// keep their first timestamp; `endedAt` is what advances.
fn event_activity_epoch(event: &AcpUiEvent) -> Option<u64> {
    [Some(event.timestamp.as_str()), event.ended_at.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(parse_epoch_timestamp)
        .max()
}

/// Client-owned provenance stamped at Direct ingress: delivered while no user
/// prompt was active.
fn is_background_delivery_event(event: &AcpUiEvent) -> bool {
    event
        .raw
        .as_ref()
        .and_then(|raw| raw.pointer("/_meta/goldBandBackground"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn is_session_elapsed_progress_event(event: &AcpUiEvent) -> bool {
    let session_update = event
        .raw
        .as_ref()
        .and_then(|raw| raw.get("sessionUpdate"))
        .and_then(Value::as_str);
    !matches!(
        session_update,
        Some("available_commands_update" | "current_mode_update" | "session_info_update")
    )
}

fn canonical_permission_request_id(event: &AcpUiEvent) -> String {
    let value = event
        .raw
        .as_ref()
        .and_then(|raw| raw.get("requestId"))
        .and_then(Value::as_str)
        .unwrap_or(event.id.as_str());
    let mut current = value;
    while let Some(next) = current.strip_prefix("permission-") {
        current = next;
    }
    current.to_string()
}

pub fn permission_timeline_item_id(event: &AcpUiEvent) -> String {
    if let Some(item_id) = event
        .raw
        .as_ref()
        .and_then(|raw| raw.get("_goldBandPermissionItemId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| value.starts_with("permission-") && value.len() > "permission-".len())
    {
        return item_id.to_string();
    }

    // The JSON-RPC request id is transport-scoped and can reset after a
    // provider restart. The durable provider tool-call id (or the persisted
    // Gold Band sequence when a provider omits it) identifies the occurrence.
    let request_id = canonical_permission_request_id(event);
    let sequence_fallback = event.seq.to_string();
    let occurrence_id = event
        .tool_call_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(sequence_fallback.as_str());
    let mut hasher = blake3::Hasher::new();
    for part in [request_id.as_bytes(), occurrence_id.as_bytes()] {
        hasher.update(&(part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("permission-{}", hasher.finalize())
}

/// Read token totals from the ACP session metadata file and timeline.
/// First reads `acp.snapshot.json`, then scans `acp.timeline.jsonl` for usage events
/// to pick up the latest accumulated totals. Returns (input, output, cache_read, total).
/// Token and timing metrics read from an ACP session's persisted files.
pub struct SessionMetrics {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
    pub session_elapsed_seconds: u64,
}

/// Optional cumulative totals owned by one persisted ACP attempt. Missing
/// provider data remains `None`; metrics callers must never guess it as zero.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttemptMetrics {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub elapsed_ms: Option<u64>,
}

pub fn read_attempt_metrics(session_path: &Utf8Path) -> AttemptMetrics {
    let Some(snapshot_path) = session_path
        .parent()
        .map(|path| path.join("acp.snapshot.json"))
    else {
        return AttemptMetrics::default();
    };
    let Ok(contents) = std::fs::read_to_string(snapshot_path.as_std_path()) else {
        return AttemptMetrics::default();
    };
    let Ok(metadata) = serde_json::from_str::<AcpSessionMetadata>(&contents) else {
        return AttemptMetrics::default();
    };
    AttemptMetrics {
        input_tokens: metadata.attempt_input_tokens,
        output_tokens: metadata.attempt_output_tokens,
        cache_read_tokens: metadata.attempt_cached_read_tokens,
        total_tokens: metadata.attempt_total_tokens,
        elapsed_ms: metadata
            .timing
            .map(|timing| timing.session_elapsed_seconds.saturating_mul(1000)),
    }
}

/// Explicit configuration currently in force on the session a continue ref
/// reuses, read from that session's own snapshot. A snapshot of another
/// session or an unreadable one yields unspecified, never authoring values.
pub fn read_continued_session_config(
    continue_ref: Option<&Value>,
) -> crate::acp::session_config::InvocationSessionConfig {
    let Some(continue_ref) = continue_ref else {
        return Default::default();
    };
    let session_id = continue_ref
        .get("acpSessionId")
        .or_else(|| continue_ref.get("sessionId"))
        .and_then(Value::as_str);
    let metadata = continue_ref
        .get("snapshotFile")
        .and_then(Value::as_str)
        .and_then(|path| read_session_metadata_value(Utf8Path::new(path), None).ok())
        .and_then(|value| serde_json::from_value::<AcpSessionMetadata>(value).ok())
        .filter(|metadata| session_id.is_some() && metadata.session_id.as_deref() == session_id);
    let Some(metadata) = metadata else {
        return Default::default();
    };
    crate::acp::session_config::InvocationSessionConfig {
        model: metadata.model_override,
        permission_mode: metadata.permission_mode_override,
        config_options: metadata.config_option_overrides,
    }
}

pub fn read_attempt_session_model(session_path: &Utf8Path) -> Option<String> {
    let snapshot_path = session_path.parent()?.join("acp.snapshot.json");
    let metadata = read_attempt_session_metadata(&snapshot_path)
        .or_else(|| read_attempt_session_metadata(session_path))?;
    metadata
        .model_override
        .filter(|value| !value.trim().is_empty())
        .or_else(|| config_option_current_value(metadata.config_options.as_ref(), "model"))
        .or_else(|| {
            metadata
                .models
                .as_ref()
                .and_then(|value| value.get("currentModelId"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
}

pub fn read_attempt_session_model_name(session_path: &Utf8Path) -> Option<String> {
    let snapshot_path = session_path.parent()?.join("acp.snapshot.json");
    let metadata = read_attempt_session_metadata(&snapshot_path)
        .or_else(|| read_attempt_session_metadata(session_path))?;
    let selected = metadata
        .models
        .as_ref()
        .and_then(|value| value.get("currentModelId"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            metadata
                .model_override
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .or_else(|| config_option_current_value(metadata.config_options.as_ref(), "model"))?;
    metrics_model_display_name(&metadata, &selected)
}

pub(crate) fn metrics_model_display_name(
    metadata: &AcpSessionMetadata,
    model_id: &str,
) -> Option<String> {
    let model_id = model_id.trim();
    if model_id.eq_ignore_ascii_case("default") {
        return default_model_display_name(metadata.config_options.as_ref())
            .or_else(|| {
                config_option_display_name(metadata.config_options.as_ref(), "model", model_id)
            })
            .or_else(|| model_display_name(metadata.models.as_ref(), model_id))
            .or_else(|| Some(model_id.to_string()));
    }
    config_option_display_name(metadata.config_options.as_ref(), "model", model_id)
        .or_else(|| model_display_name(metadata.models.as_ref(), model_id))
        .or_else(|| Some(model_id.to_string()))
}

pub(crate) fn read_attempt_session_metadata(path: &Utf8Path) -> Option<AcpSessionMetadata> {
    let contents = std::fs::read_to_string(path.as_std_path()).ok()?;
    serde_json::from_str(&contents).ok()
}

fn config_option_current_value(config_options: Option<&Value>, option_id: &str) -> Option<String> {
    find_config_option(config_options, option_id)
        .and_then(|option| option.get("currentValue"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn config_option_display_name(
    config_options: Option<&Value>,
    option_id: &str,
    value: &str,
) -> Option<String> {
    find_config_option(config_options, option_id)
        .and_then(|option| {
            super::session_config::select_choices(option).find(|choice| choice.value == value)
        })
        .and_then(|choice| choice.name)
        .map(str::to_string)
}

fn model_display_name(models: Option<&Value>, model_id: &str) -> Option<String> {
    models
        .and_then(|value| value.get("availableModels"))
        .and_then(Value::as_array)
        .and_then(|models| {
            models
                .iter()
                .find(|model| model.get("modelId").and_then(Value::as_str) == Some(model_id))
        })
        .and_then(|model| model.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn default_model_display_name(config_options: Option<&Value>) -> Option<String> {
    let option = find_config_option(config_options, "model")?;
    let description = super::session_config::select_choices(option)
        .find(|choice| choice.value == "default")?
        .description?;
    parse_current_model_from_description(description)
}

fn parse_current_model_from_description(description: &str) -> Option<String> {
    let marker = "currently ";
    let start = description.to_ascii_lowercase().find(marker)? + marker.len();
    let tail = &description[start..];
    let candidate = tail.split(['[', ')', '|', ',']).next()?.trim();
    (!candidate.is_empty()).then(|| candidate.to_string())
}

fn find_config_option<'a>(config_options: Option<&'a Value>, option_id: &str) -> Option<&'a Value> {
    config_options?.as_array()?.iter().find(|option| {
        option.get("id").and_then(Value::as_str) == Some(option_id)
            || option.get("category").and_then(Value::as_str) == Some(option_id)
    })
}

/// Read token totals from the ACP session metadata file and timeline.
/// First reads `acp.snapshot.json`, then scans `acp.timeline.jsonl` for usage events
/// to pick up the latest accumulated totals. Returns (input, output, cache_read, total).
pub fn read_session_tokens(session_path: &Utf8Path) -> (u64, u64, u64, u64) {
    let m = read_session_metrics(session_path);
    (
        m.input_tokens,
        m.output_tokens,
        m.cache_read_tokens,
        m.total_tokens,
    )
}

/// Read token totals and session elapsed seconds from the ACP session metadata
/// file and timeline. Token counts are taken as the max of snapshot and timeline
/// `usageUpdate` events. `session_elapsed_seconds` comes from the snapshot's
/// `timing` field.
pub fn read_session_metrics(session_path: &Utf8Path) -> SessionMetrics {
    let mut input = 0u64;
    let mut output = 0u64;
    let mut cache_read = 0u64;
    let mut total = 0u64;
    let mut session_elapsed_seconds = 0u64;

    // 1. Read acp.snapshot.json (acp.session.json may not exist)
    let snapshot_path = session_path.parent().map(|p| p.join("acp.snapshot.json"));
    if let Some(ref sp) = snapshot_path {
        if let Ok(meta) = load_session_metadata(sp, None) {
            input = meta.input_tokens.unwrap_or(0);
            output = meta.output_tokens.unwrap_or(0);
            cache_read = meta.cached_read_tokens.unwrap_or(0);
            total = meta.total_tokens.unwrap_or(0);
            if let Some(t) = &meta.timing {
                session_elapsed_seconds = t.session_elapsed_seconds;
            }
        }
    }

    // 2. Scan timeline for usage events (may have more up-to-date data)
    let timeline_path = session_path.parent().map(|p| p.join("acp.timeline.jsonl"));
    if let Some(ref tp) = timeline_path {
        if let Ok(file) = std::fs::File::open(tp.as_std_path()) {
            let reader = BufReader::new(file);
            for line in reader.lines().flatten() {
                if let Ok(line_val) = serde_json::from_str::<serde_json::Value>(&line) {
                    // Unwrap AcpTimelineItem wrapper if present
                    let event = line_val.get("item").unwrap_or(&line_val);
                    let kind = event.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                    if kind == "usageUpdate" {
                        if let Some(v) = event.get("inputTokens").and_then(|v| v.as_u64()) {
                            input = input.max(v);
                        }
                        if let Some(v) = event.get("outputTokens").and_then(|v| v.as_u64()) {
                            output = output.max(v);
                        }
                        if let Some(v) = event.get("cachedReadTokens").and_then(|v| v.as_u64()) {
                            cache_read = cache_read.max(v);
                        }
                        if let Some(v) = event.get("totalTokens").and_then(|v| v.as_u64()) {
                            total = total.max(v);
                        }
                    }
                }
            }
        }
    }

    SessionMetrics {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        total_tokens: total,
        session_elapsed_seconds,
    }
}

pub fn current_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    format!("{secs}Z")
}

pub fn append_raw_frame(
    path: &Utf8Path,
    direction: &str,
    frame: Value,
    max_size: u64,
    target_size: u64,
) -> Result<()> {
    append_raw_frame_observed(path, direction, frame, max_size, target_size).map(|_| ())
}

/// Append an ordered group of Raw protocol frames with one file lock, open,
/// buffered write, flush, and roll check.
pub fn append_raw_frames(
    path: &Utf8Path,
    direction: &str,
    frames: &[Value],
    max_size: u64,
    target_size: u64,
) -> Result<()> {
    append_raw_frames_observed(path, direction, frames.iter(), max_size, target_size).map(|_| ())
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RawLogRollStats {
    pub(crate) before_bytes: u64,
    pub(crate) after_bytes: u64,
    pub(crate) elapsed: Duration,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RawFrameAppendOutcome {
    pub(crate) elapsed: Duration,
    pub(crate) roll: Option<RawLogRollStats>,
}

pub(crate) fn append_raw_frame_observed(
    path: &Utf8Path,
    direction: &str,
    frame: Value,
    max_size: u64,
    target_size: u64,
) -> Result<RawFrameAppendOutcome> {
    append_raw_frames_observed(
        path,
        direction,
        std::iter::once(&frame),
        max_size,
        target_size,
    )
}

#[derive(Serialize)]
struct BorrowedAcpRawFrame<'a> {
    timestamp: &'a str,
    direction: &'a str,
    frame: &'a Value,
}

#[cfg(test)]
thread_local! {
    static RAW_ROLL_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static RAW_ROLL_SCANS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

// The rotation threshold is normally 5 MiB. Allow a larger atomic handshake
// but never grow an untrimmable diagnostic prefix without a storage bound.
const RAW_HANDSHAKE_LIMIT: u64 = 32 << 20;

// Only oversized journals need a hint. It never authorizes discarding a
// byte: a real roll always validates the entire candidate again.
#[derive(PartialEq, Eq)]
struct RawFileStamp {
    identity: String,
    len: u64,
    modified: std::time::SystemTime,
}

impl RawFileStamp {
    fn read(path: &Utf8Path) -> Option<Self> {
        let file = std::fs::File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        Some(Self {
            identity: ownership::regular_file_id(&file).ok()?,
            len: metadata.len(),
            modified: metadata.modified().ok()?,
        })
    }
}

#[derive(Clone, Copy)]
enum RawPrefix {
    Pinned,
    RolledToHandshake,
    OversizedMixed { pinned: u64 },
    Damaged,
}

type RawRollHints = indexmap::IndexMap<Utf8PathBuf, (RawFileStamp, RawPrefix)>;
static RAW_ROLL_HINTS: LazyLock<parking_lot::Mutex<RawRollHints>> = LazyLock::new(Default::default);

fn remember_raw_prefix(path: &Utf8Path, stamp: Option<RawFileStamp>, state: RawPrefix) {
    const LIMIT: usize = 64;
    let Some(stamp) = stamp else { return };
    let mut hints = RAW_ROLL_HINTS.lock();
    if hints.len() >= LIMIT && !hints.contains_key(path) {
        hints.shift_remove_index(0);
    }
    hints.insert(path.to_owned(), (stamp, state));
}

pub(crate) fn append_raw_frames_observed<'a>(
    path: &Utf8Path,
    direction: &str,
    frames: impl IntoIterator<Item = &'a Value>,
    max_size: u64,
    target_size: u64,
) -> Result<RawFrameAppendOutcome> {
    let started_at = Instant::now();
    let timestamp = current_timestamp();
    let mut first_update = None;
    let encoded = frames
        .into_iter()
        .enumerate()
        .map(|(position, frame)| {
            if first_update.is_none()
                && frame.get("method").and_then(Value::as_str) == Some("session/update")
            {
                first_update = Some(position);
            }
            serde_json::to_vec(&BorrowedAcpRawFrame {
                timestamp: &timestamp,
                direction,
                frame,
            })
        })
        .collect::<serde_json::Result<Vec<_>>>()?;
    if encoded.is_empty() {
        return Ok(RawFrameAppendOutcome {
            elapsed: started_at.elapsed(),
            roll: None,
        });
    }
    use super::timeline::maintenance::{self, LogKind};
    // Raw diagnostics are best-effort. Preserve the error for the recorder,
    // but never log a frame, filesystem path or a warning per packet.
    (|| -> Result<_> {
        let _lease = maintenance::begin_write(path, LogKind::Raw)?;
        with_jsonl_file_lock(path, || {
            let offset = maintenance::verify_raw_tail_unlocked(path)?;
            let estimated = encoded.iter().fold(offset, |bytes, line| {
                bytes.saturating_add(line.len() as u64 + 1)
            });
            // A caller can set a target larger than the roll trigger. Honor
            // it for updates, but never let it bypass the handshake bound.
            let handshake_limit = max_size.max(RAW_HANDSHAKE_LIMIT);
            let oversized = estimated > max_size && estimated > target_size.min(handshake_limit);
            let previous = RAW_ROLL_HINTS.lock().shift_remove(path);
            let stamp = if oversized || previous.is_some() {
                RawFileStamp::read(path)
            } else {
                None
            };
            let known =
                previous.and_then(|(old, state)| (stamp.as_ref() == Some(&old)).then_some(state));
            if matches!(known, Some(RawPrefix::Damaged)) {
                remember_raw_prefix(path, stamp, RawPrefix::Damaged);
                return Err(maintenance::MaintenanceError::UnsupportedDamage.into());
            }
            if let Some(state @ RawPrefix::OversizedMixed { pinned }) = known
                && pinned > handshake_limit
            {
                remember_raw_prefix(path, stamp, state);
                return Err(std::io::Error::from(std::io::ErrorKind::FileTooLarge).into());
            }
            // If even the existing prefix exceeds the budget, trimming every
            // incoming update still cannot make a valid candidate.
            let unchanged_prefix = matches!(
                known,
                Some(RawPrefix::Pinned | RawPrefix::RolledToHandshake)
            ) && (first_update.is_none() || offset > handshake_limit);
            // An earlier verified roll left only the handshake. With no space
            // for any updates the whole incoming batch would be trimmed, so
            // there is no write to perform. Never skip a new handshake frame.
            if oversized
                && first_update == Some(0)
                && matches!(known, Some(RawPrefix::RolledToHandshake))
                && (target_size..=handshake_limit).contains(&offset)
            {
                remember_raw_prefix(path, stamp, RawPrefix::RolledToHandshake);
                return Ok(RawFrameAppendOutcome {
                    elapsed: started_at.elapsed(),
                    roll: None,
                });
            }
            if unchanged_prefix && estimated > handshake_limit {
                remember_raw_prefix(path, stamp, RawPrefix::Pinned);
                return Err(std::io::Error::from(std::io::ErrorKind::FileTooLarge).into());
            }
            let roll = if oversized && !unchanged_prefix {
                // Validate the bytes we might discard before even appending.
                // The ordinary append path only verifies the terminal frame.
                #[cfg(test)]
                RAW_ROLL_BYTES.set(RAW_ROLL_BYTES.get() + offset);
                #[cfg(test)]
                RAW_ROLL_SCANS.set(RAW_ROLL_SCANS.get() + 1);
                let mut candidate = if offset == 0 {
                    Vec::new()
                } else {
                    std::fs::read(path)?
                };
                // Mirror the append protocol in memory for an unterminated
                // record or an incomplete final fragment.
                candidate.resize(usize::try_from(offset)?, b'\n');
                let mut pinned = 0;
                let mut updating = false;
                for line in candidate.split_inclusive(|byte| *byte == b'\n') {
                    let frame = match maintenance::raw_frame(line) {
                        Ok(frame) => frame,
                        Err(error) => {
                            remember_raw_prefix(path, stamp, RawPrefix::Damaged);
                            return Err(error);
                        }
                    };
                    updating |=
                        frame.frame.get("method").and_then(Value::as_str) == Some("session/update");
                    if !updating {
                        pinned += line.len();
                    }
                }
                let existing_prefix_only = !updating;
                for (position, line) in encoded.iter().enumerate() {
                    updating |= first_update == Some(position);
                    if !updating {
                        pinned += line.len() + 1;
                    }
                    candidate.extend_from_slice(line);
                    candidate.push(b'\n');
                }
                if pinned as u64 > handshake_limit {
                    if existing_prefix_only {
                        remember_raw_prefix(path, stamp, RawPrefix::Pinned);
                    } else {
                        // The first update was already on disk, so the measured
                        // prefix excludes every byte of the rejected batch.
                        let state = RawPrefix::OversizedMixed {
                            pinned: pinned as u64,
                        };
                        remember_raw_prefix(path, stamp, state);
                    }
                    return Err(std::io::Error::from(std::io::ErrorKind::FileTooLarge).into());
                }
                let result = roll_raw_log(path, &candidate, pinned, target_size)?;
                if result
                    .as_ref()
                    .is_some_and(|stats| stats.after_bytes == pinned as u64)
                {
                    let after = RawFileStamp::read(path).filter(|file| file.len == pinned as u64);
                    remember_raw_prefix(path, after, RawPrefix::RolledToHandshake);
                }
                result
            } else {
                None
            };
            if roll.is_none() {
                append_jsonl_lines_flushed_unlocked(path, &encoded)?;
                if oversized && estimated > target_size {
                    let after = RawFileStamp::read(path).filter(|file| file.len == estimated);
                    remember_raw_prefix(path, after, RawPrefix::Pinned);
                }
            }
            Ok(RawFrameAppendOutcome {
                elapsed: started_at.elapsed(),
                roll,
            })
        })
    })()
    .inspect_err(|_| {
        static WARN_ONCE: std::sync::Once = std::sync::Once::new();
        WARN_ONCE.call_once(|| tracing::warn!(code = "acp.raw-write-unavailable"));
    })
}

/// Roll the raw log file, preserving init handshake frames (everything before the first
/// `session/update`) and only trimming the streaming update section.
fn roll_raw_log(
    path: &Utf8Path,
    content: &[u8],
    pinned_bytes: usize,
    target_size: u64,
) -> Result<Option<RawLogRollStats>> {
    use std::io::Write;
    let before_bytes = content.len() as u64;

    if pinned_bytes == content.len() {
        return Ok(None);
    }

    let updatable_start = pinned_bytes;
    let updatable_len = content.len().saturating_sub(updatable_start) as u64;
    let pinned_len = pinned_bytes as u64;
    let effective_target = target_size.saturating_sub(pinned_len);
    if updatable_len <= effective_target {
        return Ok(None);
    }
    let excess = updatable_len.saturating_sub(effective_target);

    let updatable = &content[updatable_start..];
    let mut cumulative = 0u64;
    let mut drop_bytes = 0usize;
    for line in updatable.split_inclusive(|byte| *byte == b'\n') {
        if cumulative >= excess {
            break;
        }
        cumulative += line.len() as u64;
        drop_bytes += line.len();
    }
    let drop_bytes = drop_bytes.min(updatable.len());

    let roll_started_at = Instant::now();
    atomic_write_file(path.as_std_path(), |file| -> Result<()> {
        file.write_all(&content[..updatable_start])?;
        file.write_all(&updatable[drop_bytes..])?;
        Ok(())
    })?;
    let after_bytes = std::fs::metadata(path.as_std_path())
        .map(|metadata| metadata.len())
        .unwrap_or_else(|_| before_bytes.saturating_sub(drop_bytes as u64));
    Ok(Some(RawLogRollStats {
        before_bytes,
        after_bytes,
        elapsed: roll_started_at.elapsed(),
    }))
}

pub fn append_diagnostic(
    path: &Utf8Path,
    level: impl Into<String>,
    message: impl Into<String>,
    data: Option<Value>,
) -> Result<()> {
    append_jsonl(
        path,
        &AcpDiagnostic {
            timestamp: current_timestamp(),
            level: level.into(),
            code: None,
            message: message.into(),
            data,
        },
    )
}

pub fn append_structured_diagnostic(
    path: &Utf8Path,
    level: impl Into<String>,
    code: impl Into<String>,
    data: Option<Value>,
) -> Result<()> {
    let code = code.into();
    append_jsonl(
        path,
        &AcpDiagnostic {
            timestamp: current_timestamp(),
            level: level.into(),
            code: Some(code.clone()),
            message: code,
            data,
        },
    )
}

pub fn append_ui_event(path: &Utf8Path, event: &AcpUiEvent) -> Result<()> {
    append_jsonl(path, event)
}

pub fn write_timeline_items(path: &Utf8Path, items: &[AcpUiEvent]) -> Result<()> {
    use super::timeline::maintenance::{self, LogKind};
    let _lease = maintenance::begin_write(path, LogKind::Timeline)?;
    with_jsonl_file_lock(path, || {
        maintenance::verify_replacement_unlocked(path)?;
        ensure_parent_dir(path)?;
        atomic_write_file(path.as_std_path(), |file| -> Result<()> {
            for item in items {
                let mut item = item.clone();
                crate::acp::timeline::externalize_timeline_event_for_storage(path, &mut item)?;
                serde_json::to_writer(&mut *file, &AcpTimelineItem { item })?;
                use std::io::Write as _;
                file.write_all(b"\n")?;
            }
            Ok(())
        })
    })
}

pub fn append_timeline_patch(
    path: &Utf8Path,
    item_id: impl Into<String>,
    revision: u64,
    item: &AcpUiEvent,
) -> Result<()> {
    let item_id = item_id.into();
    let mut item = item.clone();
    item.id = item_id;
    crate::acp::timeline::upsert_timeline_item(
        path,
        revision,
        &item,
        crate::acp::timeline::TimelineCompactionPolicy::default(),
    )?;
    Ok(())
}

/// Settle the latest durable retry prompt at the attempt boundary. Stop can
/// arrive while no ACP runtime owns an active prompt (for example during
/// retry backoff), so cancellation cannot depend on runtime-local state.
pub fn cancel_latest_processing_prompt_retry(path: &Utf8Path, decided_at: String) -> Result<bool> {
    let attempt_dir = path.parent().unwrap_or(path);
    let snapshot = attempt_dir.join("acp.snapshot.json");
    let session = attempt_dir.join("acp.session.json");
    let prompt_event_id = [snapshot.as_path(), session.as_path()]
        .into_iter()
        .find_map(|metadata_path| {
            read_json::<Value>(metadata_path).ok().and_then(|metadata| {
                metadata
                    .get("promptEventId")
                    .or_else(|| metadata.pointer("/promptRetry/promptEventId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        });
    Ok(matches!(
        crate::acp::timeline::settle_latest_processing_retry_prompt(
            path,
            prompt_event_id.as_deref(),
            decided_at,
        )?,
        crate::acp::timeline::TimelineSettleOutcome::Applied
    ))
}

pub fn load_timeline_items(path: &Utf8Path) -> Result<Vec<AcpUiEvent>> {
    with_jsonl_file_lock(path, || load_timeline_items_unlocked(path))
}

pub(crate) fn load_verified_timeline_items(path: &Utf8Path) -> Result<Vec<AcpUiEvent>> {
    with_jsonl_file_lock(path, || {
        let items = read_timeline_items_for_storage(path, TimelineRead::Verified)?;
        hydrate_timeline_items(path, items)
    })
}

pub fn annotate_runtime_control_output(
    path: &Utf8Path,
    item_id: &str,
    artifact_name: &str,
    kind: &str,
    span: &crate::artifacts::JsonArtifactSpan,
) -> Result<bool> {
    crate::acp::timeline::annotate_runtime_control_output(path, item_id, artifact_name, kind, span)
}

pub(crate) fn load_timeline_items_unlocked(path: &Utf8Path) -> Result<Vec<AcpUiEvent>> {
    hydrate_timeline_items(path, load_timeline_items_for_storage_unlocked(path)?)
}

fn hydrate_timeline_items(path: &Utf8Path, mut items: Vec<AcpUiEvent>) -> Result<Vec<AcpUiEvent>> {
    for item in &mut items {
        if let Some(raw) = item.raw.as_mut() {
            crate::acp::timeline::hydrate_timeline_value(path, raw)?;
        }
    }
    Ok(items)
}

/// Loads timeline items WITHOUT hydrating artifact blobs. Navigation-level
/// projections (turn index) only need kind/id/seq/timestamp/content fields, so
/// tool outputs and diffs stay on disk — this keeps the read proportional to
/// the index, not to the heaviest artifacts in the session.
pub fn load_timeline_items_without_hydration(path: &Utf8Path) -> Result<Vec<AcpUiEvent>> {
    with_jsonl_file_lock(path, || load_timeline_items_for_storage_unlocked(path))
}

pub(crate) fn load_timeline_items_for_storage_unlocked(path: &Utf8Path) -> Result<Vec<AcpUiEvent>> {
    read_timeline_items_for_storage(path, TimelineRead::Display)
}

enum TimelineRead {
    Display,
    Verified,
}

fn read_timeline_items_for_storage(path: &Utf8Path, mode: TimelineRead) -> Result<Vec<AcpUiEvent>> {
    let mut latest_by_item = HashMap::<String, (u64, AcpUiEvent)>::new();
    let mut merge = |revision, item: AcpUiEvent, patch| {
        let rank = if patch { revision } else { 0 };
        match latest_by_item.entry(item.id.clone()) {
            std::collections::hash_map::Entry::Occupied(mut entry) if rank >= entry.get().0 => {
                let merged = merge_timeline_item_revision(&entry.get().1, item);
                entry.insert((rank, merged));
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert((rank, item));
            }
            _ => {}
        }
    };
    match mode {
        TimelineRead::Verified => {
            super::timeline::visit_verified_timeline_records_unlocked(path, merge)?;
        }
        TimelineRead::Display => {
            let Ok(file) = std::fs::File::open(path.as_std_path()) else {
                return Ok(Vec::new());
            };
            for line in BufReader::new(file).lines() {
                if let Some((revision, item, patch)) =
                    super::timeline::parse_timeline_record(&line?)
                {
                    merge(revision, item, patch);
                }
            }
        }
    }
    let mut items = latest_by_item
        .into_values()
        .map(|(_, item)| item)
        .collect::<Vec<_>>();
    normalize_timeline_items_for_storage(&mut items);
    Ok(items)
}

pub(crate) fn normalize_timeline_items_for_storage(items: &mut Vec<AcpUiEvent>) {
    items.retain(|item| !is_provider_user_echo_event(item));
    items.sort_by(|a, b| {
        (a.started_seq.unwrap_or(a.seq), a.seq, &a.id).cmp(&(
            b.started_seq.unwrap_or(b.seq),
            b.seq,
            &b.id,
        ))
    });
    let history: Vec<_> = items
        .iter()
        .filter_map(HistoryTurnMember::from_event)
        .collect();
    let stale = stale_provider_turns(history.iter());
    if !stale.is_empty() {
        items
            .retain(|item| provider_history_turn_key(item).is_none_or(|key| !stale.contains(&key)));
    }
}

pub(super) fn retains_previous_timeline_payload(
    existing: &AcpUiEvent,
    incoming: &AcpUiEvent,
) -> bool {
    existing.kind == "scheduledTrigger"
        || (is_provider_history_event(incoming) && !is_provider_history_event(existing))
}

pub(crate) fn merge_timeline_item_revision(
    existing: &AcpUiEvent,
    mut incoming: AcpUiEvent,
) -> AcpUiEvent {
    if retains_previous_timeline_payload(existing, &incoming) {
        return existing.clone();
    }
    let existing_start = existing.started_seq.unwrap_or(existing.seq);
    let incoming_start = incoming.started_seq.unwrap_or(incoming.seq);
    if existing_start > incoming_start {
        return incoming;
    }

    let repeated_payload = existing.kind == incoming.kind
        && existing.content == incoming.content
        && existing.title == incoming.title
        && existing.tool_call_id == incoming.tool_call_id
        && existing.status == incoming.status
        && raw_equal_ignoring_history_placement(existing.raw.as_ref(), incoming.raw.as_ref());
    incoming.started_seq = Some(existing_start);
    incoming.started_at = existing
        .started_at
        .clone()
        .or_else(|| Some(existing.timestamp.clone()));
    incoming.timestamp = existing.timestamp.clone();
    if repeated_payload {
        incoming.seq = existing.seq;
        incoming.ended_seq = existing.ended_seq;
        incoming.ended_at = existing.ended_at.clone();
        incoming.timing = existing.timing.clone();
    }
    incoming
}

fn raw_equal_ignoring_history_placement(
    existing: Option<&Value>,
    incoming: Option<&Value>,
) -> bool {
    if let (Some(Value::Object(left)), Some(Value::Object(right))) = (existing, incoming) {
        let field = "historyPlacement";
        return left.len() - usize::from(left.contains_key(field))
            == right.len() - usize::from(right.contains_key(field))
            && left
                .iter()
                .all(|(key, value)| key == field || right.get(key) == Some(value));
    }
    existing == incoming
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProviderHistoryTurnKey {
    session_id: Option<String>,
    provider: String,
    turn_index: u64,
}

/// Only legacy user messages match by normalized prompt. Other provider rows
/// carry their turn identity so visibility applies to the entire turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(super) enum HistoryTurnMember {
    Local {
        session_id: Option<String>,
        prompt: String,
    },
    Provider {
        turn: ProviderHistoryTurnKey,
        #[serde(skip_serializing_if = "Option::is_none")]
        legacy_prompt: Option<String>,
    },
}

impl HistoryTurnMember {
    pub(super) fn is_legacy_prompt(&self) -> bool {
        matches!(
            self,
            Self::Provider {
                legacy_prompt: Some(_),
                ..
            }
        )
    }

    pub(super) fn can_match_prompt(&self) -> bool {
        matches!(self, Self::Local { .. }) || self.is_legacy_prompt()
    }

    pub(super) fn from_event(item: &AcpUiEvent) -> Option<Self> {
        let digest = |content: &str| {
            blake3::hash(normalize_history_prompt(content).as_bytes())
                .to_hex()
                .to_string()
        };
        if is_gold_band_prompt_event(item) && !is_provider_user_echo_event(item) {
            return Some(Self::Local {
                session_id: item.session_id.clone(),
                prompt: digest(item.content.as_deref()?),
            });
        }
        let turn = provider_history_turn_key(item)?;
        let legacy_prompt =
            if item.kind == "userTextDelta" && !has_provider_history_placement(item.raw.as_ref()) {
                item.content.as_deref().map(digest)
            } else {
                None
            };
        Some(Self::Provider {
            turn,
            legacy_prompt,
        })
    }

    pub(super) fn in_stale_turn(&self, stale: &HashSet<ProviderHistoryTurnKey>) -> bool {
        matches!(self, Self::Provider { turn, .. } if stale.contains(turn))
    }
}

pub(super) fn stale_provider_turns<'a>(
    ordered: impl Iterator<Item = &'a HistoryTurnMember> + Clone,
) -> HashSet<ProviderHistoryTurnKey> {
    let mut anchors = HashMap::<_, Vec<usize>>::new();
    for (index, member) in ordered.clone().enumerate() {
        if let HistoryTurnMember::Local { session_id, prompt } = member {
            anchors.entry((session_id, prompt)).or_default().push(index);
        }
    }
    let mut cursors = HashMap::new();
    let mut stale = HashSet::new();
    for member in ordered {
        if let HistoryTurnMember::Provider {
            turn,
            legacy_prompt: Some(prompt),
        } = member
            && let Some(matches) = anchors.get(&(&turn.session_id, prompt))
        {
            let cursor = cursors
                .entry((&turn.session_id, &turn.provider))
                .or_default();
            if let Some(index) = matches.get(matches.partition_point(|index| index < cursor)) {
                *cursor = index + 1;
                stale.insert(turn.clone());
            }
        }
    }
    stale
}

fn has_provider_history_placement(raw: Option<&Value>) -> bool {
    raw.and_then(|raw| raw.get("historyPlacement"))
        .and_then(Value::as_object)
        .and_then(|placement| placement.get("version"))
        .and_then(Value::as_u64)
        == Some(1)
}

/// Root-timeline fact: the user stopped background activity of a retained
/// Direct session at this position. Hidden from chat; not a prompt terminal.
pub const GOLD_BAND_BACKGROUND_CANCEL_SOURCE: &str = "goldBandBackgroundCancel";

pub fn background_cancel_marker_event(seq: u64, session_id: Option<String>) -> AcpUiEvent {
    AcpUiEvent {
        id: format!("gold-band-background-cancel-{seq}"),
        seq,
        timestamp: current_timestamp(),
        kind: "rawDiagnostic".to_string(),
        session_id,
        content: None,
        title: None,
        tool_call_id: None,
        status: Some("cancelled".to_string()),
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw: Some(serde_json::json!({
            "source": GOLD_BAND_BACKGROUND_CANCEL_SOURCE,
            "hiddenFromChat": true,
        })),
    }
}

pub fn is_background_cancel_marker(event: &AcpUiEvent) -> bool {
    event
        .raw
        .as_ref()
        .and_then(|raw| raw.get("source"))
        .and_then(Value::as_str)
        == Some(GOLD_BAND_BACKGROUND_CANCEL_SOURCE)
}

fn is_gold_band_prompt_event(event: &AcpUiEvent) -> bool {
    event.kind == "userTextDelta"
        && event
            .raw
            .as_ref()
            .and_then(|raw| raw.get("source"))
            .and_then(Value::as_str)
            == Some("goldBandPrompt")
}

fn is_provider_history_event(event: &AcpUiEvent) -> bool {
    event
        .raw
        .as_ref()
        .and_then(|raw| raw.get("source"))
        .and_then(Value::as_str)
        == Some("providerHistory")
}

fn provider_history_turn_key(event: &AcpUiEvent) -> Option<ProviderHistoryTurnKey> {
    let raw = event.raw.as_ref()?;
    if raw.get("source").and_then(Value::as_str) != Some("providerHistory") {
        return None;
    }
    Some(ProviderHistoryTurnKey {
        session_id: event.session_id.clone(),
        provider: raw
            .get("historyProvider")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        turn_index: raw.get("historyTurnIndex").and_then(Value::as_u64)?,
    })
}

fn normalize_history_prompt(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn is_provider_user_echo_event(event: &AcpUiEvent) -> bool {
    event.kind == "userTextDelta"
        && event
            .raw
            .as_ref()
            .and_then(|raw| raw.get("source"))
            .and_then(Value::as_str)
            != Some("providerHistory")
        && event
            .raw
            .as_ref()
            .and_then(|raw| raw.get("sessionUpdate"))
            .and_then(Value::as_str)
            == Some("user_message_chunk")
}

pub fn initial_acp_event_seq(path: &Utf8Path) -> u64 {
    let Ok(file) = std::fs::File::open(path.as_std_path()) else {
        return 0;
    };
    BufReader::new(file)
        .lines()
        .map_while(std::result::Result::ok)
        .filter(|line| !line.trim().is_empty())
        .count() as u64
}

pub fn latest_timeline_source_seq(path: &Utf8Path) -> u64 {
    with_jsonl_file_lock(path, || latest_timeline_source_seq_unlocked(path)).unwrap_or(0)
}

fn latest_timeline_source_seq_unlocked(path: &Utf8Path) -> Result<u64> {
    let Ok(file) = std::fs::File::open(path.as_std_path()) else {
        return Ok(0);
    };
    let mut latest = 0;
    for line in BufReader::new(file).lines() {
        let line = line?;
        if let Some((revision, item, _)) = super::timeline::parse_timeline_record(&line) {
            latest = latest
                .max(revision)
                .max(item.ended_seq.or(item.started_seq).unwrap_or(item.seq));
        }
    }
    Ok(latest)
}

const SESSION_METADATA_LOCK_STRIPES: usize = 64;
static SESSION_METADATA_LOCKS: LazyLock<Vec<Mutex<()>>> = LazyLock::new(|| {
    (0..SESSION_METADATA_LOCK_STRIPES)
        .map(|_| Mutex::new(()))
        .collect()
});
const MAX_EXECUTION_ERRORS: usize = 128;
const MAX_EXECUTION_ERROR_DETAIL_BYTES: usize = 16 * 1024;

// Stop revokes the starter's right to claim or report a failure. Its release
// must still match the original admission until that starter exits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExecutionLeaseHolder {
    Starter,
    StoppedStarter,
    Executor,
}

struct ActiveExecution {
    owner: AcpLifecycleOwner,
    holder: ExecutionLeaseHolder,
    _lease: AttemptLease,
}

#[derive(Default)]
struct SessionExecutions {
    active: HashMap<String, ActiveExecution>,
    errors: indexmap::IndexMap<String, AcpExecutionError>,
}
static SESSION_EXECUTIONS: LazyLock<Mutex<SessionExecutions>> =
    LazyLock::new(|| Mutex::new(SessionExecutions::default()));

fn execution_scope(path: &Utf8Path) -> String {
    path.parent().unwrap_or(path).to_string()
}

pub fn session_execution_error(attempt_dir: &Utf8Path) -> Option<AcpExecutionError> {
    SESSION_EXECUTIONS
        .lock()
        .ok()?
        .errors
        .get(attempt_dir.as_str())
        .cloned()
}

/// Publish only for the actual executor owner. No disk access or lifecycle mutation.
pub fn observe_session_execution_error(
    path: &Utf8Path,
    owner: &AcpLifecycleOwner,
    error: &RuntimeErrorInfo,
) -> bool {
    let mut registry = SESSION_EXECUTIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let key = execution_scope(path);
    if !registry.active.get(&key).is_some_and(|active| {
        active.owner == *owner && active.holder != ExecutionLeaseHolder::StoppedStarter
    }) {
        return false;
    }
    if registry
        .errors
        .get(&key)
        .is_some_and(|existing| existing.owner == *owner)
    {
        return true;
    }
    let mut error = error.clone();
    error.raw = None;
    let mut end = error.diagnostic.len().min(MAX_EXECUTION_ERROR_DETAIL_BYTES);
    while !error.diagnostic.is_char_boundary(end) {
        end -= 1;
    }
    error.diagnostic.truncate(end);
    if serde_json::to_vec(&error.params)
        .map_or(true, |bytes| bytes.len() > MAX_EXECUTION_ERROR_DETAIL_BYTES)
    {
        error.params = serde_json::json!({});
    }
    registry.errors.shift_remove(&key);
    registry.errors.insert(
        key,
        AcpExecutionError {
            owner: owner.clone(),
            error,
        },
    );
    while registry.errors.len() > MAX_EXECUTION_ERRORS {
        registry.errors.shift_remove_index(0);
    }
    true
}

/// Release an admission only if the executor has not claimed it yet.
pub fn release_session_admission(path: &Utf8Path, owner: &AcpLifecycleOwner) -> bool {
    release_matching_execution(path, owner, true)
}

pub fn release_session_execution(path: &Utf8Path, owner: &AcpLifecycleOwner) {
    release_matching_execution(path, owner, false);
}

fn release_matching_execution(
    path: &Utf8Path,
    owner: &AcpLifecycleOwner,
    admission_only: bool,
) -> bool {
    // Claim changes the registered generation under this same metadata lock.
    let _guard = session_metadata_lock(path)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut registry = SESSION_EXECUTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let key = execution_scope(path);
    if registry.active.get(&key).is_some_and(|active| {
        active.owner == *owner
            && (!admission_only || active.holder != ExecutionLeaseHolder::Executor)
    }) {
        let previous = registry.active.remove(&key);
        drop(registry);
        drop(previous);
        true
    } else {
        false
    }
}

fn admission_metadata_base(path: &Utf8Path) -> Result<Option<Value>> {
    if path.exists() {
        return read_json(path).map(Some);
    }
    if path.file_name() == Some("acp.snapshot.json") {
        let legacy_session = path.with_file_name("acp.session.json");
        if legacy_session.exists() {
            return read_json(&legacy_session).map(Some);
        }
    }
    Ok(None)
}

fn mark_session_turn_active(
    path: &Utf8Path,
    owner: AcpLifecycleOwner,
    lease: AttemptLease,
    holder: ExecutionLeaseHolder,
) {
    let key = execution_scope(path);
    let mut registry = SESSION_EXECUTIONS.lock().unwrap_or_else(|e| e.into_inner());
    registry.errors.shift_remove(&key);
    let previous = registry.active.insert(
        key,
        ActiveExecution {
            owner,
            holder,
            _lease: lease,
        },
    );
    drop(registry);
    drop(previous);
}

fn clear_session_turn_active(path: &Utf8Path, turn_id: Option<&str>) {
    let Some(turn_id) = turn_id else { return };
    if let Ok(mut registry) = SESSION_EXECUTIONS.lock() {
        let key = execution_scope(path);
        let previous = registry
            .active
            .get(&key)
            .is_some_and(|active| active.owner.turn_id == turn_id)
            .then(|| registry.active.remove(&key));
        if registry
            .errors
            .get(&key)
            .is_some_and(|error| error.owner.turn_id == turn_id)
        {
            registry.errors.shift_remove(&key);
        }
        drop(registry);
        drop(previous);
    }
}

fn session_turn_is_active(path: &Utf8Path, turn_id: Option<&str>) -> bool {
    let Some(turn_id) = turn_id else { return false };
    SESSION_EXECUTIONS.lock().is_ok_and(|registry| {
        registry
            .active
            .get(&execution_scope(path))
            .is_some_and(|active| active.owner.turn_id == turn_id)
    })
}

/// Only a locally claimed turn can consume its own response. A foreign
/// or unverified executor is unavailable here, not proof of cancellation.
/// Hold the same lock as release/settlement through the signal write only.
pub(super) fn with_interaction_turn(
    attempt_dir: &Utf8Path,
    turn_id: &str,
    respond: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    let path = attempt_dir.join("acp.snapshot.json");
    let _guard = session_metadata_lock(&path)
        .lock()
        .map_err(|_| ownership::unverified())?;
    // A bare signal may predate lifecycle metadata. A managed operation
    // still needs proof of ownership if its submission has been lost.
    if let Some(value) = admission_metadata_base(&path)?
        && (value.get("promptSubmission").is_some() || value.get("lifecycleOperationId").is_some())
    {
        let submission = value
            .get("promptSubmission")
            .ok_or_else(ownership::unverified)?;
        let header = lifecycle_header_from_value(&value);
        if header.turn_id.as_deref() != Some(turn_id)
            || lifecycle_is_terminal(&header)
            || lifecycle_is_stopping(&header)
        {
            return Ok(false);
        }
        let registry = SESSION_EXECUTIONS
            .lock()
            .map_err(|_| ownership::unverified())?;
        let active = registry
            .active
            .get(&execution_scope(&path))
            .filter(|active| {
                active.holder == ExecutionLeaseHolder::Executor && active.owner.turn_id == turn_id
            })
            .ok_or_else(ownership::control_unavailable)?;
        if submission.get("executionLock").and_then(Value::as_str) != Some(active._lease.proof())
            || submission.get("turnId").and_then(Value::as_str) != Some(turn_id)
            || submission.get("operationId").and_then(Value::as_str)
                != header.operation_id.as_deref()
            || header.operation_id.as_deref() != Some(active.owner.operation_id.as_str())
        {
            return Err(ownership::unverified());
        }
    }
    respond()
}

fn metadata_writer(path: &Utf8Path) -> Result<AttemptLease> {
    AttemptLease::try_write(path.parent().ok_or_else(ownership::unverified)?)
}

fn session_metadata_lock(path: &Utf8Path) -> &'static Mutex<()> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.parent().unwrap_or(path).hash(&mut hasher);
    &SESSION_METADATA_LOCKS[(hasher.finish() as usize) % SESSION_METADATA_LOCK_STRIPES]
}

pub(crate) fn lifecycle_header_from_value(value: &Value) -> AcpLifecycleHeader {
    let persisted_availability = value
        .get("availability")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    let latest_turn_status = value
        .get("latestTurnStatus")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    let live_turn_activity = value
        .get("liveTurnActivity")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_else(|| {
            if latest_turn_status != AcpLatestTurnStatus::None {
                AcpLiveTurnActivity::Idle
            } else if persisted_availability == AcpSessionAvailability::Closing {
                AcpLiveTurnActivity::CancelRequested
            } else {
                AcpLiveTurnActivity::Idle
            }
        });
    let mut header = AcpLifecycleHeader {
        revision: value
            .get("acpRevision")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        turn_id: value
            .get("turnId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                value
                    .pointer("/promptRetry/promptId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
        prompt_event_id: value
            .get("promptEventId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                value
                    .pointer("/promptRetry/promptEventId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
        availability: persisted_availability,
        live_turn_activity,
        latest_turn_status,
        stop_reason: value
            .get("stopReason")
            .and_then(Value::as_str)
            .map(str::to_string),
        turn_error: value
            .get("turnError")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok()),
        operation_id: value
            .get("lifecycleOperationId")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    normalize_lifecycle_header(value, &mut header);
    header
}

fn session_availability_from_value(
    value: &Value,
    current: AcpSessionAvailability,
) -> AcpSessionAvailability {
    if current == AcpSessionAvailability::Restorable {
        return AcpSessionAvailability::Restorable;
    }
    if value
        .get("sessionId")
        .or_else(|| value.get("acpSessionId"))
        .and_then(Value::as_str)
        .is_some_and(|session_id| !session_id.trim().is_empty())
    {
        AcpSessionAvailability::Established
    } else {
        AcpSessionAvailability::Unavailable
    }
}

/// Enforces the canonical split between session availability, live turn
/// activity and the previous turn outcome. `closing` is a legacy transport
/// value and must never survive as the availability of a turn lifecycle.
fn normalize_lifecycle_header(value: &Value, header: &mut AcpLifecycleHeader) {
    if header.live_turn_activity != AcpLiveTurnActivity::Idle
        || header.latest_turn_status != AcpLatestTurnStatus::Failed
    {
        header.turn_error = None;
    }
    if header.availability == AcpSessionAvailability::Closing {
        header.availability = session_availability_from_value(value, header.availability);
    }
    if header.live_turn_activity != AcpLiveTurnActivity::Idle {
        header.latest_turn_status = AcpLatestTurnStatus::None;
        header.stop_reason = None;
    } else if header.latest_turn_status != AcpLatestTurnStatus::None {
        header.availability = session_availability_from_value(value, header.availability);
    }
}

enum AcpLifecycleTransition<'a> {
    PromptAdmitted(&'a AcpPromptSubmission),
    ExecutionClaimed,
    StopRequested {
        operation_id: &'a str,
    },
    TurnSettled {
        status: AcpLatestTurnStatus,
        reason: &'a str,
    },
}

fn reduce_lifecycle_header(
    value: &Value,
    current: AcpLifecycleHeader,
    transition: AcpLifecycleTransition<'_>,
) -> Result<AcpLifecycleHeader> {
    let was_cancel_requested = current.live_turn_activity == AcpLiveTurnActivity::CancelRequested;
    let mut next = current;
    next.revision = next.revision.saturating_add(1).max(1);
    match transition {
        AcpLifecycleTransition::PromptAdmitted(submission) => {
            next.turn_id = Some(submission.turn_id.clone());
            next.prompt_event_id = None;
            next.live_turn_activity = AcpLiveTurnActivity::Starting;
            next.latest_turn_status = AcpLatestTurnStatus::None;
            next.stop_reason = None;
            next.operation_id = Some(submission.operation_id.clone());
        }
        AcpLifecycleTransition::ExecutionClaimed => {
            next.live_turn_activity = AcpLiveTurnActivity::Accepted;
            next.latest_turn_status = AcpLatestTurnStatus::None;
            next.stop_reason = None;
        }
        AcpLifecycleTransition::StopRequested { operation_id } => {
            next.live_turn_activity = AcpLiveTurnActivity::CancelRequested;
            next.latest_turn_status = AcpLatestTurnStatus::None;
            next.stop_reason = None;
            next.operation_id = Some(operation_id.to_string());
            if next.turn_id.is_none() {
                next.turn_id = Some(format!("stop:{operation_id}"));
            }
        }
        AcpLifecycleTransition::TurnSettled { status, reason } => {
            if status == AcpLatestTurnStatus::None {
                anyhow::bail!("acp.lifecycle-terminal-status-required");
            }
            next.live_turn_activity = AcpLiveTurnActivity::Idle;
            // A durable cancellation request is the canonical user intent.
            // Provider completion/error callbacks may race with it, so they
            // cannot turn a cancelled turn into a successful terminal result.
            next.latest_turn_status = if was_cancel_requested {
                AcpLatestTurnStatus::Cancelled
            } else {
                status
            };
            next.stop_reason = Some(
                if next.latest_turn_status == AcpLatestTurnStatus::Cancelled {
                    "cancelled".to_string()
                } else {
                    reason.to_string()
                },
            );
        }
    }
    normalize_lifecycle_header(value, &mut next);
    validate_lifecycle_header(&next)?;
    Ok(next)
}

fn validate_lifecycle_header(header: &AcpLifecycleHeader) -> Result<()> {
    if header.live_turn_activity != AcpLiveTurnActivity::Idle
        && header.latest_turn_status != AcpLatestTurnStatus::None
    {
        anyhow::bail!("acp.lifecycle-active-turn-has-terminal-status");
    }
    if lifecycle_is_terminal(header) && header.availability == AcpSessionAvailability::Closing {
        anyhow::bail!("acp.lifecycle-terminal-session-closing");
    }
    Ok(())
}

pub(super) fn lifecycle_is_terminal(header: &AcpLifecycleHeader) -> bool {
    header.live_turn_activity == AcpLiveTurnActivity::Idle
        && header.latest_turn_status != AcpLatestTurnStatus::None
}

fn lifecycle_is_stopping(header: &AcpLifecycleHeader) -> bool {
    header.live_turn_activity == AcpLiveTurnActivity::CancelRequested
}

fn lifecycle_fingerprint(
    header: &AcpLifecycleHeader,
) -> (
    Option<&str>,
    Option<&str>,
    AcpSessionAvailability,
    AcpLiveTurnActivity,
    AcpLatestTurnStatus,
    Option<&str>,
) {
    (
        header.turn_id.as_deref(),
        header.prompt_event_id.as_deref(),
        header.availability,
        header.live_turn_activity,
        header.latest_turn_status,
        header.stop_reason.as_deref(),
    )
}

fn apply_lifecycle_header(value: &mut Value, header: &AcpLifecycleHeader) {
    let mut header = header.clone();
    normalize_lifecycle_header(value, &mut header);
    value["acpRevision"] = serde_json::json!(header.revision);
    value["availability"] = serde_json::to_value(header.availability).unwrap_or(Value::Null);
    value["liveTurnActivity"] =
        serde_json::to_value(header.live_turn_activity).unwrap_or(Value::Null);
    value["latestTurnStatus"] =
        serde_json::to_value(header.latest_turn_status).unwrap_or(Value::Null);
    if let Some(error) = &header.turn_error {
        value["turnError"] = serde_json::to_value(error).unwrap_or(Value::Null);
    } else if let Some(object) = value.as_object_mut() {
        object.remove("turnError");
    }
    for (key, field) in [
        ("turnId", header.turn_id.as_ref()),
        ("promptEventId", header.prompt_event_id.as_ref()),
        ("stopReason", header.stop_reason.as_ref()),
        ("lifecycleOperationId", header.operation_id.as_ref()),
    ] {
        if let Some(field) = field {
            value[key] = Value::String(field.clone());
        } else if let Some(object) = value.as_object_mut() {
            object.remove(key);
        }
    }
}

/// Applies the Runtime-control projection without replacing the canonical ACP
/// lifecycle stored in the same metadata file. Runtime control and turn
/// lifecycle are separate domains, but sharing one JSON document means every
/// writer must participate in the same file-level transaction.
pub fn patch_session_runtime_control(
    path: &Utf8Path,
    cursor: Option<&AcpRuntimeControlCursor>,
    timeline_scan_complete: bool,
) -> Result<()> {
    patch_session_metadata(path, |value| {
        if let Some(cursor) = cursor {
            value["runtimeControl"] = serde_json::to_value(cursor)?;
        }
        if timeline_scan_complete {
            value["runtimeControlTimelineScanComplete"] = Value::Bool(true);
        }
        Ok(())
    })
    .map(drop)
}

/// Applies a non-lifecycle metadata update against the latest snapshot while
/// holding the same metadata transaction used by lifecycle admission and
/// settlement. Callers must only patch their own projection fields; the
/// canonical lifecycle header is restored from the value read under the lock
/// before the file is written.
pub fn patch_session_metadata<F>(path: &Utf8Path, patch: F) -> Result<Value>
where
    F: FnOnce(&mut Value) -> Result<()>,
{
    let _lease = metadata_writer(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    let mut value = if let Some(value) = admission_metadata_base(path)? {
        value
    } else {
        serde_json::json!({
            "availability": "unavailable",
            "liveTurnActivity": "idle",
            "latestTurnStatus": "none",
            "restored": false,
            "createdAt": current_timestamp(),
        })
    };
    let canonical_header = lifecycle_header_from_value(&value);
    patch(&mut value)?;
    apply_lifecycle_header(&mut value, &canonical_header);
    validate_lifecycle_header(&canonical_header)?;
    ensure_parent_dir(path)?;
    write_json(path, &value)?;
    Ok(value)
}

fn prompt_submission_from_value(value: &Value) -> Result<Option<AcpPromptSubmission>> {
    value
        .get("promptSubmission")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

fn classify_existing_turn(
    value: &Value,
    submission: &AcpPromptSubmission,
) -> Result<Option<AcpTurnAdmission>> {
    let current = lifecycle_header_from_value(value);
    if current.turn_id.as_deref() != Some(submission.turn_id.as_str()) {
        return Ok(None);
    }
    if let Some(persisted) = prompt_submission_from_value(value)?
        && (persisted.input != submission.input
            || persisted.attachment_paths != submission.attachment_paths)
    {
        anyhow::bail!("acp.prompt-submission-conflict");
    }
    if lifecycle_is_terminal(&current) || lifecycle_is_stopping(&current) {
        Ok(Some(AcpTurnAdmission::ExistingTerminal(current)))
    } else {
        Ok(Some(AcpTurnAdmission::ExistingActive(current)))
    }
}

/// Read the same metadata that admission will use, without attempting
/// orphan recovery while a queue writer owns the attempt.
pub(super) fn read_admission_header(path: &Utf8Path) -> Result<Option<AcpLifecycleHeader>> {
    let _guard = session_metadata_lock(path)
        .lock()
        .map_err(|_| ownership::unverified())?;
    Ok(admission_metadata_base(path)?
        .as_ref()
        .map(lifecycle_header_from_value))
}

pub fn inspect_session_turn(
    path: &Utf8Path,
    submission: &AcpPromptSubmission,
) -> Result<Option<AcpTurnAdmission>> {
    // Only explicit admission/Stop/re-entry may reconcile a prior executor.
    let _ = reconcile_orphaned_session_turn(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    admission_metadata_base(path)?
        .as_ref()
        .map(|value| classify_existing_turn(value, submission))
        .transpose()
        .map(Option::flatten)
}

pub fn read_session_prompt_submission(
    path: &Utf8Path,
    turn_id: &str,
) -> Result<Option<AcpPromptSubmission>> {
    let _guard = session_metadata_lock(path).lock().unwrap();
    if !path.exists() {
        return Ok(None);
    }
    let value = read_json::<Value>(path)?;
    let submission = prompt_submission_from_value(&value)?;
    Ok(submission.filter(|submission| submission.turn_id == turn_id))
}

/// Atomically claims an admitted turn for provider execution. The admission
/// revision and operation identity fence a delayed executor from a newer turn
/// or a duplicate executor that has already claimed this one.
pub fn claim_session_turn_for_execution(
    path: &Utf8Path,
    turn_id: &str,
    expected_revision: u64,
    expected_operation_id: &str,
) -> Result<AcpTurnExecutionClaim> {
    if expected_operation_id.trim().is_empty() {
        return Ok(AcpTurnExecutionClaim::Stale);
    }
    let expected = AcpLifecycleOwner {
        turn_id: turn_id.to_owned(),
        operation_id: expected_operation_id.to_owned(),
        revision: expected_revision,
    };
    claim_session_execution(path, &expected, |_| Ok(()), None).map(|(_, claim)| claim)
}

/// Claim the payload from the same snapshot as the admission. A caller that
/// already acknowledged the submission must also report an exited starter,
/// even if replacing the snapshot fails.
pub fn claim_session_prompt_for_execution(
    path: &Utf8Path,
    expected: &AcpLifecycleOwner,
    notify_failure: impl Fn(&RuntimeErrorInfo),
) -> Result<(AcpPromptSubmission, AcpTurnExecutionClaim)> {
    claim_session_execution(
        path,
        expected,
        |value| {
            value
                .map(prompt_submission_from_value)
                .transpose()?
                .flatten()
                .filter(|submission| {
                    submission.turn_id == expected.turn_id
                        && submission.operation_id == expected.operation_id
                })
                .ok_or_else(|| {
                    crate::runtime_error::runtime_error(manual_runtime_error_info(
                        RuntimeErrorDomain::Internal,
                        "conversation.prompt-submission-missing",
                        "",
                        serde_json::json!({ "turnId": expected.turn_id }),
                    ))
                })
        },
        Some(&notify_failure),
    )
}

fn claim_session_execution<T>(
    path: &Utf8Path,
    expected: &AcpLifecycleOwner,
    payload: impl FnOnce(Option<&Value>) -> Result<T>,
    notify_failure: Option<&dyn Fn(&RuntimeErrorInfo)>,
) -> Result<(T, AcpTurnExecutionClaim)> {
    let guard = session_metadata_lock(path)
        .lock()
        .map_err(|_| ownership::unverified())?;
    let key = execution_scope(path);
    // Admission, Stop, release and promotion all use this metadata lock.
    // Keep the owner registered during I/O without holding the global registry.
    let starter = SESSION_EXECUTIONS
        .lock()
        .map_err(|_| ownership::unverified())?
        .active
        .get(&key)
        .filter(|active| {
            !expected.operation_id.trim().is_empty()
                && active.owner == *expected
                && active.holder != ExecutionLeaseHolder::Executor
        })
        .map(|active| active.holder);
    let claimable = starter == Some(ExecutionLeaseHolder::Starter);
    let result = (|| -> Result<_> {
        let value = path
            .try_exists()?
            .then(|| read_json::<Value>(path))
            .transpose()?;
        let payload = payload(value.as_ref())?;
        let claim = match value {
            Some(value) => commit_execution_claim(path, expected, value, claimable)?,
            None => AcpTurnExecutionClaim::Stale,
        };
        Ok((payload, claim))
    })();
    if starter.is_none() {
        return result;
    }
    if let Ok((_, AcpTurnExecutionClaim::Claimed(owner))) = &result {
        let mut registry = SESSION_EXECUTIONS.lock().unwrap_or_else(|e| e.into_inner());
        let active = registry
            .active
            .get_mut(&key)
            .ok_or_else(ownership::unverified)?;
        active.owner = owner.clone();
        active.holder = ExecutionLeaseHolder::Executor;
        return result;
    }
    let failure = if let (Err(error), Some(notify)) = (&result, notify_failure) {
        let info = normalize_runtime_error(error);
        observe_session_execution_error(path, expected, &info).then_some((notify, info))
    } else {
        None
    };
    // Never invoke a callback under the metadata lock. Keep this starter's
    // writer lease until publication and any terminal write have finished.
    let _starter = SESSION_EXECUTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active
        .remove(&key);
    drop(guard);
    if let Some((notify, info)) = failure {
        notify(&info);
        return Err(crate::runtime_error::runtime_error(info));
    }
    result
}

fn commit_execution_claim(
    path: &Utf8Path,
    expected: &AcpLifecycleOwner,
    mut value: Value,
    claimable: bool,
) -> Result<AcpTurnExecutionClaim> {
    let current = lifecycle_header_from_value(&value);
    if !expected.matches_header(&current) {
        return Ok(AcpTurnExecutionClaim::Stale);
    }
    if lifecycle_is_terminal(&current) {
        return Ok(AcpTurnExecutionClaim::AlreadySettled(current));
    }
    if !claimable
        || current.latest_turn_status != AcpLatestTurnStatus::None
        || current.live_turn_activity != AcpLiveTurnActivity::Starting
    {
        return Ok(AcpTurnExecutionClaim::Stale);
    }
    let accepted =
        reduce_lifecycle_header(&value, current, AcpLifecycleTransition::ExecutionClaimed)?;
    apply_lifecycle_header(&mut value, &accepted);
    value["updatedAt"] = Value::String(current_timestamp());
    write_json(path, &value)?;
    Ok(AcpTurnExecutionClaim::Claimed(AcpLifecycleOwner {
        revision: accepted.revision,
        ..expected.clone()
    }))
}

fn is_auto_retryable_failure(header: &AcpLifecycleHeader, owner: &AcpLifecycleOwner) -> bool {
    header.turn_id.as_deref() == Some(owner.turn_id.as_str())
        && header.operation_id.as_deref() == Some(owner.operation_id.as_str())
        && header.live_turn_activity == AcpLiveTurnActivity::Idle
        && header.latest_turn_status == AcpLatestTurnStatus::Failed
        && header.turn_error.as_ref().is_some_and(|error| {
            error.recovery == crate::runtime_error::RecoveryMode::Auto
                && error.retry_policy.is_some()
        })
}

/// Pin the terminal revision of the operation that actually ran, before scheduler backoff.
/// A newer failure of the same logical prompt is not authority to retry it.
pub(crate) fn failed_auto_retry_owner(
    path: &Utf8Path,
    claimed: &AcpLifecycleOwner,
    error: &RuntimeErrorInfo,
) -> Result<Option<AcpLifecycleOwner>> {
    let Some(header) = read_lifecycle_header_snapshot(path)? else {
        return Ok(None);
    };
    // The snapshot reader has released the session metadata lock.
    #[cfg(test)]
    if let Some(hook) = AFTER_FAILED_RETRY_SNAPSHOT.take() {
        hook(path);
    }
    Ok((is_auto_retryable_failure(&header, claimed)
        && header.revision > claimed.revision
        && error.recovery == crate::runtime_error::RecoveryMode::Auto
        && header
            .turn_error
            .as_ref()
            .is_some_and(|failed| failed.code == error.code))
    .then(|| AcpLifecycleOwner {
        revision: header.revision,
        ..claimed.clone()
    }))
}

/// Only the scheduler can reopen a failed operation. Consume the exact failure and
/// claim its successor in one transaction; ordinary duplicate admissions stay terminal.
pub(crate) fn claim_session_auto_retry(
    path: &Utf8Path,
    submission: &AcpPromptSubmission,
    failed: &AcpLifecycleOwner,
) -> Result<AcpTurnExecutionClaim> {
    // A scheduler retry is a new operation on the same prompt. Use the same
    // writer and queue admission order as the initial turn before taking metadata.
    let lease = metadata_writer(path)?;
    let _queue = lease.lock_prompt_queue()?;
    super::prompt_queue::verify_admission_under_queue_lock(&lease, path, &submission.turn_id)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    if !path.exists()
        || submission.turn_id != failed.turn_id
        || submission.operation_id.trim().is_empty()
        || submission.operation_id == failed.operation_id
    {
        return Ok(AcpTurnExecutionClaim::Stale);
    }
    let mut value: Value = read_json(path)?;
    let current = lifecycle_header_from_value(&value);
    if current.revision != failed.revision
        // Do not authorize a retry from a fallback inferred for display.
        || !value["turnId"].is_string()
        || value["liveTurnActivity"] != "idle"
        || !is_auto_retryable_failure(&current, failed)
        || !prompt_submission_from_value(&value)?.is_some_and(|prior| {
            prior.turn_id == failed.turn_id && prior.operation_id == failed.operation_id
                && prior.cwd == submission.cwd && prior.adapter_id == submission.adapter_id
                && prior.input == submission.input && prior.attachment_paths == submission.attachment_paths
        })
    {
        return Ok(AcpTurnExecutionClaim::Stale);
    }
    // Same user event, new operation. Only the runtime records promptRetry.
    let prompt_event_id = current.prompt_event_id.clone();
    let mut starting = reduce_lifecycle_header(
        &value,
        current,
        AcpLifecycleTransition::PromptAdmitted(submission),
    )?;
    starting.prompt_event_id = prompt_event_id;
    let accepted =
        reduce_lifecycle_header(&value, starting, AcpLifecycleTransition::ExecutionClaimed)?;
    apply_lifecycle_header(&mut value, &accepted);
    value["promptSubmission"] = serde_json::to_value(submission)?;
    value["promptSubmission"]["executionLock"] = Value::String(lease.proof().into());
    value["updatedAt"] = Value::String(submission.admitted_at.clone());
    write_json(path, &value)?;
    let owner = AcpLifecycleOwner {
        turn_id: submission.turn_id.clone(),
        operation_id: submission.operation_id.clone(),
        revision: accepted.revision,
    };
    // Unlike begin_session_turn this operation already committed ExecutionClaimed.
    mark_session_turn_active(
        path,
        owner.clone(),
        lease.share_writer(),
        ExecutionLeaseHolder::Executor,
    );
    Ok(AcpTurnExecutionClaim::Claimed(owner))
}

/// Admits and claims an orchestrated ACP prompt at the provider boundary.
///
/// A scheduler may rebuild the provider runtime for the same logical turn
/// after a recoverable startup/transport failure. In that case the durable
/// lifecycle is already `accepted`; the process-local active-turn registry
/// proves that this is the same in-process execution generation, so the exact
/// owner can be reused. A stop or terminal transition always wins because the
/// header is rechecked under the metadata lock before an existing owner is
/// returned.
pub fn admit_session_turn_for_execution(
    path: &Utf8Path,
    submission: &AcpPromptSubmission,
) -> Result<AcpTurnExecutionClaim> {
    let admission = begin_session_turn(path, submission)?;
    let header = admission.header();
    match admission {
        AcpTurnAdmission::ExistingTerminal(header) => {
            Ok(AcpTurnExecutionClaim::AlreadySettled(header))
        }
        AcpTurnAdmission::Started(_)
            if header.live_turn_activity == AcpLiveTurnActivity::Starting =>
        {
            claim_session_turn_for_execution(
                path,
                &submission.turn_id,
                header.revision,
                &submission.operation_id,
            )
        }
        AcpTurnAdmission::ExistingActive(_)
            if header.live_turn_activity == AcpLiveTurnActivity::Starting =>
        {
            let Some(operation_id) = header.operation_id.as_deref() else {
                return Ok(AcpTurnExecutionClaim::Stale);
            };
            claim_session_turn_for_execution(
                path,
                &submission.turn_id,
                header.revision,
                operation_id,
            )
        }
        AcpTurnAdmission::ExistingActive(_)
            if matches!(
                header.live_turn_activity,
                AcpLiveTurnActivity::Accepted | AcpLiveTurnActivity::Running
            ) =>
        {
            let expected_revision = header.revision;
            let expected_operation_id = header.operation_id.clone();
            let _guard = session_metadata_lock(path).lock().unwrap();
            if !path.exists() || !session_turn_is_active(path, Some(&submission.turn_id)) {
                return Ok(AcpTurnExecutionClaim::Stale);
            }
            let current = lifecycle_header_from_value(&read_json::<Value>(path)?);
            if current.turn_id.as_deref() != Some(submission.turn_id.as_str())
                || current.operation_id != expected_operation_id
                || current.revision != expected_revision
                || !matches!(
                    current.live_turn_activity,
                    AcpLiveTurnActivity::Accepted | AcpLiveTurnActivity::Running
                )
            {
                return Ok(AcpTurnExecutionClaim::Stale);
            }
            let Some(operation_id) = current.operation_id else {
                return Ok(AcpTurnExecutionClaim::Stale);
            };
            Ok(AcpTurnExecutionClaim::Claimed(AcpLifecycleOwner {
                turn_id: submission.turn_id.clone(),
                operation_id,
                revision: current.revision,
            }))
        }
        _ => Ok(AcpTurnExecutionClaim::Stale),
    }
}

pub fn reconcile_orphaned_session_turn(path: &Utf8Path) -> Result<Option<AcpLifecycleHeader>> {
    let Some(current) = read_lifecycle_header_snapshot(path)? else {
        return Ok(None);
    };
    if current.live_turn_activity == AcpLiveTurnActivity::Idle
        || session_turn_is_active(path, current.turn_id.as_deref())
    {
        return Ok(None);
    }
    let owner = AcpLifecycleOwner {
        turn_id: current.turn_id.ok_or_else(ownership::unverified)?,
        operation_id: current.operation_id.ok_or_else(ownership::unverified)?,
        revision: current.revision,
    };
    let dir = path.parent().ok_or_else(ownership::unverified)?;
    let lease = AttemptLease::try_maintenance(dir)?;
    reconcile_orphaned_session_turn_under_lease(&lease, path, &owner)
}

/// The command layer checks the caller's locator, branch and workflow owner.
/// Re-read the exact metadata generation after fencing all local and foreign
/// writers. In particular, a free file lock alone says nothing about a turn
/// that predates this protocol or a lock file that has since been replaced.
pub fn reconcile_orphaned_session_turn_under_lease(
    lease: &AttemptLease,
    path: &Utf8Path,
    expected: &AcpLifecycleOwner,
) -> Result<Option<AcpLifecycleHeader>> {
    let dir = path.parent().ok_or_else(ownership::unverified)?;
    if !lease.is_maintenance()
        || !lease.covers(dir)
        || !matches!(
            path.file_name(),
            Some("acp.snapshot.json" | "acp.session.json")
        )
    {
        return Err(ownership::unverified());
    }
    if super::client::prompt_activity(dir).is_some()
        || super::client::direct_background_control(dir).is_some()
        || super::prompt_queue::has_dispatch_in_progress(dir)?
    {
        return Ok(None);
    }
    let _guard = session_metadata_lock(path)
        .lock()
        .map_err(|_| ownership::unverified())?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut value = read_json::<Value>(path)?;
    let current = lifecycle_header_from_value(&value);
    if current.live_turn_activity == AcpLiveTurnActivity::Idle
        || current.turn_id.as_deref() != Some(&expected.turn_id)
        || current.operation_id.as_deref() != Some(&expected.operation_id)
        || current.revision != expected.revision
    {
        return Ok(None);
    }
    let submission = prompt_submission_from_value(&value)
        .map_err(|_| ownership::unverified())?
        .ok_or_else(ownership::unverified)?;
    if !(1..u64::MAX).contains(&current.revision)
        || expected.turn_id.trim().is_empty()
        || expected.operation_id.trim().is_empty()
        || submission.turn_id != expected.turn_id
        || submission.operation_id.trim().is_empty()
        || (!lifecycle_is_stopping(&current) && submission.operation_id != expected.operation_id)
        || value
            .pointer("/promptSubmission/executionLock")
            .and_then(Value::as_str)
            != Some(lease.proof())
    {
        return Err(ownership::unverified());
    }
    let persisted_error = persisted_turn_error(&value).or_else(|| {
        session_execution_error(dir)
            .filter(|failure| {
                current.turn_id.as_deref() == Some(&failure.owner.turn_id)
                    && current.operation_id.as_deref() == Some(&failure.owner.operation_id)
            })
            .map(|failure| failure.error)
    });
    let was_stopping = lifecycle_is_stopping(&current);
    let has_structured_error = !turn_error_is_placeholder(persisted_error.as_ref());
    let (latest_turn_status, stop_reason) = if was_stopping {
        // A durable stop is already user intent. Once its owning process is
        // gone, preserve that intent instead of leaving CancelRequested
        // without a possible finalizer.
        (AcpLatestTurnStatus::Cancelled, "cancelled")
    } else if has_structured_error {
        (AcpLatestTurnStatus::Failed, "runtime-error")
    } else {
        (AcpLatestTurnStatus::Failed, "process-interrupted")
    };
    let mut terminal = reduce_lifecycle_header(
        &value,
        current,
        AcpLifecycleTransition::TurnSettled {
            status: latest_turn_status,
            reason: stop_reason,
        },
    )?;
    if terminal.latest_turn_status == AcpLatestTurnStatus::Failed {
        terminal.turn_error = if has_structured_error {
            persisted_error
        } else {
            Some(placeholder_turn_execution_error(
                "ACP session turn was interrupted before a terminal result was recorded",
            ))
        };
    }
    apply_lifecycle_header(&mut value, &terminal);
    value["updatedAt"] = Value::String(current_timestamp());
    // A failed second write must leave queued work paused, never replayable.
    super::prompt_queue::suspend_interrupted_turn_under_lease(lease)?;
    write_json(path, &value)?;
    clear_session_turn_active(path, terminal.turn_id.as_deref());
    Ok(Some(terminal))
}

/// Merge a metadata rewrite with the durable ACP lifecycle header. A late
/// accepted/running write for the same logical turn can never overwrite an
/// already committed terminal state.
fn merge_session_lifecycle(current: Option<&Value>, incoming: &mut Value) {
    let Some(current) = current else {
        let mut header = lifecycle_header_from_value(incoming);
        header.revision = header.revision.max(1);
        apply_lifecycle_header(incoming, &header);
        return;
    };
    let current_header = lifecycle_header_from_value(current);
    let mut incoming_header = lifecycle_header_from_value(incoming);
    let incoming_turn_id = incoming_header.turn_id.clone();
    let incoming_operation_id = incoming_header.operation_id.clone();
    let has_lifecycle_owner = incoming_turn_id.is_some() && incoming_operation_id.is_some();
    if let Some(prompt_submission) = current.get("promptSubmission") {
        incoming["promptSubmission"] = prompt_submission.clone();
    }
    // Runtime control is a separate domain sharing this file. Provider
    // metadata is assembled before it acquires the file transaction, so its
    // copy may be older than a just-committed continue/interruption cursor.
    for key in ["runtimeControl", "runtimeControlTimelineScanComplete"] {
        if let Some(field) = current.get(key) {
            incoming[key] = field.clone();
        } else if let Some(object) = incoming.as_object_mut() {
            object.remove(key);
        }
    }
    // The effective launch configuration becomes the initial mutable session
    // override when provider metadata first establishes the ACP session. Once
    // a session id is durable, these fields are command-owned: their absence
    // means the user selected "unspecified" and a stale provider rewrite must
    // not resurrect its older copy.
    let session_config_initialized = current
        .get("sessionId")
        .and_then(Value::as_str)
        .is_some_and(|session_id| !session_id.trim().is_empty());
    for key in [
        "modelOverride",
        crate::acp::session_config::ACP_MODEL_SELECTION_REVISION_KEY,
        "permissionModeOverride",
        "autoAccept",
        "configOptionOverrides",
        "modelBoundOverrides",
        "configCatalogRefreshRequiredAt",
    ] {
        if let Some(field) = current.get(key) {
            incoming[key] = field.clone();
        } else if session_config_initialized && let Some(object) = incoming.as_object_mut() {
            object.remove(key);
        }
    }
    if has_lifecycle_owner
        && incoming_turn_id.is_some()
        && current_header.turn_id.is_some()
        && incoming_turn_id != current_header.turn_id
    {
        // A provider object created before a later admission may finish after
        // the newer turn is durable. Preserve the newer canonical lifecycle;
        // its non-lifecycle fields are still allowed to merge below.
        apply_lifecycle_header(incoming, &current_header);
        return;
    }
    if has_lifecycle_owner
        && incoming_operation_id.is_some()
        && current_header.operation_id.is_some()
        && incoming_operation_id != current_header.operation_id
    {
        apply_lifecycle_header(incoming, &current_header);
        return;
    }
    if !has_lifecycle_owner {
        // Catalog/diagnostic rewrites do not own turn lifecycle. Keep the
        // current header verbatim instead of inferring identity from it.
        apply_lifecycle_header(incoming, &current_header);
        return;
    }
    let same_owner = incoming_header.turn_id == current_header.turn_id
        && incoming_header.operation_id == current_header.operation_id;
    if same_owner
        && lifecycle_is_terminal(&current_header)
        && (!lifecycle_is_terminal(&incoming_header)
            || incoming_header.latest_turn_status != current_header.latest_turn_status)
    {
        apply_lifecycle_header(incoming, &current_header);
        return;
    }
    if same_owner
        && lifecycle_is_stopping(&current_header)
        && !lifecycle_is_terminal(&incoming_header)
        && !lifecycle_is_stopping(&incoming_header)
    {
        apply_lifecycle_header(incoming, &current_header);
        return;
    }
    if same_owner {
        if lifecycle_is_terminal(&current_header) {
            incoming_header.turn_error = current_header.turn_error.clone();
        }
        // Running metadata is produced by the executor that owns this
        // generation. Keeping its revision stable lets that executor settle a
        // provider failure with an exact CAS check. A terminal write closes
        // the generation and invalidates any later callback from it.
        incoming_header.revision =
            if lifecycle_is_terminal(&incoming_header) && !lifecycle_is_terminal(&current_header) {
                current_header.revision.saturating_add(1).max(1)
            } else {
                current_header.revision
            };
    } else if lifecycle_fingerprint(&incoming_header) == lifecycle_fingerprint(&current_header) {
        incoming_header.revision = incoming_header.revision.max(current_header.revision);
    } else {
        incoming_header.revision = incoming_header
            .revision
            .max(current_header.revision.saturating_add(1));
    }
    apply_lifecycle_header(incoming, &incoming_header);
}

pub fn write_session_metadata(path: &Utf8Path, metadata: &AcpSessionMetadata) -> Result<()> {
    let _lease = metadata_writer(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    let current = path
        .exists()
        .then(|| read_json::<Value>(path))
        .transpose()?;
    let mut incoming = serde_json::to_value(metadata)?;
    merge_session_lifecycle(current.as_ref(), &mut incoming);
    write_json(path, &incoming)?;
    let header = lifecycle_header_from_value(&incoming);
    if lifecycle_is_terminal(&header) {
        clear_session_turn_active(path, header.turn_id.as_deref());
    }
    Ok(())
}

/// Writes provider-owned session metadata only while the execution claim is
/// still the canonical lifecycle owner. A stop, terminal transition, or newer
/// turn advances ownership and turns every delayed provider write into a
/// stale no-op.
pub fn write_session_metadata_owned(
    path: &Utf8Path,
    metadata: &AcpSessionMetadata,
    owner: &AcpLifecycleOwner,
) -> Result<Option<AcpLifecycleHeader>> {
    let _lease = metadata_writer(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    if !path.exists() {
        return Ok(None);
    }
    let current = read_json::<Value>(path)?;
    let current_header = lifecycle_header_from_value(&current);
    if current_header.turn_id.as_deref() != Some(owner.turn_id.as_str())
        || current_header.operation_id.as_deref() != Some(owner.operation_id.as_str())
        || current_header.revision != owner.revision
    {
        return Ok(None);
    }

    let mut incoming = serde_json::to_value(metadata)?;
    let mut incoming_header = lifecycle_header_from_value(&incoming);
    incoming_header.turn_id = Some(owner.turn_id.clone());
    incoming_header.operation_id = Some(owner.operation_id.clone());
    incoming_header.revision = owner.revision;
    apply_lifecycle_header(&mut incoming, &incoming_header);
    merge_session_lifecycle(Some(&current), &mut incoming);
    write_json(path, &incoming)?;
    let updated = lifecycle_header_from_value(&incoming);
    if lifecycle_is_terminal(&updated) {
        clear_session_turn_active(path, updated.turn_id.as_deref());
    }
    Ok(Some(updated))
}

/// Admission and the provider boundary both verify the protected timeline.
/// No metadata/registry lock may be held across the tail check.
pub(super) fn verify_prompt_timeline(lease: &AttemptLease) -> Result<()> {
    super::timeline::maintenance::verify_execution(lease)
}

/// Reliably accepts one logical prompt turn before provider initialization.
/// The durable header is the admission record used by UI projection and stop;
/// provider work must not start until this write succeeds.
pub fn begin_session_turn(
    path: &Utf8Path,
    submission: &AcpPromptSubmission,
) -> Result<AcpTurnAdmission> {
    let lease = metadata_writer(path)?;
    let _queue = lease.lock_prompt_queue()?;
    super::prompt_queue::verify_admission_under_queue_lock(&lease, path, &submission.turn_id)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    let mut value = admission_metadata_base(path)?.unwrap_or_else(|| {
        serde_json::json!({
            "adapterId": submission.adapter_id,
            "adapterDisplayName": submission.adapter_display_name,
            "cwd": submission.cwd,
            "availability": "unavailable",
            "latestTurnStatus": "none",
            "restored": false,
            "capabilities": {},
            "createdAt": submission.admitted_at,
            "updatedAt": submission.admitted_at,
        })
    });
    if let Some(existing) = classify_existing_turn(&value, submission)? {
        return Ok(existing);
    }
    let current = lifecycle_header_from_value(&value);
    if current.live_turn_activity != AcpLiveTurnActivity::Idle {
        anyhow::bail!("acp.prompt-session-busy");
    }
    let starting = reduce_lifecycle_header(
        &value,
        current,
        AcpLifecycleTransition::PromptAdmitted(submission),
    )?;
    apply_lifecycle_header(&mut value, &starting);
    value["promptSubmission"] = serde_json::to_value(submission)?;
    value["promptSubmission"]["executionLock"] = Value::String(lease.proof().into());
    value["updatedAt"] = Value::String(submission.admitted_at.clone());
    write_json(path, &value)?;
    mark_session_turn_active(
        path,
        AcpLifecycleOwner {
            turn_id: submission.turn_id.clone(),
            operation_id: submission.operation_id.clone(),
            revision: starting.revision,
        },
        lease.share_writer(),
        ExecutionLeaseHolder::Starter,
    );
    Ok(AcpTurnAdmission::Started(starting))
}

/// Settles a background submission only while the same logical turn still
/// owns the lifecycle header. A late failure can therefore never terminate a
/// newer follow-up admitted after it. Completions keep the claim-generation
/// CAS; a known structured failure for that same turn may still persist after
/// revision drift or a reasonless placeholder terminal.
pub fn persist_session_turn_terminal_owned(
    path: &Utf8Path,
    turn_id: &str,
    operation_id: Option<&str>,
    expected_revision: u64,
    latest_turn_status: AcpLatestTurnStatus,
    stop_reason: &str,
    decided_at: &str,
) -> Result<Option<AcpLifecycleHeader>> {
    persist_session_turn_terminal_with_error_owned(
        path,
        turn_id,
        operation_id,
        expected_revision,
        latest_turn_status,
        stop_reason,
        decided_at,
        None,
    )
}

pub fn persist_session_turn_failure_owned(
    path: &Utf8Path,
    owner: &AcpLifecycleOwner,
    error: &RuntimeErrorInfo,
    decided_at: &str,
) -> Result<Option<AcpLifecycleHeader>> {
    persist_session_turn_terminal_with_error_owned(
        path,
        &owner.turn_id,
        Some(&owner.operation_id),
        owner.revision,
        AcpLatestTurnStatus::Failed,
        "runtime-error",
        decided_at,
        Some(error),
    )
}

fn persisted_turn_error(value: &Value) -> Option<RuntimeErrorInfo> {
    value
        .get("turnError")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

fn turn_error_is_placeholder(error: Option<&RuntimeErrorInfo>) -> bool {
    match error {
        None => true,
        Some(error) => error.code_str() == ACP_TURN_EXECUTION_FAILED_CODE,
    }
}

fn placeholder_turn_execution_error(diagnostic: &str) -> RuntimeErrorInfo {
    manual_runtime_error_info(
        RuntimeErrorDomain::Internal,
        ACP_TURN_EXECUTION_FAILED_CODE,
        diagnostic,
        serde_json::json!({}),
    )
}

fn should_upgrade_failed_turn_error(
    current: &AcpLifecycleHeader,
    incoming_status: AcpLatestTurnStatus,
    incoming_error: Option<&RuntimeErrorInfo>,
) -> bool {
    incoming_status == AcpLatestTurnStatus::Failed
        && current.latest_turn_status == AcpLatestTurnStatus::Failed
        && incoming_error.is_some_and(|error| !turn_error_is_placeholder(Some(error)))
        && turn_error_is_placeholder(current.turn_error.as_ref())
}

fn persist_session_turn_terminal_with_error_owned(
    path: &Utf8Path,
    turn_id: &str,
    operation_id: Option<&str>,
    expected_revision: u64,
    latest_turn_status: AcpLatestTurnStatus,
    stop_reason: &str,
    decided_at: &str,
    error: Option<&RuntimeErrorInfo>,
) -> Result<Option<AcpLifecycleHeader>> {
    let _lease = metadata_writer(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    if !path.exists() {
        return Ok(None);
    }
    let mut value = read_json::<Value>(path)?;
    let current = lifecycle_header_from_value(&value);
    if current.turn_id.as_deref() != Some(turn_id)
        || current.operation_id.as_deref() != operation_id
    {
        return Ok(None);
    }
    if lifecycle_is_terminal(&current) {
        if should_upgrade_failed_turn_error(&current, latest_turn_status, error) {
            let mut terminal = current;
            terminal.revision = terminal.revision.saturating_add(1).max(1);
            terminal.turn_error = error.cloned();
            if terminal.stop_reason.as_deref() == Some("process-interrupted") {
                terminal.stop_reason = Some(stop_reason.to_string());
            }
            apply_lifecycle_header(&mut value, &terminal);
            value["updatedAt"] = Value::String(decided_at.to_string());
            write_json(path, &value)?;
            clear_session_turn_active(path, terminal.turn_id.as_deref());
            return Ok(Some(terminal));
        }
        if current.revision != expected_revision {
            return Ok(None);
        }
        return Ok(Some(current));
    }
    // Completions and cancellations keep the claim-generation CAS. A known
    // failure for the same turn+operation must still land after metadata
    // revision drift or a reasonless placeholder terminal.
    if error.is_none() && current.revision != expected_revision {
        return Ok(None);
    }
    let mut terminal = reduce_lifecycle_header(
        &value,
        current,
        AcpLifecycleTransition::TurnSettled {
            status: latest_turn_status,
            reason: stop_reason,
        },
    )?;
    if terminal.latest_turn_status == AcpLatestTurnStatus::Failed {
        terminal.turn_error = error.cloned();
    }
    apply_lifecycle_header(&mut value, &terminal);
    value["updatedAt"] = Value::String(decided_at.to_string());
    write_json(path, &value)?;
    clear_session_turn_active(path, terminal.turn_id.as_deref());
    Ok(Some(terminal))
}

/// Persist the stop-accepted control fact without opening timeline, raw or
/// diagnostics files. The provider finalizer later advances this same header
/// to an idle terminal revision.
pub fn request_session_stop(
    path: &Utf8Path,
    operation_id: &str,
    decided_at: &str,
) -> Result<AcpLifecycleHeader> {
    Ok(request_session_stop_outcome(path, operation_id, decided_at)?.lifecycle)
}

/// Persist a stop intent and report whether this invocation acquired the
/// durable owner for provider cancellation. The owner is intentionally
/// returned only for a newly accepted stop; terminal and duplicate requests
/// are idempotent no-ops and must not touch a later turn's provider control.
pub fn request_session_stop_outcome(
    path: &Utf8Path,
    operation_id: &str,
    decided_at: &str,
) -> Result<AcpStopRequestOutcome> {
    let _lease = metadata_writer(path).map_err(|_| ownership::control_unavailable())?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    let mut value = if let Some(value) = admission_metadata_base(path)? {
        value
    } else {
        serde_json::json!({
            "availability": "unavailable",
            "latestTurnStatus": "none",
            "createdAt": decided_at,
        })
    };
    let current = lifecycle_header_from_value(&value);
    if lifecycle_is_terminal(&current)
        || lifecycle_is_stopping(&current)
        || (current.live_turn_activity == AcpLiveTurnActivity::Idle
            && current.latest_turn_status == AcpLatestTurnStatus::None)
    {
        return Ok(AcpStopRequestOutcome {
            lifecycle: current,
            owner: None,
        });
    }
    let accepted = reduce_lifecycle_header(
        &value,
        current.clone(),
        AcpLifecycleTransition::StopRequested { operation_id },
    )?;
    apply_lifecycle_header(&mut value, &accepted);
    value["updatedAt"] = Value::String(decided_at.to_string());
    write_json(path, &value)?;
    if let Some(active) = SESSION_EXECUTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active
        .get_mut(&execution_scope(path))
        && active.holder == ExecutionLeaseHolder::Starter
        && active.owner.matches_header(&current)
    {
        active.holder = ExecutionLeaseHolder::StoppedStarter;
    }
    let owner = accepted
        .turn_id
        .clone()
        .zip(accepted.operation_id.clone())
        .map(|(turn_id, operation_id)| AcpLifecycleOwner {
            turn_id,
            operation_id,
            revision: accepted.revision,
        });
    Ok(AcpStopRequestOutcome {
        lifecycle: accepted,
        owner,
    })
}

pub fn persist_session_terminal(
    path: &Utf8Path,
    latest_turn_status: AcpLatestTurnStatus,
    stop_reason: &str,
    decided_at: &str,
) -> Result<AcpLifecycleHeader> {
    persist_session_terminal_matching(path, latest_turn_status, stop_reason, decided_at, |_| true)
        .map(|header| header.expect("unconditional terminal persistence matches"))
}

/// Compare and settle under the metadata lock. Captured absence also fences
/// cleanup: a newly admitted first turn must not be cancelled by an old stop.
pub(crate) fn persist_session_terminal_if_current(
    path: &Utf8Path,
    expected: Option<&AcpLifecycleHeader>,
    latest_turn_status: AcpLatestTurnStatus,
    stop_reason: &str,
    decided_at: &str,
) -> Result<Option<AcpLifecycleHeader>> {
    persist_session_terminal_matching(
        path,
        latest_turn_status,
        stop_reason,
        decided_at,
        |current| current == expected,
    )
}

fn persist_session_terminal_matching(
    path: &Utf8Path,
    latest_turn_status: AcpLatestTurnStatus,
    stop_reason: &str,
    decided_at: &str,
    matches: impl FnOnce(Option<&AcpLifecycleHeader>) -> bool,
) -> Result<Option<AcpLifecycleHeader>> {
    let _lease = metadata_writer(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    let persisted = admission_metadata_base(path)?;
    let observed = persisted.as_ref().map(lifecycle_header_from_value);
    if !matches(observed.as_ref()) {
        return Ok(None);
    }
    let mut value = if let Some(value) = persisted {
        value
    } else {
        serde_json::json!({
            "availability": "unavailable",
            "latestTurnStatus": "none",
            "createdAt": decided_at,
        })
    };
    let current = lifecycle_header_from_value(&value);
    if lifecycle_is_terminal(&current) {
        return Ok(Some(current));
    }
    let terminal = reduce_lifecycle_header(
        &value,
        current,
        AcpLifecycleTransition::TurnSettled {
            status: latest_turn_status,
            reason: stop_reason,
        },
    )?;
    apply_lifecycle_header(&mut value, &terminal);
    value["updatedAt"] = Value::String(decided_at.to_string());
    write_json(path, &value)?;
    clear_session_turn_active(path, terminal.turn_id.as_deref());
    Ok(Some(terminal))
}

pub fn read_lifecycle_header(path: &Utf8Path) -> Result<Option<AcpLifecycleHeader>> {
    read_lifecycle_header_snapshot(path)
}

/// Reads the durable lifecycle projection without performing orphan recovery
/// or any migration write. UI/ViewModel queries must use this API so reads
/// cannot race runtime-owned lifecycle settlement.
pub fn read_lifecycle_header_snapshot(path: &Utf8Path) -> Result<Option<AcpLifecycleHeader>> {
    let _guard = session_metadata_lock(path).lock().unwrap();
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(lifecycle_header_from_value(&read_json::<Value>(
        path,
    )?)))
}

// Reproduce changes between reserving the writer and acquiring admission without
// sleeps or timing assumptions. The hook belongs only to the calling test thread.
#[cfg(test)]
type SnapshotHook = Box<dyn FnOnce(&Utf8Path)>;
#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_PROMPT_SNAPSHOT: std::cell::Cell<Option<SnapshotHook>> =
        const { std::cell::Cell::new(None) };
    pub(crate) static BEFORE_PROMPT_SNAPSHOT_UNLOCK: std::cell::Cell<Option<SnapshotHook>> =
        const { std::cell::Cell::new(None) };
    pub(crate) static AFTER_FAILED_RETRY_SNAPSHOT: std::cell::Cell<Option<SnapshotHook>> =
        const { std::cell::Cell::new(None) };
}

/// Read the current retry and lifecycle under the same lock as turn admission.
/// A producer must supply real top-level identities, not a legacy projection
/// reconstructed from promptRetry. Never recover or rewrite a snapshot here.
pub(crate) fn with_prompt_snapshot<T>(
    path: &Utf8Path,
    operation: impl FnOnce(AcpPromptRetryState, AcpLifecycleHeader) -> Result<T>,
) -> Result<T> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_PROMPT_SNAPSHOT.take() {
        hook(path);
    }
    let _guard = session_metadata_lock(path)
        .lock()
        .map_err(|_| anyhow::anyhow!("acp.snapshot_lock_poisoned"))?;
    let mut value: Value = read_json(path)?;
    anyhow::ensure!(
        value["turnId"].is_string()
            && value["promptEventId"].is_string()
            && value["turnError"].is_null()
            && value["timing"]["permissionWaitStartedAt"].is_null()
            && value["timing"]["userWaitStartedAt"].is_null()
            && value["timing"]["waitReason"].is_null(),
        "acp.invalid_prompt_snapshot"
    );
    let mut header = lifecycle_header_from_value(&value);
    // The display projection defaults unknown activity to idle. This read is an
    // admission check and must fail closed instead.
    header.live_turn_activity = serde_json::from_value(value["liveTurnActivity"].take())?;
    let retry = serde_json::from_value(value["promptRetry"].take())?;
    let result = operation(retry, header);
    #[cfg(test)]
    if let Some(hook) = BEFORE_PROMPT_SNAPSHOT_UNLOCK.take() {
        hook(path);
    }
    result
}

/// Check whether a previously accepted stop still owns the live cancellation
/// transition before an out-of-lock provider dispatch.
pub fn lifecycle_owner_still_cancelling(
    path: &Utf8Path,
    owner: &AcpLifecycleOwner,
) -> Result<bool> {
    let _guard = session_metadata_lock(path).lock().unwrap();
    if !path.exists() {
        return Ok(false);
    }
    let header = lifecycle_header_from_value(&read_json::<Value>(path)?);
    Ok(header.turn_id.as_deref() == Some(owner.turn_id.as_str())
        && header.operation_id.as_deref() == Some(owner.operation_id.as_str())
        && header.revision == owner.revision
        && lifecycle_is_stopping(&header)
        && header.latest_turn_status == AcpLatestTurnStatus::None)
}

/// Loads ACP metadata and performs the development-stage, one-time migration
/// away from the ambiguous legacy `status` field. The migrated representation
/// is written back immediately so every later reader sees the split schema.
pub fn load_session_metadata(
    path: &Utf8Path,
    established_session_id: Option<String>,
) -> Result<AcpSessionMetadata> {
    Ok(serde_json::from_value(load_session_metadata_value(
        path,
        established_session_id,
    )?)?)
}

/// Value-level metadata loader used by lightweight control/read-model paths.
/// Migration happens before typed deserialization so old minimal metadata
/// shells can be upgraded without inventing unrelated adapter fields.
pub fn load_session_metadata_value(
    path: &Utf8Path,
    established_session_id: Option<String>,
) -> Result<Value> {
    let _lease = metadata_writer(path)?;
    let _guard = session_metadata_lock(path).lock().unwrap();
    let mut value: Value = read_json(path)?;
    let before_canonical = value.clone();
    normalize_loaded_session_metadata(&mut value, established_session_id);
    let header = lifecycle_header_from_value(&value);
    apply_lifecycle_header(&mut value, &header);
    // Normalization is a read projection for live turns. A specific failure
    // can still be waiting for explicit interrupted-turn reconciliation.
    if header.live_turn_activity == AcpLiveTurnActivity::Idle && value != before_canonical {
        write_json(path, &value)?;
    }
    Ok(value)
}

/// Read-only variant for ViewModels and status queries. Legacy fields are
/// normalized in memory, but the query never mutates the shared snapshot.
pub fn read_session_metadata_value(
    path: &Utf8Path,
    established_session_id: Option<String>,
) -> Result<Value> {
    let _guard = session_metadata_lock(path).lock().unwrap();
    let mut value: Value = read_json(path)?;
    normalize_loaded_session_metadata(&mut value, established_session_id);
    let mut header = lifecycle_header_from_value(&value);
    normalize_lifecycle_header(&value, &mut header);
    apply_lifecycle_header(&mut value, &header);
    Ok(value)
}

fn normalize_loaded_session_metadata(value: &mut Value, established_session_id: Option<String>) {
    if let Some(legacy_status) = value
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        let normalized = legacy_status.trim().to_ascii_lowercase().replace('_', "-");
        if value.get("sessionId").is_none()
            && let Some(session_id) = established_session_id
        {
            value["sessionId"] = Value::String(session_id);
        }
        value["availability"] = Value::String(
            match normalized.as_str() {
                "cancelling" | "cancel-requested" => "established",
                "closing" => "established",
                "failed" | "failure" | "error" | "killed" => "restorable",
                _ => "established",
            }
            .to_string(),
        );
        value["latestTurnStatus"] = Value::String(
            match normalized.as_str() {
                "completed" | "complete" => "completed",
                "cancelled" | "canceled" => "cancelled",
                "failed" | "failure" | "error" | "killed" => "failed",
                _ => "none",
            }
            .to_string(),
        );
        value["liveTurnActivity"] = Value::String(
            match normalized.as_str() {
                "cancelling" | "cancel-requested" | "closing" => "cancelRequested",
                _ => "idle",
            }
            .to_string(),
        );
        if let Some(object) = value.as_object_mut() {
            object.remove("status");
        }
    }
}

pub fn normalize_session_update(
    seq: u64,
    session_id: Option<String>,
    update: &Value,
) -> AcpUiEvent {
    let timestamp = current_timestamp();
    let provider_kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let compaction_phase = context_compaction_phase(update);
    let standard_compaction = matches!(
        provider_kind,
        "compaction_update" | "compaction_summary_chunk"
    );
    let mut raw_value = update.clone();
    normalize_agent_transcript_metadata(&mut raw_value);
    if let Some(phase) = compaction_phase
        && let Some(object) = raw_value.as_object_mut()
    {
        object.insert(
            "contextCompaction".to_string(),
            serde_json::json!({
                "phase": phase,
                "detectionSource": "providerControlMessage",
            }),
        );
    }
    let raw = Some(raw_value);
    let id = format!("acp-event-{seq}");
    let mut event = AcpUiEvent {
        id,
        seq,
        timestamp,
        kind: (standard_compaction || compaction_phase.is_some())
            .then_some("contextCompaction")
            .unwrap_or_else(|| kind_to_ui_kind(provider_kind))
            .to_string(),
        session_id,
        content: (!standard_compaction && compaction_phase.is_none())
            .then(|| extract_text(update))
            .flatten(),
        title: extract_title(update),
        tool_call_id: extract_tool_call_id(update),
        status: compaction_phase
            .map(|phase| match phase {
                "started" => "running".to_string(),
                "completed" => "completed".to_string(),
                _ => "interrupted".to_string(),
            })
            .or_else(|| extract_status(update)),
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw,
    };

    if event.content.is_none()
        && matches!(
            provider_kind,
            "agent_message_chunk" | "user_message_chunk" | "agent_thought_chunk"
        )
        && compaction_phase.is_none()
    {
        event.content = Some(String::new());
    }

    event
}

/// Returns true when an Agent text/thought chunk cannot produce any visible
/// content by itself. The original provider frame remains in `acp.raw.jsonl`;
/// callers use this predicate only to keep placeholder chunks out of canonical
/// output until the same stream accumulates real text.
pub fn is_semantically_empty_agent_content(event: &AcpUiEvent) -> bool {
    if !matches!(event.kind.as_str(), "textDelta" | "thoughtDelta") {
        return false;
    }
    let Some(content) = event.content.as_deref() else {
        return true;
    };
    content.is_empty()
        || content
            .chars()
            .all(|character| character.general_category() == GeneralCategory::Format)
}

const CLAUDE_COMPACTION_STARTED_MESSAGE: &str = "Compacting...";
const CLAUDE_COMPACTION_COMPLETED_MESSAGE: &str = "Compacting completed.";
const PROVIDER_CONTEXT_COMPACTION_META_POINTER: &str = "/_meta/contextCompaction";

/// Normalize provider compaction signals at the ACP boundary so consumers only
/// observe the canonical context-compaction lifecycle. Structured metadata is
/// preferred; older adapters' standalone control messages map to the same
/// lifecycle while current clients negotiate ACP v1 compaction updates.
pub fn context_compaction_phase(update: &Value) -> Option<&'static str> {
    let update_kind = update.get("sessionUpdate").and_then(Value::as_str)?;
    if update_kind == "compaction_update" {
        return match update.get("status").and_then(Value::as_str)? {
            "in_progress" => Some("started"),
            "completed" => Some("completed"),
            "failed" | "cancelled" => Some("interrupted"),
            _ => None,
        };
    }
    if matches!(update_kind, "tool_call" | "tool_call_update")
        && update
            .pointer(PROVIDER_CONTEXT_COMPACTION_META_POINTER)
            .is_some_and(Value::is_object)
    {
        return match extract_status(update)?.to_ascii_lowercase().as_str() {
            "in_progress" => Some("started"),
            "completed" | "success" | "succeeded" => Some("completed"),
            "failed" | "error" | "cancelled" | "canceled" => Some("interrupted"),
            _ => None,
        };
    }
    if update_kind != "agent_message_chunk" {
        return None;
    }
    match extract_text(update)?.trim() {
        CLAUDE_COMPACTION_STARTED_MESSAGE => Some("started"),
        CLAUDE_COMPACTION_COMPLETED_MESSAGE => Some("completed"),
        _ => None,
    }
}

pub fn permission_request_event(seq: u64, request_id: String, params: Value) -> AcpUiEvent {
    let mut raw = params;
    normalize_agent_transcript_metadata(&mut raw);
    if let Some(object) = raw.as_object_mut() {
        object.remove("_goldBandPermissionItemId");
        object.insert("requestId".to_string(), Value::String(request_id.clone()));
    }
    let mut event = AcpUiEvent {
        id: request_id,
        seq,
        timestamp: current_timestamp(),
        kind: "permissionRequest".to_string(),
        session_id: raw
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string),
        content: None,
        title: extract_title(&raw).or_else(|| Some("Permission required".to_string())),
        tool_call_id: extract_tool_call_id(&raw),
        status: Some("pending".to_string()),
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw: Some(raw),
    };
    let item_id = permission_timeline_item_id(&event);
    if let Some(object) = event.raw.as_mut().and_then(Value::as_object_mut) {
        object.insert(
            "_goldBandPermissionItemId".to_string(),
            Value::String(item_id),
        );
    }
    event
}

pub fn normalize_agent_transcript_metadata(value: &mut Value) -> Option<AgentTranscriptRelation> {
    let relation = extract_agent_transcript_relation(value);
    let tool_output = agent_transcript_tool_output(value).cloned();
    if relation.is_none() && tool_output.is_none() {
        return None;
    }
    let object = value.as_object_mut()?;
    let meta = object
        .entry("_meta".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !meta.is_object() {
        *meta = Value::Object(serde_json::Map::new());
    }
    let mut normalized = relation
        .as_ref()
        .map(|relation| {
            serde_json::to_value(relation).expect("AgentTranscriptRelation must serialize")
        })
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(tool_output) = tool_output {
        ensure_object(&mut normalized).insert("toolOutput".to_string(), tool_output);
    }
    meta.as_object_mut()?
        .insert(AGENT_TRANSCRIPT_META_KEY.to_string(), normalized);
    relation
}

pub fn agent_transcript_tool_output(raw: &Value) -> Option<&Value> {
    raw.pointer("/rawOutput/formatted_output")
        .or_else(|| raw.pointer(&format!("/_meta/{AGENT_TRANSCRIPT_META_KEY}/toolOutput")))
        .or_else(|| {
            raw.pointer(&format!(
                "/toolCall/_meta/{AGENT_TRANSCRIPT_META_KEY}/toolOutput"
            ))
        })
        .or_else(|| {
            raw.pointer(&format!(
                "/_meta/{CLAUDE_CODE_META_KEY}/toolResponse/content"
            ))
        })
        .or_else(|| {
            raw.pointer(&format!(
                "/toolCall/_meta/{CLAUDE_CODE_META_KEY}/toolResponse/content"
            ))
        })
}

/// Remove provider-only Agent metadata and heavyweight tool output before a
/// canonical live event crosses the desktop IPC boundary.
///
/// The complete event remains available in the branch timeline and can be
/// queried through the single-tool detail API. Live consumers only need the
/// stable Gold Band relation metadata, tool input, status, and summary fields.
pub fn compact_live_conversation_event(event: &mut AcpUiEvent) {
    crate::acp::images::project_image_refs(event);
    let Some(raw) = event.raw.as_mut() else {
        return;
    };
    remove_provider_agent_metadata(raw);
    if !matches!(event.kind.as_str(), "toolCall" | "toolCallUpdate") {
        return;
    }
    for path in [
        &["rawOutput"][..],
        &["output"][..],
        &["fields", "output"][..],
        &["content", "output"][..],
        &["toolCall", "output"][..],
        &["toolCall", "content"][..],
        &["toolCall", "fields", "output"][..],
        &["_meta", AGENT_TRANSCRIPT_META_KEY, "toolOutput"][..],
        &["_meta", "goldBandConversation", "toolOutput"][..],
    ] {
        remove_nested_json_key(raw, path);
    }
    if raw
        .get("content")
        .is_some_and(|content| !content.is_object())
        && let Some(object) = raw.as_object_mut()
    {
        object.remove("content");
    }
    let raw_object = ensure_object(raw);
    let meta = raw_object
        .entry("_meta")
        .or_insert_with(|| serde_json::json!({}));
    let meta_object = ensure_object(meta);
    let conversation = meta_object
        .entry("goldBandConversation")
        .or_insert_with(|| serde_json::json!({}));
    ensure_object(conversation).insert("toolDetailAvailable".to_string(), Value::Bool(true));
}

fn remove_provider_agent_metadata(raw: &mut Value) {
    for path in [
        &["_meta", CLAUDE_CODE_META_KEY][..],
        &["_meta", AGENT_TRANSCRIPT_META_KEY][..],
        &["toolCall", "_meta", CLAUDE_CODE_META_KEY][..],
        &["toolCall", "_meta", AGENT_TRANSCRIPT_META_KEY][..],
    ] {
        remove_nested_json_key(raw, path);
    }
}

fn remove_nested_json_key(value: &mut Value, path: &[&str]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut current = value;
    for key in parents {
        let Some(next) = current.get_mut(*key) else {
            return;
        };
        current = next;
    }
    if let Some(object) = current.as_object_mut() {
        object.remove(*last);
    }
}

fn ensure_object(value: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !value.is_object() {
        *value = serde_json::json!({});
    }
    value
        .as_object_mut()
        .expect("normalized conversation metadata must be an object")
}

pub fn extract_agent_transcript_relation(value: &Value) -> Option<AgentTranscriptRelation> {
    let standard = value
        .pointer(&format!("/_meta/{AGENT_TRANSCRIPT_META_KEY}"))
        .or_else(|| value.pointer(&format!("/toolCall/_meta/{AGENT_TRANSCRIPT_META_KEY}")));
    let claude = value
        .pointer(&format!("/_meta/{CLAUDE_CODE_META_KEY}"))
        .or_else(|| value.pointer(&format!("/toolCall/_meta/{CLAUDE_CODE_META_KEY}")));

    let standard_launch = standard
        .and_then(|meta| meta.get("agentLaunch"))
        .and_then(Value::as_bool);
    let standard_parent = standard
        .and_then(|meta| meta.get("parentToolCallId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let standard_tool_name = standard
        .and_then(|meta| meta.get("toolName"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let claude_subagent = claude
        .and_then(|meta| meta.get("subagent"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let claude_tool_name = claude
        .and_then(|meta| meta.get("toolName"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let claude_agent_tool = claude_tool_name.as_deref().is_some_and(|name| {
        CLAUDE_AGENT_TOOL_NAMES.contains(&name.trim().to_ascii_lowercase().as_str())
    });
    let claude_parent = claude
        .and_then(|meta| meta.get("parentToolUseId"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let relation = AgentTranscriptRelation {
        agent_launch: standard_launch.unwrap_or(claude_subagent || claude_agent_tool),
        tool_name: standard_tool_name.or(claude_tool_name),
        parent_tool_call_id: if standard.is_some_and(|meta| meta.get("parentToolCallId").is_some())
        {
            standard_parent
        } else {
            claude_parent
        },
    };
    (!relation.is_empty()).then_some(relation)
}

pub fn elicitation_request_event(
    seq: u64,
    elicitation_id: String,
    request: &CreateElicitationRequest,
) -> AcpUiEvent {
    let (session_id, tool_call_id) = match request.scope() {
        ElicitationScope::Session(scope) => (
            Some(scope.session_id.to_string()),
            scope.tool_call_id.as_ref().map(ToString::to_string),
        ),
        ElicitationScope::Request(_) => (None, None),
        _ => (None, None),
    };
    AcpUiEvent {
        id: elicitation_id,
        seq,
        timestamp: current_timestamp(),
        kind: "elicitationRequest".to_string(),
        session_id,
        content: Some(request.message.clone()),
        title: None,
        tool_call_id,
        status: Some("pending".to_string()),
        // 不设 ended_seq/ended_at — 保持"进行中"直到用户响应
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw: Some(
            serde_json::to_value(request).expect("CreateElicitationRequest must serialize to JSON"),
        ),
    }
}

pub fn elicitation_response_event(
    seq: u64,
    elicitation_id: String,
    action: String,
    content: Option<Value>,
) -> AcpUiEvent {
    AcpUiEvent {
        id: format!("{}-response", elicitation_id),
        seq,
        timestamp: current_timestamp(),
        kind: "elicitationResponse".to_string(),
        session_id: None,
        content: content.map(|v| v.to_string()),
        title: None,
        tool_call_id: None,
        status: Some("completed".to_string()),
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw: Some(serde_json::json!({
            "elicitationId": elicitation_id,
            "action": action,
        })),
    }
}

pub fn permission_decision_event(
    seq: u64,
    request_id: String,
    option_id: Option<String>,
) -> AcpUiEvent {
    AcpUiEvent {
        id: request_id.clone(),
        seq,
        timestamp: current_timestamp(),
        kind: "permissionRequest".to_string(),
        session_id: None,
        content: None,
        title: Some("Permission answered".to_string()),
        tool_call_id: None,
        status: Some("selected".to_string()),
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw: Some(serde_json::json!({
            "requestId": request_id,
            "optionId": option_id,
        })),
    }
}

pub fn user_prompt_event(
    seq: u64,
    session_id: String,
    content: String,
    prompt_id: Option<String>,
    hidden_from_chat: bool,
    attachments: Vec<AttachmentMeta>,
) -> AcpUiEvent {
    user_prompt_event_with_quotes(
        seq,
        session_id,
        content,
        prompt_id,
        hidden_from_chat,
        attachments,
        Vec::new(),
    )
}

pub fn scheduled_trigger_event(seq: u64, payload: &ScheduledTriggerPayload) -> AcpUiEvent {
    AcpUiEvent {
        id: format!("scheduled-trigger:{}", payload.occurrence_id),
        seq,
        timestamp: payload.accepted_at.clone(),
        kind: "scheduledTrigger".to_string(),
        session_id: None,
        content: None,
        title: None,
        tool_call_id: None,
        status: Some("completed".to_string()),
        started_seq: Some(seq),
        ended_seq: Some(seq),
        started_at: Some(payload.accepted_at.clone()),
        ended_at: Some(payload.accepted_at.clone()),
        timing: None,
        raw: Some(serde_json::json!({
            "source": "goldBandScheduledTrigger",
            "scheduledTrigger": payload,
        })),
    }
}

pub fn system_notice_event(seq: u64, code: &str, params: Value) -> AcpUiEvent {
    let timestamp = current_timestamp();
    AcpUiEvent {
        id: format!("gold-band-system-notice-{seq}"),
        seq,
        timestamp: timestamp.clone(),
        kind: "systemNotice".to_string(),
        session_id: None,
        content: None,
        title: None,
        tool_call_id: None,
        status: Some("completed".to_string()),
        started_seq: Some(seq),
        ended_seq: Some(seq),
        started_at: Some(timestamp.clone()),
        ended_at: Some(timestamp),
        timing: None,
        raw: Some(serde_json::json!({
            "source": "goldBandSystemNotice",
            "synthetic": true,
            "systemNotice": {
                "code": code,
                "params": params,
            },
        })),
    }
}

/// Whole-file diffs can reach the diff budget per prompt; the timeline keeps only
/// their source so paged history stays light. The Agent already received the text.
fn timeline_quotes(quotes: Vec<UserPromptQuote>) -> Vec<UserPromptQuote> {
    quotes
        .into_iter()
        .map(|quote| {
            if quote.is_whole_file_diff() {
                UserPromptQuote {
                    text: String::new(),
                    ..quote
                }
            } else {
                quote
            }
        })
        .collect()
}

pub fn user_prompt_event_with_quotes(
    seq: u64,
    session_id: String,
    content: String,
    prompt_id: Option<String>,
    hidden_from_chat: bool,
    attachments: Vec<AttachmentMeta>,
    quotes: Vec<UserPromptQuote>,
) -> AcpUiEvent {
    let mut raw = serde_json::json!({
        "source": "goldBandPrompt",
        "synthetic": true,
    });
    if let Some(prompt_id) = prompt_id {
        raw["promptId"] = Value::String(prompt_id);
    }
    if hidden_from_chat {
        raw["hiddenFromChat"] = Value::Bool(true);
        raw["reason"] = Value::String("invalidOutputRepair".to_string());
    }
    if !attachments.is_empty() {
        raw["attachments"] = serde_json::to_value(&attachments).unwrap_or_default();
    }
    if !quotes.is_empty() {
        raw["quotes"] = serde_json::to_value(timeline_quotes(quotes)).unwrap_or_default();
    }
    AcpUiEvent {
        id: format!("gold-band-user-prompt-{seq}"),
        seq,
        timestamp: current_timestamp(),
        kind: "userTextDelta".to_string(),
        session_id: Some(session_id),
        content: (!hidden_from_chat).then_some(content),
        title: Some(if hidden_from_chat {
            "Hidden prompt".to_string()
        } else {
            "User prompt".to_string()
        }),
        tool_call_id: None,
        status: Some("completed".to_string()),
        started_seq: None,
        ended_seq: None,
        started_at: None,
        ended_at: None,
        timing: None,
        raw: Some(raw),
    }
}

fn kind_to_ui_kind(kind: &str) -> &str {
    match kind {
        "agent_message_chunk" => "textDelta",
        "user_message_chunk" => "userTextDelta",
        "agent_thought_chunk" => "thoughtDelta",
        "tool_call" => "toolCall",
        "tool_call_update" => "toolCallUpdate",
        "plan" => "plan",
        "available_commands_update" => "availableCommands",
        "usage_update" => "usageUpdate",
        "current_mode_update" => "modeUpdate",
        "config_option_update" => "configUpdate",
        "session_info_update" => "sessionInfo",
        _ => "rawDiagnostic",
    }
}

fn extract_text(value: &Value) -> Option<String> {
    value
        .pointer("/content/text")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/content/content/text")
                .and_then(Value::as_str)
        })
        .or_else(|| value.get("text").and_then(Value::as_str))
        .map(str::to_string)
}

fn extract_title(value: &Value) -> Option<String> {
    value
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/toolCall/title").and_then(Value::as_str))
        .or_else(|| {
            value
                .pointer("/toolCall/fields/title")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

fn extract_tool_call_id(value: &Value) -> Option<String> {
    value
        .get("toolCallId")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/toolCallId").and_then(Value::as_str))
        .or_else(|| {
            value
                .pointer("/toolCall/toolCallId")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

/// 从 usage_update 事件的 raw JSON 中提取结构化 usage 字段。
/// 返回 (used, size, cost_amount_usd)
pub fn extract_usage_fields(raw: &Value) -> (Option<u64>, Option<u64>, Option<f64>) {
    let used = raw.get("used").and_then(Value::as_u64);
    let size = raw.get("size").and_then(Value::as_u64);
    let cost_amount = raw.pointer("/cost/amount").and_then(Value::as_f64);
    (used, size, cost_amount)
}

/// usage_update `_meta` flag: Agent work ran outside a user prompt, so the
/// attempt token totals (built only from prompt responses) do not cover it.
pub const TOKEN_TOTALS_EXCLUDE_BACKGROUND_META_KEY: &str = "goldBandTokenTotalsExcludeBackground";

pub fn usage_token_totals_exclude_background(raw: &Value) -> bool {
    raw.get("_meta")
        .and_then(|meta| meta.get(TOKEN_TOTALS_EXCLUDE_BACKGROUND_META_KEY))
        .and_then(Value::as_bool)
        == Some(true)
}

fn extract_status(value: &Value) -> Option<String> {
    value
        .get("status")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/fields/status").and_then(Value::as_str))
        .or_else(|| value.pointer("/toolCall/status").and_then(Value::as_str))
        .or_else(|| {
            value
                .pointer("/toolCall/fields/status")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

/// Dominant rail kind for one conversation turn in the turn navigation index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConversationTurnKind {
    Prompt,
    Tool,
    Compaction,
    Permission,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurnIndexEntry {
    pub seq: u64,
    pub timestamp: String,
    pub kind: ConversationTurnKind,
    pub prompt_preview: Option<String>,
}

pub const CONVERSATION_TURN_PREVIEW_CHARS: usize = 80;

fn conversation_turn_kind_rank(kind: ConversationTurnKind) -> u8 {
    match kind {
        ConversationTurnKind::Prompt => 0,
        ConversationTurnKind::Tool => 1,
        ConversationTurnKind::Compaction => 2,
        ConversationTurnKind::Permission => 3,
    }
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    value.chars().take(limit).collect()
}

/// Durable timeline timestamps are Unix-second strings like "1794361750Z";
/// the rail needs calendar dates, so normalize to RFC 3339 on the way out.
/// Anything already ISO (or unrecognized) passes through untouched.
fn normalize_timeline_timestamp(raw: &str) -> String {
    let Some(digits) = raw.strip_suffix('Z') else {
        return raw.to_string();
    };
    let Ok(secs) = digits.parse::<i64>() else {
        return raw.to_string();
    };
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| raw.to_string())
}

/// Projects the durable timeline into a turn-level navigation index: one entry
/// per user prompt, upgraded to the most rail-relevant event kind that lands
/// inside the turn (permission > compaction > tool > prompt). Pure over loaded
/// events so the command layer stays a thin IO shell; events are sorted by seq
/// because branch merges can load out of order. Turn starts are the persisted
/// user prompt items (`userTextDelta` with a `gold-band-user-prompt-*` id) —
/// plain `userTextDelta` chunks and other user-driven events do not open turns.
pub fn conversation_turn_index(events: &[AcpUiEvent]) -> Vec<ConversationTurnIndexEntry> {
    conversation_turn_index_after(events, None)
}

/// Incremental variant: only returns entries for turns whose prompt seq is
/// greater than `after_seq`, letting the rail merge new turns without
/// re-reading the full projection each time.
pub fn conversation_turn_index_after(
    events: &[AcpUiEvent],
    after_seq: Option<u64>,
) -> Vec<ConversationTurnIndexEntry> {
    let mut sorted: Vec<&AcpUiEvent> = events.iter().collect();
    sorted.sort_by_key(|event| event.seq);
    let mut index: Vec<ConversationTurnIndexEntry> = Vec::new();
    for event in sorted {
        let kind = event.kind.as_str();
        if kind == "userTextDelta" && event.id.starts_with("gold-band-user-prompt-") {
            if let Some(after) = after_seq {
                if event.seq <= after {
                    continue;
                }
            }
            index.push(ConversationTurnIndexEntry {
                seq: event.seq,
                timestamp: normalize_timeline_timestamp(&event.timestamp),
                kind: ConversationTurnKind::Prompt,
                prompt_preview: event
                    .content
                    .as_deref()
                    .map(|content| truncate_chars(content, CONVERSATION_TURN_PREVIEW_CHARS)),
            });
            continue;
        }
        let upgrade = if matches!(kind, "permissionRequest" | "permission") {
            Some(ConversationTurnKind::Permission)
        } else if kind.starts_with("compaction") {
            Some(ConversationTurnKind::Compaction)
        } else if kind == "toolCall" {
            Some(ConversationTurnKind::Tool)
        } else {
            None
        };
        if let Some(new_kind) = upgrade {
            if let Some(entry) = index.last_mut() {
                if conversation_turn_kind_rank(new_kind) > conversation_turn_kind_rank(entry.kind) {
                    entry.kind = new_kind;
                }
            }
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::{ConversationTurnKind, conversation_turn_index, conversation_turn_index_after};

    #[test]
    fn turn_index_after_returns_only_entries_beyond_the_cursor() {
        let events = vec![
            user_prompt(1, "第一问"),
            ui_event(2, "toolCall", None),
            user_prompt(4, "第二问"),
            ui_event(5, "permissionRequest", None),
            user_prompt(6, "第三问"),
        ];
        // Full projection is unchanged when no cursor is given.
        assert_eq!(conversation_turn_index_after(&events, None).len(), 3);
        // A cursor at the second prompt keeps only later turns.
        let incremental = conversation_turn_index_after(&events, Some(4));
        assert_eq!(incremental.len(), 1);
        assert_eq!(incremental[0].seq, 6);
        // A cursor at or past the newest prompt yields nothing new.
        assert!(conversation_turn_index_after(&events, Some(6)).is_empty());
        assert!(conversation_turn_index_after(&events, Some(99)).is_empty());
    }

    fn ui_event(seq: u64, kind: &str, content: Option<&str>) -> super::AcpUiEvent {
        super::AcpUiEvent {
            id: format!("{kind}-{seq}"),
            seq,
            timestamp: format!("2026-11-12T00:00:{seq:02}Z"),
            kind: kind.to_string(),
            session_id: Some("session".to_string()),
            content: content.map(str::to_string),
            title: None,
            tool_call_id: None,
            status: None,
            started_seq: None,
            ended_seq: None,
            started_at: None,
            ended_at: None,
            timing: None,
            raw: None,
        }
    }

    /// Mirrors the persisted shape: prompt turns are `userTextDelta` items with
    /// a `gold-band-user-prompt-*` id and a Unix-second timestamp.
    fn user_prompt(seq: u64, content: &str) -> super::AcpUiEvent {
        super::AcpUiEvent {
            id: format!("gold-band-user-prompt-{seq}"),
            seq,
            timestamp: format!("{}Z", 1_794_361_750 + seq),
            kind: "userTextDelta".to_string(),
            session_id: Some("session".to_string()),
            content: Some(content.to_string()),
            title: None,
            tool_call_id: None,
            status: None,
            started_seq: None,
            ended_seq: None,
            started_at: None,
            ended_at: None,
            timing: None,
            raw: None,
        }
    }

    #[test]
    fn turn_index_projects_one_entry_per_prompt_with_dominant_kind() {
        let events = vec![
            user_prompt(1, "帮我排查登录 504"),
            ui_event(2, "toolCall", None),
            ui_event(3, "textDelta", None),
            user_prompt(4, "再看看超时配置"),
            ui_event(5, "permissionRequest", None),
            user_prompt(6, "压缩一下上下文"),
            ui_event(7, "compaction_update", None),
            // Plain user text chunks never open turns.
            ui_event(8, "userTextDelta", Some("不完整分块")),
            // Out-of-order arrival still lands in seq order.
            user_prompt(0, "第一问"),
        ];
        let index = conversation_turn_index(&events);
        assert_eq!(index.len(), 4);
        assert_eq!(index[0].seq, 0);
        assert_eq!(index[0].kind, ConversationTurnKind::Prompt);
        assert_eq!(index[1].seq, 1);
        assert_eq!(index[1].kind, ConversationTurnKind::Tool);
        assert_eq!(index[2].seq, 4);
        assert_eq!(index[2].kind, ConversationTurnKind::Permission);
        assert_eq!(index[3].seq, 6);
        assert_eq!(index[3].kind, ConversationTurnKind::Compaction);
        assert_eq!(index[1].prompt_preview.as_deref(), Some("帮我排查登录 504"));
        // Unix-second timestamps are normalized to RFC 3339 for the rail.
        assert_eq!(index[1].timestamp, "2026-11-11T01:49:11Z");
    }

    #[test]
    fn turn_index_truncates_previews_to_the_char_budget() {
        let long = "字".repeat(super::CONVERSATION_TURN_PREVIEW_CHARS + 10);
        let index = conversation_turn_index(&[user_prompt(1, &long)]);
        assert_eq!(
            index[0]
                .prompt_preview
                .as_deref()
                .map(str::chars)
                .map(Iterator::count),
            Some(super::CONVERSATION_TURN_PREVIEW_CHARS)
        );
    }

    use super::{
        AcpLatestTurnStatus, AcpLiveTurnActivity, AcpPromptSubmission, AcpSessionAvailability,
        AcpSessionMetadata, AcpTimingState, AcpTurnAdmission, AcpUiEvent, ScheduledTriggerPayload,
        agent_transcript_tool_output, annotate_runtime_control_output, append_raw_frame,
        append_structured_diagnostic, append_timeline_patch, begin_session_turn,
        cancel_latest_processing_prompt_retry, compact_live_conversation_event,
        context_compaction_phase, elicitation_request_event, elicitation_response_event,
        extract_usage_fields, inspect_session_turn, is_semantically_empty_agent_content,
        kind_to_ui_kind, latest_timeline_source_seq, load_session_metadata, load_timeline_items,
        normalize_session_update, permission_request_event, permission_timeline_item_id,
        scheduled_trigger_event, system_notice_event, user_prompt_event,
        user_prompt_event_with_quotes, write_timeline_items,
    };
    use crate::provider::UserPromptQuote;
    use crate::storage::{read_json, write_json};
    use camino::Utf8PathBuf;
    use serde_json::{Value, json};

    fn scheduled_trigger_payload(
        trigger_kind: crate::scheduler::occurrence::OccurrenceTriggerKind,
    ) -> ScheduledTriggerPayload {
        ScheduledTriggerPayload {
            project_id: "project-001".to_string(),
            scheduled_task_id: "scheduled-task-001".to_string(),
            occurrence_id: "occurrence-001".to_string(),
            trigger_kind: trigger_kind.clone(),
            scheduled_at: (trigger_kind
                == crate::scheduler::occurrence::OccurrenceTriggerKind::Scheduled)
                .then(|| "2026-08-25T01:30:00Z".to_string()),
            accepted_at: "2026-08-25T01:29:59Z".to_string(),
            instruction_summary: "检查主分支状态".to_string(),
            content_fingerprint: "sha256:accepted".to_string(),
            links: crate::scheduler::occurrence::OccurrenceLinks {
                task_id: Some("task-001".to_string()),
                run_id: Some("run-001".to_string()),
                round_id: Some("round-001".to_string()),
                node_id: Some("dev".to_string()),
                attempt_id: Some("attempt-001".to_string()),
            },
        }
    }

    #[test]
    fn scheduled_trigger_event_has_deterministic_occurrence_identity() {
        let payload = scheduled_trigger_payload(
            crate::scheduler::occurrence::OccurrenceTriggerKind::Scheduled,
        );

        let first = scheduled_trigger_event(10, &payload);
        let retry = scheduled_trigger_event(20, &payload);

        assert_eq!(first.id, "scheduled-trigger:occurrence-001");
        assert_eq!(retry.id, first.id);
        assert_eq!(first.kind, "scheduledTrigger");
        assert!(first.content.is_none());
        assert_eq!(
            first.raw.as_ref().unwrap()["scheduledTrigger"],
            json!(payload)
        );
        assert_ne!(first.seq, retry.seq);
    }

    #[test]
    fn automatic_and_manual_trigger_events_have_distinct_kinds() {
        let automatic = scheduled_trigger_event(
            1,
            &scheduled_trigger_payload(
                crate::scheduler::occurrence::OccurrenceTriggerKind::Scheduled,
            ),
        );
        let manual = scheduled_trigger_event(
            2,
            &scheduled_trigger_payload(crate::scheduler::occurrence::OccurrenceTriggerKind::Manual),
        );

        assert_eq!(
            automatic.raw.as_ref().unwrap()["scheduledTrigger"]["triggerKind"],
            "scheduled"
        );
        assert_eq!(
            manual.raw.as_ref().unwrap()["scheduledTrigger"]["triggerKind"],
            "manual"
        );
        assert!(automatic.raw.as_ref().unwrap()["scheduledTrigger"]["scheduledAt"].is_string());
        assert!(manual.raw.as_ref().unwrap()["scheduledTrigger"]["scheduledAt"].is_null());
    }

    #[test]
    fn system_notice_event_stores_structured_code_without_user_copy() {
        let event = system_notice_event(
            12,
            crate::acp::session_config::ACP_SESSION_CONFIG_ROLLED_BACK_CODE,
            json!({
                "items": [{
                    "category": "thought_level",
                    "configId": "effort",
                    "value": "high",
                }],
            }),
        );

        assert_eq!(event.id, "gold-band-system-notice-12");
        assert_eq!(event.kind, "systemNotice");
        assert!(event.content.is_none());
        assert_eq!(
            event.raw.as_ref().unwrap()["systemNotice"]["code"],
            "acp.session-config-rolled-back"
        );
        assert_eq!(
            event.raw.as_ref().unwrap()["systemNotice"]["params"]["items"][0]["configId"],
            "effort"
        );
    }

    #[test]
    fn metadata_patch_preserves_the_latest_canonical_lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        write_json(
            &path,
            &json!({
                "sessionId": "session-1",
                "availability": "established",
                "liveTurnActivity": "running",
                "latestTurnStatus": "none",
                "acpRevision": 7,
                "turnId": "turn-1",
                "lifecycleOperationId": "operation-1"
            }),
        )
        .unwrap();

        let patched = super::patch_session_metadata(&path, |value| {
            value["modelOverride"] = json!("model-new");
            value["liveTurnActivity"] = json!("idle");
            value["latestTurnStatus"] = json!("completed");
            value["acpRevision"] = json!(2);
            Ok(())
        })
        .unwrap();

        assert_eq!(patched["modelOverride"], "model-new");
        assert_eq!(patched["liveTurnActivity"], "running");
        assert_eq!(patched["latestTurnStatus"], "none");
        assert_eq!(patched["acpRevision"], 7);
        assert_eq!(patched["turnId"], "turn-1");
    }

    #[test]
    fn read_only_metadata_normalization_never_writes_the_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        write_json(
            &path,
            &json!({
                "sessionId": "session-1",
                "status": "completed",
                "createdAt": "1Z"
            }),
        )
        .unwrap();
        let before = std::fs::read(path.as_std_path()).unwrap();

        let projected = super::read_session_metadata_value(&path, None).unwrap();

        assert_eq!(projected["latestTurnStatus"], "completed");
        assert!(projected.get("status").is_none());
        assert_eq!(std::fs::read(path.as_std_path()).unwrap(), before);
    }

    #[test]
    fn timing_state_snapshot_round_trips_exact_wait_accumulator() {
        let mut state = AcpTimingState::default();
        state.observe_event(&super::user_prompt_event(
            1,
            "session".to_string(),
            "hello".to_string(),
            Some("prompt".to_string()),
            false,
            Vec::new(),
        ));
        let pending =
            super::permission_request_event(2, "request-1".to_string(), json!({"kind": "allow"}));
        state.observe_event(&pending);
        let snapshot = state.state_snapshot();
        let restored = AcpTimingState::from_state_snapshot(snapshot.clone());
        assert_eq!(restored.state_snapshot(), snapshot);
        assert_eq!(
            restored.snapshot_at_with_revision(true, Some(10), Some(3), None),
            state.snapshot_at_with_revision(true, Some(10), Some(3), None)
        );
    }

    #[test]
    fn terminal_lifecycle_dominates_a_late_stop_accepted_write_for_the_same_turn() {
        let current = json!({
            "acpRevision": 8,
            "turnId": "turn-1",
            "lifecycleOperationId": "operation-1",
            "promptEventId": "prompt-event-1",
            "availability": "established",
            "liveTurnActivity": "idle",
            "latestTurnStatus": "cancelled",
            "stopReason": "cancelled"
        });
        let mut late_accepted = json!({
            "acpRevision": 7,
            "turnId": "turn-1",
            "lifecycleOperationId": "operation-1",
            "promptEventId": "prompt-event-1",
            "availability": "closing",
            "liveTurnActivity": "cancelRequested",
            "latestTurnStatus": "none"
        });

        super::merge_session_lifecycle(Some(&current), &mut late_accepted);

        let header = super::lifecycle_header_from_value(&late_accepted);
        assert_eq!(header.revision, 8);
        assert_eq!(header.live_turn_activity, AcpLiveTurnActivity::Idle);
        assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Cancelled);
        assert_eq!(header.stop_reason.as_deref(), Some("cancelled"));
    }

    #[test]
    fn terminal_lifecycle_advances_the_stop_accepted_revision() {
        let current = json!({
            "acpRevision": 11,
            "turnId": "turn-1",
            "lifecycleOperationId": "stop-operation-1",
            "availability": "closing",
            "liveTurnActivity": "cancelRequested",
            "latestTurnStatus": "none"
        });
        let mut terminal = json!({
            "acpRevision": 11,
            "turnId": "turn-1",
            "lifecycleOperationId": "stop-operation-1",
            "availability": "established",
            "liveTurnActivity": "idle",
            "latestTurnStatus": "cancelled",
            "stopReason": "cancelled"
        });

        super::merge_session_lifecycle(Some(&current), &mut terminal);

        let header = super::lifecycle_header_from_value(&terminal);
        assert_eq!(header.revision, 12);
        assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Cancelled);
    }

    #[test]
    fn owned_running_metadata_keeps_the_claim_generation() {
        let current = json!({
            "acpRevision": 7,
            "turnId": "turn-1",
            "lifecycleOperationId": "operation-1",
            "availability": "established",
            "liveTurnActivity": "accepted",
            "latestTurnStatus": "none"
        });
        let mut running = json!({
            "acpRevision": 7,
            "turnId": "turn-1",
            "lifecycleOperationId": "operation-1",
            "availability": "established",
            "liveTurnActivity": "running",
            "latestTurnStatus": "none"
        });

        super::merge_session_lifecycle(Some(&current), &mut running);

        let header = super::lifecycle_header_from_value(&running);
        assert_eq!(header.revision, 7);
        assert_eq!(header.live_turn_activity, AcpLiveTurnActivity::Running);
    }

    #[test]
    fn cancel_requested_lifecycle_dominates_late_running_for_the_same_turn() {
        let current = json!({
            "acpRevision": 5,
            "turnId": "turn-1",
            "lifecycleOperationId": "operation-1",
            "availability": "closing",
            "liveTurnActivity": "cancelRequested",
            "latestTurnStatus": "none"
        });
        let mut late_running = json!({
            "acpRevision": 5,
            "turnId": "turn-1",
            "lifecycleOperationId": "operation-1",
            "availability": "established",
            "liveTurnActivity": "running",
            "latestTurnStatus": "none"
        });

        super::merge_session_lifecycle(Some(&current), &mut late_running);

        let header = super::lifecycle_header_from_value(&late_running);
        assert_eq!(header.revision, 5);
        assert_eq!(
            header.live_turn_activity,
            AcpLiveTurnActivity::CancelRequested
        );
    }

    fn session_config_unavailable_error() -> crate::runtime_error::RuntimeErrorInfo {
        crate::runtime_error::manual_runtime_error_info(
            crate::runtime_error::RuntimeErrorDomain::Config,
            "acp.session-config-value-unavailable",
            "model gpt-5.6-sol is not in the current catalog",
            serde_json::json!({
                "category": "model",
                "configId": "model",
                "requested": "gpt-5.6-sol",
                "available": ["deepseek-flash"],
            }),
        )
    }

    fn prompt_submission(turn_id: &str, operation_id: &str) -> AcpPromptSubmission {
        AcpPromptSubmission {
            turn_id: turn_id.to_string(),
            operation_id: operation_id.to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "follow up".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-09-17T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn scheduled_retry_claim_is_single_use_and_fences_the_failed_operation() {
        use super::AcpTurnExecutionClaim::{AlreadySettled, Claimed, Stale};
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let original = prompt_submission("turn", "first");
        let Claimed(owner) = super::admit_session_turn_for_execution(&path, &original).unwrap()
        else {
            panic!("first claim");
        };
        let retry_state = json!({
            "promptId":"turn", "promptEventId":"event", "promptEventSeq":7,
            "promptEventTimestamp":"start", "retryAttempt":0
        });
        super::patch_session_metadata(&path, |value| {
            value["promptRetry"] = retry_state.clone();
            Ok(())
        })
        .unwrap();
        let error = crate::runtime_error::auto_runtime_error_info(
            crate::runtime_error::RuntimeErrorDomain::Provider,
            "provider.server-unavailable",
            "503",
            json!({}),
        );
        super::persist_session_turn_failure_owned(&path, &owner, &error, "failed").unwrap();
        let failed = super::failed_auto_retry_owner(&path, &owner, &error)
            .unwrap()
            .unwrap();
        let next = prompt_submission("turn", "second");
        assert!(matches!(
            super::admit_session_turn_for_execution(&path, &next).unwrap(),
            AlreadySettled(_)
        ));
        let claim = |prior, input| super::claim_session_auto_retry(&path, input, prior).unwrap();
        assert_eq!(claim(&owner, &next), Stale);
        assert_eq!(claim(&failed, &original), Stale);
        let mut wrong_owner = failed.clone();
        wrong_owner.operation_id = "other".into();
        assert_eq!(claim(&wrong_owner, &next), Stale);
        let mut changed = next.clone();
        changed.cwd.push_str("/other-attempt");
        assert_eq!(claim(&failed, &changed), Stale);
        let mut changed = next.clone();
        changed.input.display_text.push('!');
        assert_eq!(claim(&failed, &changed), Stale);
        let mut changed = next.clone();
        changed.attachment_paths.push("different".into());
        assert_eq!(claim(&failed, &changed), Stale);
        let competing = prompt_submission("turn", "competitor");
        let outcomes = std::thread::scope(|scope| {
            let a = scope.spawn(|| claim(&failed, &next));
            let b = scope.spawn(|| claim(&failed, &competing));
            [a.join().unwrap(), b.join().unwrap()]
        });
        let ([Claimed(winner), Stale] | [Stale, Claimed(winner)]) = outcomes else {
            panic!("only one scheduler may claim the failure");
        };
        assert!(winner.revision > failed.revision);
        assert_ne!(winner.operation_id, owner.operation_id);
        assert_eq!(claim(&failed, &next), Stale);
        // Retry admission already claimed execution. It must own interactions
        // without another starter promotion, even after a competing retry.
        assert!(
            super::with_interaction_turn(path.parent().unwrap(), &winner.turn_id, || Ok(true))
                .unwrap()
        );
        assert!(
            super::persist_session_turn_failure_owned(&path, &owner, &error, "late")
                .unwrap()
                .is_none()
        );
        assert!(
            super::failed_auto_retry_owner(&path, &owner, &error)
                .unwrap()
                .is_none()
        );
        let snapshot: Value = read_json(&path).unwrap();
        assert_eq!(snapshot["liveTurnActivity"], "accepted");
        assert_eq!(snapshot["lifecycleOperationId"], winner.operation_id);
        assert_eq!(snapshot["promptRetry"], retry_state);
        assert_eq!(snapshot["promptEventId"], "event");
        assert!(snapshot["turnError"].is_null());
        // Even the same error on the next generation cannot renew the old authority.
        super::persist_session_turn_failure_owned(&path, &winner, &error, "again").unwrap();
        assert!(
            super::failed_auto_retry_owner(&path, &owner, &error)
                .unwrap()
                .is_none()
        );
        assert_eq!(claim(&failed, &next), Stale);
        assert!(
            super::failed_auto_retry_owner(&path, &winner, &error)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn scheduler_cannot_reopen_manual_failure_cancellation_or_completion() {
        use super::AcpTurnExecutionClaim::{Claimed, Stale};
        for status in [
            AcpLatestTurnStatus::Failed,
            AcpLatestTurnStatus::Cancelled,
            AcpLatestTurnStatus::Completed,
        ] {
            let temp = tempfile::tempdir().unwrap();
            let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
            let original = prompt_submission("turn", "first");
            let Claimed(mut owner) =
                super::admit_session_turn_for_execution(&path, &original).unwrap()
            else {
                panic!("first claim")
            };
            let terminal = if status == AcpLatestTurnStatus::Failed {
                let error = crate::runtime_error::manual_runtime_error_info(
                    crate::runtime_error::RuntimeErrorDomain::Provider,
                    "provider.auth-required",
                    "auth",
                    json!({}),
                );
                super::persist_session_turn_failure_owned(&path, &owner, &error, "failed")
            } else {
                super::persist_session_turn_terminal_owned(
                    &path,
                    "turn",
                    Some(&owner.operation_id),
                    owner.revision,
                    status,
                    "stop",
                    "now",
                )
            }
            .unwrap()
            .unwrap();
            owner.revision = terminal.revision;
            assert_eq!(
                super::claim_session_auto_retry(
                    &path,
                    &prompt_submission("turn", "second"),
                    &owner
                )
                .unwrap(),
                Stale
            );
            assert_eq!(
                super::read_lifecycle_header_snapshot(&path)
                    .unwrap()
                    .unwrap(),
                terminal
            );
        }
    }

    #[test]
    fn frozen_scheduled_abandoned_execution_receipt_requires_a_winning_failure() {
        for stopped in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
            let prompt = prompt_submission("turn", "provider");
            let super::AcpTurnExecutionClaim::Claimed(owner) =
                super::admit_session_turn_for_execution(&path, &prompt).unwrap()
            else {
                panic!("missing execution")
            };
            if stopped {
                let stop = super::request_session_stop(&path, "stop", "10Z").unwrap();
                super::persist_session_turn_terminal_owned(
                    &path,
                    &owner.turn_id,
                    stop.operation_id.as_deref(),
                    stop.revision,
                    AcpLatestTurnStatus::Cancelled,
                    "cancelled",
                    "11Z",
                )
                .unwrap()
                .unwrap();
            }
            let receipts = std::cell::RefCell::new(Vec::new());
            let observe = |update| {
                if let super::AcpPromptSessionUpdate::FailureCommitted(claim) = update {
                    receipts.borrow_mut().push(claim);
                }
                Ok(())
            };
            drop(
                super::AcpLifecycleTerminalGuard::new(path.clone(), owner.clone())
                    .with_notification(Some(&observe)),
            );
            let terminal = super::read_lifecycle_header_snapshot(&path)
                .unwrap()
                .unwrap();
            if stopped {
                assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Cancelled);
                assert!(receipts.borrow().is_empty());
            } else {
                assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Failed);
                assert_eq!(*receipts.borrow(), [owner]);
            }
            assert!(!super::session_turn_is_active(&path, Some(&prompt.turn_id)));
        }
    }

    #[test]
    fn abandoned_execution_persists_displayable_turn_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        crate::storage::write_json(
            &path,
            &serde_json::json!({
                "acpRevision": 2, "turnId": "turn-a", "lifecycleOperationId": "operation-a",
                "availability": "established", "sessionId": "session-a",
                "liveTurnActivity": "accepted", "latestTurnStatus": "none"
            }),
        )
        .unwrap();
        drop(super::AcpLifecycleTerminalGuard::new(
            path.clone(),
            super::AcpLifecycleOwner {
                turn_id: "turn-a".into(),
                operation_id: "operation-a".into(),
                revision: 2,
            },
        ));
        let snapshot: serde_json::Value = crate::storage::read_json(&path).unwrap();
        assert_eq!(snapshot["latestTurnStatus"], "failed");
        assert_eq!(
            snapshot["turnError"]["code"]["code"],
            "acp.turn-execution-failed"
        );
    }

    #[cfg(windows)]
    #[test]
    fn failed_terminal_write_releases_exited_execution() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = prompt_submission("disk-full-turn", "disk-full-operation");
        super::begin_session_turn(&path, &submission).unwrap();
        let header = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        let owner = super::AcpLifecycleOwner {
            turn_id: submission.turn_id.clone(),
            operation_id: submission.operation_id.clone(),
            revision: header.revision,
        };
        // Readers remain allowed, but atomic replacement is denied deterministically.
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let notified = std::cell::Cell::new(false);
        let notify = |event| {
            assert!(matches!(event, super::AcpPromptSessionUpdate::Changed));
            let failure = super::session_execution_error(path.parent().unwrap()).unwrap();
            assert_eq!(failure.owner, owner);
            assert_eq!(failure.error.code_str(), "runtime.io.storage-full");
            assert_eq!(
                super::read_lifecycle_header_snapshot(&path)?
                    .unwrap()
                    .latest_turn_status,
                super::AcpLatestTurnStatus::None
            );
            notified.set(true);
            Ok(())
        };
        let mut guard = super::AcpLifecycleTerminalGuard::new(path.clone(), owner.clone())
            .with_notification(Some(&notify));
        let result: anyhow::Result<()> =
            guard.execute(|| Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into()));
        assert!(result.is_err());
        assert!(
            notified.get(),
            "memory error notification precedes persistence"
        );
        let unchanged = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(
            unchanged.revision, header.revision,
            "failed commit must not manufacture a durable revision"
        );
        assert_eq!(
            unchanged.latest_turn_status,
            super::AcpLatestTurnStatus::None
        );
        assert!(
            !super::session_turn_is_active(&path, Some(&submission.turn_id)),
            "exited execution must be released even when terminal replacement fails"
        );
        drop(locked);
        let recovered = super::reconcile_orphaned_session_turn(&path)
            .unwrap()
            .unwrap();
        assert_eq!(
            recovered.turn_error.unwrap().code_str(),
            "runtime.io.storage-full"
        );
        assert!(super::session_execution_error(path.parent().unwrap()).is_none());
        assert!(
            super::reconcile_orphaned_session_turn(&path)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn execution_error_observation_is_scoped_and_never_clears_a_new_owner() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let old = super::AcpLifecycleOwner {
            turn_id: "old".into(),
            operation_id: "op-old".into(),
            revision: 1,
        };
        let new = super::AcpLifecycleOwner {
            turn_id: "new".into(),
            operation_id: "op-new".into(),
            revision: 4,
        };
        super::mark_session_turn_active(
            &path,
            old.clone(),
            super::metadata_writer(&path).unwrap(),
            super::ExecutionLeaseHolder::Starter,
        );
        assert!(super::observe_session_execution_error(
            &path,
            &old,
            &session_config_unavailable_error()
        ));
        super::mark_session_turn_active(
            &path,
            new.clone(),
            super::metadata_writer(&path).unwrap(),
            super::ExecutionLeaseHolder::Starter,
        );
        assert!(!super::observe_session_execution_error(
            &path,
            &old,
            &session_config_unavailable_error()
        ));
        super::release_session_execution(&path, &old);
        assert!(super::session_turn_is_active(&path, Some("new")));
        assert!(super::session_execution_error(path.parent().unwrap()).is_none());
        super::release_session_execution(&path, &new);
    }

    #[test]
    fn known_turn_failure_persists_after_same_turn_revision_drift() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        crate::storage::write_json(
            &path,
            &serde_json::json!({
                "acpRevision": 9, "turnId": "turn-a", "lifecycleOperationId": "operation-a",
                "availability": "established", "sessionId": "session-a",
                "liveTurnActivity": "accepted", "latestTurnStatus": "none",
                "promptSubmission": prompt_submission("turn-a", "operation-a"),
            }),
        )
        .unwrap();
        let error = session_config_unavailable_error();
        let owner = super::AcpLifecycleOwner {
            turn_id: "turn-a".into(),
            operation_id: "operation-a".into(),
            revision: 2,
        };
        let persisted = super::persist_session_turn_failure_owned(&path, &owner, &error, "10Z")
            .unwrap()
            .expect("same turn+operation must still accept a known failure after revision drift");
        assert_eq!(persisted.latest_turn_status, AcpLatestTurnStatus::Failed);
        assert_eq!(persisted.turn_error.as_ref(), Some(&error));
        let snapshot = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.turn_error.as_ref(), Some(&error));
    }

    #[test]
    fn placeholder_turn_error_is_upgraded_by_structured_reason_on_same_turn() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        crate::storage::write_json(
            &path,
            &serde_json::json!({
                "acpRevision": 2, "turnId": "turn-a", "lifecycleOperationId": "operation-a",
                "availability": "established", "sessionId": "session-a",
                "liveTurnActivity": "accepted", "latestTurnStatus": "none"
            }),
        )
        .unwrap();
        let owner = super::AcpLifecycleOwner {
            turn_id: "turn-a".into(),
            operation_id: "operation-a".into(),
            revision: 2,
        };
        drop(super::AcpLifecycleTerminalGuard::new(
            path.clone(),
            owner.clone(),
        ));
        let error = session_config_unavailable_error();
        let persisted = super::persist_session_turn_failure_owned(&path, &owner, &error, "11Z")
            .unwrap()
            .expect("a known failure must upgrade the same turn's reasonless placeholder");
        assert_eq!(persisted.turn_error.as_ref(), Some(&error));
        assert_eq!(
            persisted.turn_error.as_ref().map(|error| error.code_str()),
            Some("acp.session-config-value-unavailable")
        );
    }

    #[test]
    fn structured_turn_error_is_not_replaced_by_placeholder_on_same_turn() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        crate::storage::write_json(
            &path,
            &serde_json::json!({
                "acpRevision": 2, "turnId": "turn-a", "lifecycleOperationId": "operation-a",
                "availability": "established", "sessionId": "session-a",
                "liveTurnActivity": "accepted", "latestTurnStatus": "none"
            }),
        )
        .unwrap();
        let owner = super::AcpLifecycleOwner {
            turn_id: "turn-a".into(),
            operation_id: "operation-a".into(),
            revision: 2,
        };
        let error = session_config_unavailable_error();
        super::persist_session_turn_failure_owned(&path, &owner, &error, "12Z")
            .unwrap()
            .unwrap();
        drop(super::AcpLifecycleTerminalGuard::new(path.clone(), owner));
        let snapshot = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.turn_error.as_ref(), Some(&error));
    }

    #[test]
    fn orphaned_in_flight_turn_preserves_persisted_turn_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let error = session_config_unavailable_error();
        let submission = prompt_submission("turn-orphan-error", "operation-orphan-error");
        let super::AcpTurnExecutionClaim::Claimed(owner) =
            super::admit_session_turn_for_execution(&path, &submission).unwrap()
        else {
            panic!("missing admission")
        };
        let mut value: Value = read_json(&path).unwrap();
        value["availability"] = json!("established");
        value["sessionId"] = json!("session-a");
        value["turnError"] = json!(error);
        write_json(&path, &value).unwrap();
        super::release_session_execution(&path, &owner);
        super::load_session_metadata_value(&path, None).unwrap();
        assert_eq!(read_json::<Value>(&path).unwrap(), value);
        let header = super::reconcile_orphaned_session_turn(&path)
            .unwrap()
            .expect("in-flight orphan must settle");
        assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Failed);
        assert_eq!(header.turn_error.as_ref(), Some(&error));
        let snapshot = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.turn_error.as_ref(), Some(&error));
    }

    #[test]
    fn background_turn_error_preserves_reason_and_cannot_leak_into_next_turn() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        crate::storage::write_json(
            &path,
            &serde_json::json!({
                "acpRevision": 2, "turnId": "turn-a", "lifecycleOperationId": "operation-a",
                "availability": "established", "sessionId": "session-a",
                "liveTurnActivity": "accepted", "latestTurnStatus": "none"
            }),
        )
        .unwrap();
        let owner = super::AcpLifecycleOwner {
            turn_id: "turn-a".into(),
            operation_id: "operation-a".into(),
            revision: 2,
        };
        let mut error = crate::runtime_error::manual_runtime_error_info(
            crate::runtime_error::RuntimeErrorDomain::Provider,
            "acp.session-request-failed",
            "resume failed",
            serde_json::json!({"method": "session/resume"}),
        );
        error.raw = Some(
            serde_json::json!({"code": -32603, "message": "Internal error",
            "data": {"details": "thread session-a already has an active writer"}}),
        );
        let mut guard = super::AcpLifecycleTerminalGuard::new(path.clone(), owner.clone());
        let result: anyhow::Result<()> =
            guard.execute(|| Err(crate::runtime_error::runtime_error(error.clone())));
        assert!(result.is_err());
        let failed = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(failed.turn_error.as_ref(), Some(&error));
        assert_eq!(failed.revision, 3);
        let next = AcpPromptSubmission {
            turn_id: "turn-b".into(),
            operation_id: "operation-b".into(),
            adapter_id: "codex-acp".into(),
            adapter_display_name: "Codex".into(),
            cwd: "C:/tmp".into(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "retry".into(),
                quotes: vec![],
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: vec![],
            admitted_at: "4Z".into(),
        };
        begin_session_turn(&path, &next).unwrap();
        assert!(
            super::persist_session_turn_failure_owned(&path, &owner, &error, "5Z")
                .unwrap()
                .is_none()
        );
        let latest = super::read_lifecycle_header_snapshot(&path)
            .unwrap()
            .unwrap();
        assert_eq!(latest.turn_id.as_deref(), Some("turn-b"));
        assert!(latest.turn_error.is_none());
    }

    #[test]
    fn terminal_persistence_failure_does_not_replace_original_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        std::fs::create_dir(&path).unwrap();
        let owner = super::AcpLifecycleOwner {
            turn_id: "turn-a".into(),
            operation_id: "operation-a".into(),
            revision: 2,
        };
        let mut guard = super::AcpLifecycleTerminalGuard::new(path, owner);
        let result: anyhow::Result<()> =
            guard.execute(|| Err(anyhow::anyhow!("ORIGINAL_IO_FAILURE")));
        let error = result.unwrap_err();
        let info = crate::runtime_error::normalize_runtime_error(&error);
        assert!(info.diagnostic.starts_with("ORIGINAL_IO_FAILURE\n"));
        assert!(info.diagnostic.contains("ACP terminal persistence failed:"));
        assert_eq!(info.recovery, crate::runtime_error::RecoveryMode::Manual);
        assert!(
            !guard.armed,
            "a generic Drop failure must not replace the original error"
        );
    }

    #[test]
    fn prompt_admission_and_terminal_settlement_are_scoped_to_turn_identity() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission =
            |turn_id: &str, operation_id: &str, admitted_at: &str| AcpPromptSubmission {
                turn_id: turn_id.to_string(),
                operation_id: operation_id.to_string(),
                adapter_id: "codex-acp".to_string(),
                adapter_display_name: "Codex".to_string(),
                cwd: "C:/tmp/attempt".to_string(),
                input: crate::provider::ConversationPromptInput {
                    context_connections: Vec::new(),
                    display_text: format!("message for {turn_id}"),
                    quotes: Vec::new(),
                    role: None,
                    workspace_files: Vec::new(),
                },
                attachment_paths: vec![format!("{turn_id}.txt")],
                admitted_at: admitted_at.to_string(),
            };

        let first = submission("turn-a", "operation-a", "2026-08-19T10:00:00Z");
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &first).unwrap() else {
            panic!("first admission must start the turn");
        };
        assert_eq!(started.revision, 1);
        assert_eq!(started.turn_id.as_deref(), Some("turn-a"));
        assert_eq!(started.live_turn_activity, AcpLiveTurnActivity::Starting);
        assert_eq!(
            super::read_session_prompt_submission(&path, "turn-a").unwrap(),
            Some(first.clone()),
        );

        let duplicate_submission = AcpPromptSubmission {
            operation_id: "operation-duplicate".to_string(),
            admitted_at: "2026-08-19T10:00:01Z".to_string(),
            ..first.clone()
        };
        let AcpTurnAdmission::ExistingActive(duplicate) =
            begin_session_turn(&path, &duplicate_submission).unwrap()
        else {
            panic!("duplicate active admission must be classified without starting");
        };
        assert_eq!(duplicate.revision, 1);
        assert_eq!(duplicate.operation_id.as_deref(), Some("operation-a"));
        let mut conflicting = first.clone();
        conflicting.input.display_text = "different payload".to_string();
        assert!(
            begin_session_turn(&path, &conflicting)
                .unwrap_err()
                .to_string()
                .starts_with("acp.prompt-submission-conflict")
        );

        assert!(
            begin_session_turn(
                &path,
                &submission("turn-b", "operation-b", "2026-08-19T10:00:02Z"),
            )
            .unwrap_err()
            .to_string()
            .starts_with("acp.prompt-session-busy")
        );

        assert!(
            super::persist_session_turn_terminal_owned(
                &path,
                "turn-stale",
                Some("operation-a"),
                started.revision,
                AcpLatestTurnStatus::Failed,
                "provider-error",
                "2026-08-19T10:00:03Z",
            )
            .unwrap()
            .is_none()
        );

        let terminal = super::persist_session_turn_terminal_owned(
            &path,
            "turn-a",
            Some("operation-a"),
            started.revision,
            AcpLatestTurnStatus::Cancelled,
            "cancelled",
            "2026-08-19T10:00:04Z",
        )
        .unwrap()
        .unwrap();
        assert_eq!(terminal.revision, 2);
        assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Cancelled);
        assert_eq!(terminal.live_turn_activity, AcpLiveTurnActivity::Idle);
        assert!(matches!(
            begin_session_turn(&path, &duplicate_submission).unwrap(),
            AcpTurnAdmission::ExistingTerminal(_)
        ));

        let AcpTurnAdmission::Started(next) = begin_session_turn(
            &path,
            &submission("turn-b", "operation-b", "2026-08-19T10:00:05Z"),
        )
        .unwrap() else {
            panic!("terminal predecessor must allow a new turn");
        };
        assert_eq!(next.revision, 3);
        assert_eq!(next.turn_id.as_deref(), Some("turn-b"));

        assert!(
            super::persist_session_turn_terminal_owned(
                &path,
                "turn-a",
                Some("operation-a"),
                started.revision,
                AcpLatestTurnStatus::Failed,
                "late-provider-error",
                "2026-08-19T10:00:06Z",
            )
            .unwrap()
            .is_none()
        );
        let current = super::read_lifecycle_header(&path).unwrap().unwrap();
        assert_eq!(current.revision, 3);
        assert_eq!(current.turn_id.as_deref(), Some("turn-b"));
        assert_eq!(current.live_turn_activity, AcpLiveTurnActivity::Starting);
    }

    #[test]
    fn acp_maintenance_foreign_owner_prevents_orphan_settlement() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = prompt_submission("follow-up", "operation");
        begin_session_turn(&path, &submission).unwrap();
        super::clear_session_turn_active(&path, Some(&submission.turn_id));
        let before = std::fs::read(&path).unwrap();
        // A different handle models a writer that has no local registry entry.
        let other = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(temp.path().join("acp.maintenance.lock"))
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&other).unwrap();
        let result = super::reconcile_orphaned_session_turn(&path);
        assert!(
            std::fs::read(&path).unwrap() == before,
            "a foreign writer owns this follow-up, got {result:?}"
        );
        assert!(!matches!(result, Ok(Some(_))));
        drop(other);
        let settled = super::reconcile_orphaned_session_turn(&path)
            .unwrap()
            .unwrap();
        assert_eq!(settled.stop_reason.as_deref(), Some("process-interrupted"));
        assert!(
            super::reconcile_orphaned_session_turn(&path)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn orphaned_durable_submission_converges_after_process_state_is_lost() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-orphan".to_string(),
            operation_id: "operation-orphan".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "survive restart".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: vec!["evidence.txt".to_string()],
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        assert!(matches!(
            begin_session_turn(&path, &submission).unwrap(),
            AcpTurnAdmission::Started(_)
        ));
        super::clear_session_turn_active(&path, Some("turn-orphan"));

        assert!(matches!(
            inspect_session_turn(&path, &submission).unwrap(),
            Some(AcpTurnAdmission::ExistingTerminal(_))
        ));

        let header = super::read_lifecycle_header(&path).unwrap().unwrap();

        assert_eq!(header.live_turn_activity, AcpLiveTurnActivity::Idle);
        assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Failed);
        assert_eq!(header.stop_reason.as_deref(), Some("process-interrupted"));
        assert_eq!(
            header.turn_error.as_ref().map(|error| error.code_str()),
            Some("acp.turn-execution-failed")
        );
        assert!(
            header
                .turn_error
                .as_ref()
                .is_some_and(|error| !error.diagnostic.is_empty()),
            "process-interrupted orphans must persist a displayable placeholder reason"
        );
        assert_eq!(
            super::read_session_prompt_submission(&path, "turn-orphan").unwrap(),
            Some(submission),
        );
    }

    #[test]
    fn orphaned_durable_stop_converges_to_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-stopped-orphan".to_string(),
            operation_id: "operation-stopped-orphan".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "stop before provider startup".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        begin_session_turn(&path, &submission).unwrap();
        super::request_session_stop(&path, "stop-operation", "2026-08-19T10:00:01Z").unwrap();
        super::clear_session_turn_active(&path, Some(&submission.turn_id));

        assert!(matches!(
            inspect_session_turn(&path, &submission).unwrap(),
            Some(AcpTurnAdmission::ExistingTerminal(_))
        ));
        let header = super::read_lifecycle_header(&path).unwrap().unwrap();
        assert_eq!(header.live_turn_activity, AcpLiveTurnActivity::Idle);
        assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::Cancelled);
        assert_eq!(header.stop_reason.as_deref(), Some("cancelled"));
    }

    #[test]
    fn stop_preserves_session_availability_and_duplicate_operation() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        write_json(
            &path,
            &json!({
                "sessionId": "provider-session",
                "availability": "established",
                "liveTurnActivity": "running",
                "latestTurnStatus": "none"
            }),
        )
        .unwrap();

        let accepted =
            super::request_session_stop(&path, "stop-1", "2026-08-19T10:00:00Z").unwrap();
        assert_eq!(accepted.availability, AcpSessionAvailability::Established);
        assert_eq!(
            accepted.live_turn_activity,
            AcpLiveTurnActivity::CancelRequested
        );
        assert_eq!(accepted.revision, 1);

        let duplicate =
            super::request_session_stop(&path, "stop-2", "2026-08-19T10:00:01Z").unwrap();
        assert_eq!(duplicate.operation_id, accepted.operation_id);
        assert_eq!(duplicate.revision, accepted.revision);
        let duplicate_outcome =
            super::request_session_stop_outcome(&path, "stop-3", "2026-08-19T10:00:01Z").unwrap();
        assert!(duplicate_outcome.owner.is_none());

        let terminal = super::persist_session_terminal(
            &path,
            AcpLatestTurnStatus::Cancelled,
            "cancelled",
            "2026-08-19T10:00:02Z",
        )
        .unwrap();
        assert_eq!(terminal.availability, AcpSessionAvailability::Established);
        assert_eq!(terminal.live_turn_activity, AcpLiveTurnActivity::Idle);
        assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Cancelled);
    }

    #[test]
    fn terminal_stop_is_noop_and_cannot_claim_a_later_turn() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let first = AcpPromptSubmission {
            turn_id: "turn-1".to_string(),
            operation_id: "operation-1".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                display_text: "first".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
                context_connections: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        begin_session_turn(&path, &first).unwrap();
        let accepted =
            super::request_session_stop_outcome(&path, "stop-1", "2026-08-19T10:00:01Z").unwrap();
        let old_owner = accepted.owner.clone().unwrap();
        super::persist_session_terminal(
            &path,
            AcpLatestTurnStatus::Cancelled,
            "cancelled",
            "2026-08-19T10:00:02Z",
        )
        .unwrap();

        let second = AcpPromptSubmission {
            turn_id: "turn-2".to_string(),
            operation_id: "operation-2".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "second".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            admitted_at: "2026-08-19T10:00:03Z".to_string(),
            ..first
        };
        begin_session_turn(&path, &second).unwrap();
        assert!(!super::lifecycle_owner_still_cancelling(&path, &old_owner).unwrap());
    }

    #[test]
    fn idle_session_stop_does_not_create_a_synthetic_turn() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        write_json(
            &path,
            &json!({
                "sessionId": "provider-session",
                "availability": "established",
                "liveTurnActivity": "idle",
                "latestTurnStatus": "none"
            }),
        )
        .unwrap();

        let outcome =
            super::request_session_stop_outcome(&path, "stop-idle", "2026-08-19T10:00:00Z")
                .unwrap();
        assert!(outcome.owner.is_none());
        assert_eq!(
            outcome.lifecycle.live_turn_activity,
            AcpLiveTurnActivity::Idle
        );
        assert_eq!(
            outcome.lifecycle.latest_turn_status,
            AcpLatestTurnStatus::None
        );
        assert!(outcome.lifecycle.turn_id.is_none());
    }

    #[test]
    fn prompt_admission_migrates_legacy_session_metadata_to_the_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let attempt_dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let session_path = attempt_dir.join("acp.session.json");
        let snapshot_path = attempt_dir.join("acp.snapshot.json");
        write_json(
            &session_path,
            &json!({
                "adapterId": "codex-acp",
                "adapterDisplayName": "Codex",
                "cwd": "C:/tmp/attempt",
                "sessionId": "legacy-session",
                "availability": "established",
                "liveTurnActivity": "idle",
                "latestTurnStatus": "completed",
                "restored": true,
                "capabilities": {},
                "createdAt": "2026-08-19T09:00:00Z",
                "updatedAt": "2026-08-19T09:00:00Z"
            }),
        )
        .unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-migrated".to_string(),
            operation_id: "operation-migrated".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "continue legacy session".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };

        assert!(matches!(
            begin_session_turn(&snapshot_path, &submission).unwrap(),
            AcpTurnAdmission::Started(_)
        ));

        let snapshot: Value = read_json(&snapshot_path).unwrap();
        assert_eq!(
            snapshot.get("sessionId").and_then(Value::as_str),
            Some("legacy-session")
        );
        assert_eq!(
            snapshot
                .get("promptSubmission")
                .and_then(|value| value.get("turnId"))
                .and_then(Value::as_str),
            Some("turn-migrated")
        );
        assert_eq!(
            read_json::<Value>(&session_path)
                .unwrap()
                .get("liveTurnActivity")
                .and_then(Value::as_str),
            Some("idle")
        );
    }

    #[test]
    fn active_turn_identity_is_shared_by_session_and_snapshot_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let attempt_dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let session_path = attempt_dir.join("acp.session.json");
        let snapshot_path = attempt_dir.join("acp.snapshot.json");
        let submission = AcpPromptSubmission {
            turn_id: "turn-shared".to_string(),
            operation_id: "operation-shared".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: attempt_dir.to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "shared lifecycle".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        assert!(matches!(
            begin_session_turn(&session_path, &submission).unwrap(),
            AcpTurnAdmission::Started(_)
        ));
        let snapshot: Value = read_json(&session_path).unwrap();
        write_json(&snapshot_path, &snapshot).unwrap();

        assert!(
            super::reconcile_orphaned_session_turn(&snapshot_path)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            super::read_lifecycle_header(&snapshot_path)
                .unwrap()
                .unwrap()
                .live_turn_activity,
            AcpLiveTurnActivity::Starting
        );
        super::clear_session_turn_active(&snapshot_path, Some("turn-shared"));
    }

    #[test]
    fn execution_claim_requires_admission_identity_and_is_single_use() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-claim".to_string(),
            operation_id: "operation-claim".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "claim me".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &submission).unwrap()
        else {
            panic!("claim test admission must start");
        };
        assert!(matches!(
            super::claim_session_turn_for_execution(&path, "turn-claim", started.revision, "",)
                .unwrap(),
            super::AcpTurnExecutionClaim::Stale
        ));
        let claimed = match super::claim_session_turn_for_execution(
            &path,
            "turn-claim",
            started.revision,
            "operation-claim",
        )
        .unwrap()
        {
            super::AcpTurnExecutionClaim::Claimed(header) => header,
            claim => panic!("expected ownership claim, got {claim:?}"),
        };
        assert!(matches!(
            super::claim_session_turn_for_execution(
                &path,
                "turn-claim",
                started.revision,
                "operation-claim",
            )
            .unwrap(),
            super::AcpTurnExecutionClaim::Stale
        ));
        assert!(matches!(
            super::persist_session_turn_terminal_owned(
                &path,
                "turn-claim",
                Some("operation-claim"),
                started.revision,
                AcpLatestTurnStatus::Failed,
                "provider-error",
                "2026-08-19T10:00:01Z",
            )
            .unwrap(),
            None
        ));
        assert!(matches!(
            super::persist_session_turn_terminal_owned(
                &path,
                "turn-claim",
                Some("operation-claim"),
                claimed.revision,
                AcpLatestTurnStatus::Failed,
                "provider-error",
                "2026-08-19T10:00:01Z",
            )
            .unwrap(),
            Some(_)
        ));
        assert!(matches!(
            super::persist_session_turn_terminal_owned(
                &path,
                "turn-claim",
                Some("operation-claim"),
                claimed.revision,
                AcpLatestTurnStatus::Failed,
                "late-provider-error",
                "2026-08-19T10:00:02Z",
            )
            .unwrap(),
            None
        ));
    }

    #[test]
    fn owned_metadata_write_advances_terminal_and_rejects_reuse() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-owned".to_string(),
            operation_id: "operation-owned".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "run owned".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &submission).unwrap()
        else {
            panic!("owned metadata admission must start");
        };
        let owner = match super::claim_session_turn_for_execution(
            &path,
            &submission.turn_id,
            started.revision,
            &submission.operation_id,
        )
        .unwrap()
        {
            super::AcpTurnExecutionClaim::Claimed(owner) => owner,
            claim => panic!("expected ownership claim, got {claim:?}"),
        };

        let mut running = load_session_metadata(&path, None).unwrap();
        running.availability = AcpSessionAvailability::Established;
        running.live_turn_activity = AcpLiveTurnActivity::Running;
        running.latest_turn_status = AcpLatestTurnStatus::None;
        let running_header = super::write_session_metadata_owned(&path, &running, &owner)
            .unwrap()
            .expect("owner should write running metadata");
        assert_eq!(running_header.revision, owner.revision);
        assert_eq!(
            running_header.live_turn_activity,
            AcpLiveTurnActivity::Running
        );

        let mut completed = running;
        completed.live_turn_activity = AcpLiveTurnActivity::Idle;
        completed.latest_turn_status = AcpLatestTurnStatus::Completed;
        let terminal = super::write_session_metadata_owned(&path, &completed, &owner)
            .unwrap()
            .expect("owner should settle terminal metadata");
        assert_eq!(terminal.revision, owner.revision + 1);
        assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Completed);
        assert!(
            super::write_session_metadata_owned(&path, &completed, &owner)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn stop_takeover_rejects_old_provider_metadata_owner() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-stop".to_string(),
            operation_id: "operation-provider".to_string(),
            adapter_id: "codex-acp".to_string(),
            adapter_display_name: "Codex".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "stop me".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-19T10:00:00Z".to_string(),
        };
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &submission).unwrap()
        else {
            panic!("stop takeover admission must start");
        };
        let owner = match super::claim_session_turn_for_execution(
            &path,
            &submission.turn_id,
            started.revision,
            &submission.operation_id,
        )
        .unwrap()
        {
            super::AcpTurnExecutionClaim::Claimed(owner) => owner,
            claim => panic!("expected ownership claim, got {claim:?}"),
        };
        let stopped =
            super::request_session_stop(&path, "operation-stop", "2026-08-19T10:00:01Z").unwrap();

        let mut stale = load_session_metadata(&path, None).unwrap();
        stale.availability = AcpSessionAvailability::Established;
        stale.live_turn_activity = AcpLiveTurnActivity::Idle;
        stale.latest_turn_status = AcpLatestTurnStatus::Failed;
        assert!(
            super::write_session_metadata_owned(&path, &stale, &owner)
                .unwrap()
                .is_none()
        );
        let current = super::read_lifecycle_header(&path)
            .unwrap()
            .expect("stop lifecycle should remain durable");
        assert_eq!(current.revision, stopped.revision);
        assert_eq!(current.operation_id.as_deref(), Some("operation-stop"));
        assert_eq!(
            current.live_turn_activity,
            AcpLiveTurnActivity::CancelRequested
        );
        assert_eq!(current.latest_turn_status, AcpLatestTurnStatus::None);
        let terminal = super::persist_session_turn_terminal_owned(
            &path,
            current.turn_id.as_deref().unwrap(),
            current.operation_id.as_deref(),
            current.revision,
            AcpLatestTurnStatus::Cancelled,
            "cancelled",
            "2026-08-19T10:00:02Z",
        )
        .unwrap()
        .expect("stop owner should settle the cancelled terminal");
        assert_eq!(terminal.revision, stopped.revision + 1);
        assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Cancelled);
    }

    #[test]
    fn cancellation_intent_wins_over_a_racing_provider_completion() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        write_json(
            &path,
            &json!({
                "sessionId": "session-active",
                "availability": "established",
                "liveTurnActivity": "running",
                "latestTurnStatus": "none"
            }),
        )
        .unwrap();

        let stopped =
            super::request_session_stop(&path, "stop-operation", "2026-08-19T10:00:01Z").unwrap();
        let terminal = super::persist_session_turn_terminal_owned(
            &path,
            stopped.turn_id.as_deref().unwrap(),
            stopped.operation_id.as_deref(),
            stopped.revision,
            AcpLatestTurnStatus::Completed,
            "provider-completed",
            "2026-08-19T10:00:02Z",
        )
        .unwrap()
        .expect("the stop owner must settle its turn");

        assert_eq!(terminal.live_turn_activity, AcpLiveTurnActivity::Idle);
        assert_eq!(terminal.latest_turn_status, AcpLatestTurnStatus::Cancelled);
        assert_eq!(terminal.stop_reason.as_deref(), Some("cancelled"));
        assert_eq!(terminal.availability, AcpSessionAvailability::Established);
    }

    #[test]
    fn metadata_without_identity_cannot_reset_new_turn_lifecycle() {
        let current = json!({
            "acpRevision": 4,
            "turnId": "turn-new",
            "lifecycleOperationId": "operation-new",
            "liveTurnActivity": "starting",
            "latestTurnStatus": "none"
        });
        let mut stale = json!({
            "availability": "established",
            "liveTurnActivity": "idle",
            "latestTurnStatus": "completed"
        });
        super::merge_session_lifecycle(Some(&current), &mut stale);
        let header = super::lifecycle_header_from_value(&stale);
        assert_eq!(header.turn_id.as_deref(), Some("turn-new"));
        assert_eq!(header.live_turn_activity, AcpLiveTurnActivity::Starting);
        assert_eq!(header.latest_turn_status, AcpLatestTurnStatus::None);
    }

    #[test]
    fn first_provider_metadata_write_keeps_explicit_launch_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-new".to_string(),
            operation_id: "operation-new".to_string(),
            adapter_id: "claude-acp".to_string(),
            adapter_display_name: "Claude".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "hi".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-21T10:00:00Z".to_string(),
        };
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &submission).unwrap()
        else {
            panic!("launch override test admission must start");
        };
        let owner = match super::claim_session_turn_for_execution(
            &path,
            &submission.turn_id,
            started.revision,
            &submission.operation_id,
        )
        .unwrap()
        {
            super::AcpTurnExecutionClaim::Claimed(owner) => owner,
            claim => panic!("expected ownership claim, got {claim:?}"),
        };
        let mut running = load_session_metadata(&path, None).unwrap();
        running.session_id = Some("session-new".to_string());
        running.availability = AcpSessionAvailability::Established;
        running.live_turn_activity = AcpLiveTurnActivity::Running;
        running.model_override = Some("sonnet".to_string());
        running.permission_mode_override = Some("default".to_string());
        running.config_option_overrides =
            std::collections::BTreeMap::from([("effort".to_string(), "high".to_string())]);

        super::write_session_metadata_owned(&path, &running, &owner)
            .unwrap()
            .expect("first provider metadata write must keep its owner");
        let persisted = read_json::<Value>(&path).unwrap();

        assert_eq!(persisted["modelOverride"], "sonnet");
        assert_eq!(persisted["permissionModeOverride"], "default");
        assert_eq!(persisted["configOptionOverrides"]["effort"], "high");
    }

    #[test]
    fn established_session_keeps_command_owned_override_clear() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-existing".to_string(),
            operation_id: "operation-existing".to_string(),
            adapter_id: "claude-acp".to_string(),
            adapter_display_name: "Claude".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "follow up".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-21T10:00:00Z".to_string(),
        };
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &submission).unwrap()
        else {
            panic!("command clear test admission must start");
        };
        let owner = match super::claim_session_turn_for_execution(
            &path,
            &submission.turn_id,
            started.revision,
            &submission.operation_id,
        )
        .unwrap()
        {
            super::AcpTurnExecutionClaim::Claimed(owner) => owner,
            claim => panic!("expected ownership claim, got {claim:?}"),
        };
        let mut stale_provider = load_session_metadata(&path, None).unwrap();
        stale_provider.session_id = Some("session-existing".to_string());
        stale_provider.availability = AcpSessionAvailability::Established;
        stale_provider.live_turn_activity = AcpLiveTurnActivity::Running;
        stale_provider.model_override = Some("stale-model".to_string());
        stale_provider.permission_mode_override = Some("stale-mode".to_string());
        stale_provider.config_option_overrides =
            std::collections::BTreeMap::from([("effort".to_string(), "stale".to_string())]);
        let mut command_owned = read_json::<Value>(&path).unwrap();
        command_owned["sessionId"] = json!("session-existing");
        if let Some(object) = command_owned.as_object_mut() {
            object.remove("modelOverride");
            object.remove("permissionModeOverride");
            object.remove("configOptionOverrides");
        }
        write_json(&path, &command_owned).unwrap();

        super::write_session_metadata_owned(&path, &stale_provider, &owner)
            .unwrap()
            .expect("same owner provider write must merge command state");
        let persisted = read_json::<Value>(&path).unwrap();

        assert!(persisted.get("modelOverride").is_none());
        assert!(persisted.get("permissionModeOverride").is_none());
        assert!(persisted.get("configOptionOverrides").is_none());
    }

    #[test]
    fn established_session_keeps_command_owned_auto_accept() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(temp.path().join("acp.snapshot.json")).unwrap();
        let submission = AcpPromptSubmission {
            turn_id: "turn-auto-accept".to_string(),
            operation_id: "operation-auto-accept".to_string(),
            adapter_id: "claude-acp".to_string(),
            adapter_display_name: "Claude".to_string(),
            cwd: "C:/tmp/attempt".to_string(),
            input: crate::provider::ConversationPromptInput {
                context_connections: Vec::new(),
                display_text: "follow up".to_string(),
                quotes: Vec::new(),
                role: None,
                workspace_files: Vec::new(),
            },
            attachment_paths: Vec::new(),
            admitted_at: "2026-08-21T10:00:00Z".to_string(),
        };
        let AcpTurnAdmission::Started(started) = begin_session_turn(&path, &submission).unwrap()
        else {
            panic!("auto accept command-owned test admission must start");
        };
        let owner = match super::claim_session_turn_for_execution(
            &path,
            &submission.turn_id,
            started.revision,
            &submission.operation_id,
        )
        .unwrap()
        {
            super::AcpTurnExecutionClaim::Claimed(owner) => owner,
            claim => panic!("expected ownership claim, got {claim:?}"),
        };
        let mut stale_provider = load_session_metadata(&path, None).unwrap();
        stale_provider.session_id = Some("session-existing".to_string());
        stale_provider.availability = AcpSessionAvailability::Established;
        stale_provider.live_turn_activity = AcpLiveTurnActivity::Running;
        stale_provider.auto_accept = true;
        let mut command_owned = read_json::<Value>(&path).unwrap();
        command_owned["sessionId"] = json!("session-existing");
        command_owned["autoAccept"] = json!(false);
        write_json(&path, &command_owned).unwrap();

        super::write_session_metadata_owned(&path, &stale_provider, &owner)
            .unwrap()
            .expect("same owner provider write must merge command Auto Accept");
        let persisted = read_json::<Value>(&path).unwrap();

        assert_eq!(persisted["autoAccept"], false);
    }

    #[test]
    fn live_tool_event_keeps_input_but_defers_output_and_provider_metadata() {
        let mut event = test_timeline_event("tool-1", 1, "");
        event.kind = "toolCall".to_string();
        event.raw = Some(json!({
            "rawInput": { "path": "src/main.rs" },
            "output": "large output",
            "_meta": {
                "goldBandConversation": {
                    "branchId": "agent-internal",
                    "toolName": "Read",
                    "toolOutput": "large normalized output"
                },
                "claudeCode": {
                    "subagent": true,
                    "toolResponse": { "content": "large provider output" }
                },
                "agentTranscript": { "parentToolCallId": "provider-parent" }
            }
        }));

        compact_live_conversation_event(&mut event);

        let raw = event.raw.as_ref().unwrap();
        assert_eq!(
            raw.pointer("/rawInput/path").and_then(Value::as_str),
            Some("src/main.rs")
        );
        assert_eq!(
            raw.pointer("/_meta/goldBandConversation/branchId")
                .and_then(Value::as_str),
            Some("agent-internal")
        );
        assert_eq!(
            raw.pointer("/_meta/goldBandConversation/toolDetailAvailable"),
            Some(&Value::Bool(true))
        );
        assert!(raw.get("output").is_none());
        assert!(
            raw.pointer("/_meta/goldBandConversation/toolOutput")
                .is_none()
        );
        assert!(raw.pointer("/_meta/claudeCode").is_none());
        assert!(raw.pointer("/_meta/agentTranscript").is_none());
    }

    #[test]
    fn structured_diagnostic_persists_stable_code_and_params() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = camino::Utf8PathBuf::from_path_buf(temp.path().join("acp.diagnostics.jsonl"))
            .expect("utf8 path");

        append_structured_diagnostic(
            &path,
            "warning",
            "acp.mcp-transport-unsupported",
            Some(json!({
                "agentType": "codex-acp",
                "skippedServers": [{
                    "name": "legacy",
                    "transport": "sse",
                    "capability": "mcpCapabilities.sse"
                }]
            })),
        )
        .expect("append diagnostic");

        let line = std::fs::read_to_string(path.as_std_path()).expect("read diagnostic");
        let value: Value = serde_json::from_str(line.trim()).expect("parse diagnostic");
        assert_eq!(value["level"], "warning");
        assert_eq!(value["code"], "acp.mcp-transport-unsupported");
        assert_eq!(value["message"], "acp.mcp-transport-unsupported");
        assert_eq!(value["data"]["skippedServers"][0]["transport"], "sse");
    }

    // --- extract_usage_fields ---

    #[test]
    fn extract_usage_all_fields() {
        let raw =
            json!({"used": 12345, "size": 200000, "cost": {"amount": 0.1234, "currency": "USD"}});
        let (used, size, cost) = extract_usage_fields(&raw);
        assert_eq!(used, Some(12345));
        assert_eq!(size, Some(200000));
        assert!(cost.is_some());
        assert!((cost.unwrap() - 0.1234).abs() < 0.0001);
    }

    #[test]
    fn extract_usage_only_used_and_size() {
        let raw = json!({"used": 5000, "size": 200000});
        let (used, size, cost) = extract_usage_fields(&raw);
        assert_eq!(used, Some(5000));
        assert_eq!(size, Some(200000));
        assert_eq!(cost, None);
    }

    #[test]
    fn extract_usage_post_compaction() {
        let raw = json!({"used": 0, "size": 200000});
        let (used, size, cost) = extract_usage_fields(&raw);
        assert_eq!(used, Some(0));
        assert_eq!(size, Some(200000));
        assert_eq!(cost, None);
    }

    #[test]
    fn extract_usage_empty_object() {
        let raw = json!({});
        let (used, size, cost) = extract_usage_fields(&raw);
        assert_eq!(used, None);
        assert_eq!(size, None);
        assert_eq!(cost, None);
    }

    #[test]
    fn extract_usage_missing_cost_amount() {
        let raw = json!({"used": 100, "cost": {"currency": "USD"}});
        let (used, size, cost) = extract_usage_fields(&raw);
        assert_eq!(used, Some(100));
        assert_eq!(size, None);
        assert_eq!(cost, None);
    }

    #[test]
    fn extract_usage_used_is_not_string() {
        // used is a string instead of a number — should return None
        let raw = json!({"used": "abc", "size": 200000});
        let (used, size, _cost) = extract_usage_fields(&raw);
        assert_eq!(used, None);
        assert_eq!(size, Some(200000));
    }

    // --- kind_to_ui_kind ---

    #[test]
    fn kind_to_ui_agent_message_chunk() {
        assert_eq!(kind_to_ui_kind("agent_message_chunk"), "textDelta");
    }

    #[test]
    fn kind_to_ui_user_message_chunk() {
        assert_eq!(kind_to_ui_kind("user_message_chunk"), "userTextDelta");
    }

    #[test]
    fn semantic_empty_agent_content_recognizes_empty_and_unicode_format_chunks() {
        for update in [
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "\u{200b}" }
            }),
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "" }
            }),
        ] {
            let event = normalize_session_update(1, Some("session-1".to_string()), &update);
            assert!(is_semantically_empty_agent_content(&event));
        }
    }

    #[test]
    fn semantic_empty_agent_content_preserves_whitespace_and_visible_text() {
        for text in [" ", "he\u{200b}llo"] {
            let update = json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            });
            let event = normalize_session_update(1, Some("session-1".to_string()), &update);
            assert!(!is_semantically_empty_agent_content(&event));
            assert_eq!(event.content.as_deref(), Some(text));
        }
    }

    #[test]
    fn kind_to_ui_agent_thought_chunk() {
        assert_eq!(kind_to_ui_kind("agent_thought_chunk"), "thoughtDelta");
    }

    #[test]
    fn kind_to_ui_tool_call() {
        assert_eq!(kind_to_ui_kind("tool_call"), "toolCall");
    }

    #[test]
    fn kind_to_ui_tool_call_update() {
        assert_eq!(kind_to_ui_kind("tool_call_update"), "toolCallUpdate");
    }

    #[test]
    fn kind_to_ui_plan() {
        assert_eq!(kind_to_ui_kind("plan"), "plan");
    }

    #[test]
    fn kind_to_ui_usage_update() {
        assert_eq!(kind_to_ui_kind("usage_update"), "usageUpdate");
    }

    #[test]
    fn kind_to_ui_available_commands_update() {
        assert_eq!(
            kind_to_ui_kind("available_commands_update"),
            "availableCommands"
        );
    }

    #[test]
    fn kind_to_ui_current_mode_update() {
        assert_eq!(kind_to_ui_kind("current_mode_update"), "modeUpdate");
    }

    #[test]
    fn kind_to_ui_config_option_update() {
        assert_eq!(kind_to_ui_kind("config_option_update"), "configUpdate");
    }

    #[test]
    fn kind_to_ui_session_info_update() {
        assert_eq!(kind_to_ui_kind("session_info_update"), "sessionInfo");
    }

    #[test]
    fn kind_to_ui_unknown_falls_back_to_raw_diagnostic() {
        assert_eq!(kind_to_ui_kind("some_future_event"), "rawDiagnostic");
    }

    #[test]
    fn kind_to_ui_empty_string_is_raw_diagnostic() {
        assert_eq!(kind_to_ui_kind(""), "rawDiagnostic");
    }

    #[test]
    fn normalizes_context_compaction_control_messages_as_typed_events() {
        let started_update = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Compacting..."},
        });
        let completed_update = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "\n\nCompacting completed."},
        });

        assert_eq!(context_compaction_phase(&started_update), Some("started"));
        assert_eq!(
            context_compaction_phase(&completed_update),
            Some("completed")
        );

        let started = normalize_session_update(7, Some("session-1".to_string()), &started_update);
        assert_eq!(started.kind, "contextCompaction");
        assert_eq!(started.status.as_deref(), Some("running"));
        assert_eq!(started.content, None);
        assert_eq!(
            started
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/contextCompaction/phase"))
                .and_then(Value::as_str),
            Some("started")
        );

        let completed =
            normalize_session_update(8, Some("session-1".to_string()), &completed_update);
        assert_eq!(completed.kind, "contextCompaction");
        assert_eq!(completed.status.as_deref(), Some("completed"));
        assert_eq!(completed.content, None);
    }

    #[test]
    fn normalizes_structured_tool_compaction_as_the_same_typed_lifecycle() {
        let started_update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "compact-1",
            "kind": "think",
            "title": "Compact conversation",
            "status": "in_progress",
            "_meta": {"contextCompaction": {"version": 1}},
        });
        let completed_update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "compact-1",
            "title": "Compact conversation",
            "status": "completed",
            "_meta": {"contextCompaction": {"version": 1}},
        });

        assert_eq!(context_compaction_phase(&started_update), Some("started"));
        assert_eq!(
            context_compaction_phase(&completed_update),
            Some("completed")
        );

        let started = normalize_session_update(10, Some("session-1".to_string()), &started_update);
        assert_eq!(started.kind, "contextCompaction");
        assert_eq!(started.status.as_deref(), Some("running"));
        assert_eq!(started.tool_call_id.as_deref(), Some("compact-1"));
        assert_eq!(started.content, None);

        let completed =
            normalize_session_update(20, Some("session-1".to_string()), &completed_update);
        assert_eq!(completed.kind, "contextCompaction");
        assert_eq!(completed.status.as_deref(), Some("completed"));
        assert_eq!(completed.tool_call_id.as_deref(), Some("compact-1"));
        assert_eq!(completed.content, None);
    }

    #[test]
    fn does_not_infer_compaction_from_a_tool_title_without_structured_metadata() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "ordinary-tool",
            "title": "Compact conversation",
            "status": "in_progress",
        });

        assert_eq!(context_compaction_phase(&update), None);
        let event = normalize_session_update(11, None, &update);
        assert_eq!(event.kind, "toolCall");
        assert_eq!(event.status.as_deref(), Some("in_progress"));
    }

    #[test]
    fn maps_structured_failed_compaction_to_interrupted() {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "compact-1",
            "status": "failed",
            "_meta": {"contextCompaction": {"version": 1}},
        });

        assert_eq!(context_compaction_phase(&update), Some("interrupted"));
        let event = normalize_session_update(21, None, &update);
        assert_eq!(event.kind, "contextCompaction");
        assert_eq!(event.status.as_deref(), Some("interrupted"));
    }

    #[test]
    fn does_not_reclassify_regular_agent_text_that_mentions_compacting() {
        let update = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "The log says Compacting... but work continues."},
        });

        assert_eq!(context_compaction_phase(&update), None);
        let event = normalize_session_update(9, None, &update);
        assert_eq!(event.kind, "textDelta");
        assert_eq!(
            event.content.as_deref(),
            Some("The log says Compacting... but work continues.")
        );
    }

    #[test]
    fn normalizes_claude_agent_launch_into_internal_transcript_metadata() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-agent",
            "_meta": {
                "claudeCode": {
                    "toolName": "Agent",
                    "subagent": true
                }
            }
        });

        let event = normalize_session_update(10, Some("session-1".to_string()), &update);

        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/_meta/agentTranscript/agentLaunch"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/_meta/agentTranscript/toolName"))
                .and_then(Value::as_str),
            Some("Agent")
        );
    }

    #[test]
    fn normalizes_claude_tool_response_into_internal_transcript_metadata() {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-read",
            "_meta": {
                "claudeCode": {
                    "toolName": "Read",
                    "toolResponse": { "content": "normalized output" }
                }
            }
        });

        let event = normalize_session_update(10, Some("session-1".to_string()), &update);
        let raw = event.raw.as_ref().expect("normalized raw event");
        assert_eq!(
            raw.pointer("/_meta/agentTranscript/toolOutput"),
            Some(&json!("normalized output"))
        );
        assert_eq!(
            agent_transcript_tool_output(raw),
            Some(&json!("normalized output"))
        );
    }

    #[test]
    fn normalizes_claude_tool_name_for_a_parented_event_without_reclassifying_it_as_an_agent_launch()
     {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-read",
            "_meta": {
                "claudeCode": {
                    "toolName": "Read",
                    "parentToolUseId": "call-agent"
                }
            }
        });

        let event = normalize_session_update(10, Some("session-1".to_string()), &update);
        let transcript = event
            .raw
            .as_ref()
            .and_then(|raw| raw.pointer("/_meta/agentTranscript"))
            .expect("normalized transcript metadata");
        assert!(transcript.get("agentLaunch").is_none());
        assert_eq!(transcript["toolName"], "Read");
        assert_eq!(transcript["parentToolCallId"], "call-agent");
    }

    #[test]
    fn normalizes_claude_parent_tool_use_id_for_nested_events() {
        let update = json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "Inspecting"},
            "_meta": {
                "claudeCode": {
                    "parentToolUseId": "call-parent"
                }
            }
        });

        let event = normalize_session_update(11, Some("session-1".to_string()), &update);

        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/_meta/agentTranscript/parentToolCallId"))
                .and_then(Value::as_str),
            Some("call-parent")
        );
    }

    #[test]
    fn normalizes_nested_claude_agent_launch_with_both_relationship_fields() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-child",
            "_meta": {
                "claudeCode": {
                    "toolName": "Agent",
                    "subagent": true,
                    "parentToolUseId": "call-parent"
                }
            }
        });

        let event = normalize_session_update(12, Some("session-1".to_string()), &update);
        let transcript = event
            .raw
            .as_ref()
            .and_then(|raw| raw.pointer("/_meta/agentTranscript"))
            .expect("normalized transcript metadata");

        assert_eq!(transcript["agentLaunch"], true);
        assert_eq!(transcript["parentToolCallId"], "call-parent");
    }

    #[test]
    fn preserves_standard_agent_transcript_metadata_over_provider_extensions() {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-child",
            "_meta": {
                "agentTranscript": {
                    "agentLaunch": false,
                    "parentToolCallId": "standard-parent"
                },
                "claudeCode": {
                    "toolName": "Agent",
                    "subagent": true,
                    "parentToolUseId": "claude-parent"
                }
            }
        });

        let event = normalize_session_update(13, Some("session-1".to_string()), &update);
        let transcript = event
            .raw
            .as_ref()
            .and_then(|raw| raw.pointer("/_meta/agentTranscript"))
            .expect("normalized transcript metadata");

        assert!(transcript.get("agentLaunch").is_none());
        assert_eq!(transcript["parentToolCallId"], "standard-parent");
    }

    #[test]
    fn normalizes_nested_permission_tool_metadata_at_the_same_boundary() {
        let event = permission_request_event(
            14,
            "permission-1".to_string(),
            json!({
                "sessionId": "session-1",
                "toolCall": {
                    "toolCallId": "call-bash",
                    "_meta": {
                        "claudeCode": {
                            "toolName": "Bash",
                            "parentToolUseId": "call-agent"
                        }
                    }
                }
            }),
        );

        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/_meta/agentTranscript/parentToolCallId"))
                .and_then(Value::as_str),
            Some("call-agent")
        );
    }

    #[test]
    fn normalizes_top_level_claude_tool_name_without_marking_an_agent_launch() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-read",
            "_meta": {
                "claudeCode": {
                    "toolName": "Read"
                }
            }
        });

        let event = normalize_session_update(15, Some("session-1".to_string()), &update);
        let transcript = event
            .raw
            .as_ref()
            .and_then(|raw| raw.pointer("/_meta/agentTranscript"))
            .expect("normalized transcript metadata");
        assert_eq!(transcript["toolName"], "Read");
        assert!(transcript.get("agentLaunch").is_none());
        assert!(transcript.get("parentToolCallId").is_none());
    }

    // --- existing tests ---

    #[test]
    fn session_metadata_system_prompt_append_is_optional() {
        let metadata: AcpSessionMetadata = serde_json::from_value(json!({
            "adapterId": "npx",
            "adapterDisplayName": "Claude",
            "cwd": "C:/tmp/attempt",
            "status": "running",
            "restored": false,
            "stopReason": null,
            "capabilities": {},
            "createdAt": "1778771541Z",
            "updatedAt": "1778771542Z"
        }))
        .unwrap();

        assert!(metadata.system_prompt_append.is_none());
    }

    #[test]
    fn session_metadata_serializes_system_prompt_append() {
        let metadata: AcpSessionMetadata = serde_json::from_value(json!({
            "adapterId": "npx",
            "adapterDisplayName": "Claude",
            "cwd": "C:/tmp/attempt",
            "status": "running",
            "restored": false,
            "stopReason": null,
            "capabilities": {},
            "systemPromptAppend": "You are Gold Band.",
            "createdAt": "1778771541Z",
            "updatedAt": "1778771542Z"
        }))
        .unwrap();

        let value = serde_json::to_value(metadata).unwrap();
        assert_eq!(
            value
                .get("systemPromptAppend")
                .and_then(|value| value.as_str()),
            Some("You are Gold Band.")
        );
    }

    #[test]
    fn legacy_session_status_migrates_once_to_split_lifecycle_facets() {
        let dir = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("acp.snapshot.json")).unwrap();
        write_json(
            &path,
            &json!({
                "adapterId": "codex-acp",
                "adapterDisplayName": "Codex",
                "cwd": "C:/tmp/attempt",
                "status": "completed",
                "restored": true,
                "stopReason": "end_turn",
                "capabilities": {},
                "createdAt": "1785232749Z",
                "updatedAt": "1785233025Z"
            }),
        )
        .unwrap();

        let metadata = load_session_metadata(&path, Some("session-123".to_string())).unwrap();
        assert_eq!(metadata.session_id.as_deref(), Some("session-123"));
        assert_eq!(metadata.availability, AcpSessionAvailability::Established);
        assert_eq!(metadata.latest_turn_status, AcpLatestTurnStatus::Completed);

        let persisted: Value = read_json(&path).unwrap();
        assert!(persisted.get("status").is_none());
        assert_eq!(persisted["availability"], "established");
        assert_eq!(persisted["latestTurnStatus"], "completed");
    }

    #[test]
    fn session_metadata_serializes_cumulative_attempt_token_totals_separately() {
        let metadata: AcpSessionMetadata = serde_json::from_value(json!({
            "adapterId": "codex-acp",
            "adapterDisplayName": "Codex",
            "cwd": "C:/tmp/attempt",
            "status": "completed",
            "restored": true,
            "stopReason": "end_turn",
            "capabilities": {},
            "inputTokens": 7453,
            "outputTokens": 315,
            "cachedReadTokens": 16896,
            "totalTokens": 24664,
            "attemptInputTokens": 16510,
            "attemptOutputTokens": 330,
            "attemptCachedReadTokens": 24576,
            "attemptTotalTokens": 41416,
            "createdAt": "1785232749Z",
            "updatedAt": "1785233025Z"
        }))
        .unwrap();

        assert_eq!(metadata.input_tokens, Some(7453));
        assert_eq!(metadata.attempt_input_tokens, Some(16510));
        assert_eq!(metadata.attempt_total_tokens, Some(41416));

        let value = serde_json::to_value(metadata).unwrap();
        assert_eq!(
            value.get("attemptCachedReadTokens").and_then(Value::as_u64),
            Some(24576)
        );
    }

    #[test]
    fn permission_request_event_preserves_original_request_id_in_raw() {
        let event = permission_request_event(
            9,
            "0".to_string(),
            json!({
                "sessionId": "session-123",
                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }]
            }),
        );

        assert_eq!(event.id, "0");
        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.get("requestId"))
                .and_then(|value| value.as_str()),
            Some("0")
        );
    }

    #[test]
    fn permission_request_event_overrides_conflicting_params_identity() {
        let event = permission_request_event(
            9,
            "0".to_string(),
            json!({
                "requestId": "provider-display-id",
                "_goldBandPermissionItemId": "permission-provider-supplied",
                "sessionId": "session-123"
            }),
        );

        assert_eq!(event.id, "0");
        assert_eq!(event.raw.as_ref().unwrap()["requestId"], "0");
        assert_ne!(
            event.raw.as_ref().unwrap()["_goldBandPermissionItemId"],
            "permission-provider-supplied"
        );
    }

    #[test]
    fn permission_timeline_identity_survives_transport_request_id_reuse() {
        let params = |tool_call_id: &str| {
            json!({
                "sessionId": "session-123",
                "toolCall": { "toolCallId": tool_call_id },
                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }]
            })
        };
        let first = permission_request_event(10, "0".to_string(), params("call-first"));
        let second = permission_request_event(11, "0".to_string(), params("call-second"));
        let first_identity = permission_timeline_item_id(&first);

        assert_eq!(first_identity, permission_timeline_item_id(&first));
        assert_ne!(first_identity, permission_timeline_item_id(&second));
        assert!(first_identity.starts_with("permission-"));
        assert_eq!(
            first
                .raw
                .as_ref()
                .and_then(|raw| raw.get("requestId"))
                .and_then(Value::as_str),
            Some("0")
        );
        assert_eq!(
            second
                .raw
                .as_ref()
                .and_then(|raw| raw.get("requestId"))
                .and_then(Value::as_str),
            Some("0")
        );
    }

    #[test]
    fn permission_timeline_identity_uses_durable_sequence_without_tool_call() {
        let first = permission_request_event(10, "0".to_string(), json!({}));
        let second = permission_request_event(11, "0".to_string(), json!({}));

        assert_ne!(
            permission_timeline_item_id(&first),
            permission_timeline_item_id(&second)
        );
        assert_eq!(
            permission_timeline_item_id(&first),
            permission_timeline_item_id(&first)
        );
    }

    #[test]
    fn user_prompt_event_persists_prompt_id_metadata() {
        let event = user_prompt_event(
            7,
            "session-123".to_string(),
            "继续".to_string(),
            Some("prompt-123".to_string()),
            false,
            Vec::new(),
        );
        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.get("promptId"))
                .and_then(|value| value.as_str()),
            Some("prompt-123")
        );
    }

    #[test]
    fn user_prompt_event_persists_explicit_quotes_without_changing_display_content() {
        let event = user_prompt_event_with_quotes(
            7,
            "session-123".to_string(),
            "> 用户自己输入的正文".to_string(),
            Some("prompt-123".to_string()),
            false,
            Vec::new(),
            vec![
                UserPromptQuote {
                    id: "quote-1".to_string(),
                    text: "Agent 原文".to_string(),
                    source: crate::provider::UserPromptQuoteSource::AgentMessage {
                        message_key: "message-1".to_string(),
                    },
                },
                UserPromptQuote {
                    id: "quote-2".to_string(),
                    text: "@@ -1 +1 @@\n-a\n+b".to_string(),
                    source: crate::provider::UserPromptQuoteSource::Diff {
                        path: "src/lib.rs".to_string(),
                        origin: crate::provider::DiffQuoteOrigin::AgentTurn,
                        revision: None,
                        scope: crate::provider::DiffQuoteScope::File,
                    },
                },
            ],
        );

        assert_eq!(event.content.as_deref(), Some("> 用户自己输入的正文"));
        let raw = event.raw.as_ref().unwrap();
        assert_eq!(raw.pointer("/quotes/1/text"), Some(&Value::from("")));
        assert_eq!(
            raw.pointer("/quotes/1/source/path"),
            Some(&Value::from("src/lib.rs"))
        );
        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/quotes/0/text"))
                .and_then(Value::as_str),
            Some("Agent 原文")
        );
    }

    #[test]
    fn user_prompt_event_omits_prompt_id_when_absent() {
        let event = user_prompt_event(
            7,
            "session-123".to_string(),
            "继续".to_string(),
            None,
            false,
            Vec::new(),
        );
        assert_eq!(event.raw.as_ref().and_then(|raw| raw.get("promptId")), None);
    }

    #[test]
    fn hidden_user_prompt_event_redacts_content() {
        let event = user_prompt_event(
            7,
            "session-123".to_string(),
            "repair".to_string(),
            None,
            true,
            Vec::new(),
        );
        assert_eq!(event.content, None);
        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.get("hiddenFromChat"))
                .and_then(|value| value.as_bool()),
            Some(true)
        );
    }

    // ── read_session_tokens tests ──
    use std::io::Write as _;
    use tempfile::TempDir;

    fn test_timeline_event(id: &str, seq: u64, content: &str) -> AcpUiEvent {
        AcpUiEvent {
            id: id.to_string(),
            seq,
            timestamp: format!("{seq}Z"),
            kind: "textDelta".to_string(),
            session_id: Some("session-1".to_string()),
            content: Some(content.to_string()),
            title: None,
            tool_call_id: None,
            status: None,
            started_seq: Some(seq),
            ended_seq: Some(seq),
            started_at: Some(format!("{seq}Z")),
            ended_at: Some(format!("{seq}Z")),
            timing: None,
            raw: None,
        }
    }

    fn prompt_event_at(seq: u64, timestamp: u64) -> AcpUiEvent {
        let mut event = user_prompt_event(
            seq,
            "session-1".to_string(),
            "继续".to_string(),
            Some(format!("prompt-{seq}")),
            false,
            Vec::new(),
        );
        event.timestamp = format!("{timestamp}Z");
        event
    }

    fn session_update_event_at(seq: u64, session_update: &str, timestamp: u64) -> AcpUiEvent {
        let mut event = test_timeline_event(&format!("event-{seq}"), seq, "delta");
        event.timestamp = format!("{timestamp}Z");
        event.raw = Some(json!({ "sessionUpdate": session_update }));
        event
    }

    fn permission_event_at(seq: u64, request_id: &str, status: &str, timestamp: u64) -> AcpUiEvent {
        let mut event = permission_request_event(
            seq,
            request_id.to_string(),
            json!({ "requestId": request_id }),
        );
        event.timestamp = format!("{timestamp}Z");
        event.status = Some(status.to_string());
        event
    }

    fn elicitation_request_event_at(seq: u64, elicitation_id: &str, timestamp: u64) -> AcpUiEvent {
        let request = serde_json::from_value(json!({
            "mode": "form",
            "sessionId": "session-test",
            "message": "Choose",
            "requestedSchema": { "type": "object", "properties": {} }
        }))
        .unwrap();
        let mut event = elicitation_request_event(seq, elicitation_id.to_string(), &request);
        event.timestamp = format!("{timestamp}Z");
        event
    }

    fn elicitation_response_event_at(seq: u64, elicitation_id: &str, timestamp: u64) -> AcpUiEvent {
        let mut event = elicitation_response_event(
            seq,
            elicitation_id.to_string(),
            "accept".to_string(),
            Some(json!({})),
        );
        event.timestamp = format!("{timestamp}Z");
        event
    }

    #[test]
    fn elicitation_request_event_preserves_the_full_typed_request() {
        let request = serde_json::from_value(json!({
            "mode": "form",
            "sessionId": "session-1",
            "toolCallId": "tool-1",
            "message": "Context\n\nComplete question?",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "question_0": {
                        "type": "string",
                        "oneOf": [{
                            "const": "A",
                            "title": "A",
                            "description": "First choice",
                            "_meta": {
                                "_claude/askUserQuestionOption": {
                                    "preview": "preview"
                                }
                            }
                        }]
                    }
                }
            },
            "_meta": { "source": "claude-agent-acp" }
        }))
        .unwrap();

        let event = elicitation_request_event(7, "elicit-1".to_string(), &request);
        let raw = event.raw.unwrap();

        assert_eq!(event.session_id.as_deref(), Some("session-1"));
        assert_eq!(event.tool_call_id.as_deref(), Some("tool-1"));
        assert_eq!(
            event.content.as_deref(),
            Some("Context\n\nComplete question?")
        );
        assert_eq!(raw["mode"], "form");
        assert_eq!(raw["_meta"]["source"], "claude-agent-acp");
        assert_eq!(
            raw["requestedSchema"]["properties"]["question_0"]["oneOf"][0]["description"],
            "First choice"
        );
        assert_eq!(
            raw["requestedSchema"]["properties"]["question_0"]["oneOf"][0]["_meta"]["_claude/askUserQuestionOption"]
                ["preview"],
            "preview"
        );
    }

    #[test]
    fn acp_timing_patch_uses_last_activity_anchor() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 112));

        let patch = state.patch_at(112, "active").unwrap();

        assert_eq!(patch.session_elapsed_seconds, 12);
        assert_eq!(patch.revision, Some(2));
        assert_eq!(patch.observed_at.as_deref(), Some("112Z"));
        assert_eq!(patch.active_turn_started_at.as_deref(), Some("100Z"));
        assert_eq!(patch.active_turn_last_activity_at.as_deref(), Some("112Z"));
        assert!(!patch.paused);
    }

    fn background_update_event_at(seq: u64, session_update: &str, timestamp: u64) -> AcpUiEvent {
        let mut event = session_update_event_at(seq, session_update, timestamp);
        event.raw = Some(json!({
            "sessionUpdate": session_update,
            "_meta": { "goldBandBackground": true },
        }));
        event
    }

    fn background_tool_event_at(
        seq: u64,
        tool_call_id: &str,
        status: &str,
        timestamp: u64,
    ) -> AcpUiEvent {
        let mut event = background_update_event_at(seq, "tool_call_update", timestamp);
        event.kind = "toolCallUpdate".to_string();
        event.tool_call_id = Some(tool_call_id.to_string());
        event.status = Some(status.to_string());
        event
    }

    /// task-105 shape: a 13 s prompt, a trailing usage sample after end_turn,
    /// then a timer wake ten minutes later that works for 18 s.
    fn timer_wake_timing_state() -> AcpTimingState {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 113));
        state.observe_event(&background_update_event_at(3, "usage_update", 113));
        state.observe_event(&background_update_event_at(4, "agent_thought_chunk", 740));
        state.observe_event(&background_update_event_at(5, "agent_message_chunk", 750));
        state.observe_event(&background_update_event_at(6, "usage_update", 758));
        state
    }

    #[test]
    fn acp_timing_background_wake_counts_work_but_not_the_idle_gap() {
        let state = timer_wake_timing_state();

        assert_eq!(
            state
                .terminal_snapshot_at(Some(900))
                .unwrap()
                .session_elapsed_seconds,
            31
        );
        assert_eq!(
            state
                .snapshot_at(false, None)
                .unwrap()
                .session_elapsed_seconds,
            31
        );
        // Per-event patches are what the timeline index and live UI read.
        assert_eq!(
            state
                .patch_at(758, "active")
                .unwrap()
                .session_elapsed_seconds,
            31
        );
    }

    #[test]
    fn acp_timing_next_prompt_does_not_fold_the_background_idle_gap() {
        let mut state = timer_wake_timing_state();
        state.observe_event(&prompt_event_at(7, 2_000));
        state.observe_event(&session_update_event_at(8, "agent_message_chunk", 2_005));

        assert_eq!(
            state
                .snapshot_at(false, None)
                .unwrap()
                .session_elapsed_seconds,
            36
        );
    }

    #[test]
    fn acp_timing_background_running_tool_keeps_counting_through_silence() {
        let mut state = timer_wake_timing_state();
        state.observe_event(&background_tool_event_at(7, "tool-1", "in_progress", 760));
        state.observe_event(&background_tool_event_at(8, "tool-1", "completed", 820));

        assert_eq!(
            state
                .snapshot_at(false, None)
                .unwrap()
                .session_elapsed_seconds,
            13 + 80
        );
    }

    #[test]
    fn acp_timing_background_state_survives_snapshot_round_trip() {
        let state = timer_wake_timing_state();
        let mut restored = AcpTimingState::from_state_snapshot(state.state_snapshot());
        restored.observe_event(&background_update_event_at(7, "agent_message_chunk", 762));

        assert_eq!(
            restored
                .snapshot_at(false, None)
                .unwrap()
                .session_elapsed_seconds,
            35
        );
    }

    #[test]
    fn acp_timing_metadata_update_does_not_advance_elapsed() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 105));
        state.observe_event(&session_update_event_at(3, "current_mode_update", 500));

        let snapshot = state.snapshot_at(false, None).unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 5);
    }

    #[test]
    fn acp_timing_terminal_snapshot_counts_prompt_with_only_live_ticks() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 110));
        state.observe_event(&prompt_event_at(3, 139));

        let snapshot = state.terminal_snapshot_at(Some(148)).unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 19);
        assert_eq!(snapshot.revision, Some(3));
        assert_eq!(snapshot.observed_at.as_deref(), Some("148Z"));
        assert!(snapshot.paused);
        assert!(snapshot.active_turn_started_at.is_none());
        assert!(snapshot.active_turn_last_activity_at.is_none());
    }

    #[test]
    fn acp_timing_terminal_snapshot_accepts_synthetic_revision() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));

        let snapshot = state
            .terminal_snapshot_at_with_revision(Some(120), Some(99), Some("120Z".to_string()))
            .unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 20);
        assert_eq!(snapshot.revision, Some(99));
        assert_eq!(snapshot.observed_at.as_deref(), Some("120Z"));
    }

    #[test]
    fn acp_timing_terminal_snapshot_excludes_open_user_wait() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&permission_event_at(2, "permission-1", "pending", 105));

        let snapshot = state.terminal_snapshot_at(Some(150)).unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 5);
        assert_eq!(snapshot.revision, Some(2));
        assert_eq!(snapshot.observed_at.as_deref(), Some("150Z"));
        assert!(snapshot.paused);
        assert!(snapshot.user_wait_started_at.is_none());
        assert!(snapshot.wait_reason.is_none());
    }

    #[test]
    fn acp_timing_permission_wait_pauses_and_is_excluded() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 110));
        state.observe_event(&permission_event_at(3, "permission-1", "pending", 120));

        let waiting = state.patch_at(120, "permission-wait").unwrap();
        assert_eq!(waiting.session_elapsed_seconds, 20);
        assert!(waiting.paused);
        assert_eq!(waiting.wait_reason.as_deref(), Some("permission"));

        state.observe_event(&permission_event_at(4, "permission-1", "selected", 170));
        state.observe_event(&session_update_event_at(5, "agent_message_chunk", 180));
        let snapshot = state.snapshot_at(false, None).unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 30);
    }

    #[test]
    fn acp_timing_reconstructs_compacted_permission_wait() {
        let mut selected = permission_event_at(3, "permission-1", "selected", 170);
        selected.started_at = Some("120Z".to_string());
        selected.ended_at = Some("170Z".to_string());

        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 110));
        state.observe_event(&selected);
        state.observe_event(&session_update_event_at(4, "agent_message_chunk", 180));

        let snapshot = state.snapshot_at(false, None).unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 30);
    }

    #[test]
    fn acp_timing_elicitation_wait_pauses_and_is_excluded() {
        let mut state = AcpTimingState::default();
        state.observe_event(&prompt_event_at(1, 100));
        state.observe_event(&session_update_event_at(2, "agent_message_chunk", 110));
        state.observe_event(&elicitation_request_event_at(3, "elicit-1", 120));

        let waiting = state.patch_at(150, "tick").unwrap();
        assert_eq!(waiting.session_elapsed_seconds, 20);
        assert!(waiting.paused);
        assert_eq!(waiting.wait_reason.as_deref(), Some("elicitation"));

        state.observe_event(&elicitation_response_event_at(4, "elicit-1", 170));
        state.observe_event(&session_update_event_at(5, "agent_message_chunk", 180));
        let snapshot = state.snapshot_at(false, None).unwrap();

        assert_eq!(snapshot.session_elapsed_seconds, 30);
    }

    #[test]
    fn load_timeline_items_merges_snapshot_and_patch() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        write_timeline_items(
            &path,
            &[
                test_timeline_event("message-1", 10, "old"),
                test_timeline_event("message-2", 20, "keep"),
            ],
        )
        .unwrap();
        let mut updated = test_timeline_event("message-1", 30, "new");
        updated.started_seq = Some(10);
        updated.started_at = Some("10Z".to_string());
        append_timeline_patch(&path, "message-1", 1, &updated).unwrap();

        let items = load_timeline_items(&path).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "message-1");
        assert_eq!(items[0].content.as_deref(), Some("new"));
        assert_eq!(items[1].id, "message-2");
        assert_eq!(items[1].content.as_deref(), Some("keep"));
    }

    #[test]
    fn attempt_stop_settles_latest_processing_retry_prompt() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut prompt = user_prompt_event(
            7,
            "session-1".to_string(),
            "hi".to_string(),
            Some("prompt-1".to_string()),
            false,
            Vec::new(),
        );
        prompt.status = Some("processing".to_string());
        prompt.started_seq = Some(7);
        prompt.ended_seq = Some(12);
        prompt.started_at = Some("100Z".to_string());
        prompt.ended_at = Some("120Z".to_string());
        prompt.raw.as_mut().unwrap()["retry"] = json!({
            "attempt": 2,
            "maxAttempts": 3,
        });
        append_timeline_patch(&path, prompt.id.clone(), 12, &prompt).unwrap();

        assert!(cancel_latest_processing_prompt_retry(&path, "130Z".to_string()).unwrap());

        let items = load_timeline_items(&path).unwrap();
        let settled = items
            .iter()
            .find(|event| event.id == prompt.id)
            .expect("settled prompt");
        assert_eq!(settled.status.as_deref(), Some("cancelled"));
        assert_eq!(settled.started_seq, Some(7));
        assert_eq!(settled.ended_seq, Some(13));
        assert_eq!(settled.ended_at.as_deref(), Some("130Z"));
        assert_eq!(settled.raw.as_ref().unwrap()["retry"]["attempt"], 2);
        assert_eq!(settled.raw.as_ref().unwrap()["retry"]["maxAttempts"], 3);
        assert_eq!(settled.raw.as_ref().unwrap()["cancelled"], true);
        assert_eq!(latest_timeline_source_seq(&path), 13);

        assert!(!cancel_latest_processing_prompt_retry(&path, "140Z".to_string()).unwrap());
        assert_eq!(latest_timeline_source_seq(&path), 13);
    }

    #[test]
    fn attempt_stop_does_not_rewrite_non_retry_or_terminal_prompts() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut processing = user_prompt_event(
            3,
            "session-1".to_string(),
            "plain".to_string(),
            Some("prompt-plain".to_string()),
            false,
            Vec::new(),
        );
        processing.status = Some("processing".to_string());
        processing.ended_seq = Some(4);
        let mut completed_retry = user_prompt_event(
            5,
            "session-1".to_string(),
            "done".to_string(),
            Some("prompt-done".to_string()),
            false,
            Vec::new(),
        );
        completed_retry.ended_seq = Some(8);
        completed_retry.raw.as_mut().unwrap()["retry"] = json!({
            "attempt": 1,
            "maxAttempts": 3,
        });
        write_timeline_items(&path, &[processing.clone(), completed_retry.clone()]).unwrap();

        assert!(!cancel_latest_processing_prompt_retry(&path, "20Z".to_string()).unwrap());

        let items = load_timeline_items(&path).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, processing.id);
        assert_eq!(items[0].status, processing.status);
        assert_eq!(items[0].ended_seq, processing.ended_seq);
        assert_eq!(items[0].raw, processing.raw);
        assert_eq!(items[1].id, completed_retry.id);
        assert_eq!(items[1].status, completed_retry.status);
        assert_eq!(items[1].ended_seq, completed_retry.ended_seq);
        assert_eq!(items[1].raw, completed_retry.raw);
        assert_eq!(latest_timeline_source_seq(&path), 8);
    }

    #[test]
    fn load_timeline_items_keeps_original_position_for_replayed_message() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut original = test_timeline_event("assistant-message-1", 10, "hello");
        original.started_seq = Some(10);
        original.ended_seq = Some(12);
        original.started_at = Some("10Z".to_string());
        original.ended_at = Some("12Z".to_string());
        original.raw = Some(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "1"
        }));
        append_timeline_patch(&path, original.id.clone(), 12, &original).unwrap();

        let mut replayed = original.clone();
        replayed.seq = 80;
        replayed.timestamp = "80Z".to_string();
        replayed.started_seq = Some(80);
        replayed.ended_seq = Some(80);
        replayed.started_at = Some("80Z".to_string());
        replayed.ended_at = Some("80Z".to_string());
        append_timeline_patch(&path, replayed.id.clone(), 80, &replayed).unwrap();

        let items = load_timeline_items(&path).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].seq, 10);
        assert_eq!(items[0].started_seq, Some(10));
        assert_eq!(items[0].ended_seq, Some(12));
        assert_eq!(items[0].timestamp, "10Z");
        assert_eq!(latest_timeline_source_seq(&path), 12);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
    }

    #[test]
    fn placement_only_history_patch_keeps_original_audit_position() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut original = test_timeline_event("provider-user-external", 10, "external");
        original.kind = "userTextDelta".to_string();
        original.raw = Some(json!({
            "source": "providerHistory",
            "historyProvider": "claude-acp",
            "historyTurnIndex": 2,
            "historyItemIndex": 1,
            "providerHistoryItemId": "provider-user-external",
            "sessionUpdate": "user_message_chunk"
        }));
        append_timeline_patch(&path, original.id.clone(), 10, &original).unwrap();

        let mut placed = original.clone();
        placed.seq = 80;
        placed.timestamp = "80Z".to_string();
        placed.started_seq = Some(80);
        placed.ended_seq = Some(80);
        placed.started_at = Some("80Z".to_string());
        placed.ended_at = Some("80Z".to_string());
        placed.raw.as_mut().unwrap()["historyPlacement"] = json!({
            "version": 1,
            "afterPromptId": "prompt-1",
            "beforePromptId": "prompt-2",
            "gapTurnIndex": 1
        });
        append_timeline_patch(&path, placed.id.clone(), 80, &placed).unwrap();

        let items = load_timeline_items(&path).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].seq, 10);
        assert_eq!(items[0].started_seq, Some(10));
        assert_eq!(items[0].ended_seq, Some(10));
        assert_eq!(items[0].timestamp, "10Z");
        assert_eq!(
            items[0].raw.as_ref().unwrap()["historyPlacement"]["beforePromptId"],
            json!("prompt-2")
        );
        assert_eq!(latest_timeline_source_seq(&path), 80);
    }

    #[test]
    fn load_timeline_items_hides_unclassified_echoes_and_keeps_external_history() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let local = test_timeline_event("gold-band-user-prompt-1", 1, "hello");
        let mut echoed = test_timeline_event("acp-event-2", 2, "hello");
        echoed.kind = "userTextDelta".to_string();
        echoed.raw = Some(serde_json::json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": "echo-1"
        }));
        let mut interrupted = test_timeline_event(
            "acp-event-3",
            3,
            "[Request interrupted by user for tool use]",
        );
        interrupted.kind = "userTextDelta".to_string();
        interrupted.raw = Some(serde_json::json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": "interrupt-1"
        }));
        let mut external = test_timeline_event("provider-user-external", 4, "external message");
        external.kind = "userTextDelta".to_string();
        external.raw = Some(serde_json::json!({
            "source": "providerHistory",
            "historyOrigin": "external",
            "sessionUpdate": "user_message_chunk",
            "messageId": "external-1"
        }));
        write_timeline_items(
            &path,
            &[local.clone(), echoed, interrupted, external.clone()],
        )
        .unwrap();

        let items = load_timeline_items(&path).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, local.id);
        assert_eq!(items[1].id, external.id);
    }

    #[test]
    fn load_timeline_items_repairs_reclassified_local_provider_turn() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut first_hi = test_timeline_event("gold-band-user-prompt-1", 1, "hi");
        first_hi.kind = "userTextDelta".to_string();
        first_hi.raw = Some(json!({ "source": "goldBandPrompt", "promptId": "prompt-1" }));
        let mut second_hi = test_timeline_event("gold-band-user-prompt-2", 2, "hi");
        second_hi.kind = "userTextDelta".to_string();
        second_hi.raw = Some(json!({ "source": "goldBandPrompt", "promptId": "prompt-2" }));
        let mut ask_prompt = test_timeline_event(
            "gold-band-user-prompt-3",
            3,
            "用askUserQuestion工具随便问几个问题给我",
        );
        ask_prompt.kind = "userTextDelta".to_string();
        ask_prompt.raw = Some(json!({ "source": "goldBandPrompt", "promptId": "prompt-3" }));
        let mut original_tool = test_timeline_event("tool-call-ask", 4, "");
        original_tool.kind = "toolCall".to_string();
        original_tool.title = Some("Asking for your input".to_string());
        original_tool.tool_call_id = Some("ask".to_string());
        original_tool.status = Some("completed".to_string());
        original_tool.raw = Some(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "ask",
            "rawInput": { "questions": [{ "question": "Question" }] }
        }));
        write_timeline_items(
            &path,
            &[first_hi, second_hi, ask_prompt, original_tool.clone()],
        )
        .unwrap();

        let mut external = test_timeline_event("provider-user-external", 10, "这是我追加的信息");
        external.kind = "userTextDelta".to_string();
        external.raw = Some(json!({
            "source": "providerHistory",
            "historyProvider": "claude-acp",
            "historyTurnIndex": 2,
            "sessionUpdate": "user_message_chunk"
        }));
        append_timeline_patch(&path, external.id.clone(), 10, &external).unwrap();

        let mut stale_ask = test_timeline_event(
            "provider-user-ask",
            11,
            "用askUserQuestion工具随便问几个问题给我",
        );
        stale_ask.kind = "userTextDelta".to_string();
        stale_ask.raw = Some(json!({
            "source": "providerHistory",
            "historyProvider": "claude-acp",
            "historyTurnIndex": 3,
            "sessionUpdate": "user_message_chunk"
        }));
        append_timeline_patch(&path, stale_ask.id.clone(), 11, &stale_ask).unwrap();

        let mut replayed_tool = original_tool.clone();
        replayed_tool.seq = 12;
        replayed_tool.started_seq = Some(12);
        replayed_tool.ended_seq = Some(12);
        replayed_tool.raw = Some(json!({
            "source": "providerHistory",
            "historyProvider": "claude-acp",
            "historyTurnIndex": 3,
            "sessionUpdate": "tool_call_update",
            "toolCallId": "ask",
            "rawOutput": "answered"
        }));
        append_timeline_patch(&path, replayed_tool.id.clone(), 12, &replayed_tool).unwrap();

        let mut stale_answer = test_timeline_event("provider-answer-ask", 13, "answered");
        stale_answer.raw = Some(json!({
            "source": "providerHistory",
            "historyProvider": "claude-acp",
            "historyTurnIndex": 3,
            "sessionUpdate": "agent_message_chunk"
        }));
        append_timeline_patch(&path, stale_answer.id.clone(), 13, &stale_answer).unwrap();

        let items = load_timeline_items(&path).unwrap();
        assert!(items.iter().any(|item| item.id == external.id));
        assert!(!items.iter().any(|item| item.id == stale_ask.id));
        assert!(!items.iter().any(|item| item.id == stale_answer.id));
        let tool = items
            .iter()
            .find(|item| item.id == original_tool.id)
            .unwrap();
        assert_eq!(tool.raw, original_tool.raw);
        assert_eq!(tool.seq, original_tool.seq);
    }

    #[test]
    fn structured_external_history_is_not_removed_when_text_matches_local_prompt() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut local = test_timeline_event("gold-band-user-prompt-1", 1, "same text");
        local.kind = "userTextDelta".to_string();
        local.raw = Some(json!({ "source": "goldBandPrompt", "promptId": "prompt-1" }));
        let mut external = test_timeline_event("provider-user-external", 2, "same text");
        external.kind = "userTextDelta".to_string();
        external.raw = Some(json!({
            "source": "providerHistory",
            "historyProvider": "claude-acp",
            "historyTurnIndex": 1,
            "historyItemIndex": 1,
            "historyPlacement": {
                "version": 1,
                "afterPromptId": "prompt-1",
                "beforePromptId": null,
                "gapTurnIndex": 1
            }
        }));
        write_timeline_items(&path, &[local, external.clone()]).unwrap();

        let items = load_timeline_items(&path).unwrap();
        assert!(items.iter().any(|item| item.id == external.id));
    }

    #[test]
    fn annotates_latest_runtime_control_text_delta() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        write_timeline_items(
            &path,
            &[
                test_timeline_event("message-1", 10, "earlier {\"old\":true}"),
                test_timeline_event("message-2", 20, "你好\n```json\n{\"a\":\"b\"}\n```"),
            ],
        )
        .unwrap();

        assert!(
            annotate_runtime_control_output(
                &path,
                "message-2",
                "dynamic-node-completion",
                "dynamic-node-completion",
                &crate::artifacts::json_artifact_display_span("你好\n```json\n{\"a\":\"b\"}\n```",)
                    .unwrap(),
            )
            .unwrap()
        );

        let items = load_timeline_items(&path).unwrap();
        assert!(
            items[0]
                .raw
                .as_ref()
                .and_then(|raw| raw.get("runtimeControlOutputDisplay"))
                .is_none()
        );
        let raw = items[1].raw.as_ref().unwrap();
        let display = raw.get("runtimeControlOutputDisplay").unwrap();
        assert_eq!(
            display.get("artifactName").and_then(Value::as_str),
            Some("dynamic-node-completion")
        );
        assert_eq!(
            display.get("kind").and_then(Value::as_str),
            Some("dynamic-node-completion")
        );
        assert_eq!(
            display.get("jsonText").and_then(Value::as_str),
            Some("{\"a\":\"b\"}")
        );
        assert_eq!(display.get("fenced").and_then(Value::as_bool), Some(true));
        let start = display.get("start").and_then(Value::as_u64).unwrap() as usize;
        let end = display.get("end").and_then(Value::as_u64).unwrap() as usize;
        let content = items[1].content.as_ref().unwrap();
        let display_text = content
            .encode_utf16()
            .skip(start)
            .take(end - start)
            .collect::<Vec<_>>();
        assert_eq!(
            String::from_utf16(&display_text).unwrap(),
            "```json\n{\"a\":\"b\"}\n```"
        );
    }

    #[test]
    fn annotates_invalid_runtime_control_text_delta() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        write_timeline_items(
            &path,
            &[test_timeline_event(
                "message-1",
                10,
                "修复前\n```json\n{\"a\":\"unterminated}\n```",
            )],
        )
        .unwrap();

        assert!(
            annotate_runtime_control_output(
                &path,
                "message-1",
                "accept-result",
                "workflow-output",
                &crate::artifacts::json_artifact_display_span(
                    "修复前\n```json\n{\"a\":\"unterminated}\n```",
                )
                .unwrap(),
            )
            .unwrap()
        );

        let items = load_timeline_items(&path).unwrap();
        let display = items[0]
            .raw
            .as_ref()
            .and_then(|raw| raw.get("runtimeControlOutputDisplay"))
            .unwrap();
        assert_eq!(
            display.get("kind").and_then(Value::as_str),
            Some("workflow-output")
        );
        assert_eq!(
            display.get("parseStatus").and_then(Value::as_str),
            Some("invalid")
        );
        assert_eq!(
            display.get("jsonText").and_then(Value::as_str),
            Some("{\"a\":\"unterminated}")
        );
        assert_eq!(display.get("fenced").and_then(Value::as_bool), Some(true));
    }

    #[test]
    fn timeline_overwrite_and_patch_are_same_path_serialized() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.timeline.jsonl");
        let mut handles = Vec::new();

        for thread_index in 0..8_u64 {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for write_index in 0..16_u64 {
                    let base = test_timeline_event(
                        &format!("message-{thread_index}-{write_index}"),
                        thread_index * 100 + write_index,
                        "base",
                    );
                    write_timeline_items(&path, &[base]).unwrap();
                    let patch = test_timeline_event(
                        &format!("message-{thread_index}-{write_index}"),
                        thread_index * 100 + write_index + 1,
                        "patch",
                    );
                    append_timeline_patch(
                        &path,
                        format!("message-{thread_index}-{write_index}"),
                        write_index,
                        &patch,
                    )
                    .unwrap();
                }
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        let contents = std::fs::read_to_string(path.as_std_path()).unwrap();
        for line in contents.lines() {
            serde_json::from_str::<serde_json::Value>(line).unwrap();
        }
        load_timeline_items(&path).unwrap();
    }

    #[test]
    fn raw_append_and_roll_are_same_path_serialized() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        append_raw_frame(
            &path,
            "in",
            json!({"method": "initialize", "payload": "pinned"}),
            u64::MAX,
            u64::MAX,
        )
        .unwrap();
        let mut handles = Vec::new();
        for thread_index in 0..8_u64 {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for write_index in 0..24_u64 {
                    append_raw_frame(
                        &path,
                        "out",
                        json!({
                            "method": "session/update",
                            "thread": thread_index,
                            "write": write_index,
                            "payload": "x".repeat(2048),
                        }),
                        64 * 1024,
                        48 * 1024,
                    )
                    .unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let contents = std::fs::read_to_string(path.as_std_path()).unwrap();
        for line in contents.lines() {
            serde_json::from_str::<serde_json::Value>(line).unwrap();
        }
        assert!(contents.contains("initialize"));
    }

    #[test]
    fn tokens_from_snapshot() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "inputTokens":1000,"outputTokens":500,"cachedReadTokens":200,"totalTokens":1700
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let (i, o, c, t) = super::read_session_tokens(&session_path);
        assert_eq!(i, 1000);
        assert_eq!(o, 500);
        assert_eq!(c, 200);
        assert_eq!(t, 1700);
    }

    #[test]
    fn tokens_no_files_returns_zero() {
        let dir = TempDir::new().unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let (i, o, c, t) = super::read_session_tokens(&session_path);
        assert_eq!((i, o, c, t), (0, 0, 0, 0));
    }

    #[test]
    fn tokens_from_timeline_usage_update_camelcase() {
        let dir = TempDir::new().unwrap();
        let mut f = std::fs::File::create(dir.path().join("acp.timeline.jsonl")).unwrap();
        writeln!(f, r#"{{"item":{{"kind":"usageUpdate","inputTokens":99,"outputTokens":33,"totalTokens":132}}}}"#).unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let (i, o, _c, t) = super::read_session_tokens(&session_path);
        assert_eq!(i, 99);
        assert_eq!(o, 33);
        assert_eq!(t, 132);
    }

    #[test]
    fn tokens_timeline_takes_max_across_events() {
        let dir = TempDir::new().unwrap();
        let mut f = std::fs::File::create(dir.path().join("acp.timeline.jsonl")).unwrap();
        writeln!(f, r#"{{"item":{{"kind":"usageUpdate","inputTokens":100,"outputTokens":10,"totalTokens":110}}}}"#).unwrap();
        writeln!(f, r#"{{"item":{{"kind":"usageUpdate","inputTokens":500,"outputTokens":20,"totalTokens":520}}}}"#).unwrap();
        writeln!(f, r#"{{"item":{{"kind":"usageUpdate","inputTokens":300,"outputTokens":5,"totalTokens":305}}}}"#).unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let (i, o, _c, t) = super::read_session_tokens(&session_path);
        assert_eq!(i, 500);
        assert_eq!(o, 20);
        assert_eq!(t, 520);
    }

    #[test]
    fn tokens_ignores_non_usage_events() {
        let dir = TempDir::new().unwrap();
        let mut f = std::fs::File::create(dir.path().join("acp.timeline.jsonl")).unwrap();
        writeln!(
            f,
            r#"{{"item":{{"kind":"userTextDelta","content":"hello"}}}}"#
        )
        .unwrap();
        writeln!(f, r#"{{"item":{{"kind":"availableCommands"}}}}"#).unwrap();
        writeln!(f, r#"{{"item":{{"kind":"usageUpdate","inputTokens":77,"outputTokens":7,"totalTokens":84}}}}"#).unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let (i, o, _c, t) = super::read_session_tokens(&session_path);
        assert_eq!(i, 77);
        assert_eq!(o, 7);
        assert_eq!(t, 84);
    }

    #[test]
    fn metrics_reads_session_elapsed_seconds_from_snapshot() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "inputTokens":1000,"outputTokens":500,"cachedReadTokens":200,"totalTokens":1700,
            "timing":{"sessionElapsedSeconds":842,"paused":false}
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let m = super::read_session_metrics(&session_path);
        assert_eq!(m.input_tokens, 1000);
        assert_eq!(m.output_tokens, 500);
        assert_eq!(m.cache_read_tokens, 200);
        assert_eq!(m.total_tokens, 1700);
        assert_eq!(m.session_elapsed_seconds, 842);
    }

    #[test]
    fn attempt_metrics_use_attempt_totals_and_preserve_unknowns() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "inputTokens":100,"totalTokens":100,
            "attemptInputTokens":260,"attemptTotalTokens":300,
            "timing":{"sessionElapsedSeconds":12,"paused":false}
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let metrics = super::read_attempt_metrics(&session_path);
        assert_eq!(metrics.input_tokens, Some(260));
        assert_eq!(metrics.output_tokens, None);
        assert_eq!(metrics.cache_read_tokens, None);
        assert_eq!(metrics.total_tokens, Some(300));
        assert_eq!(metrics.elapsed_ms, Some(12_000));

        let missing_dir = TempDir::new().unwrap();
        let missing = super::read_attempt_metrics(
            &camino::Utf8Path::from_path(missing_dir.path())
                .unwrap()
                .join("acp.session.json"),
        );
        assert_eq!(missing.output_tokens, None);
    }

    #[test]
    fn read_attempt_session_model_falls_back_to_config_current_value() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "configOptions":[{"id":"model","currentValue":"config-model"}],
            "models":{"currentModelId":"models-model"}
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        assert_eq!(
            super::read_attempt_session_model(&session_path).as_deref(),
            Some("config-model")
        );

        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "modelOverride":"override-model",
            "configOptions":[{"id":"model","currentValue":"config-model"}]
        }"#,
        )
        .unwrap();
        assert_eq!(
            super::read_attempt_session_model(&session_path).as_deref(),
            Some("override-model")
        );
    }

    #[test]
    fn read_attempt_session_model_uses_grouped_selector_category_and_leaf_name() {
        let dir = TempDir::new().unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let picker: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/acp-grouped-models.json"))
                .unwrap();
        let metadata = serde_json::json!({
            "adapterId":"t", "adapterDisplayName":"T", "cwd":".", "status":"ok",
            "restored":false, "capabilities":{}, "createdAt":"", "updatedAt":"",
            "configOptions":[picker],
        });
        std::fs::write(&session_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert_eq!(
            super::read_attempt_session_model(&session_path).as_deref(),
            Some(r#"["official","shared"]"#)
        );
        assert_eq!(
            super::read_attempt_session_model_name(&session_path).as_deref(),
            Some("Shared")
        );
    }

    #[test]
    fn read_attempt_session_model_name_resolves_config_option_display_name() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "modelOverride":"opus",
            "configOptions":[
                {
                    "id":"model",
                    "currentValue":"opus",
                    "options":[
                        {"value":"default","name":"Default (recommended)","description":"Use the default model (currently glm-5.1[1m])"},
                        {"value":"opus","name":"glm-5.2"}
                    ]
                }
            ]
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        assert_eq!(
            super::read_attempt_session_model(&session_path).as_deref(),
            Some("opus")
        );
        assert_eq!(
            super::read_attempt_session_model_name(&session_path).as_deref(),
            Some("glm-5.2")
        );
    }

    #[test]
    fn read_attempt_session_model_name_parses_default_from_description() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "configOptions":[
                {
                    "id":"model",
                    "currentValue":"default",
                    "options":[
                        {"value":"default","name":"Default (recommended)","description":"Use the default model (currently deepseek-v4-pro[1m])"}
                    ]
                }
            ]
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        assert_eq!(
            super::read_attempt_session_model_name(&session_path).as_deref(),
            Some("deepseek-v4-pro")
        );
    }

    #[test]
    fn metrics_returns_zero_for_elapsed_when_no_timing() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("acp.snapshot.json"),
            r#"{
            "adapterId":"t","adapterDisplayName":"T","cwd":".","status":"ok",
            "restored":false,"capabilities":{},"createdAt":"","updatedAt":"",
            "inputTokens":100,"outputTokens":50,"cachedReadTokens":0,"totalTokens":150
        }"#,
        )
        .unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let m = super::read_session_metrics(&session_path);
        assert_eq!(m.session_elapsed_seconds, 0);
    }

    #[test]
    fn metrics_no_files_returns_zeros() {
        let dir = TempDir::new().unwrap();
        let session_path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.session.json");
        let m = super::read_session_metrics(&session_path);
        assert_eq!(m.input_tokens, 0);
        assert_eq!(m.output_tokens, 0);
        assert_eq!(m.cache_read_tokens, 0);
        assert_eq!(m.total_tokens, 0);
        assert_eq!(m.session_elapsed_seconds, 0);
    }

    #[test]
    fn roll_raw_log_trims_by_line_bytes_with_unicode_without_trailing_newline() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        let pinned = r#"{"method":"initialize","content":"固定握手"}"#;
        let update_one = r#"{"method":"session/update","content":"本次任务包含中文内容一"}"#;
        let update_two = r#"{"method":"session/update","content":"本次任务包含中文内容二"}"#;
        std::fs::write(
            path.as_std_path(),
            format!("{pinned}\n{update_one}\n{update_two}"),
        )
        .unwrap();

        let content = std::fs::read(&path).unwrap();
        super::roll_raw_log(
            &path,
            &content,
            pinned.len() + 1,
            (pinned.len() + 1 + update_two.len()) as u64,
        )
        .unwrap();

        let rolled = std::fs::read_to_string(path.as_std_path()).unwrap();
        assert!(rolled.contains(pinned));
        assert!(rolled.contains(update_two));
        assert!(!rolled.contains(update_one));
    }

    #[test]
    fn raw_roll_keeps_nested_method_text_in_the_handshake() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        let handshake = json!({"method":"initialize","example":{"method":"session/update"}});
        append_raw_frame(&path, "in", handshake, 4096, 2048).unwrap();
        let first = std::fs::read(&path).unwrap();
        let outcome = super::append_raw_frame_observed(
            &path,
            "in",
            json!({"method":"session/update"}),
            32,
            16,
        )
        .unwrap();
        assert!(outcome.roll.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), first);
    }

    #[test]
    fn raw_roll_rechecks_only_changed_evidence_or_first_update() {
        let dir = TempDir::new().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let path = root.join("acp.raw.jsonl");
        let frame = json!({"method":"initialize","text":"x".repeat(256)});
        let push = || append_raw_frame(&path, "in", frame.clone(), 512, 384);
        push().unwrap();
        push().unwrap();
        let before = super::RAW_ROLL_BYTES.get();
        for _ in 0..10 {
            push().unwrap();
        }
        assert_eq!(
            super::RAW_ROLL_BYTES.get(),
            before,
            "reparsed an untrimmable prefix"
        );
        let pinned = std::fs::read(&path).unwrap();
        let result = super::append_raw_frame_observed(
            &path,
            "in",
            json!({"method":"session/update"}),
            512,
            384,
        )
        .unwrap();
        assert!(result.roll.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), pinned);
        let mut corrupt = pinned.clone();
        corrupt[1] = 0;
        crate::storage::atomic_write_file(path.as_std_path(), |file| {
            std::io::Write::write_all(file, &corrupt)
        })
        .unwrap();
        assert!(push().is_err());
        let checked = super::RAW_ROLL_BYTES.get();
        assert!(push().is_err());
        assert!(append_raw_frame(&path, "in", frame.clone(), 64 << 20, 48 << 20).is_err());
        assert_eq!(
            super::RAW_ROLL_BYTES.get(),
            checked,
            "reparsed known damage"
        );
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);
        std::fs::write(&path, pinned).unwrap();
        push().unwrap();
    }

    #[test]
    fn raw_roll_does_not_rewrite_the_same_oversized_handshake_on_every_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        let update = || append_raw_frame(&path, "in", json!({"method":"session/update"}), 512, 384);
        append_raw_frame(
            &path,
            "in",
            json!({"method":"initialize","text":"x".repeat(1024)}),
            512,
            384,
        )
        .unwrap();
        let pinned = std::fs::read(&path).unwrap();
        update().unwrap();
        let original = std::fs::File::open(&path).unwrap();
        let identity = super::ownership::regular_file_id(&original).unwrap();
        let checks = super::RAW_ROLL_SCANS.get();
        for _ in 0..20 {
            update().unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), pinned);
        assert_eq!(super::RAW_ROLL_SCANS.get(), checks);
        assert_eq!(
            super::ownership::regular_file_id(&std::fs::File::open(&path).unwrap()).unwrap(),
            identity
        );
        // A batch that adds more handshake data before the first update must still persist it.
        let batch = [json!({"method":"ping"}), json!({"method":"session/update"})];
        super::append_raw_frames_observed(&path, "in", &batch, 512, 384).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("ping"));
    }

    #[test]
    fn raw_roll_rejects_unbounded_handshakes_without_destroying_existing_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");
        let row = format!(
            "{}\n",
            serde_json::json!({"timestamp":"1","direction":"in","frame":{"method":"initialize","text":"x".repeat(4096)}})
        );
        let bytes = row.as_bytes().repeat((32 << 20) / row.len());
        std::fs::write(&path, &bytes).unwrap();
        let next = serde_json::json!({"method":"initialize","params":"x".repeat(row.len())});
        assert!(append_raw_frame(&path, "in", next.clone(), 5 << 20, 64 << 20).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        for _ in 0..2 {
            let error = append_raw_frame(&path, "in", next.clone(), 5 << 20, 4 << 20).unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::FileTooLarge
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        // A real update is still trimmable, and raising the configured budget is allowed.
        append_raw_frame(
            &path,
            "in",
            serde_json::json!({"method":"session/update"}),
            5 << 20,
            4 << 20,
        )
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        append_raw_frame(&path, "in", next, 40 << 20, 39 << 20).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 32 << 20);

        // Lowering the budget can leave an already oversized pure handshake.
        // The first rejected update establishes the proof for subsequent ones.
        let oversized = std::fs::read(&path).unwrap();
        let update = || {
            let error = append_raw_frame(
                &path,
                "in",
                json!({"method":"session/update"}),
                5 << 20,
                4 << 20,
            )
            .unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::FileTooLarge
            );
        };
        update();
        let checks = super::RAW_ROLL_SCANS.get();
        for _ in 0..3 {
            update();
        }
        assert_eq!(super::RAW_ROLL_SCANS.get(), checks);
        assert_eq!(std::fs::read(&path).unwrap(), oversized);

        // A previously accepted update changes the file from a pure handshake
        // to a mixed log. Rejecting a smaller budget must remain bounded too.
        let send = || {
            append_raw_frame(
                &path,
                "in",
                json!({"method":"session/update"}),
                40 << 20,
                4 << 20,
            )
            .unwrap();
        };
        send();
        let mixed = std::fs::read(&path).unwrap();
        assert!(mixed.len() > oversized.len());
        update();
        let checks = super::RAW_ROLL_SCANS.get();
        for _ in 0..3 {
            update();
        }
        assert_eq!(super::RAW_ROLL_SCANS.get(), checks);
        assert_eq!(std::fs::read(&path).unwrap(), mixed);
        send();
        assert!(std::fs::metadata(&path).unwrap().len() > mixed.len() as u64);
    }

    #[test]
    #[ignore = "release measurement of oversized Raw journals"]
    fn raw_roll_oversize_benchmark() {
        for mib in [6u64, 12, 24] {
            for damaged in [false, true] {
                let dir = TempDir::new().unwrap();
                let path = camino::Utf8Path::from_path(dir.path())
                    .unwrap()
                    .join("acp.raw.jsonl");
                let row = format!(
                    "{}\n",
                    json!({"timestamp":"1","direction":"in","frame":{"method":"initialize","text":"x".repeat(4096)}})
                );
                let mut bytes = row.as_bytes().repeat((mib as usize) * 256);
                if damaged {
                    bytes[row.len() * 128 + 1] = 0;
                }
                std::fs::write(&path, &bytes).unwrap();
                let mut samples = vec![];
                for i in 0..22 {
                    if i == 2 {
                        super::RAW_ROLL_BYTES.set(0);
                        super::RAW_ROLL_SCANS.set(0);
                    }
                    let start = std::time::Instant::now();
                    let result =
                        append_raw_frame(&path, "in", json!({"method":"ping"}), 5 << 20, 4 << 20);
                    assert_eq!(result.is_err(), damaged);
                    if i >= 2 {
                        samples.push(start.elapsed());
                    }
                }
                samples.sort();
                eprintln!(
                    "raw-roll bytes={} damaged={damaged} scans={} rescanned={} median={:?} p95={:?}",
                    bytes.len(),
                    super::RAW_ROLL_SCANS.get(),
                    super::RAW_ROLL_BYTES.get(),
                    samples[9],
                    samples[18]
                );
                assert_eq!(super::RAW_ROLL_SCANS.get(), 0);
                assert_eq!(super::RAW_ROLL_BYTES.get(), 0);
            }
        }
    }

    #[test]
    fn raw_append_reports_roll_only_when_file_is_rewritten() {
        let dir = TempDir::new().unwrap();
        let path = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("acp.raw.jsonl");

        let first = super::append_raw_frame_observed(
            &path,
            "inbound",
            json!({ "method": "initialize" }),
            1024,
            512,
        )
        .unwrap();
        assert!(first.roll.is_none());

        let second = super::append_raw_frame_observed(
            &path,
            "inbound",
            json!({
                "method": "session/update",
                "payload": "x".repeat(2048)
            }),
            256,
            128,
        )
        .unwrap();
        let roll = second.roll.expect("raw log rewrite stats");
        assert!(roll.before_bytes > roll.after_bytes);
    }
}
