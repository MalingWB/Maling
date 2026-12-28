//! New conversations review a business plan before authoring the first workflow.
//! The archive owns the approval; neither a model delta nor a submitted Spec can grant it.
use super::{
    App, ForgeDraft, ForgeError, ForgeSpec, check_forge_revision, initial_forge_spec_baseline,
    load_authoring_checkpoint,
};
use crate::forge::{
    archive::{ForgeDependencies, ForgeInterview},
    interview::SpecDelta,
    spec::MAX_STAGES_PER_WORKFLOW,
};
use crate::workflow_dependency::{
    DependencyAction, DependencyCandidate, DependencyDecision, DependencyError, WorkflowDependency,
    resources, validate_dependencies,
};
use anyhow::{Result, ensure};
use std::collections::BTreeMap;

/// Longest question / answer text accepted for a recorded decision on an open question.
pub(crate) const MAX_ANSWER_QUESTION_CHARS: usize = 2_000;
pub(crate) const MAX_ANSWER_CHARS: usize = 8_000;

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgePreview {
    #[serde(flatten)]
    pub spec: ForgeSpec,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consensus: Option<String>,
    /// Decisions the user recorded on open questions, newest per question; the preview's
    /// `open_questions` never contains a decided one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answered_questions: Vec<crate::forge::archive::ForgeAnswer>,
    pub answer_review_required: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependency_candidates: Vec<DependencyCandidate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependency_plan: Vec<DependencyDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<super::ForgeErrorVm>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_repair_prompt: Option<String>,
    /// Per-member publication projection, keyed by workflow id. Archive facts and
    /// the first-publication receipt only; never a template-library existence check.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub publications: BTreeMap<String, ForgeMemberPublication>,
}

/// 只读投影：本成员当前这一版草稿的发布事实。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeMemberPublication {
    /// `published`：本版草稿内容与最近一次成功发布的成员指纹一致。
    /// `modified`：发布过，但当前草稿又改了；本版未发布，不得提供运行入口。
    /// `pending`：首次发布回执未收口，半发布现场，不得当作已发布。
    /// `unverified`：旧档绑定证据不足（无作者态指纹），可读不可写。
    /// `unpublished`：从未在本会话发布（含源模板反投影的绑定）。
    pub state: ForgePublicationState,
    /// The committed template id for `published`/`modified` members (the copy target).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trial: Option<super::ForgeTrialInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForgePublicationState {
    Published,
    Modified,
    Pending,
    Unverified,
    Unpublished,
}

impl ForgePreview {
    /// `pending_receipt`：尚未收口的首次发布回执所在的工作流 ID。同一锁内读取，
    /// 与存档一致地投影；`None` 表示没有待收口回执。
    ///
    pub(super) fn with_publications(
        draft: ForgeDraft,
        pending_receipt: Option<&str>,
        diagnostics: Option<Vec<super::ForgeErrorVm>>,
        draft_repair_prompt: Option<String>,
    ) -> Self {
        use crate::forge::archive::{MemberPublication, TemplateBinding};
        let pending = pending_receipt.unwrap_or_default();
        let answer_review_required = draft.answer_review_required();
        let mut publications = BTreeMap::new();
        for workflow in &draft.spec.workflows {
            let (state, template_id, trial) = if !pending.is_empty()
                && pending == workflow.id.as_str()
            {
                (ForgePublicationState::Pending, None, None)
            } else {
                match draft.targets.get(&workflow.id) {
                    Some(TemplateBinding::Bound {
                        authoring_etag: None,
                        ..
                    })
                    | Some(TemplateBinding::Unverified) => {
                        (ForgePublicationState::Unverified, None, None)
                    }
                    Some(TemplateBinding::Bound {
                        authoring_etag: Some(_),
                        publication: Some(MemberPublication::Source),
                        ..
                    }) => (ForgePublicationState::Unpublished, None, None),
                    Some(TemplateBinding::Bound {
                        template_id,
                        publication: Some(MemberPublication::Published { digest, trial }),
                        ..
                    }) => {
                        let current = crate::forge::archive::member_publication_digest(workflow);
                        if trial.template_id != *template_id {
                            (ForgePublicationState::Unverified, None, None)
                        } else if current == *digest {
                            (
                                ForgePublicationState::Published,
                                Some(template_id.clone()),
                                Some(trial.clone()),
                            )
                        } else {
                            (
                                ForgePublicationState::Modified,
                                Some(template_id.clone()),
                                None,
                            )
                        }
                    }
                    Some(TemplateBinding::Bound {
                        publication: None, ..
                    }) => (ForgePublicationState::Unverified, None, None),
                    None => (ForgePublicationState::Unpublished, None, None),
                }
            };
            publications.insert(
                workflow.id.clone(),
                ForgeMemberPublication {
                    state,
                    template_id,
                    trial: trial.filter(|_| !answer_review_required),
                },
            );
        }
        Self {
            spec: draft.spec,
            consensus: draft
                .interview
                .as_ref()
                .map(|review| review.consensus.clone()),
            answered_questions: draft.answers,
            answer_review_required,
            dependency_candidates: draft.dependencies.dependency_candidates,
            dependency_plan: draft.dependencies.dependency_plan,
            publications,
            diagnostics,
            draft_repair_prompt,
        }
    }
}

