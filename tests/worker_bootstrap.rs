#[path = "support/forge_delivery_case.rs"]
mod forge_delivery_case;
include!("support/forge_parallel_parent_inputs.rs");
#[path = "fixtures/fixed_continue_ownership.rs"]
mod fixed_continue_ownership;
#[path = "support/forge_parallel_retry_matrix.rs"]
mod forge_parallel_retry_matrix;
mod support;

use camino::Utf8PathBuf;
use gold_band::app::forge_service::ForgeCompileOutcome;
use gold_band::app::{App, CreateTaskInput, is_run_continuable};
use gold_band::domain::{PauseReason, RunOutcome, RunStatus, SessionMode, VERSION};
use gold_band::dsl::{NodeDsl, WorkflowDsl};
use gold_band::forge::{
    ForgeSpec, ForgeStage, ForgeWorkflow, OnFailure, SPEC_VERSION, StageOutputKind, StageRole,
};
use gold_band::provider::{
    DoctorResult, OutputArtifactPayload, ProviderAdapter, ProviderCapabilities, ProviderInfo,
    ProviderResultPayload, ProviderRunResult, ProviderRunStatus, RuntimeControlIntent, SessionRef,
    UserPromptRenderMode, WorkerInvocation,
};
use gold_band::runtime::{NodeState, RoundState, RunState, WorkerRefState};
use gold_band::workflow_model_binding::TaskAuthoringWorkflow;
use gold_band::workflow_model_binding::{WorkerModelBinding, migrate_authoring_workflow};
use std::sync::{Arc, Barrier, Mutex};
use tempfile::tempdir;

use support::app_with_available_claude_provider;

fn app_with_provider(repo_root: Utf8PathBuf, provider: Box<dyn ProviderAdapter>) -> App {
    app_with_available_claude_provider(repo_root, provider)
}

#[derive(Clone, Default)]
struct RecordingProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for RecordingProvider {
    fn describe_provider(&self) -> ProviderInfo {
        ProviderInfo {
            provider_id: "fake".to_string(),
            display_name: "Fake".to_string(),
            capabilities: ProviderCapabilities {
                supports_open_session: true,
                supports_continue_session: true,
                supports_system_prompt: true,
                supports_raw_stream: false,
            },
            is_default: false,
        }
    }

    fn doctor(&self) -> DoctorResult {
        DoctorResult {
            available: true,
            error: None,
            capabilities: None,
        }
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        self.invocations.lock().unwrap().push(req);
        Ok(success_result())
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        _worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(Some("claude -c session-123".to_string()))
    }
}

#[derive(Clone)]
struct BlockingSuccessProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
    release: Arc<Barrier>,
}

impl BlockingSuccessProvider {
    fn new(participants: usize) -> Self {
        Self {
            invocations: Arc::new(Mutex::new(Vec::new())),
            release: Arc::new(Barrier::new(participants)),
        }
    }
}

impl ProviderAdapter for BlockingSuccessProvider {
    fn describe_provider(&self) -> ProviderInfo {
        RecordingProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        RecordingProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        self.invocations.lock().unwrap().push(req);
        self.release.wait();
        Ok(success_result())
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        _worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(Some("claude -c session-123".to_string()))
    }
}

fn write_dev_only_workflow(app: &App, task_id: &str) {
    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let dev_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Implement feature",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "dev-only",
          "entry": "dev",
          "control": {{
            "max_attempts": 1,
            "max_rounds": 1
          }},
          "nodes": [
            {{
              "id": "dev",
              "type": "worker",
              "provider": "claude-acp",
              "profile": "{}",
              "goal": "Create an implementation result",
              "output": {{ "kind": "json", "artifact": "implementation-result" }}
            }}
          ],
          "edges": [
            {{"from":"dev","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        format!(r#"{{"version":"0.1","id":"{}"}}"#, task_id),
    )
    .unwrap();
}

fn success_result() -> ProviderRunResult {
    ProviderRunResult {
        status: ProviderRunStatus::Success,
        exit_code: Some(0),
        result_payload: Some(ProviderResultPayload {
            output_artifact: Some(OutputArtifactPayload {
                name: "implementation-result".to_string(),
                content: r#"{"version":"0.1","commands":[{"id":"build","run":"cargo test","purpose":"validate"}]}"#.to_string(),
            }),
        }),
        worker_ref_seed: Some(SessionRef {
            provider: "claude-acp".to_string(),
            mode: SessionMode::New,
            supports_open_session: true,
            supports_continue_session: true,
            continue_ref: Some(serde_json::json!({"sessionId":"session-123"})),
            open_command: Some("claude -c session-123".to_string()),
        }),
        stream_path: None,
        runtime_error: None,
        runtime_control_output: None,

    }
}

#[derive(Clone, Default)]
struct InterruptThenSuccessProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for InterruptThenSuccessProvider {
    fn describe_provider(&self) -> ProviderInfo {
        ProviderInfo {
            provider_id: "fake".to_string(),
            display_name: "Fake".to_string(),
            capabilities: ProviderCapabilities {
                supports_open_session: true,
                supports_continue_session: true,
                supports_system_prompt: true,
                supports_raw_stream: false,
            },
            is_default: false,
        }
    }

    fn doctor(&self) -> DoctorResult {
        DoctorResult {
            available: true,
            error: None,
            capabilities: None,
        }
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let mut invocations = self.invocations.lock().unwrap();
        let status = if invocations.is_empty() {
            ProviderRunStatus::Interrupted
        } else {
            ProviderRunStatus::Success
        };
        invocations.push(req);

        Ok(ProviderRunResult {
            status,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: "accept-result".to_string(),
                    content: r#"{"result":true,"reason":"accepted"}"#.to_string(),
                }),
            }),
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        _worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(Some("claude -c session-123".to_string()))
    }
}

#[derive(Clone, Default)]
struct InterruptedThenContinueProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for InterruptedThenContinueProvider {
    fn describe_provider(&self) -> ProviderInfo {
        RecordingProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        RecordingProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let mut invocations = self.invocations.lock().unwrap();
        let first = invocations.is_empty();
        let session_mode = req.session_mode;
        invocations.push(req);
        if first {
            return Ok(ProviderRunResult {
                status: ProviderRunStatus::Interrupted,
                exit_code: Some(0),
                result_payload: None,
                worker_ref_seed: Some(SessionRef {
                    provider: "claude-acp".to_string(),
                    mode: SessionMode::New,
                    supports_open_session: true,
                    supports_continue_session: true,
                    continue_ref: Some(serde_json::json!({"sessionId":"session-123"})),
                    open_command: Some("claude -c session-123".to_string()),
                }),
                stream_path: None,
                runtime_error: None,
                runtime_control_output: None,
            });
        }
        assert_eq!(session_mode, SessionMode::Continue);
        Ok(success_result())
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        _worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(Some("claude -c session-123".to_string()))
    }
}

#[derive(Clone, Default)]
struct AlwaysFailAcceptanceProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for AlwaysFailAcceptanceProvider {
    fn describe_provider(&self) -> ProviderInfo {
        ProviderInfo {
            provider_id: "fake".to_string(),
            display_name: "Fake".to_string(),
            capabilities: ProviderCapabilities {
                supports_open_session: true,
                supports_continue_session: true,
                supports_system_prompt: true,
                supports_raw_stream: false,
            },
            is_default: false,
        }
    }

    fn doctor(&self) -> DoctorResult {
        DoctorResult {
            available: true,
            error: None,
            capabilities: None,
        }
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        self.invocations.lock().unwrap().push(req);
        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: "accept-result".to_string(),
                    content: r#"{"result":false,"reason":"needs another round"}"#.to_string(),
                }),
            }),
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

#[derive(Clone, Default)]
struct NewRoundScopedContextProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for NewRoundScopedContextProvider {
    fn describe_provider(&self) -> ProviderInfo {
        AlwaysFailAcceptanceProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        AlwaysFailAcceptanceProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        std::fs::create_dir_all(req.runtime_context.attachments_dir.as_std_path())?;
        let node_id = req.runtime_context.node_id.clone();
        let round_id = req.runtime_context.round_id.clone();
        match (round_id.as_str(), node_id.as_str()) {
            ("round-001", "plan") => {
                std::fs::write(
                    req.runtime_context
                        .attachments_dir
                        .join("tech-plan.md")
                        .as_std_path(),
                    "plan",
                )?;
            }
            ("round-001", "dev") => {
                std::fs::write(
                    req.runtime_context
                        .attachments_dir
                        .join("dev-report.md")
                        .as_std_path(),
                    "old dev",
                )?;
            }
            ("round-001", "accept") => {
                std::fs::write(
                    req.runtime_context
                        .attachments_dir
                        .join("accept-report.md")
                        .as_std_path(),
                    "failed accept",
                )?;
            }
            ("round-002", "dev") => {
                std::fs::write(
                    req.runtime_context
                        .attachments_dir
                        .join("dev-report.md")
                        .as_std_path(),
                    "new dev",
                )?;
            }
            _ => {}
        }

        let accept_invocation_index = {
            let invocations = self.invocations.lock().unwrap();
            invocations
                .iter()
                .filter(|invocation| invocation.runtime_context.node_id == "accept")
                .count()
        };
        self.invocations.lock().unwrap().push(req);

        let output_artifact = if node_id == "accept" {
            let passed = accept_invocation_index > 0;
            Some(OutputArtifactPayload {
                name: "accept-result".to_string(),
                content: format!(
                    r#"{{"result":{},"reason":"{}"}}"#,
                    passed,
                    if passed {
                        "accepted"
                    } else {
                        "needs another round"
                    }
                ),
            })
        } else {
            None
        };

        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: output_artifact.map(|output_artifact| ProviderResultPayload {
                output_artifact: Some(output_artifact),
            }),
            worker_ref_seed: None,
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

#[derive(Clone, Default)]
struct MultiAttemptContinueProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for MultiAttemptContinueProvider {
    fn describe_provider(&self) -> ProviderInfo {
        ProviderInfo {
            provider_id: "fake".to_string(),
            display_name: "Fake".to_string(),
            capabilities: ProviderCapabilities {
                supports_open_session: true,
                supports_continue_session: true,
                supports_system_prompt: true,
                supports_raw_stream: false,
            },
            is_default: false,
        }
    }

    fn doctor(&self) -> DoctorResult {
        DoctorResult {
            available: true,
            error: None,
            capabilities: None,
        }
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let node_id = req.runtime_context.node_id.clone();
        let attempt_id = req.runtime_context.attempt_id.clone();
        let session_mode = req.session_mode;
        if node_id == "dev" && attempt_id == "attempt-001" {
            // A crash leftover must never become the source of a later continue.
            let orphan = req.attempt_dir.parent().unwrap().join("attempt-999");
            gold_band::storage::write_json(
                &orphan.join("worker-ref.json"),
                &serde_json::json!({
                    "version": gold_band::domain::VERSION,
                    "provider": "claude-acp",
                    "mode": "continue",
                    "supports_open_session": true,
                    "supports_continue_session": true,
                    "continue_ref": { "sessionId": "uncommitted-session" },
                    "open_command": null
                }),
            )?;
        }
        let review_count = if node_id == "review" {
            self.invocations
                .lock()
                .unwrap()
                .iter()
                .filter(|invocation| invocation.runtime_context.node_id == "review")
                .count()
                + 1
        } else {
            0
        };
        self.invocations.lock().unwrap().push(req);
        let success = node_id != "review" || review_count >= 3;

        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: format!("{node_id}-result"),
                    content: format!(r#"{{"result":{success},"reason":"{node_id} {attempt_id}"}}"#),
                }),
            }),
            worker_ref_seed: Some(SessionRef {
                provider: "claude-acp".to_string(),
                mode: session_mode,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(
                    serde_json::json!({"sessionId": format!("{node_id}-{attempt_id}")}),
                ),
                open_command: Some(format!("claude -c {node_id}-{attempt_id}")),
            }),
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn run_worker_with_callbacks(
        &self,
        req: WorkerInvocation,
        _live_update: Option<gold_band::provider::AcpLiveUpdate<'_>>,
        _session_update: Option<gold_band::provider::AcpSessionUpdate<'_>>,
        prompt_accepted: Option<gold_band::provider::AcpPromptAccepted<'_>>,
    ) -> anyhow::Result<ProviderRunResult> {
        if let Some(callback) = prompt_accepted {
            callback(
                req.resume_prompt_id.as_deref().unwrap_or("test-prompt"),
                None,
            )?;
        }
        self.run_worker(req)
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

#[derive(Clone, Default)]
struct OneRepairProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for OneRepairProvider {
    fn describe_provider(&self) -> ProviderInfo {
        MultiAttemptContinueProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        MultiAttemptContinueProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let node_id = req.runtime_context.node_id.clone();
        let attempt_id = req.runtime_context.attempt_id.clone();
        let session_mode = req.session_mode;
        let review_count = if node_id == "review" {
            self.invocations
                .lock()
                .unwrap()
                .iter()
                .filter(|invocation| invocation.runtime_context.node_id == "review")
                .count()
                + 1
        } else {
            0
        };
        self.invocations.lock().unwrap().push(req);
        let success = node_id != "review" || review_count >= 2;

        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: format!("{node_id}-result"),
                    content: format!(r#"{{"result":{success},"reason":"{node_id} {attempt_id}"}}"#),
                }),
            }),
            worker_ref_seed: Some(SessionRef {
                provider: "claude-acp".to_string(),
                mode: session_mode,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(
                    serde_json::json!({"sessionId": format!("{node_id}-{attempt_id}")}),
                ),
                open_command: Some(format!("claude -c {node_id}-{attempt_id}")),
            }),
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

#[derive(Clone, Default)]
struct RepairExhaustionProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for RepairExhaustionProvider {
    fn describe_provider(&self) -> ProviderInfo {
        RecordingProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        RecordingProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let session_mode = req.session_mode;
        let invocation_count = {
            let mut invocations = self.invocations.lock().unwrap();
            invocations.push(req);
            invocations.len()
        };
        let content = if invocation_count <= 4 {
            "unexpected status 502 Bad Gateway".to_string()
        } else {
            r#"{"result":true,"reason":"fixed by user guidance"}"#.to_string()
        };

        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: "accept-result".to_string(),
                    content,
                }),
            }),
            worker_ref_seed: Some(SessionRef {
                provider: "claude-acp".to_string(),
                mode: session_mode,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(serde_json::json!({"sessionId":"repair-session"})),
                open_command: Some("claude -c repair-session".to_string()),
            }),
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(&self, worker_ref: &SessionRef) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

