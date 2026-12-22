use super::*;
use crate::multica_delivery::{DefectSeverity, FoundStage, NewDefect};
use ResourceRef::{Attachment, BlockingIssue, Defect};
use RevisionConclusion::{Blocked, Fail, Pass};
use SubmissionState::{Accepted, NotSent, Rejected};
use SubmissionStep::{Conclusion, CreateDefect};
use creation::{PAIR, approve, approved, created, existing};
use references::evidence;
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

mod attachments;
mod conclusions;
mod defects;
mod refusals;

#[track_caller]
fn take(store: &DeliveryStore, live: &SubmissionAuthority, version: DeliveryVersion) -> EditReview {
    store
        .take_over_edit(
            EditCommand {
                task: &live.task,
                expected_revision: version.revision,
                expected_edit_generation: version.edit_generation,
            },
            || Some(live.clone()),
        )
        .unwrap()
}

fn review(
    store: &DeliveryStore,
    live: &SubmissionAuthority,
    op: &Submission,
) -> Result<RevisionReview, StoreError> {
    store.review_revision(
        RevisionCommand {
            task: &live.task,
            expected_revision: op.revision,
            operation_id: op.operation_id,
        },
        || Some(live.clone()),
    )
}

#[track_caller]
fn invalid(result: Result<u64, StoreError>) {
    assert!(
        matches!(result, Err(StoreError::InvalidRevision)),
        "{result:?}"
    );
}

fn switch(conclusion: RevisionConclusion, reason: Option<&str>) -> RevisionChanges {
    RevisionChanges {
        conclusion: Some(conclusion),
        reason: reason.map(str::to_owned),
        ..Default::default()
    }
}

fn proposal() -> NewDefect {
    NewDefect {
        title: "total".into(),
        severity: DefectSeverity::Major,
        found_stage: FoundStage::Test,
    }
}

#[track_caller]
fn verify(
    request: VerificationRequest<'_>,
    task: &DeliveryTask,
    revision: u64,
    expected: &[ResourceRef],
) -> VerificationEvidence {
    assert_eq!((request.task, request.revision), (task, revision));
    assert_eq!(
        request.references,
        &BTreeSet::from_iter(expected.iter().copied())
    );
    evidence(task, revision, expected)
}
