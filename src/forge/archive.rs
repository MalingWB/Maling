//! task 级 Spec 存档：`<task_dir>/forge/spec.json`（方案 §6 D2）。
//!
//! Spec 是 Forge 会话的唯一对话事实源（§3.1），每轮 Spec 变更后原子写
//! 入 task 目录；会话重开时从此处恢复中断前的图状态。存档是 task 的
//! authoring 辅助事实，task 删除时随目录一起清理，无独立生命周期。

use crate::forge::spec::{ForgeError, ForgeSpec};
use crate::forge::{FORGE_DIR_NAME, SPEC_ARCHIVE_FILE};
use camino::Utf8Path;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum TemplateBinding {
    Bound {
        /// Server-only receipts for the role fields Forge can edit. An old archive
        /// without a receipt cannot acquire one from a submitted or current role.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        editable_roles: BTreeMap<String, RoleBaseline>,
        template_id: String,
        instance_id: String,
        /// Worker identities of the bound definition, not the editable draft. A later
        /// turn cannot resurrect a removed worker by spelling its old ID explicitly.
        #[serde(default)]
        bound_stage_ids: Option<BTreeSet<String>>,
        /// Missing in older instance-only checkpoints: readable, but copy-only.
        #[serde(default)]
        authoring_etag: Option<String>,
        /// Source bindings and committed publications have different evidence. `None`
        /// is a legacy checkpoint with no publication proof; this field never grants write access.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publication: Option<MemberPublication>,
    },
    /// A pre-checkpoint archive has no proof of the original installed instance.
    Unverified,
}

/// Source-only and published are different facts. An old binding with neither is unverified.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum MemberPublication {
    Source,
    Published {
        digest: String,
        trial: crate::app::forge_service::ForgeTrialInfo,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct RoleBaseline {
    pub name: String,
    pub charter_digest: String,
}

impl RoleBaseline {
    pub fn new(name: &str, charter: &str) -> Self {
        Self {
            name: name.into(),
            charter_digest: blake3::hash(charter.as_bytes()).to_hex().to_string(),
        }
    }
}

impl TemplateBinding {
    pub fn with_editable_roles(mut self, roles: BTreeMap<String, RoleBaseline>) -> Self {
        if let Self::Bound { editable_roles, .. } = &mut self {
            *editable_roles = roles;
        }
        self
    }

    /// Stamp the member content digest of this successful publication checkpoint.
    /// Only projection facts: read paths compare it against the current draft.
    pub fn with_publication(
        mut self,
        digest: String,
        trial: crate::app::forge_service::ForgeTrialInfo,
    ) -> Self {
        if let Self::Bound { publication, .. } = &mut self {
            *publication = Some(MemberPublication::Published { digest, trial });
        }
        self
    }

    pub fn editable_role(&self, id: &str) -> Option<&RoleBaseline> {
        match self {
            Self::Bound { editable_roles, .. } => editable_roles.get(id),
            Self::Unverified => None,
        }
    }
}

impl From<&crate::app::WorkflowTemplate> for TemplateBinding {
    fn from(template: &crate::app::WorkflowTemplate) -> Self {
        Self::Bound {
            editable_roles: BTreeMap::new(),
            template_id: template.id.clone(),
            instance_id: template.workflow.id.clone(),
            bound_stage_ids: Some(template_worker_ids(template)),
            authoring_etag: Some(authoring_etag(template)),
            // A back-projection or the staged first-publication receipt binds the
            // source without claiming a publication of this session's draft; the
            // digest is stamped only by the committing checkpoint.
            publication: Some(MemberPublication::Source),
        }
    }
}

pub(crate) fn template_worker_ids(template: &crate::app::WorkflowTemplate) -> BTreeSet<String> {
    template
        .workflow
        .nodes
        .iter()
        .filter_map(|node| match node {
            crate::dsl::NodeDsl::Worker(worker) => Some(worker.id.clone()),
            _ => None,
        })
        .collect()
}

/// Content digest of one member workflow as it stood when its last successful
/// publication checkpoint committed. Compared against the current draft member
/// on read paths only; it never grants write authority.
pub(crate) fn member_publication_digest(workflow: &crate::forge::spec::ForgeWorkflow) -> String {
    blake3::hash(&serde_json::to_vec(workflow).expect("member is serializable"))
        .to_hex()
        .to_string()
}

/// Template fields that `project::write_back` can replace. Bind to the actual source or
/// committed template, never to a submitted spec. Retained workers inherit live execution
/// settings; deliberately deleting a stage also deletes its slot. Registry metadata and
/// workflow-wide execution limits are not Forge authoring fields.
pub(crate) fn authoring_etag(template: &crate::app::WorkflowTemplate) -> String {
    use crate::domain::SessionMode;
    use crate::dsl::{EdgeOutcome, NodeDsl};
    use serde_json::json;

    let workflow = &template.workflow;
    let nodes: BTreeMap<_, _> = workflow
        .nodes
        .iter()
        .map(|node| {
            let owned = match node {
                NodeDsl::Worker(w) => {
                    let mut fields = vec![
                        json!("worker"),
                        json!(w.profile),
                        json!(w.goal),
                        json!(w.output),
                        json!(w.success_condition),
                        json!(w.manual_check.unwrap_or(false)),
                    ];
                    // Keep the fingerprint of a worker with no dependencies unchanged.
                    if !w.dependencies.is_empty() {
                        fields.push(json!(w.dependencies));
                    }
                    serde_json::Value::Array(fields)
                }
                // Group membership, branch order and maxParallel are all authoring-owned.
                other => json!(other),
            };
            (node.id(), owned)
        })
        .collect();
    let mut edges: Vec<_> = workflow
        .edges
        .iter()
        .map(|edge| {
            let failure = edge.on == EdgeOutcome::Failure;
            // A surviving success edge inherits the editor's session policy; the Spec controls
            // failure jumps. An implicit new session and an explicit new session are equivalent.
            (
                &edge.from,
                failure,
                &edge.to,
                failure && edge.session == Some(SessionMode::Continue),
                &edge.new_round_entry,
            )
        })
        .collect();
    edges.sort_unstable();
    let mut owned = json!([template.name, workflow.entry, nodes, edges]);
    owned.sort_all_objects(); // Including arbitrary JSON schemas inside output contracts.
    let bytes = serde_json::to_vec(&owned).expect("JSON value is serializable");
    blake3::hash(&bytes).to_hex().to_string()
}

/// An interview has no executable definition. Only the explicit approval command may
/// bind one prompt to the reviewed plan; changing the plan clears that binding.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct ForgeInterview {
    pub consensus: String,
    pub approval: Option<GenerationApproval>,
}