pub(super) fn prompt_key(prompt_id: &str) -> String {
    blake3::hash(prompt_id.as_bytes()).to_hex().to_string()
}

type StageBindings = BTreeMap<String, Vec<WorkflowDependency>>;

/// Decisions refer to a frozen candidate by ID, never by display name, path or a
/// model-supplied digest. Suggestions can be partial; approvals cannot.
fn bindings(
    candidates: &[DependencyCandidate],
    decisions: &[DependencyDecision],
    complete: bool,
    stage_limit: usize,
) -> Result<StageBindings, ForgeError> {
    use ForgeError::DependencyReviewRequired as invalid;
    if decisions.len() > candidates.len().saturating_mul(stage_limit.max(1)) {
        return Err(invalid);
    }
    let by_id: BTreeMap<_, _> = candidates.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut actions = BTreeMap::new();
    let mut stages = StageBindings::new();
    for decision in decisions {
        let id = decision.candidate_id.as_str();
        let candidate = by_id.get(id).ok_or(invalid)?;
        let binding = decision.binding(candidate).map_err(|_| invalid)?;
        if let Some(previous) = actions.insert(id, decision.action)
            && (previous != decision.action || binding.is_none())
        {
            return Err(invalid);
        }
        if let Some(dependency) = binding {
            let stage = decision.stage_id.as_deref().ok_or(invalid)?;
            stages.entry(stage.to_owned()).or_default().push(dependency);
        }
    }
    if by_id.len() != candidates.len()
        || stages.len() > stage_limit
        || (complete && actions.len() != candidates.len())
    {
        return Err(invalid);
    }
    for dependencies in stages.values() {
        validate_dependencies(dependencies).map_err(|_| invalid)?;
    }
    Ok(stages)
}

/// Called only on explicit review or the single generation turn approved by it.
/// Never apply a stored plan during an ordinary edit, even if an old ID reappears.
pub(super) fn install_bindings(spec: &mut ForgeSpec, mut bindings: StageBindings) -> Result<()> {
    for stage in spec.workflows.iter_mut().flat_map(|w| &mut w.stages) {
        stage.dependencies = stage
            .id
            .as_deref()
            .and_then(|id| bindings.remove(id))
            .unwrap_or_default();
    }
    ensure!(bindings.is_empty(), ForgeError::DependencyReviewRequired);
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InternalizedSource<'a> {
    candidate_id: &'a str,
    content: String,
}

