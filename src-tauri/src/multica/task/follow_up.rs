//! A follow-up owns exactly one admitted ACP turn, never the completed Run.
use super::{
    ActiveRemoteRun, AppHandle, Arc, Binding, ConversationRunLocatorVm, MulticaRuntimeState,
    OnceLock, RunState, RunStatus, Runtime, SharedMulticaState, bridge,
    delivery_actions::{ManagedRun, resolve_run, unavailable},
    pending,
};
use crate::{
    commands::{CommandResult, command_error},
    multica::{
        client::MulticaClient,
        transcript::{
            self, DRAIN_TIMEOUT,
            git_report::GitChanges,
            model::{MAX_GIT_REPOSITORIES, TaskReport},
        },
    },
};
use gold_band::{
    acp::events::{AcpLifecycleOwner, AcpUiEvent},
    app::{AcpLiveEventContext, App},
    domain::RunOutcome,
    provider::AcpLiveTimelinePosition,
};

type LiveUpdate = Arc<
    dyn Fn(AcpLiveEventContext, AcpUiEvent, AcpLiveTimelinePosition) -> anyhow::Result<()>
        + Send
        + Sync,
>;

struct GitTurn {
    changes: GitChanges,
    turn_id: String,
    client: MulticaClient,
    reporting_stop: tokio_util::sync::CancellationToken,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl GitTurn {
    // Neither the pinned client nor the authority check belongs in a retained session.
    fn wrap(&self, expected: AcpLiveEventContext, emit: LiveUpdate) -> LiveUpdate {
        let changes = self.changes.clone();
        let turn_id = self.turn_id.clone();
        Arc::new(move |context, event, position| {
            if event.kind == "fileChangeSet"
                && context == expected
                && event.raw.as_ref().and_then(|raw| raw["turnId"].as_str())
                    == Some(turn_id.as_str())
            {
                changes.observe(&context, &event);
            }
            emit(context, event, position)
        })
    }

    async fn report(&self, task: &str, runtime: &str) {
        if self.reporting_stop.is_cancelled() || !(self.live)() {
            return;
        }
        let repositories = self.changes.collect().await;
        for rows in repositories.chunks(MAX_GIT_REPOSITORIES) {
            if self.reporting_stop.is_cancelled() || !(self.live)() {
                return;
            }
            let report = TaskReport {
                git_repositories: rows,
                ..Default::default()
            };
            if let Err(error) = self.client.post_task_report(task, runtime, report).await {
                tracing::debug!(code = "multica.git.follow_up_report_failed");
                if error.stops_reporting() {
                    self.reporting_stop.cancel();
                    return;
                }
            }
        }
    }
}

/// Reuse active_runs for the submit interlock and remote cancellation. This
/// guard stays on the command stack, not on App clones retained by ACP.
pub(crate) struct Turn<R: Runtime> {
    handle: AppHandle<R>,
    shared: SharedMulticaState,
    pub(super) binding: Arc<Binding>,
    git: Option<GitTurn>,
}

impl<R: Runtime> Turn<R> {
    pub(super) fn reserve(handle: &AppHandle<R>, managed: &ManagedRun<R>) -> CommandResult<Self> {
        let run = &managed.snapshot;
        if run.status != RunStatus::Completed || run.outcome != Some(RunOutcome::Success) {
            return Err(unavailable());
        }
        let pinned = &managed.pinned;
        let mut binding = Binding {
            target: pinned.target(),
            registration: pinned.registration.clone(),
            auto_target: None,
            run: OnceLock::new(),
            control: Default::default(),
        };
        binding.control.follow_up = true;
        let binding = Arc::new(binding);
        let active = ActiveRemoteRun {
            transcript_delivery: managed
                .local
                .lifecycle_bus
                .local_only_producer()
                .transcript_delivery(),
            workspace_id: binding.target.scope.workspace_id.clone(),
            local_project_id: managed.local.paths.project_id.clone(),
            local_task_id: run.task_id.clone(),
            local_run_id: run.id.clone(),
            issue_id: None,
            title: None,
            started_at: run.started_at.clone(),
            issue_kind: None,
        };
        if !binding.with_current(handle, &pinned.shared, |state| {
            state.register_delivery(&binding.target.remote_task_id, active, &binding)
        }) {
            return Err(pending::conflict());
        }
        Ok(Self {
            handle: handle.clone(),
            shared: pinned.shared.clone(),
            binding,
            git: None,
        })
    }

