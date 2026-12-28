//! Only the business invocation and its locator survive allocation, never the Run, queue or graph.
use serde::{Deserialize, Serialize};

use crate::{
    acp::{
        branches::ROOT_BRANCH_ID,
        events::{
            AcpLatestTurnStatus, AcpLifecycleHeader, AcpLifecycleOwner, AcpLiveTurnActivity,
            AcpPromptRetryState,
        },
        interaction::AcpPromptInteractionIdentity,
        prompt_queue::PromptQueue,
    },
    app::{AcpTurnOutcome, INITIAL_DIRECT_TURN_ID, RuntimeLifecycleEvent},
    config::{ConversationRunMode, RemoteRetryOwner},
    domain::{NodeOutcome, NodeType, RunOutcome, RunStatus},
    dsl::{NodeDsl, ValidatedWorkflow},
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

/// Recorded when scheduling a hidden control; never inferred from the latest ACP event.
pub struct DeliveryControl<'a> {
    pub business: &'a DeliverySource,
    pub mode: UserPromptRenderMode,
    pub prompt_id: &'a str,
}

/// The actual ACP invocation after retry identity assignment; use its current attempt at finish.
pub struct DeliveryInvocation<'a> {
    pub mode: ConversationRunMode,
    pub locator: &'a PromptFileAttemptLocator,
    pub run: &'a RunState,
    pub prompt: &'a AcpPromptRetryState,
}

/// The caller holds the admission boundary while checking these snapshots and promoting.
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
    /// A successful single-Agent reply, settled before the desktop drains its queue.
    FollowUp {
        owner: &'a AcpLifecycleOwner,
        queue: &'a PromptQueue,
    },
    Workflow {
        workflow: &'a ValidatedWorkflow,
        node: &'a NodeState,
    },
}

/// A Workflow end checked against one frozen author; proves nothing about the live Run.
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
            // A foreground resume continues the original Run. A later admitted
            // follow-up instead belongs to a Run that has already succeeded.
            DirectDeliveryTurn::ContinueRemoteWork => {
                call.prompt.prompt_id != INITIAL_DIRECT_TURN_ID
                    && (running(call.run) || successful(call.run))
            }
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

    pub(super) fn is_workflow(&self) -> bool {
        self.producer == Producer::Workflow
    }

    /// Dispatch already checked the static Worker and chose its access level.
    pub(crate) fn dispatched_workflow(call: &DeliveryInvocation<'_>) -> Option<Self> {
        if !running(call.run) {
            return None;
        }
        Self::from_call(call, Producer::Workflow)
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
        self.valid_identity()
            && self.locator.project_id == owner.project_id
            && self.locator.task_uuid.as_ref() == Some(&owner.task_uuid)
            && self.run_uuid == owner.run_uuid
    }

    fn valid_identity(&self) -> bool {
        let l = &self.locator;
        // A static node runs in the Run's own attempt: it has no outer node.
        l.outer_node_id.is_none()
            && l.outer_attempt_id.is_none()
            // ACP increments with saturating_add. A saturated retry is ambiguous.
            && l.branch_id == ROOT_BRANCH_ID
            && safe_file_name(&l.task_id)
            && safe_file_name(&l.run_id)
            && safe_file_name(&l.round_id)
            && safe_file_name(&l.node_id)
            && safe_file_name(&l.attempt_id)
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
            && run.current_node.as_ref() == Some(&l.node_id)
            && run.current_attempt.as_ref() == Some(&l.attempt_id)
    }

    /// A completed business turn may be frozen before the graph selects its End.
    pub(crate) fn can_freeze(
        &self,
        call: &DeliveryInvocation<'_>,
        lifecycle: &AcpLifecycleHeader,
        pending: Option<&AcpPromptInteractionIdentity>,
    ) -> bool {
        (running(call.run) || successful(call.run))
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
        if let DeliveryCompletion::FollowUp { owner, .. } = &finish.completion
            && (finish.lifecycle.operation_id.as_ref() != Some(&owner.operation_id)
                || owner.revision.checked_add(1) != Some(finish.lifecycle.revision))
        {
            return false;
        }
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
                self.producer == Producer::Workflow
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
        (self.producer == Producer::Workflow && self.accepts_completion(&completion))
            .then_some(VerifiedRunEnd(self))
    }

    fn accepts_completion(&self, completion: &DeliveryCompletion<'_>) -> bool {
        let l = &self.locator;
        match (&self.producer, completion) {
            (
                Producer::Direct(DirectDeliveryTurn::ContinueRemoteWork),
                DeliveryCompletion::FollowUp { owner, queue },
            ) => {
                queue.items.is_empty()
                    && owner.turn_id == self.prompt_id
                    && valid_key(&owner.operation_id)
            }
            (Producer::Direct(turn), DeliveryCompletion::Direct { event, queue }) => {
                // Runtime uses a fixed identity for the first turn; the prompt identity was checked above.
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
                successful_final_worker(l, workflow, node)
            }
            _ => false,
        }
    }
}

/// Identity precedes outcome; only the matching event may consume a candidate.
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

/// Initial publication and a later single-Agent follow-up require the same terminal Worker.
pub(crate) fn successful_final_worker(
    l: &PromptFileAttemptLocator,
    workflow: &ValidatedWorkflow,
    node: &NodeState,
) -> bool {
    // A successful sink ends the path; only the terminal Run cursor can be that sink.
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

/// Only a static Worker whose success ends the path can author a draft.
/// Failure edges may still route to rework or a new round.
pub(crate) fn final_worker(workflow: &ValidatedWorkflow, id: &str) -> bool {
    matches!(workflow.get_node(id), Some(NodeDsl::Worker(_)))
        && workflow
            .raw
            .edges
            .iter()
            .filter(|edge| edge.from == id && edge.on == crate::dsl::EdgeOutcome::Success)
            .all(|edge| edge.to == crate::dsl::END_NODE)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::DirectFixture;
