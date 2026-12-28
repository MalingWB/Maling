use super::*;
use gold_band::acp::events::{self, AcpLatestTurnStatus, AcpPromptSubmission};
use gold_band::domain::VERSION;
use gold_band::scheduler::{OverlapPolicy, ScheduleSpec};
use gold_band::storage::write_json;

const OWNER: &str = "direct-owner";

pub(crate) struct Continuation {
    _root: tempfile::TempDir,
    app: App,
    database: ScheduledTaskDatabase,
    accepted: ScheduledOccurrence,
    snapshot: Utf8PathBuf,
}

impl Continuation {
    fn new(trigger: OccurrenceTriggerKind) -> Self {
        Self::with_config(trigger, Default::default())
    }

    pub(crate) fn with_config(
        trigger: OccurrenceTriggerKind,
        config: gold_band::config::RuntimeConfig,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let app = App::with_config_and_path_config(
            Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap(),
            config,
            gold_band::storage::StoragePathConfig {
                app_key: "scheduled-turn-test",
                config_dir_name: ".gold-band",
                home_env_var: "GOLD_BAND_SCHEDULED_TURN_TEST_HOME",
            },
        );
        let database = ScheduledTaskDatabase::open(app.paths.scheduler_db_path()).unwrap();
        let now = Utc::now();
        let mut job = ScheduledTaskDefinition::new(
            &app.paths.project_id,
            "job-1",
            "direct",
            ScheduleSpec::every(1, "hours", now).unwrap(),
            OverlapPolicy::SkipWhenRunning,
        )
        .unwrap()
        .with_session_policy(SessionPolicy::Continuous)
        .unwrap();
        let run = RunState {
            connection_specs: Vec::new(),
            version: VERSION.to_string(),
            id: "run-1".to_string(),
            task_id: "task-1".to_string(),
            task_uuid: None,
            status: RunStatus::Completed,
            outcome: Some(RunOutcome::Success),
            started_at: "2026-08-06T00:00:00Z".to_string(),
            updated_at: "2026-08-06T00:01:00Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-1".to_string()),
            current_node: Some("node-1".to_string()),
            current_attempt: Some("attempt-1".to_string()),
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
        };
        write_json(&app.paths.run_file("task-1", "run-1"), &run).unwrap();
        job.task_id = Some(run.task_id.clone());
        database.create_job(&job, None).unwrap();
        let ScheduledExecutionAction::ContinueSession { task_id } =
            scheduled_execution_action(&job)
        else {
            panic!("expected a reused session");
        };
        let (run_id, round, node, attempt) = latest_attempt(&app, &task_id).unwrap().unwrap();
        let snapshot = app
            .paths
            .attempt_dir(&task_id, &run_id, &round, &node, &attempt)
            .join("acp.snapshot.json");
        settle_turn(&snapshot, "previous", AcpLatestTurnStatus::Completed);
        let links = OccurrenceLinks {
            task_id: Some(task_id),
            run_id: Some(run_id),
            round_id: Some(round),
            node_id: Some(node),
            attempt_id: Some(attempt),
        };
        let project = &job.project_id;
        let occurrence = match trigger {
            OccurrenceTriggerKind::Manual => {
                create_manual_occurrence(&database, project, job.id()).unwrap()
            }
            OccurrenceTriggerKind::Scheduled => database
                .create_or_get_occurrence_for_existing_job(project, job.id(), now, trigger)
                .unwrap()
                .unwrap(),
        };
        let ClaimResult::Claimed(claim) = database
            .claim_occurrence(
                project,
                &occurrence.id,
                OWNER,
                now,
                now + Duration::minutes(5),
            )
            .unwrap()
        else {
            panic!("expected claim")
        };
        let mut authority =
            reload_execution_authority(&database, project, &claim, Utc::now()).unwrap();
        authority.bind_continuation(&claim);
        accept_occurrence_execution_then_deferred(
            &database,
            OWNER,
            &authority,
            &claim,
            &links,
            |_| Ok(()),
        )
        .unwrap();
        let accepted = database
            .get_occurrence(project, &claim.id)
            .unwrap()
            .unwrap();
        Self {
            _root: root,
            app,
            database,
            accepted,
            snapshot,
        }
    }

    pub(crate) fn turn_id(&self) -> &str {
        match &self.accepted.accepted_execution.as_ref().unwrap().target {
            ScheduledExecutionTarget::DirectTurn { turn_id } => turn_id,
            _ => panic!("missing accepted turn"),
        }
    }

    pub(crate) fn scheduled_app(&self) -> App {
        self.app
            .clone_for_background()
            .with_scheduled_occurrence_id(Some(self.accepted.id.clone()))
    }

    fn register(&self) -> ActiveOccurrenceRegistry {
        let registry = ActiveOccurrenceRegistry::default();
        let metadata = ActiveOccurrenceMetadata {
            database: self.database.clone(),
            paths: self.app.paths.clone(),
            owner_id: OWNER.to_owned(),
            project_id: self.app.paths.project_id.clone(),
            scheduled_task_id: self.accepted.job_id.clone(),
            expected_revision: Some(
                self.accepted
                    .accepted_execution
                    .as_ref()
                    .unwrap()
                    .definition_revision,
            ),
        };
        ClaimToHandoffGuard::new_with_pending(
            registry.clone(),
            PendingGuardJoins::default(),
            self.accepted.id.clone(),
            metadata,
        )
        .unwrap()
        .handoff();
        registry
    }

    pub(crate) async fn assert_immediate_failure(&self, event: RuntimeLifecycleEvent) {
        self.assert_active_failure(self.register(), event).await;
    }

    pub(crate) async fn assert_provider_failure(
        &self,
        events: &std::sync::mpsc::Receiver<RuntimeLifecycleEvent>,
    ) {
        let registry = self.register();
        let current = self
            .database
            .get_occurrence(&self.app.paths.project_id, &self.accepted.id)
            .unwrap()
            .unwrap();
        assert_eq!(current.status, OccurrenceStatus::Running);
        assert_eq!(current.owner_id.as_deref(), Some(OWNER));
        assert!(
            reconcile_running_occurrence_outcome(&self.app, &current)
                .unwrap()
                .is_none()
        );
        assert_eq!(registry.lock().unwrap().len(), 1);
        let event = events
            .try_recv()
            .expect("missing scheduled provider failure");
        self.assert_active_failure(registry, event).await;
        assert!(events.try_recv().is_err());
    }

    async fn assert_active_failure(
        &self,
        registry: ActiveOccurrenceRegistry,
        event: RuntimeLifecycleEvent,
    ) {
        let project = &self.app.paths.project_id;
        let (tx, mut rx) = mpsc::unbounded_channel();
        // Inline delivery precedes the launcher's write even for a failed preflight.
        enqueue_scheduled_terminal(&tx, event);
        assert_eq!(registry.lock().unwrap().len(), 1);
        let current = self
            .database
            .get_job_definition(project, &self.accepted.job_id)
            .unwrap()
            .unwrap();
        let mut definition = current.definition;
        let mut expected = Some(current.revision);
        if self.accepted.trigger_kind == OccurrenceTriggerKind::Scheduled {
            advance_definition_after_point(
                &mut definition,
                self.accepted.scheduled_at,
                "running",
                Utc::now(),
            );
        }
        persist_active_revision(
            &registry,
            &self.accepted.id,
            &self.database,
            &mut definition,
            &mut expected,
            |_| {},
        )
        .unwrap();
        let SchedulerCommand::Terminal(event) = rx.try_recv().unwrap() else {
            panic!("lost terminal")
        };
        let (metadata, failed) = settle_active_occurrence(&registry, &event)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(metadata.expected_revision, expected);
        assert!(registry.lock().unwrap().is_empty());
        assert_eq!(failed.status, OccurrenceStatus::Failed);
        assert_eq!(failed.error_code, Some(ScheduledErrorCode::ExecutionFailed));
        persist_terminal_projection(&metadata, &failed, |_| {}).unwrap();
        let job = self
            .database
            .get_job_definition(project, &self.accepted.job_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            job.definition.last_trigger_status.as_deref(),
            Some("failed")
        );
        assert!(
            settle_active_occurrence(&registry, &event)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            self.database
                .list_running_occurrences_for_job(project, &self.accepted.job_id)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            self.database
                .recover_expired(
                    project,
                    self.accepted.lease_until.unwrap() + Duration::seconds(1)
                )
                .unwrap(),
            0
        );
    }

    fn reclaim(&self) -> ScheduledOccurrence {
        let project = &self.app.paths.project_id;
        let now = self.accepted.lease_until.unwrap() + Duration::seconds(1);
        assert_eq!(self.database.recover_expired(project, now).unwrap(), 1);
        let ClaimResult::Claimed(claimed) = self
            .database
            .claim_occurrence(
                project,
                &self.accepted.id,
                "successor",
                now,
                now + Duration::minutes(5),
            )
            .unwrap()
        else {
            panic!("expected successor claim")
        };
        recover_accepted_occurrence(&self.database, &self.app, &claimed, "successor")
            .unwrap()
            .unwrap()
    }

    fn event(&self, turn_id: &str, outcome: AcpTurnOutcome) -> RuntimeLifecycleEvent {
        RuntimeLifecycleEvent::AcpTurnFinished {
            event_id: turn_id.into(),
            occurred_at: Utc::now().to_rfc3339(),
            scheduled_occurrence_id: Some(self.accepted.id.clone()),
            project_id: self.app.paths.project_id.clone(),
            task_id: "task-1".into(),
            task_uuid: None,
            run_id: "run-1".into(),
            round_id: "round-1".into(),
            node_id: "node-1".into(),
            attempt_id: "attempt-1".into(),
            outer_node_id: None,
            outer_attempt_id: None,
            turn_id: turn_id.into(),
            agent_label: "agent".into(),
            outcome,
            batch_progress: gold_band::app::AcpTurnBatchProgress::terminal(1),
            task_title: None,
            attempt_dir: None,
        }
    }
}