/// One decided open question. Matches a spec question through [`question_key`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeAnswer {
    pub question: String,
    pub answer: String,
}

/// Question identity for matching: whitespace-insensitive, otherwise exact.
pub fn question_key(question: &str) -> String {
    question.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Removes every question that has a recorded answer.
pub fn drop_answered_questions(
    questions: &mut Vec<super::spec::ForgeQuestion>,
    answers: &[ForgeAnswer],
) {
    if answers.is_empty() {
        return;
    }
    let answered: std::collections::BTreeSet<String> = answers
        .iter()
        .map(|answer| question_key(&answer.question))
        .collect();
    questions.retain(|question| !answered.contains(&question_key(&question.question)));
}

/// A confirmation reserves a fresh prompt. The first admitted invocation pins
/// that reservation to one complete run/round/node/attempt before disclosure.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct GenerationApproval {
    pub task_uuid: String,
    pub prompt_id: String,
    pub turn_key: Option<String>,
}

/// The candidate set is written once by discovery. A proposal is only authoritative
/// after confirmation in this same revisioned checkpoint, never by appearing in a reply.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ForgeDependencies {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependency_candidates: Vec<crate::workflow_dependency::DependencyCandidate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependency_plan: Vec<crate::workflow_dependency::DependencyDecision>,
}

/// A checkpoint is one atomic replacement: spec, revision, role backfill and targets agree.
/// Targets are private authoring authority, never accepted from an IPC spec.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct ForgeDraft {
    #[serde(flatten)]
    pub spec: ForgeSpec,
    #[serde(flatten)]
    pub dependencies: ForgeDependencies,
    pub targets: BTreeMap<String, TemplateBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interview: Option<ForgeInterview>,
    /// Decisions the user made on open questions (「采用推荐」or a custom answer), newest per
    /// question, in every phase. They are facts of the archive, not of a reply: a question
    /// recorded here is resolved even if the model keeps listing it, and the baseline tells the
    /// model so it can fold the decision into the consensus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<ForgeAnswer>,
    /// Only a human review of the displayed definition can issue this receipt. Ordinary
    /// checkpoints advance beyond it. Publication alone carries it to its binding checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_review_checkpoint: Option<u64>,
    /// Locators of turns whose delta was successfully applied (see
    /// [`crate::app::forge_service`]). A redelivered terminal hits this set and
    /// replays the recorded outcome instead of merging the same delta twice.
    /// Only successful merges have this receipt. One fixed-size locator key per
    /// turn, scoped to this task's archive; never reply bodies or callbacks.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub settled_turns: BTreeSet<String>,
    /// A prompt reserved for generation must never be accepted as a fresh edit,
    /// even after cancellation, supersession or an invalid response. The ordinary
    /// successful-turn receipt cannot express this cross-attempt invariant.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub generation_prompts: BTreeSet<String>,
}

