use super::super::{
    DeliveryStore, DeliveryTask, DeliveryTurn, DeliveryVersion, StoreError, tests::setup,
};
use super::*;
use crate::{
    acp::{
        interaction::AcpPromptInteractionKind,
        prompt_queue::{QueuedPrompt, QueuedPromptState},
    },
    app::AcpTurnBatchProgress,
    config::RemoteTranscriptOrigin,
    domain::{PauseReason, VERSION},
    dsl::validate_workflow,
    multica_delivery::Delivery,
    storage::GoldBandPaths,
};
use serde_json::json;

fn owner() -> RemoteRetryOwner {
    RemoteRetryOwner {
        origin: RemoteTranscriptOrigin {
            server: "https://cloud.test".into(),
            account: "account".into(),
        },
        workspace_id: "workspace".into(),
        runtime_id: "runtime".into(),
        agent_id: "agent".into(),
        issue_id: Some("issue".into()),
        project_id: "project".into(),
        task_uuid: "task-uuid".into(),
        run_uuid: "run-uuid".into(),
    }
}

pub(crate) struct DirectFixture {
    pub source: DeliverySource,
    pub event: RuntimeLifecycleEvent,
    pub queue: PromptQueue,
    pub run: RunState,
    locator: PromptFileAttemptLocator,
    prompt: AcpPromptRetryState,
    lifecycle: AcpLifecycleHeader,
}

impl DirectFixture {
    pub fn new(owner: &RemoteRetryOwner, prompt_id: &str, retry_attempt: u32) -> Self {
        let locator = PromptFileAttemptLocator {
            project_id: owner.project_id.clone(),
            task_id: "task-001".into(),
            task_uuid: Some(owner.task_uuid.clone()),
            run_id: "run-001".into(),
            round_id: "round-001".into(),
            node_id: "direct".into(),
            attempt_id: "attempt-001".into(),
            branch_id: ROOT_BRANCH_ID.into(),
            outer_node_id: None,
            outer_attempt_id: None,
        };
        let mut run: RunState = serde_json::from_value(json!({
            "version": VERSION, "id": locator.run_id, "uuid": owner.run_uuid, "task_id": locator.task_id,
            "task_uuid": locator.task_uuid, "status": "running", "started_at": "1", "updated_at": "1",
            "workflow_snapshot": "snapshot", "current_round": locator.round_id, "current_node": locator.node_id,
            "current_attempt": locator.attempt_id, "new_rounds_opened": 0
        })).unwrap();
        run.execution.remote_managed = Some(true);
        run.execution.locator = run.current_execution_locator();
        let prompt = AcpPromptRetryState {
            prompt_id: prompt_id.into(),
            retry_attempt,
            hidden_from_chat: false,
            prompt_event_id: Some("event-1".into()),
            prompt_event_seq: Some(1),
            prompt_event_timestamp: Some("1".into()),
        };
        let source = DeliverySource::direct(
            &DeliveryInvocation {
                mode: ConversationRunMode::Direct,
                locator: &locator,
                run: &run,
                prompt: &prompt,
            },
            DirectDeliveryTurn::Initial,
        )
        .unwrap();
        run.status = RunStatus::Completed;
        run.outcome = Some(RunOutcome::Success);
        run.execution.phase = RuntimeExecutionPhase::Terminal;
        let lifecycle = AcpLifecycleHeader {
            turn_id: Some(prompt.prompt_id.clone()),
            prompt_event_id: prompt.prompt_event_id.clone(),
            latest_turn_status: AcpLatestTurnStatus::Completed,
            ..Default::default()
        };
        let event = RuntimeLifecycleEvent::AcpTurnFinished {
            event_id: "finish".into(),
            occurred_at: "2".into(),
            scheduled_occurrence_id: None,
            project_id: locator.project_id.clone(),
            task_id: locator.task_id.clone(),
            task_uuid: locator.task_uuid.clone(),
            run_id: locator.run_id.clone(),
            round_id: locator.round_id.clone(),
            node_id: locator.node_id.clone(),
            attempt_id: locator.attempt_id.clone(),
            outer_node_id: None,
            outer_attempt_id: None,
            turn_id: INITIAL_DIRECT_TURN_ID.into(),
            agent_label: "agent".into(),
            outcome: AcpTurnOutcome::Completed,
            batch_progress: AcpTurnBatchProgress::terminal(1),
            task_title: None,
            attempt_dir: None,
        };
        Self {
            source,
            event,
            queue: PromptQueue::default(),
            run,
            locator,
            prompt,
            lifecycle,
        }
    }

