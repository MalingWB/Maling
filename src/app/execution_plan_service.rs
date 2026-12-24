use serde::{Deserialize, Serialize};

use std::fs;

use crate::config::ConversationAutoConfig;
use crate::dsl::{NodeDsl, WorkflowDsl, validate_authoring_workflow, validate_workflow_snapshot};
use crate::execution_plan::{
    ExecutionPlanError, ExecutionPlanPayload, ExecutionPlanPreflight, ExecutionPlanRunMode,
    ExecutionPlanSaveCommand, ExecutionPlanSaveResult, ExecutionPlanSnapshot, ExecutionPlanTarget,
    ExecutionPlanTargetResult, ExecutionPlanView, NextPublication, OperationCommit, OperationPhase,
    PlanResult, WorkflowAuthoringDraft, affected_node_ids, authoring_lock_key,
    compile_auto_workflow, current_guard, current_run_editable, evaluate_current_workflow,
    load_current, outcome_label, payload_eq, publish_revision_checked, read_authoring_revision,
    read_operation_commit, read_run_state, status_label, try_acquire_plan_write,
    validate_operation_id, workflow_from_snapshot, write_operation_commit,
};
use crate::runtime::RunState;
use crate::storage::{read_json, write_json};
use crate::workflow_model_binding::{
    TaskAuthoringWorkflow, WorkflowModelBindingError, WorkflowModelBindings,
    migrate_authoring_workflow, validate_and_inject,
};

use super::App;

const OPERATION_SCHEMA_VERSION: u32 = 2;

/// Only a rerun with no task settings depends on the project default.
#[derive(Clone, Copy)]
pub(super) enum AutoSource {
    Task,
    Project(u64),
    Explicit,
    Scheduled,
}