#[derive(Clone, Default)]
struct TerminalMessageAnomalyProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
}

impl ProviderAdapter for TerminalMessageAnomalyProvider {
    fn describe_provider(&self) -> ProviderInfo {
        RecordingProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        RecordingProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let session_mode = req.session_mode;
        self.invocations.lock().unwrap().push(req);
        Ok(ProviderRunResult {
            status: ProviderRunStatus::Failure,
            exit_code: None,
            result_payload: None,
            worker_ref_seed: Some(SessionRef {
                provider: "claude-acp".to_string(),
                mode: session_mode,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(serde_json::json!({"sessionId":"terminal-anomaly-session"})),
                open_command: Some("claude -c terminal-anomaly-session".to_string()),
            }),
            stream_path: None,
            runtime_error: Some(gold_band::runtime_error::manual_runtime_error_info(
                gold_band::runtime_error::RuntimeErrorDomain::Provider,
                "provider.acp-terminal-message-unidentified",
                "ACP prompt ended with anonymous Agent text after producing a stable Agent message",
                serde_json::json!({
                    "observedStableMessage": true,
                    "terminalMessageHasStableId": false,
                }),
            )),
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(&self, worker_ref: &SessionRef) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

#[test]
fn terminal_message_identity_anomaly_pauses_without_artifact_repair() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-terminal-message-anomaly";
    let provider = TerminalMessageAnomalyProvider::default();
    let app = app_with_provider(repo_root, Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Do not repair an untrusted terminal message",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "terminal-message-anomaly-flow",
          "entry": "accept",
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        format!(r#"{{"version":"0.1","id":"{task_id}"}}"#),
    )
    .unwrap();

    let paused = app.run_start(task_id, None).unwrap();

    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.outcome, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::RuntimeAbnormal));
    assert!(is_run_continuable(&paused));
    assert_eq!(
        provider.invocations.lock().unwrap().len(),
        1,
        "manual terminal anomaly must not enter invalid-output repair"
    );
    let events = app.run_events(task_id, "run-001").unwrap().unwrap();
    assert!(events.contains("provider.acp-terminal-message-unidentified"));
    assert!(!events.contains("runtime_auto_retry"));
    assert!(!events.contains("invalid_output_repair_requested"));
}

#[test]
fn invalid_output_repair_exhaustion_pauses_as_resumable_runtime_abnormal() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-invalid-output-repair";
    let provider = RepairExhaustionProvider::default();
    let app = app_with_provider(repo_root, Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Check repair exhaustion",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "invalid-output-repair-flow",
          "entry": "accept",
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        format!(r#"{{"version":"0.1","id":"{task_id}"}}"#),
    )
    .unwrap();

    let paused = app.run_start(task_id, None).unwrap();

    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.outcome, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::RuntimeAbnormal));
    assert!(is_run_continuable(&paused));
    let round: RoundState =
        gold_band::storage::read_json(&app.paths.round_file(task_id, "run-001", "round-001"))
            .unwrap();
    assert_eq!(round.status, RunStatus::Paused);
    assert_eq!(round.outcome, None);
    let node: NodeState = gold_band::storage::read_json(&app.paths.node_file(
        task_id,
        "run-001",
        "round-001",
        "accept",
        "attempt-001",
    ))
    .unwrap();
    assert_eq!(node.status, RunStatus::Paused);
    assert_eq!(node.outcome, None);
    assert_eq!(node.runtime_execution_id, None);
    let events =
        std::fs::read_to_string(app.paths.run_events_file(task_id, "run-001").as_std_path())
            .unwrap();
    let paused_event: serde_json::Value = events
        .lines()
        .rev()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|event| event["type"] == "run_paused")
        .expect("run_paused event");
    let runtime_error = &paused_event["data"]["controlFailure"]["runtimeError"];
    assert_eq!(runtime_error["code"]["domain"], "workflow");
    assert_eq!(
        runtime_error["code"]["code"],
        "workflow.output.repair-exhausted"
    );
    assert_eq!(runtime_error["recovery"], "manual");
    assert_eq!(runtime_error["params"]["nodeId"], "accept");
    assert_eq!(runtime_error["params"]["repairAttempts"], 3);
    assert_eq!(runtime_error["params"]["maxRepairAttempts"], 3);

    {
        let invocations = provider.invocations.lock().unwrap();
        assert_eq!(invocations.len(), 4, "initial turn plus three repair turns");
        assert_eq!(
            invocations[0].user_prompt_render_mode,
            UserPromptRenderMode::RequirementTask
        );
        assert!(invocations[1..].iter().all(|invocation| {
            invocation.user_prompt_render_mode == UserPromptRenderMode::RuntimeRepair
        }));
    }

    let completed = app
        .run_continue(
            task_id,
            "run-001",
            Some("user-repair-001".to_string()),
            Some("请重新生成符合 schema 的结果".to_string()),
        )
        .unwrap();

    let durable = app.run_status(task_id, "run-001").unwrap();
    let resumed_node: NodeState = gold_band::storage::read_json(&app.paths.node_file(
        task_id,
        "run-001",
        "round-001",
        "accept",
        "attempt-001",
    ))
    .unwrap();
    assert_eq!(
        completed.status,
        RunStatus::Completed,
        "durable={:?}/{:?}, node={:?}/{:?}, invocations={}",
        durable.status,
        durable.outcome,
        resumed_node.status,
        resumed_node.outcome,
        provider.invocations.lock().unwrap().len()
    );
    assert_eq!(completed.outcome, Some(RunOutcome::Success));
    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 5);
    assert_eq!(
        invocations[4].user_prompt_render_mode,
        UserPromptRenderMode::UserMessage
    );
    assert!(
        invocations[4]
            .resume_prompt
            .as_deref()
            .unwrap_or_default()
            .contains("请重新生成符合 schema 的结果")
    );
}

#[derive(Clone, Copy, Debug, Default)]
enum ProbeLoad {
    #[default]
    Verify,
    Io,
    Compute,
    StopAtAdmission,
    StopOneAfterPartial,
    StopAfterJoin,
    DirtySource,
    IgnoredFileCollision,
    SwitchBranch,
    AttachDetached,
    DetachBranch,
    ReadOnly,
    ReadOnlyAdvanceHead,
    ReadOnlyDirty,
    ReadOnlyMerge,
    MergeCapability,
    FailedJoinRecovery,
}
impl ProbeLoad {
    fn read_only(self) -> bool {
        matches!(
            self,
            Self::ReadOnly
                | Self::ReadOnlyAdvanceHead
                | Self::ReadOnlyDirty
                | Self::ReadOnlyMerge
                | Self::MergeCapability
        )
    }

    fn switches_checkout(self) -> bool {
        matches!(
            self,
            Self::SwitchBranch | Self::AttachDetached | Self::DetachBranch
        )
    }

    fn recovery(self) -> bool {
        matches!(
            self,
            Self::StopAtAdmission | Self::StopOneAfterPartial | Self::StopAfterJoin
        )
    }
}
#[derive(Clone, Default)]
struct BranchProbe {
    load: ProbeLoad,
    starts: Arc<Mutex<Vec<std::time::Instant>>>,
    state: Arc<(
        Mutex<(usize, usize, Vec<(String, Utf8PathBuf)>)>,
        std::sync::Condvar,
    )>,
    fail_node: Option<&'static str>,
    conflict: bool,
    memory_owner: Option<Utf8PathBuf>,
}
impl ProviderAdapter for BranchProbe {
    fn describe_provider(&self) -> ProviderInfo {
        RecordingProvider::default().describe_provider()
    }
    fn doctor(&self) -> DoctorResult {
        RecordingProvider::default().doctor()
    }
    fn open_session(&self, _: &SessionRef) -> anyhow::Result<()> {
        Ok(())
    }
    fn build_continue_command(&self, _: &SessionRef) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    fn run_worker(&self, mut req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        if let Some(owner) = &self.memory_owner {
            gold_band::provider::prepare_prompt_bundle(&mut req)?;
            let server = req
                .mcp_servers
                .iter()
                .find(|s| s["name"] == gold_band::memory::mcp::SERVER_NAME)
                .ok_or_else(|| anyhow::anyhow!("missing memory server"))?;
            let binding: serde_json::Value = serde_json::from_str(
                server["args"][1]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing memory session binding"))?,
            )?;
            assert_eq!(binding["repo_root"], owner.as_str());
            assert_eq!(binding["project_id"], req.runtime_context.project_id);
            assert_eq!(binding["task_id"], req.runtime_context.task_id);
            if req.runtime_context.node_id.starts_with("step-") {
                assert_ne!(&req.adapter_workspace_dir, owner);
            }
        }
        let id = req.runtime_context.node_id;
        let (lock, cv) = self.state.as_ref();
        let mut state = lock.lock().unwrap();
        state.0 += 1;
        state.1 = state.1.max(state.0);
        state.2.push((id.clone(), req.workspace_dir.clone()));
        cv.notify_all();
        if matches!(self.load, ProbeLoad::Verify) {
            let (s, wait) = cv
                .wait_timeout_while(state, std::time::Duration::from_secs(15), |s| s.2.len() < 2)
                .unwrap();
            anyhow::ensure!(!wait.timed_out(), "two admitted workers never overlapped");
            drop(s);
        } else {
            drop(state);
        }
        if id.starts_with("step-") {
            self.starts.lock().unwrap().push(std::time::Instant::now());
            match self.load {
                ProbeLoad::Verify
                | ProbeLoad::DirtySource
                | ProbeLoad::ReadOnly
                | ProbeLoad::ReadOnlyDirty
                | ProbeLoad::ReadOnlyMerge
                | ProbeLoad::MergeCapability
                | ProbeLoad::FailedJoinRecovery
                | ProbeLoad::ReadOnlyAdvanceHead
                | ProbeLoad::SwitchBranch
                | ProbeLoad::AttachDetached
                | ProbeLoad::DetachBranch
                | ProbeLoad::StopAtAdmission
                | ProbeLoad::StopOneAfterPartial
                | ProbeLoad::StopAfterJoin => {}
                ProbeLoad::IgnoredFileCollision => {
                    if id == "step-0" {
                        std::fs::write(
                            req.workspace_dir.join("settings.local"),
                            "branch settings",
                        )?;
                        fixture_git(
                            &req.workspace_dir,
                            &["add", "--force", "--", "settings.local"],
                        );
                    }
                }
                ProbeLoad::Io => std::thread::sleep(std::time::Duration::from_millis(250)),
                ProbeLoad::Compute => {
                    let mut buf = vec![1u8; 8 * 1024 * 1024];
                    for i in 0..128 {
                        buf[i] = i as u8;
                        std::hint::black_box(blake3::hash(&buf));
                    }
                }
            }
        }
        if id.starts_with("step-") && !self.load.read_only() {
            let file = if self.conflict {
                "conflict.txt".to_string()
            } else {
                format!("{id}.txt")
            };
            std::fs::write(req.workspace_dir.join(file), &id)?;
        }
        lock.lock().unwrap().0 -= 1;
        let mut result = success_result();
        result
            .result_payload
            .as_mut()
            .unwrap()
            .output_artifact
            .as_mut()
            .unwrap()
            .content = serde_json::json!({"pass": self.fail_node != Some(id.as_str())}).to_string();
        Ok(result)
    }
}