impl App {
    pub(super) fn project_forge_preview(
        &self,
        draft: ForgeDraft,
        pending: Option<&str>,
    ) -> Result<ForgePreview> {
        if draft.interview.is_some() {
            return Ok(ForgePreview::with_publications(draft, pending, None, None));
        }
        // Unbound generation never opens the library. Resolve typed contracts only on
        // bound workers, sharing one read-only snapshot across eligible members.
        let store = std::cell::OnceCell::new();
        let mut sources = BTreeMap::new();
        for w in &draft.spec.workflows {
            let binding = draft.targets.get(&w.id);
            if let Some(crate::forge::archive::TemplateBinding::Bound {
                bound_stage_ids,
                authoring_etag: Some(_),
                ..
            }) = binding
                && w.stages.iter().any(|s| {
                    s.output_kind == crate::forge::spec::StageOutputKind::Json
                        && s.id.as_ref().is_some_and(|id| {
                            bound_stage_ids.as_ref().is_none_or(|ids| ids.contains(id))
                        })
                })
            {
                let library = store.get_or_init(|| self.read_workflow_templates());
                if let Ok(library) = library
                    && let Ok(Some(source)) = self.resolve_forge_binding(library, binding, &w.id)
                {
                    sources.insert(w.id.as_str(), &source.workflow);
                }
            }
        }
        let errors = draft.spec.first_generation_diagnostics(|w, s| {
            crate::forge::project::retained_json_worker(sources.get(w.id.as_str()).copied(), s)
        });
        let prompt = (!errors.is_empty())
            .then(|| self.render_forge_repair_prompt(&errors, None))
            .transpose()?;
        let diagnostics = errors.iter().map(super::ForgeErrorVm::from).collect();
        Ok(ForgePreview::with_publications(
            draft,
            pending,
            Some(diagnostics),
            prompt,
        ))
    }

    pub(crate) fn seed_forge_interview(
        &self,
        task_id: &str,
        candidates: Vec<DependencyCandidate>,
    ) -> Result<()> {
        let _lock = self.forge_write_lock(task_id)?;
        let dir = self.forge_task_dir(task_id)?;
        check_forge_revision(0, load_authoring_checkpoint(&dir)?.as_ref())?;
        let mut spec = initial_forge_spec_baseline();
        spec.workflows.clear();
        let mut draft = ForgeDraft {
            spec,
            dependencies: ForgeDependencies {
                dependency_candidates: candidates,
                ..Default::default()
            },
            interview: Some(ForgeInterview::default()),
            answers: Vec::new(),
            answer_review_checkpoint: None,
            targets: Default::default(),
            settled_turns: Default::default(),
            generation_prompts: Default::default(),
        };
        // The creator still owns publication and rollback. Do not update title/search here.
        crate::forge::archive::checkpoint(&dir, &mut draft)?;
        Ok(())
    }

    pub fn forge_confirm_generation(
        &self,
        task_id: &str,
        task_uuid: &str,
        revision: u64,
        prompt_id: &str,
    ) -> Result<ForgePreview> {
        self.forge_confirm_generation_with_dependencies(
            task_id,
            task_uuid,
            revision,
            prompt_id,
            vec![],
        )
    }

    pub fn forge_confirm_generation_with_dependencies(
        &self,
        task_id: &str,
        task_uuid: &str,
        revision: u64,
        prompt_id: &str,
        decisions: Vec<DependencyDecision>,
    ) -> Result<ForgePreview> {
        self.approve_forge_dependencies(task_id, task_uuid, revision, Some(prompt_id), decisions)
    }

    pub fn forge_review_dependencies(
        &self,
        task_id: &str,
        task_uuid: &str,
        revision: u64,
        decisions: Vec<DependencyDecision>,
    ) -> Result<ForgePreview> {
        self.approve_forge_dependencies(task_id, task_uuid, revision, None, decisions)
    }

