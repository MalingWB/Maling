use super::{
    AcpLiveEventContext, AcpTurnBatchProgress, AcpTurnOutcome, App, RuntimeLifecycleEvent,
    make_turn_dedup_key,
};
use crate::acp::events::current_timestamp;

impl App {
    /// Settle and publish the same turn fact, with progress decided by the prompt queue.
    pub fn emit_acp_turn_finished(
        &self,
        context: AcpLiveEventContext,
        turn_id: &str,
        agent_label: &str,
        outcome: AcpTurnOutcome,
        batch_progress: AcpTurnBatchProgress,
        attempt_dir: Option<String>,
    ) {
        let task = self
            .task_show(&context.task_id)
            .ok()
            .filter(|task| context.task_uuid.is_none() || context.task_uuid == task.uuid);
        let event = RuntimeLifecycleEvent::AcpTurnFinished {
            event_id: make_turn_dedup_key(
                &self.paths.project_id,
                &context.task_id,
                &context.run_id,
                &context.round_id,
                &context.node_id,
                &context.attempt_id,
                turn_id,
            ),
            occurred_at: current_timestamp(),
            scheduled_occurrence_id: None,
            project_id: self.paths.project_id.clone(),
            task_id: context.task_id,
            task_uuid: context.task_uuid.or_else(|| task.as_ref()?.uuid.clone()),
            run_id: context.run_id,
            round_id: context.round_id,
            node_id: context.node_id,
            attempt_id: context.attempt_id,
            outer_node_id: context.outer_node_id,
            outer_attempt_id: context.outer_attempt_id,
            turn_id: turn_id.to_string(),
            agent_label: agent_label.to_string(),
            outcome,
            batch_progress,
            task_title: task.and_then(|task| task.title),
            attempt_dir,
        };
        self.settle_direct_delivery(&event);
        self.emit_lifecycle_event(event);
    }
}