    fn invocation(&self, mode: ConversationRunMode) -> DeliveryInvocation<'_> {
        DeliveryInvocation {
            mode,
            locator: &self.locator,
            run: &self.run,
            prompt: &self.prompt,
        }
    }

    pub fn finish(&self) -> DeliveryFinish<'_> {
        self.finish_with(DeliveryCompletion::Direct {
            event: &self.event,
            queue: &self.queue,
        })
    }

    fn finish_with<'a>(&'a self, completion: DeliveryCompletion<'a>) -> DeliveryFinish<'a> {
        let mode = match &completion {
            DeliveryCompletion::Direct { .. } => ConversationRunMode::Direct,
            DeliveryCompletion::Workflow { .. } => ConversationRunMode::Workflow,
            DeliveryCompletion::Auto(_) => ConversationRunMode::Auto,
        };
        DeliveryFinish {
            current: self.invocation(mode),
            lifecycle: &self.lifecycle,
            pending_interaction: None,
            completion,
        }
    }

    fn hidden_control(&mut self, prompt_id: &str) {
        self.prompt = AcpPromptRetryState {
            prompt_id: prompt_id.into(),
            retry_attempt: 0,
            hidden_from_chat: true,
            prompt_event_id: Some("event-2".into()),
            prompt_event_seq: Some(2),
            prompt_event_timestamp: Some("2".into()),
        };
        self.lifecycle.turn_id = Some(self.prompt.prompt_id.clone());
        self.lifecycle.prompt_event_id = self.prompt.prompt_event_id.clone();
    }

    fn running(&self) -> RunState {
        let mut run = self.run.clone();
        run.status = RunStatus::Running;
        run.outcome = None;
        run.execution.phase = RuntimeExecutionPhase::RunningNode;
        run.execution.locator = run.current_execution_locator();
        run
    }
}

#[test]
fn direct_requires_the_actual_visible_retry_and_complete_owner() {
    let owner = owner();
    let mut f = DirectFixture::new(&owner, "runtime-turn-1", 2);
    let source: DeliverySource =
        serde_json::from_value(serde_json::to_value(&f.source).unwrap()).unwrap();
    assert!(source.validate(&owner) && source.accepts(&f.finish()));
    for other in [
        RemoteRetryOwner {
            project_id: "other".into(),
            ..owner.clone()
        },
        RemoteRetryOwner {
            task_uuid: "other".into(),
            ..owner.clone()
        },
        RemoteRetryOwner {
            run_uuid: "child".into(),
            ..owner.clone()
        },
    ] {
        assert!(!source.validate(&other));
    }
    f.prompt.retry_attempt += 1;
    assert!(!source.accepts(&f.finish()));
    f.prompt.retry_attempt -= 1;
    f.prompt.hidden_from_chat = true;
    assert!(!source.accepts(&f.finish()));
    let allocate = |f: &DirectFixture| {
        DeliverySource::direct(
            &DeliveryInvocation {
                run: &f.running(),
                ..f.invocation(ConversationRunMode::Direct)
            },
            DirectDeliveryTurn::Initial,
        )
    };
    assert!(allocate(&f).is_none());
    f.prompt.hidden_from_chat = false;
    f.locator.branch_id = "branch-1".into();
    assert!(allocate(&f).is_none());
    f.locator.branch_id = ROOT_BRANCH_ID.into();
    f.locator.outer_node_id = Some("outer".into());
    assert!(allocate(&f).is_none());
    f.locator.outer_node_id = None;
    f.run.execution.remote_managed = Some(false);
    assert!(allocate(&f).is_none());
    f.run.execution.remote_managed = Some(true);
    assert!(allocate(&f).is_some());
    f.prompt.prompt_event_id = None;
    assert!(allocate(&f).is_none(), "missing prompt event identity");
    f.prompt.prompt_event_id = Some(" ".into());
    assert!(allocate(&f).is_none());
    f.prompt.prompt_event_id = f.lifecycle.prompt_event_id.clone();
    f.prompt.prompt_id.clear();
    assert!(allocate(&f).is_none());
}

#[test]
fn promote_rejects_a_replaced_prompt_event_even_with_the_same_prompt_and_retry() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut f = DirectFixture::new(&task.owner, "runtime-turn-1", 1);
    let turn = begin_pass(&store, &task, &f.source);
    assert!(f.source.accepts(&f.finish()));
    f.prompt.prompt_event_id = Some("event-2".into());
    f.lifecycle.prompt_event_id = f.prompt.prompt_event_id.clone();
    let result = store.promote(turn, &f.finish());
    let saved = store
        .load(&task.owner, &task.remote_task_id)
        .unwrap()
        .unwrap();
    assert!(
        matches!(result, Err(StoreError::InvalidSource)),
        "promote: {result:?}, draft present: {}",
        saved.draft.is_some()
    );
    assert!(saved.draft.is_none());
}