    pub(crate) fn live_update(
        &self,
        context: &AcpLiveEventContext,
        emit: LiveUpdate,
    ) -> LiveUpdate {
        match self.git.as_ref() {
            Some(git) => git.wrap(context.clone(), emit),
            None => emit,
        }
    }
}

impl<R: Runtime> Drop for Turn<R> {
    fn drop(&mut self) {
        // Only bind() on the prompt's blocking worker installs Git. Keep the submit
        // interlock until the bounded drain finishes; reserve-only guards never wait.
        if let Some(git) = self.git.take() {
            let target = &self.binding.target;
            tauri::async_runtime::block_on(async {
                let report = git.report(&target.remote_task_id, &target.scope.runtime_id);
                if tokio::time::timeout(DRAIN_TIMEOUT, report).await.is_err() {
                    tracing::debug!(code = "multica.git.follow_up_report_timeout");
                }
            });
        }
        // Follow-up does not emit a second RunCompleted for the original run.
        if MulticaRuntimeState::lock_degraded(&self.shared).is_some_and(|mut state| {
            state.finish_worker(&self.binding.target.remote_task_id, &self.binding, false)
        }) {
            bridge::emit_remote_tasks_updated(&self.handle);
        }
    }
}

pub(crate) fn bind<R: Runtime>(
    handle: &AppHandle<R>,
    app: App,
    run: Option<&RunState>,
    owner: &AcpLifecycleOwner,
    current_root: bool,
) -> CommandResult<(App, Option<Turn<R>>)> {
    let Some(run) = run.filter(|run| run.execution.remote_managed == Some(true)) else {
        return Ok((app, None));
    };
    if !current_root {
        return Err(unavailable());
    }
    let locator = ConversationRunLocatorVm {
        project_id: app.paths.project_id.clone(),
        task_id: run.task_id.clone(),
        task_uuid: run.task_uuid.clone(),
        run_id: run.id.clone(),
    };
    let managed = resolve_run(handle, &locator)?.ok_or_else(unavailable)?;
    if managed.snapshot.uuid != run.uuid || managed.snapshot.execution != run.execution {
        return Err(unavailable());
    }
    let mut turn = Turn::reserve(handle, &managed)?;
    let record = managed.current_record()?;
    let target = managed.pinned.target();
    let gateway = managed.gateway;
    let rules = gateway.node_rules(&target).ok_or_else(unavailable)?;
    // The claim may have sat idle since the last turn. Never restart an ended task.
    match gateway.task_live(&target) {
        Some(true) => (),
        ended => {
            if ended == Some(false) {
                gateway.forget_claim(&target);
                super::interventions::retire_draft(&managed.local, &record.task);
            }
            return Err(unavailable());
        }
    }
    let binding = turn.binding.clone();
    let task = record.task.clone();
    let _ = binding.control.task.set(task.clone());
    let schema = record.output_schema.clone();
    let shared = turn.shared.clone();
    let desktop = handle.clone();
    let owner_task = task.owner.clone();
    let reporting_stop = gateway.reporting_stop(&target, &task);
    let live = Arc::new(move || {
        binding.active(&desktop, &shared) && gateway.live(&target, &task, schema.as_deref())
    });
    let check = live.clone();
    let bus = app.lifecycle_bus.local_only_producer();
    let app = app
        .with_lifecycle_bus(bus)
        .with_live_remote_execution(move |run| {
            run.task_uuid.as_ref() == Some(&owner_task.task_uuid)
                && run.uuid.as_ref() == Some(&owner_task.run_uuid)
                && check()
        })
        .with_remote_follow_up_delivery(
            run,
            owner.clone(),
            record.task.clone(),
            record.output_schema,
            rules,
            record.revision,
            move |_| Some(record.task.clone()),
        )
        .map_err(command_error)?;
    if let Some(reporting_stop) = reporting_stop.filter(|stop| !stop.is_cancelled())
        && let Some(ctx) = bridge::desktop_context(handle)
        && transcript::origin(&ctx.config).as_ref() == Some(&turn.binding.target.scope.origin)
        && let Some(client) = bridge::multica_client(&ctx)
    {
        turn.git = Some(GitTurn {
            changes: GitChanges::new(&app, &managed.snapshot),
            turn_id: owner.turn_id.clone(),
            client,
            reporting_stop,
            live,
        });
    }
    bridge::emit_remote_tasks_updated(handle);
    Ok((app, Some(turn)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multica::{
        client::{test_client, tests::mock_http_responses},
        transcript::git_report::tests::{fixture, record, repository},
    };
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn follow_up_preserves_live_updates_and_only_reports_its_own_git_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(temp.path()).unwrap();
        let (changes, context, dir) = fixture(root);
        let remote = "https://example.invalid/current.git";
        repository(root, remote);
        repository(&root.join("old"), "https://example.invalid/old.git");
        let old = record(&dir, root, "previous", "old/file");
        let current = record(&dir, root, "admitted", "src/file");
        let mut foreign = context.clone();
        foreign.attempt_id = "other".into();
        let other = record(&dir.with_file_name("other"), root, "admitted", "old/file");
        let (base, server) = mock_http_responses(vec![(
            200,
            r#"{"status":"ok","supported_reports":["git_repositories"]}"#,
        )]);
        let client = test_client(base);
        let revoked = GitTurn {
            changes: fixture(root).0,
            turn_id: "admitted".into(),
            reporting_stop: Default::default(),
            client: client.clone(),
            live: Arc::new(|| false),
        };
        revoked.changes.observe(&context, &current);
        revoked.report("revoked", "r").await;

        let git = GitTurn {
            changes,
            turn_id: "admitted".into(),
            reporting_stop: Default::default(),
            client,
            live: Arc::new(|| true),
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let emit = git.wrap(
            context.clone(),
            Arc::new(move |_, _, _| {
                seen.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }),
        );
        let position = AcpLiveTimelinePosition::transient(1);
        emit(context.clone(), old, position).unwrap();
        emit(foreign, other, position).unwrap();
        emit(context, current, position).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        git.report("active", "r").await;
        let requests = server.join().unwrap();
        let (headers, body) = requests[0].split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("POST /api/daemon/tasks/active/report "));
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({
                "runtime_id":"r", "git_repositories":[{"repository":remote,"branch":"test","commit_sha":null}]
            })
        );
    }
}
