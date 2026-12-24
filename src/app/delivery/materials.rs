//! Transient offers from a Workflow predecessor to its direct successor. The
//! staging call opens no draft.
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
    source: DeliverySource,
    frozen: OnceLock<Arc<FrozenMaterials>>,
}

pub(super) struct MaterialCall {
    staged: Arc<Staged>,
    turn: MaterialTurn,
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
    ) -> Result<Option<(MaterialCall, PromptHiddenSection)>> {
        // Revoke both the prior offer and the pending call before any fallible
        // preparation. A retry sent without a directory must not freeze its predecessor.
        let staged = Arc::new(Staged {
            source,
            frozen: OnceLock::new(),
        });
        let previous = self
            .staged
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

    pub(super) fn freeze_materials(&self, call: MaterialCall) -> Result<()> {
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
    use crate::config::{RemoteRetryOwner, RemoteTranscriptOrigin};
    use crate::domain::VERSION;
    use crate::dsl::validate_workflow;
    use crate::multica_delivery::local::MATERIALS_MARKER;
    use crate::storage::write_json;
    use serde_json::json;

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

    /// A static Workflow predecessor bound to a remote task, with its visible
    /// business turn about to be sent: the staging handle a `Materials` node
    /// receives. The Run is running and the attempt's ACP snapshot matches the
    /// returned prompt.
    fn staged_handle() -> (tempfile::TempDir, DeliveryHandle, AcpPromptRetryState) {
        let temp = tempfile::tempdir().unwrap();
        let mut paths = GoldBandPaths::new(temp.path().to_str().unwrap());
        paths.user_gold_band_root = temp.path().join("home").try_into().unwrap();
        paths.runtime_root = paths
            .user_gold_band_root
            .join("projects")
            .join(&paths.project_id);
        let locator = PromptFileAttemptLocator {
            project_id: paths.project_id.clone(),
            task_id: "task-001".into(),
            task_uuid: Some("59c66833-4ebf-46b0-8baf-2566a0649b15".into()),
            run_id: "run-001".into(),
            round_id: "round-001".into(),
            node_id: "dev".into(),
            attempt_id: "attempt-001".into(),
            branch_id: ROOT_BRANCH_ID.into(),
            outer_node_id: None,
            outer_attempt_id: None,
        };
        let mut run: RunState = serde_json::from_value(json!({
            "version": VERSION, "id": locator.run_id, "task_id": locator.task_id,
            "task_uuid": locator.task_uuid, "uuid": "f23cedf2-45a1-4d48-bc8f-4fd48aef461c",
            "status": "running", "started_at": "1", "updated_at": "1",
            "workflow_snapshot": "snapshot", "current_round": locator.round_id,
            "current_node": locator.node_id, "current_attempt": locator.attempt_id,
            "new_rounds_opened": 0
        }))
        .unwrap();
        run.execution.remote_managed = Some(true);
        run.execution.phase = RuntimeExecutionPhase::RunningNode;
        run.execution.locator = run.current_execution_locator();
        write_json(
            &paths.task_file(&locator.task_id),
            &json!({"version": VERSION, "id": locator.task_id, "uuid": locator.task_uuid}),
        )
        .unwrap();
        write_json(&paths.run_file(&locator.task_id, &locator.run_id), &run).unwrap();
        let task = DeliveryTask {
            owner: RemoteRetryOwner {
                origin: RemoteTranscriptOrigin {
                    server: "https://cloud.test".into(),
                    account: "me@test".into(),
                },
                workspace_id: "workspace-1".into(),
                runtime_id: "runtime-1".into(),
                agent_id: "agent-1".into(),
                issue_id: Some("issue-1".into()),
                project_id: paths.project_id.clone(),
                task_uuid: locator.task_uuid.clone().unwrap(),
                run_uuid: run.uuid.clone().unwrap(),
            },
            remote_task_id: "remote-1".into(),
            flow_run_id: "flow-1".into(),
            flow_node_id: "dev".into(),
            flow_round: 1,
        };
        let prompt = AcpPromptRetryState {
            prompt_id: "prompt-1".into(),
            retry_attempt: 0,
            hidden_from_chat: false,
            prompt_event_id: Some("event-1".into()),
            prompt_event_seq: Some(1),
            prompt_event_timestamp: Some("1".into()),
        };
        let binding = Arc::new(Binding {
            store: DeliveryStore::open(&paths).unwrap(),
            paths,
            initial_locator: locator.clone(),
            follow_up: None,
            mode: ConversationRunMode::Workflow,
            task: task.clone(),
            output_schema: None,
            current_claim: Box::new(move |_| Some(task.clone())),
            staged: Default::default(),
            candidate: Mutex::new(Candidate {
                version: DeliveryVersion::unedited(0),
                frozen: None,
                control: None,
            }),
        });
        let dir = binding.attempt_dir(&locator);
        std::fs::create_dir_all(&dir).unwrap();
        write_json(
            &snapshot(&dir),
            &json!({
                "turnId": prompt.prompt_id,
                "lifecycleOperationId": "operation",
                "promptEventId": prompt.prompt_event_id,
                "acpRevision": 1,
                "promptRetry": prompt,
                "latestTurnStatus": "none",
                "liveTurnActivity": "running",
            }),
        )
        .unwrap();
        let handle = DeliveryHandle {
            binding,
            locator,
            access: DeliveryAccess::Materials {
                slot: Default::default(),
            },
        };
        (temp, handle, prompt)
    }

    fn delivery_db(handle: &DeliveryHandle) -> (Utf8PathBuf, rusqlite::Connection) {
        let root = handle
            .binding
            .paths
            .user_gold_band_dir()
            .join("multica-delivery");
        let conn = rusqlite::Connection::open_with_flags(
            root.join("delivery.db").as_std_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        (root, conn)
    }

    /// A send rejected at admission releases its materials turn only after the
    /// ACP session guard has been dropped, never under it.
    #[test]
    fn rejected_send_releases_the_turn_after_session_unlock() {
        use crate::acp::events::{BEFORE_PROMPT_SNAPSHOT, BEFORE_PROMPT_SNAPSHOT_UNLOCK};

        let (_temp, handle, prompt) = staged_handle();
        let (root, conn) = delivery_db(&handle);
        let next_retry = prompt.retry_attempt + 1;
        let observed = std::rc::Rc::new(std::cell::Cell::new(None));
        let at_unlock = observed.clone();
        BEFORE_PROMPT_SNAPSHOT.set(Some(Box::new(move |path| {
            let id: String = conn
                .query_row(
                    "SELECT id FROM delivery_resources WHERE kind = 'turn'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let turn = root.join(format!("turn-{id}"));
            assert!(turn.is_dir());
            // Supersede only the retry identity: admission must reject this send.
            let mut snapshot: serde_json::Value = read_json(path).unwrap();
            snapshot["promptRetry"]["retryAttempt"] = json!(next_retry);
            write_json(path, &snapshot).unwrap();

            // Record under the real session guard; assert outside it to avoid
            // poisoning the stripe.
            BEFORE_PROMPT_SNAPSHOT_UNLOCK.set(Some(Box::new(move |_| {
                at_unlock.set(Some((turn.is_dir(), turn)));
            })));
        })));

        let dir = handle.binding.attempt_dir(&handle.locator);
        let error = handle
            .prepare(&dir, &prompt, DesktopLanguage::En)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<StoreError>(),
            Some(StoreError::InvalidSource)
        ));
        let (still_present, turn) = observed.take().expect("send admission was not observed");
        assert!(
            still_present,
            "materials removed under the ACP session lock"
        );
        assert!(
            !turn.try_exists().unwrap(),
            "rejected turn was not released"
        );
    }

    /// Failing to register the materials turn is not an optional-directory case:
    /// the send is rejected and nothing is left staged.
    #[test]
    fn registration_failure_rejects_the_send() {
        let (_temp, handle, prompt) = staged_handle();
        let (_, conn) = delivery_db(&handle);
        conn.execute_batch(
            "CREATE TRIGGER reject_turn BEFORE INSERT ON delivery_resources
             WHEN NEW.kind = 'turn'
             BEGIN SELECT RAISE(ABORT, 'registration failed'); END;",
        )
        .unwrap();

        let dir = handle.binding.attempt_dir(&handle.locator);
        let error = handle
            .prepare(&dir, &prompt, DesktopLanguage::En)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<StoreError>(),
            Some(StoreError::Sqlite(e)) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
        ));
        let DeliveryAccess::Materials { slot } = &handle.access else {
            unreachable!()
        };
        assert!(slot.lock().unwrap().is_none());
    }
}