#[test]
fn freeze_requires_a_completed_idle_business_turn_without_pending_input() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut f = DirectFixture::new(&task.owner, "prompt", 0);
    f.run = f.running();
    let turn = begin_pass(&store, &task, &f.source);
    let pending = AcpPromptInteractionIdentity::new(
        "question",
        AcpPromptInteractionKind::Elicitation,
        "prompt",
        "event-1",
    );
    let can_freeze = |f: &DirectFixture| {
        f.source.can_freeze(
            &f.invocation(ConversationRunMode::Direct),
            &f.lifecycle,
            None,
        )
    };
    assert!(can_freeze(&f));
    f.lifecycle.live_turn_activity = AcpLiveTurnActivity::Running;
    assert!(!can_freeze(&f));
    f.lifecycle.live_turn_activity = AcpLiveTurnActivity::Idle;
    f.lifecycle.latest_turn_status = AcpLatestTurnStatus::Failed;
    assert!(!can_freeze(&f));
    f.lifecycle.latest_turn_status = AcpLatestTurnStatus::Completed;
    f.prompt.hidden_from_chat = true;
    assert!(!can_freeze(&f));
    f.prompt.hidden_from_chat = false;
    assert!(matches!(
        store.freeze(
            turn,
            &f.invocation(ConversationRunMode::Direct),
            &f.lifecycle,
            Some(&pending)
        ),
        Err(StoreError::InvalidSource)
    ));
}

#[test]
fn direct_cannot_publish_a_frozen_result_through_hidden_control() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut f = DirectFixture::new(&task.owner, "runtime-turn-1", 0);
    let turn = begin_pass(&store, &task, &f.source);
    let frozen = store
        .freeze(
            turn,
            &f.invocation(ConversationRunMode::Direct),
            &f.lifecycle,
            None,
        )
        .unwrap();
    f.hidden_control("control");
    let control = DeliveryControl {
        business: &f.source,
        mode: UserPromptRenderMode::RuntimeFinalize,
        prompt_id: "control",
    };
    assert!(matches!(
        store.publish(frozen, &f.finish(), Some(&control)),
        Err(StoreError::InvalidSource)
    ));
}

#[test]
fn direct_requires_terminal_turn_and_empty_queue_even_after_run_success() {
    let mut f = DirectFixture::new(&owner(), "prompt", 0);
    let pending = AcpPromptInteractionIdentity::new(
        "question",
        AcpPromptInteractionKind::Elicitation,
        "prompt",
        "event-1",
    );
    assert!(!f.source.accepts(&DeliveryFinish {
        pending_interaction: Some(&pending),
        ..f.finish()
    }));
    for outcome in [
        AcpTurnOutcome::Failed,
        AcpTurnOutcome::Cancelled,
        AcpTurnOutcome::Completed,
    ] {
        let mut event = f.event.clone();
        if let RuntimeLifecycleEvent::AcpTurnFinished {
            outcome: actual,
            batch_progress,
            ..
        } = &mut event
        {
            *actual = outcome;
            batch_progress.continues = outcome == AcpTurnOutcome::Completed;
        }
        assert!(!f.source.accepts(&DeliveryFinish {
            completion: DeliveryCompletion::Direct {
                event: &event,
                queue: &f.queue
            },
            ..f.finish()
        }));
    }
    f.queue.items.push(QueuedPrompt {
        id: "queued".into(),
        prompt_id: "next".into(),
        content: "next".into(),
        quotes: vec![],
        role: None,
        attachment_paths: vec![],
        workspace_files: vec![],
        created_at: "2".into(),
        state: QueuedPromptState::Queued,
    });
    assert!(!f.source.accepts(&f.finish()));
    f.queue.items.clear();
    f.lifecycle.live_turn_activity = AcpLiveTurnActivity::Running;
    assert!(!f.source.accepts(&f.finish()));
    f.lifecycle.live_turn_activity = AcpLiveTurnActivity::Idle;
    f.run.outcome = Some(RunOutcome::Failure);
    assert!(!f.source.accepts(&f.finish()));
    f.run = f.running();
    assert!(!f.source.accepts(&f.finish()));
    f.run.pause_reason = Some(PauseReason::WaitingForUserInput);
    f.run.status = RunStatus::Paused;
    assert!(!f.source.accepts(&f.finish()));
}

#[test]
fn only_an_explicit_direct_business_follow_up_can_finish_without_another_run_event() {
    let mut f = DirectFixture::new(&owner(), "follow-up", 0);
    let call = f.invocation(ConversationRunMode::Direct);
    assert!(DeliverySource::direct(&call, DirectDeliveryTurn::Conversation).is_none());
    let follow_up = DeliverySource::direct(&call, DirectDeliveryTurn::ContinueRemoteWork).unwrap();
    assert!(!follow_up.accepts(&f.finish()));
    if let RuntimeLifecycleEvent::AcpTurnFinished { turn_id, .. } = &mut f.event {
        turn_id.clone_from(&f.prompt.prompt_id);
    }
    assert!(follow_up.accepts(&f.finish()));
    assert!(!f.source.accepts(&f.finish()));
    if let RuntimeLifecycleEvent::AcpTurnFinished { project_id, .. } = &mut f.event {
        *project_id = "other".into();
    }
    assert!(!follow_up.accepts(&f.finish()));
}

