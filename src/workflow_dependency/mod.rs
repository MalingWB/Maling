//! Portable requirements describe what a worker needs. They never carry execution grants.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub mod discovery;
pub mod execution;
pub mod resources;
pub mod runner;

pub const MAX_DEPENDENCIES_PER_WORKER: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DependencyKind {
    Skill,
    Command,
    Agent,
    Document,
    Template,
    Script,
    Cli,
    Mcp,
    Hook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DependencyUsage {
    Optional,
    Required,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DependencyStatus {
    Available,
    External,
    Excluded,
    Unavailable,
    Ambiguous,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DependencyAction {
    Internalize,
    Retain,
    External,
    Omit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowDependency {
    pub id: String,
    pub kind: DependencyKind,
    pub name: String,
    pub purpose: String,
    pub usage: DependencyUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependencyCandidate {
    pub id: String,
    pub kind: DependencyKind,
    pub name: String,
    pub source: String,
    pub status: DependencyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub via: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependencyDecision {
    pub candidate_id: String,
    pub action: DependencyAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    pub purpose: String,
    pub usage: DependencyUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyError {
    Invalid,
    Unavailable,
    Unsupported,
    Unauthorized,
    Changed,
    Excluded,
    Limit,
    Unverified,
    ExecutionFailed,
    UnknownResult,
    ReviewRequired,
    ShareUnsupported,
}

impl std::fmt::Display for DependencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for DependencyError {}

impl DependencyError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid => "workflow-dependency.invalid",
            Self::Unavailable => "workflow-dependency.unavailable",
            Self::Unsupported => "workflow-dependency.unsupported",
            Self::Unauthorized => "workflow-dependency.unauthorized",
            Self::Changed => "workflow-dependency.changed",
            Self::Excluded => "workflow-dependency.excluded",
            Self::Limit => "workflow-dependency.limit",
            Self::Unverified => "workflow-dependency.unverified",
            Self::ExecutionFailed => "workflow-dependency.execution-failed",
            Self::UnknownResult => "workflow-dependency.unknown-result",
            Self::ReviewRequired => "workflow-dependency.review-required",
            Self::ShareUnsupported => "workflow-dependency.share-unsupported",
        }
    }
}

fn valid_text(text: &str, cap: usize) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text.chars().nth(cap).is_none()
        && !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

pub fn valid_dependency_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
}

impl WorkflowDependency {
    pub fn validate(&self) -> Result<(), DependencyError> {
        use DependencyKind::*;
        if !valid_dependency_id(&self.id)
            || !valid_text(&self.name, 256)
            || !valid_text(&self.purpose, 1024)
        {
            return Err(DependencyError::Invalid);
        }
        match (&self.digest, self.kind) {
            (Some(_), Cli | Mcp | Hook) | (None, Document | Template | Script) => {
                Err(DependencyError::Invalid)
            }
            (Some(hash), _)
                if hash.len() != 64
                    || !hash
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) =>
            {
                Err(DependencyError::Invalid)
            }
            _ => Ok(()),
        }
    }
}

pub fn validate_dependencies(deps: &[WorkflowDependency]) -> Result<(), DependencyError> {
    if deps.len() > MAX_DEPENDENCIES_PER_WORKER {
        return Err(DependencyError::Limit);
    }
    let mut ids = BTreeSet::new();
    for dep in deps {
        dep.validate()?;
        if !ids.insert(&dep.id) {
            return Err(DependencyError::Invalid);
        }
    }
    Ok(())
}

impl DependencyDecision {
    /// Always derive identity and version from the server-side candidate, never the suggestion.
    pub fn binding(
        &self,
        candidate: &DependencyCandidate,
    ) -> Result<Option<WorkflowDependency>, DependencyError> {
        use DependencyAction::*;
        use DependencyStatus as Status;
        if self.candidate_id != candidate.id
            || !valid_dependency_id(&candidate.id)
            || !valid_text(&self.purpose, 1024)
        {
            return Err(DependencyError::Invalid);
        }
        if self.action != Omit && candidate.status == Status::Excluded {
            return Err(DependencyError::Excluded);
        }
        if matches!(self.action, Omit | Internalize) {
            if self.stage_id.is_some() || self.usage != DependencyUsage::Optional {
                return Err(DependencyError::Invalid);
            }
            if self.action == Internalize
                && (candidate.status != Status::Available || candidate.digest.is_none())
            {
                return Err(DependencyError::Unavailable);
            }
            return Ok(None);
        }
        if !self
            .stage_id
            .as_deref()
            .is_some_and(crate::forge::spec::stage_id_is_valid)
        {
            return Err(DependencyError::Invalid);
        }
        let digest = match self.action {
            Retain if candidate.status == Status::Available => Some(
                candidate
                    .digest
                    .clone()
                    .ok_or(DependencyError::Unavailable)?,
            ),
            External
                if matches!(
                    candidate.status,
                    Status::Available | Status::External | Status::Unavailable
                ) =>
            {
                None
            }
            _ => return Err(DependencyError::Unsupported),
        };
        let binding = WorkflowDependency {
            id: candidate.id.clone(),
            kind: candidate.kind,
            name: candidate.name.clone(),
            purpose: self.purpose.clone(),
            usage: self.usage,
            digest,
        };
        binding.validate()?;
        Ok(Some(binding))
    }
}
