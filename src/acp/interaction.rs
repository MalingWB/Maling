use anyhow::Result;
use camino::Utf8Path;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    acp::{
        branches::{ROOT_BRANCH_ID, branch_timeline_path, validate_conversation_branch_id},
        events::AcpUiEvent,
        timeline::{TimelineItemIdentity, commit_interaction_response},
    },
    storage::{read_json, with_file_lock, write_json},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AcpPromptInteractionKind {
    Permission,
    Elicitation,
}

impl AcpPromptInteractionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Elicitation => "elicitation",
        }
    }

    fn event_kind(self) -> &'static str {
        match self {
            Self::Permission => "permissionRequest",
            Self::Elicitation => "elicitationRequest",
        }
    }
}

/// Canonical lifecycle state of one prompt interaction, derived from its
/// signal files while the runtime owns it and from the timeline afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpInteractionSettlement {
    /// The runtime is still waiting for an answer.
    Pending,
    /// Someone answered it (desktop, IM channel or auto-accept).
    Answered,
    /// It ended without an answer: stopped, timed out or abandoned by a
    /// runtime that is gone.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptInteractionIdentity {
    pub interaction_id: String,
    pub kind: AcpPromptInteractionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl AcpPromptInteractionIdentity {
    pub fn new(
        interaction_id: impl Into<String>,
        kind: AcpPromptInteractionKind,
        turn_id: impl Into<String>,
        prompt_event_id: impl Into<String>,
    ) -> Self {
        Self {
            interaction_id: interaction_id.into(),
            kind,
            turn_id: Some(turn_id.into()),
            prompt_event_id: Some(prompt_event_id.into()),
            session_id: None,
        }
    }

    pub fn for_session(
        interaction_id: String,
        kind: AcpPromptInteractionKind,
        session_id: String,
    ) -> Self {
        Self {
            interaction_id,
            kind,
            turn_id: None,
            prompt_event_id: None,
            session_id: Some(session_id),
        }
    }

    /// An interaction raised while a prompt turn owns the conversation. In
    /// Direct mode it additionally carries the session id so retention can
    /// still route it, but only its own settlement or turn terminal closes it.
    pub fn for_turn_and_session(
        interaction_id: String,
        kind: AcpPromptInteractionKind,
        turn_id: String,
        prompt_event_id: String,
        session_id: Option<String>,
    ) -> Self {
        Self {
            interaction_id,
            kind,
            turn_id: Some(turn_id),
            prompt_event_id: Some(prompt_event_id),
            session_id,
        }
    }

    pub(crate) fn pending_settlement(&self, dir: &Utf8Path) -> Result<AcpInteractionSettlement> {
        Ok(if self.with_owner(dir, || Ok(true))? {
            AcpInteractionSettlement::Pending
        } else {
            AcpInteractionSettlement::Cancelled
        })
    }

    pub(super) fn with_owner(
        &self,
        dir: &Utf8Path,
        respond: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        match self.turn_id.as_deref() {
            Some(turn) => super::events::with_interaction_turn(dir, turn, respond),
            // Direct background interactions outlive an individual prompt.
            None => respond(),
        }
    }

    pub(super) fn matches_timeline_event(&self, event: &AcpUiEvent) -> bool {
        if event.kind != self.kind.event_kind() {
            return false;
        }
        let raw = event.raw.as_ref();
        let interaction_id = match self.kind {
            AcpPromptInteractionKind::Permission => raw
                .and_then(|raw| raw.get("requestId"))
                .and_then(Value::as_str),
            AcpPromptInteractionKind::Elicitation => Some(event.id.as_str()),
        };
        if interaction_id.is_some_and(|id| id != self.interaction_id) {
            return false;
        }
        let meta = raw.and_then(|raw| raw.pointer("/_meta/goldBandConversation"));
        [
            ("interactionId", Some(self.interaction_id.as_str())),
            ("turnId", self.turn_id.as_deref()),
            ("promptEventId", self.prompt_event_id.as_deref()),
            ("sessionId", self.session_id.as_deref()),
        ]
        .into_iter()
        .all(|(key, expected)| {
            meta.and_then(|meta| meta.get(key))
                .and_then(Value::as_str)
                .is_none_or(|actual| Some(actual) == expected)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAcpPromptInteractionState<T> {
    pub identity: AcpPromptInteractionIdentity,
    pub payload: T,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline_identity: Option<TimelineItemIdentity>,
}

pub fn write_pending_prompt_interaction<T: Serialize>(
    path: &Utf8Path,
    response_path: &Utf8Path,
    state: &PendingAcpPromptInteractionState<T>,
) -> Result<()> {
    with_file_lock(response_path, || {
        // A provider can reuse a wire request ID when it issues a new request.
        // Any response still present belongs to the previous occurrence.
        match std::fs::remove_file(response_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        write_json(path, state)
    })
}

pub fn bind_pending_prompt_interaction_timeline_identity<T>(
    path: &Utf8Path,
    identity: TimelineItemIdentity,
) -> Result<()>
where
    T: Serialize + DeserializeOwned,
{
    let mut pending: PendingAcpPromptInteractionState<T> = read_json(path)?;
    pending.timeline_identity = Some(identity);
    write_json(path, &pending)
}

pub(super) type InteractionFilter<'a> = &'a dyn Fn(&AcpPromptInteractionIdentity) -> bool;

pub(super) fn commit_prompt_interaction_response<T>(
    attempt_dir: &Utf8Path,
    pending_path: &Utf8Path,
    response_path: &Utf8Path,
    pending: &PendingAcpPromptInteractionState<T>,
    timeline: Option<&TimelineItemIdentity>,
    reserve_response: impl Fn() -> Result<bool>,
    project: impl Fn(AcpUiEvent, u64) -> AcpUiEvent,
) -> Result<bool>
where
    T: DeserializeOwned + PartialEq,
{
    let branch_id = timeline.map_or(ROOT_BRANCH_ID, |item| item.branch_id.as_str());
    validate_conversation_branch_id(branch_id)?;
    let path = branch_timeline_path(attempt_dir, branch_id);
    let reserve = || {
        with_file_lock(response_path, || {
            if response_path.exists() {
                return Ok(false);
            }
            let current: PendingAcpPromptInteractionState<T> = match read_json(pending_path) {
                Ok(current) => current,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|cause| cause.kind() == std::io::ErrorKind::NotFound) =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            if current.identity != pending.identity
                || current.created_at != pending.created_at
                || current.payload != pending.payload
                || current.timeline_identity.as_ref().is_some_and(|current| {
                    timeline.is_none_or(|admitted| {
                        admitted.branch_id != current.branch_id
                            || admitted.item_id != current.item_id
                    })
                })
            {
                return Ok(false);
            }
            // The owner may have changed while waiting for either lock. Let
            // the caller revalidate and publish inside this same reservation.
            reserve_response()
        })
    };
    commit_interaction_response(&path, &pending.identity, timeline, reserve, project)
}

pub fn annotate_prompt_interaction_identity(
    event: &mut AcpUiEvent,
    identity: &AcpPromptInteractionIdentity,
) {
    if event.kind != identity.kind.event_kind() {
        return;
    }
    let Some(conversation) = event
        .raw
        .as_mut()
        .and_then(|raw| raw.pointer_mut("/_meta/goldBandConversation"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    conversation.insert(
        "interactionId".to_string(),
        Value::String(identity.interaction_id.clone()),
    );
    conversation.insert(
        "interactionKind".to_string(),
        Value::String(identity.kind.as_str().to_string()),
    );
    if let Some(id) = &identity.turn_id {
        conversation.insert("turnId".into(), Value::String(id.clone()));
    }
    if let Some(id) = &identity.prompt_event_id {
        conversation.insert("promptEventId".into(), Value::String(id.clone()));
    }
    if let Some(id) = &identity.session_id {
        conversation.insert("sessionId".into(), Value::String(id.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_uses_the_shared_prompt_interaction_contract() {
        let mut event = crate::acp::events::elicitation_request_event(
            1,
            "elicit-1".to_string(),
            &serde_json::from_value(serde_json::json!({
                "mode": "form",
                "sessionId": "session-1",
                "message": "Choose",
                "requestedSchema": { "type": "object", "properties": {} }
            }))
            .unwrap(),
        );
        crate::acp::branches::annotate_event_branch(&mut event);
        annotate_prompt_interaction_identity(
            &mut event,
            &AcpPromptInteractionIdentity::new(
                "elicit-1",
                AcpPromptInteractionKind::Elicitation,
                "turn-2",
                "prompt-turn-2",
            ),
        );

        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/_meta/goldBandConversation/interactionKind")),
            Some(&serde_json::json!("elicitation")),
        );
        assert_eq!(
            event
                .raw
                .as_ref()
                .and_then(|raw| raw.pointer("/_meta/goldBandConversation/turnId")),
            Some(&serde_json::json!("turn-2")),
        );
    }
}