fn begin_pass(store: &DeliveryStore, task: &DeliveryTask, source: &DeliverySource) -> DeliveryTurn {
    let turn = store
        .begin(task, None, source.clone(), DeliveryVersion::unedited(0))
        .unwrap();
    std::fs::write(turn.path().join("result.json"), br#"{"conclusion":"pass"}"#).unwrap();
    turn
}

fn assert_recovered_pass(
    paths: &GoldBandPaths,
    task: &DeliveryTask,
    source: &DeliverySource,
    finish: &DeliveryFinish<'_>,
) {
    let store = DeliveryStore::open(paths).unwrap();
    let turn = begin_pass(&store, task, source);
    let revision = store.promote(turn, finish).unwrap();
    drop(store);
    let reopened = DeliveryStore::open(paths).unwrap();
    let saved = reopened
        .load(&task.owner, &task.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.revision, revision);
    assert_eq!(&saved.source, source);
    assert!(matches!(saved.draft, Some(Delivery::Pass { .. })));
}

#[test]
fn materials_declaration_requires_marker_in_goal_or_profile() {
    let marker = MATERIALS_MARKER;
    assert!(declares_materials(Some(&format!("goal {marker}")), None));
    assert!(declares_materials(
        None,
        Some(&format!("角色正文\n{marker}\n收尾"))
    ));
    assert!(!declares_materials(
        Some("goal 无标记"),
        Some("角色正文也没有")
    ));
    assert!(!declares_materials(None, None));
    // 标记文本需完整：前缀片段不算声明。
    assert!(!declares_materials(
        Some("<!-- gold-band:upstream-uploa"),
        None
    ));
}

#[test]
fn workflow_requires_a_real_successful_final_worker_at_the_current_cursor() {
    let workflow = validate_workflow(serde_json::from_value(json!({
        "version": VERSION, "id": "delivery", "entry": "stage",
        "nodes": [
            {"type":"worker", "id":"stage", "provider":"claude-acp", "goal":MATERIALS_MARKER},
            {"type":"worker", "id":"final", "provider":"claude-acp"}
        ],
        "edges": [{"from":"stage", "to":"final", "on":"success"}, {"from":"final", "to":"$end", "on":"success"}]
    })).unwrap()).unwrap();
    let (_tmp, paths, task) = setup();
    let mut f = DirectFixture::new(&task.owner, "worker", 0);
    for id in ["stage", "missing", "final"] {
        f.locator.node_id = id.into();
        f.run.current_node = Some(id.into());
        f.run.execution.locator = f.run.current_execution_locator();
        let source = DeliverySource::workflow(
            &DeliveryInvocation {
                run: &f.running(),
                ..f.invocation(ConversationRunMode::Workflow)
            },
            &workflow,
        );
        assert_eq!(source.is_some(), id == "final");
        let Some(source) = source else { continue };
        let mut node: NodeState = serde_json::from_value(json!({
            "version":VERSION, "node_id":id, "node_type":"worker", "run_id":f.run.id, "round_id":f.locator.round_id,
            "attempt_id":f.locator.attempt_id, "status":"completed", "outcome":"success", "started_at":"1", "finished_at":"2", "resolved_config":{}
        })).unwrap();
        let finish = f.finish_with(DeliveryCompletion::Workflow {
            workflow: &workflow,
            node: &node,
        });
        assert!(source.accepts(&finish));
        assert_recovered_pass(&paths, &task, &source, &finish);
        let accepts = |node: &NodeState| {
            source.accepts(&f.finish_with(DeliveryCompletion::Workflow {
                workflow: &workflow,
                node,
            }))
        };
        node.outcome = Some(NodeOutcome::Failure);
        assert!(!accepts(&node));
        node.outcome = Some(NodeOutcome::Success);
        node.manual_check_pending = true;
        assert!(!accepts(&node));
        node.manual_check_pending = false;
        node.attempt_id = "older".into();
        assert!(!accepts(&node));
        assert!(!source.accepts(&f.finish()));

        // A repair can reuse a prompt ID, but never the visible event identity.
        node.attempt_id.clone_from(&f.locator.attempt_id);
        f.hidden_control(&source.prompt_id);
        let repair = DeliveryControl {
            business: &source,
            mode: UserPromptRenderMode::RuntimeRepair,
            prompt_id: &source.prompt_id,
        };
        let finish = f.finish_with(DeliveryCompletion::Workflow {
            workflow: &workflow,
            node: &node,
        });
        assert!(!source.accepts(&finish));
        assert!(source.accepts_frozen(&finish, Some(&repair)));
    }
}

fn graph(f: &DirectFixture) -> DynamicGraphState {
    serde_json::from_value(json!({
        "version":VERSION,
        "run": {"version":VERSION,"id":"dynamic", "parentRunId":f.run.id, "parentRoundId": f.locator.round_id,
            "parentNodeId": f.run.current_node, "parentAttemptId":f.run.current_attempt, "status":"running",
            "startedAt":"1", "updatedAt":"1", "control":{}, "allowedWorkflowSnapshots":[], "currentNodeIds":["leaf"]},
        "nodes":[{"version":VERSION, "id":"leaf", "dynamicRunId":"dynamic", "kind":"worker", "title":"work", "task":"work",
            "status":"running", "chainId":"chain", "depth":0, "dependsOn":[], "workspaceId":"main", "sessionMode":"new"}],
        "groups":[], "workspaces":[], "proposals":[]
    })).unwrap()
}

fn auto_worker(owner: &RemoteRetryOwner) -> DirectFixture {
    let mut f = DirectFixture::new(owner, "auto", 1);
    f.locator.outer_node_id = f.run.current_node.clone();
    f.locator.outer_attempt_id = f.run.current_attempt.clone();
    f.locator.node_id = "leaf".into();
    f
}

fn allocate_auto(f: &DirectFixture, g: &DynamicGraphState) -> Option<DeliverySource> {
    DeliverySource::auto(
        &DeliveryInvocation {
            run: &f.running(),
            ..f.invocation(ConversationRunMode::Auto)
        },
        g,
    )
}

fn complete_auto_end(g: &mut DynamicGraphState) {
    g.run.status = DynamicRunStatus::Completed;
    g.run.current_node_ids.clear();
    g.run.outcome = Some(RunOutcome::Success);
    g.nodes[0].status = DynamicNodeStatus::Completed;
    g.nodes[0].outcome = Some(NodeOutcome::Success);
    g.proposals.push(serde_json::from_value(json!({
        "version":VERSION,"id":"proposal", "dynamicRunId":"dynamic", "sourceNodeId":"leaf", "artifactPath":"artifact", "rawOutputPath":"raw",
        "parsed":{"version":VERSION, "kind":"dynamic-node-completion", "status":"success", "summary":"done", "next":{"type":"end"}},
        "validationStatus":"accepted", "validationErrors":[], "materializedEventIds":[], "createdAt":"2"
    })).unwrap());
}

fn branch_graph(f: &DirectFixture) -> DynamicGraphState {
    let mut g = graph(f);
    g.nodes[0].group_id = Some("group".into());
    g.nodes[0].begin_runtime_execution("job", "1");
    g.groups.push(
        serde_json::from_value(json!({
            "version":VERSION,"id":"group","dynamicRunId":"dynamic","status":"open","depth":1,
            "rootNodeIds":["leaf", "peer"],"terminalNodeIds":[],"targetWorkspaceId":"main",
            "childWorkspaceIds":["left", "right"],"createdByNodeId":"root",
            "merge":{"title":"merge","task":"merge"},"acceptance":{"title":"check","task":"check"},
            "createdAt":"1","updatedAt":"1"
        }))
        .unwrap(),
    );
    g
}

impl DirectFixture {
    pub(crate) fn auto_branch_setup() -> (
        tempfile::TempDir,
        GoldBandPaths,
        DeliveryTask,
        Self,
        DynamicGraphState,
    ) {
        let (temp, paths, task) = setup();
        let mut f = auto_worker(&task.owner);
        f.run = f.running();
        let mut g = branch_graph(&f);
        g.version = crate::dynamic_store::CURRENT_DYNAMIC_GRAPH_VERSION.into();
        g.nodes[0].workspace_id = "left".into();
        g.nodes[0].task.push_str(MATERIALS_MARKER);
        let mut peer = g.nodes[0].clone();
        peer.id = "peer".into();
        peer.workspace_id = "right".into();
        peer.begin_runtime_execution("peer-job", "1");
        g.run.current_node_ids.push(peer.id.clone());
        g.nodes.push(peer);
        for id in ["main", "left", "right"] {
            let main = id == "main";
            g.workspaces.push(serde_json::from_value(json!({
                "version":VERSION,"id":id,"dynamicRunId":"dynamic","repoRoot":paths.repo_root,
                "path":paths.repo_root.join(id),"forkCommit":"base","status":"active",
                "kind":if main {"main"} else {"worktree"},"ownership":if main {"user"} else {"runtime"},
                "branch":(!main).then_some(id),"parentWorkspaceId":(!main).then_some("main"),
                "createdByGroupId":(!main).then_some("group"),"createdAt":"1","updatedAt":"1"
            })).unwrap());
        }
        crate::dynamic_store::validate_dynamic_graph(&g).unwrap();
        let branch = AutoBranch::declared(&f.locator, &g, &g.nodes[0], None).unwrap();
        f.source =
            DeliverySource::auto_materials(&f.invocation(ConversationRunMode::Auto), &g, &branch)
                .unwrap();
        (temp, paths, task, f, g)
    }

    pub(crate) fn auto_invocation(&self) -> DeliveryInvocation<'_> {
        self.invocation(ConversationRunMode::Auto)
    }
}

