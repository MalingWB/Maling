//! Only the business invocation and its locator survive allocation. Never persist a
//! copy of the Run, queue or graph, or infer the author from a completion directory.
use serde::{Deserialize, Serialize};

use crate::{
    acp::{
        branches::ROOT_BRANCH_ID,
        events::{
            AcpLatestTurnStatus, AcpLifecycleHeader, AcpLiveTurnActivity, AcpPromptRetryState,
        },
        interaction::AcpPromptInteractionIdentity,
        prompt_queue::PromptQueue,
    },
    app::{self, AcpTurnOutcome, INITIAL_DIRECT_TURN_ID, RuntimeLifecycleEvent},
    config::{ConversationRunMode, RemoteRetryOwner},
    domain::{NodeOutcome, NodeType, RunOutcome, RunStatus},
    dsl::{NodeDsl, ValidatedWorkflow},
    dynamic::{
        DynamicGraphState, DynamicGroupState, DynamicGroupStatus, DynamicNext,
        DynamicNodeCompletion, DynamicNodeKind, DynamicNodeState, DynamicNodeStatus,
        DynamicProposalValidationStatus, DynamicRunStatus, dynamic_graph_has_active_leaf,
        validate_dynamic_group_state, validate_dynamic_node_state, validate_dynamic_run_state,
    },
    multica_delivery::{safe_file_name, valid_key},
    provider::{UserPromptRenderMode, workspace_files::PromptFileAttemptLocator},
    runtime::{
        NodeState, RunState, RuntimeExecutionPhase, validate_node_state, validate_run_state,
    },
};

/// Supplied by the caller that admits the business turn, not inferred from text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DirectDeliveryTurn {
    Initial,
    ContinueRemoteWork,
    Conversation,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Producer {
    Direct(DirectDeliveryTurn),
    Workflow,
    Auto,
    // Only the invocation identity is shared with authors. This capability
    // cannot begin a draft or cross the persistence boundary.
    #[serde(skip)]
    AutoMaterials,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeliverySource {
    pub locator: PromptFileAttemptLocator,
    pub run_uuid: String,
    pub prompt_id: String,
    pub prompt_event_id: String,
    pub retry_attempt: u32,
    producer: Producer,
}

/// Recorded by the caller when it schedules a hidden control for this business
/// invocation. Never infer authorization from the latest ACP event or its name.
pub struct DeliveryControl<'a> {
    pub business: &'a DeliverySource,
    pub mode: UserPromptRenderMode,
    pub prompt_id: &'a str,
}

/// Borrow the actual ACP invocation after retry identity assignment. At finish,
/// use the current attempt's facts, not the saved source or a timeline search.
pub struct DeliveryInvocation<'a> {
    pub mode: ConversationRunMode,
    pub locator: &'a PromptFileAttemptLocator,
    pub run: &'a RunState,
    pub prompt: &'a AcpPromptRetryState,
}

/// The caller must hold the admission boundary against new turns while checking
/// these current snapshots and promoting the candidate.
pub struct DeliveryFinish<'a> {
    pub current: DeliveryInvocation<'a>,
    pub lifecycle: &'a AcpLifecycleHeader,
    pub pending_interaction: Option<&'a AcpPromptInteractionIdentity>,
    pub completion: DeliveryCompletion<'a>,
}

pub enum DeliveryCompletion<'a> {
    Direct {
        event: &'a RuntimeLifecycleEvent,
        queue: &'a PromptQueue,
    },
    Workflow {
        workflow: &'a ValidatedWorkflow,
        node: &'a NodeState,
    },
    Auto(&'a DynamicGraphState),
}

/// A Workflow/AUTO end checked against one frozen author before writer admission.
/// This proves nothing about the live Run, claim or ACP turn.
pub(crate) struct VerifiedRunEnd<'a>(&'a DeliverySource);

impl VerifiedRunEnd<'_> {
    pub(super) fn accepts(
        self,
        source: &DeliverySource,
        current: &DeliveryInvocation<'_>,
        lifecycle: &AcpLifecycleHeader,
        pending: Option<&AcpPromptInteractionIdentity>,
        control: Option<&DeliveryControl<'_>>,
    ) -> bool {
        self.0 == source && source.accepts_live(current, lifecycle, pending, control)
    }
}

