use super::super::{DeliveryStore, DeliveryTask, DeliveryTurn, StoreError};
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

/// A private store root under a temporary user directory, and a valid task in it.
pub(super) fn setup() -> (tempfile::TempDir, GoldBandPaths, DeliveryTask) {
    let temp = tempfile::tempdir().unwrap();
    let mut paths = GoldBandPaths::new(temp.path().to_str().unwrap());
    paths.user_gold_band_root = temp.path().join("home").try_into().unwrap();
    paths.runtime_root = paths
        .user_gold_band_root
        .join("projects")
        .join(&paths.project_id);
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
            task_uuid: "59c66833-4ebf-46b0-8baf-2566a0649b15".into(),
            run_uuid: "f23cedf2-45a1-4d48-bc8f-4fd48aef461c".into(),
        },
        remote_task_id: "remote-1".into(),
        flow_run_id: "flow-1".into(),
        flow_node_id: "dev".into(),
        flow_round: 1,
    };
    (temp, paths, task)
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
            DeliveryCompletion::Direct { .. } | DeliveryCompletion::FollowUp { .. } => {
                ConversationRunMode::Direct
            }
            DeliveryCompletion::Workflow { .. } => ConversationRunMode::Workflow,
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
fn managed_resume_delivery_requires_its_visible_turn_and_terminal_queue() {
    let mut f = DirectFixture::new(&owner(), "resume-input", 1);
    let running = f.running();
    let call = DeliveryInvocation {
        run: &running,
        ..f.invocation(ConversationRunMode::Direct)
    };
    assert!(DeliverySource::direct(&call, DirectDeliveryTurn::Conversation).is_none());
    let source = DeliverySource::direct(&call, DirectDeliveryTurn::ContinueRemoteWork)
        .expect("the managed continuation authors a delivery while its original Run is running");
    assert!(source.can_freeze(&call, &f.lifecycle, None));
    assert!(!source.accepts(&f.finish()), "stale first-turn finish");
    if let RuntimeLifecycleEvent::AcpTurnFinished { turn_id, .. } = &mut f.event {
        turn_id.clone_from(&f.prompt.prompt_id);
    }
    assert!(source.accepts(&f.finish()));
    f.prompt.hidden_from_chat = true;
    assert!(!source.accepts(&f.finish()));
    f.prompt.hidden_from_chat = false;
    if let RuntimeLifecycleEvent::AcpTurnFinished { batch_progress, .. } = &mut f.event {
        batch_progress.continues = true;
    }
    assert!(!source.accepts(&f.finish()));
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

#[test]
fn admitted_follow_up_requires_the_actual_terminal_operation_and_empty_queue() {
    let mut f = DirectFixture::new(&owner(), "reply", 0);
    let mut admitted = AcpLifecycleOwner {
        turn_id: "reply".into(),
        operation_id: "operation".into(),
        revision: 4,
    };
    f.lifecycle.operation_id = Some(admitted.operation_id.clone());
    f.lifecycle.revision = 5;
    let source = DeliverySource::direct(
        &f.invocation(ConversationRunMode::Direct),
        DirectDeliveryTurn::ContinueRemoteWork,
    )
    .unwrap();
    let accepts = |admitted: &AcpLifecycleOwner, f: &DirectFixture| {
        let finish = f.finish_with(DeliveryCompletion::FollowUp {
            owner: admitted,
            queue: &f.queue,
        });
        assert!(!f.source.accepts(&finish));
        source.accepts(&finish)
    };
    assert!(accepts(&admitted, &f));
    admitted.revision -= 1;
    assert!(!accepts(&admitted, &f));
    admitted.revision += 1;
    admitted.operation_id = "other".into();
    assert!(!accepts(&admitted, &f));
    admitted.operation_id = "operation".into();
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
    assert!(!accepts(&admitted, &f));
}

fn begin_pass(store: &DeliveryStore, task: &DeliveryTask, source: &DeliverySource) -> DeliveryTurn {
    let turn = store.begin(task, None, source.clone(), 0).unwrap();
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
fn workflow_files_require_the_exact_claim_and_store_root() {
    let (_tmp, paths, task) = setup();
    let (_other, other_paths, _) = setup();
    let store = DeliveryStore::open(&paths).unwrap();
    let other = DeliveryStore::open(&other_paths).unwrap();
    let mut foreign = task.clone();
    foreign.flow_round += 1;
    for (index, shared) in [
        store.workflow_files(&foreign).unwrap(),
        other.workflow_files(&task).unwrap(),
    ]
    .into_iter()
    .enumerate()
    {
        let f = DirectFixture::new(&task.owner, "worker", index as u32);
        let source = DeliverySource::dispatched_workflow(&DeliveryInvocation {
            run: &f.running(),
            ..f.invocation(ConversationRunMode::Workflow)
        })
        .unwrap();
        let turn = store.begin(&task, None, source, index as u64).unwrap();
        assert!(matches!(
            turn.with_shared_files(shared),
            Err(StoreError::InvalidSource)
        ));
    }
}

#[test]
fn workflow_requires_a_real_successful_final_worker_at_the_current_cursor() {
    let workflow = validate_workflow(serde_json::from_value(json!({
        "version": VERSION, "id": "delivery", "entry": "stage",
        "nodes": [
            {"type":"worker", "id":"stage", "provider":"claude-acp"},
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