impl super::super::MaterialTurn {
    pub(crate) fn fill_test_budget(&self) {
        let path = self.output.path();
        let names: Vec<_> = (0..crate::multica_delivery::MAX_LOCAL_ATTACHMENTS)
            .map(|i| format!("{i}.txt"))
            .collect();
        for name in &names {
            std::fs::write(path.join("files").join(name), b"report").unwrap();
        }
        std::fs::write(
            path.join("materials.json"),
            json!({"files":names}).to_string(),
        )
        .unwrap();
    }
}

#[test]
fn auto_branch_marker_is_not_authority_to_write_or_resume_a_stale_execution() {
    let mut f = auto_worker(&owner());
    let mut g = branch_graph(&f);
    let declared = |g: &DynamicGraphState| AutoBranch::declared(&f.locator, g, &g.nodes[0], None);
    assert!(declared(&g).is_none());
    assert!(AutoBranch::declared(&f.locator, &g, &g.nodes[0], Some(MATERIALS_MARKER)).is_some());
    g.nodes[0].task.push_str(MATERIALS_MARKER);
    let branch = declared(&g).unwrap();
    assert!(allocate_auto(&f, &g).is_none());
    let allocate = |f: &DirectFixture, g: &DynamicGraphState| {
        DeliverySource::auto_materials(
            &DeliveryInvocation {
                run: &f.running(),
                ..f.invocation(ConversationRunMode::Auto)
            },
            g,
            &branch,
        )
    };
    let source = allocate(&f, &g).unwrap();
    assert!(!source.validate(&owner()), "cannot begin a draft");
    assert!(source.matches_material_turn(&f.prompt, &f.lifecycle));
    f.prompt.retry_attempt += 1;
    assert!(!source.matches_material_turn(&f.prompt, &f.lifecycle));
    f.hidden_control("repair");
    assert!(allocate(&f, &g).is_none());
    f.prompt.hidden_from_chat = false;
    for change in [
        (|g: &mut DynamicGraphState| g.nodes[0].kind = DynamicNodeKind::Merge)
            as fn(&mut DynamicGraphState),
        |g| g.nodes[0].kind = DynamicNodeKind::WorkflowInvocation,
        |g| g.nodes[0].child_run_id = Some("child".into()),
        |g| g.groups[0].parent_group_id = Some("parent".into()),
        |g| g.groups[0].status = DynamicGroupStatus::Closed,
        |g| g.run.parent_attempt_id = "old".into(),
        |g| g.nodes[0].begin_runtime_execution("new-job", "2"),
        |g| g.nodes[0].group_id = Some("other".into()),
    ] {
        let mut other = g.clone();
        change(&mut other);
        assert!(allocate(&f, &other).is_none());
    }
}

