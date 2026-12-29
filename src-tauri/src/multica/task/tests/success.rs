//! Explicit cross-crate tests: the core libtest executable is the ACP adapter.
use super::*;
use crate::multica::task::{Launch, run_pinned};
use gold_band::{
    acp::client,
    app::multica_task::LaunchMode,
    domain::RunStatus,
    multica_delivery::{
        Delivery,
        local::{DeliveryRecord, DeliveryStore, Submission, SubmissionState, SubmissionStep},
    },
    storage::{
        GoldBandPaths, StoragePathConfig, active_storage_path_config, configure_storage_paths,
    },
    workflow_model_binding::TaskAuthoringWorkflow,
};

struct AcceptedRemote {
    target: Target,
    paths: GoldBandPaths,
    shared: SharedMulticaState,
    content: String,
    calls: Mutex<Vec<&'static str>>,
    registered: OnceLock<(DeliveryTask, String, String)>,
    sending: OnceLock<Submission>,
    /// The rules of the claimed node; the workflow fixture writes a note.
    rules: gold_band::multica_delivery::NodeRules,
}

impl AcceptedRemote {
    fn reopen(&self) -> DeliveryRecord {
        let (task, ..) = self.registered.get().unwrap();
        DeliveryStore::open(&self.paths)
            .unwrap()
            .load(&task.owner, &task.remote_task_id)
            .unwrap()
            .unwrap()
    }

    fn check_active(&self, task: &DeliveryTask) {
        let (registered, local_task, local_run) = self.registered.get().unwrap();
        assert_eq!(task, registered);
        let state = self.shared.lock().unwrap();
        let active = &state.active_runs[REMOTE];
        assert_eq!(active.local_project_id, self.paths.project_id);
        assert_eq!(&active.local_task_id, local_task);
        assert_eq!(&active.local_run_id, local_run);
        assert!(state.delivery_binding(REMOTE, active).is_some());
    }
}

impl Gateway for AcceptedRemote {
    fn ready(&self, target: &Target) -> anyhow::Result<()> {
        anyhow::ensure!(target == &self.target);
        Ok(())
    }

    fn claim_queued(&self, target: &Target, _: Option<&str>) -> anyhow::Result<Claim> {
        assert!(target == &self.target);
        self.calls.lock().unwrap().push("claim");
        Ok(Claim {
            target: target.clone(),
            agent_id: "agent".into(),
            issue_id: "issue".into(),
            flow_run_id: "flow".into(),
            flow_node_id: "dev".into(),
            flow_node_run_id: None,
            flow_round: 1,
            content: self.content.clone(),
            output_schema: None,
            node_rules: self.rules,
            inputs: Vec::new(),
            inputs_required: false,
            auto_execute: None,
            project_id: None,
        })
    }

    fn claim_queued_auto(&self, target: &Target) -> anyhow::Result<Claim> {
        let mut claim = self.claim_queued(target, None)?;
        claim.auto_execute = Some(true);
        claim.project_id = Some("remote-project".into());
        claim.flow_node_run_id = Some("node-run".into());
        Ok(claim)
    }

    fn register(&self, target: &Target, task: &DeliveryTask, run: &RunState) -> bool {
        assert!(target == &self.target);
        assert_eq!(task.remote_task_id, REMOTE);
        assert_eq!(task.owner.project_id, self.paths.project_id);
        assert_eq!(run.uuid.as_ref(), Some(&task.owner.run_uuid));
        assert_eq!(run.task_uuid.as_ref(), Some(&task.owner.task_uuid));
        assert_eq!(run.execution.remote_managed, Some(true));
        self.registered
            .set((task.clone(), run.task_id.clone(), run.id.clone()))
            .unwrap();
        self.calls.lock().unwrap().push("register");
        true
    }

    fn start(&self, target: &Target, task: &DeliveryTask) -> bool {
        assert!(target == &self.target);
        self.check_active(task);
        self.calls.lock().unwrap().push("start");
        true
    }

    fn live(&self, target: &Target, task: &DeliveryTask, schema: Option<&[u8]>) -> bool {
        target == &self.target && schema.is_none() && task == &self.registered.get().unwrap().0
    }

    fn send(&self, target: &Target, request: SubmissionRequest<'_>) -> SubmissionReply {
        assert!(target == &self.target);
        self.check_active(request.task);
        let row = self.reopen();
        assert_eq!(&row.task, request.task);
        assert_eq!(row.revision, request.revision);
        assert_eq!(row.draft.as_ref(), Some(request.delivery));
        // Transport runs only between the slot claim and the settlement.
        let sending = row.submission;
        assert_eq!(sending.step, Some(SubmissionStep::Conclusion));
        assert_eq!(sending.state, SubmissionState::Sending);
        self.sending.set(sending).expect("duplicate submission");
        self.calls.lock().unwrap().push("send");
        SubmissionReply::Accepted
    }
}