impl DeliverySource {
    pub fn direct(call: &DeliveryInvocation<'_>, turn: DirectDeliveryTurn) -> Option<Self> {
        let eligible = match turn {
            DirectDeliveryTurn::Initial => running(call.run),
            // The same already-successful Run owns the follow-up. It will not
            // emit another RunCompleted, and its original turn is not the author.
            DirectDeliveryTurn::ContinueRemoteWork => successful(call.run),
            DirectDeliveryTurn::Conversation => false,
        };
        if !eligible {
            return None;
        }
        Self::from_call(call, Producer::Direct(turn))
    }

    pub fn workflow(call: &DeliveryInvocation<'_>, workflow: &ValidatedWorkflow) -> Option<Self> {
        if !final_worker(workflow, &call.locator.node_id) {
            return None;
        }
        Self::dispatched_workflow(call)
    }

    /// The Author handle already checked this attempt's final Worker at dispatch.
    pub(crate) fn dispatched_workflow(call: &DeliveryInvocation<'_>) -> Option<Self> {
        if !running(call.run) {
            return None;
        }
        Self::from_call(call, Producer::Workflow)
    }

    pub fn auto(call: &DeliveryInvocation<'_>, graph: &DynamicGraphState) -> Option<Self> {
        if !running(call.run) || graph.run.status != DynamicRunStatus::Running {
            return None;
        }
        let node = graph
            .nodes
            .iter()
            .find(|node| node.id == call.locator.node_id)?;
        if node.status != DynamicNodeStatus::Running || !outer_candidate(call.locator, graph, node)
        {
            return None;
        }
        Self::from_call(call, Producer::Auto)
    }

    pub(crate) fn auto_materials(
        call: &DeliveryInvocation<'_>,
        graph: &DynamicGraphState,
        branch: &AutoBranch,
    ) -> Option<Self> {
        if !AutoBranch::outer_running(call.run) || !branch.running(call.locator, graph) {
            return None;
        }
        Self::from_call(call, Producer::AutoMaterials)
    }

    pub(crate) fn matches_material_turn(
        &self,
        prompt: &AcpPromptRetryState,
        lifecycle: &AcpLifecycleHeader,
    ) -> bool {
        self.producer == Producer::AutoMaterials
            && completed_prompt(prompt, lifecycle, None)
            && if prompt.hidden_from_chat {
                // The caller separately checks the exact admitted control owner.
                prompt.prompt_event_id.as_ref() != Some(&self.prompt_event_id)
            } else {
                self.matches_business(prompt)
            }
    }

    fn from_call(call: &DeliveryInvocation<'_>, producer: Producer) -> Option<Self> {
        let source = Self {
            locator: call.locator.clone(),
            run_uuid: call.run.uuid.clone()?,
            prompt_id: call.prompt.prompt_id.clone(),
            prompt_event_id: call.prompt.prompt_event_id.clone()?,
            retry_attempt: call.prompt.retry_attempt,
            producer,
        };
        (!call.prompt.hidden_from_chat && source.valid_identity() && source.matches_execution(call))
            .then_some(source)
    }

    pub(super) fn validate(&self, owner: &RemoteRetryOwner) -> bool {
        self.producer != Producer::AutoMaterials
            && self.valid_identity()
            && self.locator.project_id == owner.project_id
            && self.locator.task_uuid.as_ref() == Some(&owner.task_uuid)
            && self.run_uuid == owner.run_uuid
    }

    fn valid_identity(&self) -> bool {
        let l = &self.locator;
        let outer = match self.producer {
            Producer::Direct(DirectDeliveryTurn::Conversation) => return false,
            Producer::Direct(_) | Producer::Workflow => {
                l.outer_node_id.is_none() && l.outer_attempt_id.is_none()
            }
            Producer::Auto | Producer::AutoMaterials => {
                l.outer_node_id.as_deref().is_some_and(safe_file_name)
                    && l.outer_attempt_id.as_deref().is_some_and(safe_file_name)
            }
        };
        // ACP increments with saturating_add. A saturated retry is ambiguous.
        outer
            && l.branch_id == ROOT_BRANCH_ID
            && [
                &l.task_id,
                &l.run_id,
                &l.round_id,
                &l.node_id,
                &l.attempt_id,
            ]
            .into_iter()
            .all(|s| safe_file_name(s))
            && valid_key(&l.project_id)
            && l.task_uuid.as_deref().is_some_and(valid_key)
            && valid_key(&self.run_uuid)
            && valid_key(&self.prompt_id)
            && valid_key(&self.prompt_event_id)
            && self.retry_attempt != u32::MAX
    }

