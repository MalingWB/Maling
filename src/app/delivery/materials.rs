//! Transient offers for a Workflow successor or AUTO Acceptance. Neither the
//! staging call nor its control turns open a draft.
use super::*;
use crate::{
    domain::{NodeOutcome, NodeType},
    dsl::NodeDsl,
    multica_delivery::local::{
        FileError, MaterialTurn, WorkflowDesignation, workflow_node_designation,
    },
    runtime::{NodeState, RoundState, validate_node_state},
};
use std::sync::OnceLock;

pub(super) struct Staged {
    pub(super) source: DeliverySource,
    pub(super) frozen: OnceLock<Arc<FrozenMaterials>>,
}

pub(super) struct MaterialCall {
    staged: Arc<Staged>,
    turn: MaterialTurn,
}

#[cfg(test)]
impl MaterialCall {
    pub(super) fn fill_test_budget(&self) {
        self.turn.fill_test_budget();
    }
}

impl Binding {
    pub(super) fn workflow_handle(
        self: &Arc<Self>,
        locator: &PromptFileAttemptLocator,
        context: &PromptRuntimeContext,
        workflow: &ValidatedWorkflow,
        round: &RoundState,
        profile_content: Option<&str>,
    ) -> Result<Option<DeliveryHandle>> {
        let Some(NodeDsl::Worker(worker)) = workflow.get_node(&locator.node_id) else {
            return Ok(None);
        };
        let designation = workflow_node_designation(
            workflow,
            &locator.node_id,
            worker.goal.as_deref(),
            profile_content,
        );
        if designation == WorkflowDesignation::Prohibited {
            return Ok(None);
        }
        let Some(mut handle) = self.handle(locator, context)? else {
            return Ok(None);
        };
        if designation == WorkflowDesignation::Materials {
            handle.access = DeliveryAccess::Materials {
                slot: Arc::new(Mutex::new(None)),
                branch: None,
            };
        } else if let DeliveryAccess::Author { materials, .. } = &mut handle.access {
            let staged = self
                .staged
                .lock()
                .map_err(|_| StoreError::Unavailable)?
                .clone();
            if let Some(staged) = staged
                && let Some(frozen) = staged.frozen.get()
                && self.is_direct_predecessor(&staged.source, round, locator)
            {
                materials.push(Arc::clone(frozen));
            }
        }
        Ok(Some(handle))
    }

    // Use the dispatcher's actual incoming edge. Never search previous rounds,
    // worktrees or the last attempt of a similarly named node.
    fn is_direct_predecessor(
        &self,
        source: &DeliverySource,
        round: &RoundState,
        target: &PromptFileAttemptLocator,
    ) -> bool {
        let [.., prior, current] = round.trace.as_slice() else {
            return false;
        };
        let l = &source.locator;
        if source.run_uuid != self.task.owner.run_uuid
            || l.project_id != target.project_id
            || l.task_uuid != target.task_uuid
            || l.task_id != target.task_id
            || l.run_id != target.run_id
            || round.run_id != target.run_id
            || l.round_id != target.round_id
            || round.id != target.round_id
            || prior.node_id != l.node_id
            || prior.attempt_id != l.attempt_id
            || current.node_id != target.node_id
            || current.attempt_id != target.attempt_id
            || current.from_node_id.as_ref() != Some(&prior.node_id)
            || current.edge_outcome.as_deref() != Some("success")
        {
            return false;
        }
        let Ok(node) = read_json::<NodeState>(&self.paths.node_file(
            &l.task_id,
            &l.run_id,
            &l.round_id,
            &l.node_id,
            &l.attempt_id,
        )) else {
            return false;
        };
        validate_node_state(&node).is_ok()
            && node.node_type == NodeType::Worker
            && node.run_id == l.run_id
            && node.round_id == l.round_id
            && node.node_id == l.node_id
            && node.attempt_id == l.attempt_id
            && node.status == RunStatus::Completed
            && node.outcome == Some(NodeOutcome::Success)
            && !node.manual_check_pending
    }

