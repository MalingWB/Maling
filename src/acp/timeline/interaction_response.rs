use super::{
    AcpUiEvent, RecordReader, TimelineItemIdentity, append_indexed_patch_unlocked,
    load_or_rebuild_index_unlocked, timeline_index_path, with_locator_recovery,
};
use crate::acp::{
    events::elicitation_response_event,
    interaction::{AcpPromptInteractionIdentity, AcpPromptInteractionKind},
};
use anyhow::Result;
use camino::Utf8Path;
use serde_json::Value;

/// Validate, reserve and project while holding the journal lock.
/// The response reservation has its own lock and must not enter Timeline again.
pub(in crate::acp) fn commit_interaction_response(
    path: &Utf8Path,
    request: &AcpPromptInteractionIdentity,
    item: Option<&TimelineItemIdentity>,
    reserve: impl Fn() -> Result<bool>,
    project: impl Fn(AcpUiEvent, u64) -> AcpUiEvent,
) -> Result<bool> {
    let _lease = super::begin_timeline_write(path)?;
    let index_path = timeline_index_path(path);
    with_locator_recovery(path, |_| {
        let (mut index, _) = load_or_rebuild_index_unlocked(path, &index_path, Default::default())?;
        if request.kind == AcpPromptInteractionKind::Elicitation
            && index
                .item_locators
                .contains_key(&format!("{}-response", request.interaction_id))
        {
            return Ok(false);
        }
        let Some(item) = item else {
            return reserve();
        };
        let Some(locator) = index.item_locators.get(&item.item_id) else {
            return Ok(false);
        };
        let event =
            RecordReader::new(path, index.generation).read_locator(&item.item_id, locator)?;
        let pending = match request.kind {
            AcpPromptInteractionKind::Permission => event.status.as_deref() == Some("pending"),
            AcpPromptInteractionKind::Elicitation => {
                event.status.as_deref().unwrap_or("pending") == "pending"
            }
        };
        if !pending || !request.matches_timeline_event(&event) || !reserve()? {
            return Ok(false);
        }
        let revision = index.covered_revision.saturating_add(1);
        let response = project(event, revision);
        // A projection failure cannot roll back a committed hand-off. In particular,
        // locator recovery must not retry a write after the response is visible.
        if let Err(error) = append_indexed_patch_unlocked(path, &mut index, revision, response) {
            tracing::warn!(%path, interaction_id = %request.interaction_id, %error, "accepted ACP response awaits Timeline settlement");
        }
        Ok(true)
    })
}

pub(in crate::acp) fn permission_response_item(
    mut event: AcpUiEvent,
    revision: u64,
    request_id: &str,
    option_id: Option<String>,
    cancelled: bool,
    decided_at: &str,
) -> AcpUiEvent {
    event.status = Some(if cancelled { "cancelled" } else { "selected" }.to_string());
    event.ended_seq = Some(revision);
    event.ended_at = Some(decided_at.to_string());
    let raw = event.raw.get_or_insert_with(|| serde_json::json!({}));
    if !raw.is_object() {
        *raw = serde_json::json!({});
    }
    raw["requestId"] = Value::String(request_id.to_string());
    let raw = raw.as_object_mut().expect("permission raw object");
    if cancelled {
        raw.insert("cancelled".into(), Value::Bool(true));
        raw.remove("optionId");
    } else {
        raw.remove("cancelled");
        raw.insert(
            "optionId".into(),
            option_id.map_or(Value::Null, Value::String),
        );
    }
    event
}

pub(in crate::acp) fn elicitation_response_item(
    request: AcpUiEvent,
    revision: u64,
    elicitation_id: &str,
    action: &str,
    content: Option<Value>,
    decided_at: &str,
) -> AcpUiEvent {
    let mut event = elicitation_response_event(
        revision,
        elicitation_id.to_string(),
        action.to_string(),
        content,
    );
    event.timestamp = decided_at.to_string();
    event.started_seq = Some(revision);
    event.ended_seq = Some(revision);
    event.started_at = Some(decided_at.to_string());
    event.ended_at = Some(decided_at.to_string());
    if let (Some(request_meta), Some(event_raw)) = (
        request
            .raw
            .and_then(|mut raw| raw.get_mut("_meta").map(Value::take)),
        event.raw.as_mut(),
    ) {
        event_raw["_meta"] = request_meta;
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{events::permission_request_event, interaction::AcpPromptInteractionKind};
    use camino::Utf8PathBuf;
    use serde_json::json;

    #[test]
    fn committed_interaction_response_survives_projection_failure() {
        let dir = tempfile::tempdir().unwrap();
        let dir = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let path = dir.join("acp.timeline.jsonl");
        let signal = dir.join("response.json");
        let event = permission_request_event(1, "request".into(), json!({}));
        let item = TimelineItemIdentity {
            branch_id: "root".into(),
            item_id: event.id.clone(),
            revision: 1,
        };
        let request = AcpPromptInteractionIdentity::new(
            "request",
            AcpPromptInteractionKind::Permission,
            "turn",
            "prompt",
        );
        crate::acp::events::write_timeline_items(&path, &[event]).unwrap();

        let committed = commit_interaction_response(
            &path,
            &request,
            Some(&item),
            || {
                crate::storage::write_json(&signal, &json!({"optionId":"allow"}))?;
                // Force the optional index update to fail after the append.
                let index_path = timeline_index_path(&path);
                std::fs::remove_file(&index_path)?;
                std::fs::create_dir(index_path)?;
                Ok(true)
            },
            |event, revision| {
                permission_response_item(
                    event,
                    revision,
                    "request",
                    Some("allow".into()),
                    false,
                    "2Z",
                )
            },
        )
        .unwrap();

        assert!(committed);
        assert_eq!(
            crate::storage::read_json::<Value>(&signal).unwrap(),
            json!({"optionId":"allow"})
        );
        assert_eq!(
            crate::acp::events::load_timeline_items(&path).unwrap()[0]
                .status
                .as_deref(),
            Some("selected")
        );
    }
}