impl ForgeDraft {
    pub fn answer_review_required(&self) -> bool {
        !self.answers.is_empty() && self.answer_review_checkpoint != Some(self.spec.revision)
    }

    pub fn checkpoint_publication(&mut self, dir: &Utf8Path) -> Result<(), ForgeError> {
        if !self.answers.is_empty() {
            if self.answer_review_required() {
                return Err(ForgeError::AnswerReviewRequired);
            }
            self.answer_review_checkpoint = self.spec.revision.checked_add(1);
        }
        checkpoint(dir, self)
    }

    pub fn publication_checkpoint(
        spec: ForgeSpec,
        base: Option<Self>,
        workflow_id: String,
        binding: TemplateBinding,
    ) -> Self {
        let (
            mut targets,
            settled_turns,
            dependencies,
            generation_prompts,
            answers,
            answer_review_checkpoint,
        ) = base
            .map(|d| {
                (
                    d.targets,
                    d.settled_turns,
                    d.dependencies,
                    d.generation_prompts,
                    d.answers,
                    d.answer_review_checkpoint,
                )
            })
            .unwrap_or_default();
        let members: BTreeSet<_> = spec.workflows.iter().map(|w| w.id.as_str()).collect();
        targets.retain(|id, _| members.contains(id.as_str()));
        targets.insert(workflow_id, binding);
        Self {
            spec,
            dependencies,
            targets,
            interview: None,
            answers,
            answer_review_checkpoint,
            settled_turns,
            generation_prompts,
        }
    }
}

/// At most one in-flight *creation* per task. Only this member and the approved
/// bounded proposal are needed: prior bindings and settled turns stay in spec.json.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct FirstPublication {
    pub task_uuid: String,
    pub request: String,
    /// Digest of the actual on-disk input (which may differ from the submitted proposal).
    pub reopened_request: Option<String>,
    pub workflow_id: String,
    pub spec: ForgeSpec,
    pub binding: TemplateBinding,
    pub template: crate::app::WorkflowTemplate,
    /// Result of earlier committed members: IDs, counts and pinned trial, never a Spec.
    pub completed: crate::app::forge_service::ForgeCompileSaved,
    #[serde(skip)]
    pub installing: bool,
}

impl FirstPublication {
    pub fn path(dir: &Utf8Path) -> camino::Utf8PathBuf {
        dir.join(FORGE_DIR_NAME).join("first-publication.json")
    }

    pub fn installing_path(dir: &Utf8Path) -> camino::Utf8PathBuf {
        Self::path(dir).with_extension("installing")
    }