    fn matches_business(&self, prompt: &AcpPromptRetryState) -> bool {
        !prompt.hidden_from_chat
            && prompt.prompt_id == self.prompt_id
            && prompt.prompt_event_id.as_ref() == Some(&self.prompt_event_id)
            && prompt.retry_attempt == self.retry_attempt
    }

    fn matches_execution(&self, call: &DeliveryInvocation<'_>) -> bool {
        let mode = match self.producer {
            Producer::Direct(_) => ConversationRunMode::Direct,
            Producer::Workflow => ConversationRunMode::Workflow,
            Producer::Auto | Producer::AutoMaterials => ConversationRunMode::Auto,
        };
        let run = call.run;
        let l = &self.locator;
        call.mode == mode
            && call.locator == l
            && run.execution.remote_managed == Some(true)
            && !run.is_sealed()
            && validate_run_state(run).is_ok()
            && run.execution.locator == run.current_execution_locator()
            && run.uuid.as_ref() == Some(&self.run_uuid)
            && run.task_uuid == l.task_uuid
            && run.task_id == l.task_id
            && run.id == l.run_id
            && run.current_round.as_ref() == Some(&l.round_id)
            && run.current_node.as_ref() == Some(l.outer_node_id.as_ref().unwrap_or(&l.node_id))
            && run.current_attempt.as_ref()
                == Some(l.outer_attempt_id.as_ref().unwrap_or(&l.attempt_id))
    }

    /// A completed business turn may be frozen before the graph selects its End.
    pub(crate) fn can_freeze(
        &self,
        call: &DeliveryInvocation<'_>,
        lifecycle: &AcpLifecycleHeader,
        pending: Option<&AcpPromptInteractionIdentity>,
    ) -> bool {
        let eligible = match self.producer {
            Producer::AutoMaterials => AutoBranch::outer_running(call.run),
            _ => running(call.run) || successful(call.run),
        };
        eligible
            && self.matches_business(call.prompt)
            && self.matches_execution(call)
            && completed_prompt(call.prompt, lifecycle, pending)
    }

    pub fn accepts(&self, finish: &DeliveryFinish<'_>) -> bool {
        self.accepts_frozen(finish, None)
    }

    pub(super) fn accepts_frozen(
        &self,
        finish: &DeliveryFinish<'_>,
        control: Option<&DeliveryControl<'_>>,
    ) -> bool {
        self.accepts_live(
            &finish.current,
            finish.lifecycle,
            finish.pending_interaction,
            control,
        ) && self.accepts_completion(&finish.completion)
    }

    fn accepts_live(
        &self,
        current: &DeliveryInvocation<'_>,
        lifecycle: &AcpLifecycleHeader,
        pending: Option<&AcpPromptInteractionIdentity>,
        control: Option<&DeliveryControl<'_>>,
    ) -> bool {
        let prompt = current.prompt;
        let matches_turn = match control {
            None => self.matches_business(prompt),
            Some(control) => {
                matches!(self.producer, Producer::Workflow | Producer::Auto)
                    && control.business == self
                    && matches!(
                        control.mode,
                        UserPromptRenderMode::RuntimeFinalize | UserPromptRenderMode::RuntimeRepair
                    )
                    && prompt.hidden_from_chat
                    && valid_key(control.prompt_id)
                    && prompt.prompt_id == control.prompt_id
                    && prompt.prompt_event_id.as_ref() != Some(&self.prompt_event_id)
            }
        };
        matches_turn
            && successful(current.run)
            && self.matches_execution(current)
            && completed_prompt(prompt, lifecycle, pending)
    }