fn fixture_git(repo: &camino::Utf8Path, args: &[&str]) -> String {
    let result = gold_band::git::GitCommandRunner::default()
        .run(repo, args)
        .unwrap();
    assert!(result.success, "{args:?}: {}", result.stderr);
    result.stdout
}

fn static_group_fixture(fail_first: bool, conflict: bool, budget: usize, load: ProbeLoad) -> u128 {
    run_group_fixture(fail_first, conflict, budget, load, false)
}

fn run_group_fixture(
    fail_first: bool,
    conflict: bool,
    budget: usize,
    load: ProbeLoad,
    with_memory: bool,
) -> u128 {
    let tmp = tempdir().unwrap();
    let repo = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let runner = gold_band::git::GitCommandRunner::default();
    for args in [
        vec!["init"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    ] {
        let r = runner.run(&repo, &args).unwrap();
        assert!(r.success, "{}", r.stderr);
    }
    let provider = BranchProbe {
        memory_owner: with_memory.then(|| repo.clone()),
        fail_node: fail_first.then_some("step-0"),
        conflict,
        load,
        ..Default::default()
    };
    let app = app_with_provider(repo.clone(), Box::new(provider.clone()));
    if with_memory {
        app.paths.provision_project_manifest().unwrap();
        gold_band::storage::write_json(
            &app.paths.user_settings_file(),
            &gold_band::config::SettingsConfig {
                context_servers: Some(vec![gold_band::memory::mcp::managed_server_config(
                    "gold-band.exe".into(),
                )]),
                ..Default::default()
            },
        )
        .unwrap();
    }
    // Without GOLD_BAND_HOME the test storage layer deliberately nests an
    // isolated test home under this temporary repo. Exclude only that home,
    // not untracked source files and not the user's global Git configuration.
    if let Ok(relative) = app.paths.user_gold_band_root.strip_prefix(&repo) {
        gold_band::git::GitRepositoryService::default()
            .ensure_local_exclude(
                &repo,
                &format!("/{}/", relative.as_str().replace('\\', "/")),
            )
            .unwrap();
    }
    if matches!(load, ProbeLoad::IgnoredFileCollision) {
        std::fs::write(
            repo.join(".gitignore"),
            "*.local
",
        )
        .unwrap();
        fixture_git(&repo, &["add", ".gitignore"]);
        fixture_git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "ignore local settings",
            ],
        );
        std::fs::write(repo.join("settings.local"), "private settings").unwrap();
        std::fs::write(repo.join("unrelated.local"), "unrelated settings").unwrap();
    }
    if matches!(load, ProbeLoad::DirtySource) {
        std::fs::write(repo.join("uncommitted-user-file.txt"), "untouched").unwrap();
    }
    let task = "task-static";
    write_dev_only_workflow(&app, task);
    let profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.name == "开发")
        .unwrap()
        .id;
    let width = if load.read_only()
        || matches!(
            load,
            ProbeLoad::IgnoredFileCollision | ProbeLoad::FailedJoinRecovery
        ) {
        2
    } else if load.recovery() {
        3
    } else {
        6
    };
    let mut nodes=(0..width).map(|i|serde_json::json!({"type":"worker","provider":"claude-acp","id":format!("step-{i}"),"profile":profile,"output":{"kind":"json","artifact":"implementation-result"},"success_condition":{"path":"pass","equals":true}})).collect::<Vec<_>>();
    let branches = (0..width)
        .map(|i| serde_json::json!({"id":format!("b-{i}"),"stages":[format!("step-{i}")]}))
        .collect::<Vec<_>>();
    nodes.push(serde_json::json!({"type":"parallel-group","id":"group","maxParallel":budget,"branches":branches}));
    nodes.push(serde_json::json!({"type":"worker","id":"report","profile":profile,"provider":"claude-acp"}));
    let workflow = serde_json::json!({"version":"0.1","id":"parallel","entry":"group","control":{"max_attempts":1},"nodes":nodes,"edges":[{"from":"step-0","to":"step-0","on":"failure"},{"from":"group","to":"report","on":"success"},{"from":"group","to":"$end","on":"failure"},{"from":"report","to":"$end","on":"success"}]});
    std::fs::write(app.paths.workflow_file(task), workflow.to_string()).unwrap();
    // These callbacks fire after actual durable state transitions. Stop through the
    // public API, then reconstruct App from disk; there are no production failpoints.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut fork = String::new();
    if load.read_only()
        || load.switches_checkout()
        || matches!(load, ProbeLoad::IgnoredFileCollision)
    {
        fork = fixture_git(&repo, &["rev-parse", "HEAD"]);
        fixture_git(&repo, &["switch", "-c", "source"]);
    }
    let barrier_artifact = app.paths.artifact_file(
        task,
        "run-001",
        "round-001",
        "group",
        "attempt-001",
        gold_band::dsl::PARALLEL_GROUP_RESULT,
    );
    let app = if matches!(load, ProbeLoad::FailedJoinRecovery) {
        // Interrupt at a real durability boundary, after every terminal child has been
        // persisted but before the failure barrier result can be atomically written.
        let blocker = barrier_artifact.clone();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(&event, gold_band::app::RuntimeLifecycleEvent::NodeStarted {node_id, ..} if node_id == "step-0") {
                std::fs::create_dir_all(&blocker).unwrap();
            }
        }))
    } else if matches!(
        load,
        ProbeLoad::ReadOnlyAdvanceHead | ProbeLoad::ReadOnlyDirty | ProbeLoad::ReadOnlyMerge
    ) {
        let source = repo.clone();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(&event, gold_band::app::RuntimeLifecycleEvent::NodeCompleted {node_id, ..} if node_id == "step-0") {
                if matches!(load, ProbeLoad::ReadOnlyDirty) {
                    std::fs::write(source.join("local.txt"), "keep me").unwrap();
                } else if matches!(load, ProbeLoad::ReadOnlyMerge) {
                    let head = fixture_git(&source, &["rev-parse", "HEAD"]);
                    std::fs::write(source.join(".git/MERGE_HEAD"), format!("{head}
")).unwrap();
                } else {
                    fixture_git(&source, &[
                    "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                    "commit", "--allow-empty", "-m", "advance source",
                    ]);
                }
            }
        }))
    } else if load.switches_checkout() {
        fixture_git(&repo, &["branch", "other"]);
        for branch in ["source", "other"] {
            assert_eq!(fixture_git(&repo, &["rev-parse", branch]), fork);
        }
        if matches!(load, ProbeLoad::AttachDetached) {
            fixture_git(&repo, &["switch", "--detach"]);
        }
        let temp_repo = repo.clone();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if matches!(&event, gold_band::app::RuntimeLifecycleEvent::NodeCompleted {node_id, ..} if node_id == "step-0") {
                fixture_git(&temp_repo, if matches!(load, ProbeLoad::DetachBranch) {
                    &["switch", "--detach"]
                } else {
                    &["switch", "other"]
                });
            }
        }))
    } else if load.recovery() {
        let control = app_with_provider(repo.clone(), Box::new(provider.clone()));
        let stopped = stop.clone();
        app.with_inline_lifecycle_subscriber(Arc::new(move |event| {
            use gold_band::app::RuntimeLifecycleEvent::{NodeCompleted, NodeStarted};
            let selected = match &event {
                NodeStarted {
                    metrics_unit_kind, ..
                } => {
                    matches!(load, ProbeLoad::StopAtAdmission)
                        && *metrics_unit_kind
                            == Some(gold_band::dynamic::DynamicNodeKind::WorkflowInvocation)
                }
                NodeCompleted { node_id, .. } => {
                    matches!(load, ProbeLoad::StopAfterJoin) && node_id == "group"
                        || matches!(load, ProbeLoad::StopOneAfterPartial) && node_id == "step-1"
                }
                _ => false,
            };
            if !selected || stopped.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            if matches!(load, ProbeLoad::StopOneAfterPartial) {
                let graph: gold_band::dynamic::DynamicGraphState =
                    gold_band::storage::read_json(&control.paths.dynamic_graph_file(
                        task,
                        "run-001",
                        "round-001",
                        "group",
                        "attempt-001",
                    ))
                    .unwrap();
                let branch = graph
                    .nodes
                    .iter()
                    .find(|n| n.workflow_id.as_deref() == Some("b-1"))
                    .unwrap();
                control
                    .pause_dynamic_attempt_runtime_state(
                        task,
                        "run-001",
                        "round-001",
                        "group",
                        "attempt-001",
                        &branch.id,
                        "attempt-001",
                        PauseReason::ProcessInterrupted,
                    )
                    .unwrap();
            } else {
                control
                    .run_pause(task, "run-001", PauseReason::ProcessInterrupted)
                    .unwrap();
            }
        }))
    } else {
        app
    };
    let start = std::time::Instant::now();
    let mut execution = app.run_start(task, None);
    if matches!(load, ProbeLoad::FailedJoinRecovery) {
        let graph: gold_band::dynamic::DynamicGraphState = gold_band::storage::read_json(
            &app.paths
                .dynamic_graph_file(task, "run-001", "round-001", "group", "attempt-001"),
        )
        .unwrap();
        assert!(graph.run.outcome.is_none());
        assert!(
            graph
                .nodes
                .iter()
                .all(|n| n.status == gold_band::dynamic::DynamicNodeStatus::Completed)
        );
        assert!(
            graph
                .nodes
                .iter()
                .any(|n| n.outcome == Some(gold_band::domain::NodeOutcome::Failure))
        );
        assert!(
            graph
                .workspaces
                .iter()
                .find(|w| w.kind == gold_band::dynamic::WorkspaceKind::Main)
                .unwrap()
                .checkpoint_commit
                .is_none()
        );
        assert_eq!(
            app.run_status(task, "run-001").unwrap().status,
            RunStatus::Paused
        );
        std::fs::remove_dir(&barrier_artifact).unwrap();
        std::fs::remove_file("upgraded").unwrap();
        let probes = std::fs::read("probes").unwrap();
        let recovered = app_with_provider(repo.clone(), Box::new(provider.clone()));
        execution = recovered.run_continue(task, "run-001", None, None);
        assert_eq!(
            std::fs::read("probes").unwrap(),
            probes,
            "pure failure join must not probe merge capabilities: {execution:?}"
        );
        assert!(barrier_artifact.is_file());
    }
    if matches!(load, ProbeLoad::IgnoredFileCollision) {
        assert_eq!(
            std::fs::read_to_string(repo.join("settings.local")).unwrap(),
            "private settings",
            "delivery overwrote an ignored user file: {execution:?}"
        );
        assert_eq!(fixture_git(&repo, &["rev-parse", "HEAD"]), fork);
        assert!(!repo.join("step-0.txt").exists(), "no partial fast-forward");
        assert_eq!(
            provider.state.0.lock().unwrap().2.len(),
            width,
            "no successor on refusal"
        );
        assert_eq!(
            app.run_status(task, "run-001").unwrap().status,
            RunStatus::Paused
        );
        assert!(
            std::fs::read_to_string(app.paths.run_events_file(task, "run-001"))
                .unwrap()
                .contains("parallel.integration-blocked")
        );
        std::fs::remove_file(repo.join("settings.local")).unwrap();
        let recovered = app_with_provider(repo.clone(), Box::new(provider.clone()));
        execution = recovered.run_continue(task, "run-001", None, None);
        assert_eq!(
            std::fs::read_to_string(repo.join("settings.local")).unwrap(),
            "branch settings"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("unrelated.local")).unwrap(),
            "unrelated settings"
        );
    }
    if matches!(load, ProbeLoad::MergeCapability) {
        let graph =
            app.paths
                .dynamic_graph_file(task, "run-001", "round-001", "group", "attempt-001");
        assert!(
            provider.state.0.lock().unwrap().2.is_empty(),
            "unsupported Git dispatched workers: {execution:?}"
        );
        assert!(!graph.exists(), "unsupported Git persisted a branch graph");
        assert!(!app.paths.run_file(task, "run-002").exists());
        assert_eq!(
            app.run_status(task, "run-001").unwrap().status,
            RunStatus::Paused
        );
        assert!(
            std::fs::read_to_string(app.paths.run_events_file(task, "run-001"))
                .unwrap()
                .contains("parallel.merge-unavailable")
        );
        std::fs::File::create_new("upgraded").unwrap();
        let recovered = app_with_provider(repo.clone(), Box::new(provider.clone()));
        execution = recovered.run_continue(task, "run-001", None, None);
    }
    if matches!(
        load,
        ProbeLoad::ReadOnlyAdvanceHead | ProbeLoad::ReadOnlyDirty | ProbeLoad::ReadOnlyMerge
    ) {
        assert_eq!(fixture_git(&repo, &["branch", "--show-current"]), "source");
        assert_eq!(
            fixture_git(
                &repo,
                &[
                    "rev-parse",
                    if matches!(load, ProbeLoad::ReadOnlyAdvanceHead) {
                        "HEAD^"
                    } else {
                        "HEAD"
                    }
                ]
            ),
            fork
        );
        assert_eq!(
            app.run_status(task, "run-001").unwrap().status,
            RunStatus::Paused,
            "read-only join must refuse a changed checkout: {execution:?}"
        );
        assert!(
            std::fs::read_to_string(app.paths.run_events_file(task, "run-001"))
                .unwrap()
                .contains("parallel.target-changed")
        );
        assert_eq!(
            provider
                .state
                .0
                .lock()
                .unwrap()
                .2
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["step-0", "step-1"],
            "both branches must finish without starting report"
        );
        match load {
            ProbeLoad::ReadOnlyDirty => {
                assert_eq!(
                    std::fs::read_to_string(repo.join("local.txt")).unwrap(),
                    "keep me"
                );
                std::fs::remove_file(repo.join("local.txt")).unwrap();
            }
            ProbeLoad::ReadOnlyMerge => std::fs::remove_file(repo.join(".git/MERGE_HEAD")).unwrap(),
            _ => {
                fixture_git(&repo, &["reset", "--keep", &fork]);
            }
        }
        let recovered = app_with_provider(repo.clone(), Box::new(provider.clone()));
        execution = recovered.run_continue(task, "run-001", None, None);
    }
    if load.read_only() {
        assert_eq!(fixture_git(&repo, &["branch", "--show-current"]), "source");
        assert_eq!(fixture_git(&repo, &["rev-parse", "HEAD"]), fork);
    }
    if load.switches_checkout() {
        let actual = fixture_git(&repo, &["branch", "--show-current"]);
        assert_eq!(
            actual,
            if matches!(load, ProbeLoad::DetachBranch) {
                ""
            } else {
                "other"
            }
        );
        let head = fixture_git(&repo, &["rev-parse", "HEAD"]);
        let source = fixture_git(&repo, &["rev-parse", "source"]);
        let other = fixture_git(&repo, &["rev-parse", "other"]);
        let report = provider
            .state
            .0
            .lock()
            .unwrap()
            .2
            .iter()
            .any(|(id, _)| id == "report");
        assert!(
            head == fork && source == fork && other == fork && !report,
            "advanced the wrong checkout: before source=other={fork}; after HEAD={head}, source={source}, other={other}, report={report}"
        );
        assert!(!repo.join("step-0.txt").exists());
        assert_eq!(
            app.run_status(task, "run-001").unwrap().status,
            RunStatus::Paused,
            "{execution:?}"
        );
        assert!(
            std::fs::read_to_string(app.paths.run_events_file(task, "run-001"))
                .unwrap()
                .contains("parallel.target-changed")
        );
        assert_eq!(
            provider.state.0.lock().unwrap().2.len(),
            width,
            "successor must not run on refusal"
        );
        fixture_git(
            &repo,
            if matches!(load, ProbeLoad::AttachDetached) {
                &["switch", "--detach"]
            } else {
                &["switch", "source"]
            },
        );
        let recovered = app_with_provider(repo.clone(), Box::new(provider.clone()));
        execution = recovered.run_continue(task, "run-001", None, None);
        assert_eq!(fixture_git(&repo, &["rev-parse", "other"]), fork);
        if matches!(load, ProbeLoad::AttachDetached) {
            assert_eq!(fixture_git(&repo, &["rev-parse", "source"]), fork);
            assert!(fixture_git(&repo, &["branch", "--show-current"]).is_empty());
        }
    }
    if matches!(load, ProbeLoad::DirtySource) {
        assert_eq!(execution.unwrap().status, RunStatus::Paused);
        assert!(provider.state.0.lock().unwrap().2.is_empty());
        assert!(
            std::fs::read_to_string(app.paths.run_events_file(task, "run-001"))
                .unwrap()
                .contains("parallel.source-dirty")
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("uncommitted-user-file.txt")).unwrap(),
            "untouched"
        );
        return 0;
    }
    if load.recovery() {
        assert!(
            stop.load(std::sync::atomic::Ordering::SeqCst),
            "{execution:?}"
        );
        assert_eq!(
            app.run_status(task, "run-001").unwrap().status,
            RunStatus::Paused
        );
        let events = provider
            .state
            .0
            .lock()
            .unwrap()
            .2
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        if matches!(load, ProbeLoad::StopAtAdmission) {
            assert!(events.is_empty(), "stop must fence first child launch");
        } else {
            assert_eq!(
                events,
                vec!["step-0", "step-1", "step-2"],
                "one stopped branch cannot cancel siblings or start report"
            );
        }
        let post_delivery_edit = repo.join("user-after-join.txt");
        if matches!(load, ProbeLoad::StopAfterJoin) {
            std::fs::write(&post_delivery_edit, "preserve after delivery").unwrap();
        }
        let recovered = app_with_provider(repo.clone(), Box::new(provider.clone()));
        execution = recovered.run_continue(task, "run-001", None, None);
        if matches!(load, ProbeLoad::StopAfterJoin) {
            assert_eq!(
                std::fs::read_to_string(post_delivery_edit).unwrap(),
                "preserve after delivery"
            );
        }
    }
    let elapsed = start.elapsed().as_millis();
    let run: RunState = gold_band::storage::read_json(&app.paths.run_file(task, "run-001"))
        .unwrap_or_else(|err| panic!("{err}: {execution:?}"));
    let state = provider.state.0.lock().unwrap();
    assert!(state.1 <= budget, "admission exceeded group budget");
    if matches!(load, ProbeLoad::Verify) {
        assert_eq!(
            state.1, 2,
            "two admitted workers must overlap: {execution:?}"
        );
    }
    let mut received = state
        .2
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    received.sort();
    let all = ["step-0", "step-1", "step-2", "step-3", "step-4", "step-5"];
    let mut expected = all[..width].to_vec();
    if fail_first {
        expected.push("step-0");
    } else if !conflict {
        expected.push("report");
    }
    expected.sort();
    assert_eq!(received, expected, "{execution:?}");
    let workspaces = state
        .2
        .iter()
        .filter(|(id, _)| id.starts_with("step-"))
        .map(|(_, cwd)| cwd)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(workspaces.len(), width);
    assert!(!workspaces.contains(&repo));
    if conflict {
        assert_ne!(run.outcome, Some(RunOutcome::Success));
        assert!(!repo.join("conflict.txt").exists());
    } else {
        assert_eq!(
            run.outcome,
            Some(if fail_first {
                RunOutcome::Failure
            } else {
                RunOutcome::Success
            }),
            "{execution:?}"
        );
        for i in 0..width {
            assert_eq!(
                repo.join(format!("step-{i}.txt")).exists(),
                !fail_first && !load.read_only()
            );
        }
    }
    let resolved: WorkflowDsl =
        gold_band::storage::read_json(&app.paths.task_workflow_resolved_file(task)).unwrap();
    assert_eq!(resolved.entry, "group");
    if matches!(load, ProbeLoad::Io | ProbeLoad::Compute) {
        let starts = provider.starts.lock().unwrap();
        let launch_ms = starts
            .iter()
            .map(|t| t.duration_since(start).as_millis())
            .collect::<Vec<_>>();
        println!(
            "load={load:?} budget={budget} elapsed_ms={elapsed} peak_workers={} launch_from_run_start_ms={launch_ms:?} peak_probe_buffer_bytes={}",
            state.1,
            if matches!(load, ProbeLoad::Compute) {
                state.1 * 8 * 1024 * 1024
            } else {
                0
            }
        );
    }
    elapsed
}