    /// Records the user's decisions on open questions (「采用推荐」/ custom answers). A decided
    /// question leaves the spec's open list in this same checkpoint — the UI shows it resolved at
    /// once and no later reply can bring it back — and the next baseline carries the decisions so
    /// the model folds them into the consensus.
    pub fn forge_record_answers(
        &self,
        task_id: &str,
        task_uuid: &str,
        revision: u64,
        answers: Vec<crate::forge::archive::ForgeAnswer>,
    ) -> Result<ForgePreview> {
        use crate::forge::archive::{ForgeAnswer, question_key};
        let valid = |answer: &ForgeAnswer| {
            let text = |value: &str, max: usize| {
                !value.trim().is_empty()
                    && value.chars().count() <= max
                    && !value.chars().any(char::is_control)
            };
            text(&answer.question, MAX_ANSWER_QUESTION_CHARS)
                && text(&answer.answer, MAX_ANSWER_CHARS)
        };
        for answer in &answers {
            ensure!(
                valid(answer),
                ForgeError::InvalidAnswer {
                    question: answer.question.chars().take(80).collect(),
                }
            );
        }
        let guard = self.forge_write_lock(task_id)?;
        let dir = self.forge_instance_dir(task_id, Some(task_uuid))?;
        let mut draft = load_authoring_checkpoint(&dir)?.ok_or(ForgeError::ConfirmationRequired)?;
        check_forge_revision(revision, Some(&draft))?;
        // Only questions that are open right now can be decided; a stale card's answer is no fact.
        let open: std::collections::BTreeSet<String> = draft
            .spec
            .open_questions
            .iter()
            .map(|question| question_key(&question.question))
            .collect();
        for answer in answers {
            if !open.contains(&question_key(&answer.question)) {
                continue;
            }
            match draft
                .answers
                .iter_mut()
                .find(|known| question_key(&known.question) == question_key(&answer.question))
            {
                Some(known) => *known = answer,
                None => draft.answers.push(answer),
            }
        }
        let answers = std::mem::take(&mut draft.answers);
        crate::forge::archive::drop_answered_questions(&mut draft.spec.open_questions, &answers);
        draft.answers = answers;
        self.checkpoint_forge_draft(&dir, &mut draft)?;
        drop(guard);
        self.project_forge_preview(draft, None)
    }

    /// Explicitly attest to the decisions on the definition the user actually opened.
    /// No message, acknowledgement or successful delta calls this command.
    pub fn forge_review_answer_definition(
        &self,
        task_id: &str,
        task_uuid: &str,
        revision: u64,
    ) -> Result<ForgePreview> {
        let guard = self.forge_write_lock(task_id)?;
        let dir = self.forge_instance_dir(task_id, Some(task_uuid))?;
        let mut draft = load_authoring_checkpoint(&dir)?.ok_or(ForgeError::DraftMissing)?;
        check_forge_revision(revision, Some(&draft))?;
        ensure!(
            draft.interview.is_none()
                && !draft.answers.is_empty()
                && !draft.spec.workflows.is_empty()
                && draft.spec.open_questions.is_empty(),
            ForgeError::AnswerReviewRequired
        );
        draft.answer_review_checkpoint = revision.checked_add(1);
        self.checkpoint_forge_draft(&dir, &mut draft)?;
        drop(guard);
        self.project_forge_preview(draft, None)
    }