#[test]
fn auto_branch_materials_survive_a_sibling_workspace_checkpoint() {
    let f = auto_worker(&owner());
    let mut g = branch_graph(&f);
    let branch = AutoBranch::declared(&f.locator, &g, &g.nodes[0], Some(MATERIALS_MARKER)).unwrap();
    let mut run = f.running();
    let source = DeliverySource::auto_materials(
        &DeliveryInvocation {
            run: &run,
            ..f.invocation(ConversationRunMode::Auto)
        },
        &g,
        &branch,
    )
    .unwrap();
    // A sibling's End checkpoints its own worktree while this leaf is still running.
    g.run.phase = crate::dynamic::DynamicRunPhase::PreparingWorkspace;
    run.execution.phase = RuntimeExecutionPhase::PreparingWorkspace;
    let call = DeliveryInvocation {
        run: &run,
        ..f.invocation(ConversationRunMode::Auto)
    };
    assert!(source.can_freeze(&call, &f.lifecycle, None));
    assert!(DeliverySource::auto_materials(&call, &g, &branch).is_some());
    g.nodes[0].runtime_execution_phase = Some(RuntimeExecutionPhase::PreparingWorkspace);
    assert!(DeliverySource::auto_materials(&call, &g, &branch).is_none());
}

#[test]
fn auto_materials_require_an_unambiguous_end_and_the_actual_merge_acceptance_path() {
    let f = auto_worker(&owner());
    let mut g = branch_graph(&f);
    let branch = AutoBranch::declared(&f.locator, &g, &g.nodes[0], Some(MATERIALS_MARKER)).unwrap();
    let source = DeliverySource::auto_materials(
        &DeliveryInvocation {
            run: &f.running(),
            ..f.invocation(ConversationRunMode::Auto)
        },
        &g,
        &branch,
    )
    .unwrap();
    let mut acceptance = g.nodes[0].clone();
    acceptance.id = "accept".into();
    acceptance.kind = DynamicNodeKind::Acceptance;
    acceptance.depends_on = vec!["merge".into()];
    acceptance.begin_runtime_execution("accept-job", "2");
    complete_auto_end(&mut g);
    g.nodes[0].complete_runtime_execution("2");
    g.run.status = DynamicRunStatus::Running;
    g.run.outcome = None;
    g.run.current_node_ids = vec![acceptance.id.clone()];
    let mut merge = g.nodes[0].clone();
    merge.id = "merge".into();
    merge.kind = DynamicNodeKind::Merge;
    merge.depends_on = vec!["leaf".into()];
    g.groups[0].status = DynamicGroupStatus::Accepting;
    g.groups[0].merge_node_id = Some(merge.id.clone());
    g.groups[0].acceptance_node_id = Some(acceptance.id.clone());
    g.groups[0].terminal_node_ids = merge.depends_on.clone();
    let target = PromptFileAttemptLocator {
        node_id: acceptance.id.clone(),
        ..f.locator.clone()
    };
    g.nodes.extend([merge, acceptance]);
    let feeds = |g: &DynamicGraphState| branch.feeds(&source, "proposal", &target, g);
    assert!(feeds(&g));
    assert!(!branch.feeds(
        &source,
        "proposal",
        &PromptFileAttemptLocator {
            outer_attempt_id: Some("older".into()),
            ..target.clone()
        },
        &g
    ));
    for change in [
        (|g: &mut DynamicGraphState| g.nodes[0].outcome = Some(NodeOutcome::Failure))
            as fn(&mut DynamicGraphState),
        |g| g.groups[0].terminal_node_ids.clear(),
        |g| g.nodes[0].group_id = Some("other".into()),
        |g| g.nodes[1].outcome = Some(NodeOutcome::Failure),
        |g| g.nodes[1].depends_on.clear(),
        |g| g.nodes[2].depends_on.clear(),
        |g| g.groups[0].acceptance_node_id = Some("replacement".into()),
        |g| g.groups[0].parent_group_id = Some("nested".into()),
        |g| g.proposals[0].validation_status = DynamicProposalValidationStatus::Rejected,
        |g| g.proposals.push(g.proposals[0].clone()),
        |g| g.proposals[0].id = "replaced".into(),
        |g| g.proposals[0].dynamic_run_id = "other".into(),
        |g| g.proposals[0].parsed["next"] = json!({"type":"single", "node":{"id":"next", "kind":"worker", "title":"redo", "task":"redo"}}),
    ] {
        let mut other = g.clone();
        change(&mut other);
        assert!(!feeds(&other));
    }
}