    pub fn load(dir: &Utf8Path) -> anyhow::Result<Option<Self>> {
        for (path, installing) in [(Self::installing_path(dir), true), (Self::path(dir), false)] {
            match std::fs::read(path) {
                Ok(bytes) => {
                    let mut receipt: Self = serde_json::from_slice(&bytes)?;
                    receipt.installing = installing;
                    return Ok(Some(receipt));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }

    pub fn begin_install(dir: &Utf8Path) -> std::io::Result<()> {
        std::fs::rename(Self::path(dir), Self::installing_path(dir))
    }

    pub fn install_aborted(dir: &Utf8Path) -> std::io::Result<()> {
        std::fs::rename(Self::installing_path(dir), Self::path(dir))
    }

    pub fn stage(&self, dir: &Utf8Path) -> anyhow::Result<()> {
        crate::storage::write_json(&Self::path(dir), self)
    }

    pub fn clear(dir: &Utf8Path, installing: bool) -> std::io::Result<()> {
        let path = if installing {
            Self::installing_path(dir)
        } else {
            Self::path(dir)
        };
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn checkpoint_committed(dir: &Utf8Path) {
        // A successful checkpoint is authoritative even if cleanup is interrupted.
        if let Err(error) = Self::clear(dir, true) {
            tracing::warn!(%dir, %error, "could not remove completed Forge publication receipt");
        }
    }

    pub fn digest(spec: &ForgeSpec, copy: Option<(&str, &str)>) -> anyhow::Result<String> {
        // Save As reads the archived proposal, not client-supplied authoring fields.
        // Both commands compare revision separately before consuming this digest.
        let bytes = match copy {
            Some((id, name)) => serde_json::to_vec(&(id, name.trim()))?,
            None => serde_json::to_vec(spec)?,
        };
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }
}

pub fn spec_archive_path(task_dir: &Utf8Path) -> camino::Utf8PathBuf {
    task_dir.join(FORGE_DIR_NAME).join(SPEC_ARCHIVE_FILE)
}

pub(crate) fn load_draft(task_dir: &Utf8Path) -> Result<Option<ForgeDraft>, ForgeError> {
    let path = spec_archive_path(task_dir);
    match std::fs::read(path.as_std_path()) {
        Ok(data) => {
            #[derive(serde::Deserialize)]
            struct StoredDraft {
                #[serde(flatten)]
                spec: ForgeSpec,
                #[serde(flatten)]
                dependencies: ForgeDependencies,
                targets: Option<BTreeMap<String, TemplateBinding>>,
                interview: Option<ForgeInterview>,
                #[serde(default)]
                answers: Vec<ForgeAnswer>,
                #[serde(default)]
                answer_review_checkpoint: Option<u64>,
                #[serde(default)]
                settled_turns: BTreeSet<String>,
                #[serde(default)]
                generation_prompts: BTreeSet<String>,
            }
            let StoredDraft {
                mut spec,
                targets,
                dependencies,
                interview,
                answers,
                answer_review_checkpoint,
                settled_turns,
                generation_prompts,
            } = serde_json::from_slice(&data)?;
            let targets = match targets {
                Some(targets) => targets,
                None => {
                    // A raw historical Spec is not a discovery or approval checkpoint.
                    // Even a genuine digest cannot grant a recovered draft access to it.
                    if interview.is_some()
                        || !generation_prompts.is_empty()
                        || !dependencies.dependency_candidates.is_empty()
                        || !dependencies.dependency_plan.is_empty()
                    {
                        return Err(ForgeError::DependencyReviewRequired);
                    }
                    crate::forge::interview::check_dependency_authority(None, &spec)?;
                    // A legacy workflow has no canonical ID. Its full-record fingerprint is
                    // used only to select that exact recovery source, never a library object.
                    // Refuse ambiguous duplicate records rather than assigning by position.
                    let mut targets = BTreeMap::new();
                    for workflow in &mut spec.workflows {
                        let digest = blake3::hash(&serde_json::to_vec(workflow)?);
                        let key = format!("recovered-{digest}");
                        if targets.contains_key(&key) {
                            return Err(ForgeError::InvalidSpec {
                                detail: "ambiguous legacy workflow records".into(),
                            });
                        }
                        workflow.id = key.clone();
                        for stage in &mut workflow.stages {
                            stage.profile_id = None;
                        }
                        targets.insert(key, TemplateBinding::Unverified);
                    }
                    targets
                }
            };
            Ok(Some(ForgeDraft {
                spec,
                targets,
                dependencies,
                interview,
                answers,
                answer_review_checkpoint,
                settled_turns,
                generation_prompts,
            }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ForgeError::InvalidSpec {
            detail: e.to_string(),
        }),
    }
}

/// Called only after checking that the task belongs to Forge. Publishing a
/// conversation requires its interview or template to have been seeded first.
/// Standalone authoring tasks, in contrast, may legitimately be uninitialized.
pub(crate) fn load_authoring_checkpoint(
    task_dir: &Utf8Path,
) -> Result<Option<ForgeDraft>, ForgeError> {
    let draft = load_draft(task_dir)?;
    if draft.is_none() {
        match std::fs::symlink_metadata(task_dir.join("authoring/conversation.json")) {
            Ok(_) => return Err(ForgeError::DraftMissing),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => {
                return Err(ForgeError::InvalidSpec {
                    detail: e.to_string(),
                });
            }
        }
    }
    Ok(draft)
}

pub(crate) fn checkpoint(task_dir: &Utf8Path, draft: &mut ForgeDraft) -> Result<(), ForgeError> {
    replace_checkpoint(task_dir, draft, |_| Ok(()))
}

pub(crate) fn checkpoint_checked(
    task_dir: &Utf8Path,
    draft: &mut ForgeDraft,
    validate: impl FnOnce(&ForgeDraft) -> Result<(), ForgeError>,
) -> Result<(), ForgeError> {
    // Do not let an intervening save/turn invalidate the base of a publication
    // that still needs its binding checkpoint. Completed receipts are harmless.
    if let Some(pending) =
        FirstPublication::load(task_dir).map_err(|e| ForgeError::InvalidSpec {
            detail: e.to_string(),
        })?
        && pending.spec.revision >= draft.spec.revision
    {
        return Err(ForgeError::TargetUnavailable {
            workflow: pending.workflow_id,
        });
    }
    replace_checkpoint(task_dir, draft, validate)
}

fn replace_checkpoint(
    task_dir: &Utf8Path,
    draft: &mut ForgeDraft,
    validate: impl FnOnce(&ForgeDraft) -> Result<(), ForgeError>,
) -> Result<(), ForgeError> {
    for workflow in &draft.spec.workflows {
        workflow.validate_groups()?;
    }
    draft.spec.revision =
        draft
            .spec
            .revision
            .checked_add(1)
            .ok_or_else(|| ForgeError::InvalidSpec {
                detail: "draft revision exhausted".into(),
            })?;
    validate(draft)?;
    crate::storage::write_json(&spec_archive_path(task_dir), draft).map_err(|e| {
        ForgeError::InvalidSpec {
            detail: e.to_string(),
        }
    })
}

pub fn load_spec_archive(task_dir: &Utf8Path) -> Result<Option<ForgeSpec>, ForgeError> {
    Ok(load_draft(task_dir)?.map(|d| d.spec))
}

#[cfg(test)]
fn save_spec_archive(task_dir: &Utf8Path, spec: &ForgeSpec) -> Result<(), ForgeError> {
    checkpoint(
        task_dir,
        &mut ForgeDraft {
            spec: spec.clone(),
            dependencies: Default::default(),
            targets: Default::default(),
            interview: None,
            answers: Vec::new(),
            answer_review_checkpoint: None,
            settled_turns: Default::default(),
            generation_prompts: Default::default(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::spec::{ForgeStage, ForgeWorkflow, OnFailure, StageOutputKind, StageRole};

    fn sample_spec() -> ForgeSpec {
        ForgeSpec {
            revision: 0,
            spec_version: crate::forge::SPEC_VERSION.to_string(),
            name: Some("样本".to_string()),
            intent: "意图".to_string(),
            source_skills: vec![],
            workflows: vec![ForgeWorkflow {
                id: String::new(),
                parallel_groups: vec![],
                name: "样本".to_string(),
                stages: vec![ForgeStage {
                    dependencies: Vec::new(),
                    id: Some("s1".to_string()),
                    role: StageRole::Dev,

                    role_definition: None,

                    profile_id: None,
                    goal: "<输入>a\n<产出>b\n<边界>c\n<验收>d".into(),
                    artifact: None,
                    output_kind: StageOutputKind::None,
                    schema_hint: None,
                    success_condition: None,
                    on_failure: OnFailure::Retry,
                    manual_check: false,
                }],
            }],
            open_questions: vec![],
        }
    }

    #[test]
    fn archive_round_trip_in_task_dir() {
        let temp = tempfile::tempdir().unwrap();
        let task_dir = camino::Utf8Path::from_path(temp.path()).unwrap();
        // 未写入时读为 None。
        assert!(load_spec_archive(task_dir).unwrap().is_none());
        let spec = sample_spec();
        save_spec_archive(task_dir, &spec).unwrap();
        let loaded = load_spec_archive(task_dir).unwrap().expect("archived");
        assert_eq!(loaded.intent, spec.intent);
        assert_eq!(loaded.workflows[0].stages[0].id.as_deref(), Some("s1"));
        // 覆写后读新值（每轮变更原子替换）。
        let mut revised = spec.clone();
        revised.intent = "新意图".to_string();
        save_spec_archive(task_dir, &revised).unwrap();
        let loaded = load_spec_archive(task_dir).unwrap().unwrap();
        assert_eq!(loaded.intent, "新意图");
    }

    #[test]
    fn corrupt_archive_reports_invalid_spec() {
        let temp = tempfile::tempdir().unwrap();
        let task_dir = camino::Utf8Path::from_path(temp.path()).unwrap();
        save_spec_archive(task_dir, &sample_spec()).unwrap();
        std::fs::write(spec_archive_path(task_dir).as_std_path(), "{ broken").unwrap();
        let error = load_spec_archive(task_dir).unwrap_err();
        assert_eq!(error.code(), "forge/invalid-spec");
    }
}