#[test]
#[ignore = "release-only, 36 runs with real temporary Git worktrees; not provider throughput or process tree RSS"]
fn static_parallel_group_budget_matrix() {
    assert!(!cfg!(debug_assertions), "matrix requires --release");
    for load in [ProbeLoad::Io, ProbeLoad::Compute] {
        let mut samples = std::collections::BTreeMap::<usize, Vec<u128>>::new();
        for round in 0..6 {
            for offset in 0..3 {
                let budget = [1, 3, 5][(round + offset) % 3];
                let elapsed = static_group_fixture(false, false, budget, load);
                if round > 0 {
                    samples.entry(budget).or_default().push(elapsed);
                }
            }
        }
        for (budget, mut times) in samples {
            times.sort_unstable();
            println!(
                "load={load:?} budget={budget} median_ms={} worst_ms={} samples={times:?}",
                times[2], times[4]
            );
        }
    }
}

#[test]
fn static_parallel_group_read_only_refuses_advanced_head_then_resumes() {
    static_group_fixture(false, false, 1, ProbeLoad::ReadOnlyAdvanceHead);
}

#[test]
fn static_parallel_group_read_only_refuses_dirty_checkout_then_resumes() {
    static_group_fixture(false, false, 1, ProbeLoad::ReadOnlyDirty);
}

#[test]
fn static_parallel_group_read_only_refuses_in_progress_merge_then_resumes() {
    static_group_fixture(false, false, 1, ProbeLoad::ReadOnlyMerge);
}