pub(crate) fn start_turn(snapshot: &Utf8Path, turn: &str) -> events::AcpLifecycleOwner {
    let submission = AcpPromptSubmission {
        turn_id: turn.into(),
        operation_id: format!("op-{turn}"),
        adapter_id: "fixture".into(),
        adapter_display_name: "fixture".into(),
        cwd: snapshot.parent().unwrap().to_string(),
        input: "test".to_owned().into(),
        attachment_paths: vec![],
        admitted_at: events::current_timestamp(),
    };
    let events::AcpTurnExecutionClaim::Claimed(owner) =
        events::admit_session_turn_for_execution(snapshot, &submission).unwrap()
    else {
        panic!("turn was not claimed")
    };
    owner
}

pub(crate) fn settle_turn(snapshot: &Utf8Path, turn: &str, status: AcpLatestTurnStatus) {
    let owner = start_turn(snapshot, turn);
    let terminal = events::persist_session_turn_terminal_owned(
        snapshot,
        turn,
        Some(&owner.operation_id),
        owner.revision,
        status,
        "end_turn",
        &events::current_timestamp(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(terminal.latest_turn_status, status);
}

#[test]
fn materializing_a_deleted_task_with_the_same_id_still_targets_the_new_run() {
    let f = Continuation::new(OccurrenceTriggerKind::Manual);
    let project = &f.app.paths.project_id;
    let item = create_manual_occurrence(&f.database, project, &f.accepted.job_id).unwrap();
    let now = Utc::now();
    let ClaimResult::Claimed(claim) = f
        .database
        .claim_occurrence(project, &item.id, OWNER, now, now + Duration::minutes(5))
        .unwrap()
    else {
        panic!("expected claim")
    };
    let authority = reload_execution_authority(&f.database, project, &claim, now).unwrap();
    let mut links = f.accepted.links();
    links.run_id = Some("new-run".into());
    let accepted =
        accept_execution_authority(&f.database, OWNER, &claim, &links, &authority).unwrap();
    assert_eq!(
        accepted.accepted_execution.unwrap().target,
        ScheduledExecutionTarget::Run
    );
}

#[test]
fn reconciliation_during_admission_cannot_borrow_the_previous_success() {
    let fixture = Continuation::new(OccurrenceTriggerKind::Scheduled);
    let rows = fixture
        .database
        .list_running_occurrences_for_job(&fixture.app.paths.project_id, &fixture.accepted.job_id)
        .unwrap();
    assert_eq!(rows.len(), 1);
    let outcome = reconcile_running_occurrence_outcome(&fixture.app, &rows[0]).unwrap();
    assert_eq!(outcome.map(|v| v.0), None);
}

#[test]
fn expired_manual_before_admission_fails_without_replaying_or_reusing_success() {
    let fixture = Continuation::new(OccurrenceTriggerKind::Manual);
    let before = std::fs::read(&fixture.snapshot).unwrap();
    let finished = fixture.reclaim();
    assert_eq!(finished.status, OccurrenceStatus::Failed);
    assert_eq!(finished.error_code, Some(ScheduledErrorCode::LeaseLost));
    assert_eq!(std::fs::read(&fixture.snapshot).unwrap(), before);
}

#[tokio::test]
async fn intervention_from_a_previous_turn_cannot_take_the_continuation() {
    let f = Continuation::new(OccurrenceTriggerKind::Scheduled);
    let registry = f.register();
    let event = RuntimeLifecycleEvent::InterventionRequested {
        event_id: "question-1".to_string(),
        occurred_at: "2026-08-03T12:01:00Z".to_string(),
        scheduled_occurrence_id: Some(f.accepted.id.clone()),
        project_id: f.app.paths.project_id.clone(),
        task_id: "task-1".to_string(),
        task_uuid: Some("task-uuid-1".to_string()),
        run_id: "run-1".to_string(),
        round_id: "round-1".to_string(),
        node_id: "node-1".to_string(),
        attempt_id: "attempt-1".to_string(),
        outer_node_id: None,
        outer_attempt_id: None,
        request: gold_band::app::intervention::InterventionRequestIdentity::Elicitation {
            elicitation_id: "question-1".to_string(),
        },
        node_label: "node".to_string(),
        kind: RuntimeInterventionKind::ElicitationRequested,
        task_title: None,
    };
    assert!(
        settle_active_occurrence(&registry, &event)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(registry.lock().unwrap().len(), 1);
    let owner = start_turn(&f.snapshot, f.turn_id());
    let mut resume = event.clone();
    if let RuntimeLifecycleEvent::InterventionRequested { kind, .. } = &mut resume {
        *kind = RuntimeInterventionKind::RuntimeResumeRequired;
    }
    assert!(
        settle_active_occurrence(&registry, &resume)
            .await
            .unwrap()
            .is_none()
    );
    let (_, waiting) = settle_active_occurrence(&registry, &event)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.status, OccurrenceStatus::AttentionRequired);
    let mut locator = gold_band::app::intervention::InterventionLocator {
        project_id: f.app.paths.project_id.clone(),
        task_id: "task-1".into(),
        run_id: "run-1".into(),
        round_id: "round-1".into(),
        node_id: "node-1".into(),
        attempt_id: "attempt-1".into(),
        outer_node_id: None,
        outer_attempt_id: None,
    };
    let requires_resume = |locator: &gold_band::app::intervention::InterventionLocator| {
        crate::commands::scheduled_attention_requires_coordinator(&f.app, locator).unwrap()
    };
    assert!(requires_resume(&locator));
    locator.node_id = "wrong-node".into();
    assert!(!requires_resume(&locator));
    locator.node_id = "node-1".into();
    events::persist_session_turn_terminal_owned(
        &f.snapshot,
        f.turn_id(),
        Some(&owner.operation_id),
        owner.revision,
        AcpLatestTurnStatus::Cancelled,
        "cancelled",
        &events::current_timestamp(),
    )
    .unwrap()
    .unwrap();
    let next = start_turn(&f.snapshot, "later-turn");
    assert!(!requires_resume(&locator));
    events::release_session_execution(&f.snapshot, &next);
}

#[tokio::test]
async fn delayed_turn_cannot_settle_a_different_continuation() {
    let f = Continuation::new(OccurrenceTriggerKind::Scheduled);
    let registry = f.register();
    let run = RuntimeLifecycleEvent::RunCompleted {
        event_id: "old-run".to_string(),
        occurred_at: events::current_timestamp(),
        scheduled_occurrence_id: Some(f.accepted.id.clone()),
        project_id: f.app.paths.project_id.clone(),
        task_id: "task-1".into(),
        task_uuid: None,
        run_id: "run-1".into(),
        round_id: "round-1".into(),
        node_id: "node-1".into(),
        attempt_id: "attempt-1".into(),
        node_label: "node".into(),
        outcome: RunOutcome::Success,
        task_title: None,
        completion_agent_label: None,
        attempt_dir: None,
    };
    let previous = f.event("previous", AcpTurnOutcome::Completed);
    let current = f.event(f.turn_id(), AcpTurnOutcome::Failed);
    let mut wrong = current.clone();
    if let RuntimeLifecycleEvent::AcpTurnFinished { node_id, .. } = &mut wrong {
        *node_id = "other-node".to_string();
    }
    for event in [run, previous, wrong] {
        assert!(
            settle_active_occurrence(&registry, &event)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(registry.lock().unwrap().len(), 1);
    }
    let (_, finished) = settle_active_occurrence(&registry, &current)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.status, OccurrenceStatus::Failed);
    assert!(registry.lock().unwrap().is_empty());
}

#[tokio::test]
async fn immediate_failure_can_project_against_the_revision_observed_at_launch() {
    let f = Continuation::new(OccurrenceTriggerKind::Scheduled);
    f.assert_immediate_failure(f.event(f.turn_id(), AcpTurnOutcome::Failed))
        .await;
}

#[test]
fn missing_lifecycle_event_uses_only_the_exact_terminal_turn() {
    for (trigger, terminal, status) in [
        (
            OccurrenceTriggerKind::Scheduled,
            AcpLatestTurnStatus::Completed,
            OccurrenceStatus::Succeeded,
        ),
        (
            OccurrenceTriggerKind::Manual,
            AcpLatestTurnStatus::Cancelled,
            OccurrenceStatus::Failed,
        ),
        (
            OccurrenceTriggerKind::Scheduled,
            AcpLatestTurnStatus::Failed,
            OccurrenceStatus::Failed,
        ),
    ] {
        let f = Continuation::new(trigger);
        settle_turn(&f.snapshot, f.turn_id(), terminal);
        let outcome = reconcile_running_occurrence_outcome(&f.app, &f.accepted)
            .unwrap()
            .unwrap();
        assert_eq!(outcome.0, status);
        assert_eq!(f.reclaim().status, status);
    }
}

#[test]
fn live_turn_and_damaged_snapshot_cannot_settle_from_the_previous_run() {
    let f = Continuation::new(OccurrenceTriggerKind::Scheduled);
    let submission = AcpPromptSubmission {
        turn_id: f.turn_id().into(),
        operation_id: "op-current".into(),
        adapter_id: "fixture".into(),
        adapter_display_name: "fixture".into(),
        cwd: f.snapshot.parent().unwrap().to_string(),
        input: "test".to_owned().into(),
        attachment_paths: vec![],
        admitted_at: events::current_timestamp(),
    };
    let admission = events::begin_session_turn(&f.snapshot, &submission).unwrap();
    assert!(admission.started());
    assert!(
        reconcile_running_occurrence_outcome(&f.app, &f.accepted)
            .unwrap()
            .is_none()
    );
    let header = admission.header();
    events::release_session_execution(
        &f.snapshot,
        &events::AcpLifecycleOwner {
            turn_id: submission.turn_id,
            operation_id: submission.operation_id,
            revision: header.revision,
        },
    );
    std::fs::write(&f.snapshot, b"{").unwrap();
    assert!(
        reconcile_running_occurrence_outcome(&f.app, &f.accepted)
            .unwrap()
            .is_none()
    );
    assert_eq!(f.reclaim().error_code, Some(ScheduledErrorCode::LeaseLost));
}

#[tokio::test]
async fn queued_failure_cannot_overwrite_a_later_revision() {
    let f = Continuation::new(OccurrenceTriggerKind::Manual);
    let registry = f.register();
    let project = &f.app.paths.project_id;
    let mut job = f
        .database
        .get_job_definition(project, &f.accepted.job_id)
        .unwrap()
        .unwrap();
    job.definition.last_trigger_status = Some("succeeded".into());
    let newer = persist_runtime_projection(&f.database, &job.definition, job.revision, |_| {})
        .unwrap()
        .unwrap();
    let event = f.event(f.turn_id(), AcpTurnOutcome::Failed);
    let (metadata, failed) = settle_active_occurrence(&registry, &event)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.status, OccurrenceStatus::Failed);
    persist_terminal_projection(&metadata, &failed, |_| panic!("published stale projection"))
        .unwrap();
    let current = f
        .database
        .get_job_definition(project, &f.accepted.job_id)
        .unwrap()
        .unwrap();
    assert_eq!(current.revision, newer.revision);
    assert_eq!(
        current.definition.last_trigger_status,
        newer.definition.last_trigger_status
    );
}

#[test]
fn unverified_direct_snapshot_cannot_reuse_an_unrelated_success() {
    let mut f = Continuation::new(OccurrenceTriggerKind::Manual);
    let mut json = serde_json::to_value(f.accepted.accepted_execution.take().unwrap()).unwrap();
    assert!(json.as_object_mut().unwrap().remove("target").is_some());
    f.accepted.accepted_execution = Some(serde_json::from_value(json).unwrap());
    assert!(
        reconcile_running_occurrence_outcome(&f.app, &f.accepted)
            .unwrap()
            .is_none()
    );
    let outcome = recovery_outcome_for_accepted_occurrence(&f.app, &f.accepted)
        .unwrap()
        .unwrap();
    assert_eq!(outcome.0, OccurrenceStatus::Failed);
    assert_eq!(outcome.1.unwrap().code, ScheduledErrorCode::LeaseLost);
}
