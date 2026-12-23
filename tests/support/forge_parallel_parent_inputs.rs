mod forge_parallel_parent_inputs {
    use super::*;
    use gold_band::provider::render_prompt_bundle;
    use serde_json::json;

    #[derive(Clone, Default)]
    struct InputsProbe(RecordingProvider);

    impl ProviderAdapter for InputsProbe {
        fn describe_provider(&self) -> ProviderInfo {
            self.0.describe_provider()
        }
        fn doctor(&self) -> DoctorResult {
            self.0.doctor()
        }
        fn open_session(&self, _: &SessionRef) -> anyhow::Result<()> {
            Ok(())
        }
        fn build_continue_command(&self, _: &SessionRef) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
            let ctx = &req.runtime_context;
            let mut result = success_result();
            let artifact = result
                .result_payload
                .as_mut()
                .unwrap()
                .output_artifact
                .as_mut()
                .unwrap();
            let fail = match ctx.node_id.as_str() {
                "round-check" => {
                    self.0
                        .invocations
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|r| r.runtime_context.node_id == "round-check")
                        .count()
                        == 1
                }
                "feedback" => ctx.round_id != "round-003",
                "verify" | "check" => ctx.attempt_id == "attempt-001",
                _ => false,
            };
            let mut body = json!({"source": ctx.node_id, "pass": !fail});
            if ctx.node_id == "plan" {
                body["zBody"] = format!("{}END_OF_FULL_PLAN", "界".repeat(4_000)).into();
            }
            artifact.content = body.to_string();
            std::fs::create_dir_all(&ctx.attachments_dir)?;
            let count = if ctx.node_id == "plan" { 12 } else { 1 };
            for i in 0..count {
                std::fs::write(
                    ctx.attachments_dir.join(format!("evidence-{i}.txt")),
                    &ctx.node_id,
                )?;
            }
            self.0.invocations.lock().unwrap().push(req);
            Ok(result)
        }
    }

    fn fixture() -> (
        tempfile::TempDir,
        Utf8PathBuf,
        gold_band::storage::GoldBandPaths,
        InputsProbe,
        App,
        String,
    ) {
        let temp = tempdir().unwrap();
        let repo = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
        let paths = gold_band::storage::GoldBandPaths::new(repo.clone());
        let home = paths
            .user_gold_band_root
            .strip_prefix(&repo)
            .expect("requires disposable storage only");
        fixture_git(&repo, &["init", "-q"]);
        fixture_git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=NUL",
                "commit",
                "--allow-empty",
                "-qm",
                "synthetic baseline",
            ],
        );
        gold_band::git::GitRepositoryService::default()
            .ensure_local_exclude(&repo, &format!("/{}/", home.as_str().replace('\\', "/")))
            .unwrap();
        let probe = InputsProbe::default();
        let app = app_with_provider(repo.clone(), Box::new(probe.clone()));
        let task = "parallel-inputs";
        write_dev_only_workflow(&app, task);
        let seed: WorkflowDsl =
            gold_band::storage::read_json(&app.paths.workflow_file(task)).unwrap();
        let NodeDsl::Worker(seed) = &seed.nodes[0] else {
            panic!("worker fixture required")
        };
        (temp, repo, paths, probe, app, seed.profile.clone().unwrap())
    }

    fn run_case(with_plan: bool) {
        let (_temp, repo, paths, probe, app, profile) = fixture();
        let task = "parallel-inputs";
        // Exercise both task policies across real child runs, retries and host restart.
        let mut owner = gold_band::runtime::TaskState::new(task);
        owner.commit_source_marker_enabled = with_plan;
        gold_band::storage::write_json(&paths.task_file(task), &owner).unwrap();
        let mut nodes = vec![
            json!({"type":"parallel-group","id":"group","maxParallel":1,"branches":[{"id":"a","stages":["build","verify"]},{"id":"b","stages":["check"]}]}),
        ];
        let mut edges = vec![
            json!({"from":"group","on":"success","to":"report"}),
            json!({"from":"report","on":"success","to":"$end"}),
            json!({"from":"verify","on":"failure","to":"verify"}),
            json!({"from":"check","on":"failure","to":"check"}),
        ];
        for id in ["build", "verify", "check", "report", "plan"] {
            if id == "plan" {
                if !with_plan {
                    continue;
                }
                edges.push(json!({"from":"plan","on":"success","to":"group"}));
            }
            nodes.push(json!({"type":"worker","id":id,"provider":"claude-acp","profile":profile,"output":{"kind":"json","artifact":"implementation-result"},"success_condition":{"path":"pass","equals":true}}));
        }
        std::fs::write(app.paths.workflow_file(task), json!({"id":"parallel-inputs","version":"0.1","entry":if with_plan {"plan"} else {"group"},"control":{"max_attempts":2},"nodes":nodes,"edges":edges}).to_string()).unwrap();
        if with_plan {
            // Stop after durable admission but before launching the first branch. No live
            // execution context survives when another App instance resumes this run.
            let control = app_with_provider(repo.clone(), Box::new(probe.clone()));
            let once = std::sync::atomic::AtomicBool::new(false);
            let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
                if matches!(
                    event,
                    gold_band::app::RuntimeLifecycleEvent::NodeStarted {
                        metrics_unit_kind: Some(
                            gold_band::dynamic::DynamicNodeKind::WorkflowInvocation
                        ),
                        ..
                    }
                ) && !once.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    control
                        .run_pause(task, "run-001", PauseReason::ProcessInterrupted)
                        .unwrap();
                }
            }));
            let _ = app.run_start(task, None);
            assert_eq!(
                app.run_status(task, "run-001").unwrap().status,
                RunStatus::Paused
            );
            assert_eq!(probe.0.invocations.lock().unwrap().len(), 1);
            // A newer on-disk attempt is not evidence that it supplied this particular group.
            let stray = paths.artifact_file(
                task,
                "run-001",
                "round-001",
                "plan",
                "attempt-999",
                "implementation-result",
            );
            gold_band::storage::write_json(&stray, &json!({"source":"UNRELATED_LATER_ATTEMPT"}))
                .unwrap();
            let recovered = app_with_provider(repo, Box::new(probe.clone()));
            assert_eq!(
                recovered
                    .run_continue(task, "run-001", None, None)
                    .unwrap()
                    .outcome,
                Some(RunOutcome::Success)
            );
        } else {
            assert_eq!(
                app.run_start(task, None).unwrap().outcome,
                Some(RunOutcome::Success)
            );
        }
        let calls = probe.0.invocations.lock().unwrap();
        assert!(calls.iter().all(|req| req.commit_origin_enabled == with_plan));
        let by_id = |id: &str| {
            calls
                .iter()
                .find(|r| r.runtime_context.node_id == id)
                .unwrap()
        };
        let ids = |r: &WorkerInvocation| {
            r.predecessors
                .iter()
                .map(|p| p.node_id.clone())
                .collect::<Vec<_>>()
        };
        for entry in ["build", "check"] {
            let req = by_id(entry);
            if with_plan {
                let plan = &by_id("plan").runtime_context;
                assert_ne!(req.runtime_context.run_id, plan.run_id);
                assert_eq!(
                    ids(req),
                    ["plan"],
                    "{entry} must receive the exact outer inputs, not an empty or sibling trace"
                );
                let predecessor = &req.predecessors[0];
                assert_eq!(predecessor.attempt_id, plan.attempt_id);
                let artifact = predecessor.output_artifact.as_ref().unwrap();
                assert_eq!(
                    artifact.path,
                    paths.artifact_file(
                        task,
                        &plan.run_id,
                        &plan.round_id,
                        "plan",
                        &plan.attempt_id,
                        "implementation-result"
                    )
                );
                let preview = artifact.preview.as_ref().unwrap();
                assert!(
                    preview.contains("\"source\":\"plan\"")
                        && preview.contains('界')
                        && preview.len() < 2_100
                );
                assert!(
                    std::fs::read_to_string(&artifact.path)
                        .unwrap()
                        .contains("END_OF_FULL_PLAN")
                );
                let prompt = render_prompt_bundle(req).unwrap().user_prompt;
                assert!(prompt.contains(artifact.path.as_str()));
                assert!(
                    !prompt.contains("END_OF_FULL_PLAN")
                        && !prompt.contains("UNRELATED_LATER_ATTEMPT")
                );
                assert_eq!(predecessor.attachments.len(), 10);
                let source = predecessor.source.as_ref().unwrap();
                assert_eq!(source.run_id, plan.run_id);
                assert_eq!(source.attachments_dir, plan.attachments_dir);
                assert!(source.attachments_truncated);
                for file in &predecessor.attachments {
                    assert!(prompt.contains(plan.attachments_dir.join(&file.name).as_str()));
                }
                assert!(prompt.contains(&format!(", {}", plan.attachments_dir)));
            } else {
                assert!(ids(req).is_empty());
            }
        }
        // Forge expresses an authored retry as a failure edge back to the same stage.
        let retry = calls
            .iter()
            .find(|r| {
                r.runtime_context.node_id == "check"
                    && r.runtime_context.attempt_id == "attempt-002"
            })
            .unwrap();
        assert_eq!(
            ids(retry),
            if with_plan {
                vec!["plan", "check"]
            } else {
                vec!["check"]
            }
        );
        let verifies: Vec<_> = calls
            .iter()
            .filter(|r| r.runtime_context.node_id == "verify")
            .collect();
        assert_eq!(verifies.len(), 2);
        assert_eq!(ids(verifies[0]), ["build"]);
        assert_eq!(ids(verifies[1]), ["build", "verify"]);
        let report = by_id("report");
        assert_eq!(
            ids(report),
            if with_plan {
                vec!["plan", "group"]
            } else {
                vec!["group"]
            }
        );
        let result = report
            .predecessors
            .last()
            .unwrap()
            .output_artifact
            .as_ref()
            .unwrap();
        assert_eq!(result.name, gold_band::dsl::PARALLEL_GROUP_RESULT);
        let manifest: serde_json::Value = gold_band::storage::read_json(&result.path).unwrap();
        for branch in manifest["branches"].as_array().unwrap() {
            let stage = branch["terminalStage"].as_str().unwrap();
            let terminal = calls
                .iter()
                .rev()
                .find(|r| r.runtime_context.node_id == stage)
                .unwrap();
            assert_eq!(branch["childRunId"], terminal.runtime_context.run_id);
            assert_eq!(
                branch["outputArtifact"],
                paths
                    .artifact_file(
                        task,
                        &terminal.runtime_context.run_id,
                        &terminal.runtime_context.round_id,
                        stage,
                        &terminal.runtime_context.attempt_id,
                        "implementation-result"
                    )
                    .as_str()
            );
        }
    }

    #[test]
    fn parallel_parent_plan_reaches_recovered_branch_entries_and_join_report() {
        run_case(true);
    }

    #[test]
    fn new_round_group_retry_keeps_prefix_and_feedback_and_rejects_missing_prior_round() {
        let (_temp, _repo, paths, probe, app, profile) = fixture();
        let task = "parallel-inputs";
        let mut nodes = vec![
            json!({"type":"parallel-group", "id":"group", "maxParallel":1,"branches":[{"id":"a","stages":["round-check"]},{"id":"b","stages":["observe"]}]}),
        ];
        for id in ["plan", "round-check", "observe", "feedback"] {
            nodes.push(json!({"id":id,"type":"worker","profile":profile,"provider":"claude-acp","output":{"kind":"json","artifact":"implementation-result"},"success_condition":{"path":"pass","equals":true}}));
        }
        let edges = json!([{"from":"plan","on":"success","to":"group"},{"from":"group","on":"failure","to":"group"},{"from":"group","on":"success","to":"feedback"},{"from":"feedback","on":"failure","to":"$new-round","new_round_entry":"group"},{"from":"feedback","on":"success","to":"$end"}]);
        gold_band::storage::write_json(&paths.workflow_file(task), &json!({"id":"new-round-group","version":"0.1","entry":"plan","control":{"max_attempts":2,"max_rounds":3},"nodes":nodes,"edges":edges})).unwrap();
        let prior = paths.round_file(task, "run-001", "round-002");
        let corrupt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let did_corrupt = corrupt.clone();
        let app = app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(event, gold_band::app::RuntimeLifecycleEvent::NodeStarted { ref round_id, metrics_unit_kind:Some(gold_band::dynamic::DynamicNodeKind::WorkflowInvocation), .. } if round_id == "round-003") && !did_corrupt.swap(true, std::sync::atomic::Ordering::SeqCst) {
                std::fs::write(&prior, "{invalid synthetic prior round").unwrap();
            }
        }));
        let outcome = app.run_start(task, None);
        assert!(
            corrupt.load(std::sync::atomic::Ordering::SeqCst),
            "fixture must reach round 3: {outcome:?}"
        );
        let calls = probe.0.invocations.lock().unwrap();
        let checks: Vec<_> = calls
            .iter()
            .filter(|r| r.runtime_context.node_id == "round-check")
            .collect();
        let retry = checks[2];
        let prefix: Vec<_> = retry
            .predecessors
            .iter()
            .map(|p| (p.round_id.as_str(), p.node_id.as_str()))
            .collect();
        let trigger = retry
            .new_round_trigger
            .as_ref()
            .map(|p| (p.round_id.as_str(), p.node_id.as_str()));
        // Only two visits in round 2. A corrupt immediate predecessor must not replay
        // round 1 feedback into an actual Provider call in round 3.
        assert_eq!(
            (prefix, trigger, checks.len()),
            (
                vec![("round-001", "plan"), ("round-002", "group")],
                Some(("round-001", "feedback")),
                3
            )
        );
        assert_ne!(
            app.run_status(task, "run-001").unwrap().outcome,
            Some(RunOutcome::Success)
        );
    }

    #[test]
    fn parallel_first_group_keeps_entries_empty_and_isolates_retries() {
        run_case(false);
    }
}
