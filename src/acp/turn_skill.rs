//! Project validated composer selections once, after the actual ACP session is known.
use anyhow::Result;
use serde_json::{Value, json};

use super::commands::{AcpCommandItem, InlineSkillError, ReportedSkill, TurnSkill};
use crate::prompts::{RUNTIME_SELECTED_SKILLS, prompt_by_language, render};
use crate::provider::{PromptBundle, gold_band_hidden_block};

const QWEN_MAX_LEADING_SKILLS: usize = 5;
const CODEBUDDY_SELECTIONS: &str = "codebuddy.ai/skillSelections";

pub(super) fn needs_command_catalog(provider: &str) -> bool {
    matches!(
        provider,
        "codebuddy-code"
            | "codex-acp"
            | "claude-acp"
            | "pi-acp"
            | "kimi"
            | "qwen-code"
            | "goose"
            | "opencode"
    )
}

pub(crate) struct Projection {
    pub text: String,
    pub meta: Option<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Dollar,
    CodeBuddy,
    LeadingSlash,
    Namespaced,
    RequestLoad,
    Document,
}

fn delivery(
    provider: &str,
    skill: &TurnSkill,
    count: usize,
    commands: &[AcpCommandItem],
) -> Result<Delivery> {
    use ReportedSkill::*;
    let unavailable = || InlineSkillError::Unavailable(skill.name.clone());
    let mut reports = commands
        .iter()
        .filter(|row| row.name == skill.name)
        .filter_map(|row| row.reported_skill);
    if reports.clone().any(|r| r == Disabled) {
        return Err(unavailable().into());
    }
    let report = reports.next();
    let multiple = reports.next().is_some();
    let wrong_scope = matches!(report, Some(User | Project))
        && (report == Some(User)) != skill.source.starts_with("~/");
    if provider == "codebuddy-code" && matches!(report, Some(Project | User)) {
        // CodeBuddy silently ignores a masked user selection, even on a successful turn.
        if wrong_scope && !multiple {
            return Err(unavailable().into());
        }
        if !skill.ambiguous && !multiple {
            return Ok(Delivery::CodeBuddy);
        }
    }
    // A name-only dialect cannot express which file the user chose.
    if skill.ambiguous || multiple || wrong_scope {
        return Ok(Delivery::Document);
    }
    let conflicts = commands
        .iter()
        .any(|row| row.reported_skill.is_none() && row.name.eq_ignore_ascii_case(&skill.name));
    Ok(match provider {
        "codex-acp" if report == Some(Dollar) => Delivery::Dollar,
        "qwen-code"
            if matches!(report, Some(Slash | User | Project))
                && !conflicts
                && count <= QWEN_MAX_LEADING_SKILLS =>
        {
            Delivery::LeadingSlash
        }
        "pi-acp" | "kimi" if count == 1 && report == Some(Namespaced) => Delivery::Namespaced,
        "claude-acp" | "goose" | "opencode"
            if count == 1 && !conflicts && matches!(report, Some(Slash | User | Project)) =>
        {
            Delivery::LeadingSlash
        }
        "claude-acp" if report.is_some() || conflicts => Delivery::RequestLoad,
        "deepseek-harness" | "qoder" | "zcode-acp" | "gemini" => Delivery::RequestLoad,
        "goose" | "opencode" if report.is_some() => Delivery::RequestLoad,
        _ => Delivery::Document,
    })
}

pub(crate) fn project(
    provider: &str,
    prompt: &PromptBundle,
    commands: Option<&[AcpCommandItem]>,
    mut text: String,
) -> Result<Projection> {
    let skills = &prompt.turn_skills;
    let mut leading = Vec::new();
    let mut requested = Vec::new();
    let mut selections = Vec::new();
    let mut documents = Vec::new();
    // The role and quote templates trim the user's text. A quote can contain
    // exactly the same marker, so rewrite only the final user text occurrence.
    let original = prompt
        .display_text
        .as_deref()
        .unwrap_or(&prompt.user_prompt)
        .trim();
    let command = super::commands::prompt_slash_command(prompt);
    let native_command =
        command.is_some_and(|input| super::commands::is_native_command(input, commands));
    // Quotes, path-only files and other context normally precede the user text.
    // Put them after an explicit command so the adapter can still dispatch it.
    let mut offset = None;
    if native_command
        && !text.starts_with(original)
        && let Some(start) = text.rfind(original)
    {
        let (context, command) = text.split_at(start);
        text = format!("{command}\n\n{}", context.trim_end());
        offset = Some(0);
    }
    if skills.is_empty() {
        return Ok(Projection { text, meta: None });
    }
    let offset = offset.or_else(|| text.rfind(original));
    let mut visible = original.to_owned();
    for skill in skills {
        let name = &skill.name;
        let marker = format!("〔✦{}〕", skill.reference);
        let mut strategy = delivery(provider, skill, skills.len(), commands.unwrap_or_default())?;
        if (command.is_some() && matches!(strategy, Delivery::LeadingSlash | Delivery::Namespaced))
            || (strategy == Delivery::Dollar && (offset.is_none() || !original.contains(&marker)))
        {
            strategy = Delivery::Document;
        }
        let replacement = match strategy {
            Delivery::Dollar => format!(" ${name} "),
            Delivery::CodeBuddy => {
                selections.push(json!({"name": name}));
                name.clone()
            }
            Delivery::LeadingSlash | Delivery::Namespaced => {
                let prefix = if strategy == Delivery::Namespaced {
                    "/skill:"
                } else {
                    "/"
                };
                leading.push(format!("{prefix}{name}"));
                name.clone()
            }
            Delivery::RequestLoad => {
                requested.push(format!("- {name}"));
                name.clone()
            }
            Delivery::Document => {
                documents.push(gold_band_hidden_block(
                    &format!("Skill: {name}"),
                    &format!("{marker}\n{}", skill.content),
                ));
                continue;
            }
        };
        visible = visible.replace(&marker, &replacement);
    }
    if let Some(start) = offset
        && original != visible
    {
        text.replace_range(start..start + original.len(), &visible);
    }
    if !leading.is_empty() {
        text = format!("{} {}", leading.join(" "), text);
    }
    if !requested.is_empty() {
        let instructions = render(
            prompt_by_language(prompt.language, RUNTIME_SELECTED_SKILLS),
            json!({"skills": requested.join("\n")}),
        )?;
        text.push_str("\n\n");
        text.push_str(&gold_band_hidden_block("Skills", &instructions));
    }
    for document in documents {
        text.push_str("\n\n");
        text.push_str(&document);
    }
    let meta = (!selections.is_empty()).then(|| json!({(CODEBUDDY_SELECTIONS): selections}));
    Ok(Projection { text, meta })
}