// Windows desktop acceptance: intercept only version/short help in a child process;
// all repository operations still use real Git and temporary worktrees.
#[cfg(windows)]
#[test]
fn static_parallel_group_probes_actual_merge_capability_before_dispatch() {
    with_merge_capability_fixture(
        "static_parallel_group_probes_actual_merge_capability_before_dispatch",
        || {
            static_group_fixture(false, false, 1, ProbeLoad::MergeCapability);
        },
    );
}
#[cfg(windows)]
#[test]
fn static_parallel_group_recovers_failed_barrier_without_merge_capability() {
    with_merge_capability_fixture(
        "static_parallel_group_recovers_failed_barrier_without_merge_capability",
        || {
            std::fs::File::create_new("upgraded").unwrap();
            static_group_fixture(true, false, 1, ProbeLoad::FailedJoinRecovery);
        },
    );
}
#[cfg(windows)]
fn with_merge_capability_fixture(test_name: &str, run: impl FnOnce()) {
    const CHILD: &str = "GB_FIXTURE_MERGE_CAPABILITY_CHILD";
    const PREFIX: &str = "gb-merge-capability-";
    if std::env::var_os(CHILD).is_some() {
        assert!(
            std::env::current_dir()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(PREFIX)
        );
        run();
        return;
    }
    let temp = tempfile::Builder::new().prefix(PREFIX).tempdir().unwrap();
    let real_git = gold_band::process::find_executable_in_path("git").unwrap();
    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    std::fs::write(temp.path().join("git.cmd"), concat!(
        "@echo off\r\n",
        "if \"%~1\"==\"--version\" (echo git version 2.36.0 & exit /b 0)\r\n",
        "if not \"%~1 %~2 %~3\"==\"--no-pager merge-tree -h\" goto real\r\n",
        "echo probe>>\"%~dp0probes\"\r\n",
        "if exist \"%~dp0upgraded\" (echo     --write-tree     do a real merge & exit /b 129)\r\n",
        "echo usage: git merge-tree base branch1 branch2 1>&2\r\nexit /b 129\r\n",
        ":real\r\n\"%GB_FIXTURE_REAL_GIT%\" %*\r\nexit /b %errorlevel%\r\n",
    )).unwrap();
    let result = gold_band::process::background_command(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("GB_FIXTURE_REAL_GIT", real_git)
        .current_dir(temp.path())
        .env(CHILD, "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", temp.path().join("no-global-config"))
        .env_remove("GOLD_BAND_HOME")
        .status()
        .unwrap();
    assert!(result.success(), "capability fixture failed: {result}");
}

#[test]
fn static_parallel_group_read_only_reports_once_at_fork() {
    static_group_fixture(false, false, 1, ProbeLoad::ReadOnly);
}

#[test]
fn static_parallel_group_refuses_switched_branch_at_same_commit_then_resumes() {
    static_group_fixture(false, false, 1, ProbeLoad::SwitchBranch);
}
#[test]
fn static_parallel_group_refuses_attachment_of_detached_target_then_resumes() {
    static_group_fixture(false, false, 1, ProbeLoad::AttachDetached);
}
#[test]
fn static_parallel_group_refuses_detachment_of_branch_target_then_resumes() {
    static_group_fixture(false, false, 1, ProbeLoad::DetachBranch);
}

#[test]
fn static_parallel_group_refuses_ignored_file_collision_then_resumes_with_unrelated_ignored_file() {
    static_group_fixture(false, false, 1, ProbeLoad::IgnoredFileCollision);
}
#[test]
fn static_parallel_group_requires_clean_source_without_touching_local_edits() {
    static_group_fixture(false, false, 1, ProbeLoad::DirtySource);
}
#[test]
fn static_parallel_group_recovers_after_admission_before_child_launch() {
    static_group_fixture(false, false, 1, ProbeLoad::StopAtAdmission);
}
#[test]
fn static_parallel_group_recovers_one_stopped_branch_without_replaying_siblings() {
    static_group_fixture(false, false, 1, ProbeLoad::StopOneAfterPartial);
}
#[test]
fn static_parallel_group_recovers_delivered_join_before_successor_claim() {
    static_group_fixture(false, false, 1, ProbeLoad::StopAfterJoin);
}

#[test]
fn static_parallel_group_runs_six_isolated_workers_and_reports_once() {
    run_group_fixture(false, false, 2, ProbeLoad::Verify, true);
}
#[test]
fn static_parallel_group_drains_siblings_after_branch_retry_exhaustion() {
    static_group_fixture(true, false, 2, ProbeLoad::Verify);
}
#[test]
fn static_parallel_group_conflict_never_partially_integrates_or_runs_report() {
    static_group_fixture(false, true, 2, ProbeLoad::Verify);
}

#[test]
fn run_start_executes_entry_worker_and_persists_outputs() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-001";

    let provider = RecordingProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let dev_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Implement feature",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "dev-only",
          "entry": "dev",
          "control": {{
            "max_attempts": 1,
            "max_rounds": 1
          }},
          "nodes": [
            {{
              "id": "dev",
              "type": "worker",
              "provider": "claude-acp",
              "profile": "{}",
              "goal": "Create an implementation result",
              "output": {{ "kind": "json", "artifact": "implementation-result" }}
            }}
          ],
          "edges": [
            {{"from":"dev","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-001"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.id, "run-001");

    let invocation_count = provider.invocations.lock().unwrap().len();
    assert_eq!(invocation_count, 1);

    let run_state: RunState =
        gold_band::storage::read_json(&app.paths.run_file(task_id, "run-001")).unwrap();
    assert_eq!(run_state.id, "run-001");

    let artifact_path = app.paths.artifact_file(
        task_id,
        "run-001",
        "round-001",
        "dev",
        "attempt-001",
        "implementation-result",
    );
    assert!(artifact_path.exists());

    let worker_ref_path =
        app.paths
            .worker_ref_file(task_id, "run-001", "round-001", "dev", "attempt-001");
    assert!(worker_ref_path.exists());
}

#[test]
fn run_pause_keeps_current_worker_paused_not_killed() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-pause-worker";
    let app = app_with_provider(repo_root, Box::new(RecordingProvider::default()));
    write_dev_only_workflow(&app, task_id);

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);

    let mut running_run: RunState =
        gold_band::storage::read_json(&app.paths.run_file(task_id, "run-001")).unwrap();
    running_run.status = RunStatus::Running;
    running_run.outcome = None;
    running_run.execution.phase = gold_band::runtime::RuntimeExecutionPhase::RunningNode;
    gold_band::storage::write_json(&app.paths.run_file(task_id, "run-001"), &running_run).unwrap();
    let node_path = app
        .paths
        .node_file(task_id, "run-001", "round-001", "dev", "attempt-001");
    let mut node: gold_band::runtime::NodeState =
        gold_band::storage::read_json(&node_path).unwrap();
    node.status = RunStatus::Running;
    node.outcome = None;
    gold_band::storage::write_json(&node_path, &node).unwrap();
    let pid_path =
        app.paths
            .provider_pid_file(task_id, "run-001", "round-001", "dev", "attempt-001");
    std::fs::write(pid_path.as_std_path(), "12345").unwrap();

    let paused = app
        .run_pause(task_id, "run-001", PauseReason::ProcessInterrupted)
        .unwrap();

    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::ProcessInterrupted));
    assert!(pid_path.exists());
    let node: gold_band::runtime::NodeState = gold_band::storage::read_json(&node_path).unwrap();
    assert_eq!(node.status, RunStatus::Paused);
    assert_eq!(node.outcome, None);
}

#[test]
fn stopped_attempt_success_does_not_complete_workflow() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-stop-race";
    let provider = BlockingSuccessProvider::new(2);
    let app = Arc::new(app_with_provider(repo_root, Box::new(provider.clone())));
    write_dev_only_workflow(&app, task_id);

    let runner = {
        let app = app.clone();
        let task_id = task_id.to_string();
        std::thread::spawn(move || app.run_start(&task_id, None).unwrap())
    };

    while provider.invocations.lock().unwrap().is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let paused = app
        .run_pause(task_id, "run-001", PauseReason::ProcessInterrupted)
        .unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    provider.release.wait();

    let returned = runner.join().unwrap();
    assert_eq!(returned.status, RunStatus::Running);
    let run: RunState =
        gold_band::storage::read_json(&app.paths.run_file(task_id, "run-001")).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
    assert!(
        !app.paths
            .artifact_file(
                task_id,
                "run-001",
                "round-001",
                "dev",
                "attempt-001",
                "implementation-result"
            )
            .exists()
    );
}

#[test]
fn commit_origin_is_frozen_at_creation_and_reaches_restarted_workers() {
    use gold_band::app::{CONVERSATION_SOURCE_DESKTOP, CreateConversationTaskCommand};
    use gold_band::config::{ConversationRunMode, RuntimeConfig};
    let temp = tempdir().unwrap();
    let repo = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    let desktop = App::for_desktop(repo.clone(), RuntimeConfig::default());
    assert!(desktop.paths.user_settings_file().starts_with(&repo));
    desktop.set_commit_source_marker_enabled(true).unwrap();
    let provider = InterruptedThenContinueProvider::default();
    let driver = app_with_provider(repo.clone(), Box::new(provider.clone()));

    // Real desktop workspace/background constructors, not a source string from the caller.
    let desktop = desktop
        .with_repo_root(repo.clone(), Default::default())
        .clone_for_background();
    let mut command = CreateConversationTaskCommand::new(
        CONVERSATION_SOURCE_DESKTOP,
        "Record the source".into(),
        ConversationRunMode::Direct,
    );
    command.direct_config =
        Some(serde_json::from_value(serde_json::json!({"agentType":"claude-acp"})).unwrap());
    let create = |host: &App| host.prepare_conversation_task(&command).unwrap().accept().0;
    let marked = create(&desktop);
    desktop.set_commit_source_marker_enabled(false).unwrap();
    let unmarked = create(&desktop);
    desktop.set_commit_source_marker_enabled(true).unwrap();
    let cli = create(&App::new(repo.clone()));
    assert!(
        driver
            .task_show(&marked)
            .unwrap()
            .commit_source_marker_enabled
    );
    assert!(
        !desktop
            .task_show(&unmarked)
            .unwrap()
            .commit_source_marker_enabled
    );
    assert!(
        !desktop
            .task_show(&cli)
            .unwrap()
            .commit_source_marker_enabled
    );

    // Opting in later must not mark either earlier task at the provider boundary.
    let unmarked_provider = RecordingProvider::default();
    let unmarked_driver = app_with_provider(repo, Box::new(unmarked_provider.clone()));
    for task_id in [&unmarked, &cli] {
        unmarked_driver.run_start(task_id, None).unwrap();
    }
    let disabled = unmarked_provider.invocations.lock().unwrap();
    assert_eq!(disabled.len(), 2);
    assert!(disabled.iter().all(|call| !call.commit_origin_enabled));
    drop(disabled);

    // A separate host with marking off explicitly drives the original task and resumes it.
    desktop.set_commit_source_marker_enabled(false).unwrap();
    let run = driver.run_start(&marked, None).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    driver
        .run_continue(&marked, &run.id, None, Some("Continue".into()))
        .unwrap();
    let calls = provider.invocations.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].session_mode, SessionMode::New);
    assert_eq!(calls[1].session_mode, SessionMode::Continue);
    assert!(calls.iter().all(|call| call.commit_origin_enabled));
    drop(calls);

    // A corrupt preference cannot be treated as OFF. The CLI task-creation path does
    // not need this preference at all and still emits an unmarked task.
    std::fs::write(desktop.paths.user_settings_file(), b"not-json").unwrap();
    assert!(desktop.prepare_conversation_task(&command).is_err());
    let unaffected = create(&driver);
    assert!(
        !driver
            .task_show(&unaffected)
            .unwrap()
            .commit_source_marker_enabled
    );
}