    pub(crate) fn verify_run_end(
        &self,
        completion: DeliveryCompletion<'_>,
    ) -> Option<VerifiedRunEnd<'_>> {
        (matches!(self.producer, Producer::Workflow | Producer::Auto)
            && self.accepts_completion(&completion))
        .then_some(VerifiedRunEnd(self))
    }

    fn accepts_completion(&self, completion: &DeliveryCompletion<'_>) -> bool {
        let l = &self.locator;
        match (self.producer, completion) {
            (Producer::Direct(turn), DeliveryCompletion::Direct { event, queue }) => {
                // Runtime uses a fixed notification identity for the first turn;
                // the actual prompt/retry identity was checked independently above.
                let expected = match turn {
                    DirectDeliveryTurn::Initial => INITIAL_DIRECT_TURN_ID,
                    DirectDeliveryTurn::ContinueRemoteWork => &self.prompt_id,
                    DirectDeliveryTurn::Conversation => return false,
                };
                queue.items.is_empty()
                    && direct_event_matches(l, expected, event)
                    && matches!(event, RuntimeLifecycleEvent::AcpTurnFinished {
                        outcome: AcpTurnOutcome::Completed, batch_progress, ..
                    } if !batch_progress.continues)
            }
            (Producer::Workflow, DeliveryCompletion::Workflow { workflow, node }) => {
                // A successful sink ends the path. Only the terminal Run cursor
                // can be that sink, not another static sink or a failed attempt.
                validate_node_state(node).is_ok()
                    && node.run_id == l.run_id
                    && node.round_id == l.round_id
                    && node.node_id == l.node_id
                    && node.attempt_id == l.attempt_id
                    && node.node_type == NodeType::Worker
                    && !node.manual_check_pending
                    && node.status == RunStatus::Completed
                    && node.outcome == Some(NodeOutcome::Success)
                    && final_worker(workflow, &node.node_id)
            }
            (Producer::Auto, DeliveryCompletion::Auto(graph)) => accepted_end(l, graph),
            _ => false,
        }
    }
}

/// Identity precedes outcome: only the matching event may consume a candidate,
/// including a cancellation or a nonterminal batch reply.
pub(crate) fn direct_event_matches(
    locator: &PromptFileAttemptLocator,
    expected_turn: &str,
    event: &RuntimeLifecycleEvent,
) -> bool {
    let RuntimeLifecycleEvent::AcpTurnFinished {
        project_id,
        task_id,
        task_uuid,
        run_id,
        round_id,
        node_id,
        attempt_id,
        outer_node_id: None,
        outer_attempt_id: None,
        turn_id,
        ..
    } = event
    else {
        return false;
    };
    turn_id == expected_turn
        && project_id == &locator.project_id
        && task_id == &locator.task_id
        && task_uuid == &locator.task_uuid
        && run_id == &locator.run_id
        && round_id == &locator.round_id
        && node_id == &locator.node_id
        && attempt_id == &locator.attempt_id
}

fn completed_prompt(
    prompt: &AcpPromptRetryState,
    lifecycle: &AcpLifecycleHeader,
    pending: Option<&AcpPromptInteractionIdentity>,
) -> bool {
    pending.is_none()
        && lifecycle.turn_id.as_ref() == Some(&prompt.prompt_id)
        && prompt.prompt_event_id.as_deref().is_some_and(valid_key)
        && lifecycle.prompt_event_id == prompt.prompt_event_id
        && lifecycle.live_turn_activity == AcpLiveTurnActivity::Idle
        && lifecycle.latest_turn_status == AcpLatestTurnStatus::Completed
        && lifecycle.turn_error.is_none()
}

fn running(run: &RunState) -> bool {
    // ACP assigns the retry identity before provider acceptance advances StartingNode.
    run.status == RunStatus::Running
        && matches!(
            run.execution.phase,
            RuntimeExecutionPhase::StartingNode | RuntimeExecutionPhase::RunningNode
        )
}

fn successful(run: &RunState) -> bool {
    run.status == RunStatus::Completed
        && run.outcome == Some(RunOutcome::Success)
        && run.execution.phase == RuntimeExecutionPhase::Terminal
}

/// A marked intermediate worker offers files to its direct successor; the
/// marker never grants permission to author the task's delivery draft.
pub(crate) const MATERIALS_MARKER: &str = "<!-- gold-band:upstream-upload -->";

