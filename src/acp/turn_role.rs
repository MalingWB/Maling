use std::borrow::Cow;

use anyhow::Result;
use camino::Utf8Path;
use serde::{Deserialize, Serialize};

use crate::provider::{PromptBundle, PromptVisibility, UserPromptRole};
use crate::storage::{read_json, write_json};

const STATE_FILE: &str = "acp.turn-role.json";

// Selection belongs to the attempt; delivery belongs to one actual provider session.
// An interrupted transition is not proof that the provider received the new role.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRoleState {
    provider: String,
    session: String,
    pub role: Option<UserPromptRole>,
    confirmed: bool,
}

pub fn read(attempt: &Utf8Path) -> Result<Option<TurnRoleState>> {
    let path = attempt.join(STATE_FILE);
    if !path.try_exists()? {
        return Ok(None);
    }
    read_json(&path).map(Some)
}

pub(crate) fn write(attempt: &Utf8Path, state: &TurnRoleState) -> Result<()> {
    write_json(&attempt.join(STATE_FILE), state)
}

impl TurnRoleState {
    pub(crate) fn confirm(mut self) -> Self {
        self.confirmed = true;
        self
    }
}

pub(crate) fn prepare<'a>(
    prompt: &'a PromptBundle,
    prior: Option<&TurnRoleState>,
    provider: &str,
    session: &str,
    native_command: bool,
) -> (Cow<'a, PromptBundle>, Option<TurnRoleState>) {
    let mut wire = Cow::Borrowed(prompt);
    if prompt.visibility == PromptVisibility::Hidden || (prior.is_none() && prompt.role.is_none()) {
        return (wire, None);
    }
    let same_context = prior.filter(|state| state.provider == provider && state.session == session);
    let delivered = same_context.is_some_and(|state| state.confirmed && state.role == prompt.role);
    if delivered || native_command {
        if let Some(role) = &prompt.role {
            let prefix = crate::provider::agent_prompt_text("", &[], Some(role), prompt.language);
            if let Some(text) = prompt.user_prompt.strip_prefix(&prefix)
                && !text.trim().is_empty()
            {
                wire.to_mut().user_prompt = text.trim_start_matches(['\r', '\n']).to_owned();
            }
        }
        // Persist the current selection for re-entry, but never acknowledge a
        // change on a command turn. A later ordinary message delivers it.
        if delivered
            || (native_command && same_context.is_some_and(|state| state.role == prompt.role))
        {
            return (wire, None);
        }
    }
    if !native_command
        && prompt.role.is_none()
        && same_context.is_some_and(|state| state.role.is_some() || !state.confirmed)
    {
        let reset = crate::prompts::prompt_by_language(
            prompt.language,
            crate::prompts::RUNTIME_CLEAR_USER_ROLE,
        );
        wire.to_mut().user_prompt = format!("{}\n\n{}", reset.trim(), prompt.user_prompt);
    }
    let pending = TurnRoleState {
        provider: provider.to_owned(),
        session: session.to_owned(),
        role: prompt.role.clone(),
        confirmed: false,
    };
    (wire, Some(pending))
}
