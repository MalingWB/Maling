use std::collections::HashSet;

use serde_json::{Value, json};

use crate::acp::events::AcpUiEvent;

pub(crate) const MAX_PENDING_AGENT_LAUNCHES: usize = 1024;

pub const CLAUDE_REQUEST_INTERRUPTED: &str = "[Request interrupted by user]";
pub const CLAUDE_TOOL_USE_INTERRUPTED: &str = "[Request interrupted by user for tool use]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplayTurnOrigin {
    Local,
    External,
    Control,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReplayUpdateDecision {
    Suppress,
    Import { items: Vec<ProviderHistoryImport> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderHistoryImport {
    pub update: Value,
    pub event_id: Option<String>,
}

#[derive(Debug, Clone)]
struct LocalPromptAnchor {
    id: String,
    text: String,
    transport_digest: Option<String>,
    resource_uri: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingReplayItem {
    update: Value,
    turn_index: u64,
    gap_turn_index: u64,
    item_index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderHistoryPlacement {
    after_prompt_id: Option<String>,
    before_prompt_id: Option<String>,
    gap_turn_index: u64,
}

impl ReplayUpdateDecision {
    fn import(items: Vec<ProviderHistoryImport>) -> Self {
        if items.is_empty() {
            Self::Suppress
        } else {
            Self::Import { items }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct FinalizedReplayItem {
    update: Value,
    event_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderHistoryReplay {
    local_prompt_anchors: Vec<LocalPromptAnchor>,
    local_prompt_cursor: usize,
    last_local_message_id: Option<String>,
    provider_id: String,
    session_id: String,
    turn_index: u64,
    turn_origin: Option<ReplayTurnOrigin>,
    item_index: u64,
    active_item_key: Option<String>,
    gap_turn_index: u64,
    pending_items: Vec<PendingReplayItem>,
    pending_agent_launches: HashSet<(String, String)>,
}

impl ProviderHistoryReplay {
    pub fn from_timeline(items: &[AcpUiEvent]) -> Self {
        let local_prompt_anchors = items
            .iter()
            .filter(|item| {
                item.kind == "userTextDelta"
                    && item
                        .raw
                        .as_ref()
                        .and_then(|raw| raw.get("source"))
                        .and_then(Value::as_str)
                        == Some("goldBandPrompt")
            })
            .filter_map(|item| {
                let text = item.content.as_deref()?;
                Some(LocalPromptAnchor {
                    id: prompt_anchor_id(item),
                    text: normalize_prompt_text(text),
                    transport_digest: transport_digest_from_anchor(item),
                    resource_uri: observed_resource_uri(item),
                })
            })
            .collect();
        Self::with_prompt_anchors(local_prompt_anchors)
    }

    /// Builds replay state from the indexed Gold Band prompt anchors. The
    /// anchors contain only prompt identity and text; provider/tool history is
    /// intentionally not loaded during normal runtime startup.
    pub fn from_prompt_anchors(items: impl IntoIterator<Item = AcpUiEvent>) -> Self {
        let local_prompt_anchors = items
            .into_iter()
            .filter(|item| {
                item.kind == "userTextDelta"
                    && item
                        .raw
                        .as_ref()
                        .and_then(|raw| raw.get("source"))
                        .and_then(Value::as_str)
                        == Some("goldBandPrompt")
            })
            .filter_map(|item| {
                let text = item.content.clone()?;
                Some(LocalPromptAnchor {
                    id: prompt_anchor_id(&item),
                    text: normalize_prompt_text(&text),
                    transport_digest: transport_digest_from_anchor(&item),
                    resource_uri: observed_resource_uri(&item),
                })
            })
            .collect();
        Self::with_prompt_anchors(local_prompt_anchors)
    }

    fn with_prompt_anchors(local_prompt_anchors: Vec<LocalPromptAnchor>) -> Self {
        Self {
            local_prompt_anchors,
            local_prompt_cursor: 0,
            last_local_message_id: None,
            provider_id: String::new(),
            session_id: String::new(),
            turn_index: 0,
            turn_origin: None,
            item_index: 0,
            active_item_key: None,
            gap_turn_index: 0,
            pending_items: Vec::new(),
            pending_agent_launches: HashSet::new(),
        }
    }

    pub fn begin(&mut self, provider_id: &str, session_id: &str) {
        self.local_prompt_cursor = 0;
        self.last_local_message_id = None;
        self.provider_id.clear();
        self.provider_id.push_str(provider_id);
        self.session_id.clear();
        self.session_id.push_str(session_id);
        self.turn_index = 0;
        self.turn_origin = None;
        self.item_index = 0;
        self.active_item_key = None;
        self.gap_turn_index = 0;
        self.pending_items.clear();
        self.pending_agent_launches.clear();
    }

    /// Lightweight proof for native child binding while the original replay
    /// turn is awaiting its next prompt anchor. No transcript scan or copy.
    pub(crate) fn has_pending_agent_launch(&self, parent_branch: &str, tool_call_id: &str) -> bool {
        self.pending_agent_launches
            .contains(&(parent_branch.to_string(), tool_call_id.to_string()))
    }

    pub(crate) fn pending_agent_launch_capacity_reached(&self) -> bool {
        self.pending_agent_launches.len() >= MAX_PENDING_AGENT_LAUNCHES
    }

    pub fn observe(&mut self, update: &Value) -> ReplayUpdateDecision {
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind == "user_message_chunk" {
            if self.is_local_transport_resource(update) {
                return ReplayUpdateDecision::Suppress;
            }
            return self.observe_user_message(update);
        }
        if !is_replay_content_update(kind) {
            self.active_item_key = None;
            return ReplayUpdateDecision::Suppress;
        }
        if self.turn_origin != Some(ReplayTurnOrigin::External) {
            return ReplayUpdateDecision::Suppress;
        }

        if matches!(kind, "tool_call" | "tool_call_update")
            && self.pending_agent_launches.len() < MAX_PENDING_AGENT_LAUNCHES
        {
            let event = crate::acp::events::normalize_session_update(
                0,
                Some(self.session_id.clone()),
                update,
            );
            let route = crate::acp::branches::branch_route_for_event(&event);
            if route.launched_agent_execution_id.is_some()
                && let Some(tool_id) = event.tool_call_id
            {
                self.pending_agent_launches
                    .insert((route.branch_id, tool_id));
            }
        }
        let logical_key = replay_item_key(kind, update);
        if self.active_item_key.as_deref() != Some(logical_key.as_str()) {
            self.item_index = self.item_index.saturating_add(1);
            self.active_item_key = Some(logical_key);
        }
        self.pending_items.push(PendingReplayItem {
            update: update.clone(),
            turn_index: self.turn_index,
            gap_turn_index: self.gap_turn_index,
            item_index: self.item_index,
        });
        ReplayUpdateDecision::Suppress
    }

    // Text-first resource replay: require the same local turn and provider
    // message identity. An unrelated text quoting the policy is not a resource.
    fn is_local_transport_resource(&self, update: &Value) -> bool {
        self.turn_origin == Some(ReplayTurnOrigin::Local)
            && self.last_local_message_id.as_deref()
                == update.get("messageId").and_then(Value::as_str)
            && self
                .local_prompt_cursor
                .checked_sub(1)
                .and_then(|i| self.local_prompt_anchors.get(i))
                .is_some_and(|anchor| anchor_owns_resource(anchor, update))
    }

    fn observe_user_message(&mut self, update: &Value) -> ReplayUpdateDecision {
        self.turn_index = self.turn_index.saturating_add(1);
        self.item_index = 0;
        self.active_item_key = None;
        let content = update_text(update).unwrap_or_default();
        if is_known_claude_control_message(&self.provider_id, content) {
            // Temporary provider adapter rule: ACP currently exposes these Claude Code
            // interruption controls as ordinary user_message_chunk records. Keep the raw
            // frame for audit and remove this exact-text fallback when ACP adds a typed
            // interruption/control notification.
            self.turn_origin = Some(ReplayTurnOrigin::Control);
            return ReplayUpdateDecision::Suppress;
        }

        let normalized = normalize_prompt_text(content);
        let mut replay_digest = None;
        let message_id = update
            .get("messageId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let previous = self.pending_items.last().filter(|item| {
            item.update.get("sessionUpdate").and_then(Value::as_str) == Some("user_message_chunk")
                && item.update.get("messageId").and_then(Value::as_str) == message_id
        });
        // Some adapters split one text block at the host/user paragraph boundary.
        // The first chunk already lives in the ordinary pending-replay window;
        // never drop it on spelling alone. Verify the whole *sent* text and id.
        let split = message_id
            .and_then(|_| previous)
            .and_then(|item| update_text(&item.update));
        let mut split_digest = None;

        if let Some(relative_index) = self.local_prompt_anchors[self.local_prompt_cursor..]
            .iter()
            .position(|local| {
                local.text == normalized
                    || local.transport_digest.as_ref().is_some_and(|digest| {
                        digest
                            == replay_digest
                                .get_or_insert_with(|| digest_normalized_prompt(&normalized))
                            || split.is_some_and(|first| {
                                digest
                                    == split_digest.get_or_insert_with(|| {
                                        transport_prompt_digest(&format!("{first}\n\n{content}"))
                                    })
                            })
                    })
            })
        {
            // Provider replay is not guaranteed to contain every Gold Band prompt. Treat
            // the remaining local prompts as ordered anchors so a missing replay turn does
            // not shift every later local turn into external history.
            let matched_index = self.local_prompt_cursor.saturating_add(relative_index);
            let anchor = &self.local_prompt_anchors[matched_index];
            let collapse = previous.is_some_and(|item| anchor_owns_resource(anchor, &item.update))
                || split.is_some_and(|first| {
                    anchor.transport_digest.as_ref().is_some_and(|digest| {
                        digest
                            == split_digest.get_or_insert_with(|| {
                                transport_prompt_digest(&format!("{first}\n\n{content}"))
                            })
                    })
                });
            if collapse {
                self.pending_items.pop();
                self.turn_index = self.turn_index.saturating_sub(1);
            }
            self.last_local_message_id = message_id.map(str::to_owned);
            let pending = self.flush_pending(Some(matched_index));
            self.local_prompt_cursor = matched_index.saturating_add(1);
            self.turn_origin = Some(ReplayTurnOrigin::Local);
            self.gap_turn_index = 0;
            return ReplayUpdateDecision::import(pending);
        }

        self.turn_origin = Some(ReplayTurnOrigin::External);
        self.gap_turn_index = self.gap_turn_index.saturating_add(1);
        self.item_index = 1;
        self.pending_items.push(PendingReplayItem {
            update: update.clone(),
            turn_index: self.turn_index,
            gap_turn_index: self.gap_turn_index,
            item_index: self.item_index,
        });
        ReplayUpdateDecision::Suppress
    }

    pub fn finish(&mut self) -> ReplayUpdateDecision {
        let pending = self.flush_pending(None);
        self.turn_origin = None;
        self.active_item_key = None;
        ReplayUpdateDecision::import(pending)
    }

    fn flush_pending(&mut self, before_anchor_index: Option<usize>) -> Vec<ProviderHistoryImport> {
        self.pending_agent_launches.clear();
        if self.pending_items.is_empty() {
            return Vec::new();
        }
        let after_anchor_index = before_anchor_index
            .and_then(|index| index.checked_sub(1))
            .or_else(|| {
                before_anchor_index
                    .is_none()
                    .then(|| self.local_prompt_cursor.checked_sub(1))
                    .flatten()
            });
        let placement = ProviderHistoryPlacement {
            after_prompt_id: after_anchor_index
                .and_then(|index| self.local_prompt_anchors.get(index))
                .map(|anchor| anchor.id.clone()),
            before_prompt_id: before_anchor_index
                .and_then(|index| self.local_prompt_anchors.get(index))
                .map(|anchor| anchor.id.clone()),
            gap_turn_index: 0,
        };
        let provider_id = self.provider_id.clone();
        let session_id = self.session_id.clone();
        self.pending_items
            .drain(..)
            .map(|pending| finalize_replay_item(&provider_id, &session_id, pending, &placement))
            .map(|item| ProviderHistoryImport {
                update: item.update,
                event_id: item.event_id,
            })
            .collect()
    }
}

fn finalize_replay_item(
    provider_id: &str,
    session_id: &str,
    pending: PendingReplayItem,
    placement: &ProviderHistoryPlacement,
) -> FinalizedReplayItem {
    let kind = pending
        .update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let placement = ProviderHistoryPlacement {
        gap_turn_index: pending.gap_turn_index,
        ..placement.clone()
    };
    let provider_history_item_id = provider_history_item_id(
        kind,
        &pending.update,
        session_id,
        &placement,
        pending.item_index,
    );
    let event_id = (kind == "user_message_chunk").then(|| provider_history_item_id.clone());
    FinalizedReplayItem {
        update: annotate_provider_history_update(
            &pending.update,
            provider_id,
            pending.turn_index,
            pending.item_index,
            &provider_history_item_id,
            &placement,
        ),
        event_id,
    }
}

fn provider_history_item_id(
    kind: &str,
    update: &Value,
    session_id: &str,
    placement: &ProviderHistoryPlacement,
    item_index: u64,
) -> String {
    if let Some(id) = update.get("compactionId").and_then(Value::as_str) {
        return format!("context-compaction-id-{id}");
    }
    if kind == "user_message_chunk" {
        if let Some(message_id) = update
            .get("messageId")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            return format!("provider-user-{message_id}");
        }
        return format!(
            "provider-history-user-{}-{}-{}",
            stable_id_component(session_id),
            stable_anchor_component(placement.after_prompt_id.as_deref()),
            placement.gap_turn_index,
        );
    }
    if let Some(message_id) = update
        .get("messageId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        return match kind {
            "agent_message_chunk" => format!("assistant-message-{message_id}"),
            "agent_thought_chunk" => format!("assistant-thought-{message_id}"),
            _ => format!("provider-history-{kind}-{message_id}"),
        };
    }
    if let Some(tool_call_id) = update
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        return format!("tool-call-{tool_call_id}");
    }
    format!(
        "provider-history-{}-{}-{}-{}-{}",
        stable_id_component(session_id),
        stable_anchor_component(placement.after_prompt_id.as_deref()),
        placement.gap_turn_index,
        stable_id_component(kind),
        item_index
    )
}

fn annotate_provider_history_update(
    update: &Value,
    provider_id: &str,
    turn_index: u64,
    item_index: u64,
    item_id: &str,
    placement: &ProviderHistoryPlacement,
) -> Value {
    let mut annotated = update.clone();
    let Some(object) = annotated.as_object_mut() else {
        return annotated;
    };
    object.insert("source".to_string(), json!("providerHistory"));
    object.insert("historyOrigin".to_string(), json!("external"));
    object.insert("historyProvider".to_string(), json!(provider_id));
    object.insert("historyTurnIndex".to_string(), json!(turn_index));
    object.insert("historyItemIndex".to_string(), json!(item_index));
    object.insert("providerHistoryItemId".to_string(), json!(item_id));
    object.insert(
        "historyPlacement".to_string(),
        json!({
            "version": 1,
            "afterPromptId": placement.after_prompt_id,
            "beforePromptId": placement.before_prompt_id,
            "gapTurnIndex": placement.gap_turn_index,
        }),
    );
    annotated
}

fn replay_item_key(kind: &str, update: &Value) -> String {
    if let Some(id) = update.get("compactionId").and_then(Value::as_str) {
        return format!("compaction:{id}");
    }
    if let Some(message_id) = update.get("messageId").and_then(Value::as_str) {
        return format!("{kind}:message:{message_id}");
    }
    if let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str) {
        return format!("tool:{tool_call_id}");
    }
    kind.to_string()
}

fn is_replay_content_update(kind: &str) -> bool {
    matches!(
        kind,
        "agent_message_chunk"
            | "agent_thought_chunk"
            | "tool_call"
            | "tool_call_update"
            | "plan"
            | "compaction_update"
            | "compaction_summary_chunk"
    )
}

fn update_text(update: &Value) -> Option<&str> {
    update
        .get("content")
        .and_then(|content| {
            content
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| content.as_str())
        })
        .map(str::trim)
}

fn anchor_owns_resource(anchor: &LocalPromptAnchor, update: &Value) -> bool {
    let Some(resource) = update.pointer("/content/resource") else {
        return false;
    };
    let (Some(uri), Some(text)) = (
        resource.get("uri").and_then(Value::as_str),
        resource.get("text").and_then(Value::as_str),
    ) else {
        return false;
    };
    anchor.resource_uri.as_deref() == Some(uri)
        && commit_origin_resource_uri(&anchor.id, text) == uri
}

pub(super) const TRANSPORT_RESOURCE_URI: &str = "transportPolicyResourceUri";

pub(super) fn commit_origin_resource_uri(prompt_id: &str, rule: &str) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(&(prompt_id.len() as u64).to_le_bytes());
    hash.update(prompt_id.as_bytes());
    hash.update(rule.as_bytes());
    format!("urn:maling:commit-origin:{}", hash.finalize().to_hex())
}

fn observed_resource_uri(item: &AcpUiEvent) -> Option<String> {
    item.raw
        .as_ref()?
        .get(TRANSPORT_RESOURCE_URI)?
        .as_str()
        .map(str::to_owned)
}

pub(super) const TRANSPORT_PROMPT_DIGEST: &str = "transportPromptDigest";

fn transport_digest_from_anchor(item: &AcpUiEvent) -> Option<String> {
    item.raw
        .as_ref()?
        .get(TRANSPORT_PROMPT_DIGEST)?
        .as_str()
        .map(str::to_owned)
}

fn digest_normalized_prompt(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

pub(super) fn transport_prompt_digest(text: &str) -> String {
    digest_normalized_prompt(&normalize_prompt_text(text))
}

fn normalize_prompt_text(value: &str) -> String {
    value.replace("\r\n", "\n").trim().to_string()
}

fn is_known_claude_control_message(provider_id: &str, content: &str) -> bool {
    provider_id == "claude-acp"
        && matches!(
            content.trim(),
            CLAUDE_REQUEST_INTERRUPTED | CLAUDE_TOOL_USE_INTERRUPTED
        )
}

fn stable_id_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn prompt_anchor_id(item: &AcpUiEvent) -> String {
    item.raw
        .as_ref()
        .and_then(|raw| raw.get("promptId"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(item.id.as_str())
        .to_string()
}

fn stable_anchor_component(prompt_id: Option<&str>) -> String {
    prompt_id
        .filter(|value| !value.trim().is_empty())
        .map(stable_id_component)
        .unwrap_or_else(|| "root".to_string())
}

#[cfg(test)]
mod tests {
    use super::{ProviderHistoryReplay, ReplayUpdateDecision};
    use crate::acp::events::AcpUiEvent;
    use serde_json::{Value, json};

    fn local_prompt(index: u64, content: &str) -> AcpUiEvent {
        AcpUiEvent {
            id: format!("gold-band-user-prompt-{index}"),
            seq: index,
            timestamp: format!("{index}Z"),
            kind: "userTextDelta".to_string(),
            session_id: Some("session-1".to_string()),
            content: Some(content.to_string()),
            title: None,
            tool_call_id: None,
            status: Some("completed".to_string()),
            started_seq: Some(index),
            ended_seq: Some(index),
            started_at: Some(format!("{index}Z")),
            ended_at: Some(format!("{index}Z")),
            timing: None,
            raw: Some(json!({
                "source": "goldBandPrompt",
                "promptId": format!("prompt-{index}")
            })),
        }
    }

    #[test]
    fn commit_origin_replay_matches_wire_digest_without_hiding_unrelated_messages() {
        let decorated = "host policy\n\nuser text";
        let mut anchor = local_prompt(1, "user text");
        anchor.raw.as_mut().unwrap()[super::TRANSPORT_PROMPT_DIGEST] =
            json!(super::transport_prompt_digest(decorated));
        for mut replay in [
            ProviderHistoryReplay::from_timeline(&[anchor.clone()]),
            ProviderHistoryReplay::from_prompt_anchors([anchor]),
        ] {
            replay.begin("custom-adapter", "session-1");
            for text in ["host policy\r\n\r\nuser text", "different message"] {
                replay.observe(&json!({"sessionUpdate":"user_message_chunk", "content":{"type":"text", "text":text}}));
            }
            let ReplayUpdateDecision::Import { items } = replay.finish() else {
                panic!("external message must remain visible");
            };
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].update["content"]["text"], "different message");
        }
    }

    #[test]
    fn commit_origin_replay_correlates_split_blocks_without_erasing_external_lookalikes() {
        let text = |value: &str, id: &str| json!({"sessionUpdate":"user_message_chunk","messageId":id,"content":{"type":"text","text":value}});
        let uri = super::commit_origin_resource_uri("prompt-1", "host policy");
        let resource = |id: &str| json!({"sessionUpdate":"user_message_chunk","messageId":id,"content":{"type":"resource","resource":{"uri":uri,"text":"host policy"}}});
        for (embedded, first) in [(true, true), (true, false), (false, true)] {
            let mut anchor = local_prompt(1, "user text");
            let raw = anchor.raw.as_mut().unwrap();
            if embedded {
                raw[super::TRANSPORT_RESOURCE_URI] = json!(uri);
            } else {
                raw[super::TRANSPORT_PROMPT_DIGEST] =
                    json!(super::transport_prompt_digest("host policy\n\nuser text"));
            }
            let mut replay = ProviderHistoryReplay::from_timeline(&[anchor]);
            replay.begin("custom", "session");
            let host = if embedded {
                resource("m1")
            } else {
                text("host policy", "m1")
            };
            let user = text("user text", "m1");
            let frames = if first { [host, user] } else { [user, host] };
            for frame in frames {
                assert_eq!(replay.observe(&frame), ReplayUpdateDecision::Suppress);
            }
            // Same text, different external message: never remove it by global string matching.
            replay.observe(&text("host policy", "m2"));
            let ReplayUpdateDecision::Import { items } = replay.finish() else {
                panic!("missing external message")
            };
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].update["messageId"], "m2");
        }
    }

    #[test]
    fn upgraded_acp_imports_materialized_compaction_with_provider_identity() {
        let mut replay = ProviderHistoryReplay::from_timeline(&[]);
        replay.begin("claude-acp", "session");
        replay.observe(&json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"external prompt"}}));
        replay.observe(&json!({"sessionUpdate":"compaction_update","compactionId":"cmp","status":"completed","summary":[{"type":"text","text":"summary"}]}));
        let ReplayUpdateDecision::Import { items } = replay.finish() else {
            panic!("expected history")
        };
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[1].update["providerHistoryItemId"],
            "context-compaction-id-cmp"
        );
    }

    #[test]
    fn suppresses_local_echo_and_imports_external_claude_turn() {
        let mut replay = ProviderHistoryReplay::from_timeline(&[
            local_prompt(1, "hi"),
            local_prompt(2, "next local prompt"),
        ]);
        replay.begin("claude-acp", "session-1");

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "messageId": "local-user",
                "content": { "type": "text", "text": "hi" }
            })),
            ReplayUpdateDecision::Suppress
        );
        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "local-answer",
                "content": { "type": "text", "text": "hello" }
            })),
            ReplayUpdateDecision::Suppress
        );

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "messageId": "external-user",
                "content": { "type": "text", "text": "external question" }
            })),
            ReplayUpdateDecision::Suppress
        );

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "external-answer",
                "content": { "type": "text", "text": "external answer" }
            })),
            ReplayUpdateDecision::Suppress
        );

        let imported = replay.observe(&json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": "next-local-user",
            "content": { "type": "text", "text": "next local prompt" }
        }));
        let ReplayUpdateDecision::Import { items } = imported else {
            panic!("external turn should flush before the next local prompt");
        };
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].event_id.as_deref(),
            Some("provider-user-external-user")
        );
        let update = &items[0].update;
        assert_eq!(update["source"], json!("providerHistory"));
        assert_eq!(
            update["historyPlacement"]["afterPromptId"],
            json!("prompt-1")
        );
        assert_eq!(
            update["historyPlacement"]["beforePromptId"],
            json!("prompt-2")
        );
        assert_eq!(update["historyPlacement"]["gapTurnIndex"], json!(1));
        assert_eq!(
            items[1].update["providerHistoryItemId"],
            json!("assistant-message-external-answer")
        );
        assert_eq!(items[1].update["historyItemIndex"], json!(2));
    }

    #[test]
    fn codex_history_without_ids_gets_stable_turn_item_ids() {
        let mut replay = ProviderHistoryReplay::from_timeline(&[local_prompt(1, "hi")]);
        replay.begin("codex-acp", "session-1");
        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "hi" }
            })),
            ReplayUpdateDecision::Suppress
        );

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "external" }
            })),
            ReplayUpdateDecision::Suppress
        );

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "part one" }
            })),
            ReplayUpdateDecision::Suppress
        );
        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": " part two" }
            })),
            ReplayUpdateDecision::Suppress
        );
        let ReplayUpdateDecision::Import { items } = replay.finish() else {
            panic!("trailing external turn should flush at replay completion");
        };
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[0].event_id.as_deref(),
            Some("provider-history-user-session-1-prompt-1-1")
        );
        let ids = items[1..]
            .iter()
            .map(|item| {
                item.update
                    .get("providerHistoryItemId")
                    .and_then(Value::as_str)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(ids[0], ids[1]);
    }

    #[test]
    fn hides_only_exact_known_claude_interruption_messages() {
        let mut replay = ProviderHistoryReplay::from_timeline(&[]);
        replay.begin("claude-acp", "session-1");
        for content in [
            "[Request interrupted by user]",
            "[Request interrupted by user for tool use]",
        ] {
            assert_eq!(
                replay.observe(&json!({
                    "sessionUpdate": "user_message_chunk",
                    "content": { "type": "text", "text": content }
                })),
                ReplayUpdateDecision::Suppress
            );
        }

        assert!(matches!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": {
                    "type": "text",
                    "text": "please explain [Request interrupted by user]"
                }
            })),
            ReplayUpdateDecision::Suppress
        ));
        assert!(matches!(
            replay.finish(),
            ReplayUpdateDecision::Import { .. }
        ));
    }

    #[test]
    fn skips_missing_local_anchor_without_importing_later_local_tool_turn() {
        let mut replay = ProviderHistoryReplay::from_timeline(&[
            local_prompt(1, "hi"),
            local_prompt(2, "hi"),
            local_prompt(3, "use AskUserQuestion"),
        ]);
        replay.begin("claude-acp", "session-1");

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "messageId": "first-hi",
                "content": { "type": "text", "text": "hi" }
            })),
            ReplayUpdateDecision::Suppress
        );

        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "messageId": "external-user",
                "content": { "type": "text", "text": "external question" }
            })),
            ReplayUpdateDecision::Suppress
        );

        let decision = replay.observe(&json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": "later-local-user",
            "content": { "type": "text", "text": "use AskUserQuestion" }
        }));
        let ReplayUpdateDecision::Import { items } = decision else {
            panic!("external history should flush before the later local anchor");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].update["historyPlacement"]["afterPromptId"],
            json!("prompt-2")
        );
        assert_eq!(
            items[0].update["historyPlacement"]["beforePromptId"],
            json!("prompt-3")
        );
        assert_eq!(
            replay.observe(&json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "ask-user-question-1",
                "title": "Asking for your input",
                "_meta": { "claudeCode": { "toolName": "AskUserQuestion" } }
            })),
            ReplayUpdateDecision::Suppress
        );
    }

    #[test]
    fn no_id_identity_does_not_change_when_a_right_anchor_appears_later() {
        let mut first_load = ProviderHistoryReplay::from_timeline(&[local_prompt(1, "hi")]);
        first_load.begin("codex-acp", "session-1");
        assert_eq!(
            first_load.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "hi" }
            })),
            ReplayUpdateDecision::Suppress
        );
        assert_eq!(
            first_load.observe(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "external" }
            })),
            ReplayUpdateDecision::Suppress
        );
        let ReplayUpdateDecision::Import { items: trailing } = first_load.finish() else {
            panic!("first load should flush trailing history");
        };

        let mut second_load = ProviderHistoryReplay::from_timeline(&[
            local_prompt(1, "hi"),
            local_prompt(2, "later"),
        ]);
        second_load.begin("codex-acp", "session-1");
        for update in [
            json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "hi" }
            }),
            json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "external" }
            }),
        ] {
            assert_eq!(second_load.observe(&update), ReplayUpdateDecision::Suppress);
        }
        let ReplayUpdateDecision::Import { items: anchored } = second_load.observe(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "later" }
        })) else {
            panic!("second load should anchor history before the new local prompt");
        };

        assert_eq!(trailing[0].event_id, anchored[0].event_id);
        assert_eq!(
            trailing[0].update["providerHistoryItemId"],
            anchored[0].update["providerHistoryItemId"]
        );
        assert_eq!(
            anchored[0].update["historyPlacement"]["beforePromptId"],
            json!("prompt-2")
        );
    }
}