fn declares_materials(goal: Option<&str>, profile_content: Option<&str>) -> bool {
    [goal, profile_content]
        .into_iter()
        .flatten()
        .any(|text| text.contains(MATERIALS_MARKER))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkflowDesignation {
    Final,
    Materials,
    Prohibited,
}

/// A successful sink always authors the draft, even when marked. Failure
/// edges are rework paths and do not disqualify a successful sink.
pub(crate) fn workflow_node_designation(
    workflow: &crate::dsl::ValidatedWorkflow,
    node_id: &str,
    goal: Option<&str>,
    profile_content: Option<&str>,
) -> WorkflowDesignation {
    let is_sink = workflow
        .raw
        .edges
        .iter()
        .filter(|edge| edge.from == node_id && edge.on == crate::dsl::EdgeOutcome::Success)
        .all(|edge| edge.to == crate::dsl::END_NODE);
    if is_sink {
        WorkflowDesignation::Final
    } else if declares_materials(goal, profile_content) {
        WorkflowDesignation::Materials
    } else {
        WorkflowDesignation::Prohibited
    }
}

/// The one static node whose successful completion carries the Run's deliverable.
/// Call sites offer the turn with this same predicate the source will be checked by.
pub(crate) fn final_worker(workflow: &ValidatedWorkflow, id: &str) -> bool {
    // Profile markers can only distinguish Materials from Prohibited, never Final.
    matches!(workflow.get_node(id), Some(NodeDsl::Worker(worker))
        if workflow_node_designation(workflow, id, worker.goal.as_deref(), None)
            == WorkflowDesignation::Final)
}

fn dynamic_leaf(
    l: &PromptFileAttemptLocator,
    graph: &DynamicGraphState,
    node: &DynamicNodeState,
) -> bool {
    let run = &graph.run;
    run.parent_run_id == l.run_id
        && run.parent_round_id == l.round_id
        && l.outer_node_id.as_ref() == Some(&run.parent_node_id)
        && l.outer_attempt_id.as_ref() == Some(&run.parent_attempt_id)
        && validate_dynamic_run_state(run).is_ok()
        && validate_dynamic_node_state(node).is_ok()
        && node.dynamic_run_id == run.id
        && node.id == l.node_id
        && app::dynamic_attempt_id(node) == l.attempt_id
        && node.child_run_id.is_none()
}

/// A dynamic leaf that may end the outer node directly, not a branch or child Run.
pub(crate) fn outer_candidate(
    l: &PromptFileAttemptLocator,
    graph: &DynamicGraphState,
    node: &DynamicNodeState,
) -> bool {
    dynamic_leaf(l, graph, node)
        && matches!(
            node.kind,
            DynamicNodeKind::Worker | DynamicNodeKind::Acceptance
        )
        && app::dynamic_end_summary_is_outer_handoff(graph, node)
}

fn unique_node<'a>(graph: &'a DynamicGraphState, id: &str) -> Option<&'a DynamicNodeState> {
    let mut nodes = graph.nodes.iter().filter(|node| node.id == id);
    let node = nodes.next()?;
    nodes.next().is_none().then_some(node)
}

fn top_group<'a>(
    graph: &'a DynamicGraphState,
    node: &DynamicNodeState,
) -> Option<&'a DynamicGroupState> {
    let id = node.group_id.as_ref()?;
    let mut groups = graph.groups.iter().filter(|group| &group.id == id);
    let group = groups.next()?;
    (groups.next().is_none()
        && group.parent_group_id.is_none()
        && group.dynamic_run_id == graph.run.id)
        .then_some(group)
}

/// A dynamic attempt is fixed. The scheduler's execution ID, not that attempt,
/// distinguishes a new invocation of the same branch after pause/continue.
pub(crate) struct AutoBranch {
    dynamic_run_id: String,
    group_id: String,
    pub(crate) execution_id: String,
}

impl AutoBranch {
    pub(crate) fn declared(
        locator: &PromptFileAttemptLocator,
        graph: &DynamicGraphState,
        node: &DynamicNodeState,
        profile: Option<&str>,
    ) -> Option<Self> {
        if !declares_materials(Some(&node.task), profile) {
            return None;
        }
        let branch = Self {
            dynamic_run_id: graph.run.id.clone(),
            group_id: node.group_id.clone()?,
            execution_id: node.runtime_execution_id.clone()?,
        };
        branch.running_node(locator, graph, node).then_some(branch)
    }

    // A sibling's End checkpoints its worktree while our leaf remains active.
    // The aggregate phase is not the leaf's execution lease.
    pub(crate) fn outer_running(run: &RunState) -> bool {
        running(run)
            || (run.status == RunStatus::Running
                && run.execution.phase == RuntimeExecutionPhase::PreparingWorkspace)
    }

    pub(crate) fn running(&self, l: &PromptFileAttemptLocator, graph: &DynamicGraphState) -> bool {
        unique_node(graph, &l.node_id).is_some_and(|node| self.running_node(l, graph, node))
    }

    fn running_node(
        &self,
        l: &PromptFileAttemptLocator,
        graph: &DynamicGraphState,
        node: &DynamicNodeState,
    ) -> bool {
        graph.run.status == DynamicRunStatus::Running
            && graph.run.id == self.dynamic_run_id
            && node.kind == DynamicNodeKind::Worker
            && node.status == DynamicNodeStatus::Running
            && node.runtime_execution_id.as_ref() == Some(&self.execution_id)
            && valid_key(&self.execution_id)
            && dynamic_leaf(l, graph, node)
            && top_group(graph, node).is_some_and(|group| {
                group.id == self.group_id
                    && group.status == DynamicGroupStatus::Open
                    && validate_dynamic_group_state(group).is_ok()
            })
    }