#[test]
fn run_continue_ignores_cancelled_session_snapshot() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue-after-cancel";
    let provider = InterruptedThenContinueProvider::default();
    let app = app_with_provider(repo_root, Box::new(provider.clone()));
    write_dev_only_workflow(&app, task_id);

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));

    let attempt_dir = app
        .paths
        .attempt_dir(task_id, "run-001", "round-001", "dev", "attempt-001");
    gold_band::storage::write_json(
        &attempt_dir.join("acp.session.json"),
        &serde_json::json!({
            "sessionId": "attempt-001",
            "status": "cancelled",
            "stopReason": "cancelled",
        }),
    )
    .unwrap();

    let continued = app
        .run_continue(task_id, "run-001", None, Some("resume".to_string()))
        .unwrap();

    assert_eq!(continued.status, RunStatus::Completed);
    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[1].session_mode, SessionMode::Continue);
    assert_eq!(
        invocations[1]
            .continue_ref
            .as_ref()
            .and_then(|value| value.get("sessionId").or_else(|| value.get("acpSessionId")))
            .and_then(|value| value.as_str()),
        Some("session-123"),
    );
}

#[test]
fn run_continue_ignores_stale_provider_pid_metadata() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue-stale-pid";
    let provider = InterruptedThenContinueProvider::default();
    let app = app_with_provider(repo_root, Box::new(provider.clone()));
    write_dev_only_workflow(&app, task_id);

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));

    let pid_path =
        app.paths
            .provider_pid_file(task_id, "run-001", "round-001", "dev", "attempt-001");
    std::fs::write(pid_path.as_std_path(), "12345").unwrap();

    let continued = app
        .run_continue(task_id, "run-001", None, Some("resume".to_string()))
        .unwrap();

    assert_eq!(continued.status, RunStatus::Completed);
    assert_eq!(provider.invocations.lock().unwrap().len(), 2);
}

#[test]
fn run_continue_after_process_interrupted_user_input_uses_user_message_render_mode() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue-user-message";
    let provider = InterruptedThenContinueProvider::default();
    let app = app_with_provider(repo_root, Box::new(provider.clone()));
    write_dev_only_workflow(&app, task_id);
    let inputs_dir = app.paths.task_dir(task_id).join("authoring").join("inputs");
    std::fs::create_dir_all(inputs_dir.as_std_path()).unwrap();
    let input_path = inputs_dir.join("测试需求.txt");
    std::fs::write(input_path.as_std_path(), "attached task input").unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));

    let accepted = app
        .run_continue_background(
            task_id,
            "run-001",
            Some("resume-user-001".to_string()),
            Some("请继续检查这个会话".to_string()),
        )
        .unwrap();

    assert_eq!(accepted.status, RunStatus::Running);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let continued = loop {
        let current = app.run_status(task_id, "run-001").unwrap();
        if current.status != RunStatus::Running {
            break current;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "runtime continue did not reach a terminal state"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(continued.status, RunStatus::Completed);
    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[1].session_mode, SessionMode::Continue);
    assert_eq!(
        invocations[1].user_prompt_render_mode,
        UserPromptRenderMode::UserMessage
    );
    let resume_prompt = invocations[1].resume_prompt.as_deref().unwrap();
    assert!(resume_prompt.starts_with("请继续检查这个会话"));
    assert!(resume_prompt.contains("show=\"false\""));
    assert!(resume_prompt.contains("请先完整执行本消息中的用户指令，然后继续完成你之前的任务"));
    assert!(resume_prompt.contains("本 turn 不适用此前的 artifact 输出约束"));
    assert!(resume_prompt.contains("完成后再由 Runtime 在后续独立 turn 中完成结果归一化"));
    assert!(!resume_prompt.contains("按当前输出契约输出 artifact"));
    assert!(!resume_prompt.contains("当前输出契约（如有）重新生效"));
    assert_eq!(
        invocations[1]
            .prompt_display
            .as_ref()
            .map(|input| input.display_text.as_str()),
        Some("请继续检查这个会话")
    );
    assert_eq!(
        invocations[1].resume_prompt_id.as_deref(),
        Some("resume-user-001")
    );
    assert_eq!(
        invocations[1].runtime_control_intent,
        RuntimeControlIntent::Resume
    );
}

#[test]
fn run_start_background_allocates_from_max_run_id_under_concurrency() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-concurrent-rerun";

    let provider = BlockingSuccessProvider::new(2);
    let app = Arc::new(app_with_provider(
        repo_root.clone(),
        Box::new(provider.clone()),
    ));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let dev_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Implement feature",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "dev-only",
          "entry": "dev",
          "control": {{
            "max_attempts": 1,
            "max_rounds": 1
          }},
          "nodes": [
            {{
              "id": "dev",
              "type": "worker",
              "provider": "claude-acp",
              "profile": "{}",
              "goal": "Create an implementation result",
              "output": {{ "kind": "json", "artifact": "implementation-result" }}
            }}
          ],
          "edges": [
            {{"from":"dev","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-concurrent-rerun"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(app.paths.run_dir(task_id, "run-001").as_std_path()).unwrap();
    std::fs::create_dir_all(app.paths.run_dir(task_id, "run-002").as_std_path()).unwrap();
    std::fs::create_dir_all(app.paths.run_dir(task_id, "run-005").as_std_path()).unwrap();

    let start = Arc::new(Barrier::new(3));
    let handles = (0..2)
        .map(|_| {
            let app = app.clone();
            let start = start.clone();
            let task_id = task_id.to_string();
            std::thread::spawn(move || {
                start.wait();
                app.run_start_background(&task_id, None).unwrap().id
            })
        })
        .collect::<Vec<_>>();
    start.wait();
    let mut run_ids = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Vec<_>>();

    run_ids.sort();

    assert_eq!(run_ids, vec!["run-006".to_string(), "run-007".to_string()]);
    assert!(app.paths.run_file(task_id, "run-006").exists());
    assert!(app.paths.run_file(task_id, "run-007").exists());

    for _ in 0..100 {
        if provider.invocations.lock().unwrap().len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(provider.invocations.lock().unwrap().len(), 2);
}

#[test]
fn run_continue_sends_localized_resume_prompt_to_existing_session() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue";

    let provider = InterruptThenSuccessProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));
    app.paths.provision_project_manifest().unwrap();
    gold_band::storage::write_json(
        &app.paths.user_settings_file(),
        &gold_band::config::SettingsConfig {
            context_servers: Some(vec![gold_band::memory::mcp::managed_server_config(
                "gold-band.exe".into(),
            )]),
            ..gold_band::config::SettingsConfig::default()
        },
    )
    .unwrap();

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Check feature",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "continue-flow",
          "entry": "accept",
          "control": {{ "max_attempts": 1 }},
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-continue"}"#,
    )
    .unwrap();

    let paused = app.run_start(task_id, None).unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    assert!(is_run_continuable(&paused));

    gold_band::storage::write_json(
        &app.paths
            .worker_ref_file(task_id, "run-001", "round-001", "accept", "attempt-001"),
        &WorkerRefState {
            version: gold_band::domain::VERSION.to_string(),
            provider: "claude-acp".to_string(),
            mode: SessionMode::Continue,
            supports_open_session: true,
            supports_continue_session: true,
            continue_ref: Some(serde_json::json!({"acpSessionId":"session-123"})),
            open_command: None,
        },
    )
    .unwrap();

    let prepared_prompt = app
        .prepare_acp_prompt_for_attempt(
            task_id,
            "run-001",
            "round-001",
            "accept",
            "attempt-001",
            "手动追问".to_string(),
            Some("manual-prompt-001".to_string()),
            Some(serde_json::json!({"acpSessionId":"session-123"})),
        )
        .unwrap();
    assert_eq!(prepared_prompt.adapter_workspace_dir, app.paths.repo_root);
    assert_eq!(prepared_prompt.session_workspace_dir, app.paths.repo_root);
    assert_eq!(prepared_prompt.mcp_servers.len(), 1);
    assert_eq!(
        prepared_prompt.mcp_servers[0]["args"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let manual_prompt = prepared_prompt.prompt;
    assert!(manual_prompt.system_prompt.contains("Run: run-001"));
    assert!(manual_prompt.system_prompt.contains("用户主动打断当前工作"));
    assert!(manual_prompt.system_prompt.contains("## 共享记忆"));
    assert!(manual_prompt.system_prompt.contains("memory_read"));
    assert!(!manual_prompt.user_prompt.contains("<memory-data>"));
    assert!(
        !manual_prompt
            .user_prompt
            .contains("Gold Band current memory")
    );
    assert!(
        !manual_prompt
            .system_prompt
            .contains("你必须在最后一步按照以下格式输出你的结果")
    );
    assert!(manual_prompt.user_prompt.ends_with("手动追问"));
    assert!(
        !manual_prompt
            .user_prompt
            .contains("Gold Band runtime context")
    );
    assert_eq!(
        manual_prompt.prompt_id.as_deref(),
        Some("manual-prompt-001")
    );

    let completed = app
        .run_continue(
            task_id,
            "run-001",
            Some("prompt-continue-001".to_string()),
            None,
        )
        .unwrap();
    assert_eq!(completed.outcome, Some(RunOutcome::Success));

    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[1].session_mode, SessionMode::Continue);
    assert_eq!(
        invocations[1].user_prompt_render_mode,
        UserPromptRenderMode::RuntimeResume
    );
    assert_eq!(
        invocations[1].resume_prompt.as_deref(),
        Some(gold_band::prompts::RUNTIME_CONTROL_RESUME_ZH_CN.trim())
    );
    assert_eq!(
        invocations[1].resume_prompt_id.as_deref(),
        Some("prompt-continue-001")
    );
    assert_eq!(
        invocations[1]
            .continue_ref
            .as_ref()
            .and_then(|value| value.get("acpSessionId"))
            .and_then(|value| value.as_str()),
        Some("session-123"),
    );
}

#[test]
fn run_continue_model_override_uses_current_acp_session_model() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue-model";

    let provider = InterruptThenSuccessProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Check feature",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "continue-model-flow",
          "entry": "accept",
          "control": {{ "max_attempts": 1 }},
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","model":"deepseek","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-continue-model"}"#,
    )
    .unwrap();

    let paused = app.run_start(task_id, None).unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    assert!(is_run_continuable(&paused));

    gold_band::storage::write_json(
        &app.paths
            .worker_ref_file(task_id, "run-001", "round-001", "accept", "attempt-001"),
        &WorkerRefState {
            version: gold_band::domain::VERSION.to_string(),
            provider: "claude-acp".to_string(),
            mode: SessionMode::Continue,
            supports_open_session: true,
            supports_continue_session: true,
            continue_ref: Some(serde_json::json!({"acpSessionId":"session-123"})),
            open_command: None,
        },
    )
    .unwrap();

    let completed = app
        .run_continue_with_model_override(
            task_id,
            "run-001",
            Some("prompt-continue-model-001".to_string()),
            Some("继续使用新模型".to_string()),
            Some("gpt-5.4".to_string()),
        )
        .unwrap();
    assert_eq!(completed.outcome, Some(RunOutcome::Success));

    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[0].model.as_deref(), Some("deepseek"));
    assert_eq!(invocations[1].session_mode, SessionMode::Continue);
    assert_eq!(invocations[1].model.as_deref(), Some("gpt-5.4"));
    assert_eq!(
        invocations[1]
            .continue_ref
            .as_ref()
            .and_then(|value| value.get("acpSessionId"))
            .and_then(|value| value.as_str()),
        Some("session-123"),
    );
}