#[test]
fn auto_publishes_the_visible_business_result_after_hidden_runtime_finalize() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut f = auto_worker(&task.owner);
    let mut g = graph(&f);
    let completed_run = f.run.clone();
    f.run = f.running();
    let source = allocate_auto(&f, &g).unwrap();
    let turn = begin_pass(&store, &task, &source);
    let original = turn.path().to_path_buf();
    let frozen = store
        .freeze(
            turn,
            &f.invocation(ConversationRunMode::Auto),
            &f.lifecycle,
            None,
        )
        .unwrap();
    assert!(
        store
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .unwrap()
            .draft
            .is_none()
    );
    std::fs::create_dir_all(&original).unwrap();
    std::fs::write(
        original.join("result.json"),
        br#"{"conclusion":"pass","note":"changed"}"#,
    )
    .unwrap();

    // PostTurnProjection replaces the latest ACP event, not the business author.
    let finalize_id = format!("artifact-finalize-{}-generation", f.locator.attempt_id);
    let control = DeliveryControl {
        business: &source,
        mode: UserPromptRenderMode::RuntimeFinalize,
        prompt_id: &finalize_id,
    };
    f.hidden_control(&finalize_id);
    assert!(allocate_auto(&f, &g).is_none());
    complete_auto_end(&mut g);
    f.run = completed_run;
    store
        .publish(
            frozen,
            &f.finish_with(DeliveryCompletion::Auto(&g)),
            Some(&control),
        )
        .expect("publish the completed visible turn, not the hidden finalize turn");
    let saved = store
        .load(&task.owner, &task.remote_task_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.source, source);
    assert!(matches!(
        saved.draft,
        Some(Delivery::Pass { note: None, .. })
    ));
}