    pub(super) fn prepare_materials(
        &self,
        slot: &Mutex<Option<MaterialCall>>,
        source: DeliverySource,
        language: DesktopLanguage,
        branch: Option<&BranchOffer>,
    ) -> Result<Option<(MaterialCall, PromptHiddenSection)>> {
        // Revoke both the prior offer and the pending call before any fallible
        // preparation. A retry sent without a directory must not freeze its predecessor.
        let staged = Arc::new(Staged {
            source,
            frozen: OnceLock::new(),
        });
        let previous = branch
            .map_or(&self.staged, |offer| &offer.staged)
            .lock()
            .map_err(|_| StoreError::Unavailable)?
            .replace(Arc::clone(&staged));
        let previous_call = slot.lock().map_err(|_| StoreError::Unavailable)?.take();
        drop((previous, previous_call));
        let turn = match self.store.begin_materials(&self.task) {
            Ok(turn) => turn,
            // Only output-directory I/O and capacity are optional, not registration errors.
            Err(error @ StoreError::File(FileError::Io(_) | FileError::DirectoryCapacity)) => {
                report_delivery_error("prepare_materials", &error.into());
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let section = turn.system_section(language)?;
        Ok(Some((MaterialCall { staged, turn }, section)))
    }

    pub(super) fn freeze_materials(
        &self,
        call: MaterialCall,
        branch: Option<&BranchOffer>,
    ) -> Result<()> {
        let source = &call.staged.source;
        let l = &source.locator;
        let attempt = self.attempt_dir(l);
        let (prompt, header) =
            with_prompt_snapshot(&snapshot(&attempt), |prompt, header| Ok((prompt, header)))?;
        ensure_no_pending(&attempt)?;
        let run = self.owned_run(l)?;
        ensure!(
            source.can_freeze(&self.call(&run, l, &prompt), &header, None),
            StoreError::InvalidSource
        );
        if let Some(branch) = branch {
            branch.check_owner(&prompt, &header, AcpLiveTurnActivity::Idle)?;
            // A sibling can keep the outer Run running after this execution
            // lost its lease. Recheck before reserving any shared file budget.
            ensure!(
                branch.branch.running(l, &self.graph(l)?),
                StoreError::InvalidSource
            );
        }
        let frozen = self.store.freeze_materials(call.turn)?;
        call.staged
            .frozen
            .set(Arc::new(frozen))
            .map_err(|_| StoreError::Conflict)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{default_lightweight_workflow_template, ensure_default_user_profiles};
    use crate::dsl::validate_workflow;
    use crate::multica_delivery::local::MATERIALS_MARKER;

    /// 三节点链路 a → b → $end（b 为 sink；a 为中段节点）。
    fn designation_test_workflow() -> crate::dsl::ValidatedWorkflow {
        crate::dsl::validate_workflow(crate::dsl::WorkflowDsl {
            version: crate::domain::VERSION.to_string(),
            id: "workflow-designation".to_string(),
            entry: "a".to_string(),
            control: Default::default(),
            nodes: vec![
                crate::dsl::NodeDsl::Worker(crate::dsl::WorkerNode {
                    id: "a".to_string(),
                    execution_slot_id: None,
                    provider: Some("claude-acp".to_string()),
                    model: None,
                    profile: None,
                    goal: None,
                    output: None,
                    success_condition: None,
                    permission_mode: None,
                    auto_accept: false,
                    config_options: Default::default(),
                    manual_check: None,
                    prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
                }),
                crate::dsl::NodeDsl::Worker(crate::dsl::WorkerNode {
                    id: "b".to_string(),
                    execution_slot_id: None,
                    provider: Some("claude-acp".to_string()),
                    model: None,
                    profile: None,
                    goal: None,
                    output: None,
                    success_condition: None,
                    permission_mode: None,
                    auto_accept: false,
                    config_options: Default::default(),
                    manual_check: None,
                    prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
                }),
            ],
            edges: vec![
                crate::dsl::EdgeDsl {
                    from: "a".to_string(),
                    to: "b".to_string(),
                    on: crate::dsl::EdgeOutcome::Success,
                    session: None,
                    new_round_entry: None,
                },
                crate::dsl::EdgeDsl {
                    from: "b".to_string(),
                    to: crate::dsl::END_NODE.to_string(),
                    on: crate::dsl::EdgeOutcome::Success,
                    session: None,
                    new_round_entry: None,
                },
            ],
        })
        .expect("designation test workflow should validate")
    }

    #[test]
    fn workflow_node_designation_sink_marker_prohibited() {
        let workflow = designation_test_workflow();
        let marker = MATERIALS_MARKER;

        // 中段节点：无标记 → Prohibited；goal / 角色正文带标记 → Materials。
        assert_eq!(
            workflow_node_designation(&workflow, "a", None, None),
            WorkflowDesignation::Prohibited
        );
        assert_eq!(
            workflow_node_designation(&workflow, "a", Some(&format!("goal {marker}")), None),
            WorkflowDesignation::Materials
        );
        assert_eq!(
            workflow_node_designation(&workflow, "a", None, Some(&format!("角色\n{marker}"))),
            WorkflowDesignation::Materials
        );
        // sink 节点（出边全指向 $end）→ Final；兼具标记仍 Final（产出已是最终交付）。
        assert_eq!(
            workflow_node_designation(&workflow, "b", None, None),
            WorkflowDesignation::Final
        );
        assert_eq!(
            workflow_node_designation(&workflow, "b", Some(&format!("goal {marker}")), None),
            WorkflowDesignation::Final
        );
    }

    #[test]
    fn workflow_node_designation_rework_failure_edge_does_not_disqualify_sink() {
        // A failure edge to $new-round does not change a successful sink.
        let mut workflow = designation_test_workflow();
        workflow.raw.edges.push(crate::dsl::EdgeDsl {
            from: "b".to_string(),
            to: crate::dsl::NEW_ROUND_NODE.to_string(),
            on: crate::dsl::EdgeOutcome::Failure,
            session: None,
            new_round_entry: Some("a".to_string()),
        });
        assert_eq!(
            workflow_node_designation(&workflow, "b", None, None),
            WorkflowDesignation::Final
        );
        // failure 出边指向普通节点（Continue 会话返工）同样不否决：成功链仍在 $end 终结。
        let mut fallback = designation_test_workflow();
        fallback.raw.edges.push(crate::dsl::EdgeDsl {
            from: "b".to_string(),
            to: "a".to_string(),
            on: crate::dsl::EdgeOutcome::Failure,
            session: Some(crate::domain::SessionMode::Continue),
            new_round_entry: None,
        });
        assert_eq!(
            workflow_node_designation(&fallback, "b", None, None),
            WorkflowDesignation::Final
        );
        // 反向不变量：success 出边未到 $end（仍指向后续节点）依旧非 sink——判定收窄到
        // Success 出边不放松中段节点的 Prohibited。
        assert_eq!(
            workflow_node_designation(&workflow, "a", None, None),
            WorkflowDesignation::Prohibited
        );
    }

    #[test]
    fn default_lightweight_workflow_accept_is_designated_final() {
        let temp = tempfile::tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let profiles =
            ensure_default_user_profiles(&crate::storage::GoldBandPaths::new(root)).unwrap();
        let template = default_lightweight_workflow_template(&profiles, DesktopLanguage::En);
        // 模板 DSL 的 provider 留空（运行时按工作区默认填充），验证前补齐——判定只读边表。
        let mut dsl = template.workflow.clone();
        for node in &mut dsl.nodes {
            if let NodeDsl::Worker(worker) = node {
                worker.provider = Some("claude-acp".to_string());
            }
        }
        let validated = validate_workflow(dsl).unwrap();
        assert_eq!(
            workflow_node_designation(&validated, "accept", None, None),
            WorkflowDesignation::Final
        );
        // 中段节点不受判定收窄影响：dev-test 的 success 出边仍指向后续节点 → Prohibited。
        assert_eq!(
            workflow_node_designation(&validated, "dev-test", None, None),
            WorkflowDesignation::Prohibited
        );
    }
}