#[test]
fn run_continue_permission_override_uses_explicit_gold_band_override() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue-permission";

    let provider = InterruptThenSuccessProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Check feature",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "continue-permission-flow",
          "entry": "accept",
          "control": {{ "max_attempts": 1 }},
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","permission_mode":"ask","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-continue-permission"}"#,
    )
    .unwrap();

    let paused = app.run_start(task_id, None).unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    assert!(is_run_continuable(&paused));

    gold_band::storage::write_json(
        &app.paths
            .worker_ref_file(task_id, "run-001", "round-001", "accept", "attempt-001"),
        &WorkerRefState {
            version: gold_band::domain::VERSION.to_string(),
            provider: "claude-acp".to_string(),
            mode: SessionMode::Continue,
            supports_open_session: true,
            supports_continue_session: true,
            continue_ref: Some(serde_json::json!({"acpSessionId":"session-123"})),
            open_command: None,
        },
    )
    .unwrap();

    let completed = app
        .run_continue_with_config_overrides(
            task_id,
            "run-001",
            Some("prompt-continue-permission-001".to_string()),
            Some("继续使用新权限".to_string()),
            None,
            Some("bypassPermissions".to_string()),
        )
        .unwrap();
    assert_eq!(completed.outcome, Some(RunOutcome::Success));

    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[0].permission_mode.as_deref(), Some("ask"));
    assert_eq!(invocations[1].session_mode, SessionMode::Continue);
    assert_eq!(
        invocations[1].permission_mode.as_deref(),
        Some("bypassPermissions")
    );
    assert_eq!(
        invocations[1]
            .continue_ref
            .as_ref()
            .and_then(|value| value.get("acpSessionId"))
            .and_then(|value| value.as_str()),
        Some("session-123"),
    );
}

#[test]
fn transition_continue_uses_latest_target_attempt_ref() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-continue-lineage";

    let provider = MultiAttemptContinueProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let dev_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Exercise continue lineage",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "continue-lineage-flow",
          "entry": "dev",
          "control": {{ "max_attempts": 3 }},
          "nodes": [
            {{"id":"dev","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"dev-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}},
            {{"id":"review","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"review-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"dev","to":"review","on":"success"}},
            {{"from":"review","to":"dev","on":"failure","session":"continue"}},
            {{"from":"review","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile, dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-continue-lineage"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Success));

    let invocations = provider.invocations.lock().unwrap();
    let review_attempts = invocations
        .iter()
        .filter(|invocation| invocation.runtime_context.node_id == "review")
        .map(|invocation| invocation.runtime_context.attempt_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        review_attempts,
        ["attempt-001", "attempt-002", "attempt-003"]
    );
    let dev_invocations = invocations
        .iter()
        .filter(|invocation| invocation.runtime_context.node_id == "dev")
        .collect::<Vec<_>>();
    assert_eq!(dev_invocations.len(), 3);
    assert_eq!(dev_invocations[1].session_mode, SessionMode::Continue);
    assert_eq!(
        dev_invocations[1].user_prompt_render_mode,
        UserPromptRenderMode::WorkflowResume
    );
    assert_eq!(
        dev_invocations[1].runtime_control_intent,
        RuntimeControlIntent::Unchanged
    );
    assert!(
        !dev_invocations[1]
            .resume_prompt
            .as_deref()
            .unwrap_or_default()
            .contains(gold_band::prompts::RUNTIME_CONTROL_RESUME_ZH_CN)
    );
    assert_eq!(
        dev_invocations[1]
            .continue_ref
            .as_ref()
            .and_then(|value| value.get("sessionId"))
            .and_then(|value| value.as_str()),
        Some("dev-attempt-001"),
    );
    assert_eq!(dev_invocations[2].session_mode, SessionMode::Continue);
    assert_eq!(
        dev_invocations[2].user_prompt_render_mode,
        UserPromptRenderMode::WorkflowResume
    );
    assert_eq!(
        dev_invocations[2].runtime_control_intent,
        RuntimeControlIntent::Unchanged
    );
    assert_eq!(
        dev_invocations[2]
            .continue_ref
            .as_ref()
            .and_then(|value| value.get("sessionId"))
            .and_then(|value| value.as_str()),
        Some("dev-attempt-002"),
    );
}

#[test]
fn max_attempts_allows_one_repair_loop_then_forward_success() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-max-attempts-success";

    let provider = OneRepairProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let dev_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Exercise one repair loop",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "attempt-limit-success-flow",
          "entry": "dev",
          "control": {{ "max_attempts": 1 }},
          "nodes": [
            {{"id":"dev","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"dev-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}},
            {{"id":"review","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"review-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"dev","to":"review","on":"success"}},
            {{"from":"review","to":"dev","on":"failure","session":"continue"}},
            {{"from":"review","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile, dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-max-attempts-success"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Success));

    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 4);
    assert_eq!(invocations[0].runtime_context.node_id, "dev");
    assert_eq!(invocations[1].runtime_context.node_id, "review");
    assert_eq!(invocations[2].runtime_context.node_id, "dev");
    assert_eq!(invocations[3].runtime_context.node_id, "review");
}

#[test]
fn max_attempts_fails_when_repair_budget_is_exceeded() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-max-attempts";

    let provider = MultiAttemptContinueProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let dev_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Exercise attempt limit",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "attempt-limit-flow",
          "entry": "dev",
          "control": {{ "max_attempts": 1 }},
          "nodes": [
            {{"id":"dev","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"dev-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}},
            {{"id":"review","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"review-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"dev","to":"review","on":"success"}},
            {{"from":"review","to":"dev","on":"failure","session":"continue"}},
            {{"from":"review","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile, dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-max-attempts"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Failure));

    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 4);
    assert_eq!(invocations[0].runtime_context.node_id, "dev");
    assert_eq!(invocations[1].runtime_context.node_id, "review");
    assert_eq!(invocations[2].runtime_context.node_id, "dev");
    assert_eq!(invocations[3].runtime_context.node_id, "review");
}

#[test]
fn max_rounds_fails_workflow_when_new_round_limit_is_exceeded() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-max-rounds";

    let provider = AlwaysFailAcceptanceProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Exercise round limit",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "round-limit-flow",
          "entry": "accept",
          "control": {{ "max_rounds": 1 }},
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$new-round","on":"failure","new_round_entry":"$entry"}},
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-max-rounds"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Failure));
    assert_eq!(run.new_rounds_opened, 1);
    assert_eq!(provider.invocations.lock().unwrap().len(), 2);
}

#[test]
fn failure_end_persists_the_actual_last_executed_node() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-failure-end";
    let app = app_with_provider(repo_root, Box::new(AlwaysFailAcceptanceProvider::default()));
    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Exercise failure end",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "failure-end-flow",
          "entry": "accept",
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$end","on":"failure"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-failure-end"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();

    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Failure));
    assert_eq!(
        run.last_executed_node
            .as_ref()
            .map(|snapshot| snapshot.node_id.as_str()),
        Some("accept")
    );
    let durable: RunState =
        gold_band::storage::read_json(&app.paths.run_file(task_id, &run.id)).unwrap();
    assert_eq!(
        durable
            .last_executed_node
            .as_ref()
            .map(|snapshot| snapshot.node_id.as_str()),
        Some("accept")
    );
}

#[test]
fn run_start_normalizes_legacy_new_round_entry_in_snapshot_only() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-legacy-new-round-entry";

    let provider = AlwaysFailAcceptanceProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let accept_profile = app
        .profiles()
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id;
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Exercise legacy new round entry",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "legacy-round-entry-flow",
          "entry": "accept",
          "control": {{ "max_rounds": 1 }},
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}}
          ],
          "edges": [
            {{"from":"accept","to":"$new-round","on":"failure"}},
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-legacy-new-round-entry"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Failure));
    assert_eq!(run.new_rounds_opened, 1);
    assert_eq!(provider.invocations.lock().unwrap().len(), 2);

    let authoring: TaskAuthoringWorkflow =
        gold_band::storage::read_json(&app.paths.workflow_file(task_id))
            .expect("authoring workflow should remain readable");
    let authoring_new_round = authoring
        .workflow
        .edges
        .iter()
        .find(|edge| edge.to == "$new-round")
        .unwrap();
    assert!(authoring_new_round.new_round_entry.is_none());

    let snapshot: WorkflowDsl =
        gold_band::storage::read_json(&app.paths.workflow_snapshot_file(task_id, &run.id))
            .expect("snapshot should be frozen");
    let snapshot_new_round = snapshot
        .edges
        .iter()
        .find(|edge| edge.to == "$new-round")
        .unwrap();
    assert_eq!(
        snapshot_new_round.new_round_entry.as_deref(),
        Some("$entry")
    );
}

#[test]
fn new_round_starts_from_configured_entry_node() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-new-round-entry";

    let provider = AlwaysFailAcceptanceProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let profiles = app.profiles().unwrap().profiles;
    let accept_profile = profiles
        .iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id
        .clone();
    let dev_profile = profiles
        .iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id
        .clone();
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Start the next round from development",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "round-entry-flow",
          "entry": "accept",
          "control": {{ "max_rounds": 1 }},
          "nodes": [
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}},
            {{"id":"dev","type":"worker","provider":"claude-acp","profile":"{}"}}
          ],
          "edges": [
            {{"from":"accept","to":"$new-round","on":"failure","new_round_entry":"dev"}},
            {{"from":"accept","to":"$end","on":"success"}},
            {{"from":"dev","to":"$end","on":"success"}}
          ]
        }}"#,
            accept_profile, dev_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-new-round-entry"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Success));
    assert_eq!(run.new_rounds_opened, 1);

    let invocations = provider.invocations.lock().unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[0].runtime_context.node_id, "accept");
    assert_eq!(invocations[1].runtime_context.round_id, "round-002");
    assert_eq!(invocations[1].runtime_context.node_id, "dev");
}