    fn approve_forge_dependencies(
        &self,
        task_id: &str,
        task_uuid: &str,
        revision: u64,
        prompt_id: Option<&str>,
        decisions: Vec<DependencyDecision>,
    ) -> Result<ForgePreview> {
        let mut guard = self.forge_write_lock(task_id)?;
        let dir = self.forge_instance_dir(task_id, Some(task_uuid))?;
        let mut draft = load_authoring_checkpoint(&dir)?.ok_or(ForgeError::ConfirmationRequired)?;
        check_forge_revision(revision, Some(&draft))?;
        let stage_limit = if let Some(prompt) = prompt_id {
            let review = draft
                .interview
                .as_mut()
                .ok_or(ForgeError::ConfirmationRequired)?;
            ensure!(
                !prompt.trim().is_empty()
                    && !prompt.chars().any(char::is_control)
                    && prompt.len() <= 128
                    && !review.consensus.trim().is_empty()
                    && draft.spec.workflows.is_empty()
                    && draft.spec.open_questions.is_empty(),
                ForgeError::ConfirmationRequired
            );
            ensure!(
                draft.generation_prompts.insert(prompt_key(prompt)),
                ForgeError::ConfirmationRequired
            );
            review.approval = Some(crate::forge::archive::GenerationApproval {
                task_uuid: task_uuid.to_owned(),
                prompt_id: prompt.to_owned(),
                turn_key: None,
            });
            MAX_STAGES_PER_WORKFLOW
        } else {
            // An editor projection has no discovery authority. A later review cannot
            // claim to have internalized new content without a generation turn.
            ensure!(
                draft.interview.is_none() && !draft.dependencies.dependency_candidates.is_empty(),
                ForgeError::DependencyReviewRequired
            );
            ensure!(
                decisions
                    .iter()
                    .filter(|d| d.action == DependencyAction::Internalize)
                    .all(|d| draft.dependencies.dependency_plan.contains(d)),
                ForgeError::DependencyReviewRequired
            );
            draft.spec.workflows.iter().map(|w| w.stages.len()).sum()
        };
        let approved = bindings(
            &draft.dependencies.dependency_candidates,
            &decisions,
            true,
            stage_limit,
        )?;
        let retained: Vec<_> = approved
            .values()
            .flatten()
            .filter(|d| d.digest.is_some())
            .cloned()
            .collect();
        if prompt_id.is_none() {
            install_bindings(&mut draft.spec, approved)?;
        }
        draft.dependencies.dependency_plan = decisions;
        let internalize = prompt_id.is_some()
            && draft
                .dependencies
                .dependency_plan
                .iter()
                .any(|d| d.action == DependencyAction::Internalize);
        let mut prepared = None;
        // Every approval needs two more durable writes (admission and revocation),
        // even if all decisions concern external resources or there are no candidates.
        if prompt_id.is_some() || !retained.is_empty() {
            // Prepare only unreachable temporary files outside the task lock. A CAS
            // conflict or checkpoint failure drops them without publishing a locator.
            drop(guard);
            let sources = if internalize {
                self.internalized_sources(task_id, task_uuid, &draft.dependencies)?
            } else {
                vec![]
            };
            // Reserve space for both the admission and a potential revocation.
            draft.spec.revision = revision
                .checked_add(if prompt_id.is_some() { 3 } else { 1 })
                .ok_or(ForgeError::ConfirmationRequired)?;
            super::forge_baseline_payload(&draft, false, &sources)?;
            draft.spec.revision = revision;
            if !retained.is_empty() {
                prepared = Some(resources::prepare_publish_for_instance(
                    &self.paths,
                    task_id,
                    task_uuid,
                    &retained,
                )?);
            }
            guard = self.forge_write_lock(task_id)?;
            let current = self.forge_instance_dir(task_id, Some(task_uuid))?;
            check_forge_revision(revision, load_authoring_checkpoint(&current)?.as_ref())?;
        }
        let result = self.checkpoint_forge_draft(&dir, &mut draft);
        drop(guard);
        // A title projection failure follows an already durable approval. After a
        // crash here, only that approved version may be published on explicit retry;
        // compilation verifies every retained version before installing a template.
        if let Some(publication) = prepared
            && (result.is_ok()
                || matches!(
                    result
                        .as_ref()
                        .err()
                        .and_then(|e| e.downcast_ref::<ForgeError>()),
                    Some(ForgeError::TitleSyncPending)
                ))
        {
            publication.commit()?;
        }
        result?;
        self.project_forge_preview(draft, None)
    }

