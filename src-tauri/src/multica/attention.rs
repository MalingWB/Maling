//! Keep unattended tasks quiet unless a person needs to act. Native routing and
//! deduplication remain owned by the existing desktop notification bridge.
use gold_band::app::{
    InterventionNotification, InterventionType,
    multica_task::{Outcome, Target},
};
use gold_band::domain::PauseReason;
use gold_band::multica_delivery::local::{Stop, Submission, SubmissionState};
use tauri::{AppHandle, Manager, Runtime};

use crate::state::{DesktopState, NotificationAttentionTarget};

pub(crate) fn automatic_run<R: Runtime>(
    app: &AppHandle<R>,
    target: &NotificationAttentionTarget<'_>,
) -> bool {
    let Some(shared) = super::bridge::shared_multica_state(app) else {
        return false;
    };
    let Ok(state) = shared.try_lock() else {
        return false;
    };
    state
        .find_active_run_by_local(target.project_id, target.task_id, target.run_id)
        .is_ok_and(|found| found.is_some_and(|(remote, _)| state.is_automatic(remote)))
}

// Only the native host owns an OS notification sink. Do not hold an AppHandle in state.
pub(crate) struct NativeAttention<R: Runtime>(pub fn(&AppHandle<R>, InterventionNotification));

pub(crate) fn send(app: &AppHandle, notification: InterventionNotification) {
    let state = app.state::<DesktopState>();
    let target = NotificationAttentionTarget {
        project_id: &notification.project_id,
        task_id: &notification.task_id,
        run_id: &notification.run_id,
        round_id: &notification.round_id,
        node_id: &notification.node_id,
        attempt_id: &notification.attempt_id,
    };
    if !state.should_send_notification(
        &target,
        false,
        crate::window_chrome::main_window_presence(app),
    ) {
        return;
    }
    if let Ok(ctx) = state.context() {
        crate::notifications::send_intervention_notification(
            app,
            &state.notification_dedup(),
            ctx.config.notification_auto_dismiss_target_secs,
            notification,
        );
    }
}

fn unresolved(submission: &Submission) -> bool {
    matches!(
        submission.state,
        SubmissionState::Failed | SubmissionState::Unknown
    ) && !matches!(submission.detail, Some(Stop::Released | Stop::RemoteEnded))
        && submission.manually_checked_at.is_none()
}

pub(crate) fn notify_auto_attention<R: Runtime>(
    app: &AppHandle<R>,
    target: &Target,
    outcome: &Outcome,
) {
    let Some(record) = outcome
        .record
        .as_ref()
        .filter(|record| unresolved(&record.submission))
    else {
        return;
    };
    let Some(sink) = app.try_state::<NativeAttention<R>>() else {
        return;
    };
    let Some(title) = app.state::<DesktopState>().multica_auto_title() else {
        return;
    };
    let run = &outcome.run;
    let owner = &outcome.task.owner;
    let notification = InterventionNotification {
        dedup_key: format!(
            "multica-auto:{}:{}:{}",
            owner.run_uuid, target.remote_task_id, record.revision
        ),
        project_id: owner.project_id.clone(),
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        task_title: None,
        run_id: run.id.clone(),
        round_id: run.current_round.clone().unwrap_or_default(),
        node_id: run.current_node.clone().unwrap_or_default(),
        attempt_id: run.current_attempt.clone().unwrap_or_default(),
        outer_node_id: None,
        outer_attempt_id: None,
        node_label: outcome.task.flow_node_id.clone(),
        pause_reason: PauseReason::WaitingForUserInput,
        intervention_type: InterventionType::AgentMessageAvailable,
        title,
        body: run.task_id.clone(),
    };
    (sink.0)(app, notification);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unresolved_submissions_need_a_person() {
        let mut submission = Submission {
            state: SubmissionState::Accepted,
            step: None,
            detail: None,
            updated_at: 1,
            manually_checked_at: None,
        };
        for state in [
            SubmissionState::Accepted,
            SubmissionState::Sending,
            SubmissionState::None,
        ] {
            submission.state = state;
            assert!(!unresolved(&submission));
        }
        for state in [SubmissionState::Unknown, SubmissionState::Failed] {
            submission.state = state;
            submission.detail = Some(Stop::SendUnknown);
            assert!(unresolved(&submission));
            submission.manually_checked_at = Some(2);
            assert!(!unresolved(&submission));
            submission.manually_checked_at = None;
            for stop in [Stop::Released, Stop::RemoteEnded] {
                submission.detail = Some(stop);
                assert!(!unresolved(&submission));
            }
        }
    }
}