#[test]
fn new_round_predecessor_context_uses_stable_prefix_and_current_round() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let task_id = "task-new-round-scoped-context";

    let provider = NewRoundScopedContextProvider::default();
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    std::fs::create_dir_all(app.paths.task_dir(task_id).join("authoring").as_std_path()).unwrap();
    let profiles = app.profiles().unwrap().profiles;
    let plan_profile = profiles
        .iter()
        .find(|profile| profile.name == "方案")
        .unwrap()
        .id
        .clone();
    let dev_profile = profiles
        .iter()
        .find(|profile| profile.name == "开发")
        .unwrap()
        .id
        .clone();
    let accept_profile = profiles
        .iter()
        .find(|profile| profile.name == "验收")
        .unwrap()
        .id
        .clone();
    std::fs::write(
        app.paths.requirement_file(task_id).as_std_path(),
        "Scope predecessor context across rounds",
    )
    .unwrap();
    std::fs::write(
        app.paths.workflow_file(task_id).as_std_path(),
        format!(
            r#"{{
          "version": "0.1",
          "id": "round-scoped-context-flow",
          "entry": "plan",
          "control": {{ "max_rounds": 1 }},
          "nodes": [
            {{"id":"dev","type":"worker","provider":"claude-acp","profile":"{}"}},
            {{"id":"accept","type":"worker","provider":"claude-acp","profile":"{}","output":{{"kind":"json","artifact":"accept-result","schema":{{"result":"boolean","reason":"String"}}}},"success_condition":{{"expression":"$.result == true"}}}},
            {{"id":"plan","type":"worker","provider":"claude-acp","profile":"{}"}}
          ],
          "edges": [
            {{"from":"plan","to":"dev","on":"success"}},
            {{"from":"dev","to":"accept","on":"success"}},
            {{"from":"accept","to":"$new-round","on":"failure","new_round_entry":"dev"}},
            {{"from":"accept","to":"$end","on":"success"}}
          ]
        }}"#,
            dev_profile, accept_profile, plan_profile
        ),
    )
    .unwrap();
    std::fs::write(
        app.paths.task_file(task_id).as_std_path(),
        r#"{"version":"0.1","id":"task-new-round-scoped-context"}"#,
    )
    .unwrap();

    let run = app.run_start(task_id, None).unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Success));

    let invocations = provider.invocations.lock().unwrap();
    let order = invocations
        .iter()
        .map(|invocation| {
            format!(
                "{}/{}",
                invocation.runtime_context.round_id, invocation.runtime_context.node_id
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        vec![
            "round-001/plan",
            "round-001/dev",
            "round-001/accept",
            "round-002/dev",
            "round-002/accept"
        ]
    );

    let round2_dev = invocations
        .iter()
        .find(|invocation| {
            invocation.runtime_context.round_id == "round-002"
                && invocation.runtime_context.node_id == "dev"
        })
        .unwrap();
    let round2_dev_predecessors = round2_dev
        .predecessors
        .iter()
        .map(|predecessor| format!("{}/{}", predecessor.round_id, predecessor.node_id))
        .collect::<Vec<_>>();
    assert_eq!(round2_dev_predecessors, vec!["round-001/plan"]);
    assert_eq!(
        round2_dev.predecessors[0].attachments[0].name,
        "tech-plan.md"
    );
    let round2_dev_trigger = round2_dev.new_round_trigger.as_ref().unwrap();
    assert_eq!(round2_dev_trigger.round_id, "round-001");
    assert_eq!(round2_dev_trigger.node_id, "accept");
    assert_eq!(round2_dev_trigger.outcome.as_deref(), Some("failure"));
    assert_eq!(
        round2_dev_trigger
            .output_artifact
            .as_ref()
            .map(|artifact| artifact.name.as_str()),
        Some("accept-result")
    );
    assert_eq!(round2_dev_trigger.attachments[0].name, "accept-report.md");

    let round2_accept = invocations
        .iter()
        .find(|invocation| {
            invocation.runtime_context.round_id == "round-002"
                && invocation.runtime_context.node_id == "accept"
        })
        .unwrap();
    let round2_accept_predecessors = round2_accept
        .predecessors
        .iter()
        .map(|predecessor| format!("{}/{}", predecessor.round_id, predecessor.node_id))
        .collect::<Vec<_>>();
    assert_eq!(round2_accept_predecessors, vec!["round-002/dev"]);
    assert_eq!(
        round2_accept.predecessors[0].attachments[0].name,
        "dev-report.md"
    );
    assert!(round2_accept.new_round_trigger.is_none());
}

#[test]
fn error_blocked_run_is_not_continuable() {
    let run = RunState {
        connection_specs: Vec::new(),
        version: VERSION.to_string(),
        id: "run-001".to_string(),
        task_id: "task-001".to_string(),
        status: RunStatus::Paused,
        outcome: None,
        started_at: "2026-05-15T10:00:00Z".to_string(),
        updated_at: "2026-05-15T10:01:00Z".to_string(),
        workflow_snapshot: "workflow.snapshot.json".to_string(),
        current_round: Some("round-001".to_string()),
        current_node: Some("dev".to_string()),
        current_attempt: Some("attempt-001".to_string()),
        new_rounds_opened: 0,
        pause_reason: Some(PauseReason::ErrorBlocked),
        task_uuid: None,
        uuid: None,
        rerun: None,
        last_executed_node: None,
        worktree: None,
        execution: Default::default(),
    };

    assert!(!is_run_continuable(&run));
}

/// `test` 节点的前 `failures` 次执行判定失败（success_condition 不成立），
/// 之后的执行与其余节点恒成功。
#[derive(Clone, Default)]
struct FlakyStageProvider {
    invocations: Arc<Mutex<Vec<WorkerInvocation>>>,
    failures: u32,
}

impl ProviderAdapter for FlakyStageProvider {
    fn describe_provider(&self) -> ProviderInfo {
        MultiAttemptContinueProvider::default().describe_provider()
    }

    fn doctor(&self) -> DoctorResult {
        MultiAttemptContinueProvider::default().doctor()
    }

    fn run_worker(&self, req: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
        let node_id = req.runtime_context.node_id.clone();
        let attempt_id = req.runtime_context.attempt_id.clone();
        let session_mode = req.session_mode;
        let nth = {
            let mut invocations = self.invocations.lock().unwrap();
            let nth = invocations
                .iter()
                .filter(|invocation| invocation.runtime_context.node_id == node_id)
                .count() as u32
                + 1;
            invocations.push(req);
            nth
        };
        let success = node_id != "test" || nth > self.failures;

        Ok(ProviderRunResult {
            status: ProviderRunStatus::Success,
            exit_code: Some(0),
            result_payload: Some(ProviderResultPayload {
                output_artifact: Some(OutputArtifactPayload {
                    name: format!("{node_id}-result"),
                    content: format!(r#"{{"result":{success},"reason":"{node_id} {attempt_id}"}}"#),
                }),
            }),
            worker_ref_seed: Some(SessionRef {
                provider: "claude-acp".to_string(),
                mode: session_mode,
                supports_open_session: true,
                supports_continue_session: true,
                continue_ref: Some(
                    serde_json::json!({"sessionId": format!("{node_id}-{attempt_id}")}),
                ),
                open_command: Some(format!("claude -c {node_id}-{attempt_id}")),
            }),
            stream_path: None,
            runtime_error: None,
            runtime_control_output: None,
        })
    }

    fn open_session(&self, _worker_ref: &gold_band::domain::SessionRef) -> anyhow::Result<()> {
        Ok(())
    }

    fn build_continue_command(
        &self,
        worker_ref: &gold_band::domain::SessionRef,
    ) -> anyhow::Result<Option<String>> {
        Ok(worker_ref.open_command.clone())
    }
}

fn judged_stage(id: &str, role: StageRole, on_failure: OnFailure) -> ForgeStage {
    ForgeStage {
        dependencies: Vec::new(),
        id: Some(id.to_string()),
        role,
        goal: "<输入>上游产物\n<产出>结构化结论\n<边界>不做部署\n<验收>结论通过".into(),
        role_definition: None,
        profile_id: None,
        artifact: Some(format!("{id}-result")),
        output_kind: StageOutputKind::Json,
        schema_hint: Some(serde_json::json!({ "result": "boolean", "reason": "String" })),
        success_condition: Some("$.result == true".to_string()),
        on_failure,
        manual_check: false,
    }
}

/// dev → test；test 失败后的去向由调用方给出。
fn dev_then_test_spec(on_failure: OnFailure) -> ForgeSpec {
    ForgeSpec {
        revision: 0,
        spec_version: SPEC_VERSION.to_string(),
        name: Some("失败去向验证".to_string()),
        intent: "验证阶段失败后的重试与回跳".to_string(),
        source_skills: vec![],
        workflows: vec![ForgeWorkflow {
            id: String::new(),
            parallel_groups: vec![],
            name: "失败去向验证".to_string(),
            stages: vec![
                judged_stage("dev", StageRole::Dev, OnFailure::End),
                judged_stage("test", StageRole::Test, on_failure),
            ],
        }],
        open_questions: vec![],
    }
}

/// Spec 经公共入口编译落库，再按模板建任务并启动。用户在编辑器里选模板建任务后
/// 启动，走的就是这条链（未绑定的执行槽用配置里的首个 agent，与试运行入口一致）。
fn start_run_from_forge_spec(app: &App, spec: &ForgeSpec) -> (RunState, u32) {
    let saved = match app.forge_compile(spec, None, 1).unwrap() {
        ForgeCompileOutcome::Saved(saved) => saved,
        ForgeCompileOutcome::Repairable {
            errors,
            repair_prompt,
        } => {
            panic!("expected saved outcome, got repairable: {errors:?} / {repair_prompt}")
        }
    };
    let template = app
        .workflow_templates()
        .unwrap()
        .templates
        .into_iter()
        .find(|template| template.id == saved.template_ids[0])
        .expect("compiled template exists");
    let max_attempts = template.workflow.control.max_attempts.unwrap();

    let mut workflow = template.workflow.clone();
    let mut bindings = template.model_bindings.clone();
    migrate_authoring_workflow(&mut workflow, &mut bindings, None).unwrap();
    let default_agent = app
        .config
        .agents
        .keys()
        .next()
        .map(|id| id.as_str().to_string())
        .expect("managed agent");
    for node in &workflow.nodes {
        let NodeDsl::Worker(worker) = node else {
            continue;
        };
        let Some(slot) = worker.execution_slot_id.clone() else {
            continue;
        };
        if bindings
            .bindings
            .iter()
            .any(|binding| binding.execution_slot_id == slot)
        {
            continue;
        }
        bindings.bindings.push(WorkerModelBinding {
            execution_slot_id: slot,
            agent_id: default_agent.clone(),
            model_id: None,
            permission_mode_id: None,
            auto_accept: false,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
        });
    }

    let task = app
        .create_task_from_requirement_with_bindings(
            CreateTaskInput {
                title: Some("失败去向验证".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "Exercise failure routing".to_string(),
                workflow: workflow.clone(),
                workflow_template_id: Some(template.id.clone()),
                origin: None,
            },
            workflow,
            bindings,
        )
        .unwrap();
    (app.run_start(&task.task.id, None).unwrap(), max_attempts)
}

fn invocations_of(provider: &FlakyStageProvider) -> Vec<(String, String, SessionMode)> {
    provider
        .invocations
        .lock()
        .unwrap()
        .iter()
        .map(|invocation| {
            (
                invocation.runtime_context.node_id.clone(),
                invocation.runtime_context.attempt_id.clone(),
                invocation.session_mode,
            )
        })
        .collect()
}

#[test]
fn forge_retry_stage_reruns_in_a_fresh_session_until_it_passes() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let provider = FlakyStageProvider {
        failures: 2,
        ..Default::default()
    };
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    let (run, _max_attempts) =
        start_run_from_forge_spec(&app, &dev_then_test_spec(OnFailure::Retry));

    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Success));

    // 前两次失败各触发一次同节点重试；每次重试都是新的 attempt、新的会话，dev 不重跑。
    assert_eq!(
        invocations_of(&provider),
        [
            (
                "dev".to_string(),
                "attempt-001".to_string(),
                SessionMode::New
            ),
            (
                "test".to_string(),
                "attempt-001".to_string(),
                SessionMode::New
            ),
            (
                "test".to_string(),
                "attempt-002".to_string(),
                SessionMode::New
            ),
            (
                "test".to_string(),
                "attempt-003".to_string(),
                SessionMode::New
            ),
        ]
    );
}

#[test]
fn forge_retry_stage_fails_the_run_once_the_retry_budget_is_spent() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let provider = FlakyStageProvider {
        failures: u32::MAX,
        ..Default::default()
    };
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    let (run, max_attempts) =
        start_run_from_forge_spec(&app, &dev_then_test_spec(OnFailure::Retry));

    // 重试用尽即运行失败：首次执行之外最多再重试 max_attempts 次。
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Failure));
    let invocations = invocations_of(&provider);
    assert_eq!(
        invocations
            .iter()
            .filter(|(node, _, _)| node == "test")
            .count(),
        1 + max_attempts as usize
    );
    assert_eq!(
        invocations
            .iter()
            .filter(|(node, _, _)| node == "dev")
            .count(),
        1
    );
}

#[test]
fn forge_failure_jump_returns_to_the_target_stage_and_continues_its_session() {
    let temp = tempdir().unwrap();
    let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let provider = FlakyStageProvider {
        failures: 2,
        ..Default::default()
    };
    let app = app_with_provider(repo_root.clone(), Box::new(provider.clone()));

    let (run, _max_attempts) = start_run_from_forge_spec(
        &app,
        &dev_then_test_spec(OnFailure::Jump {
            stage: "dev".to_string(),
            continue_session: true,
        }),
    );

    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Success));

    // test 失败后跳回 dev：dev 沿用上一次的会话继续，修完再走一遍 test。
    let dev_sessions: Vec<SessionMode> = invocations_of(&provider)
        .iter()
        .filter(|(node, _, _)| node == "dev")
        .map(|(_, _, mode)| *mode)
        .collect();
    assert_eq!(
        dev_sessions,
        [
            SessionMode::New,
            SessionMode::Continue,
            SessionMode::Continue
        ]
    );
    assert_eq!(
        invocations_of(&provider)
            .iter()
            .filter(|(node, _, _)| node == "test")
            .count(),
        3
    );
}