    pub(super) fn internalized_sources<'a>(
        &self,
        task_id: &str,
        task_uuid: &str,
        dependencies: &'a ForgeDependencies,
    ) -> Result<Vec<InternalizedSource<'a>>> {
        let mut selected: std::collections::BTreeSet<_> = dependencies
            .dependency_plan
            .iter()
            .filter(|d| d.action == DependencyAction::Internalize)
            .map(|d| d.candidate_id.as_str())
            .collect();
        if selected.is_empty() {
            return Ok(vec![]);
        }
        let read = resources::staged_reader(&self.paths, task_id, task_uuid)?;
        let mut sources = Vec::with_capacity(selected.len());
        let mut size = 0;
        for candidate in &dependencies.dependency_candidates {
            if !selected.remove(candidate.id.as_str()) {
                continue;
            }
            let bytes = read(candidate)?;
            size += bytes.len();
            ensure!(
                size <= super::FORGE_BASELINE_BYTE_BUDGET,
                ForgeError::BaselineTooLarge {
                    bytes: size,
                    budget: super::FORGE_BASELINE_BYTE_BUDGET,
                    workflows: 0,
                }
            );
            let content = String::from_utf8(bytes).map_err(|_| DependencyError::Unsupported)?;
            ensure!(
                !content.contains('\0') && !content.trim().is_empty(),
                DependencyError::Unsupported
            );
            sources.push(InternalizedSource {
                candidate_id: &candidate.id,
                content,
            });
        }
        ensure!(selected.is_empty(), ForgeError::DependencyReviewRequired);
        Ok(sources)
    }
}

pub(super) enum InterviewStep {
    Clarified,
    Generate(StageBindings),
    Edit,
}

/// Only the exact approved prompt can consume the reviewed mapping. The normal
/// merger still validates the generated workflow before bindings are installed.
pub(super) fn apply_interview(
    draft: &mut ForgeDraft,
    generation_approved: bool,
    delta: &mut SpecDelta,
) -> Result<InterviewStep> {
    let Some(review) = draft.interview.as_mut() else {
        return Ok(InterviewStep::Edit);
    };
    let spec = &mut draft.spec;
    if generation_approved {
        ensure!(
            !delta.stages.is_empty()
                && delta.workflow_name.is_none()
                && delta.workflow_id.is_none(),
            ForgeError::ConfirmationRequired
        );
        let approved = bindings(
            &draft.dependencies.dependency_candidates,
            &draft.dependencies.dependency_plan,
            true,
            MAX_STAGES_PER_WORKFLOW,
        )?;
        if !approved.is_empty() {
            // Verify the raw IDs before the delta merger can coalesce repeated
            // upserts, or the anonymous-stage allocator can supply a matching ID.
            let mut expected: std::collections::BTreeSet<_> =
                approved.keys().map(String::as_str).collect();
            for id in delta.stages.iter().filter_map(|s| s.id.as_deref()) {
                if approved.contains_key(id) {
                    ensure!(expected.remove(id), ForgeError::DependencyReviewRequired);
                }
            }
            ensure!(expected.is_empty(), ForgeError::DependencyReviewRequired);
        }
        spec.workflows = initial_forge_spec_baseline().workflows;
        if let Some(name) = &spec.name {
            spec.workflows[0].name.clone_from(name);
        }
        draft.interview = None;
        return Ok(InterviewStep::Generate(approved));
    }
    ensure!(
        delta.stages.is_empty()
            && delta.parallel_groups.is_none()
            && delta.removed_stage_ids.is_empty()
            && delta.removed_workflow_ids.is_empty()
            && delta.workflow_id.is_none()
            && delta.workflow_name.is_none(),
        ForgeError::ConfirmationRequired
    );
    let required = |text: &Option<String>| {
        text.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or(ForgeError::ConfirmationRequired)
    };
    if let Some(proposal) = delta.dependency_plan.take() {
        bindings(
            &draft.dependencies.dependency_candidates,
            &proposal,
            false,
            MAX_STAGES_PER_WORKFLOW,
        )?;
        draft.dependencies.dependency_plan = proposal;
    }
    review.consensus = required(&delta.consensus)?;
    review.approval = None;
    spec.name = Some(required(&delta.name)?);
    spec.intent = required(&delta.intent)?;
    spec.open_questions = delta
        .open_questions
        .clone()
        .ok_or(ForgeError::ConfirmationRequired)?;
    // A question the user already decided stays decided: the model's list is what it still
    // considers open, not what the archive resolved.
    crate::forge::archive::drop_answered_questions(&mut spec.open_questions, &draft.answers);
    Ok(InterviewStep::Clarified)
}