    /// Called after the scheduler has applied the matching execution, and again
    /// at Acceptance. A rejected proposal followed by a valid repair is allowed.
    pub(crate) fn accepted_end<'a>(
        &self,
        source: &DeliverySource,
        graph: &'a DynamicGraphState,
    ) -> Option<&'a str> {
        let l = &source.locator;
        let node = unique_node(graph, &l.node_id)?;
        let group = top_group(graph, node)?;
        if source.producer != Producer::AutoMaterials
            || graph.run.id != self.dynamic_run_id
            || group.id != self.group_id
            || node.kind != DynamicNodeKind::Worker
            || !dynamic_leaf(l, graph, node)
            || !completed_successfully(node)
            || !group.terminal_node_ids.contains(&node.id)
        {
            return None;
        }
        let mut accepted = graph.proposals.iter().filter(|p| {
            p.source_node_id == node.id
                && p.validation_status == DynamicProposalValidationStatus::Accepted
        });
        let end = accepted.next()?;
        if accepted.next().is_some()
            || end.dynamic_run_id != self.dynamic_run_id
            || !valid_key(&end.id)
        {
            return None;
        }
        let completion: DynamicNodeCompletion = serde_json::from_value(end.parsed.clone()).ok()?;
        matches!(completion.next, DynamicNext::End).then_some(end.id.as_str())
    }

    pub(crate) fn feeds(
        &self,
        source: &DeliverySource,
        proposal_id: &str,
        target: &PromptFileAttemptLocator,
        graph: &DynamicGraphState,
    ) -> bool {
        let Some(acceptance) = unique_node(graph, &target.node_id) else {
            return false;
        };
        let Some(group) = top_group(graph, acceptance) else {
            return false;
        };
        let Some(merge) = group
            .merge_node_id
            .as_deref()
            .and_then(|id| unique_node(graph, id))
        else {
            return false;
        };
        let l = &source.locator;
        l.project_id == target.project_id
            && l.task_id == target.task_id
            && l.task_uuid == target.task_uuid
            && l.branch_id == target.branch_id
            && graph.run.status == DynamicRunStatus::Running
            && group.id == self.group_id
            && group.status == DynamicGroupStatus::Accepting
            && group.acceptance_node_id.as_ref() == Some(&acceptance.id)
            && acceptance.kind == DynamicNodeKind::Acceptance
            && acceptance.status == DynamicNodeStatus::Running
            && outer_candidate(target, graph, acceptance)
            && acceptance.depends_on.as_slice() == std::slice::from_ref(&merge.id)
            && merge.kind == DynamicNodeKind::Merge
            && merge.group_id == acceptance.group_id
            && merge.dynamic_run_id == self.dynamic_run_id
            && merge.child_run_id.is_none()
            && completed_successfully(merge)
            && merge.depends_on.contains(&l.node_id)
            && self.accepted_end(source, graph) == Some(proposal_id)
    }
}

fn completed_successfully(node: &DynamicNodeState) -> bool {
    node.status == DynamicNodeStatus::Completed
        && node.outcome == Some(NodeOutcome::Success)
        && node.runtime_execution_id.is_none()
        && node.runtime_execution_phase == Some(RuntimeExecutionPhase::Terminal)
}

fn accepted_end(l: &PromptFileAttemptLocator, graph: &DynamicGraphState) -> bool {
    if graph.run.status != DynamicRunStatus::Completed
        || graph.run.outcome != Some(RunOutcome::Success)
        || dynamic_graph_has_active_leaf(graph)
    {
        return false;
    }
    let Ok(completions) = app::accepted_dynamic_completions(graph) else {
        return false;
    };
    // Do not let a duplicate or foreign accepted proposal collapse into the
    // orchestrator's node-keyed map and select an ambiguous author.
    let accepted = graph
        .proposals
        .iter()
        .filter(|p| p.validation_status == DynamicProposalValidationStatus::Accepted);
    if accepted.clone().any(|p| p.dynamic_run_id != graph.run.id)
        || accepted.count() != completions.len()
    {
        return false;
    }
    app::authoritative_dynamic_completion(graph, &completions)
        .is_ok_and(|(node, _)| outer_candidate(l, graph, node))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::DirectFixture;