pub(super) fn ensure_execution_launches(
    diagnostics: &crate::workflow_model_binding::CheckedDiagnostics,
) -> PlanResult<()> {
    if let Some(id) = diagnostics.stale_launch() {
        return Err(ExecutionPlanError::new(
            crate::execution_plan::error::AGENT_IDENTITY_CHANGED,
            serde_json::json!({ "agentId": id.as_str() }),
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StagedCurrent {
    run_mode: ExecutionPlanRunMode,
    payload: ExecutionPlanPayload,
    // Process-local only. A recovered stage is revalidated from the original request.
    #[serde(skip)]
    diagnostics: Option<crate::workflow_model_binding::CheckedDiagnostics>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StagedNext {
    workflow: Option<WorkflowAuthoringDraft>,
    auto_config: Option<ConversationAutoConfig>,
}

impl App {
    pub fn get_conversation_execution_plan(
        &self,
        project_id: &str,
        task_id: &str,
        task_uuid: &str,
        run_id: &str,
    ) -> PlanResult<ExecutionPlanView> {
        let run = self.ensure_plan_locator(project_id, task_id, task_uuid, run_id)?;
        self.execution_plan_view(&run)
    }

    pub fn preflight_conversation_execution_plan_save(
        &self,
        command: &ExecutionPlanSaveCommand,
    ) -> PlanResult<ExecutionPlanPreflight> {
        let run = self.ensure_plan_command_locator(command)?;
        let snapshot = self.load_command_snapshot(command)?;
        let next = self.staged_next(command, None)?;
        self.preflight_for(&run, &snapshot, command, next.as_ref(), None)
            .map(|(view, _)| view)
    }

    pub fn save_conversation_execution_plan(
        &self,
        command: &ExecutionPlanSaveCommand,
    ) -> PlanResult<ExecutionPlanSaveResult> {
        let run = self.ensure_plan_command_locator(command)?;
        let prepare = || {
            let snapshot = self.load_command_snapshot(command)?;
            let next = self.staged_next(command, None)?;
            let (preflight, current) =
                self.preflight_for(&run, &snapshot, command, next.as_ref(), None)?;
            Ok::<_, ExecutionPlanError>((snapshot, next, preflight, current))
        };
        // Do not pin an open journal inside a deletable task during fresh
        // Agent selection. A concurrent winner still takes precedence over
        // our speculative preflight, including any stale validation error.
        let mut prepared = None;
        let _operation = if let Some(id) = command.operation_id.as_deref() {
            validate_operation_id(id)?;
            if read_operation_commit(&self.paths, &command.task_id, &command.run_id, id)?.is_none()
            {
                prepared = Some(prepare());
            }
            let lock =
                self.lock_operation(&command.task_id, &command.task_uuid, &command.run_id, id)?;
            if let Some(commit) =
                read_operation_commit(&self.paths, &command.task_id, &command.run_id, id)?
            {
                let saved = self.read_operation_command(&command.task_id, &command.run_id, id)?;
                if !json_eq(&saved, command) {
                    return Err(operation_error(id, "request-mismatch"));
                }
                return self.resume_operation(command, id, commit, &run);
            }
            Some(lock)
        } else {
            if command.target == ExecutionPlanTarget::CurrentAndNext {
                return Err(ExecutionPlanError::new(
                    crate::execution_plan::error::VALIDATION_FAILED,
                    serde_json::json!({ "field": "operationId" }),
                ));
            }
            None
        };
        let (snapshot, staged_next, preflight, staged_current) =
            prepared.unwrap_or_else(prepare)?;
        if let Some(blocking) = preflight.blocking.first() {
            return Err(blocking.clone());
        }
        if let Some(operation_id) = command.operation_id.as_deref() {
            let _task = self.pin_plan_instance(command)?;
            self.write_operation_stage(command, operation_id, &staged_current, &staged_next)?;
            let target_plan = snapshot
                .plan_revision
                .saturating_add(u64::from(command.target.includes_current()));
            self.write_operation_phase(
                command,
                OperationPhase::Staged,
                target_plan,
                preflight.authoring_revision,
                None,
            )?;
        }

        let mut targets = Vec::new();
        let mut plan_revision = snapshot.plan_revision;
        let mut authoring_revision = preflight.authoring_revision;
        if command.target.includes_current() {
            match self.commit_current(command, staged_current.as_ref()) {
                Ok(published) => {
                    plan_revision = published.plan_revision;
                    targets.push(target_ok(
                        ExecutionPlanTarget::Current,
                        Some(plan_revision),
                        None,
                    ));
                    self.mark_operation(
                        command,
                        OperationPhase::CurrentPublished,
                        plan_revision,
                        authoring_revision,
                    )?;
                }
                Err(error) => {
                    targets.push(ExecutionPlanTargetResult {
                        target: ExecutionPlanTarget::Current,
                        committed: false,
                        plan_revision: None,
                        authoring_revision: None,
                        error: Some(error.clone()),
                    });
                    if command.target.includes_next() {
                        targets.push(ExecutionPlanTargetResult {
                            target: ExecutionPlanTarget::Next,
                            committed: false,
                            plan_revision: None,
                            authoring_revision: None,
                            error: Some(ExecutionPlanError::new(
                                crate::execution_plan::error::PARTIAL_COMMIT,
                                serde_json::json!({ "reason": "current-failed" }),
                            )),
                        });
                        return Ok(self.save_result(
                            command,
                            false,
                            plan_revision,
                            authoring_revision,
                            targets,
                        )?);
                    }
                    return Err(error);
                }
            }
        }
        if command.target.includes_next() {
            match self.commit_next(command, staged_next.as_ref(), plan_revision, None) {
                Ok(revision) => {
                    authoring_revision = revision;
                    targets.push(target_ok(
                        ExecutionPlanTarget::Next,
                        None,
                        Some(authoring_revision),
                    ));
                    self.mark_operation(
                        command,
                        OperationPhase::Committed,
                        plan_revision,
                        authoring_revision,
                    )?;
                }
                Err(error) => {
                    if command.target.includes_current() {
                        targets.push(ExecutionPlanTargetResult {
                            target: ExecutionPlanTarget::Next,
                            committed: false,
                            plan_revision: None,
                            authoring_revision: None,
                            error: Some(error),
                        });
                        return Ok(self.save_result(
                            command,
                            false,
                            plan_revision,
                            authoring_revision,
                            targets,
                        )?);
                    }
                    return Err(error);
                }
            }
        } else {
            self.mark_operation(
                command,
                OperationPhase::Committed,
                plan_revision,
                authoring_revision,
            )?;
        }
        self.save_result(command, true, plan_revision, authoring_revision, targets)
    }

    pub fn recover_conversation_execution_plan_operation(
        &self,
        project_id: &str,
        task_id: &str,
        task_uuid: &str,
        run_id: &str,
        operation_id: &str,
    ) -> PlanResult<ExecutionPlanSaveResult> {
        validate_operation_id(operation_id)?;
        let run = self.ensure_plan_locator(project_id, task_id, task_uuid, run_id)?;
        let _operation = self.lock_operation(task_id, task_uuid, run_id, operation_id)?;
        let commit = read_operation_commit(&self.paths, task_id, run_id, operation_id)?
            .ok_or_else(|| operation_error(operation_id, "operation-missing"))?;
        let command = self.read_operation_command(task_id, run_id, operation_id)?;
        if command.project_id != project_id
            || command.task_id != task_id
            || command.task_uuid != task_uuid
            || command.run_id != run_id
            || command.operation_id.as_deref() != Some(operation_id)
        {
            return Err(operation_error(operation_id, "request-mismatch"));
        }
        self.resume_operation(&command, operation_id, commit, &run)
    }

    // Serialize only replays of this journal. Atomic JSON replacement changes
    // the file identity, so the lock must live on a separate stable file.
    fn lock_operation(
        &self,
        task_id: &str,
        task_uuid: &str,
        run_id: &str,
        id: &str,
    ) -> PlanResult<fs::File> {
        let task = crate::execution_plan::acquire_dispatch_read(&authoring_lock_key(
            &self.paths.project_id,
            task_id,
        ))?;
        self.ensure_plan_locator(&self.paths.project_id, task_id, task_uuid, run_id)?;
        let dir = self.paths.execution_plan_operation_dir(task_id, run_id, id);
        let acquire = || -> std::io::Result<fs::File> {
            fs::create_dir_all(&dir)?;
            let file = fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join("operation.lock"))?;
            // An identical operation can be waiting on diagnostics. Do not
            // retain the task guard while waiting for its journal.
            drop(task);
            file.lock()?;
            Ok(file)
        };
        let lock = acquire().map_err(|error| ExecutionPlanError::new(
            crate::execution_plan::error::RECOVERY_REQUIRED,
            serde_json::json!({ "operationId": id, "reason": "operation-lock", "detail": error.to_string() }),
        ))?;
        self.ensure_plan_locator(&self.paths.project_id, task_id, task_uuid, run_id)?;
        Ok(lock)
    }

    fn resume_operation(
        &self,
        command: &ExecutionPlanSaveCommand,
        id: &str,
        commit: OperationCommit,
        run: &RunState,
    ) -> PlanResult<ExecutionPlanSaveResult> {
        let current = command.target.includes_current();
        let next = command.target.includes_next();
        let valid_phase = match commit.phase {
            OperationPhase::Staged => !commit.current_committed && !commit.next_committed,
            OperationPhase::CurrentPublished => {
                current && commit.current_committed && !commit.next_committed
            }
            OperationPhase::PublishingNext => {
                next && commit.current_committed == current
                    && !commit.next_committed
                    && commit.authoring_revision
                        == command.expected_authoring_revision.saturating_add(1)
            }
            OperationPhase::Committed => {
                commit.current_committed == current && commit.next_committed == next
            }
        };
        if !valid_phase
            || (commit.phase == OperationPhase::PublishingNext) != commit.next_publication.is_some()
            || commit.schema_version != OPERATION_SCHEMA_VERSION
            || commit.operation_id != id
            || (current && commit.plan_revision != command.expected_plan_revision.saturating_add(1))
        {
            return Err(operation_error(id, "invalid-commit"));
        }
        if commit.phase == OperationPhase::Committed {
            return self.committed_operation_result(
                command,
                commit.plan_revision,
                commit.authoring_revision,
            );
        }

        let staged_next = if next {
            let saved = self
                .read_staged_next(&command.task_id, &command.run_id, id)?
                .ok_or_else(|| operation_error(id, "staged-next-missing"))?;
            let source = saved.workflow.as_ref().map(|draft| &draft.workflow);
            let expected = self.staged_next(command, source)?;
            if !expected
                .as_ref()
                .is_some_and(|value| json_eq(&saved, value))
            {
                return Err(operation_error(id, "staged-next-changed"));
            }
            Some(saved)
        } else {
            None
        };
        if current {
            let staged = self
                .read_staged_current(&command.task_id, &command.run_id, id)?
                .ok_or_else(|| operation_error(id, "staged-current-missing"))?;
            let snapshot = self.load_command_snapshot(command)?;
            if !commit.current_committed && snapshot.plan_revision == command.expected_plan_revision
            {
                // Rebuild process-local launch checks only for an unpublished target.
                let (preflight, fresh) = self.preflight_for(
                    run,
                    &snapshot,
                    command,
                    staged_next.as_ref(),
                    Some(&staged.payload),
                )?;
                if let Some(error) = preflight.blocking.first() {
                    return Err(error.clone());
                }
                if !fresh.as_ref().is_some_and(|value| {
                    value.run_mode == staged.run_mode && payload_eq(&value.payload, &staged.payload)
                }) {
                    return Err(operation_error(id, "staged-workflow-changed"));
                }
                self.commit_current(command, fresh.as_ref())?;
            } else if snapshot.plan_revision != commit.plan_revision
                || snapshot.run_mode != staged.run_mode
                || snapshot.source_authoring_revision != command.expected_authoring_revision
                || !payload_eq(&snapshot.payload, &staged.payload)
            {
                return Err(operation_error(id, "plan-moved"));
            }
            if !commit.current_committed && next {
                self.mark_operation(
                    command,
                    OperationPhase::CurrentPublished,
                    commit.plan_revision,
                    commit.authoring_revision,
                )?;
            }
        }
        let authoring_revision = if next {
            self.commit_next(
                command,
                staged_next.as_ref(),
                commit.plan_revision,
                commit.next_publication.as_ref(),
            )?
        } else {
            commit.authoring_revision
        };
        self.mark_operation(
            command,
            OperationPhase::Committed,
            commit.plan_revision,
            authoring_revision,
        )?;
        self.committed_operation_result(command, commit.plan_revision, authoring_revision)
    }
}

impl App {
    fn execution_plan_view(&self, run: &RunState) -> PlanResult<ExecutionPlanView> {
        let snapshot = load_current(&self.paths, &run.task_id, &run.id)?;
        let run_mode = self.effective_run_mode(&run.task_id, &snapshot);
        let (current_workflow, current_bindings, mut current_auto) =
            payload_view(&snapshot.payload);
        let (next_workflow, next_bindings, next_auto, authoring_revision) =
            self.next_authoring(run_mode, &run.task_id)?;
        let diverged = self.plans_diverged(
            run_mode,
            &snapshot,
            next_workflow.as_ref(),
            &next_bindings,
            next_auto.as_ref(),
        );
        // A workflow-only snapshot proves the AUTO settings only when the
        // executable projection agrees. Never show newer permissions as live.
        if !diverged && run_mode == ExecutionPlanRunMode::Auto && current_auto.is_none() {
            current_auto = next_auto.clone();
        }
        Ok(ExecutionPlanView {
            project_id: self.paths.project_id.clone(),
            task_id: run.task_id.clone(),
            task_uuid: run.task_uuid.clone().unwrap_or_else(|| run.task_id.clone()),
            run_id: run.id.clone(),
            run_mode: run_mode.as_str().to_string(),
            run_status: status_label(run.status).to_string(),
            run_outcome: run.outcome.map(outcome_label).map(str::to_string),
            plan_revision: snapshot.plan_revision,
            authoring_revision,
            execution_revision: run.execution.revision,
            current_editable: !run.is_sealed() && current_run_editable(run.status, run.outcome),
            diverged,
            current_round: run.current_round.clone(),
            current_node: run.current_node.clone(),
            current_attempt: run.current_attempt.clone(),
            current_workflow,
            current_model_bindings: current_bindings,
            current_auto_config: current_auto,
            next_workflow,
            next_model_bindings: next_bindings,
            next_auto_config: next_auto,
        })
    }

    fn preflight_dependencies(&self, run: &RunState, workflow: &WorkflowDsl) -> PlanResult<()> {
        crate::workflow_dependency::execution::preflight_snapshot(
            self,
            &run.task_id,
            Some(&run.id),
            run.worktree.as_ref().and_then(|ws| ws.graph_owner.as_ref()),
            workflow,
        )
        .map_err(|error| {
            let info = crate::runtime_error::normalize_runtime_error(&error);
            ExecutionPlanError::new(info.code.code, info.params)
        })
    }

    fn preflight_for(
        &self,
        run: &RunState,
        snapshot: &ExecutionPlanSnapshot,
        command: &ExecutionPlanSaveCommand,
        next: Option<&StagedNext>,
        replay: Option<&ExecutionPlanPayload>,
    ) -> PlanResult<(ExecutionPlanPreflight, Option<StagedCurrent>)> {
        let mut staged_current = None;
        self.recheck_command_expectations(run, snapshot, command, false)?;
        let run_mode = self.effective_run_mode(&run.task_id, snapshot);
        let mut blocking = Vec::new();
        let mut resume_identity_risks = Vec::new();
        let mut affected = Vec::new();
        if command.target.includes_current() {
            if run.is_sealed() {
                blocking.push(ExecutionPlanError::new(
                    "workflow.retry.source-sealed",
                    serde_json::json!({ "runId": run.id }),
                ));
            }
            let staged = self.staged_current(command, snapshot, next, replay);
            match staged {
                Ok(Some(staged)) => {
                    let next_workflow = workflow_from_payload(&staged.payload);
                    if let Err(error) = self.preflight_dependencies(run, &next_workflow) {
                        blocking.push(error);
                    }
                    let previous = workflow_from_snapshot(snapshot);
                    let guard = current_guard(&self.paths, &run.task_id, run)?;
                    let issues = evaluate_current_workflow(&previous, &next_workflow, &guard);
                    affected = affected_node_ids(&previous, &next_workflow);
                    for issue in issues {
                        if matches!(
                            issue.code(),
                            crate::execution_plan::error::AGENT_IDENTITY_CHANGED
                                | crate::execution_plan::error::CONTINUE_UNSUPPORTED
                        ) {
                            resume_identity_risks.push(issue.clone());
                        }
                        blocking.push(issue);
                    }
                    staged_current = Some(staged);
                }
                Ok(None) => blocking.push(missing_draft(run_mode)),
                Err(error) => blocking.push(error),
            }
        }
        if command.target.includes_next() && next.is_none() {
            blocking.push(missing_draft(run_mode));
        }
        let authoring_revision =
            self.authoring_revision_for(run_mode, &command.project_id, &command.task_id)?;
        if command.target.includes_next()
            && authoring_revision != command.expected_authoring_revision
        {
            blocking.push(ExecutionPlanError::new(
                crate::execution_plan::error::AUTHORING_CONFLICT,
                serde_json::json!({
                    "expectedAuthoringRevision": command.expected_authoring_revision,
                    "authoringRevision": authoring_revision,
                }),
            ));
        }
        if command.target.includes_current()
            && snapshot.plan_revision != command.expected_plan_revision
        {
            blocking.push(ExecutionPlanError::new(
                crate::execution_plan::error::REVISION_CONFLICT,
                serde_json::json!({
                    "expectedPlanRevision": command.expected_plan_revision,
                    "planRevision": snapshot.plan_revision,
                }),
            ));
        }
        let (next_workflow, next_bindings, next_auto, _) =
            self.next_authoring(run_mode, &run.task_id)?;
        Ok((
            ExecutionPlanPreflight {
                plan_revision: snapshot.plan_revision,
                authoring_revision,
                execution_revision: run.execution.revision,
                run_status: status_label(run.status).to_string(),
                run_outcome: run.outcome.map(outcome_label).map(str::to_string),
                current_round: run.current_round.clone(),
                current_node: run.current_node.clone(),
                current_attempt: run.current_attempt.clone(),
                current_editable: !run.is_sealed() && current_run_editable(run.status, run.outcome),
                diverged: self.plans_diverged(
                    run_mode,
                    snapshot,
                    next_workflow.as_ref(),
                    &next_bindings,
                    next_auto.as_ref(),
                ),
                blocking,
                affected_node_ids: affected,
                resume_identity_risks,
            },
            staged_current,
        ))
    }

    fn commit_current(
        &self,
        command: &ExecutionPlanSaveCommand,
        staged: Option<&StagedCurrent>,
    ) -> PlanResult<ExecutionPlanSnapshot> {
        let Some(staged) = staged else {
            return Err(missing_draft(ExecutionPlanRunMode::Workflow));
        };
        let executable = workflow_from_payload(&staged.payload);
        publish_revision_checked(
            &self.paths,
            &command.task_id,
            &command.run_id,
            command.expected_plan_revision,
            staged.run_mode,
            command.expected_authoring_revision,
            staged.payload.clone(),
            |previous| {
                // Deletion also requires this Run's writer. Check the original
                // generation after agent selection, inside that same boundary.
                let run = self.ensure_plan_command_locator(command)?;
                if run.is_sealed() {
                    return Err(ExecutionPlanError::new(
                        "workflow.retry.source-sealed",
                        serde_json::json!({ "runId": run.id }),
                    ));
                }
                self.recheck_locator(&run, command)?;
                let guard = current_guard(&self.paths, &command.task_id, &run)?;
                let issues = evaluate_current_workflow(
                    &workflow_from_snapshot(previous),
                    &executable,
                    &guard,
                );
                if let Some(issue) = issues.into_iter().next() {
                    return Err(issue);
                }
                ensure_execution_launches(
                    staged
                        .diagnostics
                        .as_ref()
                        .ok_or_else(|| missing_draft(staged.run_mode))?,
                )
            },
        )
    }

    fn commit_next(
        &self,
        command: &ExecutionPlanSaveCommand,
        staged: Option<&StagedNext>,
        plan_revision: u64,
        publication: Option<&NextPublication>,
    ) -> PlanResult<u64> {
        let task = &command.task_id;
        let _lock = try_acquire_plan_write(&authoring_lock_key(&self.paths.project_id, task))?;
        self.ensure_plan_command_locator(command)?;
        let _current =
            command
                .target
                .includes_current()
                .then(|| {
                    crate::execution_plan::try_acquire_dispatch_read(
                        &crate::execution_plan::lock_key(&self.paths, task, &command.run_id),
                    )
                })
                .transpose()?;
        let snapshot =
            crate::execution_plan::read_manifest_snapshot(&self.paths, task, &command.run_id)?;
        if command.target.includes_current() && snapshot.plan_revision != plan_revision {
            return Err(ExecutionPlanError::new(
                crate::execution_plan::error::REVISION_CONFLICT,
                serde_json::json!({"expectedPlanRevision":plan_revision, "planRevision":snapshot.plan_revision}),
            ));
        }
        let run_mode = self.effective_run_mode(task, &snapshot);
        let staged = staged.ok_or_else(|| missing_draft(run_mode))?;
        let auto_path = self.paths.task_auto_config_file(task);
        let stored_auto = if run_mode == ExecutionPlanRunMode::Auto {
            self.read_task_auto_config(task)?
        } else {
            None
        };
        let (mut authoring, changed_auto) = match run_mode {
            ExecutionPlanRunMode::Workflow => {
                let draft = staged
                    .workflow
                    .as_ref()
                    .ok_or_else(|| missing_draft(run_mode))?;
                (
                    TaskAuthoringWorkflow {
                        workflow: draft.workflow.clone(),
                        model_bindings: draft.model_bindings.clone(),
                    },
                    None,
                )
            }
            ExecutionPlanRunMode::Auto => {
                let mut config = staged
                    .auto_config
                    .clone()
                    .ok_or_else(|| missing_draft(run_mode))?;
                config.active_template_id = None;
                config.active_template_name = None;
                let stored_matches = stored_auto
                    .as_ref()
                    .is_some_and(|stored| json_eq(stored, &config));
                (
                    TaskAuthoringWorkflow {
                        workflow: compile_auto_workflow(Some(&config)),
                        model_bindings: WorkflowModelBindings::default(),
                    },
                    (!stored_matches).then_some(config),
                )
            }
        };
        let persisted = if let Some(frozen) = publication {
            authoring.model_bindings.clone_from(&frozen.bindings);
            self.persisted_task_authoring(task).map_err(plan_anyhow)?
        } else {
            self.prepare_task_authoring_workflow(task, &mut authoring)
                .map_err(plan_anyhow)?
        };
        let changed_workflow = !persisted.as_ref().is_some_and(|saved| {
            json_eq(&saved.workflow, &authoring.workflow)
                && json_eq(&saved.model_bindings, &authoring.model_bindings)
        });
        let changed = changed_auto.is_some() || changed_workflow;
        let revision = read_authoring_revision(&self.paths, task);
        let expected = command.expected_authoring_revision;
        // Another interrupted save can change a file without bumping its
        // revision. Only complete writes still at our original preimage.
        let displaced = if let Some(frozen) = publication {
            (changed_workflow && publication_digest(&persisted)? != frozen.previous_workflow)
                || (changed_auto.is_some()
                    && Some(publication_digest(&stored_auto)?) != frozen.previous_auto)
        } else {
            false
        };
        if revision != expected || displaced {
            if publication.is_some() && revision == expected.saturating_add(1) && !changed {
                return Ok(revision);
            }
            return Err(ExecutionPlanError::new(
                crate::execution_plan::error::AUTHORING_CONFLICT,
                serde_json::json!({ "expectedAuthoringRevision": expected, "authoringRevision": revision }),
            ));
        }
        // Only an operation that durably declared a change can repair a missing
        // revision bump after the definition already reached disk.
        if publication.is_none() {
            if !changed {
                return Ok(revision);
            }
            if command.operation_id.is_some() {
                self.write_operation_phase(
                    command,
                    OperationPhase::PublishingNext,
                    plan_revision,
                    expected.saturating_add(1),
                    Some(NextPublication {
                        bindings: authoring.model_bindings.clone(),
                        previous_workflow: publication_digest(&persisted)?,
                        previous_auto: (run_mode == ExecutionPlanRunMode::Auto)
                            .then(|| publication_digest(&stored_auto))
                            .transpose()?,
                    }),
                )?;
            }
        }
        if let Some(config) = changed_auto {
            write_json(&auto_path, &config).map_err(plan_anyhow)?;
        }
        if changed_workflow {
            write_json(&self.paths.workflow_file(task), &authoring).map_err(plan_anyhow)?;
        }
        crate::execution_plan::bump_authoring_revision(&self.paths, task)
    }

    fn staged_current(
        &self,
        command: &ExecutionPlanSaveCommand,
        snapshot: &ExecutionPlanSnapshot,
        next: Option<&StagedNext>,
        replay: Option<&ExecutionPlanPayload>,
    ) -> PlanResult<Option<StagedCurrent>> {
        if !command.target.includes_current() {
            return Ok(None);
        }
        match self.effective_run_mode(&command.task_id, snapshot) {
            ExecutionPlanRunMode::Workflow => {
                // Both targets must use the same generated execution slots.
                let prepared = next.and_then(|value| value.workflow.as_ref());
                let owned;
                let draft = if let Some(prepared) = prepared {
                    prepared
                } else if let Some(draft) = command.workflow.as_ref() {
                    let source = match replay {
                        Some(ExecutionPlanPayload::Workflow { workflow, .. }) => Some(workflow),
                        _ => None,
                    };
                    owned = prepare_workflow_draft(draft, source)?;
                    &owned
                } else {
                    return Ok(None);
                };
                let diagnostics =
                    self.workflow_diagnostics([(&draft.workflow, &draft.model_bindings)], true);
                let executable = self.inject_workflow(draft, &diagnostics)?;
                Ok(Some(StagedCurrent {
                    diagnostics: Some(diagnostics),
                    run_mode: ExecutionPlanRunMode::Workflow,
                    payload: ExecutionPlanPayload::Workflow {
                        workflow: executable,
                        model_bindings: draft.model_bindings.clone(),
                    },
                }))
            }
            ExecutionPlanRunMode::Auto => {
                let Some(config) = command.auto_config.clone() else {
                    return Ok(None);
                };
                let workflow = compile_auto_workflow(Some(&config));
                let validated =
                    validate_workflow_snapshot(workflow.clone()).map_err(plan_anyhow)?;
                let diagnostics = self
                    .workflow_diagnostics([(&workflow, &WorkflowModelBindings::default())], true);
                self.validate_agents_with_diagnostics(&validated, &diagnostics)
                    .map_err(plan_anyhow)?;
                let template_store = self.load_workflow_template_store().map_err(plan_anyhow)?;
                super::validate_ai_dynamic_allowed_workflows(&workflow, &template_store)
                    .map_err(plan_anyhow)?;
                Ok(Some(StagedCurrent {
                    diagnostics: Some(diagnostics),
                    run_mode: ExecutionPlanRunMode::Auto,
                    payload: ExecutionPlanPayload::Auto { config },
                }))
            }
        }
    }

    fn staged_next(
        &self,
        command: &ExecutionPlanSaveCommand,
        replay: Option<&WorkflowDsl>,
    ) -> PlanResult<Option<StagedNext>> {
        if !command.target.includes_next() {
            return Ok(None);
        }
        if let Some(draft) = command.workflow.as_ref() {
            let prepared = prepare_workflow_draft(draft, replay)?;
            return Ok(Some(StagedNext {
                workflow: Some(prepared),
                auto_config: command.auto_config.clone(),
            }));
        }
        if command.auto_config.is_some() {
            return Ok(Some(StagedNext {
                workflow: None,
                auto_config: command.auto_config.clone(),
            }));
        }
        Ok(None)
    }

    fn inject_workflow(
        &self,
        draft: &WorkflowAuthoringDraft,
        diagnostics: &crate::workflow_model_binding::CheckedDiagnostics,
    ) -> PlanResult<WorkflowDsl> {
        let executable = validate_and_inject(
            &draft.workflow,
            &draft.model_bindings,
            &self.config.agents,
            diagnostics,
        )
        .map_err(binding_error)?;
        let validated = validate_workflow_snapshot(executable.clone()).map_err(plan_anyhow)?;
        self.validate_agents_with_diagnostics(&validated, diagnostics)
            .map_err(plan_anyhow)?;
        diagnostics
            .ensure_current(&draft.model_bindings)
            .map_err(binding_error)?;
        Ok(executable)
    }

    fn load_command_snapshot(
        &self,
        command: &ExecutionPlanSaveCommand,
    ) -> PlanResult<ExecutionPlanSnapshot> {
        // Loading can migrate a legacy Run. Protect that write against ID
        // reuse too, and release the reader before selecting any Agent.
        let _task = self.pin_plan_instance(command)?;
        load_current(&self.paths, &command.task_id, &command.run_id)
    }

    fn pin_plan_instance(
        &self,
        command: &ExecutionPlanSaveCommand,
    ) -> PlanResult<crate::execution_plan::DispatchReadGuard> {
        let guard = crate::execution_plan::acquire_dispatch_read(&authoring_lock_key(
            &self.paths.project_id,
            &command.task_id,
        ))?;
        self.ensure_plan_command_locator(command)?;
        Ok(guard)
    }

    fn ensure_plan_command_locator(
        &self,
        command: &ExecutionPlanSaveCommand,
    ) -> PlanResult<RunState> {
        self.ensure_plan_locator(
            &command.project_id,
            &command.task_id,
            &command.task_uuid,
            &command.run_id,
        )
    }

    fn ensure_plan_locator(
        &self,
        project_id: &str,
        task_id: &str,
        task_uuid: &str,
        run_id: &str,
    ) -> PlanResult<RunState> {
        if project_id != self.paths.project_id {
            return Err(locator_conflict("projectId"));
        }
        let run = read_run_state(&self.paths, task_id, run_id)?;
        if run.task_id != task_id || run.id != run_id {
            return Err(locator_conflict("runId"));
        }
        let task = self
            .task_show(task_id)
            .map_err(|_| locator_conflict("taskUuid"))?;
        if task.id != task_id
            || task.uuid.as_deref().unwrap_or(task_id) != task_uuid
            || run
                .task_uuid
                .as_deref()
                .is_some_and(|uuid| uuid != task_uuid)
        {
            return Err(locator_conflict("taskUuid"));
        }
        Ok(run)
    }

    fn recheck_command_expectations(
        &self,
        run: &RunState,
        snapshot: &ExecutionPlanSnapshot,
        command: &ExecutionPlanSaveCommand,
        enforce_revision: bool,
    ) -> PlanResult<()> {
        self.recheck_locator(run, command)?;
        if enforce_revision
            && command.target.includes_current()
            && snapshot.plan_revision != command.expected_plan_revision
        {
            return Err(ExecutionPlanError::new(
                crate::execution_plan::error::REVISION_CONFLICT,
                serde_json::json!({
                    "expectedPlanRevision": command.expected_plan_revision,
                    "planRevision": snapshot.plan_revision,
                }),
            ));
        }
        Ok(())
    }

    fn recheck_locator(
        &self,
        run: &RunState,
        command: &ExecutionPlanSaveCommand,
    ) -> PlanResult<()> {
        if status_label(run.status) != command.expected_run_status
            || run.current_round != command.expected_current_round
            || run.current_node != command.expected_current_node
            || run.current_attempt != command.expected_current_attempt
        {
            return Err(ExecutionPlanError::new(
                crate::execution_plan::error::CURRENT_LOCATOR_CONFLICT,
                serde_json::json!({
                    "runStatus": status_label(run.status),
                    "currentRound": run.current_round,
                    "currentNode": run.current_node,
                    "currentAttempt": run.current_attempt,
                }),
            ));
        }
        Ok(())
    }

    fn authoring_revision_for(
        &self,
        _run_mode: ExecutionPlanRunMode,
        _project_id: &str,
        task_id: &str,
    ) -> PlanResult<u64> {
        Ok(read_authoring_revision(&self.paths, task_id))
    }

    pub(super) fn conversation_is_auto(&self, task_id: &str) -> bool {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModeFile {
            #[serde(default)]
            run_mode: String,
        }
        let path = self
            .paths
            .task_dir(task_id)
            .join("authoring/conversation.json");
        read_json::<ModeFile>(&path)
            .ok()
            .is_some_and(|file| file.run_mode == "auto")
    }

    fn effective_run_mode(
        &self,
        task_id: &str,
        snapshot: &ExecutionPlanSnapshot,
    ) -> ExecutionPlanRunMode {
        if self.conversation_is_auto(task_id) {
            ExecutionPlanRunMode::Auto
        } else {
            snapshot.run_mode
        }
    }

    pub(super) fn task_definition_matches(
        &self,
        task_id: &str,
        workflow: &WorkflowDsl,
        bindings: &WorkflowModelBindings,
    ) -> anyhow::Result<bool> {
        // Callers hold an admission reader. A newly replaced legacy file is
        // a conflict, never a reason to upgrade the guard or write on recheck.
        let (current, needs_migration) = self.read_task_authoring(task_id)?;
        Ok(!needs_migration
            && current.model_bindings == *bindings
            && json_eq(&current.workflow, workflow))
    }

    fn project_auto_default(&self) -> PlanResult<Option<(ConversationAutoConfig, u64)>> {
        let mut state = self.load_state().map_err(plan_anyhow)?;
        Ok(state
            .conversation_run_modes
            .remove(&self.paths.project_id)
            .and_then(|entry| {
                entry
                    .auto_config
                    .map(|config| (config, entry.authoring_revision))
            }))
    }

    pub(super) fn auto_for_run(
        &self,
        task_id: &str,
        explicit: Option<ConversationAutoConfig>,
    ) -> anyhow::Result<(ConversationAutoConfig, AutoSource)> {
        if let Some(stored) = self.read_task_auto_config(task_id)? {
            return Ok((explicit.unwrap_or(stored), AutoSource::Task));
        }
        if let Some(config) = explicit {
            return Ok((config, AutoSource::Explicit));
        }
        let (config, revision) = self
            .project_auto_default()?
            .ok_or_else(|| anyhow::anyhow!("conversation.execution-plan.not-found"))?;
        Ok((config, AutoSource::Project(revision)))
    }

    /// A save can replace the definition before the revision. Check both under
    /// the task guard, before any task projection or Run is made visible.
    pub(super) fn check_run_authoring(
        &self,
        task_id: &str,
        expected_revision: u64,
        workflow: Option<(&WorkflowDsl, &WorkflowModelBindings)>,
        auto: Option<&(ConversationAutoConfig, AutoSource)>,
    ) -> anyhow::Result<()> {
        let revision = read_authoring_revision(&self.paths, task_id);
        let matches = if let Some((raw, bindings)) = workflow {
            self.task_definition_matches(task_id, raw, bindings)?
        } else if let Some((config, source)) = auto {
            match source {
                AutoSource::Task => {
                    let mut expected = config.clone();
                    expected.active_template_id = None;
                    expected.active_template_name = None;
                    self.read_task_auto_config(task_id)?
                        .is_some_and(|stored| json_eq(&stored, &expected))
                }
                AutoSource::Explicit => self.read_task_auto_config(task_id)?.is_none(),
                AutoSource::Project(version) => {
                    self.read_task_auto_config(task_id)?.is_none()
                        && self.project_auto_default()?.is_some_and(|(current, rev)| {
                            rev == *version && json_eq(&current, config)
                        })
                }
                AutoSource::Scheduled => true,
            }
        } else {
            return Ok(());
        };
        anyhow::ensure!(
            revision == expected_revision && matches,
            ExecutionPlanError::new(
                crate::execution_plan::error::AUTHORING_CONFLICT,
                serde_json::json!({
                    "expectedAuthoringRevision": expected_revision,
                    "authoringRevision": revision,
                }),
            )
        );
        Ok(())
    }

    fn read_task_auto_config(&self, task_id: &str) -> PlanResult<Option<ConversationAutoConfig>> {
        let path = self.paths.task_auto_config_file(task_id);
        let invalid = || {
            ExecutionPlanError::new(
                crate::execution_plan::error::VALIDATION_FAILED,
                serde_json::json!({"cause": "auto-authoring-read"}),
            )
        };
        if !path.try_exists().map_err(|_| invalid())? {
            return Ok(None);
        }
        read_json(&path).map(Some).map_err(|_| invalid())
    }

    pub fn conversation_auto_config_for_task(
        &self,
        task_id: &str,
    ) -> Result<ConversationAutoConfig, anyhow::Error> {
        let (_, _, config, _) = self.next_authoring(ExecutionPlanRunMode::Auto, task_id)?;
        config.ok_or_else(|| anyhow::anyhow!("conversation.execution-plan.not-found"))
    }

    fn next_authoring(
        &self,
        run_mode: ExecutionPlanRunMode,
        task_id: &str,
    ) -> PlanResult<(
        Option<WorkflowDsl>,
        WorkflowModelBindings,
        Option<ConversationAutoConfig>,
        u64,
    )> {
        match run_mode {
            ExecutionPlanRunMode::Workflow => {
                let authoring = self.task_authoring_workflow(task_id).map_err(plan_anyhow)?;
                let revision = read_authoring_revision(&self.paths, task_id);
                Ok((
                    Some(authoring.workflow),
                    authoring.model_bindings,
                    None,
                    revision,
                ))
            }
            ExecutionPlanRunMode::Auto => {
                let stored = self.read_task_auto_config(task_id)?;
                let config = if stored.is_some() {
                    stored
                } else {
                    self.project_auto_default()?.map(|(config, _)| config)
                };
                Ok((
                    None,
                    WorkflowModelBindings::default(),
                    config,
                    read_authoring_revision(&self.paths, task_id),
                ))
            }
        }
    }

    fn plans_diverged(
        &self,
        run_mode: ExecutionPlanRunMode,
        snapshot: &ExecutionPlanSnapshot,
        next_workflow: Option<&WorkflowDsl>,
        next_bindings: &WorkflowModelBindings,
        next_auto: Option<&ConversationAutoConfig>,
    ) -> bool {
        match run_mode {
            ExecutionPlanRunMode::Auto => match &snapshot.payload {
                ExecutionPlanPayload::Auto { config } => {
                    next_auto.is_none_or(|next| !json_eq(config, next))
                }
                ExecutionPlanPayload::Workflow { workflow, .. } => next_auto
                    .is_none_or(|next| !json_eq(workflow, &compile_auto_workflow(Some(next)))),
            },
            ExecutionPlanRunMode::Workflow => {
                let Some(next_workflow) = next_workflow else {
                    return true;
                };
                let Ok(executable) = self.inject_workflow(
                    &WorkflowAuthoringDraft {
                        workflow: next_workflow.clone(),
                        model_bindings: next_bindings.clone(),
                    },
                    &self.provider_diagnostics(),
                ) else {
                    return false;
                };
                !json_eq(&workflow_from_snapshot(snapshot), &executable)
            }
        }
    }

    fn save_result(
        &self,
        command: &ExecutionPlanSaveCommand,
        complete: bool,
        plan_revision: u64,
        authoring_revision: u64,
        targets: Vec<ExecutionPlanTargetResult>,
    ) -> PlanResult<ExecutionPlanSaveResult> {
        let run = self.ensure_plan_command_locator(command)?;
        Ok(ExecutionPlanSaveResult {
            operation_id: command.operation_id.clone(),
            complete,
            plan_revision,
            authoring_revision,
            execution_revision: run.execution.revision,
            diverged: self.diverged_now(&command.task_id, &command.run_id)?,
            targets,
        })
    }

    fn diverged_now(&self, task_id: &str, run_id: &str) -> PlanResult<bool> {
        let snapshot = load_current(&self.paths, task_id, run_id)?;
        let run_mode = self.effective_run_mode(task_id, &snapshot);
        let (next_workflow, next_bindings, next_auto, _) =
            self.next_authoring(run_mode, task_id)?;
        Ok(self.plans_diverged(
            run_mode,
            &snapshot,
            next_workflow.as_ref(),
            &next_bindings,
            next_auto.as_ref(),
        ))
    }

    fn write_operation_stage(
        &self,
        command: &ExecutionPlanSaveCommand,
        operation_id: &str,
        current: &Option<StagedCurrent>,
        next: &Option<StagedNext>,
    ) -> PlanResult<()> {
        let dir = self.paths.execution_plan_operation_dir(
            &command.task_id,
            &command.run_id,
            operation_id,
        );
        crate::storage::write_json(&dir.join("request.json"), command).map_err(plan_anyhow)?;
        if let Some(current) = current {
            crate::storage::write_json(&dir.join("current.staged.json"), current)
                .map_err(plan_anyhow)?;
        }
        if let Some(next) = next {
            crate::storage::write_json(&dir.join("next.staged.json"), next).map_err(plan_anyhow)?;
        }
        Ok(())
    }

    fn mark_operation(
        &self,
        command: &ExecutionPlanSaveCommand,
        phase: OperationPhase,
        plan_revision: u64,
        authoring_revision: u64,
    ) -> PlanResult<()> {
        if command.operation_id.is_none() {
            return Ok(());
        }
        let _task = self.pin_plan_instance(command)?;
        self.write_operation_phase(command, phase, plan_revision, authoring_revision, None)
    }

    // Caller holds the task reader or the PublishingNext authoring writer.
    fn write_operation_phase(
        &self,
        command: &ExecutionPlanSaveCommand,
        phase: OperationPhase,
        plan_revision: u64,
        authoring_revision: u64,
        next_publication: Option<NextPublication>,
    ) -> PlanResult<()> {
        let Some(operation_id) = command.operation_id.clone() else {
            return Ok(());
        };
        write_operation_commit(
            &self.paths,
            &command.task_id,
            &command.run_id,
            &OperationCommit {
                schema_version: OPERATION_SCHEMA_VERSION,
                operation_id,
                phase,
                plan_revision,
                authoring_revision,
                current_committed: command.target.includes_current()
                    && phase != OperationPhase::Staged,
                next_committed: command.target.includes_next()
                    && phase == OperationPhase::Committed,
                next_publication,
            },
        )
    }

    fn committed_operation_result(
        &self,
        command: &ExecutionPlanSaveCommand,
        plan_revision: u64,
        authoring_revision: u64,
    ) -> PlanResult<ExecutionPlanSaveResult> {
        let mut targets = Vec::new();
        if command.target.includes_current() {
            targets.push(target_ok(
                ExecutionPlanTarget::Current,
                Some(plan_revision),
                None,
            ));
        }
        if command.target.includes_next() {
            targets.push(target_ok(
                ExecutionPlanTarget::Next,
                None,
                Some(authoring_revision),
            ));
        }
        self.save_result(command, true, plan_revision, authoring_revision, targets)
    }

    fn read_operation_command(
        &self,
        task_id: &str,
        run_id: &str,
        operation_id: &str,
    ) -> PlanResult<ExecutionPlanSaveCommand> {
        let path = self
            .paths
            .execution_plan_operation_dir(task_id, run_id, operation_id)
            .join("request.json");
        crate::storage::read_json(&path).map_err(plan_anyhow)
    }

    fn read_staged_current(
        &self,
        task_id: &str,
        run_id: &str,
        operation_id: &str,
    ) -> PlanResult<Option<StagedCurrent>> {
        let path = self
            .paths
            .execution_plan_operation_dir(task_id, run_id, operation_id)
            .join("current.staged.json");
        if !path.exists() {
            return Ok(None);
        }
        crate::storage::read_json(&path)
            .map(Some)
            .map_err(plan_anyhow)
    }

    fn read_staged_next(
        &self,
        task_id: &str,
        run_id: &str,
        operation_id: &str,
    ) -> PlanResult<Option<StagedNext>> {
        let path = self
            .paths
            .execution_plan_operation_dir(task_id, run_id, operation_id)
            .join("next.staged.json");
        if !path.exists() {
            return Ok(None);
        }
        crate::storage::read_json(&path)
            .map(Some)
            .map_err(plan_anyhow)
    }
}

fn operation_error(id: &str, reason: &str) -> ExecutionPlanError {
    ExecutionPlanError::new(
        crate::execution_plan::error::RECOVERY_REQUIRED,
        serde_json::json!({ "operationId": id, "reason": reason }),
    )
}

fn prepare_workflow_draft(
    draft: &WorkflowAuthoringDraft,
    replay: Option<&WorkflowDsl>,
) -> PlanResult<WorkflowAuthoringDraft> {
    let mut workflow = draft.workflow.clone();
    // Migration allocates a random slot only for workers that did not supply one.
    // Restore those choices by node identity before repeating the same migration.
    if let Some(staged) = replay {
        let slots = staged
            .nodes
            .iter()
            .filter_map(|node| match node {
                NodeDsl::Worker(worker) => Some((worker.id.as_str(), &worker.execution_slot_id)),
                _ => None,
            })
            .collect::<std::collections::HashMap<_, _>>();
        for node in &mut workflow.nodes {
            if let NodeDsl::Worker(worker) = node
                && worker
                    .execution_slot_id
                    .as_deref()
                    .is_none_or(|slot| slot.trim().is_empty())
                && let Some(slot) = slots.get(worker.id.as_str())
            {
                worker.execution_slot_id.clone_from(slot);
            }
        }
    }
    let mut model_bindings = draft.model_bindings.clone();
    migrate_authoring_workflow(&mut workflow, &mut model_bindings, None).map_err(binding_error)?;
    validate_authoring_workflow(workflow.clone()).map_err(plan_anyhow)?;
    Ok(WorkflowAuthoringDraft {
        workflow,
        model_bindings,
    })
}

fn payload_view(
    payload: &ExecutionPlanPayload,
) -> (
    Option<WorkflowDsl>,
    WorkflowModelBindings,
    Option<ConversationAutoConfig>,
) {
    match payload {
        ExecutionPlanPayload::Workflow {
            workflow,
            model_bindings,
        } => (Some(workflow.clone()), model_bindings.clone(), None),
        ExecutionPlanPayload::Auto { config } => (
            Some(compile_auto_workflow(Some(config))),
            WorkflowModelBindings::default(),
            Some(config.clone()),
        ),
    }
}

fn workflow_from_payload(payload: &ExecutionPlanPayload) -> WorkflowDsl {
    match payload {
        ExecutionPlanPayload::Workflow { workflow, .. } => workflow.clone(),
        ExecutionPlanPayload::Auto { config } => compile_auto_workflow(Some(config)),
    }
}

fn missing_draft(run_mode: ExecutionPlanRunMode) -> ExecutionPlanError {
    ExecutionPlanError::new(
        crate::execution_plan::error::VALIDATION_FAILED,
        serde_json::json!({ "field": "draft", "runMode": run_mode.as_str() }),
    )
}

fn locator_conflict(field: &str) -> ExecutionPlanError {
    ExecutionPlanError::new(
        crate::execution_plan::error::CURRENT_LOCATOR_CONFLICT,
        serde_json::json!({ "field": field }),
    )
}

fn binding_error(error: WorkflowModelBindingError) -> ExecutionPlanError {
    ExecutionPlanError::new(
        crate::execution_plan::error::VALIDATION_FAILED,
        serde_json::json!({ "cause": error.code(), "params": error.params() }),
    )
}

fn plan_anyhow(error: anyhow::Error) -> ExecutionPlanError {
    if let Some(validation) = error.downcast_ref::<crate::dsl::WorkflowValidationError>() {
        return ExecutionPlanError::new(
            crate::execution_plan::error::VALIDATION_FAILED,
            serde_json::to_value(validation)
                .unwrap_or_else(|_| serde_json::json!({ "cause": "workflow" })),
        );
    }
    if let Some(binding) = error.downcast_ref::<WorkflowModelBindingError>() {
        return binding_error(binding.clone());
    }
    if let Some(plan) = error.downcast_ref::<ExecutionPlanError>() {
        return plan.clone();
    }
    ExecutionPlanError::new(
        crate::execution_plan::error::VALIDATION_FAILED,
        serde_json::json!({ "cause": "workflow-invalid" }),
    )
}

fn target_ok(
    target: ExecutionPlanTarget,
    plan_revision: Option<u64>,
    authoring_revision: Option<u64>,
) -> ExecutionPlanTargetResult {
    ExecutionPlanTargetResult {
        target,
        committed: true,
        plan_revision,
        authoring_revision,
        error: None,
    }
}

fn publication_digest(value: &impl Serialize) -> PlanResult<String> {
    let bytes = serde_json::to_vec(value).map_err(|e| plan_anyhow(e.into()))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn json_eq<T: Serialize>(left: &T, right: &T) -> bool {
    serde_json::to_value(left).ok() == serde_json::to_value(right).ok()
}

#[cfg(test)]
mod tests {
    mod launch_binding;
    mod recovery;

    use camino::Utf8PathBuf;
    use tempfile::tempdir;

    use crate::app::tests::{
        env_guard, test_app_with_named_provider_capabilities, worker_workflow,
    };
    use crate::app::{App, CreateTaskInput};
    use crate::config::{ConversationAutoConfig, ConversationRunMode, ConversationRunModeEntry};
    use crate::domain::{RunOutcome, RunStatus};
    use crate::dsl::NodeDsl;
    use crate::execution_plan::error;
    use crate::execution_plan::{
        ExecutionPlanSaveCommand, ExecutionPlanTarget, ExecutionPlanView, WorkflowAuthoringDraft,
        ai_dynamic_node_for_dispatch, compile_auto_workflow, publish_initial_auto,
        publish_initial_workflow,
    };
    use crate::runtime::{RunState, RuntimeExecutionPhase, RuntimeExecutionState};
    use crate::storage::{read_json, write_json};
    use crate::workflow_model_binding::WorkflowModelBindings;

    fn fixture() -> (tempfile::TempDir, App, String) {
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = test_app_with_named_provider_capabilities(
            repo_root,
            "claude-acp",
            serde_json::json!({}),
        );
        let mut workflow = worker_workflow(None, None);
        let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
        let task_id = app
            .create_task_from_requirement(CreateTaskInput {
                title: Some("Execution plan".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "edit the plan".to_string(),
                workflow,
                workflow_template_id: None,
                origin: None,
            })
            .unwrap()
            .task
            .id;
        (temp, app, task_id)
    }

    fn command(view: &ExecutionPlanView, target: ExecutionPlanTarget) -> ExecutionPlanSaveCommand {
        ExecutionPlanSaveCommand {
            project_id: view.project_id.clone(),
            task_id: view.task_id.clone(),
            task_uuid: view.task_uuid.clone(),
            run_id: view.run_id.clone(),
            operation_id: None,
            target,
            expected_plan_revision: view.plan_revision,
            expected_authoring_revision: view.authoring_revision,
            expected_run_status: view.run_status.clone(),
            expected_current_round: view.current_round.clone(),
            expected_current_node: view.current_node.clone(),
            expected_current_attempt: view.current_attempt.clone(),
            workflow: None,
            auto_config: None,
        }
    }

    fn workflow_draft(view: &ExecutionPlanView, goal: &str) -> WorkflowAuthoringDraft {
        let mut workflow = view.next_workflow.clone().unwrap();
        let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.goal = Some(goal.to_string());
        WorkflowAuthoringDraft {
            workflow,
            model_bindings: view.next_model_bindings.clone(),
        }
    }

    fn worker_goal(workflow: &crate::dsl::WorkflowDsl) -> Option<String> {
        match &workflow.nodes[0] {
            NodeDsl::Worker(worker) => worker.goal.clone(),
            _ => None,
        }
    }

    fn view(app: &App, task_id: &str, run_id: &str) -> ExecutionPlanView {
        let task_uuid = app.task_show(task_id).unwrap().uuid.unwrap_or_default();
        app.get_conversation_execution_plan(&app.paths.project_id, task_id, &task_uuid, run_id)
            .unwrap()
    }

    fn published_locator(view: &ExecutionPlanView, key: &str) -> Option<String> {
        serde_json::to_value(view)
            .unwrap()
            .get(key)
            .and_then(|value| value.as_str().map(str::to_string))
    }

    fn command_from_published_view(
        view: &ExecutionPlanView,
        target: ExecutionPlanTarget,
    ) -> ExecutionPlanSaveCommand {
        ExecutionPlanSaveCommand {
            project_id: view.project_id.clone(),
            task_id: view.task_id.clone(),
            task_uuid: view.task_uuid.clone(),
            run_id: view.run_id.clone(),
            operation_id: None,
            target,
            expected_plan_revision: view.plan_revision,
            expected_authoring_revision: view.authoring_revision,
            expected_run_status: view.run_status.clone(),
            expected_current_round: published_locator(view, "currentRound"),
            expected_current_node: published_locator(view, "currentNode"),
            expected_current_attempt: published_locator(view, "currentAttempt"),
            workflow: None,
            auto_config: None,
        }
    }

    #[test]
    fn positioned_run_save_uses_locator_published_on_the_view() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = app
            .prepare_run(&task_id, None)
            .unwrap()
            .accept()
            .run()
            .id
            .clone();
        let initial = view(&app, &task_id, &run_id);
        let run: RunState = read_json(&app.paths.run_file(&task_id, &run_id)).unwrap();
        assert!(
            run.current_round.is_some()
                && run.current_node.is_some()
                && run.current_attempt.is_some(),
            "fixture run must already have a current position"
        );
        assert_eq!(
            published_locator(&initial, "currentRound").as_deref(),
            run.current_round.as_deref()
        );
        assert_eq!(
            published_locator(&initial, "currentNode").as_deref(),
            run.current_node.as_deref()
        );
        assert_eq!(
            published_locator(&initial, "currentAttempt").as_deref(),
            run.current_attempt.as_deref()
        );

        let mut missing = command_from_published_view(&initial, ExecutionPlanTarget::Current);
        missing.expected_current_round = None;
        missing.expected_current_node = None;
        missing.expected_current_attempt = None;
        missing.workflow = Some(workflow_draft(&initial, "missing locator"));
        assert_eq!(
            app.preflight_conversation_execution_plan_save(&missing)
                .unwrap_err()
                .code(),
            error::CURRENT_LOCATOR_CONFLICT
        );

        let mut current_only = command_from_published_view(&initial, ExecutionPlanTarget::Current);
        current_only.workflow = Some(workflow_draft(&initial, "current goal"));
        let saved_current = app.save_conversation_execution_plan(&current_only).unwrap();
        assert!(saved_current.complete);
        assert!(
            saved_current
                .targets
                .iter()
                .any(|target| target.target == ExecutionPlanTarget::Current && target.committed)
        );

        let after_current = view(&app, &task_id, &run_id);
        let mut next_only = command_from_published_view(&after_current, ExecutionPlanTarget::Next);
        next_only.workflow = Some(workflow_draft(&after_current, "next goal"));
        let saved_next = app.save_conversation_execution_plan(&next_only).unwrap();
        assert!(saved_next.complete);
        assert!(
            saved_next
                .targets
                .iter()
                .any(|target| target.target == ExecutionPlanTarget::Next && target.committed)
        );

        let after_next = view(&app, &task_id, &run_id);
        let mut both =
            command_from_published_view(&after_next, ExecutionPlanTarget::CurrentAndNext);
        both.operation_id = Some("op-view-locator".to_string());
        both.workflow = Some(workflow_draft(&after_next, "shared goal"));
        let saved_both = app.save_conversation_execution_plan(&both).unwrap();
        assert!(saved_both.complete);
        assert_eq!(saved_both.targets.len(), 2);
        assert!(saved_both.targets.iter().all(|target| target.committed));
    }

    #[test]
    fn unchanged_current_save_reports_the_plans_still_match() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = app
            .prepare_run(&task_id, None)
            .unwrap()
            .accept()
            .run()
            .id
            .clone();
        let initial = view(&app, &task_id, &run_id);
        assert!(!initial.diverged);
        let mut command = command(&initial, ExecutionPlanTarget::Current);
        command.workflow = Some(WorkflowAuthoringDraft {
            workflow: initial.next_workflow.clone().unwrap(),
            model_bindings: initial.next_model_bindings.clone(),
        });
        let saved = app.save_conversation_execution_plan(&command).unwrap();
        assert!(saved.complete);
        assert!(!saved.diverged);
        assert!(!view(&app, &task_id, &run_id).diverged);
    }

    #[test]
    fn workflow_run_saves_current_next_and_both_with_independent_revisions() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = app
            .prepare_run(&task_id, None)
            .unwrap()
            .accept()
            .run()
            .id
            .clone();
        let initial = view(&app, &task_id, &run_id);
        assert_eq!(initial.run_mode, "workflow");
        assert_eq!(initial.plan_revision, 1);
        assert!(initial.current_editable);
        assert!(!initial.diverged);
        assert_eq!(
            initial.current_model_bindings.bindings.len(),
            initial.next_model_bindings.bindings.len()
        );
        let execution_revision_before =
            read_json::<RunState>(&app.paths.run_file(&task_id, &run_id))
                .unwrap()
                .execution
                .revision;

        let mut current_only = command(&initial, ExecutionPlanTarget::Current);
        current_only.workflow = Some(workflow_draft(&initial, "current goal"));
        let preflight = app
            .preflight_conversation_execution_plan_save(&current_only)
            .unwrap();
        assert!(preflight.blocking.is_empty());
        assert_eq!(preflight.affected_node_ids, vec!["dev".to_string()]);
        let saved = app.save_conversation_execution_plan(&current_only).unwrap();
        assert!(saved.complete);
        assert!(saved.diverged);
        assert_eq!(saved.plan_revision, 2);
        assert_eq!(saved.targets.len(), 1);
        assert!(saved.targets[0].committed);
        assert_eq!(
            worker_goal(&app.current_run_workflow(&task_id, &run_id).unwrap()).as_deref(),
            Some("current goal")
        );
        assert_eq!(
            worker_goal(&app.task_authoring_workflow(&task_id).unwrap().workflow).as_deref(),
            Some("do work")
        );
        let run: RunState = read_json(&app.paths.run_file(&task_id, &run_id)).unwrap();
        assert_eq!(run.execution.revision, execution_revision_before);
        assert_eq!(run.current_attempt.as_deref(), Some("attempt-001"));
        let after_current = view(&app, &task_id, &run_id);
        assert!(after_current.diverged);
        assert_eq!(after_current.authoring_revision, initial.authoring_revision);

        let mut stale = command(&initial, ExecutionPlanTarget::Current);
        stale.workflow = Some(workflow_draft(&initial, "stale goal"));
        let stale_preflight = app
            .preflight_conversation_execution_plan_save(&stale)
            .unwrap();
        assert!(
            stale_preflight
                .blocking
                .iter()
                .any(|issue| issue.code() == error::REVISION_CONFLICT)
        );
        assert_eq!(
            app.save_conversation_execution_plan(&stale)
                .unwrap_err()
                .code(),
            error::REVISION_CONFLICT
        );

        let mut next_only = command(&after_current, ExecutionPlanTarget::Next);
        next_only.workflow = Some(workflow_draft(&after_current, "current goal"));
        let saved_next = app.save_conversation_execution_plan(&next_only).unwrap();
        assert!(saved_next.complete);
        assert_eq!(saved_next.plan_revision, 2);
        assert!(saved_next.authoring_revision > after_current.authoring_revision);
        assert_eq!(
            worker_goal(&app.task_authoring_workflow(&task_id).unwrap().workflow).as_deref(),
            Some("current goal")
        );
        let after_next = view(&app, &task_id, &run_id);
        assert!(!after_next.diverged);

        let mut stale_authoring = command(&after_current, ExecutionPlanTarget::Next);
        stale_authoring.workflow = Some(workflow_draft(&after_current, "another goal"));
        assert_eq!(
            app.save_conversation_execution_plan(&stale_authoring)
                .unwrap_err()
                .code(),
            error::AUTHORING_CONFLICT
        );

        let mut both = command(&after_next, ExecutionPlanTarget::CurrentAndNext);
        both.operation_id = Some("op-both-1".to_string());
        both.workflow = Some(workflow_draft(&after_next, "shared goal"));
        let saved_both = app.save_conversation_execution_plan(&both).unwrap();
        assert!(saved_both.complete);
        assert_eq!(saved_both.plan_revision, 3);
        assert_eq!(saved_both.targets.len(), 2);
        assert!(saved_both.targets.iter().all(|target| target.committed));
        let replay = app.save_conversation_execution_plan(&both).unwrap();
        assert_eq!(replay.plan_revision, 3);
        assert_eq!(replay.authoring_revision, saved_both.authoring_revision);
        let recovered = app
            .recover_conversation_execution_plan_operation(
                &after_next.project_id,
                &task_id,
                &after_next.task_uuid,
                &run_id,
                "op-both-1",
            )
            .unwrap();
        assert!(recovered.complete);
        assert_eq!(recovered.plan_revision, 3);
        assert_eq!(view(&app, &task_id, &run_id).plan_revision, 3);

        let without_operation = ExecutionPlanSaveCommand {
            operation_id: None,
            ..both.clone()
        };
        assert_eq!(
            app.save_conversation_execution_plan(&without_operation)
                .unwrap_err()
                .code(),
            error::VALIDATION_FAILED
        );
    }

    #[test]
    fn workflow_run_rejects_locator_drift_and_closed_runs_for_current_target() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = app
            .prepare_run(&task_id, None)
            .unwrap()
            .accept()
            .run()
            .id
            .clone();
        let initial = view(&app, &task_id, &run_id);

        let mut moved = command(&initial, ExecutionPlanTarget::Current);
        moved.expected_current_attempt = Some("attempt-002".to_string());
        moved.workflow = Some(workflow_draft(&initial, "moved"));
        assert_eq!(
            app.preflight_conversation_execution_plan_save(&moved)
                .unwrap_err()
                .code(),
            error::CURRENT_LOCATOR_CONFLICT
        );

        let mut removed = command(&initial, ExecutionPlanTarget::Current);
        let mut draft = workflow_draft(&initial, "removed");
        let NodeDsl::Worker(worker) = &mut draft.workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.id = "dev-renamed".to_string();
        draft.workflow.entry = "dev-renamed".to_string();
        for edge in &mut draft.workflow.edges {
            if edge.from == "dev" {
                edge.from = "dev-renamed".to_string();
            }
        }
        removed.workflow = Some(draft);
        assert_eq!(
            app.save_conversation_execution_plan(&removed)
                .unwrap_err()
                .code(),
            error::CURRENT_NODE_REMOVED
        );

        let run_path = app.paths.run_file(&task_id, &run_id);
        let mut run: RunState = read_json(&run_path).unwrap();
        run.status = RunStatus::Completed;
        run.outcome = Some(RunOutcome::Success);
        write_json(&run_path, &run).unwrap();
        let closed = view(&app, &task_id, &run_id);
        assert!(!closed.current_editable);
        let mut closed_current = command(&closed, ExecutionPlanTarget::Current);
        closed_current.workflow = Some(workflow_draft(&closed, "closed"));
        assert_eq!(
            app.save_conversation_execution_plan(&closed_current)
                .unwrap_err()
                .code(),
            error::CURRENT_RUN_NOT_EDITABLE
        );
        let mut closed_next = command(&closed, ExecutionPlanTarget::Next);
        closed_next.workflow = Some(workflow_draft(&closed, "closed next"));
        assert!(
            app.save_conversation_execution_plan(&closed_next)
                .unwrap()
                .complete
        );
    }

    #[test]
    fn batch3_task_preparation_rejects_new_revision_or_unversioned_content_change() {
        let guard = env_guard();
        let mut outcomes = Vec::new();
        for worktree in [false, true] {
            for partial in [false, true] {
                let (_temp, app, task_id) = fixture();
                let edit = app.clone_for_background();
                let key = task_id.clone();
                let app = app.with_agent_selection(std::sync::Arc::new(move |_, launch, _| {
                    assert!(launch.is_ok());
                    let mut draft = edit.task_authoring_workflow(&key).unwrap();
                    draft.model_bindings.bindings[0].permission_mode_id = Some("read-only".into());
                    if partial {
                        // The workflow file is replaced before its revision is bumped.
                        write_json(&edit.paths.workflow_file(&key), &draft).unwrap();
                    } else {
                        edit.save_task_workflow_with_bindings(
                            &key,
                            draft.workflow,
                            draft.model_bindings,
                        )
                        .unwrap();
                    }
                }));
                let resolved = app.paths.task_workflow_resolved_file(&task_id);
                let before = std::fs::read(&resolved).ok();
                let result = if worktree {
                    app.prepare_run_in_worktree_at(&task_id, None, "a".repeat(40))
                } else {
                    app.prepare_run(&task_id, None)
                };
                let saved = app.task_authoring_workflow(&task_id).unwrap();
                assert_eq!(
                    saved.model_bindings.bindings[0]
                        .permission_mode_id
                        .as_deref(),
                    Some("read-only")
                );
                let run_published = app.paths.run_dir(&task_id, "run-001").exists();
                outcomes.push((
                    worktree,
                    partial,
                    result.err().map(|e| e.to_string()),
                    run_published,
                    before == std::fs::read(&resolved).ok(),
                ));
            }
        }
        drop(guard);
        assert!(
            outcomes
                .iter()
                .all(|(_, _, error, published, unchanged)| error.as_deref()
                    == Some(error::AUTHORING_CONFLICT)
                    && !published
                    && *unchanged),
            "{outcomes:?}"
        );
    }

    #[test]
    fn launch_identity_plan_reads_do_not_schedule_and_invalid_saves_do_not_publish() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = app
            .prepare_run(&task_id, None)
            .unwrap()
            .accept()
            .run()
            .id
            .clone();
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        let app = app.with_agent_selection(Arc::new(move |id, _, _| {
            assert_eq!(id.as_str(), "claude-acp");
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let initial = view(&app, &task_id, &run_id);
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        let mut update = command(&initial, ExecutionPlanTarget::Current);
        update.workflow = Some(workflow_draft(&initial, "verified"));
        assert!(
            app.save_conversation_execution_plan(&update)
                .unwrap()
                .complete
        );
        let published = view(&app, &task_id, &run_id);
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        let app = app.with_provider_diagnostics_source(Arc::new(|| Ok(Default::default())));
        let mut rejected = command(&published, ExecutionPlanTarget::Current);
        rejected.workflow = Some(workflow_draft(&published, "must not be published"));
        assert_eq!(
            app.save_conversation_execution_plan(&rejected)
                .unwrap_err()
                .code(),
            error::VALIDATION_FAILED
        );
        let retained = view(&app, &task_id, &run_id);
        assert_eq!(retained.plan_revision, published.plan_revision);
        assert_eq!(
            worker_goal(&app.current_run_workflow(&task_id, &run_id).unwrap()).as_deref(),
            Some("verified")
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn current_save_always_reinjects_authoritative_model_binding() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = app
            .prepare_run(&task_id, None)
            .unwrap()
            .accept()
            .run()
            .id
            .clone();
        let initial = view(&app, &task_id, &run_id);
        let mut draft = workflow_draft(&initial, "binding source");
        let NodeDsl::Worker(worker) = &mut draft.workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.provider = Some("untrusted-direct-provider".to_string());
        let mut current = command(&initial, ExecutionPlanTarget::Current);
        current.workflow = Some(draft);

        let saved = app.save_conversation_execution_plan(&current).unwrap();
        assert!(saved.complete);
        let projected = app.current_run_workflow(&task_id, &run_id).unwrap();
        let NodeDsl::Worker(worker) = &projected.nodes[0] else {
            panic!("expected worker workflow")
        };
        assert_eq!(worker.provider.as_deref(), Some("claude-acp"));
    }

    #[test]
    fn auto_current_save_rejects_unknown_provider_on_the_backend() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = "run-auto-validation";
        let mut config = auto_config(2);
        config.agent_type = "unknown-provider".to_string();
        fabricate_auto_run(&app, &task_id, run_id, &config);
        let initial = view(&app, &task_id, run_id);
        let mut current = command(&initial, ExecutionPlanTarget::Current);
        current.auto_config = Some(config);

        assert_eq!(
            app.save_conversation_execution_plan(&current)
                .unwrap_err()
                .code(),
            error::VALIDATION_FAILED
        );
    }

    #[test]
    fn ordinary_authoring_save_respects_the_authoring_lock() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let key = crate::execution_plan::authoring_lock_key(&app.paths.project_id, &task_id);
        let _write = crate::execution_plan::try_acquire_plan_write(&key).unwrap();
        let authoring = app.task_authoring_workflow(&task_id).unwrap();
        let error = app
            .save_task_workflow_with_bindings(
                &task_id,
                authoring.workflow,
                WorkflowModelBindings::default(),
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conversation.execution-plan.revision-conflict")
        );
    }

    fn auto_config(fanout: u32) -> ConversationAutoConfig {
        ConversationAutoConfig {
            agent_strategy: Some("fixed".to_string()),
            agent_type: "claude-acp".to_string(),
            bootstrap_agent_type: None,
            bootstrap_model_id: None,
            bootstrap_config_options: Default::default(),
            bootstrap_model_bound_overrides: Default::default(),
            acceptance_model_id: None,
            acceptance_config_options: Default::default(),
            acceptance_model_bound_overrides: Default::default(),
            model_id: None,
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
            available_agents: None,
            routing_prompt: Some("route".to_string()),
            allowed_workflows: None,
            allowed_profiles: None,
            global_goal: None,
            control: Some(crate::config::ConversationDynamicControl {
                max_dynamic_nodes: 20,
                max_fanout: fanout,
                max_depth: 6,
                max_parallel: 3,
                max_group_depth: 1,
                max_workflow_invocations: 10,
                allow_nested_dynamic: false,
            }),
            active_template_id: None,
            active_template_name: None,
        }
    }

    fn fabricate_auto_run(app: &App, task_id: &str, run_id: &str, config: &ConversationAutoConfig) {
        let task_uuid = app.task_show(task_id).unwrap().uuid;
        let run = RunState {
            connection_specs: Vec::new(),
            version: "0.1".to_string(),
            id: run_id.to_string(),
            task_id: task_id.to_string(),
            task_uuid,
            status: RunStatus::Running,
            outcome: None,
            started_at: "t".to_string(),
            updated_at: "t".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("ai-dynamic".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: Some("run-uuid".to_string()),
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: RuntimeExecutionState::new(RuntimeExecutionPhase::StartingNode, None, "t"),
        };
        write_json(&app.paths.run_file(task_id, run_id), &run).unwrap();
        publish_initial_auto(&app.paths, task_id, run_id, config.clone()).unwrap();
        let project_id = app.paths.project_id.clone();
        let stored = config.clone();
        app.with_state(move |state| {
            state.conversation_run_modes.insert(
                project_id,
                ConversationRunModeEntry {
                    mode: ConversationRunMode::Auto,
                    workflow_template_id: None,
                    optional_entry_preferences: Default::default(),
                    direct_config: None,
                    direct_preferences: Default::default(),
                    auto_config: Some(stored),
                    authoring_revision: 0,
                },
            );
            (true, ())
        })
        .unwrap();
    }

    #[test]
    fn auto_current_save_rejects_agent_replacement_before_publication() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = "run-auto";
        fabricate_auto_run(&app, &task_id, run_id, &auto_config(2));
        let initial = view(&app, &task_id, run_id);
        let mut save = command(&initial, ExecutionPlanTarget::Current);
        save.expected_current_node = Some("ai-dynamic".into());
        save.auto_config = Some(auto_config(9));
        let id = "claude-acp".parse().unwrap();
        let fingerprint = app.resolve_agent_launch("claude-acp").unwrap().fingerprint;
        crate::config::activate_agent_launch(&id, Some(&fingerprint));
        let app = app.with_agent_selection(std::sync::Arc::new(move |agent, launch, _| {
            assert!(launch.is_ok());
            crate::config::activate_agent_launch(&agent, Some("replaced"));
        }));
        let saved = app.save_conversation_execution_plan(&save);
        crate::config::activate_agent_launch(&id, None);
        assert_eq!(saved.unwrap_err().code(), error::AGENT_IDENTITY_CHANGED);
        assert_eq!(
            view(&app, &task_id, run_id).plan_revision,
            initial.plan_revision
        );
    }

    #[test]
    fn auto_run_saves_current_plan_and_project_authoring_separately() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = "run-auto";
        fabricate_auto_run(&app, &task_id, run_id, &auto_config(2));
        let initial = view(&app, &task_id, run_id);
        assert_eq!(initial.run_mode, "auto");
        assert_eq!(initial.plan_revision, 1);
        assert_eq!(initial.authoring_revision, 1);
        assert!(!initial.diverged);
        assert_eq!(
            initial
                .current_auto_config
                .as_ref()
                .and_then(|config| config.control.as_ref())
                .map(|control| control.max_fanout),
            Some(2)
        );

        let mut current_only = command(&initial, ExecutionPlanTarget::Current);
        current_only.expected_current_node = Some("ai-dynamic".to_string());
        current_only.auto_config = Some(auto_config(9));
        let saved = app.save_conversation_execution_plan(&current_only).unwrap();
        assert_eq!(saved.plan_revision, 2);
        let dispatched = ai_dynamic_node_for_dispatch(&app.paths, &task_id, run_id, "ai-dynamic")
            .unwrap()
            .unwrap();
        assert_eq!(dispatched.control.max_fanout, 9);
        let state = app.load_state().unwrap();
        let entry = state
            .conversation_run_modes
            .get(&app.paths.project_id)
            .unwrap();
        assert_eq!(
            entry
                .auto_config
                .as_ref()
                .unwrap()
                .control
                .as_ref()
                .unwrap()
                .max_fanout,
            2
        );
        assert_eq!(entry.authoring_revision, 0);
        let after_current = view(&app, &task_id, run_id);
        assert!(after_current.diverged);

        let mut next_only = command(&after_current, ExecutionPlanTarget::Next);
        next_only.expected_current_node = Some("ai-dynamic".to_string());
        next_only.auto_config = Some(auto_config(9));
        let saved_next = app.save_conversation_execution_plan(&next_only).unwrap();
        assert_eq!(saved_next.plan_revision, 2);
        assert_eq!(saved_next.authoring_revision, 2);
        let state = app.load_state().unwrap();
        let entry = state
            .conversation_run_modes
            .get(&app.paths.project_id)
            .unwrap();
        assert_eq!(
            entry
                .auto_config
                .as_ref()
                .unwrap()
                .control
                .as_ref()
                .unwrap()
                .max_fanout,
            2
        );
        let task_auto: ConversationAutoConfig =
            read_json(&app.paths.task_auto_config_file(&task_id)).unwrap();
        assert_eq!(task_auto.control.as_ref().unwrap().max_fanout, 9);
        assert_eq!(
            serde_json::to_value(app.task_authoring_workflow(&task_id).unwrap().workflow).unwrap(),
            serde_json::to_value(compile_auto_workflow(Some(&auto_config(9)))).unwrap()
        );
        assert!(!view(&app, &task_id, run_id).diverged);

        let mut stale_next = command(&after_current, ExecutionPlanTarget::Next);
        stale_next.expected_current_node = Some("ai-dynamic".to_string());
        stale_next.auto_config = Some(auto_config(4));
        assert_eq!(
            app.save_conversation_execution_plan(&stale_next)
                .unwrap_err()
                .code(),
            error::AUTHORING_CONFLICT
        );
    }

    #[test]
    fn auto_conversation_keeps_the_auto_form_when_the_plan_was_published_as_workflow() {
        let _guard = env_guard();
        let (_temp, app, task_id) = fixture();
        let run_id = "run-002";
        let task_uuid = app.task_show(&task_id).unwrap().uuid;
        let run = RunState {
            connection_specs: Vec::new(),
            version: "0.1".to_string(),
            id: run_id.to_string(),
            task_id: task_id.clone(),
            task_uuid,
            status: RunStatus::Running,
            outcome: None,
            started_at: "t".to_string(),
            updated_at: "t".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("ai-dynamic".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: Some("run-uuid".to_string()),
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: RuntimeExecutionState::new(RuntimeExecutionPhase::StartingNode, None, "t"),
        };
        write_json(&app.paths.run_file(&task_id, run_id), &run).unwrap();
        publish_initial_workflow(
            &app.paths,
            &task_id,
            run_id,
            compile_auto_workflow(Some(&auto_config(9))),
            WorkflowModelBindings::default(),
        )
        .unwrap();
        let authoring = app.paths.task_dir(&task_id).join("authoring");
        std::fs::create_dir_all(authoring.as_std_path()).unwrap();
        write_json(
            &authoring.join("conversation.json"),
            &serde_json::json!({ "runMode": "auto" }),
        )
        .unwrap();
        write_json(&app.paths.task_auto_config_file(&task_id), &auto_config(9)).unwrap();

        let seen = view(&app, &task_id, run_id);
        assert_eq!(seen.run_mode, "auto");
        assert_eq!(
            seen.next_auto_config
                .as_ref()
                .unwrap()
                .control
                .as_ref()
                .unwrap()
                .max_fanout,
            9
        );
        assert!(seen.current_auto_config.is_some());
        assert!(!seen.diverged);
        write_json(&app.paths.task_auto_config_file(&task_id), &auto_config(2)).unwrap();
        let changed = view(&app, &task_id, run_id);
        assert!(changed.diverged);
        assert!(changed.current_auto_config.is_none());
        assert!(super::json_eq(
            changed.current_workflow.as_ref().unwrap(),
            &compile_auto_workflow(Some(&auto_config(9)))
        ));
    }
}