#[test]
fn auto_hidden_control_requires_authorization_and_its_own_successful_event() {
    let (_tmp, paths, task) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let mut f = auto_worker(&task.owner);
    let mut g = graph(&f);
    let source = allocate_auto(&f, &g).unwrap();
    let turn = begin_pass(&store, &task, &source);
    let control = DeliveryControl {
        business: &source,
        mode: UserPromptRenderMode::RuntimeFinalize,
        prompt_id: "control",
    };
    f.hidden_control(control.prompt_id);
    complete_auto_end(&mut g);
    let finish = f.finish_with(DeliveryCompletion::Auto(&g));
    assert!(matches!(
        store.promote(turn, &finish),
        Err(StoreError::InvalidSource)
    ));
    assert!(!source.accepts_frozen(&finish, None));
    assert!(source.accepts_frozen(&finish, Some(&control)));
    let mut other = source.clone();
    other.prompt_event_id = "another-business-event".into();
    for unauthorized in [
        DeliveryControl {
            business: &other,
            ..control
        },
        DeliveryControl {
            mode: UserPromptRenderMode::RuntimeResume,
            ..control
        },
        DeliveryControl {
            prompt_id: "wrong-control",
            ..control
        },
    ] {
        assert!(!source.accepts_frozen(&finish, Some(&unauthorized)));
    }
    let accepts = |f: &DirectFixture, g: &DynamicGraphState| {
        source.accepts_frozen(&f.finish_with(DeliveryCompletion::Auto(g)), Some(&control))
    };
    f.lifecycle.latest_turn_status = AcpLatestTurnStatus::Failed;
    assert!(!accepts(&f, &g));
    f.lifecycle.latest_turn_status = AcpLatestTurnStatus::Completed;
    f.run.outcome = Some(RunOutcome::Failure);
    assert!(!accepts(&f, &g));
    f.run.outcome = Some(RunOutcome::Success);
    g.proposals[0].validation_status = DynamicProposalValidationStatus::Rejected;
    assert!(!accepts(&f, &g));
    g.proposals[0].validation_status = DynamicProposalValidationStatus::Accepted;
    f.lifecycle.prompt_event_id = Some("unrelated".into());
    assert!(!accepts(&f, &g));
    for event in [None, Some(" ".into()), Some(source.prompt_event_id.clone())] {
        f.prompt.prompt_event_id = event.clone();
        f.lifecycle.prompt_event_id = event;
        assert!(!accepts(&f, &g));
    }
}

#[test]
fn auto_accepts_only_the_unique_accepted_outer_end_in_the_same_graph() {
    let (_tmp, paths, task) = setup();
    let f = auto_worker(&task.owner);
    let mut g = graph(&f);
    g.nodes[0].kind = DynamicNodeKind::WorkflowInvocation;
    assert!(allocate_auto(&f, &g).is_none());
    g.nodes[0].kind = DynamicNodeKind::Worker;
    let source = allocate_auto(&f, &g).unwrap();
    let accepts =
        |g: &DynamicGraphState| source.accepts(&f.finish_with(DeliveryCompletion::Auto(g)));
    assert!(!accepts(&g));
    complete_auto_end(&mut g);
    assert!(accepts(&g));
    assert_recovered_pass(
        &paths,
        &task,
        &source,
        &f.finish_with(DeliveryCompletion::Auto(&g)),
    );
    g.proposals[0].validation_status = DynamicProposalValidationStatus::Rejected;
    assert!(!accepts(&g));
    g.proposals[0].validation_status = DynamicProposalValidationStatus::Accepted;
    g.proposals.push(g.proposals[0].clone());
    assert!(!accepts(&g));
    let mut other = g.nodes[0].clone();
    other.id = "other".into();
    g.nodes.push(other);
    g.proposals[1].source_node_id = "other".into();
    assert!(!accepts(&g));
    g.proposals[0].parsed["next"] = json!({"type":"single", "node":{"id":"other", "kind":"worker", "title":"next", "task":"next"}});
    assert!(!accepts(&g));
    g.proposals.remove(0);
    g.nodes.remove(0);
    g.proposals[0].source_node_id = "leaf".into();
    g.nodes[0].id = "leaf".into();
    g.nodes[0].group_id = Some("group".into());
    g.groups.push(serde_json::from_value(json!({
        "version":VERSION,"id":"group","dynamicRunId":"dynamic","status":"closed","depth":0,"rootNodeIds":[],"terminalNodeIds":[],
        "targetWorkspaceId":"main","childWorkspaceIds":[],"createdByNodeId":"root", "acceptanceNodeId":"leaf",
        "merge":{"title":"merge","task":"merge"},"acceptance":{"title":"check","task":"check"},"createdAt":"1","updatedAt":"2"
    })).unwrap());
    assert!(!accepts(&g));
    g.nodes[0].kind = DynamicNodeKind::Acceptance;
    assert!(accepts(&g));
    g.groups[0].parent_group_id = Some("outer".into());
    assert!(!accepts(&g));
    g.groups[0].parent_group_id = None;
    g.run.parent_attempt_id = "other-attempt".into();
    assert!(!accepts(&g));
}