async fn run_fixture(fixture: &str, command: CreateConversationTaskCommand) {
    let exe = std::env::var("GB_TEST_CORE_ACP_EXE")
        .expect("set GB_TEST_CORE_ACP_EXE to the core libtest executable");
    let path = std::path::Path::new(&exe);
    assert!(
        path.is_absolute() && path.is_file(),
        "GB_TEST_CORE_ACP_EXE must be an absolute file path"
    );
    let Some(home) = isolated_home() else { return };
    // Both doctor scripts verify the issued directory against the canonical
    // fixture-home below their working directory. Only this child changes paths.
    configure_storage_paths(StoragePathConfig {
        config_dir_name: "repo/fixture-home",
        ..active_storage_path_config()
    });
    let adapter = AcpAdapterConfig {
        command: exe,
        args: [
            "--ignored",
            "--exact",
            "acp::client::tests::doctor_adapter_fixture",
            "--nocapture",
        ]
        .map(str::to_owned)
        .to_vec(),
        display_name: AGENT.into(),
        env: [("GOLD_BAND_DOCTOR_FIXTURE".into(), fixture.into())].into(),
    };
    let (app, project, target) = desktop_with_adapter(home, adapter);
    let desktop = app.state::<DesktopState>();
    let paths = desktop.app().unwrap().paths.clone();
    assert_eq!(
        paths.user_gold_band_root,
        paths.repo_root.join("fixture-home")
    );
    let shared = app.state::<SharedMulticaState>().inner().clone();
    let remote = Arc::new(AcceptedRemote {
        target: target.clone(),
        paths,
        shared: shared.clone(),
        content: command.content.clone(),
        calls: Mutex::new(Vec::new()),
        registered: OnceLock::new(),
        sending: OnceLock::new(),
        rules: if fixture == "delivery-workflow" {
            gold_band::multica_delivery::NodeRules {
                require_output: true,
                ..Default::default()
            }
        } else {
            Default::default()
        },
    });

    // MockRuntime uses the bridge's generic test entry. Hold the real terminal
    // event until the worker exits to exercise the worker-first release order.
    let (send, events) = mpsc::sync_channel(2);
    desktop
        .lifecycle_bus()
        .subscribe_inline(Arc::new(move |event| {
            if matches!(
                event,
                RuntimeLifecycleEvent::NodeCompleted { .. }
                    | RuntimeLifecycleEvent::RunCompleted { .. }
            ) {
                send.try_send(event).unwrap();
            }
        }));
    let (started, _) = tokio::sync::oneshot::channel();
    let automatic = command.run_mode == ConversationRunMode::Direct;
    let launch = Launch {
        mode: if automatic {
            LaunchMode::Automatic
        } else {
            LaunchMode::Manual
        },
        auto_target: automatic.then(|| crate::multica::task::auto::AutoTarget {
            project_id: "remote-project".into(),
            issue_id: "issue".into(),
            flow_node_run_id: "node-run".into(),
            run_id: "flow".into(),
            node_id: "dev".into(),
            round: 1,
        }),
        registration: shared.lock().unwrap().runtime_ids["ws"].clone(),
        source_content: command.content.clone(),
        started,
    };
    let result = run_pinned(
        app.handle().clone(),
        project.clone(),
        target,
        command,
        launch,
        remote.clone(),
    )
    .await;
    let direct = remote
        .registered
        .get()
        .map(|(_, id, _)| client::close_direct_conversation(&project, id))
        .transpose();
    let workspace = client::close_workspace_connections_bounded(&remote.paths.repo_root);
    direct.unwrap();
    workspace.unwrap();
    let outcome = result.unwrap();
    assert_eq!(outcome.run.status, RunStatus::Completed);
    assert_eq!(outcome.run.outcome, Some(RunOutcome::Success));
    assert_eq!(
        *remote.calls.lock().unwrap(),
        if automatic {
            vec!["claim", "register", "start", "send"]
        } else {
            vec!["claim", "register", "start"]
        }
    );
    let row = outcome.record.unwrap();
    assert_eq!(row.task, outcome.task);
    assert_eq!(row.source.locator.run_id, outcome.run.id);
    assert_eq!(row.source.locator.task_id, outcome.run.task_id);
    assert_eq!(
        row.draft,
        Some(Delivery::Pass {
            fields: Default::default(),
            note: (fixture == "delivery-workflow").then(|| "dev".into()),
        })
    );
    // Settlement clears the step; state, stop and manual fields are what the next start reads.
    assert_eq!(remote.reopen().submission, row.submission);
    assert_eq!(
        (
            row.submission.state,
            row.submission.step,
            row.submission.detail
        ),
        (
            if automatic {
                SubmissionState::Accepted
            } else {
                SubmissionState::None
            },
            None,
            None
        )
    );
    remote.check_active(&outcome.task);
    for event in events.try_iter() {
        deliver_test_event(app.handle(), event, || {}).await;
    }
    assert!(!shared.lock().unwrap().active_runs.contains_key(REMOTE));
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn direct_submits_the_stdio_delivery_and_releases_the_desktop_mapping() {
    let mut direct = command();
    direct.content = "direct fixture request".into();
    run_fixture("direct-delivery", direct).await;
}

#[tokio::test]
#[ignore = "requires GB_TEST_CORE_ACP_EXE pointing to the gold-band libtest executable"]
async fn manual_workflow_retains_the_final_worker_delivery_and_releases_the_desktop_mapping() {
    let mut workflow = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        "workflow fixture request".into(),
        ConversationRunMode::Workflow,
    );
    workflow.workflow_authoring = Some(TaskAuthoringWorkflow {
        workflow: serde_json::from_value(serde_json::json!({
            "version": "0.1", "id": "delivery-fixture", "entry": "dev",
            "control": {"max_attempts": 1, "max_rounds": 1},
            "nodes": [{"id": "dev", "type": "worker", "provider": AGENT,
                "profile": "pf-builtin-dev", "goal": "Complete the requested work and report the result"}],
            "edges": [{"from": "dev", "to": "$end", "on": "success"}]
        })).unwrap(),
        model_bindings: Default::default(),
    });
    run_fixture("delivery-workflow", workflow).await;
}
