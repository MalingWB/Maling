mod connection_mcp;
mod connection_mcp_http;
mod conversation_run;
mod credentials;
mod execution_plan_service;
mod failed_node_rerun;
pub mod forge_service;
mod ids;
pub mod intervention;
mod known_hosts;
mod node_executor;
mod notification;
pub mod observability;
mod orchestrator;
mod profile_resolver;
pub(crate) mod profiles;
mod runtime_recovery;
pub mod runtime_resume;
mod server_connections;
mod ssh_sessions;
mod state_access;
mod state_factory;
mod terminal_history;
mod terminal_sessions;
mod transition_context;
pub mod upstream;
mod workflow_install;
mod workflow_share;

pub use self::conversation_run::{
    CONVERSATION_METADATA_VERSION, CONVERSATION_SOURCE_CLI, CONVERSATION_SOURCE_DESKTOP,
    ConversationAgentIdentity, ConversationMetadata, ConversationResidencyError,
    ConversationRunLaunch, ConversationWorkLocation, CreateConversationTaskCommand,
    CreatedConversationRun, PreparedConversationTask, conversation_auto_title,
};
pub use self::failed_node_rerun::{RunWriteAdmissionGuard, try_begin_attempt_maintenance};
pub use self::notification::{
    INITIAL_DIRECT_TURN_ID, InterventionNotification, InterventionType, NotificationDedup,
    direct_conversation_agent_label, make_completion_dedup_key, make_dedup_key,
    make_dedup_key_with_suffix, make_turn_dedup_key, reason_key,
};
pub use self::orchestrator::{AcceptedRun, PreparedRun, RetryCurrentNodeAccepted};
pub use self::runtime_recovery::{
    RuntimeCandidateRegistration, RuntimeRecoveryCoordinator, RuntimeRecoveryError,
};

use crate::acp::client as acp_client;
use crate::config::{
    AppearancePreference, ConversationAutoConfig, DesktopAvailableUpdate, DesktopLanguage,
    DesktopUpdateBadgeState, ManagedAgentConfig, ManagedAgentId, McpServerConfig,
    McpServerHealthResult, PersonalizationPreference, ProviderDiagnosticSnapshot, RuntimeConfig,
    RuntimeLogLevel, SettingsConfig, SkillMeta, SkillSource, StateConfig,
};
use crate::control::{ControlDecision, decide_runtime_step};
use crate::domain::{NodeOutcome, RunOutcome};
use crate::domain::{PauseReason, RunStatus, SessionMode, VERSION};
use crate::dsl::{
    AiDynamicAgentStrategy, END_NODE, EdgeDsl, EdgeOutcome, JsonConditionDsl, NEW_ROUND_NODE,
    NodeDsl, OutputContractDsl, OutputKind, ValidatedWorkflow, WorkerNode, WorkflowControl,
    WorkflowDsl, WorkflowValidationError, validate_authoring_workflow, validate_workflow,
    validate_workflow_snapshot, workflow_contains_ai_dynamic,
};
use crate::dynamic::dynamic_leaf_is_active;
use crate::dynamic_store::load_dynamic_graph;
use crate::mcp::McpManager;
use crate::prompts::{CICD_GOAL, LocalizedText};
use crate::provider::{
    AcpLiveTimelinePosition, ConversationPromptInput, DoctorResult, PromptBundle, PromptVisibility,
    ProviderAdapter, ProviderCapabilities, ProviderInfo, UserPromptRenderMode,
    prepare_prompt_bundle, provider_from_launch, supported_modes_from_capabilities,
};
use crate::runtime::{
    NodeState, RoundState, RunState, RuntimeAttemptLocator, RuntimeExecutionPhase, TaskState,
    WorkerRefState, validate_node_state, validate_round_state, validate_run_state,
    validate_task_state, validate_worker_ref_state, write_node_state,
};
use crate::storage::{
    GoldBandPaths, StoragePathConfig, load_settings_file, normalize_workspace_path, read_json,
    sqlite, write_json,
};
use crate::workflow_model_binding::{
    TaskAuthoringWorkflow, TaskAuthoringWorkflowCompat, WorkflowModelBindings,
    migrate_authoring_workflow, reconcile_authoring_workflow_for_save, validate_and_inject,
};
use anyhow::{Context, Result, anyhow, bail};
use camino::{Utf8Path, Utf8PathBuf};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};

use self::credentials::CredentialStore;
use self::ids::{generate_uuid, next_workflow_id, now_rfc3339_like, reserve_next_task_dir};
pub use self::orchestrator::ManualCheckSubmissionLease;
pub(crate) use self::orchestrator::{
    dynamic_attempt_id, dynamic_resume_target_is_active, fixed_run_continue_is_starting,
};
use self::orchestrator::{
    dynamic_state_lock_for,
    launch_prepared_run_background as orchestrator_launch_prepared_run_background,
    pause_dynamic_leaf_runtime_state, pause_dynamic_leaf_runtime_state_if_active_execution,
    prepare_auto_rerun as orchestrator_prepare_auto_rerun,
    prepare_auto_run as orchestrator_prepare_auto_run,
    prepare_auto_run_in_worktree_at as orchestrator_prepare_auto_run_in_worktree_at,
    prepare_dynamic_acp_prompt, prepare_run as orchestrator_prepare_run,
    prepare_run_in_worktree as orchestrator_prepare_run_in_worktree,
    prepare_run_in_worktree_at as orchestrator_prepare_run_in_worktree_at,
    prepare_run_with_authoring as orchestrator_prepare_run_with_authoring,
    reserve_manual_check_submission as orchestrator_reserve_manual_check_submission,
    retry_current_node as orchestrator_retry_current_node,
    run_continue as orchestrator_run_continue,
    run_continue_background as orchestrator_run_continue_background,
    run_continue_with_prompt_input as orchestrator_run_continue_with_prompt_input,
    run_recover_completed_background as orchestrator_run_recover_completed_background,
    run_start as orchestrator_run_start, run_start_background as orchestrator_run_start_background,
    submit_manual_check as orchestrator_submit_manual_check,
    submit_manual_check_background as orchestrator_submit_manual_check_background,
    validate_manual_check_submission as orchestrator_validate_manual_check_submission,
};

#[derive(Debug, Clone)]
pub struct ProviderDoctorProbe {
    pub doctor: DoctorResult,
    pub config_fingerprint: Option<String>,
    pub commands: crate::acp::commands::CommandObservation,
}
use self::profile_resolver::resolve_workflow_profiles;

struct OwnedTaskDirectory {
    path: Utf8PathBuf,
    armed: bool,
}

impl OwnedTaskDirectory {
    fn new(path: Utf8PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedTaskDirectory {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(self.path.as_std_path());
        }
    }
}
use self::profiles::{
    DefaultProfileIds, create_profile, delete_profile as delete_profile_file,
    ensure_default_user_profiles, import_profiles_from_files, import_profiles_from_folder,
    list_profiles, show_profile, update_profile,
};

const ATTEMPT_RUNTIME_STATE_LOCK_SHARDS: usize = 64;
static ATTEMPT_RUNTIME_STATE_LOCKS: OnceLock<Vec<Mutex<()>>> = OnceLock::new();

pub(crate) fn attempt_runtime_state_lock(
    app: &App,
    task_id: &str,
    run_id: &str,
    round_id: &str,
    node_id: &str,
    attempt_id: &str,
) -> &'static Mutex<()> {
    let key = format!(
        "{}/{task_id}/{run_id}/{round_id}/{node_id}/{attempt_id}",
        app.paths.runtime_root
    );
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let shard = hasher.finish() as usize % ATTEMPT_RUNTIME_STATE_LOCK_SHARDS;
    &ATTEMPT_RUNTIME_STATE_LOCKS.get_or_init(|| {
        (0..ATTEMPT_RUNTIME_STATE_LOCK_SHARDS)
            .map(|_| Mutex::new(()))
            .collect()
    })[shard]
}

/// `StateConfig` RMW 串行锁分片数（与 `ATTEMPT_RUNTIME_STATE_LOCKS` 同模式：进程级 `OnceLock` 分片，
/// 按规范化后的 `user_state_file()` 路径取同一把锁）。
const STATE_CONFIG_LOCK_SHARDS: usize = 32;
static STATE_CONFIG_LOCKS: OnceLock<Vec<Mutex<()>>> = OnceLock::new();
pub use self::connection_mcp::{
    AppConnectionMcpRuntime, CONNECTION_MCP_PROTOCOL_VERSION, CONNECTION_MCP_SERVER_NAME,
    CONNECTION_MCP_SERVER_VERSION, ConnectionMcpEndpoint, ConnectionMcpRuntime,
    ConnectionMcpRuntimeFactory, ConnectionOutputChunk, ConnectionToolError,
    connection_mcp_server_config, connection_tools_schema, handle_jsonrpc,
};
pub(crate) use self::connection_mcp_http::redact_connection_mcp_token;
pub use self::connection_mcp_http::{
    HttpRequest, HttpResponse, MCP_ENDPOINT_PATH, connection_mcp_url, parse_http_request, respond,
    respond_scoped, serve,
};
pub use self::known_hosts::{HostKeyTrust, KnownHostsError, KnownHostsStore};
pub use self::profiles::{
    ImportProfileFilesInput, ImportProfilesInput, ImportProfilesResult, MulticaInstallOutcome,
    MulticaRoleExchange, ProfileCommandError, ProfileEntry, ProfileInput, ProfileInventoryEntry,
    ProfileList, ProfileScope, multica_exchange_to_profile_input, profile_to_multica_exchange,
};
pub use self::server_connections::{
    ConnectionAuthMethod, ConnectionEnvironment, ConnectionSpec, RecentConnectionSummary,
    ServerConnection, ServerConnectionCommandError, ServerConnectionInput, ServerConnectionStore,
    ServerConnectionSummary,
};
pub use self::ssh_sessions::{SshAuth, SshOpenRequest, SshSessionCommandError};
pub use self::terminal_history::{BoundedTerminalHistory, MAX_TERMINAL_HISTORY_BYTES};
pub use self::terminal_sessions::{
    ConnectionRunLocator, MAX_TERMINAL_SESSIONS, TerminalEvent, TerminalEventSink,
    TerminalSessionCommandError, TerminalSessionKind, TerminalSessionManager,
    TerminalSessionStatus, TerminalSessionView,
};
pub use self::workflow_install::MulticaWorkflowInstall;
pub(crate) use self::workflow_install::workflow_bundle_existing_ids;
pub use self::workflow_share::MulticaWorkflowExchange;

fn tail_text(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let normalized = text.strip_suffix('\n').unwrap_or(text);
    let lines = normalized.lines().collect::<Vec<_>>();
    let start = lines.len().saturating_sub(limit);
    lines[start..].join("\n")
}

fn logical_artifact_name(name: &str) -> &str {
    name.strip_suffix(".json").unwrap_or(name)
}

pub(crate) fn task_inputs_dir(app: &App, task_id: &str) -> Utf8PathBuf {
    app.paths.task_dir(task_id).join("authoring").join("inputs")
}

pub(crate) fn existing_task_inputs_dir(app: &App, task_id: &str) -> Option<Utf8PathBuf> {
    let dir = task_inputs_dir(app, task_id);
    dir.exists().then_some(dir)
}

pub(crate) fn task_input_attachment_paths(app: &App, task_id: &str) -> Vec<String> {
    let inputs_dir = task_inputs_dir(app, task_id);
    if !inputs_dir.exists() {
        return Vec::new();
    }

    let mut paths = std::fs::read_dir(inputs_dir.as_std_path())
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_type().map(|ty| ty.is_file()).unwrap_or(false))
                .map(|entry| entry.path().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    paths.sort();
    paths
}

/// Loaded alongside [`task_input_attachment_paths`] for every new session that
/// renders the requirement.
pub(crate) fn task_prompt_input(app: &App, task_id: &str) -> crate::provider::TaskPromptInput {
    let path = app.paths.task_prompt_input_file(task_id);
    if !path.exists() {
        return Default::default();
    }
    read_json(&path).unwrap_or_else(|error| {
        tracing::warn!(task_id, %error, "failed to read task prompt input");
        Default::default()
    })
}

pub const DEFAULT_WORKFLOW_TEMPLATE_ID: &str = "default";
pub const DEFAULT_LIGHTWEIGHT_WORKFLOW_TEMPLATE_ID: &str = "default-lightweight";
pub const WB_CICD_WORKFLOW_TEMPLATE_ID: &str = "wb-development-cicd";
const DEFAULT_WORKFLOW_MAX_ATTEMPTS: u32 = 10;
const DEFAULT_WORKFLOW_MAX_ROUNDS: u32 = 3;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OptionalEntryStage {
    pub node_id: String,
    pub label_key: String,
    pub default_enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkflowTemplateCommandError {
    #[error("workflow-template.readonly-built-in")]
    ReadonlyBuiltIn,
    #[error("workflow-template.duplicate-name")]
    DuplicateName { name: String },
    #[error("workflow.optional-entry.invalid")]
    InvalidOptionalEntry { reason: &'static str },
}

impl WorkflowTemplateCommandError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ReadonlyBuiltIn => "workflow-template.readonly-built-in",
            Self::DuplicateName { .. } => "workflow-template.duplicate-name",
            Self::InvalidOptionalEntry { .. } => "workflow.optional-entry.invalid",
        }
    }

    pub fn params(&self) -> serde_json::Value {
        match self {
            Self::ReadonlyBuiltIn => serde_json::json!({}),
            Self::DuplicateName { name } => serde_json::json!({ "name": name }),
            Self::InvalidOptionalEntry { reason } => serde_json::json!({ "reason": reason }),
        }
    }
}

fn default_workflow_template(
    profiles: &DefaultProfileIds,
    language: DesktopLanguage,
) -> WorkflowTemplate {
    let now = now_rfc3339_like();
    WorkflowTemplate {
        id: DEFAULT_WORKFLOW_TEMPLATE_ID.to_string(),
        name: workflow_display_name("full", language).to_string(),
        is_built_in: true,
        source: None,
        optional_entry_stage: Some(OptionalEntryStage {
            node_id: "interview".to_string(),
            label_key: "conversation.home.includeInterview".to_string(),
            default_enabled: true,
        }),
        workflow: default_workflow_dsl(profiles, language),
        model_bindings: WorkflowModelBindings::default(),
        created_at: now.clone(),
        updated_at: now,
    }
}

fn default_lightweight_workflow_template(
    profiles: &DefaultProfileIds,
    language: DesktopLanguage,
) -> WorkflowTemplate {
    let now = now_rfc3339_like();
    WorkflowTemplate {
        id: DEFAULT_LIGHTWEIGHT_WORKFLOW_TEMPLATE_ID.to_string(),
        name: workflow_display_name("light", language).to_string(),
        is_built_in: true,
        source: None,
        optional_entry_stage: Some(OptionalEntryStage {
            node_id: "grill".to_string(),
            label_key: "conversation.home.includeGrill".to_string(),
            default_enabled: true,
        }),
        workflow: default_lightweight_workflow_dsl(profiles, language),
        model_bindings: WorkflowModelBindings::default(),
        created_at: now.clone(),
        updated_at: now,
    }
}

fn workflow_display_name(kind: &str, language: DesktopLanguage) -> &'static str {
    let text = match kind {
        "full" => LocalizedText::all(
            "默认完整工作流",
            "預設完整工作流程",
            "Default full workflow",
            "既定の完全ワークフロー",
            "기본 전체 워크플로",
            "Fluxo completo padrão",
            "Flujo completo predeterminado",
        ),
        "light" => LocalizedText::all(
            "默认轻量工作流",
            "預設輕量工作流程",
            "Default lightweight workflow",
            "既定の軽量ワークフロー",
            "기본 경량 워크플로",
            "Fluxo leve padrão",
            "Flujo ligero predeterminado",
        ),
        "cicd" => LocalizedText::all(
            "开发构建部署工作流",
            "開發建置部署工作流程",
            "Development, Build and Deployment",
            "開発・ビルド・デプロイのワークフロー",
            "개발 빌드 배포 워크플로",
            "Fluxo de desenvolvimento, build e implantação",
            "Flujo de desarrollo, compilación e implementación",
        ),
        _ => LocalizedText::zh_en("", ""),
    };
    text.resolve(language)
}

fn default_workflow_goal(language: DesktopLanguage, key: &str) -> &'static str {
    const GOALS: &[(&str, LocalizedText)] = &[
        (
            "plan",
            LocalizedText::all(
                "分析导入的需求并产出实施方案。",
                "分析匯入的需求並產出實施方案。",
                "Analyze the imported requirement and produce an implementation plan.",
                "取り込まれた要件を分析し、実装計画を作成します。",
                "가져온 요구사항을 분석하고 구현 계획을 만듭니다.",
                "Analise o requisito importado e produza um plano de implementação.",
                "Analice el requisito importado y produzca un plan de implementación.",
            ),
        ),
        (
            "dev",
            LocalizedText::all(
                "在当前工作区实现需求。",
                "在目前工作區實現需求。",
                "Implement the requirement in the workspace.",
                "現在のワークスペースで要件を実装します。",
                "현재 워크스페이스에서 요구사항을 구현합니다.",
                "Implemente o requisito no workspace.",
                "Implemente el requisito en el workspace.",
            ),
        ),
        (
            "review",
            LocalizedText::all(
                "审查实现质量并形成明确结论。",
                "審查實作品質並形成明確結論。",
                "Review the implementation and reach a clear conclusion.",
                "実装をレビューし、明確な結論を出します。",
                "구현을 검토하고 명확한 결론을 냅니다.",
                "Revise a implementação e chegue a uma conclusão clara.",
                "Revise la implementación y llegue a una conclusión clara.",
            ),
        ),
        (
            "test",
            LocalizedText::all(
                "执行验证并形成明确结论。",
                "執行驗證並形成明確結論。",
                "Run verification and reach a clear conclusion.",
                "検証を実行し、明確な結論を出します。",
                "검증을 실행하고 명확한 결론을 냅니다.",
                "Execute a verificação e chegue a uma conclusão clara.",
                "Ejecute la verificación y llegue a una conclusión clara.",
            ),
        ),
        (
            "accept",
            LocalizedText::all(
                "对照需求进行验收并形成明确结论。",
                "對照需求進行驗收並形成明確結論。",
                "Validate acceptance against the requirement and reach a clear conclusion.",
                "要件と照合して Acceptance を行い、明確な結論を出します。",
                "요구사항과 대조해 Acceptance를 수행하고 명확한 결론을 냅니다.",
                "Valide o Acceptance em relação ao requisito e chegue a uma conclusão clara.",
                "Valide el Acceptance frente al requisito y llegue a una conclusión clara.",
            ),
        ),
        (
            "cleanup",
            LocalizedText::all(
                "清理资源、整理交付说明并清理 Git 工作区。",
                "清理資源、整理交付說明並清理 Git 工作區。",
                "Clean up resources, finalize handoff notes, and clean up the Git workspace.",
                "リソースを解放し、引き継ぎメモを整え、Git ワークスペースをクリーンアップします。",
                "리소스를 정리하고, 인수인계 메모를 마무리하고, Git 워크스페이스를 정리합니다.",
                "Limpe os recursos, finalize as notas de handoff e limpe o workspace Git.",
                "Limpie los recursos, cierre las notas de handoff y limpie el workspace de Git.",
            ),
        ),
        (
            "grill",
            LocalizedText::all(
                "持续拷问需求直至达成共同理解，并产出 grill-consensus.md。",
                "持續詰問需求直至達成共同理解，並產出 grill-consensus.md。",
                "Challenge the requirement until shared understanding is reached and produce grill-consensus.md.",
                "共通理解に至るまで要件を問い続け、grill-consensus.md を作成します。",
                "공통 이해에 도달할 때까지 요구사항을 계속 질의하고 grill-consensus.md를 만듭니다.",
                "Questione o requisito até haver entendimento comum e produza grill-consensus.md.",
                "Cuestione el requisito hasta alcanzar un entendimiento común y produzca grill-consensus.md.",
            ),
        ),
        (
            "dev-test",
            LocalizedText::all(
                "在当前工作区完成需求实现、自动化测试和必要回归。",
                "在目前工作區完成需求實現、自動化測試和必要回歸。",
                "Implement the requirement and run automated verification in the current workspace.",
                "現在のワークスペースで要件の実装、自動テスト、必要な回帰を完了します。",
                "현재 워크스페이스에서 요구사항 구현, 자동화 테스트, 필요한 회귀를 완료합니다.",
                "Implemente o requisito e execute a verificação automatizada no workspace atual.",
                "Implemente el requisito y ejecute la verificación automatizada en el workspace actual.",
            ),
        ),
    ];
    GOALS
        .iter()
        .find(|(goal_key, _)| *goal_key == key)
        .map(|(_, text)| text.resolve(language))
        .unwrap_or_else(|| {
            LocalizedText::zh_en("执行此工作流节点。", "Execute this workflow node.")
                .resolve(language)
        })
}

fn wb_cicd_workflow_template(
    profiles: &DefaultProfileIds,
    language: DesktopLanguage,
) -> WorkflowTemplate {
    let mut template = default_lightweight_workflow_template(profiles, language);
    template.id = WB_CICD_WORKFLOW_TEMPLATE_ID.into();
    template.name = workflow_display_name("cicd", language).into();
    template.workflow.id = "task-workflow-cicd".into();
    let mut cicd = template
        .workflow
        .nodes
        .iter()
        .find(|node| matches!(node, NodeDsl::Worker(w) if w.id == "accept"))
        .unwrap()
        .clone();
    if let NodeDsl::Worker(worker) = &mut cicd {
        worker.id = "cicd".into();
        worker.profile = Some("pf-builtin-cicd".into());
        worker.goal = Some(CICD_GOAL.resolve(language).trim().into());
        worker.output = None;
        worker.success_condition = None;
        worker.manual_check = Some(true);
    }
    for edge in &mut template.workflow.edges {
        if edge.from == "accept" && edge.to == END_NODE {
            edge.to = "cicd".into();
        }
    }
    template.workflow.nodes.push(cicd);
    template.workflow.edges.push(EdgeDsl {
        from: "cicd".into(),
        to: END_NODE.into(),
        on: EdgeOutcome::Success,
        session: None,
        new_round_entry: None,
    });
    template
}

fn default_workflow_dsl(profiles: &DefaultProfileIds, language: DesktopLanguage) -> WorkflowDsl {
    fn worker(
        profiles: &DefaultProfileIds,
        id: &str,
        role_key: &str,
        goal: &str,
        validation: bool,
        manual_check: bool,
    ) -> NodeDsl {
        let artifact = validation.then(|| format!("{id}-result"));
        NodeDsl::Worker(WorkerNode {
            dependencies: Vec::new(),
            id: id.to_string(),
            execution_slot_id: None,
            provider: None,
            model: None,
            profile: Some(
                profiles
                    .get(role_key)
                    .expect("default role id exists")
                    .to_string(),
            ),
            goal: Some(goal.to_string()),
            output: artifact.clone().map(|artifact| OutputContractDsl {
                kind: OutputKind::Json,
                artifact,
                schema: Some(serde_json::json!({
                    "reason": "String",
                    "result": "boolean",
                })),
            }),
            success_condition: validation.then(|| JsonConditionDsl::Expression {
                expression: "$.result == true".to_string(),
            }),
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            manual_check: manual_check.then_some(true),
            prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
        })
    }

    WorkflowDsl {
        version: "0.1".to_string(),
        id: "task-workflow".to_string(),
        entry: "interview".to_string(),
        control: WorkflowControl {
            max_attempts: Some(DEFAULT_WORKFLOW_MAX_ATTEMPTS),
            max_rounds: Some(DEFAULT_WORKFLOW_MAX_ROUNDS),
        },
        nodes: vec![
            worker(
                profiles,
                "interview",
                "interview",
                "Conduct a deep interview to clarify the requirement and produce a clear specification.",
                false,
                true,
            ),
            worker(
                profiles,
                "plan",
                "plan",
                default_workflow_goal(language, "plan"),
                false,
                true,
            ),
            worker(
                profiles,
                "dev",
                "dev",
                default_workflow_goal(language, "dev"),
                false,
                false,
            ),
            worker(
                profiles,
                "review",
                "review",
                default_workflow_goal(language, "review"),
                true,
                false,
            ),
            worker(
                profiles,
                "test",
                "test",
                default_workflow_goal(language, "test"),
                true,
                false,
            ),
            worker(
                profiles,
                "accept",
                "accept",
                default_workflow_goal(language, "accept"),
                true,
                false,
            ),
            worker(
                profiles,
                "cleanup",
                "cleanup",
                default_workflow_goal(language, "cleanup"),
                false,
                false,
            ),
        ],
        edges: vec![
            EdgeDsl {
                from: "interview".to_string(),
                to: "plan".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "plan".to_string(),
                to: "dev".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "dev".to_string(),
                to: "review".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "review".to_string(),
                to: "test".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "review".to_string(),
                to: "dev".to_string(),
                on: EdgeOutcome::Failure,
                session: Some(SessionMode::Continue),
                new_round_entry: None,
            },
            EdgeDsl {
                from: "test".to_string(),
                to: "accept".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "test".to_string(),
                to: "dev".to_string(),
                on: EdgeOutcome::Failure,
                session: Some(SessionMode::Continue),
                new_round_entry: None,
            },
            EdgeDsl {
                from: "accept".to_string(),
                to: "cleanup".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "cleanup".to_string(),
                to: END_NODE.to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "accept".to_string(),
                to: NEW_ROUND_NODE.to_string(),
                on: EdgeOutcome::Failure,
                session: None,
                new_round_entry: Some("dev".to_string()),
            },
        ],
    }
}

fn default_lightweight_workflow_dsl(
    profiles: &DefaultProfileIds,
    language: DesktopLanguage,
) -> WorkflowDsl {
    fn worker(
        profiles: &DefaultProfileIds,
        id: &str,
        role_key: &str,
        goal: &str,
        validation: bool,
        manual_check: bool,
    ) -> NodeDsl {
        let artifact = validation.then(|| format!("{id}-result"));
        NodeDsl::Worker(WorkerNode {
            dependencies: Vec::new(),
            id: id.to_string(),
            execution_slot_id: None,
            provider: None,
            model: None,
            profile: Some(
                profiles
                    .get(role_key)
                    .expect("default role id exists")
                    .to_string(),
            ),
            goal: Some(goal.to_string()),
            output: artifact.clone().map(|artifact| OutputContractDsl {
                kind: OutputKind::Json,
                artifact,
                schema: Some(serde_json::json!({
                    "reason": "String",
                    "result": "boolean",
                })),
            }),
            success_condition: validation.then(|| JsonConditionDsl::Expression {
                expression: "$.result == true".to_string(),
            }),
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            manual_check: manual_check.then_some(true),
            prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
        })
    }

    WorkflowDsl {
        version: "0.1".to_string(),
        id: "task-workflow-lightweight".to_string(),
        entry: "grill".to_string(),
        control: WorkflowControl {
            max_attempts: Some(DEFAULT_WORKFLOW_MAX_ATTEMPTS),
            max_rounds: Some(DEFAULT_WORKFLOW_MAX_ROUNDS),
        },
        nodes: vec![
            worker(
                profiles,
                "grill",
                "grill",
                default_workflow_goal(language, "grill"),
                false,
                true,
            ),
            worker(
                profiles,
                "dev-test",
                "dev-test",
                default_workflow_goal(language, "dev-test"),
                false,
                false,
            ),
            worker(
                profiles,
                "accept",
                "accept",
                default_workflow_goal(language, "accept"),
                true,
                false,
            ),
        ],
        edges: vec![
            EdgeDsl {
                from: "grill".to_string(),
                to: "dev-test".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "dev-test".to_string(),
                to: "accept".to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "accept".to_string(),
                to: END_NODE.to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            },
            EdgeDsl {
                from: "accept".to_string(),
                to: NEW_ROUND_NODE.to_string(),
                on: EdgeOutcome::Failure,
                session: None,
                new_round_entry: Some("dev-test".to_string()),
            },
        ],
    }
}

fn next_workflow_template_id() -> String {
    format!("template-{}", ids::generate_uuid())
}

fn upsert_built_in_workflow_template(
    templates: &mut Vec<WorkflowTemplate>,
    built_in: WorkflowTemplate,
    index: usize,
) -> Result<()> {
    if let Some(current_index) = templates
        .iter()
        .position(|template| template.id == built_in.id)
    {
        let mut next = built_in;
        next.created_at = templates[current_index].created_at.clone();
        let persisted = TaskAuthoringWorkflow {
            workflow: templates[current_index].workflow.clone(),
            model_bindings: templates[current_index].model_bindings.clone(),
        };
        next.model_bindings = persisted.model_bindings.clone();
        reconcile_authoring_workflow_for_save(
            &mut next.workflow,
            &mut next.model_bindings,
            Some(&persisted),
            Some(&next.id),
        )?;
        if serde_json::to_value(&next.workflow)? == serde_json::to_value(&persisted.workflow)?
            && next.model_bindings == persisted.model_bindings
        {
            next.updated_at = templates[current_index].updated_at.clone();
        }
        templates[current_index] = next;
        if current_index != index {
            let template = templates.remove(current_index);
            templates.insert(index.min(templates.len()), template);
        }
    } else {
        let mut built_in = built_in;
        reconcile_authoring_workflow_for_save(
            &mut built_in.workflow,
            &mut built_in.model_bindings,
            None,
            Some(&built_in.id),
        )?;
        templates.insert(index.min(templates.len()), built_in);
    }
    Ok(())
}

pub fn apply_optional_entry_preference(
    template: &WorkflowTemplate,
    include_optional_entry: Option<bool>,
    workflow: &mut WorkflowDsl,
) -> Result<Option<bool>> {
    let Some(stage) = template.optional_entry_stage.as_ref() else {
        return Ok(None);
    };
    if !template.is_built_in {
        return Err(WorkflowTemplateCommandError::InvalidOptionalEntry {
            reason: "requires-built-in-template",
        }
        .into());
    }
    if workflow.entry != stage.node_id {
        return Err(WorkflowTemplateCommandError::InvalidOptionalEntry {
            reason: "must-be-workflow-entry",
        }
        .into());
    }
    if !workflow.nodes.iter().any(|node| node.id() == stage.node_id) {
        return Err(WorkflowTemplateCommandError::InvalidOptionalEntry {
            reason: "entry-node-missing",
        }
        .into());
    }
    let mut successors = workflow
        .edges
        .iter()
        .filter(|edge| edge.from == stage.node_id && edge.on == EdgeOutcome::Success)
        .map(|edge| edge.to.as_str());
    let next_entry =
        successors
            .next()
            .ok_or(WorkflowTemplateCommandError::InvalidOptionalEntry {
                reason: "missing-success-successor",
            })?;
    if successors.next().is_some() {
        return Err(WorkflowTemplateCommandError::InvalidOptionalEntry {
            reason: "multiple-success-successors",
        }
        .into());
    }
    if next_entry == END_NODE || next_entry == NEW_ROUND_NODE {
        return Err(WorkflowTemplateCommandError::InvalidOptionalEntry {
            reason: "successor-must-be-real-node",
        }
        .into());
    }
    if !workflow.nodes.iter().any(|node| node.id() == next_entry) {
        return Err(WorkflowTemplateCommandError::InvalidOptionalEntry {
            reason: "successor-node-missing",
        }
        .into());
    }

    let include = include_optional_entry.unwrap_or(stage.default_enabled);
    if !include {
        let next_entry = next_entry.to_string();
        workflow.nodes.retain(|node| node.id() != stage.node_id);
        workflow
            .edges
            .retain(|edge| edge.from != stage.node_id && edge.to != stage.node_id);
        workflow.entry = next_entry;
    }
    Ok(Some(include))
}

fn next_auto_template_id(store: &AutoTemplateStore) -> String {
    loop {
        let candidate = format!("auto-template-{}", generate_uuid());
        if !store
            .templates
            .iter()
            .any(|template| template.id == candidate)
        {
            return candidate;
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateTaskInput {
    pub title: Option<String>,
    pub description: Option<String>,
    pub requirement_file_name: Option<String>,
    pub requirement_content: String,
    pub workflow: WorkflowDsl,
    pub workflow_template_id: Option<String>,
    /// 任务来源（Forge 铸造/试运行）；普通创建路径不填。
    pub origin: Option<crate::runtime::TaskOrigin>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTemplateStore {
    #[serde(skip)]
    pub storage_revision: crate::storage::configuration::FileRevision,
    pub version: String,
    #[serde(alias = "last_used_template_id")]
    pub last_used_template_id: Option<String>,
    #[serde(alias = "last_created_workflow")]
    pub last_created_workflow: Option<WorkflowDsl>,
    pub templates: Vec<WorkflowTemplate>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTemplate {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub is_built_in: bool,
    /// 模板来源（铸造/导入/手动），供来源颜色 tag（方案 §6 C2）；旧数据缺省 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TemplateSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional_entry_stage: Option<OptionalEntryStage>,
    pub workflow: WorkflowDsl,
    #[serde(default)]
    pub model_bindings: WorkflowModelBindings,
    #[serde(alias = "created_at")]
    pub created_at: String,
    #[serde(alias = "updated_at")]
    pub updated_at: String,
}

/// 工作流模板来源：铸造产物带主题色 tag、导入中性色、手动灰阶（方案 §7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TemplateSource {
    /// Forge 铸造产出。
    Forged,
    /// 分享/Multica 导入。
    Imported,
    /// 手动创建。
    Manual,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoTemplateStore {
    pub version: String,
    pub templates: Vec<AutoTemplate>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoTemplate {
    pub id: String,
    pub name: String,
    pub config: ConversationAutoConfig,
    #[serde(default, alias = "created_at")]
    pub created_at: String,
    #[serde(default, alias = "updated_at")]
    pub updated_at: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TaskSummary {
    pub task: TaskState,
    pub workflow_exists: bool,
    pub workflow_valid: bool,
    pub workflow_error: Option<String>,
    pub workflow_validation_error: Option<WorkflowValidationError>,
    pub latest_run: Option<RunState>,
    pub resumable_run_id: Option<String>,
    pub suggested_run_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    ProgressEvents,
    RawStream,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct NodeEdgeSummary {
    pub to: String,
    pub on: EdgeOutcome,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct NodeRuntimeSummary {
    pub latest_attempt: Option<NodeState>,
    pub attempts: Vec<NodeState>,
    pub outgoing_edges: Vec<NodeEdgeSummary>,
}

/// Runtime lifecycle events emitted by the orchestrator via RuntimeLifecycleBus.
/// Subscribers observe these facts without changing runtime control flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeInterventionKind {
    RuntimeResumeRequired,
    ManualDecisionRequired,
    ElicitationRequested,
    PermissionRequested,
    RuntimeAbnormal,
    ErrorBlocked,
    ProcessInterrupted,
}

impl From<PauseReason> for RuntimeInterventionKind {
    fn from(reason: PauseReason) -> Self {
        match reason {
            PauseReason::WaitingForUserInput => Self::ManualDecisionRequired,
            PauseReason::PermissionRequested => Self::PermissionRequested,
            PauseReason::RuntimeAbnormal => Self::RuntimeAbnormal,
            PauseReason::ErrorBlocked => Self::ErrorBlocked,
            PauseReason::ProcessInterrupted => Self::ProcessInterrupted,
        }
    }
}

impl From<RuntimeInterventionKind> for PauseReason {
    fn from(kind: RuntimeInterventionKind) -> Self {
        match kind {
            RuntimeInterventionKind::RuntimeResumeRequired => Self::ProcessInterrupted,
            RuntimeInterventionKind::ManualDecisionRequired => Self::WaitingForUserInput,
            RuntimeInterventionKind::ElicitationRequested => Self::WaitingForUserInput,
            RuntimeInterventionKind::PermissionRequested => Self::PermissionRequested,
            RuntimeInterventionKind::RuntimeAbnormal => Self::RuntimeAbnormal,
            RuntimeInterventionKind::ErrorBlocked => Self::ErrorBlocked,
            RuntimeInterventionKind::ProcessInterrupted => Self::ProcessInterrupted,
        }
    }
}

/// ACP 单次 prompt turn 的终态。该状态独立于 workflow run/node 终态：
/// 手动追问完成后 run 可能早已结束，但 turn 仍需要稳定的完成、失败与停止语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTurnOutcome {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectTurnLifecycleTransition {
    Started,
    Finished { outcome: AcpTurnOutcome },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectTurnLifecycleEvent {
    pub project_id: String,
    pub context: AcpLiveEventContext,
    pub turn_id: String,
    pub occurred_at: String,
    pub repo_root: String,
    pub transition: DirectTurnLifecycleTransition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricsInterventionSourceEvent {
    pub context: AcpLiveEventContext,
    pub request_id: String,
    pub kind: RuntimeInterventionKind,
    pub occurred_at: String,
    pub repo_root: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpTurnBatchProgress {
    pub completed_reply_count: u32,
    pub continues: bool,
}

impl AcpTurnBatchProgress {
    pub const fn terminal(completed_reply_count: u32) -> Self {
        Self {
            completed_reply_count,
            continues: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActiveMetricTurn {
    pub turn_id: String,
    pub execution_id: String,
    pub attempt_id: String,
    pub attempt_index: u32,
    pub usage_baseline_turn_seq: u64,
}

impl ActiveMetricTurn {
    pub fn new(
        turn_id: String,
        execution_id: String,
        attempt_id: String,
        attempt_index: u32,
        usage_baseline_turn_seq: u64,
    ) -> Self {
        Self {
            turn_id,
            execution_id,
            attempt_id,
            attempt_index,
            usage_baseline_turn_seq,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RuntimeLifecycleEvent {
    /// The desktop process has reached the point where lifecycle subscribers
    /// are registered and may evaluate startup reporting configuration.
    ApplicationStarted,
    /// A real user activity signal was observed by the desktop client.
    UserActivityObserved,
    /// A user-triggered top-level Conversation run was accepted and received
    /// a new canonical run id. Follow-ups, continue, same-run retry, scheduled
    /// execution, and AUTO child runs do not emit this fact.
    ConversationRunStarted {
        project_id: String,
        task_id: String,
        run_id: String,
        run_mode: crate::config::ConversationRunMode,
    },
    /// A scheduled-task definition and its input snapshot were durably created.
    ScheduledTaskCreated {
        project_id: String,
        scheduled_task_id: String,
    },
    DirectTurnLifecycle(DirectTurnLifecycleEvent),
    MetricsInterventionSource(MetricsInterventionSourceEvent),
    PendingMetricsFact(observability::PendingMetricsFact),
    /// A node has started executing. The orchestrator is about to invoke the
    /// AI provider. `predecessor` carries the previous node's snapshot.
    NodeStarted {
        // ── IDs (display + UUID) ──
        project_id: String,
        task_id: String,
        task_uuid: Option<String>,
        run_id: String,
        run_uuid: Option<String>,
        round_id: String,
        round_uuid: Option<String>,
        round_index: Option<u32>,
        node_id: String,
        node_uuid: Option<String>,
        attempt_id: String,
        // ── Metadata ──
        repo_root: String,
        seq: Option<u32>,
        node_name: Option<String>,
        agent_type: Option<String>,
        resolved_model: Option<String>,
        started_at: String,
        /// Path to the current node's attempt directory. `None` because the
        /// node just started — attempt dir hasn't been populated yet.
        attempt_dir: Option<String>,
        /// The immediately preceding node in this run (None for first node).
        predecessor: Option<crate::runtime::LastExecutedNode>,
        metrics_unit_kind: Option<crate::dynamic::DynamicNodeKind>,
        child_run_id: Option<String>,
    },
    /// A node has completed execution (the AI provider returned). The
    /// orchestrator is about to persist the completion and choose the next
    /// control decision; this event is for metrics/sidebar projection, not a
    /// selected-run refresh boundary.
    NodeCompleted {
        project_id: String,
        // ── IDs (display + UUID) ──
        task_id: String,
        task_uuid: Option<String>,
        run_id: String,
        run_uuid: Option<String>,
        round_id: String,
        round_uuid: Option<String>,
        round_index: Option<u32>,
        node_id: String,
        node_uuid: Option<String>,
        attempt_id: String,
        // ── Metadata ──
        repo_root: String,
        seq: Option<u32>,
        node_name: String,
        agent_type: Option<String>,
        resolved_model: Option<String>,
        started_at: String,
        finished_at: Option<String>,
        outcome: String, // "SUCCESS" | "FAILED"
        /// Path to this node's attempt directory for reading token data.
        attempt_dir: String,
        /// When true, the subscriber skips the 「结束」sentinel. Used by
        /// dynamic workers so that only the outer AiDynamic node produces
        /// the single begin/end sentinel pair for the whole workflow.
        suppress_sentinel: bool,
        metrics_unit_kind: Option<crate::dynamic::DynamicNodeKind>,
        child_run_id: Option<String>,
    },
    RunPaused {
        event_id: String,
        occurred_at: String,
        scheduled_occurrence_id: Option<String>,
        project_id: String,
        task_id: String,
        task_uuid: Option<String>,
        run_id: String,
        round_id: String,
        node_id: String,
        attempt_id: String,
        node_label: String,
        pause_reason: PauseReason,
        task_title: Option<String>,
    },
    InterventionRequested {
        event_id: String,
        occurred_at: String,
        scheduled_occurrence_id: Option<String>,
        project_id: String,
        task_id: String,
        task_uuid: Option<String>,
        run_id: String,
        round_id: String,
        node_id: String,
        attempt_id: String,
        outer_node_id: Option<String>,
        outer_attempt_id: Option<String>,
        request: intervention::InterventionRequestIdentity,
        node_label: String,
        kind: RuntimeInterventionKind,
        task_title: Option<String>,
    },
    RunCompleted {
        event_id: String,
        occurred_at: String,
        scheduled_occurrence_id: Option<String>,
        project_id: String,
        task_id: String,
        task_uuid: Option<String>,
        run_id: String,
        round_id: String,
        node_id: String,
        attempt_id: String,
        node_label: String,
        outcome: RunOutcome,
        task_title: Option<String>,
        /// Direct 首轮以 Agent 回复语义展示；普通 Workflow/AUTO 为 None。
        completion_agent_label: Option<String>,
        /// Path to the completing node's attempt directory (ACP session timeline
        /// lives there — `acp.timeline.jsonl`). Mirrors `NodeCompleted::attempt_dir`;
        /// `None` for completion paths without a persisted attempt. Lets terminal
        /// subscribers (multica completion-output extraction) read the final agent
        /// reply without re-deriving paths from a different repo root.
        attempt_dir: Option<String>,
    },
    /// 非 Runtime 控制的 ACP prompt turn 已结束。
    ///
    /// Direct 后续对话以及 Workflow/AUTO 节点完成后的手动追问统一走该事件；
    /// runtime 自身继续执行仍由 RunCompleted/InterventionRequested 表达，避免双重通知。
    AcpTurnFinished {
        event_id: String,
        occurred_at: String,
        scheduled_occurrence_id: Option<String>,
        project_id: String,
        task_id: String,
        task_uuid: Option<String>,
        run_id: String,
        round_id: String,
        node_id: String,
        attempt_id: String,
        outer_node_id: Option<String>,
        outer_attempt_id: Option<String>,
        turn_id: String,
        agent_label: String,
        outcome: AcpTurnOutcome,
        /// Progress of the uninterrupted Direct prompt-queue reply batch.
        /// Intermediate successes remain observable with `continues=true`; the
        /// terminal event carries the total count used by the desktop notification.
        batch_progress: AcpTurnBatchProgress,
        task_title: Option<String>,
        /// Path to the turn's attempt directory (ACP session timeline lives
        /// there — `acp.timeline.jsonl`). Mirrors `RunCompleted::attempt_dir`;
        /// lets terminal subscribers (multica completion-output relay) read the
        /// final agent reply without re-deriving paths from a different repo
        /// root. Direct 后续追问不产生新的 RunCompleted，补发只能挂本事件。
        attempt_dir: Option<String>,
    },
}

fn lifecycle_event_kind(event: &RuntimeLifecycleEvent) -> &'static str {
    match event {
        RuntimeLifecycleEvent::ApplicationStarted => "application-started",
        RuntimeLifecycleEvent::UserActivityObserved => "user-activity-observed",
        RuntimeLifecycleEvent::ConversationRunStarted { .. } => "conversation-run-started",
        RuntimeLifecycleEvent::ScheduledTaskCreated { .. } => "scheduled-task-created",
        RuntimeLifecycleEvent::DirectTurnLifecycle(_) => "direct-turn-lifecycle",
        RuntimeLifecycleEvent::MetricsInterventionSource(_) => "metrics-intervention-source",
        RuntimeLifecycleEvent::PendingMetricsFact(_) => "pending-metrics-fact",
        RuntimeLifecycleEvent::NodeStarted { .. } => "node-started",
        RuntimeLifecycleEvent::NodeCompleted { .. } => "node-completed",
        RuntimeLifecycleEvent::RunPaused { .. } => "run-paused",
        RuntimeLifecycleEvent::InterventionRequested { .. } => "intervention-requested",
        RuntimeLifecycleEvent::RunCompleted { .. } => "run-completed",
        RuntimeLifecycleEvent::AcpTurnFinished { .. } => "acp-turn-finished",
    }
}

impl RuntimeLifecycleEvent {
    fn set_scheduled_occurrence_id(&mut self, occurrence_id: Option<String>) {
        match self {
            Self::RunPaused {
                scheduled_occurrence_id,
                ..
            }
            | Self::InterventionRequested {
                scheduled_occurrence_id,
                ..
            }
            | Self::RunCompleted {
                scheduled_occurrence_id,
                ..
            }
            | Self::AcpTurnFinished {
                scheduled_occurrence_id,
                ..
            } => {
                *scheduled_occurrence_id = occurrence_id;
            }
            Self::ApplicationStarted
            | Self::UserActivityObserved
            | Self::ConversationRunStarted { .. }
            | Self::ScheduledTaskCreated { .. }
            | Self::DirectTurnLifecycle(_)
            | Self::MetricsInterventionSource(_)
            | Self::NodeStarted { .. }
            | Self::NodeCompleted { .. }
            | Self::PendingMetricsFact(_) => {}
        }
    }
}

pub type AgentSelection =
    dyn Fn(ManagedAgentId, crate::config::AgentLaunchResolution, &GoldBandPaths) + Send + Sync;

pub struct App {
    agent_selection: Option<Arc<AgentSelection>>,
    /// Selected by the desktop host, never by an IPC payload or a user preference alone.
    desktop_host: bool,
    pub paths: GoldBandPaths,
    pub config: RuntimeConfig,
    credential_store: Arc<dyn CredentialStore>,
    task_search_indexer: Arc<dyn Fn(&Utf8Path, &str) + Send + Sync>,
    provider_override: Option<Arc<dyn ProviderAdapter>>,
    upstream_output_resolver: Option<Arc<dyn upstream::UpstreamOutputResolver>>,
    completion_protocol_section_resolver:
        Option<Arc<dyn upstream::CompletionProtocolSectionResolver>>,
    provider_diagnostics:
        Option<Arc<dyn Fn() -> Result<BTreeMap<String, ProviderDiagnosticSnapshot>> + Send + Sync>>,
    acp_live_update: Option<
        Arc<
            dyn Fn(
                    AcpLiveEventContext,
                    crate::acp::events::AcpUiEvent,
                    AcpLiveTimelinePosition,
                ) -> Result<()>
                + Send
                + Sync,
        >,
    >,
    acp_session_update: Option<Arc<dyn Fn(AcpLiveEventContext) -> Result<()> + Send + Sync>>,
    prompt_turn_lifecycle: Option<
        Arc<dyn Fn(AcpLiveEventContext, AcpPromptLifecycleEvent) -> Result<()> + Send + Sync>,
    >,
    pub lifecycle_bus: observability::RuntimeLifecycleBus,
    observability_states:
        Arc<std::sync::Mutex<HashMap<String, observability::ExecutionObservabilityState>>>,
    metrics_collection_enabled: bool,
    active_metric_turns: Arc<std::sync::Mutex<HashMap<String, ActiveMetricTurn>>>,
    scheduled_occurrence_id: Option<String>,
    scheduled_task_context: Option<crate::provider::ScheduledTaskContextInfo>,
    runtime_recovery: Option<Arc<RuntimeRecoveryCoordinator>>,
    remote_execution: Option<Arc<dyn Fn(&RunState) -> bool + Send + Sync>>,
    connection_mcp_endpoint: Option<ConnectionMcpEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AttemptRuntimePauseResult {
    Converged { paused_at: String },
    Superseded,
}

struct AttemptPauseCleanup {
    attempt_dir: Utf8PathBuf,
    prompt: Option<acp_client::PromptCancellationTarget>,
    lifecycle: Option<crate::acp::events::AcpLifecycleHeader>,
}

#[derive(Debug, Clone, Copy)]
enum AttemptRuntimePausePolicy<'a> {
    CurrentAttempt,
    ActiveExecution {
        id: Option<&'a str>,
        completed_revision: Option<u64>,
    },
    PausedManualCheck,
}

#[derive(Debug, thiserror::Error)]
#[error("conversation.task-not-found")]
pub struct ConversationTaskNotFound;

fn default_task_search_indexer() -> Arc<dyn Fn(&Utf8Path, &str) + Send + Sync> {
    Arc::new(sqlite::index_task_with_retry)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLiveEventContext {
    pub task_id: String,
    pub task_uuid: Option<String>,
    pub run_id: String,
    pub round_id: String,
    pub node_id: String,
    pub attempt_id: String,
    pub outer_node_id: Option<String>,
    pub outer_attempt_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpPromptLifecycleEvent {
    Accepted {
        prompt_id: String,
        native_operation_seq: Option<u64>,
    },
    Finished {
        prompt_id: Option<String>,
        outcome: AcpTurnOutcome,
    },
}

pub fn is_run_continuable(run: &RunState) -> bool {
    !run.is_sealed()
        && run.status == RunStatus::Paused
        && run.outcome.is_none()
        && matches!(
            run.pause_reason,
            Some(PauseReason::ProcessInterrupted | PauseReason::RuntimeAbnormal)
        )
        && run.current_round.is_some()
        && run.current_node.is_some()
        && run.current_attempt.is_some()
}

// Host-only attempt metadata, not a Workflow option. state_factory constructs
// the map from fixed keys; never merge user, model or script output into it.
// The source distinguishes an actual review from a configured review or a
// provider failure. The decision itself lives only in NodeState::outcome.
const OUTCOME_SOURCE: &str = "outcomeSource";
const MANUAL_CHECK_SOURCE: &str = "manualCheck";

fn is_manual_check_checkpoint(run: &RunState) -> bool {
    !run.is_sealed()
        && run.status == RunStatus::Paused
        && run.outcome.is_none()
        && run.pause_reason == Some(PauseReason::WaitingForUserInput)
        && run.execution.phase == RuntimeExecutionPhase::AwaitingManualCheck
}

pub fn is_completed_attempt_recoverable(run: &RunState, node: &NodeState) -> bool {
    let reviewed = node.node_type == crate::domain::NodeType::Worker
        && node
            .resolved_config
            .get(OUTCOME_SOURCE)
            .and_then(|v| v.as_str())
            == Some(MANUAL_CHECK_SOURCE);
    // node.json commits before round.json and run.json. If either later write
    // fails, recover that exact decision, never solicit another review.
    (is_run_continuable(run) || (reviewed && is_manual_check_checkpoint(run)))
        && node.run_id == run.id
        && run.current_round.as_deref() == Some(node.round_id.as_str())
        && run.current_node.as_deref() == Some(node.node_id.as_str())
        && run.current_attempt.as_deref() == Some(node.attempt_id.as_str())
        && node.status == RunStatus::Completed
        && !node.manual_check_pending
        && (node.outcome == Some(NodeOutcome::Success)
            || (reviewed && node.outcome == Some(NodeOutcome::Failure)))
}

#[derive(Debug, Default, Clone, Copy)]
struct ProfileUsageCounts {
    template_count: usize,
    task_count: usize,
    run_count: usize,
}

fn duplicate_workflow_id_error(
    workflow_name: &str,
    workflow_id: &str,
    conflicts: Vec<String>,
) -> Result<()> {
    if conflicts.is_empty() {
        return Ok(());
    }
    Err(WorkflowValidationError::DuplicateWorkflowId {
        workflow_name: workflow_name.to_string(),
        workflow_id: workflow_id.to_string(),
        conflicts: conflicts.join(", "),
    }
    .into())
}

fn validate_unique_workflow_template_id(
    store: &WorkflowTemplateStore,
    workflow: &WorkflowDsl,
    workflow_name: &str,
    exclude_template_id: Option<&str>,
) -> Result<()> {
    let workflow_id = workflow.id.trim();
    let conflicts = store
        .templates
        .iter()
        .filter(|template| exclude_template_id != Some(template.id.as_str()))
        .filter(|template| template.workflow.id.trim() == workflow_id)
        .map(|template| template.name.clone())
        .collect::<Vec<_>>();
    duplicate_workflow_id_error(workflow_name, workflow_id, conflicts)
}

/// 工作流名唯一：名字是用户找到一条工作流的主要线索，铸造出来的角色也以「工作流名 ·
/// 角色名」区分归属，重名会让两者都分不清。原位更新（改名）时排除模板自己。
fn validate_unique_workflow_template_name(
    store: &WorkflowTemplateStore,
    name: &str,
    exclude_template_id: Option<&str>,
) -> Result<()> {
    let name = name.trim();
    let taken = store.templates.iter().any(|template| {
        exclude_template_id != Some(template.id.as_str()) && template.name.trim() == name
    });
    if taken {
        return Err(WorkflowTemplateCommandError::DuplicateName {
            name: name.to_string(),
        }
        .into());
    }
    Ok(())
}

/// 工作流（worker 节点）引用的全部 profile id，去重后按出现顺序。
fn profile_refs(workflow: &WorkflowDsl) -> Vec<String> {
    let mut refs = Vec::new();
    for node in &workflow.nodes {
        if let NodeDsl::Worker(worker) = node
            && let Some(profile) = worker.profile.as_deref()
            && !refs.iter().any(|existing| existing == profile)
        {
            refs.push(profile.to_string());
        }
    }
    refs
}

/// 模板落盘后回收铸造角色：改动之前被引用、之后不再被引用的 profile 进入候选。
fn recycle_profiles_dropped_by(app: &App, previous: &[String], next: &[String]) -> Result<()> {
    let dropped = previous
        .iter()
        .filter(|profile_id| !next.contains(profile_id))
        .cloned();
    app.recycle_forged_profiles(dropped).map(|_| ())
}

fn validate_ai_dynamic_allowed_workflows(
    workflow: &WorkflowDsl,
    store: &WorkflowTemplateStore,
) -> Result<()> {
    for node in &workflow.nodes {
        let NodeDsl::AiDynamic(dynamic) = node else {
            continue;
        };
        for allowed in &dynamic.allowed_workflows {
            let workflow_id = allowed.workflow_id.trim();
            let template = store
                .templates
                .iter()
                .find(|template| template.workflow.id.trim() == workflow_id)
                .ok_or_else(|| {
                    anyhow!(
                        "ai-dynamic node `{}` allowed workflow `{workflow_id}` not found",
                        dynamic.id
                    )
                })?;
            if let Err(error) = validate_unique_workflow_template_id(
                store,
                &template.workflow,
                &template.name,
                Some(&template.id),
            ) {
                return Err(WorkflowValidationError::AiDynamicInvalidWorkflow {
                    node_id: dynamic.id.clone(),
                    workflow_name: template.name.clone(),
                    reason: error.to_string(),
                }
                .into());
            }
            let validated =
                validate_authoring_workflow(template.workflow.clone()).map_err(|error| {
                    WorkflowValidationError::AiDynamicInvalidWorkflow {
                        node_id: dynamic.id.clone(),
                        workflow_name: template.name.clone(),
                        reason: error.to_string(),
                    }
                })?;
            if !dynamic.control.allow_nested_dynamic && workflow_contains_ai_dynamic(&validated.raw)
            {
                return Err(WorkflowValidationError::AiDynamicInvalidWorkflow {
                    node_id: dynamic.id.clone(),
                    workflow_name: template.name.clone(),
                    reason: format!("workflow `{workflow_id}` contains AI-DYNAMIC"),
                }
                .into());
            }
        }
    }
    Ok(())
}

fn workflow_uses_profile(workflow: &WorkflowDsl, profile_id: &str) -> bool {
    workflow_share::workflow_role_refs(workflow).any(|(_, id)| id == profile_id)
}

fn candidate_providers(node: &NodeDsl) -> impl Iterator<Item = &str> {
    let candidates = match node {
        NodeDsl::AiDynamic(dynamic) => match &dynamic.agent_strategy {
            AiDynamicAgentStrategy::Dynamic {
                available_agents, ..
            } => available_agents.as_slice(),
            AiDynamicAgentStrategy::Fixed { .. } => &[],
        },
        _ => &[],
    };
    candidates.iter().map(|agent| agent.provider.as_str())
}

fn configured_permission_modes_for_node(node: &NodeDsl) -> Vec<(String, Option<String>)> {
    match node {
        NodeDsl::Worker(worker) => worker
            .provider
            .as_ref()
            .map(|provider| (provider.clone(), worker.permission_mode.clone()))
            .into_iter()
            .collect(),
        NodeDsl::ParallelGroup(_) => Vec::new(),
        NodeDsl::AiDynamic(dynamic) => match &dynamic.agent_strategy {
            AiDynamicAgentStrategy::Fixed {
                provider,
                permission_mode,
                ..
            } => vec![(provider.clone(), permission_mode.clone())],
            AiDynamicAgentStrategy::Dynamic {
                bootstrap_provider,
                permission_mode,
                available_agents,
                ..
            } => std::iter::once((bootstrap_provider.clone(), permission_mode.clone()))
                .chain(
                    available_agents
                        .iter()
                        .map(|agent| (agent.provider.clone(), agent.permission_mode.clone())),
                )
                .collect(),
        },
    }
}

#[derive(Debug, Clone)]
pub struct PreparedAcpPrompt {
    pub prompt: PromptBundle,
    pub adapter_workspace_dir: Utf8PathBuf,
    /// The agent's working directory (ACP `session/new` cwd).
    pub session_workspace_dir: Utf8PathBuf,
    /// Where admitted workspace-file references resolve: the project, even when the agent works
    /// in an isolated directory (workflow generation).
    pub workspace_resolution_dir: Utf8PathBuf,
    pub mcp_servers: Vec<crate::mcp::AcpMcpServer>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn transition_runtime_execution_phase(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        outer_node_id: &str,
        outer_attempt_id: &str,
        phase: RuntimeExecutionPhase,
    ) -> Result<RunState> {
        let state_lock = attempt_runtime_state_lock(
            self,
            task_id,
            run_id,
            round_id,
            outer_node_id,
            outer_attempt_id,
        );
        let _guard = state_lock
            .lock()
            .map_err(|_| anyhow!("attempt runtime state lock poisoned"))?;
        let mut run = self.run_status(task_id, run_id)?;
        if run.status != RunStatus::Running
            || run.current_round.as_deref() != Some(round_id)
            || run.current_node.as_deref() != Some(outer_node_id)
            || run.current_attempt.as_deref() != Some(outer_attempt_id)
        {
            bail!("runtime execution locator is no longer current");
        }
        let locator = RuntimeAttemptLocator {
            round_id: round_id.to_string(),
            node_id: outer_node_id.to_string(),
            attempt_id: outer_attempt_id.to_string(),
            outer_node_id: None,
            outer_attempt_id: None,
        };
        let phase = if phase == RuntimeExecutionPhase::RunningNode
            && matches!(
                run.execution.phase,
                RuntimeExecutionPhase::FinalizingArtifact
                    | RuntimeExecutionPhase::RepairingArtifact
            ) {
            run.execution.phase
        } else {
            phase
        };
        run.updated_at = now_rfc3339_like();
        run.transition_execution(phase, Some(locator), run.updated_at.clone())?;
        validate_run_state(&run)?;
        write_json(&self.paths.run_file(task_id, run_id), &run)?;
        Ok(run)
    }

    pub fn new(repo_root: Utf8PathBuf) -> Self {
        Self::with_config(repo_root, RuntimeConfig::default())
    }

    /// Use only when constructing an App for the real desktop host. CLI and other hosts
    /// keep using `with_config` even when they share the desktop's settings file.
    pub fn for_desktop(repo_root: Utf8PathBuf, config: RuntimeConfig) -> Self {
        let mut app = Self::with_config(repo_root, config);
        app.desktop_host = true;
        app
    }

    pub fn clone_for_background(&self) -> Self {
        Self {
            paths: self.paths.clone(),
            config: self.config.clone(),
            credential_store: self.credential_store.clone(),
            task_search_indexer: self.task_search_indexer.clone(),
            provider_override: self.provider_override.clone(),
            upstream_output_resolver: self.upstream_output_resolver.clone(),
            completion_protocol_section_resolver: self.completion_protocol_section_resolver.clone(),
            provider_diagnostics: self.provider_diagnostics.clone(),
            agent_selection: self.agent_selection.clone(),
            acp_live_update: self.acp_live_update.clone(),
            acp_session_update: self.acp_session_update.clone(),
            prompt_turn_lifecycle: self.prompt_turn_lifecycle.clone(),
            lifecycle_bus: self.lifecycle_bus.clone(),
            observability_states: self.observability_states.clone(),
            desktop_host: self.desktop_host,
            metrics_collection_enabled: self.metrics_collection_enabled,
            active_metric_turns: self.active_metric_turns.clone(),
            scheduled_occurrence_id: self.scheduled_occurrence_id.clone(),
            scheduled_task_context: self.scheduled_task_context.clone(),
            runtime_recovery: self.runtime_recovery.clone(),
            remote_execution: self.remote_execution.clone(),
            connection_mcp_endpoint: self.connection_mcp_endpoint.clone(),
        }
    }

    /// Scope this workspace producer and its background workers to a remote
    /// execution. The desktop must hold the claim; this is not a credential.
    pub fn with_remote_execution(self) -> Self {
        // A fresh claim has a separate launch reservation and commit handshake.
        self.with_live_remote_execution(|_| true)
    }

    /// Existing-run actions can wait on an intervention or plan lock. Recheck
    /// the observed claim at the normal admission reads, not just at preparation.
    pub fn with_live_remote_execution(
        mut self,
        still_owned: impl Fn(&RunState) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.remote_execution = Some(Arc::new(still_owned));
        self
    }

    /// Replaces the credential store (tests inject a deterministic in-memory
    /// store; production uses the OS keyring by default).
    pub fn with_credential_store(mut self, credential_store: Arc<dyn CredentialStore>) -> Self {
        self.credential_store = credential_store;
        self
    }

    pub fn with_connection_mcp_endpoint(mut self, endpoint: Option<ConnectionMcpEndpoint>) -> Self {
        self.connection_mcp_endpoint = endpoint;
        self
    }

    /// Include the tools whenever the endpoint is available. The endpoint reads
    /// current run bindings per request, including bindings added mid-session.
    pub fn connection_mcp_server_for_run(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> Option<serde_json::Value> {
        let endpoint = self.connection_mcp_endpoint.as_ref()?;
        Some(endpoint.server_config(&ConnectionRunLocator {
            project_id: self.paths.project_id.clone(),
            task_id: task_id.to_string(),
            run_id: run_id.to_string(),
        }))
    }

    /// Capture the current task's grants before deleting its files. Call the
    /// returned revocation only after deletion succeeds.
    pub fn connection_mcp_task_revocation(&self, task_id: &str) -> Option<impl FnOnce() + use<>> {
        self.connection_mcp_endpoint
            .as_ref()
            .map(|endpoint| endpoint.task_revocation(&self.paths.project_id, task_id))
    }

    pub fn with_agent_selection(mut self, on_selected: Arc<AgentSelection>) -> Self {
        self.agent_selection = Some(on_selected);
        self
    }

    pub fn with_provider_diagnostics_source(
        mut self,
        provider_diagnostics: Arc<
            dyn Fn() -> Result<BTreeMap<String, ProviderDiagnosticSnapshot>> + Send + Sync,
        >,
    ) -> Self {
        self.provider_diagnostics = Some(provider_diagnostics);
        self
    }

    pub fn provider_diagnostics(&self) -> crate::workflow_model_binding::CheckedDiagnostics {
        self.read_provider_diagnostics(&self.config.agents, None)
    }

    // Only ordinary projections can reuse an active version without resolving
    // it. An explicit binding operation rechecks each referenced Agent once.
    pub(crate) fn provider_diagnostics_for<'a>(
        &self,
        agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> crate::workflow_model_binding::CheckedDiagnostics {
        let targets = ids.into_iter().map(|id| (id.to_owned(), None)).collect();
        self.read_provider_diagnostics(agents, Some(targets))
    }

    fn authoring_diagnostics(
        &self,
        bindings: &WorkflowModelBindings,
    ) -> crate::workflow_model_binding::CheckedDiagnostics {
        self.provider_diagnostics_for(&self.config.agents, bindings.agent_ids())
    }

    // Worker selections live in bindings. AI-DYNAMIC keeps its own fixed,
    // bootstrap and candidate references even in a binding-free AUTO workflow.
    // One lookup per ID, with selection taking precedence over inspection.
    fn workflow_diagnostics<'a>(
        &self,
        workflows: impl IntoIterator<Item = (&'a WorkflowDsl, &'a WorkflowModelBindings)>,
        executing: bool,
    ) -> crate::workflow_model_binding::CheckedDiagnostics {
        let selected = self.agent_selection.as_deref().filter(|_| executing);
        let mut targets = BTreeMap::new();
        for (workflow, bindings) in workflows {
            for id in bindings
                .agent_ids()
                .chain(workflow.nodes.iter().filter_map(NodeDsl::provider))
            {
                targets.insert(id.to_owned(), selected);
            }
            for id in workflow.nodes.iter().flat_map(candidate_providers) {
                targets.entry(id.to_owned()).or_insert(None);
            }
        }
        self.read_provider_diagnostics(&self.config.agents, Some(targets))
    }

    fn read_provider_diagnostics(
        &self,
        agents: &BTreeMap<ManagedAgentId, ManagedAgentConfig>,
        selection: Option<BTreeMap<String, Option<&AgentSelection>>>,
    ) -> crate::workflow_model_binding::CheckedDiagnostics {
        // Authority is chosen before filtering. An empty, failed or stale live
        // source must never resurrect a previous success from disk.
        let path = self.paths.agent_diagnostics_file();
        let (source, persisted) = if let Some(live) = &self.provider_diagnostics {
            (live().unwrap_or_default(), false)
        } else if matches!(path.try_exists(), Ok(false)) {
            (self.config.provider_diagnostics.clone(), false)
        } else {
            (read_json(&path).unwrap_or_default(), true)
        };
        let mut diagnostics = crate::workflow_model_binding::CheckedDiagnostics::for_agents(
            agents,
            source,
            &self.paths,
            self.config.use_local_claude,
            self.config.require_local_claude_executable,
            selection,
        );
        if persisted && !diagnostics.is_empty() {
            let catalogs = read_json(&self.paths.agent_model_catalogs_file()).unwrap_or_default();
            diagnostics.project_catalogs(&catalogs);
        }
        diagnostics
    }

    pub fn with_repo_root(&self, repo_root: Utf8PathBuf, config: RuntimeConfig) -> Self {
        let paths =
            GoldBandPaths::new_with_path_config(repo_root, self.paths.storage_path_config());
        let _ = ensure_default_user_profiles(&paths);
        Self {
            paths,
            config,
            credential_store: self.credential_store.clone(),
            task_search_indexer: self.task_search_indexer.clone(),
            provider_override: self.provider_override.clone(),
            upstream_output_resolver: self.upstream_output_resolver.clone(),
            completion_protocol_section_resolver: self.completion_protocol_section_resolver.clone(),
            provider_diagnostics: self.provider_diagnostics.clone(),
            agent_selection: self.agent_selection.clone(),
            acp_live_update: self.acp_live_update.clone(),
            acp_session_update: self.acp_session_update.clone(),
            prompt_turn_lifecycle: self.prompt_turn_lifecycle.clone(),
            lifecycle_bus: self.lifecycle_bus.clone(),
            observability_states: self.observability_states.clone(),
            desktop_host: self.desktop_host,
            metrics_collection_enabled: self.metrics_collection_enabled,
            active_metric_turns: self.active_metric_turns.clone(),
            scheduled_occurrence_id: self.scheduled_occurrence_id.clone(),
            scheduled_task_context: self.scheduled_task_context.clone(),
            runtime_recovery: self.runtime_recovery.clone(),
            remote_execution: None,
            connection_mcp_endpoint: self.connection_mcp_endpoint.clone(),
        }
    }

    pub fn with_runtime_recovery(
        mut self,
        runtime_recovery: Arc<RuntimeRecoveryCoordinator>,
    ) -> Self {
        self.runtime_recovery = Some(runtime_recovery);
        self
    }

    pub(crate) fn begin_runtime_candidate(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> Result<Option<RuntimeCandidateRegistration>> {
        self.runtime_recovery
            .as_ref()
            .map(|coordinator| {
                coordinator
                    .begin(&self.paths, task_id, run_id)
                    .map_err(Into::into)
            })
            .transpose()
    }

    pub(crate) fn finish_runtime_candidate_best_effort(
        &self,
        task_id: &str,
        run_id: &str,
        candidate_token: Option<&str>,
    ) {
        let Some(coordinator) = &self.runtime_recovery else {
            return;
        };
        if let Err(error) = coordinator.finish(&self.paths, task_id, run_id, candidate_token) {
            tracing::warn!(
                error = %error,
                project_id = %self.paths.project_id,
                task_id,
                run_id,
                "runtime recovery candidate cleanup failed"
            );
        }
    }

    pub fn with_acp_live_update(
        mut self,
        live_update: Arc<
            dyn Fn(
                    AcpLiveEventContext,
                    crate::acp::events::AcpUiEvent,
                    AcpLiveTimelinePosition,
                ) -> Result<()>
                + Send
                + Sync,
        >,
    ) -> Self {
        self.acp_live_update = Some(live_update);
        self
    }

    pub fn with_acp_session_update(
        mut self,
        session_update: Arc<dyn Fn(AcpLiveEventContext) -> Result<()> + Send + Sync>,
    ) -> Self {
        self.acp_session_update = Some(session_update);
        self
    }

    pub fn with_prompt_turn_lifecycle(
        mut self,
        callback: Arc<
            dyn Fn(AcpLiveEventContext, AcpPromptLifecycleEvent) -> Result<()> + Send + Sync,
        >,
    ) -> Self {
        self.prompt_turn_lifecycle = Some(callback);
        self
    }

    /// 注册上游交付引用解析器（M5-cf，`$upstream.completion-output` 令牌的消费端）。
    ///
    /// 桌面壳 multica 域在启动时装入；引擎侧仅当节点 prompt 携带令牌时调用（两个装配面：
    /// workflow `node_executor::build_worker_invocation` 与 auto
    /// `orchestrator::build_dynamic_worker_invocation`）。同步阻塞调用——在 run 专用线程上
    /// 执行，实现侧以轮询预算约束等待上限。
    pub fn with_upstream_output_resolver(
        mut self,
        resolver: Arc<dyn upstream::UpstreamOutputResolver>,
    ) -> Self {
        self.upstream_output_resolver = Some(resolver);
        self
    }

    /// 解析节点的上游交付引用（未注册解析器 → [`upstream::UpstreamResolveError::NoResolver`]）。
    pub(crate) fn resolve_upstream_output(
        &self,
        task_id: &str,
        node_id: &str,
    ) -> Result<String, upstream::UpstreamResolveError> {
        self.upstream_output_resolver
            .as_ref()
            .ok_or(upstream::UpstreamResolveError::NoResolver)?
            .resolve_upstream_output(task_id, node_id)
    }

    /// 注册完成输出协议区段解析器（M5-cg 产出侧门禁，按节点身份的协议变体渲染端）。
    ///
    /// 桌面壳 multica 域在启动时装入；引擎侧在节点装配（`SessionMode::New`）时按判定出的
    /// [`upstream::CompletionProtocolDesignation`] 调用。同步调用——纯模板渲染 + 内存映射
    /// 反查，无阻塞等待。
    pub fn with_completion_protocol_section_resolver(
        mut self,
        resolver: Arc<dyn upstream::CompletionProtocolSectionResolver>,
    ) -> Self {
        self.completion_protocol_section_resolver = Some(resolver);
        self
    }

    /// 取节点的完成输出协议区段（解析器缺席 / 非 multica issue 任务 → `None`，不注入）。
    pub(crate) fn completion_protocol_section(
        &self,
        task_id: &str,
        node_id: &str,
        designation: upstream::CompletionProtocolDesignation,
    ) -> Option<crate::provider::PromptHiddenSection> {
        self.completion_protocol_section_resolver
            .as_ref()?
            .completion_protocol_section(task_id, node_id, designation)
    }

    pub fn with_lifecycle_bus(mut self, lifecycle_bus: observability::RuntimeLifecycleBus) -> Self {
        self.lifecycle_bus = lifecycle_bus;
        self
    }

    pub fn with_observability_states(
        mut self,
        states: Arc<std::sync::Mutex<HashMap<String, observability::ExecutionObservabilityState>>>,
    ) -> Self {
        self.observability_states = states;
        self
    }

    pub fn with_active_metric_turns(
        mut self,
        turns: Arc<std::sync::Mutex<HashMap<String, ActiveMetricTurn>>>,
    ) -> Self {
        self.active_metric_turns = turns;
        self
    }

    pub fn with_scheduled_occurrence_id(mut self, occurrence_id: Option<String>) -> Self {
        self.scheduled_occurrence_id = occurrence_id;
        self
    }

    pub fn scheduled_occurrence_id(&self) -> Option<&str> {
        self.scheduled_occurrence_id.as_deref()
    }

    pub fn with_scheduled_task_context(
        mut self,
        context: Option<crate::provider::ScheduledTaskContextInfo>,
    ) -> Self {
        self.scheduled_task_context = context;
        self
    }

    pub fn scheduled_task_context(&self) -> Option<&crate::provider::ScheduledTaskContextInfo> {
        self.scheduled_task_context.as_ref()
    }

    /// Convert an execution-scoped clone to an ordinary user-authored turn.
    pub fn as_turn(mut self) -> Self {
        self.scheduled_occurrence_id = None;
        self.scheduled_task_context = None;
        self
    }

    pub fn with_lifecycle_subscriber(
        self,
        subscriber: Arc<dyn Fn(RuntimeLifecycleEvent) + Send + Sync>,
    ) -> Self {
        self.lifecycle_bus.subscribe(subscriber);
        self
    }

    pub fn with_inline_lifecycle_subscriber(
        self,
        subscriber: Arc<dyn Fn(RuntimeLifecycleEvent) + Send + Sync>,
    ) -> Self {
        self.lifecycle_bus.subscribe_inline(subscriber);
        self
    }

    /// Register the owned Direct continuation before every prompt, including desktop follow-ups.
    pub fn register_acp_direct_session(
        &self,
        context: &AcpLiveEventContext,
        live_update: Option<crate::acp::retention::SessionLiveUpdate>,
    ) {
        if context.outer_node_id.is_none() {
            let metadata_path = self
                .paths
                .task_dir(&context.task_id)
                .join("authoring/conversation.json");
            if let Ok(metadata) =
                crate::storage::read_json::<conversation_run::ConversationMetadata>(&metadata_path)
                && metadata.run_mode == "direct"
            {
                crate::acp::client::register_direct_session(
                    &self.paths.attempt_dir(
                        &context.task_id,
                        &context.run_id,
                        &context.round_id,
                        &context.node_id,
                        &context.attempt_id,
                    ),
                    crate::acp::retention::DirectSessionRegistration {
                        project_id: self.paths.project_id.clone(),
                        task_id: context.task_id.clone(),
                        resident: metadata.resident,
                        background_stop_grace: std::time::Duration::from_secs(
                            self.config.acp_direct_background_stop_grace_secs,
                        ),
                        live_update,
                    },
                );
            }
        }
    }

    pub fn acp_live_update_for<'a>(
        &'a self,
        context: AcpLiveEventContext,
    ) -> Option<impl Fn(&crate::acp::events::AcpUiEvent, AcpLiveTimelinePosition) -> Result<()> + 'a>
    {
        let owned_callback = self.acp_live_update.clone().map(|callback| {
            let context = context.clone();
            Arc::new(
                move |event: &crate::acp::events::AcpUiEvent, position: AcpLiveTimelinePosition| {
                    callback(context.clone(), event.clone(), position)
                },
            ) as crate::acp::retention::SessionLiveUpdate
        });
        self.register_acp_direct_session(&context, owned_callback);
        let live_update = self.acp_live_update.as_ref()?.clone();
        Some(
            move |event: &crate::acp::events::AcpUiEvent,
                  timeline_position: AcpLiveTimelinePosition| {
                live_update(context.clone(), event.clone(), timeline_position)
            },
        )
    }

    pub fn acp_session_update_for<'a>(
        &'a self,
        context: AcpLiveEventContext,
    ) -> Option<impl Fn() -> Result<()> + 'a> {
        let session_update = self.acp_session_update.as_ref()?.clone();
        Some(move || session_update(context.clone()))
    }

    pub fn acp_prompt_accepted_for<'a>(
        &'a self,
        context: AcpLiveEventContext,
    ) -> Option<impl Fn(&str, Option<u64>) -> Result<()> + 'a> {
        let prompt_turn_lifecycle = self.prompt_turn_lifecycle.as_ref()?.clone();
        Some(move |prompt_id: &str, native_operation_seq| {
            prompt_turn_lifecycle(
                context.clone(),
                AcpPromptLifecycleEvent::Accepted {
                    native_operation_seq,
                    prompt_id: prompt_id.to_string(),
                },
            )
        })
    }

    pub fn emit_acp_session_update(&self, context: AcpLiveEventContext) -> Result<()> {
        if let Some(session_update) = &self.acp_session_update {
            session_update(context)?;
        }
        Ok(())
    }

    pub fn notify_prompt_turn_finished(
        &self,
        context: AcpLiveEventContext,
        prompt_id: Option<String>,
        outcome: AcpTurnOutcome,
    ) -> Result<()> {
        let offer = self
            .inspect_runtime_resume(intervention::InterventionLocator {
                project_id: self.paths.project_id.clone(),
                task_id: context.task_id.clone(),
                run_id: context.run_id.clone(),
                round_id: context.round_id.clone(),
                node_id: context.node_id.clone(),
                attempt_id: context.attempt_id.clone(),
                outer_node_id: context.outer_node_id.clone(),
                outer_attempt_id: context.outer_attempt_id.clone(),
            })
            .ok()
            .filter(|inspection| {
                context.task_uuid.as_ref() == Some(&inspection.offer.source_identity.task_uuid)
            })
            .map(|inspection| inspection.offer);
        let result = if let Some(callback) = &self.prompt_turn_lifecycle {
            callback(
                context,
                AcpPromptLifecycleEvent::Finished { prompt_id, outcome },
            )
        } else {
            Ok(())
        };
        if let Some(offer) = offer {
            self.publish_runtime_resume_offer(&offer);
        }
        result
    }

    pub fn emit_lifecycle_event(&self, mut event: RuntimeLifecycleEvent) {
        if let Some(occurrence_id) = self.scheduled_occurrence_id.clone() {
            event.set_scheduled_occurrence_id(Some(occurrence_id));
        }
        self.lifecycle_bus.emit(event);
    }

    pub fn create_metrics_fact_producer(&self) -> Arc<dyn Fn(RuntimeLifecycleEvent) + Send + Sync> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<RuntimeLifecycleEvent>(2048);
        let app = self.clone_for_background();
        if let Err(error) = std::thread::Builder::new()
            .name("metrics-fact-producer".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    let event_kind = lifecycle_event_kind(&event);
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        app.emit_derived_metrics_fact(&event);
                    }))
                    .is_err()
                    {
                        tracing::error!(
                            code = "METRICS_FACT_PRODUCER_PANIC",
                            event_kind,
                            "metrics lifecycle fact worker recovered from a producer panic"
                        );
                    }
                }
            })
        {
            tracing::error!(
                code = "METRICS_FACT_PRODUCER_SPAWN_FAILED",
                error = %error,
                "failed to start metrics lifecycle fact worker"
            );
        }
        Arc::new(move |event| {
            if let Err(error) = sender.try_send(event) {
                match error {
                    std::sync::mpsc::TrySendError::Full(event) => tracing::warn!(
                        queue = "metrics-fact-producer",
                        capacity = 2048,
                        event_kind = lifecycle_event_kind(&event),
                        "metrics lifecycle fact input queue is full; event dropped"
                    ),
                    std::sync::mpsc::TrySendError::Disconnected(event) => tracing::warn!(
                        queue = "metrics-fact-producer",
                        event_kind = lifecycle_event_kind(&event),
                        "metrics lifecycle fact worker is disconnected; event dropped"
                    ),
                }
            }
        })
    }

    pub fn with_metrics_collection_enabled(mut self, enabled: bool) -> Self {
        self.metrics_collection_enabled = enabled;
        self
    }

    pub fn metrics_collection_enabled(&self) -> bool {
        self.metrics_collection_enabled
    }

    fn metrics_task_origin(&self) -> observability::MetricsTaskOrigin {
        if self.scheduled_task_context.is_some() {
            observability::MetricsTaskOrigin::Scheduled
        } else {
            observability::MetricsTaskOrigin::User
        }
    }

    fn metrics_execution_trigger(&self) -> Option<observability::MetricsExecutionTrigger> {
        use crate::scheduler::{RepeatPreset, ScheduleKind};
        use observability::{MetricsExecutionTrigger as Trigger, MetricsRepeatKind};

        let Some(context) = self.scheduled_task_context.as_ref() else {
            return None;
        };
        let schedule = context.schedule.as_ref()?;
        let common = || {
            (
                context.scheduled_task_id.clone(),
                context.occurrence_id.clone(),
                context
                    .automatic
                    .as_ref()
                    .map(|automatic| automatic.scheduled_at.to_rfc3339())
                    .unwrap_or_else(|| context.accepted_at.clone()),
            )
        };
        Some(match &schedule.kind {
            ScheduleKind::At { timezone, .. } => {
                let (scheduled_task_id, scheduled_occurrence_id, scheduled_at) = common();
                Trigger::Once {
                    scheduled_task_id,
                    scheduled_occurrence_id,
                    scheduled_at,
                    timezone: timezone.clone(),
                }
            }
            ScheduleKind::Every {
                every,
                anchor_at,
                timezone,
            } => {
                let (scheduled_task_id, scheduled_occurrence_id, scheduled_at) = common();
                Trigger::Repeat {
                    scheduled_task_id,
                    scheduled_occurrence_id,
                    scheduled_at,
                    timezone: timezone.clone(),
                    repeat_kind: MetricsRepeatKind::Interval,
                    value: Some(every.value),
                    unit: Some(format!("{:?}", every.unit).to_ascii_lowercase()),
                    anchor_at: Some(anchor_at.to_rfc3339()),
                    hour: None,
                    minute: None,
                    weekdays: Vec::new(),
                }
            }
            ScheduleKind::Repeat {
                preset,
                hour,
                minute,
                timezone,
            } => {
                let (repeat_kind, weekdays) = match preset {
                    RepeatPreset::Hourly => (MetricsRepeatKind::Hourly, Vec::new()),
                    RepeatPreset::Daily => (MetricsRepeatKind::Daily, Vec::new()),
                    RepeatPreset::Weekdays => (MetricsRepeatKind::Weekdays, Vec::new()),
                    RepeatPreset::Weekly { weekdays } => (
                        MetricsRepeatKind::Weekly,
                        weekdays
                            .iter()
                            .map(|weekday| weekday.to_string().to_ascii_lowercase())
                            .collect(),
                    ),
                };
                let (scheduled_task_id, scheduled_occurrence_id, scheduled_at) = common();
                Trigger::Repeat {
                    scheduled_task_id,
                    scheduled_occurrence_id,
                    scheduled_at,
                    timezone: timezone.clone(),
                    repeat_kind,
                    value: None,
                    unit: None,
                    anchor_at: None,
                    hour: Some(*hour),
                    minute: Some(*minute),
                    weekdays,
                }
            }
            ScheduleKind::Cron {
                expression,
                timezone,
            } => {
                let (scheduled_task_id, scheduled_occurrence_id, scheduled_at) = common();
                Trigger::Cron {
                    scheduled_task_id,
                    scheduled_occurrence_id,
                    scheduled_at,
                    timezone: timezone.clone(),
                    expression: expression.clone(),
                }
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pending_metrics_fact(
        &self,
        task_id: &str,
        task_uuid: String,
        run_id: String,
        round_id: String,
        event_type: observability::LifecycleEventType,
        occurred_at: String,
        session_mode: observability::MetricsSessionMode,
        subject: observability::MetricsSubject,
    ) -> observability::PendingMetricsFact {
        let mut fact = observability::PendingMetricsFact::new(
            observability::TaskMetricsKey {
                project_id: self.paths.project_id.clone(),
                execution_id: task_uuid,
            },
            event_type,
            occurred_at,
            std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .unwrap_or_default(),
            self.paths.repo_root.to_string(),
            session_mode,
            subject,
            observability::MetricsRuntimeLocator { run_id, round_id },
            self.metrics_task_origin(),
            self.metrics_execution_trigger(),
        );
        fact.payload.task_title = self.task_show(task_id).ok().and_then(|task| task.title);
        fact
    }

    pub fn begin_metrics_turn(&self, attempt_key: String, turn: ActiveMetricTurn) {
        if self.metrics_collection_enabled {
            self.active_metric_turns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(attempt_key, turn);
        }
    }

    pub fn active_metrics_turn(&self, attempt_key: &str) -> Option<ActiveMetricTurn> {
        self.active_metric_turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(attempt_key)
            .cloned()
    }

    pub fn end_metrics_turn(&self, attempt_key: &str) {
        self.active_metric_turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(attempt_key);
    }

    pub fn direct_usage_baseline(attempt_dir: Option<&camino::Utf8Path>) -> u64 {
        let Some(attempt_dir) = attempt_dir else {
            return 0;
        };
        crate::acp::usage::read_prompt_usage_segments(attempt_dir)
            .last()
            .map(|segment| segment.turn_seq)
            .unwrap_or(0)
    }

    pub fn direct_usage_segments_after(
        attempt_dir: Option<&camino::Utf8Path>,
        baseline_turn_seq: u64,
    ) -> Vec<crate::acp::usage::AcpPromptUsageSegment> {
        let Some(attempt_dir) = attempt_dir else {
            return Vec::new();
        };
        crate::acp::usage::read_prompt_usage_segments(attempt_dir)
            .into_iter()
            .filter(|segment| segment.turn_seq > baseline_turn_seq)
            .collect()
    }

    pub fn direct_model_usages_from_segments(
        segments: &[crate::acp::usage::AcpPromptUsageSegment],
        fallback_provider: Option<&str>,
        fallback_model: Option<&str>,
    ) -> Vec<observability::ModelUsage> {
        segments
            .iter()
            .filter_map(|segment| {
                let provider = segment.provider.as_deref().or(fallback_provider)?;
                let model = segment.model.as_deref().or(fallback_model)?;
                Some(observability::ModelUsage {
                    provider: provider.to_string(),
                    model: model.to_string(),
                    usage: observability::TokenUsage {
                        input_tokens: segment.usage.input_tokens,
                        output_tokens: segment.usage.output_tokens,
                        cache_read_tokens: segment.usage.cached_read_tokens,
                        total_tokens: segment.usage.effective_total_tokens(),
                    },
                    acp_session_elapsed_ms: segment.elapsed_ms,
                })
            })
            .collect()
    }

    /// Returns true when the run's current node is an AI-DYNAMIC node (AUTO mode).
    fn is_auto_run(&self, task_id: &str, run_id: &str) -> bool {
        let Ok(run) = self.run_status(task_id, run_id) else {
            return false;
        };
        run.current_round
            .as_deref()
            .zip(run.current_node.as_deref())
            .zip(run.current_attempt.as_deref())
            .and_then(|((round_id, node_id), attempt_id)| {
                read_json::<NodeState>(
                    &self
                        .paths
                        .node_file(task_id, run_id, round_id, node_id, attempt_id),
                )
                .ok()
            })
            .is_some_and(|node| node.node_type.owns_branch_graph())
    }

    fn emit_derived_metrics_fact(&self, event: &RuntimeLifecycleEvent) {
        match event {
            RuntimeLifecycleEvent::DirectTurnLifecycle(event) => {
                self.emit_derived_direct_turn_metrics_fact(event)
            }
            RuntimeLifecycleEvent::MetricsInterventionSource(event) => {
                self.emit_derived_intervention_metrics_fact(event)
            }
            _ => self.emit_derived_node_metrics_fact(event),
        }
    }

    fn emit_derived_direct_turn_metrics_fact(&self, event: &DirectTurnLifecycleEvent) {
        use observability::{
            ExecutionOutcome, LifecycleEventType, LifecycleTiming, MetricsSessionMode,
            MetricsSubject, MetricsTransition, TerminalReason, TokenUsage,
        };

        if !self.metrics_collection_enabled() {
            return;
        }
        let mut scoped_app = self.clone_for_background();
        scoped_app.paths = GoldBandPaths::new(Utf8PathBuf::from(&event.repo_root));
        if scoped_app.paths.project_id != event.project_id {
            tracing::warn!(
                code = "METRICS_PROJECT_ID_MISMATCH",
                expected_project_id = %event.project_id,
                actual_project_id = %scoped_app.paths.project_id,
                task_id = %event.context.task_id,
                "Direct metrics event workspace identity changed; event dropped"
            );
            return;
        }
        if direct_conversation_agent_label(&scoped_app, &event.context.task_id).is_none() {
            tracing::warn!(
                code = "METRICS_DIRECT_IDENTITY_MISSING",
                project_id = %event.project_id,
                task_id = %event.context.task_id,
                "Direct metrics event has no durable Direct conversation identity; event dropped"
            );
            return;
        }
        if event.turn_id.trim().is_empty() {
            tracing::warn!(
                code = "METRICS_DIRECT_TURN_ID_MISSING",
                task_id = %event.context.task_id,
                run_id = %event.context.run_id,
                "Direct metrics event has no turn identity; event dropped"
            );
            return;
        }
        let Ok(task) = scoped_app.task_show(&event.context.task_id) else {
            tracing::warn!(
                code = "METRICS_TASK_STATE_MISSING",
                task_id = %event.context.task_id,
                "Direct metrics task state is unavailable; event dropped"
            );
            return;
        };
        let Some(task_uuid) = task.uuid.clone() else {
            tracing::warn!(
                code = "METRICS_TASK_UUID_MISSING",
                task_id = %event.context.task_id,
                "Direct metrics task has no canonical UUID; event dropped"
            );
            return;
        };
        let attempt_dir = scoped_app.paths.attempt_dir(
            &event.context.task_id,
            &event.context.run_id,
            &event.context.round_id,
            &event.context.node_id,
            &event.context.attempt_id,
        );
        let attempt_path = scoped_app
            .paths
            .run_dir(&event.context.task_id, &event.context.run_id)
            .join("observability")
            .join(&task_uuid)
            .join(&task_uuid)
            .join(observability::OBSERVABILITY_SNAPSHOT_FILE);
        let attempt_key = format!("direct:{task_uuid}");
        let active_turn = match &event.transition {
            DirectTurnLifecycleTransition::Started => {
                if let Some(active) = scoped_app.active_metrics_turn(&attempt_key) {
                    let code = if active.turn_id == event.turn_id {
                        "METRICS_DIRECT_TURN_DUPLICATE_START"
                    } else {
                        "METRICS_DIRECT_TURN_OVERLAP"
                    };
                    tracing::warn!(
                        code,
                        task_id = %event.context.task_id,
                        run_id = %event.context.run_id,
                        active_turn_id = %active.turn_id,
                        event_turn_id = %event.turn_id,
                        "Direct metrics turn start was not applied"
                    );
                    return;
                }
                let usage_baseline = Self::direct_usage_baseline(Some(attempt_dir.as_path()));
                let turn = ActiveMetricTurn::new(
                    event.turn_id.clone(),
                    task_uuid.clone(),
                    task_uuid.clone(),
                    1,
                    usage_baseline,
                );
                scoped_app.begin_metrics_turn(attempt_key.clone(), turn.clone());
                turn
            }
            DirectTurnLifecycleTransition::Finished { .. } => {
                let Some(active) = scoped_app.active_metrics_turn(&attempt_key) else {
                    tracing::warn!(
                        code = "METRICS_DIRECT_TURN_START_MISSING",
                        task_id = %event.context.task_id,
                        run_id = %event.context.run_id,
                        turn_id = %event.turn_id,
                        "Direct metrics terminal event has no accepted start; event dropped"
                    );
                    return;
                };
                if active.turn_id != event.turn_id {
                    tracing::warn!(
                        code = "METRICS_DIRECT_TURN_ID_MISMATCH",
                        task_id = %event.context.task_id,
                        run_id = %event.context.run_id,
                        active_turn_id = %active.turn_id,
                        event_turn_id = %event.turn_id,
                        "Direct metrics terminal event does not match the active turn; event dropped"
                    );
                    return;
                }
                active
            }
        };
        let provider = scoped_app.acp_turn_provider_id(&event.context);
        let model = crate::acp::events::read_attempt_session_model_name(
            &attempt_dir.join("acp.session.json"),
        );
        let terminal_outcome = match event.transition {
            DirectTurnLifecycleTransition::Started => None,
            DirectTurnLifecycleTransition::Finished { outcome } => Some(outcome),
        };
        let previous_terminal = scoped_app.direct_terminal_metrics_fact(&event.context, &task_uuid);
        let attempt_state =
            scoped_app.update_observability_state(&active_turn.attempt_id, attempt_path, |state| {
                if terminal_outcome.is_none() {
                    state.record_started_at(
                        previous_terminal
                            .as_ref()
                            .and_then(|fact| fact.payload.timing.as_ref())
                            .map(|timing| timing.started_at.clone())
                            .unwrap_or_else(|| event.occurred_at.clone()),
                    );
                    return;
                }
                let segments = Self::direct_usage_segments_after(Some(attempt_dir.as_path()), 0);
                state.replace_model_usages(Self::direct_model_usages_from_segments(
                    &segments,
                    provider.as_deref(),
                    model.as_deref(),
                ));
                if segments.is_empty()
                    && let (Some(provider), Some(model)) = (provider.as_ref(), model.as_ref())
                {
                    let usage = crate::acp::events::read_attempt_metrics(
                        &attempt_dir.join("acp.session.json"),
                    );
                    state.record_cumulative_model_usage(
                        provider.clone(),
                        model.clone(),
                        TokenUsage {
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                            cache_read_tokens: usage.cache_read_tokens,
                            total_tokens: usage.total_tokens,
                        },
                        usage.elapsed_ms,
                    );
                }
            });
        let event_type = if terminal_outcome.is_some() {
            LifecycleEventType::ExecutionCompleted
        } else {
            LifecycleEventType::ExecutionStarted
        };
        let mut fact = scoped_app.pending_metrics_fact(
            &event.context.task_id,
            task_uuid,
            event.context.run_id.clone(),
            event.context.round_id.clone(),
            event_type,
            event.occurred_at.clone(),
            MetricsSessionMode::Direct,
            MetricsSubject::DirectTurn {
                attempt_id: active_turn.attempt_id.clone(),
                attempt_index: active_turn.attempt_index,
            },
        );
        fact.fact_id = format!(
            "direct-turn:{}:{}",
            event.turn_id,
            if terminal_outcome.is_some() {
                "completed"
            } else {
                "started"
            }
        );
        fact.payload.task_title = task.title;
        fact.payload.provider = provider;
        fact.payload.model = model;
        if event.turn_id != INITIAL_DIRECT_TURN_ID {
            fact.transition = MetricsTransition::FollowUps {
                action_ids: vec![event.turn_id.clone()],
            };
        }
        if let Some(outcome) = terminal_outcome {
            fact.payload.outcome = Some(match outcome {
                AcpTurnOutcome::Completed => ExecutionOutcome::Completed,
                AcpTurnOutcome::Failed => ExecutionOutcome::Failed,
                AcpTurnOutcome::Cancelled => ExecutionOutcome::Cancelled,
            });
            fact.payload.terminal_reason = Some(match outcome {
                AcpTurnOutcome::Completed => TerminalReason::Completed,
                AcpTurnOutcome::Failed => TerminalReason::ProviderError,
                AcpTurnOutcome::Cancelled => TerminalReason::UserCancelled,
            });
            let usages = attempt_state.model_usages();
            let elapsed_sum = usages
                .iter()
                .filter_map(|usage| usage.acp_session_elapsed_ms)
                .fold(None, |total, value| {
                    Some(total.unwrap_or(0u64).saturating_add(value))
                });
            let sum = |get: fn(&observability::TokenUsage) -> Option<u64>| {
                usages
                    .iter()
                    .filter_map(|usage| get(&usage.usage))
                    .fold(None, |total, value| {
                        Some(total.unwrap_or(0u64).saturating_add(value))
                    })
            };
            if !usages.is_empty() {
                fact.payload.usage = Some(TokenUsage {
                    input_tokens: sum(|usage| usage.input_tokens),
                    output_tokens: sum(|usage| usage.output_tokens),
                    cache_read_tokens: sum(|usage| usage.cache_read_tokens),
                    total_tokens: sum(|usage| usage.total_tokens),
                });
                fact.payload.model_usages = Some(usages);
            }
            fact.payload.timing = Some(LifecycleTiming {
                started_at: attempt_state
                    .started_at
                    .clone()
                    .unwrap_or_else(|| event.occurred_at.clone()),
                ended_at: Some(event.occurred_at.clone()),
                acp_session_elapsed_ms: elapsed_sum,
            });
        }
        if terminal_outcome.is_some() {
            let path =
                scoped_app.direct_terminal_metrics_path(&event.context, &active_turn.execution_id);
            if let Err(error) = write_json(&path, &fact) {
                tracing::warn!(code = "METRICS_DIRECT_SNAPSHOT_WRITE_FAILED", %error);
            }
            scoped_app.release_observability_state(&active_turn.execution_id);
            scoped_app.end_metrics_turn(&attempt_key);
        }
        scoped_app.emit_lifecycle_event(RuntimeLifecycleEvent::PendingMetricsFact(fact));
    }

    fn emit_derived_intervention_metrics_fact(&self, event: &MetricsInterventionSourceEvent) {
        if !self.metrics_collection_enabled() {
            return;
        }
        let mut scoped_app = self.clone_for_background();
        scoped_app.paths = GoldBandPaths::new(Utf8PathBuf::from(&event.repo_root));
        let Ok(run) = scoped_app.run_status(&event.context.task_id, &event.context.run_id) else {
            return;
        };
        let (Some(task_uuid), Some(run_uuid)) = (run.task_uuid.clone(), run.uuid.clone()) else {
            return;
        };
        let is_direct =
            direct_conversation_agent_label(&scoped_app, &event.context.task_id).is_some();
        let is_auto = !is_direct && event.context.outer_node_id.is_some();
        let subject = if is_direct {
            observability::MetricsSubject::DirectTurn {
                attempt_id: task_uuid.clone(),
                attempt_index: 1,
            }
        } else {
            let Some(subject) =
                scoped_app.intervention_metrics_subject(&event.context, &run_uuid, is_auto)
            else {
                tracing::warn!(
                    code = "METRICS_ACTIVE_ATTEMPT_MISSING",
                    task_id = %event.context.task_id,
                    run_id = %event.context.run_id,
                    "intervention has no canonical metrics attempt"
                );
                return;
            };
            subject
        };
        let session_mode = if is_direct {
            observability::MetricsSessionMode::Direct
        } else if is_auto {
            observability::MetricsSessionMode::Auto
        } else {
            observability::MetricsSessionMode::Workflow
        };
        let mut fact = scoped_app.pending_metrics_fact(
            &event.context.task_id,
            task_uuid.clone(),
            event.context.run_id.clone(),
            event.context.round_id.clone(),
            observability::LifecycleEventType::InterventionRequested,
            event.occurred_at.clone(),
            session_mode,
            subject,
        );
        fact.payload.intervention_kind = Some(match event.kind {
            RuntimeInterventionKind::RuntimeResumeRequired => return,
            RuntimeInterventionKind::PermissionRequested => {
                observability::MetricsInterventionKind::Permission
            }
            RuntimeInterventionKind::ElicitationRequested => {
                observability::MetricsInterventionKind::Elicitation
            }
            RuntimeInterventionKind::ManualDecisionRequired => {
                observability::MetricsInterventionKind::ManualDecision
            }
            RuntimeInterventionKind::RuntimeAbnormal => {
                observability::MetricsInterventionKind::RuntimeAbnormal
            }
            RuntimeInterventionKind::ErrorBlocked => {
                observability::MetricsInterventionKind::ErrorBlocked
            }
            RuntimeInterventionKind::ProcessInterrupted => {
                observability::MetricsInterventionKind::ProcessInterrupted
            }
        });
        fact.transition = match event.kind {
            RuntimeInterventionKind::PermissionRequested => {
                observability::MetricsTransition::PermissionRequested {
                    request_id: event.request_id.clone(),
                }
            }
            RuntimeInterventionKind::ElicitationRequested => {
                observability::MetricsTransition::ElicitationRequested {
                    request_id: event.request_id.clone(),
                }
            }
            _ => observability::MetricsTransition::None,
        };
        scoped_app.emit_lifecycle_event(RuntimeLifecycleEvent::PendingMetricsFact(fact));
        if is_direct {
            scoped_app.supplement_direct_metrics(
                &event.context,
                &task_uuid,
                &format!("{:?}:{}", event.kind, event.request_id),
                &event.occurred_at,
            );
        }
    }

    fn direct_terminal_metrics_path(
        &self,
        context: &AcpLiveEventContext,
        task_uuid: &str,
    ) -> Utf8PathBuf {
        self.paths
            .run_dir(&context.task_id, &context.run_id)
            .join("observability")
            .join(task_uuid)
            .join("direct-terminal-fact.json")
    }

    fn direct_terminal_metrics_fact(
        &self,
        context: &AcpLiveEventContext,
        task_uuid: &str,
    ) -> Option<observability::PendingMetricsFact> {
        read_json(&self.direct_terminal_metrics_path(context, task_uuid)).ok()
    }

    /// A reporting checkpoint is not an ACP Finished event. Preserve the last
    /// actual prompt outcome/timing; the collector adds current task counters.
    fn supplement_direct_metrics(
        &self,
        context: &AcpLiveEventContext,
        task_uuid: &str,
        source_id: &str,
        occurred_at: &str,
    ) {
        if self
            .active_metrics_turn(&format!("direct:{task_uuid}"))
            .is_some()
        {
            return;
        }
        let Some(mut fact) = self.direct_terminal_metrics_fact(context, task_uuid) else {
            return;
        };
        fact.fact_id = format!("direct-background:{}:{source_id}", fact.fact_id);
        fact.occurred_at = occurred_at.to_owned();
        fact.transition = observability::MetricsTransition::None;
        self.emit_lifecycle_event(RuntimeLifecycleEvent::PendingMetricsFact(fact));
    }

    fn intervention_metrics_subject(
        &self,
        context: &AcpLiveEventContext,
        run_uuid: &str,
        is_auto: bool,
    ) -> Option<observability::MetricsSubject> {
        let round_index = read_json::<RoundState>(&self.paths.round_file(
            &context.task_id,
            &context.run_id,
            &context.round_id,
        ))
        .ok()
        .map(|round| round.index)?;
        if is_auto {
            let (Some(outer_node_id), Some(outer_attempt_id)) = (
                context.outer_node_id.as_deref(),
                context.outer_attempt_id.as_deref(),
            ) else {
                return None;
            };
            let graph =
                read_json::<crate::dynamic::DynamicGraphState>(&self.paths.dynamic_graph_file(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    outer_node_id,
                    outer_attempt_id,
                ))
                .ok()?;
            let dynamic_node = graph.nodes.iter().find(|node| node.id == context.node_id)?;
            let node_id = dynamic_node.uuid.clone()?;
            let attempt_id = observability::derive_attempt_id(&node_id, &context.attempt_id)?;
            let attempt_index = observability::attempt_index_from_local_id(&context.attempt_id)?;
            return Some(observability::MetricsSubject::AutoUnitAttempt {
                node_id,
                attempt_id,
                attempt_index,
                round_index,
                role_name: dynamic_node.title.clone(),
                unit_kind: match dynamic_node.kind {
                    crate::dynamic::DynamicNodeKind::Worker => observability::UnitKind::Worker,
                    crate::dynamic::DynamicNodeKind::WorkflowInvocation => {
                        observability::UnitKind::WorkflowInvocation
                    }
                    crate::dynamic::DynamicNodeKind::Merge => observability::UnitKind::Merge,
                    crate::dynamic::DynamicNodeKind::Acceptance => {
                        observability::UnitKind::Acceptance
                    }
                },
            });
        }
        let node = read_json::<NodeState>(&self.paths.node_file(
            &context.task_id,
            &context.run_id,
            &context.round_id,
            &context.node_id,
            &context.attempt_id,
        ))
        .ok()?;
        let attempt_index = observability::attempt_index_from_local_id(&node.attempt_id)?;
        let attempt_id = node.uuid.clone()?;
        let node_id = observability::derive_execution_id(
            run_uuid,
            &format!("round:{round_index}:node:{}", node.node_id),
        )
        .unwrap_or_else(|| attempt_id.clone());
        Some(observability::MetricsSubject::WorkflowNodeAttempt {
            node_id,
            attempt_id,
            attempt_index,
            round_index,
            role_name: Self::node_intervention_role_name(&node),
        })
    }

    pub fn intervention_node_label(&self, context: &AcpLiveEventContext) -> String {
        if let Some(agent_label) = direct_conversation_agent_label(self, &context.task_id) {
            return agent_label;
        }
        if let (Some(outer_node_id), Some(outer_attempt_id)) = (
            context.outer_node_id.as_deref(),
            context.outer_attempt_id.as_deref(),
        ) {
            if let Ok(node) =
                read_json::<crate::dynamic::DynamicNodeState>(&self.paths.dynamic_node_file(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    outer_node_id,
                    outer_attempt_id,
                    &context.node_id,
                ))
            {
                let title = node.title.trim();
                if !title.is_empty() {
                    return title.to_string();
                }
            }
            if let Ok(graph) =
                read_json::<crate::dynamic::DynamicGraphState>(&self.paths.dynamic_graph_file(
                    &context.task_id,
                    &context.run_id,
                    &context.round_id,
                    outer_node_id,
                    outer_attempt_id,
                ))
                && let Some(node) = graph.nodes.iter().find(|node| node.id == context.node_id)
            {
                let title = node.title.trim();
                if !title.is_empty() {
                    return title.to_string();
                }
            }
            return context.node_id.clone();
        }
        read_json::<NodeState>(&self.paths.node_file(
            &context.task_id,
            &context.run_id,
            &context.round_id,
            &context.node_id,
            &context.attempt_id,
        ))
        .map(|node| Self::node_intervention_role_name(&node))
        .unwrap_or_else(|_| context.node_id.clone())
    }

    pub(crate) fn node_intervention_role_name(node: &NodeState) -> String {
        node.resolved_config
            .get("profileName")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                node.resolved_config
                    .get("profile")
                    .and_then(|value| value.as_str())
            })
            .unwrap_or_else(|| node.node_id.as_str())
            .to_string()
    }

    pub fn acp_turn_provider_id(&self, context: &AcpLiveEventContext) -> Option<String> {
        if let (Some(outer_node_id), Some(outer_attempt_id)) = (
            context.outer_node_id.as_deref(),
            context.outer_attempt_id.as_deref(),
        ) {
            return read_json::<crate::dynamic::DynamicNodeState>(&self.paths.dynamic_node_file(
                &context.task_id,
                &context.run_id,
                &context.round_id,
                outer_node_id,
                outer_attempt_id,
                &context.node_id,
            ))
            .ok()
            .and_then(|node| node.provider);
        }
        read_json::<NodeState>(&self.paths.node_file(
            &context.task_id,
            &context.run_id,
            &context.round_id,
            &context.node_id,
            &context.attempt_id,
        ))
        .ok()
        .and_then(|node| {
            node.resolved_config
                .get("provider")
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
    }

    fn emit_derived_node_metrics_fact(&self, event: &RuntimeLifecycleEvent) {
        use observability::{
            ExecutionOutcome, LifecycleEventType, LifecycleTiming, MetricsSessionMode,
            MetricsSubject, MetricsTransition, ModelUsage, TerminalReason, TokenUsage, UnitKind,
        };
        let (
            event_type,
            task_id,
            run_id,
            round_id,
            task_uuid,
            run_uuid,
            node_uuid,
            logical_node_id,
            attempt_id,
            node_name,
            provider,
            model,
            started_at,
            ended_at,
            attempt_dir,
            outcome,
            round_index,
            child_run_id,
            dynamic_kind,
            repo_root,
        ) = match event {
            RuntimeLifecycleEvent::NodeStarted {
                task_id,
                run_id,
                round_id,
                task_uuid,
                run_uuid,
                node_uuid,
                node_id,
                attempt_id,
                node_name,
                agent_type,
                resolved_model,
                started_at,
                round_index,
                child_run_id,
                metrics_unit_kind,
                repo_root,
                ..
            } => (
                LifecycleEventType::ExecutionStarted,
                task_id.clone(),
                run_id.clone(),
                round_id.clone(),
                task_uuid.clone(),
                run_uuid.clone(),
                node_uuid.clone(),
                node_id.clone(),
                attempt_id.clone(),
                node_name.clone(),
                agent_type.clone(),
                resolved_model.clone(),
                started_at.clone(),
                None,
                None,
                None,
                *round_index,
                child_run_id.clone(),
                *metrics_unit_kind,
                repo_root.clone(),
            ),
            RuntimeLifecycleEvent::NodeCompleted {
                task_id,
                run_id,
                round_id,
                task_uuid,
                run_uuid,
                node_uuid,
                node_id,
                attempt_id,
                node_name,
                agent_type,
                resolved_model,
                started_at,
                finished_at,
                attempt_dir,
                outcome,
                round_index,
                child_run_id,
                metrics_unit_kind,
                repo_root,
                ..
            } => (
                LifecycleEventType::ExecutionCompleted,
                task_id.clone(),
                run_id.clone(),
                round_id.clone(),
                task_uuid.clone(),
                run_uuid.clone(),
                node_uuid.clone(),
                node_id.clone(),
                attempt_id.clone(),
                Some(node_name.clone()),
                agent_type.clone(),
                resolved_model.clone(),
                started_at.clone(),
                finished_at.clone(),
                Some(attempt_dir.clone()),
                Some(outcome.clone()),
                *round_index,
                child_run_id.clone(),
                *metrics_unit_kind,
                repo_root.clone(),
            ),
            _ => return,
        };
        let mut scoped_app = self.clone_for_background();
        scoped_app.paths = GoldBandPaths::new(Utf8PathBuf::from(repo_root));
        let (Some(task_uuid), Some(run_uuid), Some(node_uuid)) = (task_uuid, run_uuid, node_uuid)
        else {
            return;
        };
        if dynamic_kind.is_none()
            && direct_conversation_agent_label(&scoped_app, &task_id).is_some()
        {
            return;
        }
        // Skip AUTO wrapper nodes (not dynamic units) — they are implementation detail.
        if dynamic_kind.is_none() && scoped_app.is_auto_run(&task_id, &run_id) {
            return;
        }
        let (node_metrics_id, metrics_attempt_id) = if dynamic_kind.is_some() {
            let Some(metrics_attempt_id) =
                observability::derive_attempt_id(&node_uuid, &attempt_id)
            else {
                return;
            };
            (node_uuid.clone(), metrics_attempt_id)
        } else {
            let Some(round_index) = round_index else {
                return;
            };
            let logical = observability::derive_execution_id(
                &run_uuid,
                &format!("round:{round_index}:node:{logical_node_id}"),
            )
            .unwrap_or_else(|| node_uuid.clone());
            (logical, node_uuid.clone())
        };

        let Some(attempt_index) = observability::attempt_index_from_local_id(&attempt_id) else {
            return;
        };
        let snapshot_path = scoped_app
            .paths
            .run_dir(&task_id, &run_id)
            .join("observability")
            .join(&task_uuid)
            .join(&metrics_attempt_id)
            .join(observability::OBSERVABILITY_SNAPSHOT_FILE);
        let usage_snapshot = attempt_dir
            .as_ref()
            .map(|dir| {
                crate::acp::events::read_attempt_metrics(
                    &Utf8PathBuf::from(dir).join("acp.session.json"),
                )
            })
            .filter(|usage| {
                dynamic_kind != Some(crate::dynamic::DynamicNodeKind::WorkflowInvocation)
                    || usage.input_tokens.is_some()
                    || usage.output_tokens.is_some()
                    || usage.cache_read_tokens.is_some()
                    || usage.total_tokens.is_some()
                    || usage.elapsed_ms.is_some()
            });
        let usage_segments = attempt_dir
            .as_ref()
            .map(|dir| crate::acp::usage::read_prompt_usage_segments(Utf8Path::new(dir)))
            .unwrap_or_default();
        let metrics_model = attempt_dir
            .as_ref()
            .and_then(|dir| {
                crate::acp::events::read_attempt_session_model_name(
                    &Utf8PathBuf::from(dir).join("acp.session.json"),
                )
            })
            .or_else(|| model.clone());
        let state = scoped_app.update_observability_state(
            &metrics_attempt_id,
            snapshot_path.clone(),
            |state| {
                let mut recorded_segment = false;
                for segment in &usage_segments {
                    let (Some(segment_provider), Some(segment_model)) =
                        (segment.provider.as_ref(), segment.model.as_ref())
                    else {
                        continue;
                    };
                    state.record_model_usage(ModelUsage {
                        provider: segment_provider.clone(),
                        model: segment_model.clone(),
                        usage: TokenUsage {
                            input_tokens: segment.usage.input_tokens,
                            output_tokens: segment.usage.output_tokens,
                            cache_read_tokens: segment.usage.cached_read_tokens,
                            total_tokens: segment.usage.effective_total_tokens(),
                        },
                        acp_session_elapsed_ms: segment.elapsed_ms,
                    });
                    recorded_segment = true;
                }
                // Legacy attempts do not have provider/model captured per prompt.
                // Preserve their cumulative totals without inventing segments.
                if !recorded_segment
                    && let (Some(usage), Some(provider), Some(model)) =
                        (&usage_snapshot, provider.as_ref(), metrics_model.as_ref())
                {
                    state.record_cumulative_model_usage(
                        provider.clone(),
                        model.clone(),
                        TokenUsage {
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                            cache_read_tokens: usage.cache_read_tokens,
                            total_tokens: usage.total_tokens,
                        },
                        usage.elapsed_ms,
                    );
                }
            },
        );
        let role_name = node_name.unwrap_or_else(|| logical_node_id.clone());
        let Some(round_index) = round_index else {
            return;
        };
        let subject = if let Some(kind) = dynamic_kind {
            MetricsSubject::AutoUnitAttempt {
                node_id: node_metrics_id.clone(),
                attempt_id: metrics_attempt_id.clone(),
                attempt_index,
                round_index,
                role_name,
                unit_kind: match kind {
                    crate::dynamic::DynamicNodeKind::Worker => UnitKind::Worker,
                    crate::dynamic::DynamicNodeKind::WorkflowInvocation => {
                        UnitKind::WorkflowInvocation
                    }
                    crate::dynamic::DynamicNodeKind::Merge => UnitKind::Merge,
                    crate::dynamic::DynamicNodeKind::Acceptance => UnitKind::Acceptance,
                },
            }
        } else {
            MetricsSubject::WorkflowNodeAttempt {
                node_id: node_metrics_id.clone(),
                attempt_id: metrics_attempt_id.clone(),
                attempt_index,
                round_index,
                role_name,
            }
        };
        let session_mode = if dynamic_kind.is_some() {
            MetricsSessionMode::Auto
        } else {
            MetricsSessionMode::Workflow
        };
        let mut fact = scoped_app.pending_metrics_fact(
            &task_id,
            task_uuid.clone(),
            run_id.clone(),
            round_id.clone(),
            event_type,
            ended_at.clone().unwrap_or_else(|| started_at.clone()),
            session_mode,
            subject.clone(),
        );
        fact.fact_id = format!(
            "node-attempt:{metrics_attempt_id}:{}",
            match event_type {
                LifecycleEventType::ExecutionStarted => "started",
                LifecycleEventType::ExecutionCompleted => "completed",
                _ => "lifecycle",
            }
        );
        fact.payload.provider = provider;
        fact.payload.model = if event_type == LifecycleEventType::ExecutionStarted {
            None
        } else {
            metrics_model.clone()
        };
        fact.payload.child_run_id = child_run_id.and_then(|child_run_id| {
            read_json::<RunState>(&scoped_app.paths.run_file(&task_id, &child_run_id))
                .ok()
                .and_then(|run| run.uuid)
        });
        if let Some(outcome) = outcome {
            let success = outcome.eq_ignore_ascii_case("success");
            let killed = outcome.eq_ignore_ascii_case("killed");
            let invalid = outcome.eq_ignore_ascii_case("invalid");
            fact.payload.outcome = Some(if success {
                ExecutionOutcome::Success
            } else if killed {
                ExecutionOutcome::Killed
            } else {
                ExecutionOutcome::Failure
            });
            fact.payload.terminal_reason = Some(if success {
                TerminalReason::Completed
            } else if killed {
                TerminalReason::ProcessKilled
            } else if invalid {
                TerminalReason::ValidationError
            } else if dynamic_kind == Some(crate::dynamic::DynamicNodeKind::Acceptance) {
                TerminalReason::AcceptanceRejected
            } else {
                TerminalReason::ExecutionFailed
            });
            let usages = state.model_usages();
            let sum = |get: fn(&TokenUsage) -> Option<u64>| {
                usages
                    .iter()
                    .filter_map(|usage| get(&usage.usage))
                    .fold(None, |total, value| {
                        Some(total.unwrap_or(0u64).saturating_add(value))
                    })
            };
            if !usages.is_empty() {
                fact.payload.usage = Some(TokenUsage {
                    input_tokens: sum(|u| u.input_tokens),
                    output_tokens: sum(|u| u.output_tokens),
                    cache_read_tokens: sum(|u| u.cache_read_tokens),
                    total_tokens: sum(|u| u.total_tokens),
                });
                fact.payload.model_usages = Some(usages);
            }
            fact.payload.timing = Some(LifecycleTiming {
                started_at: started_at.clone(),
                ended_at: ended_at.clone(),
                acp_session_elapsed_ms: usage_snapshot.and_then(|usage| usage.elapsed_ms),
            });
        }
        if event_type == LifecycleEventType::ExecutionCompleted
            && let Some(attempt_dir) = attempt_dir.as_ref()
        {
            match metrics_follow_up_transition(Utf8Path::new(attempt_dir)) {
                Ok(transition) => fact.transition = transition,
                Err(error) => {
                    tracing::warn!(
                        diagnostic_code = "METRICS_FOLLOW_UP_PROJECTION_UNAVAILABLE",
                        task_id,
                        run_id,
                        round_id,
                        attempt_id = metrics_attempt_id,
                        error = %error,
                        "metrics follow-up projection unavailable"
                    );
                }
            }
        }
        let acceptance_passed = (dynamic_kind == Some(crate::dynamic::DynamicNodeKind::Acceptance)
            && event_type == LifecycleEventType::ExecutionCompleted)
            .then(|| fact.payload.outcome == Some(ExecutionOutcome::Success));
        self.lifecycle_bus
            .emit(RuntimeLifecycleEvent::PendingMetricsFact(fact));
        if let Some(passed) = acceptance_passed {
            let mut acceptance = scoped_app.pending_metrics_fact(
                &task_id,
                task_uuid,
                run_id,
                round_id,
                LifecycleEventType::AcceptanceCompleted,
                ended_at.unwrap_or_else(|| started_at.clone()),
                MetricsSessionMode::Auto,
                subject,
            );
            acceptance.fact_id = format!("acceptance:{metrics_attempt_id}");
            acceptance.transition = MetricsTransition::Acceptance {
                action_id: format!("acceptance:{metrics_attempt_id}"),
                passed,
            };
            self.lifecycle_bus
                .emit(RuntimeLifecycleEvent::PendingMetricsFact(acceptance));
        }
        if event_type == LifecycleEventType::ExecutionCompleted {
            scoped_app.release_observability_state(&metrics_attempt_id);
        }
    }

    pub fn update_observability_state(
        &self,
        execution_id: &str,
        snapshot_path: Utf8PathBuf,
        update: impl FnOnce(&mut observability::ExecutionObservabilityState),
    ) -> observability::ExecutionObservabilityState {
        let mut states = self
            .observability_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states.entry(execution_id.to_string()).or_default();
        update(state);
        let snapshot = state.clone();
        observability::persist_observability_snapshot_best_effort(snapshot_path, snapshot.clone());
        snapshot
    }

    pub fn release_observability_state(&self, execution_id: &str) {
        self.observability_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(execution_id);
    }

    pub fn record_metrics_resume_cause(
        &self,
        task_id: &str,
        run_id: &str,
        cause: observability::ResumeCause,
    ) {
        if !self.metrics_collection_enabled() {
            return;
        }
        let Ok(run) = self.run_status(task_id, run_id) else {
            return;
        };
        let Some(task_uuid) = run.task_uuid.clone() else {
            return;
        };
        let path = self
            .paths
            .run_dir(task_id, run_id)
            .join("observability")
            .join(&task_uuid)
            .join(observability::OBSERVABILITY_SNAPSHOT_FILE);
        self.update_observability_state(&task_uuid, path, |state| {
            state.set_pending_resume_cause(cause);
        });
    }

    pub fn clear_metrics_resume_cause(
        &self,
        task_id: &str,
        run_id: &str,
        expected: observability::ResumeCause,
    ) {
        if !self.metrics_collection_enabled() {
            return;
        }
        let Ok(run) = self.run_status(task_id, run_id) else {
            return;
        };
        let Some(task_uuid) = run.task_uuid.clone() else {
            return;
        };
        let path = self
            .paths
            .run_dir(task_id, run_id)
            .join("observability")
            .join(&task_uuid)
            .join(observability::OBSERVABILITY_SNAPSHOT_FILE);
        self.update_observability_state(&task_uuid, path, |state| {
            state.clear_pending_resume_cause(expected);
        });
    }

    /// Settings on disk are authoritative for both manual Git and new desktop tasks.
    /// Do not publish this preference through a per-host RuntimeConfig snapshot.
    pub fn commit_source_marker_enabled(&self) -> Result<bool> {
        Ok(self.load_settings()?.commit_source_marker_enabled)
    }

    pub fn set_commit_source_marker_enabled(&self, enabled: bool) -> Result<()> {
        let mut settings = self.load_settings()?;
        settings.commit_source_marker_enabled = enabled;
        self.save_settings(&settings)
    }

    pub fn load_settings(&self) -> Result<SettingsConfig> {
        load_settings_file(&self.paths.user_settings_file())
    }

    pub fn save_settings(&self, settings: &SettingsConfig) -> Result<()> {
        crate::storage::save_settings_file(&self.paths.user_settings_file(), settings).map(|_| ())
    }

    /// 读取全局 `state.json`（只读路径，任意调用）。
    ///
    /// **写入协议**：所有读改写（RMW）必须经 [`Self::with_state`]（唯一事务边界）。
    /// `save_state` 为 `pub(crate)` 即为结构性约束：crate 外（desktop 层）无法绕过 `with_state`
    /// 裸 `load → save`，杜绝并发 lost-update（后写覆盖前写的 pinned/preferences/远程来源 checkpoint）。
    pub fn load_state(&self) -> Result<StateConfig> {
        let path = self.paths.user_state_file();
        if !path.exists() {
            return Ok(StateConfig::default());
        }
        read_json(&path)
    }

    /// Roots that can back a workspace file reference. The current project uses
    /// this app's repo root. Other registered conversation workspaces come from
    /// global state. Missing or unreadable state still leaves the current root.
    /// Workspace-file roots for a prompt. The current project resolves
    /// against `session_root`, the directory the receiving session works in.
    pub fn prompt_workspace_roots(
        &self,
        session_root: &Utf8Path,
    ) -> Vec<crate::provider::PromptWorkspaceRoot> {
        let registered = self
            .load_state()
            .map(|state| {
                state
                    .conversation_workspaces
                    .into_iter()
                    .map(|workspace| {
                        (
                            workspace.project_id,
                            std::path::PathBuf::from(workspace.workspace_path),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut roots = crate::provider::prompt_workspace_roots(
            &self.paths.project_id,
            session_root.as_std_path(),
            &registered,
        );
        if let Some(root) = roots
            .iter_mut()
            .find(|root| root.project_id == self.paths.project_id)
        {
            root.paths = Some(self.paths.clone());
        }
        roots
    }

    pub fn attempt_session_workspace_dir(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        dynamic: Option<(&str, &str, &str)>,
    ) -> Result<Utf8PathBuf> {
        self::orchestrator::attempt_session_workspace_dir(self, task_id, run_id, round_id, dynamic)
    }

    /// 落盘 `state.json`（底层单次原子写入，临时文件替换）。
    ///
    /// `pub(crate)`：仅供 [`Self::with_state`] 事务边界与 crate 内测试 seeding 使用；
    /// 跨 crate 的整文件 RMW 必须走 [`Self::with_state`]（同一把锁串行），否则与并发写者相互覆盖。
    pub(crate) fn save_state(&self, state: &StateConfig) -> Result<()> {
        write_json(&self.paths.user_state_file(), state)
    }

    /// 取本 `state.json` 文件的 RMW 串行锁（按规范化后的 `user_state_file()` 路径归属）。
    ///
    /// 锁身份 = 实际文件路径而非 `repo_root`：`user_state_file()` 是**全局**文件（与 repo_root 无关），
    /// 不同 repo_root 的 App 实例（home repo / 各 workspace-bound App）共享同一份 state.json，
    /// 按 repo_root 分片会使它们落在不同分片上互不互斥（锁身份边界错误）。
    fn state_config_lock(&self) -> &'static Mutex<()> {
        let mut hasher = DefaultHasher::new();
        normalize_workspace_path(&self.paths.user_state_file()).hash(&mut hasher);
        let shard = hasher.finish() as usize % STATE_CONFIG_LOCK_SHARDS;
        &STATE_CONFIG_LOCKS.get_or_init(|| {
            (0..STATE_CONFIG_LOCK_SHARDS)
                .map(|_| Mutex::new(()))
                .collect()
        })[shard]
    }

    /// 原子 read-modify-write `StateConfig`（**唯一**写入事务边界，按 state.json 文件路径串行）。
    ///
    /// 持锁期间 `load → update(&mut state) → 若 dirty 则 save`。锁只覆盖文件 RMW，
    /// **不含网络/长计算**（state-integrity §6 最小临界区）；`update` 为同步闭包，天然排除 async 网络。
    /// 同一份 `state.json` 的所有写者（pin/preference/workspace 等用户操作与远程来源后台收尾）
    /// 经同一把锁串行，杜绝「两写者各 load v0、各自 save、后写覆盖前写」。
    ///
    /// `update` 返回 `(dirty, value)`：
    /// - `dirty`：是否实际改动。`false` → 跳过 save（热路径如 bridge `NodeCompleted` 在 session
    ///   未变时不落盘）。
    /// - `value`：从变更后（或未变更）的 state 计算的任意回传值（如 sidebar bootstrap VM），
    ///   供调用方直接使用，避免二次 `load_state` 与窗口期不一致。
    pub fn with_state<T, F>(&self, update: F) -> Result<T>
    where
        F: FnOnce(&mut StateConfig) -> (bool, T),
    {
        let _guard = self.state_config_lock().lock().unwrap();
        let mut state = self.load_state()?;
        let (dirty, value) = update(&mut state);
        if dirty {
            self.save_state(&state)?;
        }
        Ok(value)
    }

    pub fn set_user_desktop_appearance(
        &self,
        appearance: AppearancePreference,
    ) -> Result<SettingsConfig> {
        let mut settings = self.load_settings()?;
        settings.appearance = Some(appearance);
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn set_user_desktop_personalization(
        &self,
        personalization: PersonalizationPreference,
    ) -> Result<SettingsConfig> {
        let mut settings = self.load_settings()?;
        settings.personalization = Some(personalization.normalized());
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn set_user_desktop_language(&self, language: DesktopLanguage) -> Result<SettingsConfig> {
        let mut settings = self.load_settings()?;
        settings.desktop_language = Some(language);
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn set_user_desktop_preferences(
        &self,
        appearance: AppearancePreference,
        personalization: PersonalizationPreference,
        language: DesktopLanguage,
        use_local_claude: bool,
        verbose_logging: bool,
        browser: crate::config::BrowserPreferences,
    ) -> Result<SettingsConfig> {
        let mut settings = self.load_settings()?;
        settings.appearance = Some(appearance);
        settings.personalization = Some(personalization.normalized());
        settings.desktop_language = Some(language);
        settings.use_local_claude = Some(use_local_claude);
        settings.browser = browser;
        settings.log_level = Some(if verbose_logging {
            RuntimeLogLevel::Debug
        } else {
            RuntimeLogLevel::Info
        });
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn set_user_desktop_updater_url_override(
        &self,
        override_url: Option<String>,
    ) -> Result<SettingsConfig> {
        let mut settings = self.load_settings()?;
        settings.desktop_updater_url_override = override_url;
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn set_user_desktop_updater_last_checked_at(
        &self,
        checked_at: Option<String>,
    ) -> Result<StateConfig> {
        self.with_state(|state| {
            state.desktop_updater_last_checked_at = checked_at;
            (true, state.clone())
        })
    }

    pub fn set_user_desktop_update_badges(
        &self,
        update_badges: DesktopUpdateBadgeState,
    ) -> Result<StateConfig> {
        self.with_state(|state| {
            state.desktop_update_badges = update_badges;
            (true, state.clone())
        })
    }

    pub fn set_user_desktop_available_update(
        &self,
        available_update: Option<DesktopAvailableUpdate>,
    ) -> Result<StateConfig> {
        self.with_state(|state| {
            state.desktop_available_update = available_update;
            (true, state.clone())
        })
    }

    pub fn record_user_recent_desktop_workspace(&self, workspace: &str) -> Result<StateConfig> {
        self.with_state(|state| {
            state
                .recent_desktop_workspaces
                .retain(|item| item != workspace);
            state
                .recent_desktop_workspaces
                .insert(0, workspace.to_string());
            state.recent_desktop_workspaces.truncate(8);
            (true, state.clone())
        })
    }

    pub fn remove_user_recent_desktop_workspace(&self, workspace: &str) -> Result<StateConfig> {
        self.with_state(|state| {
            state
                .recent_desktop_workspaces
                .retain(|item| item != workspace);
            (true, state.clone())
        })
    }

    pub fn managed_agents(
        &self,
    ) -> &std::collections::BTreeMap<ManagedAgentId, ManagedAgentConfig> {
        &self.config.agents
    }

    /// Check the persisted edit base before disconnecting an existing Agent.
    /// The caller must verify this revision again inside the final precommit.
    pub fn managed_agent_edit_revision(
        &self,
        agent_id: &ManagedAgentId,
    ) -> Result<crate::storage::configuration::FileRevision> {
        let settings = self.load_settings()?;
        self.check_agent_edit(&settings, agent_id)?;
        Ok(settings.storage_revision)
    }

    // Include presentation and Skills fields in the edit check so a concurrent
    // non-launch edit cannot be silently lost.
    fn check_agent_edit(&self, settings: &SettingsConfig, agent_id: &ManagedAgentId) -> Result<()> {
        let mut stored = match &settings.agents {
            Some(agents) => agents.get(agent_id).cloned(),
            None => RuntimeConfig::default().agents.remove(agent_id),
        };
        if let Some(agent) = &mut stored {
            agent.adapter.apply_catalog_launch(agent_id);
        }
        if stored.as_ref() != self.config.agents.get(agent_id) {
            return Err(
                crate::storage::configuration::ConfigurationError::Conflict {
                    file: "settings.json".into(),
                }
                .into(),
            );
        }
        Ok(())
    }

    pub fn save_managed_agent(
        &self,
        agent_id: ManagedAgentId,
        config: ManagedAgentConfig,
    ) -> Result<SettingsConfig> {
        self.save_managed_agent_with_precommit(agent_id, config, || Ok(()))
    }

    /// Invalidate observations only after validation and the edit conflict check.
    /// The callback holds the settings lock and must not acquire desktop context.
    pub fn save_managed_agent_with_precommit(
        &self,
        agent_id: ManagedAgentId,
        config: ManagedAgentConfig,
        precommit: impl FnOnce() -> Result<()>,
    ) -> Result<SettingsConfig> {
        config.executable_adapter(&agent_id)?;
        self.edit_managed_agent(agent_id, Some(config), precommit)
    }

    pub fn remove_managed_agent(&self, agent_id: &ManagedAgentId) -> Result<SettingsConfig> {
        self.remove_managed_agent_with_precommit(agent_id, || Ok(()))
    }

    /// Same invalidation boundary as [Self::save_managed_agent_with_precommit].
    pub fn remove_managed_agent_with_precommit(
        &self,
        agent_id: &ManagedAgentId,
        precommit: impl FnOnce() -> Result<()>,
    ) -> Result<SettingsConfig> {
        self.edit_managed_agent(agent_id.clone(), None, precommit)
    }

    fn edit_managed_agent(
        &self,
        agent_id: ManagedAgentId,
        config: Option<ManagedAgentConfig>,
        precommit: impl FnOnce() -> Result<()>,
    ) -> Result<SettingsConfig> {
        crate::storage::configuration::with_configuration(&self.paths.user_gold_band_dir(), || {
            let mut settings = self.load_settings()?;
            self.check_agent_edit(&settings, &agent_id)?;
            let agents = settings
                .agents
                .get_or_insert_with(|| self.config.agents.clone());
            match config {
                Some(config) => agents.insert(agent_id, config),
                None => agents.remove(&agent_id),
            };
            precommit()?;
            self.save_settings(&settings)?;
            self.load_settings()
        })
    }

    // ── MCP (委托给 McpManager，对标 Zed ContextServerStore) ──

    fn mcp_manager(&self) -> McpManager {
        McpManager::new(self.paths.user_settings_file())
    }

    pub fn list_mcp_servers(&self) -> Result<Vec<McpServerConfig>> {
        self.mcp_manager().list()
    }

    pub fn add_mcp_server(&self, json_content: &str) -> Result<Vec<McpServerConfig>> {
        self.mcp_manager().add(json_content)
    }

    pub fn update_mcp_server(&self, id: &str, json_content: &str) -> Result<Vec<McpServerConfig>> {
        self.mcp_manager().update(id, json_content)
    }

    pub fn delete_mcp_server(&self, id: &str) -> Result<Vec<McpServerConfig>> {
        self.mcp_manager().delete(id)
    }

    pub fn toggle_mcp_server(&self, id: &str, enabled: bool) -> Result<Vec<McpServerConfig>> {
        self.mcp_manager().toggle(id, enabled)
    }

    pub fn check_mcp_server_health(&self, id: &str) -> Result<McpServerHealthResult> {
        self.mcp_manager().check_health(id)
    }

    pub fn list_mcp_tools(&self, id: &str) -> Result<Vec<crate::config::ToolInfo>> {
        self.mcp_manager().list_tools(id)
    }

    pub fn enabled_mcp_servers(&self) -> Result<Vec<McpServerConfig>> {
        self.mcp_manager().enabled_servers()
    }

    pub fn acp_mcp_servers(&self) -> Result<Vec<crate::mcp::AcpMcpServer>> {
        self.mcp_manager().configured_acp_mcp_servers()
    }

    // ── SKILL (delegates to skill::SkillManager) ──

    pub fn skill_manager(&self) -> crate::skill::SkillManager {
        crate::skill::SkillManager::new(self.paths.clone(), self.config.agents.clone())
    }

    pub fn list_skills(&self) -> Result<crate::skill::SkillListResult> {
        self.skill_manager().list()
    }

    pub fn read_skill(
        &self,
        name: &str,
        source: SkillSource,
    ) -> Result<crate::skill::SkillContent> {
        self.skill_manager().read(name, source)
    }

    pub fn write_skill(&self, name: &str, source: SkillSource, content: &str) -> Result<SkillMeta> {
        self.skill_manager().write(name, source, content)
    }

    pub fn delete_skill(&self, name: &str, source: SkillSource) -> Result<()> {
        self.skill_manager().delete(name, source)
    }

    /// 同步 SKILL symlink 到已配置 agent 的 skills 目录（保存/删除时自动调用）
    /// workspace_path 用于指定项目级 SKILL 的实际工作空间目录
    /// sync_target_types: 限定同步目标 agent（如 ["claude-acp", "codex-acp"]），None 表示同步到所有已配置 agent
    pub fn sync_skill_instance(
        &self,
        skill_name: &str,
        source_directory_path: &str,
        source: SkillSource,
        workspace_path: Option<&str>,
        sync_target_types: Option<&[String]>,
    ) -> Result<()> {
        self.skill_manager().sync_skill_instance(
            skill_name,
            source_directory_path,
            source,
            workspace_path,
            sync_target_types,
        )
    }

    pub fn reconcile_skill_instance_links(
        &self,
        skill_name: &str,
        source_directory_path: &str,
        source: SkillSource,
        workspace_path: Option<&str>,
        sync_target_types: Option<&[String]>,
    ) -> Result<()> {
        self.skill_manager().reconcile_skill_instance_links(
            skill_name,
            source_directory_path,
            source,
            workspace_path,
            sync_target_types,
        )
    }

    pub fn cleanup_skill_instance_links(
        &self,
        skill_name: &str,
        source_directory_path: &str,
        source: SkillSource,
        workspace_path: Option<&str>,
        sync_target_types: Option<&[String]>,
    ) {
        self.skill_manager().cleanup_skill_instance_links(
            skill_name,
            source_directory_path,
            source,
            workspace_path,
            sync_target_types,
        );
    }

    pub fn workflow_templates(&self) -> Result<WorkflowTemplateStore> {
        self.load_workflow_template_store()
    }

    /// Snapshot read for preview/application; never seeds, migrates or repairs templates.
    pub fn read_workflow_templates(&self) -> Result<WorkflowTemplateStore> {
        crate::storage::configuration::with_configuration(&self.paths.user_gold_band_dir(), || {
            let path = self.paths.workflow_templates_file();
            let mut store: WorkflowTemplateStore = read_json(&path)?;
            store.storage_revision = crate::storage::configuration::revision(&path)?;
            Ok(store)
        })
    }

    pub fn initialize_workflow_templates(&self) -> Result<()> {
        self.load_workflow_template_store().map(|_| ())
    }

    pub fn built_in_workflow_template_ids(&self) -> Vec<&'static str> {
        let mut ids = vec![
            DEFAULT_WORKFLOW_TEMPLATE_ID,
            DEFAULT_LIGHTWEIGHT_WORKFLOW_TEMPLATE_ID,
        ];
        if crate::memory::is_wb() {
            ids.push(WB_CICD_WORKFLOW_TEMPLATE_ID);
        }
        ids
    }

    pub fn auto_templates(&self) -> Result<AutoTemplateStore> {
        self.load_auto_template_store()
    }

    pub fn profiles(&self) -> Result<ProfileList> {
        list_profiles(&self.paths, self.config.desktop_language)
    }

    pub fn profile_inventory(&self) -> Result<Vec<ProfileInventoryEntry>> {
        profiles::profile_inventory(&self.paths, self.config.desktop_language)
    }

    pub fn profile_show(&self, id: &str) -> Result<ProfileEntry> {
        show_profile(&self.paths, id, self.config.desktop_language)
    }

    pub fn create_profile(&self, input: ProfileInput) -> Result<ProfileEntry> {
        create_profile(&self.paths, input)
    }

    pub fn import_profiles_from_folder(
        &self,
        input: ImportProfilesInput,
    ) -> Result<ImportProfilesResult> {
        import_profiles_from_folder(&self.paths, input)
    }

    pub fn import_profiles_from_files(
        &self,
        input: ImportProfileFilesInput,
    ) -> Result<ImportProfilesResult> {
        import_profiles_from_files(&self.paths, input)
    }

    pub fn update_profile(&self, id: &str, input: ProfileInput) -> Result<ProfileEntry> {
        update_profile(&self.paths, id, input)
    }

    pub fn delete_profile(&self, id: &str, force: bool) -> Result<ProfileList> {
        if self.profile_show(id)?.is_built_in {
            return Err(ProfileCommandError::ReadonlyBuiltIn.into());
        }
        self.with_profile_usage_counts(id, |usage| {
            if !force && (usage.template_count > 0 || usage.task_count > 0 || usage.run_count > 0) {
                return Err(ProfileCommandError::DeleteConfirmationRequired {
                    template_count: usage.template_count,
                    task_count: usage.task_count,
                    run_count: usage.run_count,
                }
                .into());
            }
            delete_profile_file(&self.paths, id)
        })?;
        self.profiles()
    }

    pub fn save_workflow_template(
        &self,
        name: String,
        workflow: WorkflowDsl,
    ) -> Result<WorkflowTemplateStore> {
        self.save_workflow_template_with_bindings(name, workflow, WorkflowModelBindings::default())
    }

    pub fn save_workflow_template_with_bindings(
        &self,
        name: String,
        workflow: WorkflowDsl,
        model_bindings: WorkflowModelBindings,
    ) -> Result<WorkflowTemplateStore> {
        self.save_workflow_template_with_source(
            name,
            workflow,
            model_bindings,
            TemplateSource::Manual,
        )
        .map(|(store, _created_id)| store)
    }

    /// 按指定来源落模板（手动/导入/铸造共用一条保存链路，仅来源标记不同）。
    /// 返回保存后的 store 与新建模板 id（保存链路会重生成 workflow id，
    /// 调用方不得以原 workflow id 回查）。
    fn save_workflow_template_with_source(
        &self,
        name: String,
        workflow: WorkflowDsl,
        model_bindings: WorkflowModelBindings,
        source: TemplateSource,
    ) -> Result<(WorkflowTemplateStore, String)> {
        let mut store = self.load_workflow_template_store()?;
        let template =
            self.prepare_workflow_template(&store, name, workflow, model_bindings, source)?;
        let id = template.id.clone();
        self.insert_prepared_template(&mut store, template)?;
        Ok((store, id))
    }

    fn prepare_workflow_template(
        &self,
        store: &WorkflowTemplateStore,
        name: String,
        mut workflow: WorkflowDsl,
        mut model_bindings: WorkflowModelBindings,
        source: TemplateSource,
    ) -> Result<WorkflowTemplate> {
        let name = name.trim();
        if name.is_empty() {
            bail!("workflow template name cannot be empty");
        }
        for attempt in 0..3 {
            workflow.id = next_workflow_id();
            let conflicts = store
                .templates
                .iter()
                .any(|template| template.workflow.id == workflow.id);
            if !conflicts {
                break;
            }
            if attempt == 2 {
                bail!("failed to generate a unique workflow id after 3 attempts");
            }
        }
        let diagnostics = self.authoring_diagnostics(&model_bindings);
        crate::workflow_model_binding::normalize_authoring_bindings(
            &mut model_bindings,
            &diagnostics,
        );
        reconcile_authoring_workflow_for_save(&mut workflow, &mut model_bindings, None, None)?;
        let validated = validate_authoring_workflow(workflow)?;
        validate_unique_workflow_template_id(store, &validated.raw, name, None)?;
        validate_unique_workflow_template_name(store, name, None)?;
        validate_ai_dynamic_allowed_workflows(&validated.raw, store)?;

        let now = now_rfc3339_like();
        Ok(WorkflowTemplate {
            id: next_workflow_template_id(),
            name: name.to_string(),
            is_built_in: false,
            source: Some(source),
            optional_entry_stage: None,
            workflow: validated.raw,
            model_bindings,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    // The template identity is already final. Forge can record it before publishing
    // any role files; profile resolution still runs against disk before installation.
    fn insert_prepared_template(
        &self,
        store: &mut WorkflowTemplateStore,
        template: WorkflowTemplate,
    ) -> Result<()> {
        resolve_workflow_profiles(
            &self.paths,
            &template.workflow,
            self.config.desktop_language,
        )?;
        store.last_used_template_id = Some(template.id.clone());
        store.templates.push(template);
        self.save_workflow_template_store(store)
    }

    pub fn update_workflow_template(
        &self,
        template_id: &str,
        workflow: WorkflowDsl,
    ) -> Result<WorkflowTemplateStore> {
        self.update_workflow_template_with_bindings(
            template_id,
            workflow,
            WorkflowModelBindings::default(),
        )
    }

    pub fn update_workflow_template_with_bindings(
        &self,
        template_id: &str,
        workflow: WorkflowDsl,
        model_bindings: WorkflowModelBindings,
    ) -> Result<WorkflowTemplateStore> {
        self.update_workflow_template_with_name(template_id, None, workflow, model_bindings)
    }

    /// 更新模板的工作流定义与绑定，可同时改名（`name` 为空串或 `None` 时保持
    /// 原名）。改名与定义变更落在同一次落盘里：模板库是单文件全量原子写，
    /// 分两次写会让写放大翻倍，并留下“名已改、定义未改”的中间态。
    pub fn update_workflow_template_with_name(
        &self,
        template_id: &str,
        name: Option<&str>,
        workflow: WorkflowDsl,
        model_bindings: WorkflowModelBindings,
    ) -> Result<WorkflowTemplateStore> {
        let (store, dropped) = self.update_workflow_template_in_store(
            self.load_workflow_template_store()?,
            template_id,
            name,
            workflow,
            model_bindings,
        )?;
        self.recycle_forged_profiles(dropped)?;
        Ok(store)
    }

    /// Returns candidates only. The caller rechecks live usage after releasing its authoring lock.
    pub(crate) fn update_workflow_template_in_store(
        &self,
        mut store: WorkflowTemplateStore,
        template_id: &str,
        name: Option<&str>,
        mut workflow: WorkflowDsl,
        mut model_bindings: WorkflowModelBindings,
    ) -> Result<(WorkflowTemplateStore, Vec<String>)> {
        let template_id = template_id.trim();
        if template_id.is_empty() {
            bail!("workflow template id cannot be empty");
        }
        if store
            .templates
            .iter()
            .find(|template| template.id == template_id)
            .is_some_and(|template| template.is_built_in)
        {
            return Err(WorkflowTemplateCommandError::ReadonlyBuiltIn.into());
        }
        let persisted_template = store
            .templates
            .iter()
            .find(|template| template.id == template_id)
            .with_context(|| format!("workflow template `{template_id}` not found"))?;
        let previous_profile_refs = profile_refs(&persisted_template.workflow);
        let persisted = TaskAuthoringWorkflow {
            workflow: persisted_template.workflow.clone(),
            model_bindings: persisted_template.model_bindings.clone(),
        };
        let diagnostics = self.authoring_diagnostics(&model_bindings);
        crate::workflow_model_binding::normalize_authoring_bindings(
            &mut model_bindings,
            &diagnostics,
        );
        reconcile_authoring_workflow_for_save(
            &mut workflow,
            &mut model_bindings,
            Some(&persisted),
            None,
        )?;
        let validated = validate_authoring_workflow(workflow)?;
        resolve_workflow_profiles(&self.paths, &validated.raw, self.config.desktop_language)?;
        validate_unique_workflow_template_id(
            &store,
            &validated.raw,
            template_id,
            Some(template_id),
        )?;
        if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
            validate_unique_workflow_template_name(&store, name, Some(template_id))?;
        }
        validate_ai_dynamic_allowed_workflows(&validated.raw, &store)?;
        let next_profile_refs = profile_refs(&validated.raw);

        let template = store
            .templates
            .iter_mut()
            .find(|template| template.id == template_id)
            .expect("persisted workflow template was resolved before validation");
        if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
            template.name = name.to_string();
        }
        template.workflow = validated.raw;
        template.model_bindings = model_bindings;
        // An edit followed by a restore must not revive a local execution grant.
        // The old second-resolution display timestamp could repeat within one save cycle.
        let now = chrono::Utc::now();
        let next = template
            .updated_at
            .parse::<chrono::DateTime<chrono::Utc>>()
            .ok()
            .and_then(|old| old.checked_add_signed(chrono::Duration::nanoseconds(1)))
            .map_or(now, |minimum| now.max(minimum));
        template.updated_at = next.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        store.last_used_template_id = Some(template_id.to_string());
        self.save_workflow_template_store(&mut store)?;
        let dropped = previous_profile_refs
            .into_iter()
            .filter(|id| !next_profile_refs.contains(id))
            .collect();
        Ok((store, dropped))
    }

    pub fn update_built_in_workflow_template_bindings(
        &self,
        template_id: &str,
        mut model_bindings: WorkflowModelBindings,
    ) -> Result<WorkflowTemplateStore> {
        let mut store = self.load_workflow_template_store()?;
        let template_index = store
            .templates
            .iter()
            .position(|template| template.id == template_id && template.is_built_in)
            .ok_or(WorkflowTemplateCommandError::ReadonlyBuiltIn)?;
        let persisted = TaskAuthoringWorkflow {
            workflow: store.templates[template_index].workflow.clone(),
            model_bindings: store.templates[template_index].model_bindings.clone(),
        };
        let mut workflow = persisted.workflow.clone();
        let diagnostics = self.authoring_diagnostics(&model_bindings);
        crate::workflow_model_binding::normalize_authoring_bindings(
            &mut model_bindings,
            &diagnostics,
        );
        reconcile_authoring_workflow_for_save(
            &mut workflow,
            &mut model_bindings,
            Some(&persisted),
            Some(template_id),
        )?;
        validate_and_inject(
            &workflow,
            &model_bindings,
            &self.config.agents,
            &diagnostics,
        )?;
        let template = &mut store.templates[template_index];
        template.workflow = workflow;
        template.model_bindings = model_bindings;
        template.updated_at = now_rfc3339_like();
        store.last_used_template_id = Some(template_id.to_string());
        self.save_workflow_template_store(&mut store)?;
        Ok(store)
    }

    pub fn delete_workflow_template(&self, template_id: &str) -> Result<WorkflowTemplateStore> {
        let template_id = template_id.trim();
        if template_id.is_empty() {
            bail!("workflow template id cannot be empty");
        }
        let mut store = self.load_workflow_template_store()?;
        if store
            .templates
            .iter()
            .find(|template| template.id == template_id)
            .is_some_and(|template| template.is_built_in)
        {
            return Err(WorkflowTemplateCommandError::ReadonlyBuiltIn.into());
        }
        let original_len = store.templates.len();
        let previous_profile_refs = store
            .templates
            .iter()
            .find(|template| template.id == template_id)
            .map(|template| profile_refs(&template.workflow))
            .unwrap_or_default();
        store
            .templates
            .retain(|template| template.id != template_id);
        if store.templates.len() == original_len {
            bail!("workflow template `{template_id}` not found");
        }
        if store.last_used_template_id.as_deref() == Some(template_id) {
            store.last_used_template_id = Some("default".to_string());
        }
        self.save_workflow_template_store(&mut store)?;
        recycle_profiles_dropped_by(self, &previous_profile_refs, &[])?;
        Ok(store)
    }

    pub fn save_auto_template(
        &self,
        name: String,
        config: ConversationAutoConfig,
    ) -> Result<AutoTemplateStore> {
        let name = name.trim();
        if name.is_empty() {
            bail!("auto template name cannot be empty");
        }
        let mut store = self.load_auto_template_store()?;
        if store.templates.iter().any(|template| template.name == name) {
            bail!("auto template name `{name}` already exists");
        }
        let now = now_rfc3339_like();
        let id = next_auto_template_id(&store);
        store.templates.push(AutoTemplate {
            id,
            name: name.to_string(),
            config,
            created_at: now.clone(),
            updated_at: now,
        });
        self.save_auto_template_store(&store)?;
        Ok(store)
    }

    pub fn update_auto_template(
        &self,
        template_id: &str,
        name: String,
        config: ConversationAutoConfig,
    ) -> Result<AutoTemplateStore> {
        let name = name.trim();
        if template_id.trim().is_empty() {
            bail!("auto template id cannot be empty");
        }
        if name.is_empty() {
            bail!("auto template name cannot be empty");
        }
        let mut store = self.load_auto_template_store()?;
        if store
            .templates
            .iter()
            .any(|template| template.id != template_id && template.name == name)
        {
            bail!("auto template name `{name}` already exists");
        }
        let template = store
            .templates
            .iter_mut()
            .find(|template| template.id == template_id)
            .with_context(|| format!("auto template `{template_id}` not found"))?;
        template.name = name.to_string();
        template.config = config;
        template.updated_at = now_rfc3339_like();
        self.save_auto_template_store(&store)?;
        Ok(store)
    }

    pub fn delete_auto_template(&self, template_id: &str) -> Result<AutoTemplateStore> {
        if template_id.trim().is_empty() {
            bail!("auto template id cannot be empty");
        }
        let mut store = self.load_auto_template_store()?;
        let original_len = store.templates.len();
        store
            .templates
            .retain(|template| template.id != template_id);
        if store.templates.len() == original_len {
            bail!("auto template `{template_id}` not found");
        }
        self.save_auto_template_store(&store)?;
        Ok(store)
    }

    pub fn replace_auto_templates(
        &self,
        templates: Vec<AutoTemplate>,
    ) -> Result<AutoTemplateStore> {
        let now = now_rfc3339_like();
        let mut store = AutoTemplateStore {
            version: VERSION.to_string(),
            templates: Vec::new(),
        };
        for template in templates {
            let name = template.name.trim();
            if name.is_empty() {
                continue;
            }
            let mut id = template.id.trim().to_string();
            if id.is_empty() || store.templates.iter().any(|item| item.id == id) {
                id = next_auto_template_id(&store);
            }
            if store.templates.iter().any(|item| item.name == name) {
                continue;
            }
            store.templates.push(AutoTemplate {
                id,
                name: name.to_string(),
                config: template.config,
                created_at: if template.created_at.trim().is_empty() {
                    now.clone()
                } else {
                    template.created_at
                },
                updated_at: if template.updated_at.trim().is_empty() {
                    now.clone()
                } else {
                    template.updated_at
                },
            });
        }
        self.save_auto_template_store(&store)?;
        Ok(store)
    }

    fn load_workflow_template_store(&self) -> Result<WorkflowTemplateStore> {
        crate::storage::configuration::with_configuration(&self.paths.user_gold_band_dir(), || {
            let (mut store, changed) = self.prepare_workflow_template_store_unlocked(true)?;
            if changed {
                self.save_workflow_template_store(&mut store)?;
            }
            Ok(store)
        })
    }

    /// Returns the setup-time template projection without creating, migrating or
    /// repairing files. The onboarding preview and apply paths share this snapshot.
    pub fn prepared_workflow_templates(&self) -> Result<WorkflowTemplateStore> {
        crate::storage::configuration::with_configuration(&self.paths.user_gold_band_dir(), || {
            self.prepare_workflow_template_store_unlocked(false)
                .map(|(store, _)| store)
        })
    }

    fn prepare_workflow_template_store_unlocked(
        &self,
        track_changes: bool,
    ) -> Result<(WorkflowTemplateStore, bool)> {
        let default_profiles = ensure_default_user_profiles(&self.paths)?;
        let default_template =
            default_workflow_template(&default_profiles, self.config.desktop_language);
        let lightweight_template =
            default_lightweight_workflow_template(&default_profiles, self.config.desktop_language);
        let path = self.paths.workflow_templates_file();
        let legacy_path = self.paths.legacy_project_workflow_templates_file();
        let source = if path.exists() {
            Some(path.clone())
        } else {
            legacy_path.exists().then_some(legacy_path)
        };
        let needs_canonical_copy = source.as_ref().is_some_and(|source| source != &path);
        let (mut store, created) = if let Some(source) = source {
            (read_json::<WorkflowTemplateStore>(&source)?, false)
        } else {
            (
                WorkflowTemplateStore {
                    storage_revision: crate::storage::configuration::FileRevision::Missing,
                    version: VERSION.to_string(),
                    last_used_template_id: Some("default".to_string()),
                    last_created_workflow: None,
                    templates: vec![default_template.clone(), lightweight_template.clone()],
                },
                true,
            )
        };
        store.storage_revision = crate::storage::configuration::revision(&path)?;
        let before = track_changes
            .then(|| serde_json::to_value(&store))
            .transpose()?;
        let previous_slots = store
            .templates
            .iter()
            .map(|template| {
                (
                    template.id.clone(),
                    template
                        .workflow
                        .nodes
                        .iter()
                        .filter_map(|node| match node {
                            NodeDsl::Worker(worker) => worker.execution_slot_id.clone(),
                            _ => None,
                        })
                        .collect::<std::collections::BTreeSet<_>>(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        for template in &mut store.templates {
            migrate_authoring_workflow(
                &mut template.workflow,
                &mut template.model_bindings,
                template.is_built_in.then_some(template.id.as_str()),
            )?;
        }
        upsert_built_in_workflow_template(&mut store.templates, lightweight_template, 0)?;
        upsert_built_in_workflow_template(&mut store.templates, default_template, 0)?;
        if crate::memory::is_wb() {
            upsert_built_in_workflow_template(
                &mut store.templates,
                wb_cicd_workflow_template(&default_profiles, self.config.desktop_language),
                2,
            )?;
        } else {
            store
                .templates
                .retain(|template| template.id != WB_CICD_WORKFLOW_TEMPLATE_ID);
        }
        if let Some(workflow) = store.last_created_workflow.as_mut() {
            let mut ignored = WorkflowModelBindings::default();
            migrate_authoring_workflow(workflow, &mut ignored, None)?;
        }
        self.initialize_default_bindings(&mut store, &previous_slots);
        let changed = track_changes
            && (created
                || needs_canonical_copy
                || serde_json::to_value(&store)? != before.expect("tracked baseline"));
        Ok((store, changed))
    }

    fn initialize_default_bindings(
        &self,
        store: &mut WorkflowTemplateStore,
        prior: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    ) {
        let Some(profile) = &self.config.default_execution_profile else {
            return;
        };
        let ids = self.built_in_workflow_template_ids();
        for template in &mut store.templates {
            if !template.is_built_in || !ids.contains(&template.id.as_str()) {
                continue;
            }
            let before = template.model_bindings.bindings.clone();
            for slot in template
                .workflow
                .nodes
                .iter()
                .filter_map(|node| match node {
                    NodeDsl::Worker(worker) => worker.execution_slot_id.as_ref(),
                    _ => None,
                })
            {
                if prior
                    .get(&template.id)
                    .is_some_and(|slots| slots.contains(slot))
                {
                    continue;
                }
                if let Some(binding) = template
                    .model_bindings
                    .bindings
                    .iter_mut()
                    .find(|binding| &binding.execution_slot_id == slot)
                {
                    binding.agent_id = profile.agent_id.as_str().into();
                    binding.model_id = profile.model_selection.model_id().map(str::to_owned);
                    binding.config_options = profile.config_options.clone();
                    binding.model_bound_overrides = profile.model_bound_overrides.clone();
                    binding.permission_mode_id = None;
                    binding.auto_accept = false;
                } else {
                    template.model_bindings.bindings.push(
                        crate::workflow_model_binding::WorkerModelBinding {
                            execution_slot_id: slot.clone(),
                            agent_id: profile.agent_id.as_str().into(),
                            model_id: profile.model_selection.model_id().map(str::to_owned),
                            config_options: profile.config_options.clone(),
                            model_bound_overrides: profile.model_bound_overrides.clone(),
                            permission_mode_id: None,
                            auto_accept: false,
                        },
                    );
                }
            }
            template
                .model_bindings
                .bindings
                .sort_by(|left, right| left.execution_slot_id.cmp(&right.execution_slot_id));
            if before != template.model_bindings.bindings {
                template.model_bindings.binding_revision =
                    template.model_bindings.binding_revision.saturating_add(1);
            }
        }
    }

    fn save_workflow_template_store(&self, store: &mut WorkflowTemplateStore) -> Result<()> {
        let revision = crate::storage::configuration::with_configuration(
            &self.paths.user_gold_band_dir(),
            || {
                crate::storage::configuration::verify_revision(
                    &self.paths.workflow_templates_file(),
                    &store.storage_revision,
                )?;
                write_json(&self.paths.workflow_templates_file(), store)?;
                crate::storage::configuration::revision(&self.paths.workflow_templates_file())
            },
        )?;
        store.storage_revision = revision;
        Ok(())
    }

    pub fn task_authoring_workflow(&self, task_id: &str) -> Result<TaskAuthoringWorkflow> {
        let (current, needs_migration) = self.read_task_authoring(task_id)?;
        if !needs_migration {
            return Ok(current);
        }
        // A concurrent first read may have already assigned the durable Worker
        // slots. Discard the speculative conversion and migrate the latest file.
        let key = crate::execution_plan::authoring_lock_key(&self.paths.project_id, task_id);
        let _write = crate::execution_plan::acquire_plan_write_wait(&key)?;
        let (current, needs_migration) = self.read_task_authoring(task_id)?;
        if needs_migration {
            write_json(&self.paths.workflow_file(task_id), &current)?;
        }
        Ok(current)
    }

    fn read_task_authoring(&self, task_id: &str) -> Result<(TaskAuthoringWorkflow, bool)> {
        let path = self.paths.workflow_file(task_id);
        let compat: TaskAuthoringWorkflowCompat = read_json(&path)?;
        let (mut current, legacy) = compat.into_current();
        let migrated =
            migrate_authoring_workflow(&mut current.workflow, &mut current.model_bindings, None)?;
        Ok((current, legacy || migrated))
    }

    pub fn task_workflow(&self, task_id: &str) -> Result<WorkflowDsl> {
        Ok(self.task_authoring_workflow(task_id)?.workflow)
    }

    pub fn executable_task_workflow(&self, task_id: &str) -> Result<WorkflowDsl> {
        let authoring = self.task_authoring_workflow(task_id)?;
        Ok(validate_and_inject(
            &authoring.workflow,
            &authoring.model_bindings,
            &self.config.agents,
            &self.workflow_diagnostics([(&authoring.workflow, &authoring.model_bindings)], true),
        )?)
    }

    pub(crate) fn save_task_authoring_workflow(
        &self,
        task_id: &str,
        authoring: TaskAuthoringWorkflow,
    ) -> Result<()> {
        let key = crate::execution_plan::authoring_lock_key(&self.paths.project_id, task_id);
        let _lock =
            crate::execution_plan::try_acquire_plan_write(&key).map_err(|error| anyhow!(error))?;
        self.save_task_authoring_workflow_unlocked(task_id, authoring)
    }

    pub(crate) fn save_task_authoring_workflow_unlocked(
        &self,
        task_id: &str,
        mut authoring: TaskAuthoringWorkflow,
    ) -> Result<()> {
        self.prepare_task_authoring_workflow(task_id, &mut authoring)?;
        write_json(&self.paths.workflow_file(task_id), &authoring)?;
        crate::execution_plan::bump_authoring_revision(&self.paths, task_id)
            .map_err(|error| anyhow::anyhow!(error))?;
        Ok(())
    }

    fn persisted_task_authoring(&self, task_id: &str) -> Result<Option<TaskAuthoringWorkflow>> {
        let path = self.paths.workflow_file(task_id);
        if path.try_exists()? {
            let compat: TaskAuthoringWorkflowCompat = read_json(&path)?;
            Ok(Some(compat.into_current().0))
        } else {
            Ok(None)
        }
    }

    fn prepare_task_authoring_workflow(
        &self,
        task_id: &str,
        authoring: &mut TaskAuthoringWorkflow,
    ) -> Result<Option<TaskAuthoringWorkflow>> {
        let persisted = self.persisted_task_authoring(task_id)?;
        let diagnostics = self.authoring_diagnostics(&authoring.model_bindings);
        crate::workflow_model_binding::normalize_authoring_bindings(
            &mut authoring.model_bindings,
            &diagnostics,
        );
        reconcile_authoring_workflow_for_save(
            &mut authoring.workflow,
            &mut authoring.model_bindings,
            persisted.as_ref(),
            None,
        )?;
        Ok(persisted)
    }

    fn load_auto_template_store(&self) -> Result<AutoTemplateStore> {
        let path = self.paths.auto_templates_file();
        if path.exists() {
            return read_json(&path);
        }
        let store = AutoTemplateStore {
            version: VERSION.to_string(),
            templates: Vec::new(),
        };
        self.save_auto_template_store(&store)?;
        Ok(store)
    }

    fn save_auto_template_store(&self, store: &AutoTemplateStore) -> Result<()> {
        fs::create_dir_all(self.paths.user_context_dir().as_std_path())?;
        write_json(&self.paths.auto_templates_file(), store)
    }

    fn record_created_task_workflow(
        &self,
        workflow: WorkflowDsl,
        template_id: Option<String>,
    ) -> Result<()> {
        let mut store = self.load_workflow_template_store()?;
        store.last_created_workflow = Some(workflow);
        if let Some(template_id) = template_id.filter(|value| !value.trim().is_empty()) {
            store.last_used_template_id = Some(template_id);
        }
        self.save_workflow_template_store(&mut store)
    }

    pub fn managed_agent(&self, provider: &str) -> Result<(ManagedAgentId, &ManagedAgentConfig)> {
        let agent_id = ManagedAgentId::from_str(provider)?;
        let config = self
            .config
            .agents
            .get(&agent_id)
            .ok_or_else(|| anyhow!("agent `{provider}` is not configured"))?;
        Ok((agent_id, config))
    }

    /// Follow-ups may execute after the active configuration changes. Preserve
    /// the admitted version so pool admission can reject a superseded launch.
    pub fn acp_prompt_policy(
        &self,
        provider: &str,
        launch: &crate::config::ResolvedAgentLaunch,
    ) -> Result<acp_client::AcpRuntimePolicy> {
        let (id, config) = self.managed_agent(provider)?;
        anyhow::ensure!(id == launch.agent_id, "ACP launch identity mismatch");
        let mut policy = acp_client::AcpRuntimePolicy::from(&self.config)
            .with_external_session_sync_enabled(config.external_session_sync_enabled)
            .with_system_prompt_support(config.supports_system_prompt());
        policy.launch_version = Some(launch.version());
        Ok(policy)
    }

    pub fn provider_for_id(&self, provider: &str) -> Result<Arc<dyn ProviderAdapter>> {
        if let Some(provider_override) = &self.provider_override {
            return Ok(provider_override.clone());
        }
        // Dynamic workers and frozen child workflows become actual selections
        // here. Use this dispatch's exact lookup for both the desktop and ACP.
        let launch = self.resolve_selected_agent_launch(provider)?;
        let config = &self.config.agents[&launch.agent_id];
        Ok(Arc::from(provider_from_launch(
            launch,
            config,
            self.config.acp_session_title_refresh_enabled,
            self.config.acp_raw_max_size_bytes,
            self.config.acp_raw_target_size_bytes,
            acp_client::AcpRuntimePolicy {
                local_only_transcript: self.lifecycle_bus.transcript_delivery()
                    == observability::TranscriptDelivery::LocalOnly,
                ..acp_client::AcpRuntimePolicy::from(&self.config)
            },
        )))
    }

    pub fn provider_info(&self, provider: &str) -> Result<ProviderInfo> {
        if let Some(provider_override) = &self.provider_override {
            return Ok(provider_override.describe_provider());
        }
        // Authoring checks run per edge and proposed node. They only need
        // declared capabilities. Actual execution resolves the launch separately.
        let (id, config) = self.managed_agent(provider)?;
        Ok(ProviderInfo::acp(
            id.as_str(),
            &config.adapter,
            config.supports_system_prompt(),
        ))
    }

    pub fn resolve_agent_launch(
        &self,
        provider: &str,
    ) -> Result<crate::config::ResolvedAgentLaunch> {
        self.resolve_agent_launch_in(provider, &self.paths.repo_root)
    }

    /// Dispatch and follow-ups select the executable once. The desktop may
    /// activate a new generation asynchronously. Never rebind this request.
    pub fn resolve_selected_agent_launch(
        &self,
        provider: &str,
    ) -> Result<crate::config::ResolvedAgentLaunch> {
        let Some(report) = &self.agent_selection else {
            return self.resolve_agent_launch(provider);
        };
        let (id, config) = self.managed_agent(provider)?;
        let resolution = config.resolve_selection_in(
            &id,
            self.config.use_local_claude,
            self.config.require_local_claude_executable,
            self.paths.repo_root.as_std_path(),
        )?;
        let result = match &resolution {
            Ok(launch) => Ok(launch.clone()),
            Err((_, error)) => {
                // The diagnostic writer owns the original error. Preserve the
                // same structured code and parameters for the submitting IPC.
                let diagnostic = acp_client::doctor_diagnostic_error(error);
                Err(crate::runtime_error::runtime_error(
                    crate::runtime_error::manual_runtime_error_info(
                        crate::runtime_error::RuntimeErrorDomain::Provider,
                        diagnostic.code,
                        error.to_string(),
                        diagnostic.params,
                    ),
                ))
            }
        };
        report(id, resolution, &self.paths);
        result
    }

    pub fn resolve_agent_launch_in(
        &self,
        provider: &str,
        cwd: &Utf8Path,
    ) -> Result<crate::config::ResolvedAgentLaunch> {
        let (id, config) = self.managed_agent(provider)?;
        config.resolve_launch_in(
            &id,
            self.config.use_local_claude,
            self.config.require_local_claude_executable,
            cwd.as_std_path(),
        )
    }

    pub fn provider_doctor(&self, provider: &str) -> Result<DoctorResult> {
        Ok(self.provider_doctor_probe(provider)?.doctor)
    }

    pub fn provider_doctor_probe(&self, provider: &str) -> Result<ProviderDoctorProbe> {
        self.provider_doctor_probe_with_deadline(provider, acp_client::DoctorDeadline::default())
    }

    pub fn provider_doctor_probe_with_deadline(
        &self,
        provider: &str,
        deadline: acp_client::DoctorDeadline,
    ) -> Result<ProviderDoctorProbe> {
        match self.resolve_agent_launch(provider) {
            Ok(launch) => self.provider_doctor_probe_resolved(provider, &launch, deadline, None),
            Err(err) => Ok(ProviderDoctorProbe {
                config_fingerprint: None,
                doctor: DoctorResult::from_anyhow(&err),
                commands: Err(acp_client::doctor_diagnostic_error(&err)),
            }),
        }
    }

    pub fn provider_doctor_probe_resolved(
        &self,
        provider: &str,
        launch: &crate::config::ResolvedAgentLaunch,
        deadline: acp_client::DoctorDeadline,
        cancelled: Option<acp_client::DoctorCancellation<'_>>,
    ) -> Result<ProviderDoctorProbe> {
        let (agent_id, _) = self.managed_agent(provider)?;
        anyhow::ensure!(agent_id == launch.agent_id, "ACP launch identity mismatch");
        let config_fingerprint = Some(launch.fingerprint.clone());
        match acp_client::probe_in_dir_with_control(
            &agent_id,
            &launch.adapter,
            self.paths.repo_root.clone(),
            crate::acp::adapter::AdapterLaunchMode::Prepared,
            self.paths.doctor_acp_dir(&agent_id),
            deadline,
            None,
            cancelled,
        ) {
            Ok(probe) => Ok(ProviderDoctorProbe {
                config_fingerprint,
                doctor: DoctorResult {
                    available: true,
                    error: None,
                    capabilities: Some(probe.capabilities),
                },
                commands: probe.commands,
            }),
            Err(err) => Ok(ProviderDoctorProbe {
                config_fingerprint,
                doctor: DoctorResult::from_anyhow(&err),
                commands: Err(acp_client::doctor_diagnostic_error(&err)),
            }),
        }
    }

    pub fn provider_capabilities(&self, provider: &str) -> Result<ProviderCapabilities> {
        Ok(self.provider_info(provider)?.capabilities)
    }

    pub fn provider_model_config(&self, provider: &str, model: &str) -> Result<serde_json::Value> {
        self.provider_model_config_resolved(
            provider,
            &self.resolve_agent_launch(provider)?,
            model,
            None,
        )
    }

    pub fn provider_model_config_resolved(
        &self,
        provider: &str,
        launch: &crate::config::ResolvedAgentLaunch,
        model: &str,
        cancelled: Option<acp_client::DoctorCancellation<'_>>,
    ) -> Result<serde_json::Value> {
        let (agent_id, _) = self.managed_agent(provider)?;
        anyhow::ensure!(agent_id == launch.agent_id, "ACP launch identity mismatch");
        acp_client::probe_prepared_model_with_control(
            &agent_id,
            &launch.adapter,
            self.paths.repo_root.clone(),
            self.paths.doctor_acp_dir(&agent_id),
            model,
            cancelled,
        )
    }

    pub fn with_config(repo_root: Utf8PathBuf, config: RuntimeConfig) -> Self {
        let paths = GoldBandPaths::new(repo_root);
        Self::with_config_and_paths(paths, config)
    }

    pub fn with_config_and_path_config(
        repo_root: Utf8PathBuf,
        config: RuntimeConfig,
        path_config: StoragePathConfig,
    ) -> Self {
        let paths = GoldBandPaths::new_with_path_config(repo_root, path_config);
        Self::with_config_and_paths(paths, config)
    }

    fn with_config_and_paths(paths: GoldBandPaths, config: RuntimeConfig) -> Self {
        let _ = ensure_default_user_profiles(&paths);
        Self {
            paths,
            config,
            credential_store: self::credentials::default_credential_store(),
            task_search_indexer: default_task_search_indexer(),
            provider_override: None,
            upstream_output_resolver: None,
            completion_protocol_section_resolver: None,
            provider_diagnostics: None,
            agent_selection: None,
            acp_live_update: None,
            acp_session_update: None,
            prompt_turn_lifecycle: None,
            lifecycle_bus: observability::RuntimeLifecycleBus::new(),
            observability_states: Arc::new(std::sync::Mutex::new(HashMap::new())),
            desktop_host: false,
            metrics_collection_enabled: false,
            active_metric_turns: Arc::new(std::sync::Mutex::new(HashMap::new())),
            scheduled_occurrence_id: None,
            scheduled_task_context: None,
            runtime_recovery: None,
            remote_execution: None,
            connection_mcp_endpoint: None,
        }
    }

    pub fn with_provider(repo_root: Utf8PathBuf, provider: Box<dyn ProviderAdapter>) -> Self {
        Self::with_provider_config(repo_root, RuntimeConfig::default(), provider)
    }

    pub fn with_provider_config(
        repo_root: Utf8PathBuf,
        config: RuntimeConfig,
        provider: Box<dyn ProviderAdapter>,
    ) -> Self {
        let mut app = Self::with_config(repo_root, config);
        app.provider_override = Some(Arc::from(provider));
        app
    }

    pub fn task_show(&self, task_id: &str) -> Result<TaskState> {
        let task: TaskState = read_json(&self.paths.task_file(task_id))?;
        validate_task_state(&task)?;
        Ok(task)
    }

    /// The run's task generation, not the driving host or a reused task directory,
    /// selects the immutable opt-in. Legacy runs without this identity predate marking.
    fn task_commit_origin_enabled(&self, task_id: &str, task_uuid: Option<&str>) -> Result<bool> {
        let Some(uuid) = task_uuid else {
            return Ok(false);
        };
        let task = self.task_show(task_id)?;
        anyhow::ensure!(
            !uuid.is_empty() && task.id == task_id && task.uuid.as_deref() == Some(uuid),
            ConversationTaskNotFound
        );
        Ok(task.commit_source_marker_enabled)
    }

    /// Pin the canonical task generation against deletion and numeric ID reuse.
    /// Keep the returned guard through the operation that consumes this identity.
    pub fn lock_task_instance(
        &self,
        task_id: &str,
        expected_uuid: &str,
    ) -> Result<Option<(impl Drop + use<>, Utf8PathBuf)>> {
        use crate::execution_plan as plan;
        if expected_uuid.is_empty()
            || Utf8Path::new(task_id).file_name() != Some(task_id)
            || task_id.contains(['/', '\\', ':'])
        {
            return Ok(None);
        }
        let key = plan::authoring_lock_key(&self.paths.project_id, task_id);
        let guard = plan::acquire_plan_write_wait(&key)?;
        let Ok((dir, task)) = self.checked_task_locator(task_id) else {
            return Ok(None);
        };
        Ok((task.uuid.as_deref() == Some(expected_uuid)).then_some((guard, dir)))
    }

    /// Numeric IDs can be reused. Validate generation and run admission under the same
    /// task lock used by authoring mutations; retain admission through trash and cleanup.
    pub fn with_task_deletion_guard<T>(
        &self,
        task_id: &str,
        expected_uuid: &str,
        mutate: impl FnOnce(&Utf8Path) -> T,
    ) -> Result<T> {
        use crate::execution_plan as plan;
        let (_task_guard, dir) = self
            .lock_task_instance(task_id, expected_uuid)?
            .ok_or(TaskDeletionError::NotFound)?;
        let runs_dir = dir.join("runs");
        let mut run_guards = Vec::new();
        match fs::symlink_metadata(&runs_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (), // genuinely unstarted
            Err(error) => return Err(error.into()),
            Ok(_) => {
                let root = dir.canonicalize_utf8()?.join("runs");
                anyhow::ensure!(
                    runs_dir.canonicalize_utf8()? == root,
                    "invalid runs directory"
                );
                for entry in fs::read_dir(&runs_dir)? {
                    let entry = entry?;
                    let id = entry
                        .file_name()
                        .into_string()
                        .map_err(|_| anyhow!("invalid run id"))?;
                    let kind = entry.file_type()?;
                    // The runtime keeps diagnostic text files beside the run directories.
                    if kind.is_file() && !id.starts_with("run-") {
                        continue;
                    }
                    let file = root.join(&id).join("run.json");
                    anyhow::ensure!(
                        kind.is_dir() && file.canonicalize_utf8()? == file,
                        "invalid run directory"
                    );
                    run_guards.push(
                        plan::try_acquire_plan_write(&plan::lock_key(&self.paths, task_id, &id))
                            .map_err(|_| TaskDeletionError::Running)?,
                    );
                    let run: RunState = read_json(&file)?;
                    validate_run_state(&run)?;
                    anyhow::ensure!(
                        run.id == id
                            && run.task_id == task_id
                            && run
                                .task_uuid
                                .as_deref()
                                .is_none_or(|uuid| uuid == expected_uuid),
                        "mismatched run identity"
                    );
                    if run.status == RunStatus::Running {
                        return Err(TaskDeletionError::Running.into());
                    }
                }
            }
        }
        Ok(mutate(&dir))
    }

    pub fn task_list(&self) -> Result<Vec<TaskState>> {
        let mut tasks: Vec<TaskState> = self.read_json_dir_sorted(&self.paths.tasks_dir())?;
        for task in &tasks {
            validate_task_state(task)?;
        }
        tasks.sort_by(|left, right| right.id.cmp(&left.id));
        Ok(tasks)
    }

    pub fn create_task_from_requirement(&self, input: CreateTaskInput) -> Result<TaskSummary> {
        if input.requirement_content.trim().is_empty() {
            bail!("requirement content cannot be empty");
        }

        let mut workflow = input.workflow.clone();
        let mut model_bindings = WorkflowModelBindings::default();
        migrate_authoring_workflow(&mut workflow, &mut model_bindings, None)?;
        self.create_task_from_requirement_with_bindings(input, workflow, model_bindings)
    }

    pub fn create_task_from_requirement_with_bindings(
        &self,
        input: CreateTaskInput,
        workflow: WorkflowDsl,
        model_bindings: WorkflowModelBindings,
    ) -> Result<TaskSummary> {
        self.create_task_from_payload_with_bindings(input, workflow, model_bindings, true, None)
    }

    pub fn create_conversation_task_from_payload_with_bindings(
        &self,
        input: CreateTaskInput,
        workflow: WorkflowDsl,
        model_bindings: WorkflowModelBindings,
    ) -> Result<TaskSummary> {
        self.create_task_from_payload_with_bindings(input, workflow, model_bindings, false, None)
    }

    fn create_task_from_payload_with_bindings(
        &self,
        input: CreateTaskInput,
        mut workflow: WorkflowDsl,
        mut model_bindings: WorkflowModelBindings,
        require_text: bool,
        trial_source: Option<&WorkflowTemplate>,
    ) -> Result<TaskSummary> {
        if require_text && input.requirement_content.trim().is_empty() {
            bail!("requirement content cannot be empty");
        }
        migrate_authoring_workflow(&mut workflow, &mut model_bindings, None)?;
        let validated = validate_authoring_workflow(workflow)?;
        resolve_workflow_profiles(&self.paths, &validated.raw, self.config.desktop_language)?;
        let store = self.load_workflow_template_store()?;
        let selected_template = input
            .workflow_template_id
            .as_deref()
            .and_then(|template_id| {
                store
                    .templates
                    .iter()
                    .find(|template| template.id == template_id)
            });
        if let Some(template) = selected_template {
            validate_unique_workflow_template_id(
                &store,
                &template.workflow,
                &template.name,
                Some(template.id.as_str()),
            )?;
        }
        validate_ai_dynamic_allowed_workflows(&validated.raw, &store)?;

        // Capture the creator's decision once, before reserving/locking the task. CLI creation
        // must not consult this desktop preference even if it shares the same settings file.
        let commit_source_marker_enabled =
            self.desktop_host && self.commit_source_marker_enabled()?;
        let (task_id, task_dir) = reserve_next_task_dir(&self.paths.tasks_dir())?;
        // Reserving a previously used ID must not carry over a deleted task's grant.
        if let Some(endpoint) = &self.connection_mcp_endpoint {
            endpoint.revoke_task(&self.paths.project_id, &task_id);
        }
        let mut owned_task_dir = OwnedTaskDirectory::new(task_dir.clone());
        let key = crate::execution_plan::authoring_lock_key(&self.paths.project_id, &task_id);
        let _creation_guard = crate::execution_plan::acquire_plan_write_wait(&key)?;
        let title = input.title.filter(|value| !value.trim().is_empty());
        let task = TaskState {
            commit_source_marker_enabled,
            version: VERSION.to_string(),
            id: task_id.clone(),
            forge_naming: (input.origin == Some(crate::runtime::TaskOrigin::Forge)).then(|| {
                crate::runtime::ForgeNaming::Automatic {
                    fallback: title.clone(),
                }
            }),
            title,
            description: input.description.filter(|value| !value.trim().is_empty()),
            uuid: Some(generate_uuid()),
            origin: input.origin,
        };
        validate_task_state(&task)?;
        fs::create_dir_all(task_dir.join("authoring").as_std_path())?;
        write_json(&self.paths.task_file(&task_id), &task)?;
        fs::write(
            self.paths.requirement_file(&task_id).as_std_path(),
            input.requirement_content,
        )?;
        self.save_task_authoring_workflow_unlocked(
            &task_id,
            TaskAuthoringWorkflow {
                workflow: validated.raw.clone(),
                model_bindings,
            },
        )?;
        // Only forge_trial supplies the reviewed source, never a caller-provided
        // origin tag. The proof is covered by the same task rollback guard.
        if let Some(template) = trial_source {
            crate::workflow_dependency::runner::bind_trial(self, &task, template, &validated.raw)?;
        }
        self.record_created_task_workflow(validated.raw, input.workflow_template_id)?;
        let summary = self.task_summary(&task_id)?;
        owned_task_dir.disarm();
        (self.task_search_indexer)(&self.paths.task_dir(&task_id), &task_id);
        let created_at = crate::acp::events::current_timestamp();
        sqlite::index_task_activity_with_retry(
            &self.paths.task_dir(&task_id),
            &task_id,
            &created_at,
        );
        Ok(summary)
    }

    pub fn record_task_activity_index(&self, task_id: &str, activity_at: &str) {
        sqlite::index_task_activity_with_retry(&self.paths.task_dir(task_id), task_id, activity_at);
    }

    pub fn update_task_metadata(
        &self,
        task_id: &str,
        task_uuid: &str,
        title: &str,
        description: Option<&str>,
    ) -> Result<()> {
        let key = crate::execution_plan::authoring_lock_key(&self.paths.project_id, task_id);
        let _guard = crate::execution_plan::acquire_plan_write_wait(&key)?;
        let (dir, mut task) = self
            .checked_task_locator(task_id)
            .map_err(|_| ConversationTaskNotFound)?;
        anyhow::ensure!(
            task.uuid.as_deref() == Some(task_uuid) && !task_uuid.is_empty(),
            ConversationTaskNotFound
        );
        task.title = Some(title.to_string());
        if task.origin == Some(crate::runtime::TaskOrigin::Forge) {
            task.forge_naming = Some(crate::runtime::ForgeNaming::Manual);
        }
        if let Some(description) = description {
            task.description = Some(description.to_string());
        }
        validate_task_state(&task)?;
        let metadata_path = dir.join("authoring/conversation.json");
        if metadata_path.try_exists()? {
            crate::storage::with_file_lock(&metadata_path, || -> Result<()> {
                let mut metadata: ConversationMetadata = read_json(&metadata_path)?;
                if metadata.title_auto_generated {
                    metadata.title_auto_generated = false;
                    write_json(&metadata_path, &metadata)?;
                }
                Ok(())
            })?;
        }
        write_json(&self.paths.task_file(task_id), &task)?;
        (self.task_search_indexer)(&dir, task_id);
        Ok(())
    }

    pub fn save_task_workflow(&self, task_id: &str, workflow: WorkflowDsl) -> Result<TaskSummary> {
        let mut workflow = workflow;
        let mut model_bindings = WorkflowModelBindings::default();
        migrate_authoring_workflow(&mut workflow, &mut model_bindings, None)?;
        self.save_task_workflow_with_bindings(task_id, workflow, model_bindings)
    }

    pub fn save_task_workflow_with_bindings(
        &self,
        task_id: &str,
        mut workflow: WorkflowDsl,
        mut model_bindings: WorkflowModelBindings,
    ) -> Result<TaskSummary> {
        self.task_show(task_id)?;
        migrate_authoring_workflow(&mut workflow, &mut model_bindings, None)?;
        let validated = validate_authoring_workflow(workflow)?;
        resolve_workflow_profiles(&self.paths, &validated.raw, self.config.desktop_language)?;
        let store = self.load_workflow_template_store()?;
        validate_ai_dynamic_allowed_workflows(&validated.raw, &store)?;
        fs::create_dir_all(self.paths.task_dir(task_id).join("authoring").as_std_path())?;
        self.save_task_authoring_workflow(
            task_id,
            TaskAuthoringWorkflow {
                workflow: validated.raw,
                model_bindings,
            },
        )?;
        self.task_summary(task_id)
    }

    pub fn task_summaries(&self) -> Result<Vec<TaskSummary>> {
        let mut summaries = self
            .task_list()?
            .into_iter()
            .map(|task| self.task_summary(&task.id))
            .collect::<Result<Vec<_>>>()?;
        summaries.sort_by(|left, right| right.task.id.cmp(&left.task.id));
        Ok(summaries)
    }

    pub fn task_summary(&self, task_id: &str) -> Result<TaskSummary> {
        let task = self.task_show(task_id)?;
        let workflow_exists = self.paths.workflow_file(task_id).exists();
        let (workflow_error, workflow_validation_error) =
            self.workflow_validation_error(task_id)?;
        let workflow_valid = workflow_exists && workflow_error.is_none();
        let latest_run = self.latest_run(task_id)?;
        let resumable_run_id = self.find_resumable_run_id(task_id)?;
        let suggested_run_id = self.find_active_or_resumable_run_id(task_id)?;
        Ok(TaskSummary {
            task,
            workflow_exists,
            workflow_valid,
            workflow_error,
            workflow_validation_error,
            latest_run,
            resumable_run_id,
            suggested_run_id,
        })
    }

    pub fn run_list(&self, task_id: &str) -> Result<Vec<RunState>> {
        let mut runs: Vec<RunState> = self.read_json_dir_sorted(&self.paths.runs_dir(task_id))?;
        for run in &mut runs {
            if run.reconcile_legacy_execution() {
                write_json(&self.paths.run_file(task_id, &run.id), run)?;
            }
            validate_run_state(run)?;
        }
        Ok(runs)
    }

    pub fn latest_run(&self, task_id: &str) -> Result<Option<RunState>> {
        Ok(self.run_list(task_id)?.into_iter().last())
    }

    pub fn round_list(&self, task_id: &str, run_id: &str) -> Result<Vec<RoundState>> {
        self.read_json_dir_sorted_by_file(
            &self.paths.run_dir(task_id, run_id).join("rounds"),
            "round.json",
        )
    }

    pub fn node_list(&self, task_id: &str, run_id: &str, round_id: &str) -> Result<Vec<NodeState>> {
        let nodes_dir = self
            .paths
            .round_dir(task_id, run_id, round_id)
            .join("nodes");
        let mut nodes = Vec::new();
        if !nodes_dir.exists() {
            return Ok(nodes);
        }

        let mut node_dirs = fs::read_dir(nodes_dir.as_std_path())?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        node_dirs.sort();

        for node_dir in node_dirs {
            if !node_dir.is_dir() {
                continue;
            }
            let mut attempt_dirs = fs::read_dir(&node_dir)?
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .collect::<Vec<_>>();
            attempt_dirs.sort();
            if let Some(latest_attempt_dir) =
                attempt_dirs.into_iter().rev().find(|path| path.is_dir())
            {
                let node_file = latest_attempt_dir.join("node.json");
                if node_file.exists() {
                    let utf8 = Utf8PathBuf::from_path_buf(node_file)
                        .map_err(|_| anyhow!("path is not valid UTF-8"))?;
                    let node: NodeState = read_json(&utf8)?;
                    validate_node_state(&node)?;
                    nodes.push(node);
                }
            }
        }
        Ok(nodes)
    }

    pub fn attempt_list(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
    ) -> Result<Vec<NodeState>> {
        let mut attempts: Vec<NodeState> = self.read_json_dir_sorted_by_file(
            &self.paths.node_dir(task_id, run_id, round_id, node_id),
            "node.json",
        )?;
        for attempt in &attempts {
            validate_node_state(attempt)?;
        }
        attempts.sort_by(|left, right| left.attempt_id.cmp(&right.attempt_id));
        Ok(attempts)
    }

    pub fn attachment_list(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<Vec<String>> {
        let dir = self
            .paths
            .attachments_dir(task_id, run_id, round_id, node_id, attempt_id);
        if !dir.exists() {
            return Ok(Vec::new());
        }

        let mut names = fs::read_dir(dir.as_std_path())?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(ToOwned::to_owned))
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    }

    pub fn attachment_show(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        name: &str,
    ) -> Result<String> {
        let path = self
            .paths
            .attachments_dir(task_id, run_id, round_id, node_id, attempt_id)
            .join(name);
        self.artifact_show_path(path.as_path())
    }

    pub fn run_progress(&self, task_id: &str, run_id: &str) -> Result<Option<serde_json::Value>> {
        self.read_optional_json_value(&self.paths.run_progress_file(task_id, run_id))
    }

    pub fn run_events(&self, task_id: &str, run_id: &str) -> Result<Option<String>> {
        self.read_optional_text(&self.paths.run_events_file(task_id, run_id))
    }

    pub fn attempt_progress_events(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<Option<String>> {
        self.read_optional_text(
            &self
                .paths
                .progress_events_file(task_id, run_id, round_id, node_id, attempt_id),
        )
    }

    pub fn attempt_raw_stream(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<Option<String>> {
        self.read_optional_text(
            &self
                .paths
                .raw_stream_file(task_id, run_id, round_id, node_id, attempt_id),
        )
    }

    pub fn workflow_snapshot_show(&self, task_id: &str, run_id: &str) -> Result<Option<String>> {
        if !self.paths.run_file(task_id, run_id).exists() {
            return Ok(None);
        }
        Ok(Some(serde_json::to_string_pretty(
            &self.current_run_workflow(task_id, run_id)?,
        )?))
    }

    pub fn worker_ref_show(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<Option<String>> {
        let path = self
            .paths
            .worker_ref_file(task_id, run_id, round_id, node_id, attempt_id);
        if !path.exists() {
            return Ok(None);
        }
        let worker_ref: WorkerRefState = read_json(&path)?;
        validate_worker_ref_state(&worker_ref)?;
        Ok(Some(serde_json::to_string_pretty(&worker_ref)?))
    }

    pub fn runtime_log_show(&self) -> Result<Option<String>> {
        self.read_optional_text(&self.paths.runtime_log_file())
    }

    pub fn runtime_log_tail_show(&self, limit: usize) -> Result<Option<String>> {
        let path = self.paths.runtime_log_file();
        if !path.exists() {
            return Ok(None);
        }
        if limit == 0 {
            return Ok(Some(String::new()));
        }

        let mut file = fs::File::open(path.as_std_path())?;
        let file_len = file.metadata()?.len();
        if file_len == 0 {
            return Ok(Some(String::new()));
        }

        let mut position = file_len;
        let mut chunks = Vec::new();
        let mut newline_count = 0usize;
        let mut buffer = [0u8; 8192];

        while position > 0 && newline_count <= limit {
            let read_len = position.min(buffer.len() as u64) as usize;
            position -= read_len as u64;
            file.seek(SeekFrom::Start(position))?;
            file.read_exact(&mut buffer[..read_len])?;
            newline_count += buffer[..read_len]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count();
            chunks.push(buffer[..read_len].to_vec());
        }

        chunks.reverse();
        let text = String::from_utf8(chunks.concat())?;
        let normalized = text.strip_suffix('\n').unwrap_or(&text);
        let lines = normalized.lines().collect::<Vec<_>>();
        let start = lines.len().saturating_sub(limit);
        Ok(Some(lines[start..].join("\n")))
    }

    pub fn attempt_log(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        source: LogSource,
    ) -> Result<Option<String>> {
        match source {
            LogSource::ProgressEvents => {
                self.attempt_progress_events(task_id, run_id, round_id, node_id, attempt_id)
            }
            LogSource::RawStream => {
                self.attempt_raw_stream(task_id, run_id, round_id, node_id, attempt_id)
            }
        }
    }

    pub fn attempt_log_exists(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        source: LogSource,
    ) -> bool {
        match source {
            LogSource::ProgressEvents => self
                .paths
                .progress_events_file(task_id, run_id, round_id, node_id, attempt_id)
                .exists(),
            LogSource::RawStream => self
                .paths
                .raw_stream_file(task_id, run_id, round_id, node_id, attempt_id)
                .exists(),
        }
    }

    pub fn attempt_log_tail(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        source: LogSource,
        limit: usize,
    ) -> Result<Option<String>> {
        Ok(self
            .attempt_log(task_id, run_id, round_id, node_id, attempt_id, source)?
            .map(|content| tail_text(&content, limit)))
    }

    pub fn provider_output(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<Option<String>> {
        if let Some(progress) = self.attempt_log(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            LogSource::ProgressEvents,
        )? {
            return Ok(Some(progress));
        }
        self.attempt_log(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            LogSource::RawStream,
        )
    }

    pub fn current_attempt_selection(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> Result<Option<(String, String, String)>> {
        let run = self.run_status(task_id, run_id)?;
        match (run.current_round, run.current_node, run.current_attempt) {
            (Some(round_id), Some(node_id), Some(attempt_id)) => {
                Ok(Some((round_id, node_id, attempt_id)))
            }
            _ => Ok(None),
        }
    }

    pub fn node_runtime_summary(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        workflow: &WorkflowDsl,
        node_id: &str,
    ) -> Result<NodeRuntimeSummary> {
        let attempts = self.attempt_list(task_id, run_id, round_id, node_id)?;
        let latest_attempt = attempts.last().cloned();
        let outgoing_edges = workflow
            .edges
            .iter()
            .filter(|edge| edge.from == node_id)
            .map(|edge| NodeEdgeSummary {
                to: edge.to.clone(),
                on: edge.on,
            })
            .collect::<Vec<_>>();
        Ok(NodeRuntimeSummary {
            latest_attempt,
            attempts,
            outgoing_edges,
        })
    }

    pub fn artifact_show_path(&self, path: &Utf8Path) -> Result<String> {
        Ok(fs::read_to_string(path)?)
    }

    pub fn artifact_show(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        name: &str,
    ) -> Result<String> {
        let artifact_name = logical_artifact_name(name);
        let path = self.paths.artifact_file(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            artifact_name,
        );
        self.artifact_show_path(&path)
    }

    pub fn artifact_list(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<Vec<String>> {
        let dir = self
            .paths
            .artifacts_dir(task_id, run_id, round_id, node_id, attempt_id);
        if !dir.exists() {
            return Ok(Vec::new());
        }

        let mut names = fs::read_dir(dir.as_std_path())?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(ToOwned::to_owned))
            .map(|name| logical_artifact_name(&name).to_string())
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    }

    fn run_projection(path: &Utf8Path) -> Result<(RunState, bool)> {
        let mut run: RunState = read_json(path)?;
        let migrated = run.reconcile_legacy_execution();
        validate_run_state(&run)?;
        Ok((run, migrated))
    }

    /// A lifecycle query can project a legacy Run but cannot publish Runtime state.
    pub fn read_run_status(&self, task_id: &str, run_id: &str) -> Result<RunState> {
        Self::run_projection(&self.paths.run_file(task_id, run_id)).map(|(run, _)| run)
    }

    pub fn run_status(&self, task_id: &str, run_id: &str) -> Result<RunState> {
        let path = self.paths.run_file(task_id, run_id);
        let (run, migrated) = Self::run_projection(&path)?;
        if migrated {
            write_json(&path, &run)?;
        }
        Ok(run)
    }

    pub fn pause_all_running_sessions(&self) -> Result<Vec<RunState>> {
        let mut paused = Vec::new();
        for task in self.task_list()? {
            let Ok(runs) = self.run_list(&task.id) else {
                continue;
            };
            for run in runs {
                if run.status != RunStatus::Running {
                    continue;
                }
                if let Ok(paused_run) =
                    self.run_pause(&task.id, &run.id, PauseReason::ProcessInterrupted)
                {
                    paused.push(paused_run);
                }
            }
        }
        Ok(paused)
    }

    pub fn stop_all_running_sessions(&self) -> Result<Vec<RunState>> {
        let paused = self.pause_all_running_sessions()?;
        self.close_active_runtime_connections()?;
        Ok(paused)
    }

    pub fn close_active_runtime_connections(&self) -> Result<()> {
        self.cancel_all_active_acp_attempts_best_effort();
        acp_client::close_all_connections_bounded()?;
        Ok(())
    }

    pub fn recover_interrupted_running_sessions(&self) -> Result<Vec<RunState>> {
        let paused = self.pause_all_running_sessions()?;
        self.cancel_all_active_acp_attempts_best_effort();
        Ok(paused)
    }

    fn interrupt_run_descendants_best_effort(
        &self,
        task_id: &str,
        run_id: &str,
        run: &RunState,
        reason: PauseReason,
        cleanup: Option<AttemptPauseCleanup>,
    ) {
        let (Some(round_id), Some(node_id), Some(attempt_id)) =
            (&run.current_round, &run.current_node, &run.current_attempt)
        else {
            return;
        };
        let mut offers = self.publish_committed_attempt_resume_requests(run);
        offers.extend(self.update_dynamic_descendants_best_effort(
            task_id, run_id, round_id, node_id, attempt_id, reason, run,
        ));
        #[cfg(test)]
        let _ = orchestrator::pause_cleanup_test_hook();
        if let Some(cleanup) = cleanup {
            self.settle_attempt_pause_cleanup_best_effort(cleanup);
        }
        self.publish_runtime_resume_offers(&offers);
    }

    fn capture_attempt_pause_cleanup(
        &self,
        attempt_dir: Utf8PathBuf,
    ) -> Option<AttemptPauseCleanup> {
        match crate::acp::events::read_lifecycle_header_snapshot(
            &attempt_dir.join("acp.snapshot.json"),
        ) {
            Ok(lifecycle) => Some(AttemptPauseCleanup {
                prompt: acp_client::capture_prompt_cancellation(&attempt_dir),
                attempt_dir,
                lifecycle,
            }),
            Err(error) => {
                tracing::warn!(code = "ACP_PAUSE_CLEANUP_CAPTURE_FAILED", error = %error, attempt_dir = %attempt_dir, "paused attempt cleanup target unavailable");
                None
            }
        }
    }

    fn settle_attempt_pause_cleanup_best_effort(&self, cleanup: AttemptPauseCleanup) {
        if let Some(prompt) = cleanup.prompt {
            prompt.request_cancel();
        }
        if let Err(error) = crate::acp::events::persist_session_terminal_if_current(
            &cleanup.attempt_dir.join("acp.snapshot.json"),
            cleanup.lifecycle.as_ref(),
            crate::acp::events::AcpLatestTurnStatus::Cancelled,
            "cancelled",
            &crate::acp::events::current_timestamp(),
        ) {
            tracing::warn!(code = "ACP_CANCELLED_SNAPSHOT_FAILED", error = %error, attempt_dir = %cleanup.attempt_dir, "paused attempt snapshot cleanup failed");
        }
    }

    fn update_dynamic_descendants_best_effort(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        pause_reason: PauseReason,
        run: &RunState,
    ) -> Vec<runtime_resume::RuntimeResumeOffer> {
        let graph_path = self
            .paths
            .dynamic_graph_file(task_id, run_id, round_id, node_id, attempt_id);
        let Ok(state_lock) = dynamic_state_lock_for(
            &self.paths.runtime_root,
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
        ) else {
            return Vec::new();
        };
        let _guard = state_lock.lock();
        if !self.run_status(task_id, run_id).is_ok_and(|current| {
            current.status == RunStatus::Paused
                && current.execution == run.execution
                && current.uuid == run.uuid
                && current.task_uuid == run.task_uuid
        }) {
            return Vec::new();
        }
        let Ok(mut graph) = load_dynamic_graph(&graph_path, &self.paths.repo_root) else {
            return Vec::new();
        };
        let interrupted_nodes = graph
            .nodes
            .iter()
            .map(|dynamic_node| {
                let cleanup = dynamic_leaf_is_active(dynamic_node.status)
                    .then(|| {
                        self.capture_attempt_pause_cleanup(self.paths.dynamic_node_attempt_dir(
                            task_id,
                            run_id,
                            round_id,
                            node_id,
                            attempt_id,
                            &dynamic_node.id,
                            &orchestrator::dynamic_attempt_id(dynamic_node),
                        ))
                    })
                    .flatten();
                (cleanup, dynamic_node.child_run_id.clone())
            })
            .collect::<Vec<_>>();

        orchestrator::pause_dynamic_graph_runtime_state(&mut graph, pause_reason);
        if let Err(error) = write_json(&graph_path, &graph) {
            tracing::warn!(error = %error, project_id = %self.paths.project_id, task_id, run_id, node_id, attempt_id, "dynamic pause commit failed");
            return Vec::new();
        }
        drop(_guard);
        let offers = self.publish_committed_attempt_resume_requests(run);
        orchestrator::project_current_dynamic_pause_best_effort(
            self, task_id, run_id, round_id, node_id, attempt_id,
        );

        #[cfg(test)]
        let _ = orchestrator::pause_cleanup_test_hook();

        for (cleanup, child_run_id) in interrupted_nodes {
            if let Some(cleanup) = cleanup {
                self.settle_attempt_pause_cleanup_best_effort(cleanup);
            }
            if let Some(child_run_id) = child_run_id {
                if let Err(error) = self.run_pause(task_id, &child_run_id, pause_reason) {
                    tracing::warn!(error = %error, task_id, run_id, child_run_id, "dynamic child pause cleanup failed");
                }
            }
        }
        offers
    }

    pub fn run_pause(&self, task_id: &str, run_id: &str, reason: PauseReason) -> Result<RunState> {
        self.run_pause_with_descendants(task_id, run_id, reason, true, false)
    }

    /// Commits this Run's stop fence. Bounded tree traversal owns descendant
    /// discovery and cancellation separately, without recursive metadata reads.
    pub(crate) fn pause_run_state(
        &self,
        task_id: &str,
        run_id: &str,
        reason: PauseReason,
    ) -> Result<RunState> {
        self.run_pause_with_descendants(task_id, run_id, reason, false, false)
    }

    // Claim the exact existing directories before publishing an interrupted Run.
    // An unrelated process cannot lend us a writer, even if our local registry
    // is empty. A local Stop may share its executor's writer and never needs
    // healthy history. Recover-and-continue also needs permission to resume.
    fn interrupted_writers(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        resume: bool,
    ) -> Result<Vec<crate::acp::ownership::AttemptLease>> {
        use crate::acp::ownership::{AttemptLease, valid_component};
        anyhow::ensure!(
            [task_id, run_id, round_id, node_id, attempt_id]
                .into_iter()
                .all(valid_component),
            crate::acp::timeline::maintenance::MaintenanceError::InvalidScope
        );
        let mut leases = Vec::new();
        let mut claim = |dir: Utf8PathBuf| -> Result<()> {
            if dir.try_exists()? {
                let lease = AttemptLease::try_write(&dir)?;
                if resume {
                    orchestrator::verify_resume_history(&lease)?;
                }
                leases.push(lease);
            }
            Ok(())
        };
        claim(
            self.paths
                .attempt_dir(task_id, run_id, round_id, node_id, attempt_id),
        )?;
        let graph = self
            .paths
            .dynamic_graph_file(task_id, run_id, round_id, node_id, attempt_id);
        if graph.try_exists()? {
            let graph = crate::dynamic_store::dynamic_graph_from_snapshot(read_json(&graph)?)?;
            for leaf in graph
                .nodes
                .iter()
                .filter(|node| dynamic_leaf_is_active(node.status))
            {
                anyhow::ensure!(
                    valid_component(&leaf.id),
                    crate::acp::timeline::maintenance::MaintenanceError::InvalidScope
                );
                claim(self.paths.dynamic_node_attempt_dir(
                    task_id,
                    run_id,
                    round_id,
                    node_id,
                    attempt_id,
                    &leaf.id,
                    &orchestrator::dynamic_attempt_id(leaf),
                ))?;
            }
        }
        Ok(leases)
    }

    fn run_pause_with_descendants(
        &self,
        task_id: &str,
        run_id: &str,
        reason: PauseReason,
        interrupt_descendants: bool,
        resume: bool,
    ) -> Result<RunState> {
        loop {
            let observed = self.read_run_status(task_id, run_id)?;
            if observed.status != RunStatus::Running {
                self.finish_runtime_candidate_best_effort(
                    task_id,
                    run_id,
                    observed.execution.recovery_candidate_token.as_deref(),
                );
                return Ok(observed);
            }
            let (Some(round_id), Some(node_id), Some(attempt_id)) = (
                observed.current_round.clone(),
                observed.current_node.clone(),
                observed.current_attempt.clone(),
            ) else {
                return Err(anyhow!("running run has no current attempt locator"));
            };
            let _writers = (reason == PauseReason::ProcessInterrupted)
                .then(|| {
                    self.interrupted_writers(
                        task_id,
                        run_id,
                        &round_id,
                        &node_id,
                        &attempt_id,
                        resume,
                    )
                })
                .transpose()?;
            let state_lock =
                attempt_runtime_state_lock(self, task_id, run_id, &round_id, &node_id, &attempt_id);
            let guard = state_lock
                .lock()
                .map_err(|_| anyhow!("attempt runtime state lock poisoned"))?;
            let mut run = self.read_run_status(task_id, run_id)?;
            if run.status != RunStatus::Running {
                drop(guard);
                self.finish_runtime_candidate_best_effort(
                    task_id,
                    run_id,
                    run.execution.recovery_candidate_token.as_deref(),
                );
                return Ok(run);
            }
            if run.current_round.as_deref() != Some(round_id.as_str())
                || run.current_node.as_deref() != Some(node_id.as_str())
                || run.current_attempt.as_deref() != Some(attempt_id.as_str())
            {
                drop(guard);
                continue;
            }

            let cleanup = interrupt_descendants
                .then(|| {
                    self.capture_attempt_pause_cleanup(self.paths.attempt_dir(
                        task_id,
                        run_id,
                        &round_id,
                        &node_id,
                        &attempt_id,
                    ))
                })
                .flatten();
            let now = now_rfc3339_like();
            run.status = RunStatus::Paused;
            run.outcome = None;
            run.pause_reason = Some(reason);
            run.updated_at = now.clone();
            run.transition_current_execution(RuntimeExecutionPhase::Paused, now.clone())?;
            validate_run_state(&run)?;
            write_json(&self.paths.run_file(task_id, run_id), &run)?;

            let round_path = self.paths.round_file(task_id, run_id, &round_id);
            let mut round: RoundState = read_json(&round_path)?;
            round.status = RunStatus::Paused;
            round.outcome = None;
            validate_round_state(&round)?;
            write_json(&round_path, &round)?;

            let node_path = self
                .paths
                .node_file(task_id, run_id, &round_id, &node_id, &attempt_id);
            if node_path.exists() {
                let mut node: NodeState = read_json(&node_path)?;
                if node.status != RunStatus::Completed {
                    node.status = RunStatus::Paused;
                    node.outcome = None;
                    node.runtime_execution_id = None;
                    node.finished_at = Some(now);
                    validate_node_state(&node)?;
                    write_node_state(&node_path, &node)?;
                }
            }
            drop(guard);

            self.publish_committed_run_pause(&run);
            if interrupt_descendants {
                self.interrupt_run_descendants_best_effort(task_id, run_id, &run, reason, cleanup);
            } else {
                self.publish_committed_attempt_resume_requests(&run);
            }
            self.finish_runtime_candidate_best_effort(
                task_id,
                run_id,
                run.execution.recovery_candidate_token.as_deref(),
            );
            return Ok(run);
        }
    }

    pub fn pause_attempt_runtime_state(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        reason: PauseReason,
    ) -> Result<()> {
        self.pause_attempt_runtime_state_with_policy(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            reason,
            AttemptRuntimePausePolicy::CurrentAttempt,
        )
        .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pause_attempt_runtime_state_if_active_execution(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        execution_id: &str,
        reason: PauseReason,
    ) -> Result<AttemptRuntimePauseResult> {
        self.pause_attempt_runtime_state_if_active_driver(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            Some(execution_id),
            None,
            reason,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pause_attempt_runtime_state_if_active_driver(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        id: Option<&str>,
        completed_revision: Option<u64>,
        reason: PauseReason,
    ) -> Result<AttemptRuntimePauseResult> {
        self.pause_attempt_runtime_state_with_policy(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            reason,
            AttemptRuntimePausePolicy::ActiveExecution {
                id,
                completed_revision,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pause_attempt_runtime_state_if_paused_manual_check(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        reason: PauseReason,
    ) -> Result<AttemptRuntimePauseResult> {
        self.pause_attempt_runtime_state_with_policy(
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            reason,
            AttemptRuntimePausePolicy::PausedManualCheck,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn pause_attempt_runtime_state_with_policy(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        reason: PauseReason,
        policy: AttemptRuntimePausePolicy<'_>,
    ) -> Result<AttemptRuntimePauseResult> {
        let state_lock =
            attempt_runtime_state_lock(self, task_id, run_id, round_id, node_id, attempt_id);
        let guard = state_lock
            .lock()
            .map_err(|_| anyhow!("attempt runtime state lock poisoned"))?;
        let now = now_rfc3339_like();
        let node_path = self
            .paths
            .node_file(task_id, run_id, round_id, node_id, attempt_id);
        let mut node = if node_path.exists() {
            Some(read_json::<NodeState>(&node_path)?)
        } else {
            None
        };
        let run_path = self.paths.run_file(task_id, run_id);
        let mut run = if run_path.exists() {
            Some(read_json::<RunState>(&run_path)?)
        } else {
            None
        };
        let locator_matches = run.as_ref().is_some_and(|run| {
            run.current_round.as_deref() == Some(round_id)
                && run.current_node.as_deref() == Some(node_id)
                && run.current_attempt.as_deref() == Some(attempt_id)
        });
        let active_attempt = locator_matches
            && run
                .as_ref()
                .is_some_and(|run| run.status == RunStatus::Running);
        let paused_manual_check = locator_matches
            && run
                .as_ref()
                .is_some_and(|run| run.status == RunStatus::Paused)
            && node
                .as_ref()
                .is_some_and(|node| node.status == RunStatus::Paused && node.manual_check_pending);
        let policy_matches = match policy {
            AttemptRuntimePausePolicy::CurrentAttempt => true,
            AttemptRuntimePausePolicy::ActiveExecution {
                id,
                completed_revision,
            } => {
                // Live provider callbacks may move the phase within one execution.
                // Once completed, the ID belongs to the receipt, not the driver:
                // a newer admission must also fence late error convergence.
                active_attempt
                    && node.as_ref().is_some_and(|node| {
                        node.runtime_execution_id.as_deref() == id
                            && (node.status != RunStatus::Completed
                                || run.as_ref().is_some_and(|run| match completed_revision {
                                    Some(revision) => run.execution.revision <= revision,
                                    None => {
                                        run.execution.phase != RuntimeExecutionPhase::Transitioning
                                    }
                                }))
                    })
            }
            AttemptRuntimePausePolicy::PausedManualCheck => paused_manual_check,
        };
        if !policy_matches {
            return Ok(AttemptRuntimePauseResult::Superseded);
        }

        if let Some(run) = run.as_mut() {
            if active_attempt || matches!(policy, AttemptRuntimePausePolicy::PausedManualCheck) {
                run.status = RunStatus::Paused;
                run.outcome = None;
                run.pause_reason = Some(reason);
                run.updated_at = now.clone();
                run.transition_current_execution(RuntimeExecutionPhase::Paused, now.clone())?;
                validate_run_state(&run)?;
                write_json(&run_path, &run)?;
            }
        }

        let round_path = self.paths.round_file(task_id, run_id, round_id);
        if round_path.exists() {
            let mut round: RoundState = read_json(&round_path)?;
            if round.status == RunStatus::Running {
                round.status = RunStatus::Paused;
                validate_round_state(&round)?;
                write_json(&round_path, &round)?;
            }
        }

        // Pending review, like a completed result, still owns the signed
        // receipt. A failed submission pauses the run, not the worker again.
        if let Some(node) = node.as_mut()
            && node.status != RunStatus::Completed
            && !node.manual_check_pending
        {
            node.status = RunStatus::Paused;
            node.outcome = None;
            node.runtime_execution_id = None;
            node.finished_at = Some(now.clone());
            validate_node_state(&node)?;
            write_node_state(&node_path, &node)?;
        }

        let run_became_inactive =
            active_attempt || matches!(policy, AttemptRuntimePausePolicy::PausedManualCheck);
        let recovery_candidate_token = run
            .as_ref()
            .and_then(|run| run.execution.recovery_candidate_token.clone());
        drop(guard);
        if run_became_inactive {
            if let Some(run) = run.as_ref() {
                self.publish_committed_attempt_pause(run);
            }
        }
        if run_became_inactive {
            self.finish_runtime_candidate_best_effort(
                task_id,
                run_id,
                recovery_candidate_token.as_deref(),
            );
        }
        Ok(AttemptRuntimePauseResult::Converged {
            paused_at: run.map_or(now, |run| run.updated_at),
        })
    }

    fn publish_committed_attempt_pause(&self, run: &RunState) {
        self.publish_committed_run_pause(run);
        self.publish_committed_attempt_resume_requests(run);
    }

    fn publish_committed_run_pause(&self, run: &RunState) {
        let Ok(current) = self.run_status(&run.task_id, &run.id) else {
            return;
        };
        if current.status != RunStatus::Paused
            || current.execution != run.execution
            || current.uuid != run.uuid
            || current.task_uuid != run.task_uuid
        {
            return;
        }
        let (Some(round_id), Some(node_id), Some(attempt_id), Some(pause_reason)) = (
            run.current_round.as_ref(),
            run.current_node.as_ref(),
            run.current_attempt.as_ref(),
            run.pause_reason,
        ) else {
            return;
        };
        // This is a state notification, not an intervention or a metrics fact.
        self.emit_lifecycle_event(RuntimeLifecycleEvent::RunPaused {
            event_id: format!(
                "{}:{}:{}:pause:{}",
                self.paths.project_id, run.task_id, run.id, run.execution.revision
            ),
            occurred_at: run.updated_at.clone(),
            scheduled_occurrence_id: None,
            project_id: self.paths.project_id.clone(),
            task_id: run.task_id.clone(),
            task_uuid: run.task_uuid.clone(),
            run_id: run.id.clone(),
            round_id: round_id.clone(),
            node_id: node_id.clone(),
            attempt_id: attempt_id.clone(),
            node_label: node_id.clone(),
            pause_reason,
            task_title: None,
        });
    }

    fn publish_committed_attempt_resume_requests(
        &self,
        run: &RunState,
    ) -> Vec<runtime_resume::RuntimeResumeOffer> {
        if !self.run_status(&run.task_id, &run.id).is_ok_and(|current| {
            current.status == RunStatus::Paused
                && current.execution == run.execution
                && current.uuid == run.uuid
                && current.task_uuid == run.task_uuid
        }) {
            return Vec::new();
        }
        let (Some(round_id), Some(node_id), Some(attempt_id)) = (
            run.current_round.as_ref(),
            run.current_node.as_ref(),
            run.current_attempt.as_ref(),
        ) else {
            return Vec::new();
        };
        let owner: NodeState = match read_json(&self.paths.node_file(
            &run.task_id,
            &run.id,
            round_id,
            node_id,
            attempt_id,
        )) {
            Ok(node) => node,
            Err(_) => return Vec::new(),
        };
        if owner.node_type == crate::domain::NodeType::AiDynamic {
            // Read the committed graph once for the whole pause, including startup
            // recovery where no old prompt remains to publish individual leaves.
            let Ok(graph) = load_dynamic_graph(
                &self.paths.dynamic_graph_file(
                    &run.task_id,
                    &run.id,
                    round_id,
                    node_id,
                    attempt_id,
                ),
                &self.paths.repo_root,
            ) else {
                return Vec::new();
            };
            let node_ids = graph
                .nodes
                .iter()
                .filter(|node| {
                    node.status == crate::dynamic::DynamicNodeStatus::Paused
                        && node.outcome.is_none()
                })
                .map(|node| node.id.clone())
                .collect::<Vec<_>>();
            return self.publish_dynamic_runtime_resume_requests(run, &graph, &node_ids);
        } else if let Some(offer) = self.runtime_resume_offer_for_run(run) {
            self.publish_runtime_resume_offer(&offer);
            return vec![offer];
        }
        Vec::new()
    }

    pub fn pause_dynamic_attempt_runtime_state(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        outer_node_id: &str,
        outer_attempt_id: &str,
        node_id: &str,
        attempt_id: &str,
        reason: PauseReason,
    ) -> Result<()> {
        pause_dynamic_leaf_runtime_state(
            self,
            task_id,
            run_id,
            round_id,
            outer_node_id,
            outer_attempt_id,
            node_id,
            attempt_id,
            reason,
        )
    }

    pub fn fixed_resume_is_starting(&self, task_id: &str, run_id: &str) -> bool {
        orchestrator::fixed_run_continue_is_starting(&self.paths.runtime_root, task_id, run_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn dynamic_resume_target_is_active(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        outer_node_id: &str,
        outer_attempt_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<bool> {
        dynamic_resume_target_is_active(
            &self.paths.runtime_root,
            task_id,
            run_id,
            round_id,
            outer_node_id,
            outer_attempt_id,
            node_id,
            attempt_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pause_dynamic_attempt_runtime_state_if_active_execution(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        outer_node_id: &str,
        outer_attempt_id: &str,
        node_id: &str,
        execution_id: &str,
        reason: PauseReason,
    ) -> Result<bool> {
        pause_dynamic_leaf_runtime_state_if_active_execution(
            self,
            task_id,
            run_id,
            round_id,
            outer_node_id,
            outer_attempt_id,
            node_id,
            execution_id,
            reason,
        )
    }

    pub fn request_attempt_prompt_cancel_best_effort(&self, attempt_dir: &Utf8Path) {
        if let Err(error) = acp_client::cancel_attempt_prompt(attempt_dir) {
            tracing::warn!(code = "ACP_PROMPT_CANCEL_FAILED", error = %error, attempt_dir = %attempt_dir, "paused attempt prompt cleanup failed");
        }
    }

    pub fn persist_cancelled_session_snapshot_best_effort(&self, attempt_dir: &Utf8Path) {
        if let Err(error) = self.persist_cancelled_session_snapshot(attempt_dir) {
            tracing::warn!(code = "ACP_CANCELLED_SNAPSHOT_FAILED", error = %error, attempt_dir = %attempt_dir, "paused attempt snapshot cleanup failed");
        }
    }

    pub fn persist_cancelled_session_snapshot(&self, attempt_dir: &Utf8Path) -> Result<()> {
        self.persist_cancelled_session_file(&attempt_dir.join("acp.snapshot.json"))
    }

    fn persist_cancelled_session_file(&self, path: &Utf8Path) -> Result<()> {
        let now = crate::acp::events::current_timestamp();
        crate::acp::events::persist_session_terminal(
            path,
            crate::acp::events::AcpLatestTurnStatus::Cancelled,
            "cancelled",
            &now,
        )?;
        Ok(())
    }

    /// 取消单个 attempt 的活动 ACP 会话（prompt 取消 + cancelled 快照，best-effort）。
    ///
    /// workspace 级（[`Self::cancel_all_active_acp_attempts_best_effort`]）与 run 级
    /// （[`Self::cancel_active_acp_attempts_for_run_best_effort`]）共用的逐 attempt 收尾。
    fn cancel_attempt_acp_session_best_effort(&self, attempt_dir: &Utf8Path) {
        if !attempt_dir.exists() || !self.attempt_has_active_acp_session(attempt_dir) {
            return;
        }
        self.request_attempt_prompt_cancel_best_effort(attempt_dir);
        self.persist_cancelled_session_snapshot_best_effort(attempt_dir);
    }

    pub fn cancel_all_active_acp_attempts_best_effort(&self) {
        let Ok(tasks) = self.task_list() else {
            return;
        };
        for task in tasks {
            let Ok(runs) = self.run_list(&task.id) else {
                continue;
            };
            for run in runs {
                let Ok(rounds) = self.round_list(&task.id, &run.id) else {
                    continue;
                };
                for round in rounds {
                    let Ok(nodes) = self.node_list(&task.id, &run.id, &round.id) else {
                        continue;
                    };
                    for node in nodes {
                        let Ok(attempts) =
                            self.attempt_list(&task.id, &run.id, &round.id, &node.node_id)
                        else {
                            continue;
                        };
                        for attempt in attempts {
                            let attempt_dir = self.paths.attempt_dir(
                                &task.id,
                                &run.id,
                                &round.id,
                                &node.node_id,
                                &attempt.attempt_id,
                            );
                            self.cancel_attempt_acp_session_best_effort(attempt_dir.as_path());
                        }
                    }
                }
            }
        }
    }

    /// 定点取消单个 run 的活动 ACP 会话（task 级生命周期收尾专用）。
    ///
    /// 与 [`Self::cancel_all_active_acp_attempts_best_effort`]（workspace 级：应用关闭 / 全局恢复
    /// 场景，扫描全部 task/run 历史）不同，本方法只遍历目标 run 自身的 rounds/nodes/attempts
    /// （有界：单个会话 run 的历史），不影响同工作区其他会话/任务的活动 ACP 会话。
    pub fn cancel_active_acp_attempts_for_run_best_effort(&self, task_id: &str, run_id: &str) {
        let Ok(rounds) = self.round_list(task_id, run_id) else {
            return;
        };
        for round in rounds {
            let Ok(nodes) = self.node_list(task_id, run_id, &round.id) else {
                continue;
            };
            for node in nodes {
                let Ok(attempts) = self.attempt_list(task_id, run_id, &round.id, &node.node_id)
                else {
                    continue;
                };
                for attempt in attempts {
                    let attempt_dir = self.paths.attempt_dir(
                        task_id,
                        run_id,
                        &round.id,
                        &node.node_id,
                        &attempt.attempt_id,
                    );
                    self.cancel_attempt_acp_session_best_effort(attempt_dir.as_path());
                }
            }
        }
    }

    fn attempt_has_active_acp_session(&self, attempt_dir: &Utf8Path) -> bool {
        if acp_client::prompt_activity(attempt_dir).is_some() {
            return true;
        }
        let path = ["acp.snapshot.json", "acp.session.json"]
            .into_iter()
            .map(|name| attempt_dir.join(name))
            .find(|path| path.exists());
        path.and_then(|path| crate::acp::events::read_session_metadata_value(&path, None).ok())
            .is_some_and(|metadata| {
                metadata
                    .get("sessionId")
                    .and_then(serde_json::Value::as_str)
                    .is_some()
                    && metadata
                        .get("latestTurnStatus")
                        .and_then(serde_json::Value::as_str)
                        == Some("none")
            })
    }

    pub fn run_open_session(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<String> {
        let worker_ref: WorkerRefState = read_json(
            &self
                .paths
                .worker_ref_file(task_id, run_id, round_id, node_id, attempt_id),
        )?;
        validate_worker_ref_state(&worker_ref)?;
        if !worker_ref.supports_open_session {
            bail!("provider does not support open-session");
        }
        if let Some(command) = worker_ref.open_command.as_ref() {
            return Ok(command.clone());
        }
        let session_ref = crate::domain::SessionRef {
            provider: worker_ref.provider.clone(),
            mode: worker_ref.mode,
            supports_open_session: worker_ref.supports_open_session,
            supports_continue_session: worker_ref.supports_continue_session,
            continue_ref: worker_ref.continue_ref.clone(),
            open_command: worker_ref.open_command.clone(),
        };
        self.provider_for_id(&worker_ref.provider)?
            .build_continue_command(&session_ref)?
            .ok_or_else(|| anyhow!("provider did not return an open-session command"))
    }

    pub fn prepare_acp_prompt_for_attempt(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        prompt: impl Into<crate::provider::ConversationPromptInput>,
        prompt_id: Option<String>,
        continue_ref: Option<serde_json::Value>,
    ) -> Result<PreparedAcpPrompt> {
        self.ensure_attempt_writable(task_id, run_id, round_id, node_id, attempt_id)?;
        let workflow = self::state_access::load_run_workflow(self, task_id, run_id)?;
        let validated = validate_workflow_snapshot(workflow)?;
        self.validate_workflow_agents(&validated)?;
        let round: RoundState = read_json(&self.paths.round_file(task_id, run_id, round_id))?;
        let node: NodeState = read_json(
            &self
                .paths
                .node_file(task_id, run_id, round_id, node_id, attempt_id),
        )?;
        validate_round_state(&round)?;
        validate_node_state(&node)?;
        let run: RunState = read_json(&self.paths.run_file(task_id, run_id))?;
        validate_run_state(&run)?;
        let input = prompt.into();
        let text =
            crate::provider::conversation_agent_prompt_text(&input, self.config.desktop_language);
        let mut invocation = self::node_executor::build_worker_invocation(
            self,
            task_id,
            &run,
            &round,
            attempt_id,
            &validated,
            node_id,
            SessionMode::Continue,
            continue_ref,
            Some(text),
            prompt_id,
            Some(input),
            PromptVisibility::Visible,
            UserPromptRenderMode::UserMessage,
            Vec::new(),
            None,
            None,
        )?;
        invocation.turn_control_mode = crate::domain::TurnControlMode::NonRuntimeControlled;
        invocation.runtime_control_intent = crate::provider::RuntimeControlIntent::ManualFollowUp;
        // 追问不重放任务级隐藏上下文（首条 prompt 的区段已在会话历史里）。例外是 Forge
        // 会话的基线 Spec：它逐轮变化、必须随每条消息携带，不能跟着一起清掉。
        invocation.extra_hidden_sections.retain(|section| {
            section.title == forge_service::FORGE_BASELINE_SECTION_TITLE
                || section
                    .title
                    .starts_with(crate::acp::commands::INLINE_SKILL_TITLE)
        });
        invocation
            .extra_hidden_sections
            .extend(crate::provider::connection_hidden_sections(
                &run.connection_specs,
                self.config.desktop_language,
            ));
        let prompt = prepare_prompt_bundle(&mut invocation)?;
        Ok(PreparedAcpPrompt {
            prompt,
            adapter_workspace_dir: invocation.adapter_workspace_dir,
            session_workspace_dir: invocation.workspace_dir,
            workspace_resolution_dir: invocation.workspace_resolution_dir,
            mcp_servers: invocation.mcp_servers,
        })
    }

    pub fn prepare_dynamic_acp_prompt_for_attempt(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        outer_node_id: &str,
        outer_attempt_id: &str,
        dynamic_node_id: &str,
        dynamic_attempt_id: &str,
        prompt: impl Into<crate::provider::ConversationPromptInput>,
        prompt_id: Option<String>,
        continue_ref: Option<serde_json::Value>,
    ) -> Result<PreparedAcpPrompt> {
        self.ensure_attempt_writable(task_id, run_id, round_id, outer_node_id, outer_attempt_id)?;
        prepare_dynamic_acp_prompt(
            self,
            task_id,
            run_id,
            round_id,
            outer_node_id,
            outer_attempt_id,
            dynamic_node_id,
            dynamic_attempt_id,
            prompt.into(),
            prompt_id,
            continue_ref,
        )
    }

    pub fn run_continue(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        prompt: Option<String>,
    ) -> Result<RunState> {
        orchestrator_run_continue(
            self,
            task_id,
            run_id,
            prompt_id,
            prompt,
            Vec::new(),
            None,
            None,
        )
    }

    pub fn run_continue_with_prompt_input(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        input: Option<ConversationPromptInput>,
    ) -> Result<RunState> {
        orchestrator_run_continue_with_prompt_input(self, task_id, run_id, prompt_id, input)
    }

    pub fn run_continue_with_model_override(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        prompt: Option<String>,
        model_override: Option<String>,
    ) -> Result<RunState> {
        orchestrator_run_continue(
            self,
            task_id,
            run_id,
            prompt_id,
            prompt,
            Vec::new(),
            model_override,
            None,
        )
    }

    pub fn run_continue_with_config_overrides(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        prompt: Option<String>,
        model_override: Option<String>,
        permission_mode_override: Option<String>,
    ) -> Result<RunState> {
        orchestrator_run_continue(
            self,
            task_id,
            run_id,
            prompt_id,
            prompt,
            Vec::new(),
            model_override,
            permission_mode_override,
        )
    }

    /// Attempts that a continuation can reuse (including the last terminal-event
    /// fallback). Resolve the current graph only; never enumerate historical runs.
    pub fn resume_usage_attempt_dirs(&self, task: &str, run_id: &str) -> Result<Vec<Utf8PathBuf>> {
        let run = self.run_status(task, run_id)?;
        let loc = run
            .current_execution_locator()
            .context("missing current attempt locator")?;
        let (r, n, a) = (&loc.round_id, &loc.node_id, &loc.attempt_id);
        let mut dirs = vec![self.paths.attempt_dir(task, run_id, r, n, a)];
        if let Some(last) = run.last_executed_node.and_then(|node| node.attempt_dir) {
            dirs.push(last.into());
        }
        let owner: NodeState = read_json(&self.paths.node_file(task, run_id, r, n, a))?;
        if owner.node_type == crate::domain::NodeType::AiDynamic {
            // Accounting needs only graph membership. Do not migrate the graph,
            // hydrate proposals/workspaces or open every leaf's node.json.
            #[derive(serde::Deserialize)]
            struct Member {
                id: String,
            }
            #[derive(serde::Deserialize)]
            struct Membership {
                nodes: Vec<Member>,
            }
            let graph: Membership =
                read_json(&self.paths.dynamic_graph_file(task, run_id, r, n, a))?;
            dirs.extend(graph.nodes.iter().map(|leaf| {
                self.paths.dynamic_node_attempt_dir(
                    task,
                    run_id,
                    r,
                    n,
                    a,
                    &leaf.id,
                    orchestrator::DYNAMIC_NODE_ATTEMPT_ID,
                )
            }));
        }
        Ok(dirs)
    }

    pub fn run_continue_background(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        prompt: Option<String>,
    ) -> Result<RunState> {
        orchestrator_run_continue_background(
            self,
            task_id,
            run_id,
            prompt_id,
            prompt.map(ConversationPromptInput::from),
            Vec::new(),
            None,
            None,
        )
    }

    pub fn run_continue_background_with_model_override(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        prompt: Option<String>,
        model_override: Option<String>,
    ) -> Result<RunState> {
        orchestrator_run_continue_background(
            self,
            task_id,
            run_id,
            prompt_id,
            prompt.map(ConversationPromptInput::from),
            Vec::new(),
            model_override,
            None,
        )
    }

    pub fn run_continue_background_with_config_overrides(
        &self,
        task_id: &str,
        run_id: &str,
        prompt_id: Option<String>,
        input: Option<ConversationPromptInput>,
        attachment_paths: Vec<String>,
        model_override: Option<String>,
        permission_mode_override: Option<String>,
    ) -> Result<RunState> {
        orchestrator_run_continue_background(
            self,
            task_id,
            run_id,
            prompt_id,
            input,
            attachment_paths,
            model_override,
            permission_mode_override,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_recover_completed_background(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        expected_revision: u64,
    ) -> Result<RunState> {
        orchestrator_run_recover_completed_background(
            self,
            task_id,
            run_id,
            round_id,
            node_id,
            attempt_id,
            expected_revision,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_continue_dynamic_inner_background(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        outer_node_id: &str,
        outer_attempt_id: &str,
        dynamic_node_id: &str,
        dynamic_attempt_id: &str,
        prompt_id: Option<String>,
        input: Option<ConversationPromptInput>,
        attachment_paths: Vec<String>,
        model_override: Option<String>,
        permission_mode_override: Option<String>,
    ) -> Result<RunState> {
        orchestrator::run_continue_dynamic_inner_background(
            self,
            task_id,
            run_id,
            round_id,
            outer_node_id,
            outer_attempt_id,
            dynamic_node_id,
            dynamic_attempt_id,
            prompt_id,
            input,
            attachment_paths,
            model_override,
            permission_mode_override,
        )
    }

    /// Headless continue of a paused run; returns once the run has settled again.
    /// `recover_interrupted` first pauses a run left `Running` by a host that is gone.
    pub fn run_continue_foreground(
        &self,
        task_id: &str,
        run_id: &str,
        recover_interrupted: bool,
    ) -> Result<RunState> {
        orchestrator::run_continue_foreground(self, task_id, run_id, recover_interrupted)
    }

    pub fn submit_manual_check(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        outcome: NodeOutcome,
    ) -> Result<RunState> {
        orchestrator_submit_manual_check(
            self, task_id, run_id, round_id, node_id, attempt_id, outcome,
        )
    }

    pub fn validate_manual_check_submission(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<()> {
        orchestrator_validate_manual_check_submission(
            self, task_id, run_id, round_id, node_id, attempt_id,
        )
    }

    pub fn reserve_manual_check_submission(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> Result<ManualCheckSubmissionLease> {
        orchestrator_reserve_manual_check_submission(
            self, task_id, run_id, round_id, node_id, attempt_id,
        )
    }

    pub fn submit_manual_check_background(
        &self,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
        outcome: NodeOutcome,
        lease: ManualCheckSubmissionLease,
    ) -> Result<RunState> {
        orchestrator_submit_manual_check_background(
            self, task_id, run_id, round_id, node_id, attempt_id, outcome, lease,
        )
    }

    pub fn retry_current_node(
        &self,
        task_id: &str,
        run_id: &str,
        expected_round_id: &str,
        expected_node_id: &str,
        expected_attempt_id: &str,
    ) -> Result<RetryCurrentNodeAccepted> {
        orchestrator_retry_current_node(
            self,
            task_id,
            run_id,
            expected_round_id,
            expected_node_id,
            expected_attempt_id,
        )
    }

    pub fn run_start(
        &self,
        task_id: &str,
        workflow_override: Option<&Utf8Path>,
    ) -> Result<RunState> {
        orchestrator_run_start(self, task_id, workflow_override)
    }

    pub fn run_start_background(
        &self,
        task_id: &str,
        workflow_override: Option<&Utf8Path>,
    ) -> Result<RunState> {
        orchestrator_run_start_background(self, task_id, workflow_override)
    }

    pub fn prepare_run(
        &self,
        task_id: &str,
        workflow_override: Option<&Utf8Path>,
    ) -> Result<PreparedRun> {
        orchestrator_prepare_run(self, task_id, workflow_override)
    }

    pub fn prepare_run_in_worktree(
        &self,
        task_id: &str,
        workflow_override: Option<&Utf8Path>,
    ) -> Result<PreparedRun> {
        orchestrator_prepare_run_in_worktree(self, task_id, workflow_override)
    }

    pub fn prepare_run_in_worktree_at(
        &self,
        task_id: &str,
        workflow_override: Option<&Utf8Path>,
        fork_commit: String,
    ) -> Result<PreparedRun> {
        orchestrator_prepare_run_in_worktree_at(self, task_id, workflow_override, fork_commit)
    }

    pub fn prepare_run_with_authoring(
        &self,
        task_id: &str,
        authoring: &TaskAuthoringWorkflow,
    ) -> Result<PreparedRun> {
        orchestrator_prepare_run_with_authoring(self, task_id, authoring)
    }

    pub fn prepare_auto_run(
        &self,
        task_id: &str,
        auto_config: crate::config::ConversationAutoConfig,
    ) -> Result<PreparedRun> {
        orchestrator_prepare_auto_run(self, task_id, auto_config)
    }

    pub fn prepare_auto_rerun(&self, task_id: &str, worktree: bool) -> Result<PreparedRun> {
        orchestrator_prepare_auto_rerun(self, task_id, worktree)
    }

    pub fn prepare_auto_run_in_worktree_at(
        &self,
        task_id: &str,
        auto_config: crate::config::ConversationAutoConfig,
        fork_commit: String,
    ) -> Result<PreparedRun> {
        orchestrator_prepare_auto_run_in_worktree_at(self, task_id, auto_config, fork_commit)
    }

    pub fn current_run_workflow(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> Result<crate::dsl::WorkflowDsl> {
        state_access::load_run_workflow(self, task_id, run_id)
    }

    pub fn launch_prepared_run_background(
        &self,
        task_id: &str,
        prepared: AcceptedRun,
    ) -> Result<RunState> {
        orchestrator_launch_prepared_run_background(self, task_id, prepared)
    }

    pub fn validate_workflow_node_agent_options(&self, node: &NodeDsl) -> Result<()> {
        self.validate_node_options_with_diagnostics(node, &self.provider_diagnostics())
    }

    fn validate_node_options_with_diagnostics(
        &self,
        node: &NodeDsl,
        provider_diagnostics: &crate::workflow_model_binding::CheckedDiagnostics,
    ) -> Result<()> {
        for (provider, permission_mode) in configured_permission_modes_for_node(node) {
            if let Some(permission_mode) = permission_mode {
                let permission_mode = permission_mode.trim();
                if permission_mode.is_empty() {
                    continue;
                }
                let supported_modes = provider_diagnostics
                    .get(&provider)
                    .filter(|diagnostic| diagnostic.available)
                    .map(|diagnostic| {
                        supported_modes_from_capabilities(diagnostic.capabilities.as_ref())
                    })
                    .unwrap_or_default();
                if !supported_modes.is_empty()
                    && !supported_modes
                        .iter()
                        .any(|option| option.id == permission_mode)
                {
                    bail!(
                        "worker permissionMode `{permission_mode}` is not supported by provider `{provider}`"
                    );
                }
            }
        }
        Ok(())
    }

    pub fn validate_workflow_agents(&self, workflow: &ValidatedWorkflow) -> Result<()> {
        self.validate_agents_with_diagnostics(workflow, &self.provider_diagnostics())
    }

    fn validate_agents_with_diagnostics(
        &self,
        workflow: &ValidatedWorkflow,
        diagnostics: &crate::workflow_model_binding::CheckedDiagnostics,
    ) -> Result<()> {
        for node in workflow.nodes_by_id.values() {
            for provider in node.provider().into_iter().chain(candidate_providers(node)) {
                self.managed_agent(provider)?;
            }
        }
        for node in workflow.nodes_by_id.values() {
            self.validate_node_options_with_diagnostics(node, diagnostics)?;
        }
        for edge in &workflow.raw.edges {
            if matches!(edge.session, Some(crate::domain::SessionMode::Continue)) {
                let target = workflow.get_node(&edge.to).ok_or_else(|| {
                    anyhow!("session=continue requires a real node target: {}", edge.to)
                })?;
                let provider = target
                    .provider()
                    .ok_or_else(|| anyhow!("target node `{}` is missing provider", edge.to))?;
                if !self
                    .provider_capabilities(provider)?
                    .supports_continue_session
                {
                    bail!(
                        "session=continue currently only supports agents with continue-session capability: {provider}"
                    );
                }
            }
        }
        Ok(())
    }

    pub fn decide(
        &self,
        workflow: WorkflowDsl,
        run: &RunState,
        round: &RoundState,
        node: &NodeState,
    ) -> Result<ControlDecision> {
        let validated = validate_workflow(workflow)?;
        Ok(decide_runtime_step(self, &validated, run, round, node))
    }

    fn profile_usage_counts(&self, profile_id: &str) -> Result<ProfileUsageCounts> {
        self.with_profile_usage_counts(profile_id, Ok)
    }

    /// Scan user-wide task/run history without the configuration lock, then check the current
    /// templates and apply the decision under the same lock as bundle installation.
    fn with_profile_usage_counts<T>(
        &self,
        profile_id: &str,
        apply: impl FnOnce(ProfileUsageCounts) -> Result<T>,
    ) -> Result<T> {
        let mut counts = ProfileUsageCounts::default();
        // Profiles and templates are user-wide; tasks in inactive workspaces still own references.
        self.count_project_profile_references(profile_id, &mut counts)?;
        let projects = self.paths.projects_dir();
        if projects.try_exists()? {
            for entry in fs::read_dir(projects)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let root = Utf8PathBuf::from_path_buf(entry.path())
                    .map_err(|_| anyhow!("invalid project storage path"))?;
                if root == self.paths.runtime_root {
                    continue;
                }
                let mut other = self.clone_for_background();
                other.paths.project_id = root
                    .file_name()
                    .context("invalid project storage root")?
                    .to_owned();
                other.paths.runtime_root = root;
                other.count_project_profile_references(profile_id, &mut counts)?;
            }
        }
        crate::storage::configuration::with_configuration(&self.paths.user_gold_band_dir(), || {
            let store = self.load_workflow_template_store()?;
            counts.template_count = store
                .templates
                .iter()
                .filter(|template| workflow_uses_profile(&template.workflow, profile_id))
                .count();
            apply(counts)
        })
    }

    fn count_project_profile_references(
        &self,
        profile_id: &str,
        counts: &mut ProfileUsageCounts,
    ) -> Result<()> {
        #[cfg(test)]
        if let Some(hook) = tests::DURING_PROFILE_HISTORY_SCAN.take() {
            hook(self, profile_id);
        }
        let tasks_dir = self.paths.tasks_dir();
        if !tasks_dir.try_exists()? {
            return Ok(());
        }

        let mut task_paths = fs::read_dir(tasks_dir.as_std_path())?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        task_paths.sort();

        for path in task_paths {
            if !path.is_dir() {
                continue;
            }
            let Some(task_dir) = Utf8PathBuf::from_path_buf(path).ok() else {
                continue;
            };
            let Some(task_id) = task_dir.file_name() else {
                continue;
            };

            let workflow_path = self.paths.workflow_file(task_id);
            if workflow_path.try_exists()? {
                let stored: TaskAuthoringWorkflowCompat = read_json(&workflow_path)?;
                let workflow = stored.into_current().0.workflow;
                if workflow_uses_profile(&workflow, profile_id) {
                    counts.task_count += 1;
                }
            }

            let runs_dir = self.paths.runs_dir(task_id);
            if !runs_dir.try_exists()? {
                continue;
            }
            let mut run_paths = fs::read_dir(runs_dir.as_std_path())?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            run_paths.sort();
            for run_path in run_paths {
                if !run_path.is_dir() {
                    continue;
                }
                let Some(run_dir) = Utf8PathBuf::from_path_buf(run_path).ok() else {
                    continue;
                };
                let Some(run_id) = run_dir.file_name() else {
                    continue;
                };
                let run_file = self.paths.run_file(task_id, run_id);
                if !run_file.try_exists()? {
                    continue;
                }
                let run = read_json::<RunState>(&run_file)?;
                if !self.run_snapshot_is_actionable(task_id, &run)? {
                    continue;
                }
                let workflow = self.current_run_workflow(task_id, run_id)?;
                if workflow_uses_profile(&workflow, profile_id) {
                    counts.run_count += 1;
                }
            }
        }

        Ok(())
    }

    fn run_snapshot_is_actionable(&self, task_id: &str, run: &RunState) -> Result<bool> {
        if run.status == RunStatus::Running || is_run_continuable(run) {
            return Ok(true);
        }
        let (Some(round_id), Some(node_id), Some(attempt_id)) = (
            run.current_round.as_deref(),
            run.current_node.as_deref(),
            run.current_attempt.as_deref(),
        ) else {
            return Ok(false);
        };
        let node_file = self
            .paths
            .node_file(task_id, &run.id, round_id, node_id, attempt_id);
        if !node_file.exists() {
            return Ok(false);
        }
        let node = read_json::<NodeState>(&node_file)?;
        Ok(node.outcome == Some(NodeOutcome::Invalid))
    }

    fn read_json_dir_sorted<T: DeserializeOwned>(&self, dir: &Utf8Path) -> Result<Vec<T>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut paths = fs::read_dir(dir.as_std_path())?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        paths.sort();

        let mut items = Vec::new();
        for path in paths {
            if path.is_dir() {
                let file = path.join("task.json");
                let run_file = path.join("run.json");
                if file.exists() {
                    let utf8 = Utf8PathBuf::from_path_buf(file)
                        .map_err(|_| anyhow!("path is not valid UTF-8"))?;
                    items.push(read_json(&utf8)?);
                } else if run_file.exists() {
                    let utf8 = Utf8PathBuf::from_path_buf(run_file)
                        .map_err(|_| anyhow!("path is not valid UTF-8"))?;
                    items.push(read_json(&utf8)?);
                }
            }
        }
        Ok(items)
    }

    fn read_json_dir_sorted_by_file<T: DeserializeOwned>(
        &self,
        dir: &Utf8Path,
        file_name: &str,
    ) -> Result<Vec<T>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }

        let mut paths = fs::read_dir(dir.as_std_path())?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        paths.sort();

        let mut items = Vec::new();
        for path in paths {
            if path.is_dir() {
                let file = path.join(file_name);
                if file.exists() {
                    let utf8 = Utf8PathBuf::from_path_buf(file)
                        .map_err(|_| anyhow!("path is not valid UTF-8"))?;
                    items.push(read_json(&utf8)?);
                }
            }
        }
        Ok(items)
    }

    fn read_optional_text(&self, path: &Utf8Path) -> Result<Option<String>> {
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(fs::read_to_string(path)?))
    }

    fn read_optional_json_value(&self, path: &Utf8Path) -> Result<Option<serde_json::Value>> {
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(read_json(path)?))
    }

    fn workflow_validation_error(
        &self,
        task_id: &str,
    ) -> Result<(Option<String>, Option<WorkflowValidationError>)> {
        let path = self.paths.workflow_file(task_id);
        if !path.exists() {
            return Ok((Some("missing authoring/workflow.json".to_string()), None));
        }

        let authoring = match self.task_authoring_workflow(task_id) {
            Ok(authoring) => authoring,
            Err(err) => return Ok((Some(err.to_string()), None)),
        };
        let workflow = authoring.workflow;

        let validated = match validate_authoring_workflow(workflow.clone()) {
            Ok(validated) => validated,
            Err(err) => {
                let validation_error = err.downcast_ref::<WorkflowValidationError>().cloned();
                return Ok((Some(err.to_string()), validation_error));
            }
        };

        let executable = match validate_and_inject(
            &validated.raw,
            &authoring.model_bindings,
            &self.config.agents,
            &self.provider_diagnostics(),
        ) {
            Ok(executable) => executable,
            Err(err) => return Ok((Some(err.to_string()), None)),
        };
        if let Err(err) = validate_workflow(executable) {
            let validation_error = err.downcast_ref::<WorkflowValidationError>().cloned();
            return Ok((Some(err.to_string()), validation_error));
        }

        match resolve_workflow_profiles(&self.paths, &validated.raw, self.config.desktop_language) {
            Ok(_) => Ok((None, None)),
            Err(err) => Ok((Some(err.to_string()), None)),
        }
    }

    pub fn find_active_or_resumable_run_id(&self, task_id: &str) -> Result<Option<String>> {
        let runs = self.run_list(task_id)?;
        if let Some(run) = runs
            .iter()
            .rev()
            .find(|run| run.status == RunStatus::Running)
        {
            return Ok(Some(run.id.clone()));
        }
        if let Some(run) = runs.iter().rev().find(|run| is_run_continuable(run)) {
            return Ok(Some(run.id.clone()));
        }
        Ok(runs.into_iter().last().map(|run| run.id))
    }

    fn find_resumable_run_id(&self, task_id: &str) -> Result<Option<String>> {
        for run in self.run_list(task_id)?.into_iter().rev() {
            if is_run_continuable(&run) {
                return Ok(Some(run.id));
            }
        }
        Ok(None)
    }
}

fn metrics_follow_up_transition(
    attempt_dir: &Utf8Path,
) -> Result<observability::MetricsTransition> {
    let action_ids = crate::acp::timeline::read_indexed_metric_follow_up_prompt_ids(
        &attempt_dir.join("acp.timeline.jsonl"),
    )?;
    Ok(if action_ids.is_empty() {
        observability::MetricsTransition::None
    } else {
        observability::MetricsTransition::FollowUps { action_ids }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_cicd_template_preserves_acceptance_routes_and_stops_on_failure() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let profiles =
            ensure_default_user_profiles(&crate::storage::GoldBandPaths::new(root)).unwrap();
        let template = wb_cicd_workflow_template(&profiles, DesktopLanguage::En);
        assert_eq!(
            template.optional_entry_stage.as_ref().unwrap().node_id,
            "grill"
        );
        let edges = &template.workflow.edges;
        assert!(
            edges
                .iter()
                .any(|e| e.from == "accept" && e.to == "cicd" && e.on == EdgeOutcome::Success)
        );
        assert!(edges.iter().any(|e| e.from == "accept"
            && e.to == NEW_ROUND_NODE
            && e.new_round_entry.as_deref() == Some("dev-test")));
        assert!(
            !edges
                .iter()
                .any(|e| e.from == "cicd" && e.on == EdgeOutcome::Failure)
        );
        let NodeDsl::Worker(cicd) = template.workflow.nodes.last().unwrap() else {
            panic!()
        };
        assert_eq!(cicd.manual_check, Some(true));
        assert!(cicd.output.is_none());
        assert!(cicd.success_condition.is_none());
        assert_eq!(cicd.profile.as_deref(), Some("pf-builtin-cicd"));
    }

    #[test]
    fn default_lightweight_workflow_accept_is_designated_final() {
        // 内网回归固化（M5-cg sink 判定把 failure→$new-round 返工边算进出边否决 sink，默认
        // 轻量工作流 accept 被判 Prohibited → completion-output 链路整体失效）：内置轻量模板
        // 的 accept（success→$end + failure→$new-round 返工）必须指定为 Final。后续改边表 /
        // 改判定时该测试守住「内置工作流末节点可交付」不变量。
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let profiles =
            ensure_default_user_profiles(&crate::storage::GoldBandPaths::new(root)).unwrap();
        let template = default_lightweight_workflow_template(&profiles, DesktopLanguage::En);
        // 模板 DSL 的 provider 留空（运行时按工作区默认填充），验证前补齐——判定只读边表。
        let mut dsl = template.workflow.clone();
        for node in &mut dsl.nodes {
            if let NodeDsl::Worker(worker) = node {
                worker.provider = Some("claude-acp".to_string());
            }
        }
        let validated = validate_workflow(dsl).unwrap();
        assert_eq!(
            super::upstream::workflow_node_designation(&validated, "accept", None, None),
            super::upstream::CompletionProtocolDesignation::Final
        );
        // 中段节点不受判定收窄影响：dev-test 的 success 出边仍指向后续节点 → Prohibited。
        assert_eq!(
            super::upstream::workflow_node_designation(&validated, "dev-test", None, None),
            super::upstream::CompletionProtocolDesignation::Prohibited
        );
    }
    use super::observability;
    use super::{
        AcpLiveEventContext, AcpPromptLifecycleEvent, AcpTurnOutcome, App,
        AttemptRuntimePauseResult, AutoTemplateStore, CreateTaskInput, DirectTurnLifecycleEvent,
        DirectTurnLifecycleTransition, OwnedTaskDirectory, RuntimeLifecycleEvent, WorkflowTemplate,
        WorkflowTemplateStore, metrics_follow_up_transition, next_auto_template_id,
    };
    use crate::acp::elicitation::{pending_elicitation_file, pending_elicitation_state};
    use crate::config::{
        AppearancePreference, ColorSchemePreference, DesktopLanguage, DesktopUpdateBadgeState,
        FontSizePreference, FontStackPreference, ManagedAgentId, PersonalizationPreference,
        ProviderDiagnosticSnapshot, RemoteCompletedTask, RuntimeConfig, RuntimeLogLevel,
        SettingsConfig, StateConfig, catalog_agent_default_config,
    };
    use crate::domain::{
        NodeOutcome, NodeType, PauseReason, RoundTrigger, RunOutcome, RunStatus, SessionMode,
        VERSION,
    };
    use crate::dsl::{
        AiDynamicAgentStrategy, NodeDsl, WorkerNode, WorkflowControl, WorkflowDsl,
        validate_workflow,
    };
    use crate::dynamic::{
        DynamicGraphState, DynamicNodeKind, DynamicNodeState, DynamicNodeStatus, DynamicRunPhase,
        DynamicRunState, DynamicRunStatus, WorkspaceKind, WorkspaceOwnership, WorkspaceState,
        WorkspaceStatus,
    };
    use crate::observability::touch_log_file_best_effort;
    use crate::runtime::{NodeState, RoundState, RunState, RuntimeExecutionPhase, TaskState};
    use crate::storage::{StoragePathConfig, read_json, sqlite::SearchIndex, write_json};
    use crate::workflow_model_binding::{
        TaskAuthoringWorkflow, WorkerModelBinding, WorkflowModelBindingError, WorkflowModelBindings,
    };
    use camino::Utf8PathBuf;
    use std::collections::BTreeMap;
    use std::str::FromStr;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;
    use tempfile::tempdir;

    pub(super) fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        static ENV_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        ENV_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap()
    }

    #[test]
    fn app_construction_does_not_provision_project_manifest() {
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();

        let app = App::with_config(repo_root, RuntimeConfig::default());

        assert!(!app.paths.project_manifest_file().exists());
    }

    #[test]
    fn launch_identity_static_capabilities_do_not_resolve_an_executable() {
        let temp = tempfile::tempdir().unwrap();
        let id: ManagedAgentId = "static-info-fixture".parse().unwrap();
        let mut agent = catalog_agent_default_config("claude-acp").unwrap();
        agent.adapter.display_name = "Configured Agent".to_owned();
        agent.executable_path = Some(temp.path().join("missing").to_string_lossy().into_owned());
        let mut config = RuntimeConfig::default();
        config.agents.insert(id.clone(), agent);
        let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
        let app = App::with_config(root, config);

        let info = app.provider_info(id.as_str()).expect("static capabilities");
        assert_eq!(info.provider_id, id.as_str());
        assert_eq!(info.display_name, "Configured Agent");
        assert!(info.capabilities.supports_system_prompt);
        assert!(
            app.provider_capabilities(id.as_str())
                .unwrap()
                .supports_continue_session
        );
        assert!(app.provider_info("unknown-info-fixture").is_err());
        assert!(app.provider_for_id(id.as_str()).is_err());
        assert!(app.resolve_agent_launch(id.as_str()).is_err());
    }

    #[test]
    fn launch_identity_resolves_catalog_for_repeated_prompt_admission() {
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let agent_id = ManagedAgentId::from_str("codebuddy-code").unwrap();
        let catalog_config = catalog_agent_default_config(agent_id.as_str()).unwrap();
        let executable = temp.path().join("codebuddy.exe");
        std::fs::write(&executable, "fixture").unwrap();
        let mut config = RuntimeConfig::default();
        config.agents.insert(agent_id.clone(), catalog_config);
        config.agents.get_mut(&agent_id).unwrap().executable_path =
            Some(executable.to_string_lossy().into_owned());
        let app = App::with_config(repo_root, config);

        let first = app.resolve_agent_launch(agent_id.as_str()).unwrap();
        let second = app.resolve_agent_launch(agent_id.as_str()).unwrap();
        let catalog_adapter = &app.managed_agent(agent_id.as_str()).unwrap().1.adapter;

        assert_eq!(
            std::path::Path::new(&first.adapter.command),
            dunce::canonicalize(&executable).unwrap()
        );
        assert_ne!(first.adapter.command, catalog_adapter.command);
        assert_eq!(second.adapter.command, first.adapter.command);
        assert_eq!(second.adapter.args, first.adapter.args);
        assert_eq!(second.adapter.env, first.adapter.env);
        assert_eq!(second.fingerprint, first.fingerprint);
    }

    #[test]
    fn launch_identity_prompt_selection_reports_both_lookup_outcomes() {
        let temp = tempdir().unwrap();
        let id: ManagedAgentId = "prompt-selection-test".parse().unwrap();
        let path = temp.path().join("adapter.exe");
        std::fs::write(&path, b"fixture").unwrap();
        let mut agent = catalog_agent_default_config("codebuddy-code").unwrap();
        agent.adapter.command = path.to_string_lossy().into_owned();
        let mut config = RuntimeConfig::default();
        config.agents.insert(id.clone(), agent);
        let (tx, rx) = mpsc::channel();
        let app = App::with_config(
            Utf8PathBuf::from_path_buf(temp.path().into()).unwrap(),
            config,
        )
        .with_agent_selection(Arc::new(move |agent, resolution, paths| {
            tx.send((
                agent,
                resolution.map(|launch| launch.fingerprint).ok(),
                paths.project_id.clone(),
                paths.repo_root.clone(),
            ))
            .unwrap();
        }));
        app.resolve_agent_launch(id.as_str()).unwrap();
        assert!(rx.try_recv().is_err());
        let launch = app.resolve_selected_agent_launch(id.as_str()).unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            (
                id.clone(),
                Some(launch.fingerprint),
                app.paths.project_id.clone(),
                app.paths.repo_root.clone()
            )
        );
        std::fs::remove_file(path).unwrap();
        assert!(app.resolve_selected_agent_launch(id.as_str()).is_err());
        assert_eq!(
            rx.try_recv().unwrap(),
            (id, None, app.paths.project_id, app.paths.repo_root)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn launch_identity_prompt_policy_preserves_admission_until_pool_validation() {
        use crate::config::activate_agent_launch;
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let id = ManagedAgentId::from_str("prompt-launch-fixture").unwrap();
        let mut agent = catalog_agent_default_config("codebuddy-code").unwrap();
        agent.adapter.command = std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        agent.external_session_sync_enabled = true;
        let mut config = RuntimeConfig::default();
        config.agents.insert(id.clone(), agent);
        let app = App::with_config(root, config);
        let key = app.resolve_agent_launch(id.as_str()).unwrap().fingerprint;
        let first = activate_agent_launch(&id, Some(&key));
        let admitted = app.resolve_agent_launch(id.as_str()).unwrap();
        assert_ne!(first, 0);
        activate_agent_launch(&id, Some("different"));
        assert_ne!(activate_agent_launch(&id, Some(&key)), first);

        let policy = app.acp_prompt_policy(id.as_str(), &admitted).unwrap();
        assert_eq!(policy.launch_version.unwrap().generation, first);
        assert!(policy.external_session_sync_enabled);
        assert!(app.acp_prompt_policy("claude-acp", &admitted).is_err());
        activate_agent_launch(&id, None);
    }

    fn write_fixed_attempt_fixture(
        app: &App,
        status: RunStatus,
        reason: Option<PauseReason>,
        runtime_execution_id: Option<&str>,
    ) {
        let run = RunState {
            connection_specs: Vec::new(),
            version: VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            status,
            outcome: None,
            started_at: "2026-08-10T00:00:00Z".to_string(),
            updated_at: "2026-08-10T00:00:01Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("worker".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: reason,
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
        };
        let round = RoundState {
            version: VERSION.to_string(),
            id: "round-001".to_string(),
            run_id: "run-001".to_string(),
            index: 1,
            status,
            outcome: None,
            trigger: RoundTrigger::Initial,
            started_at: "2026-08-10T00:00:00Z".to_string(),
            trace: vec![crate::runtime::RoundTraceStep {
                sequence: 1,
                node_id: "worker".to_string(),
                attempt_id: "attempt-001".to_string(),
                from_node_id: None,
                edge_outcome: None,
                entered_at: "2026-08-10T00:00:00Z".to_string(),
            }],
            uuid: None,
        };
        let node = NodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            node_id: "worker".to_string(),
            node_type: NodeType::Worker,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            status,
            outcome: None,
            started_at: "2026-08-10T00:00:00Z".to_string(),
            finished_at: (status == RunStatus::Paused).then(|| "2026-08-10T00:00:01Z".to_string()),
            manual_check_pending: false,
            runtime_execution_id: runtime_execution_id.map(str::to_string),
            resolved_config: Default::default(),
            uuid: None,
        };
        write_json(&app.paths.run_file("task-001", "run-001"), &run).unwrap();
        write_json(
            &app.paths.round_file("task-001", "run-001", "round-001"),
            &round,
        )
        .unwrap();
        write_json(
            &app.paths
                .node_file("task-001", "run-001", "round-001", "worker", "attempt-001"),
            &node,
        )
        .unwrap();
    }

    #[test]
    fn attempt_pause_publishes_only_committed_run_transition() {
        let temp = tempdir().unwrap();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap())
            .with_inline_lifecycle_subscriber(Arc::new(move |event| {
                captured.lock().unwrap().push(event);
            }));
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        for _ in 0..2 {
            app.pause_attempt_runtime_state(
                "task-001",
                "run-001",
                "round-001",
                "worker",
                "attempt-001",
                PauseReason::ProcessInterrupted,
            )
            .unwrap();
        }
        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-b"));
        app.publish_committed_attempt_pause(&run);
        let events = events.lock().unwrap();
        assert_eq!(
            events.len(),
            1,
            "one committed pause must publish exactly one event, without metrics or intervention"
        );
        assert!(
            matches!(&events[0], RuntimeLifecycleEvent::RunPaused { task_id, run_id, node_id, pause_reason: PauseReason::ProcessInterrupted, .. } if task_id == "task-001" && run_id == "run-001" && node_id == "worker")
        );
    }

    #[test]
    fn runtime_resume_attempt_pause_publishes_while_prompt_is_cancelling() {
        use super::intervention::InterventionErrorCode;
        use super::runtime_resume::{RuntimeResumeBusyReason, RuntimeResumeReadiness};

        let temp = tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap())
            .with_inline_lifecycle_subscriber(Arc::new(move |event| {
                captured.lock().unwrap().push(event);
            }));
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        bind_resume_test_identity(&app);
        let locator = super::intervention::InterventionLocator {
            project_id: app.paths.project_id.clone(),
            ..resume_test_locator()
        };
        let dir = app.runtime_resume_attempt_dir(&locator);
        write_json(
            &dir.join("acp.snapshot.json"),
            &serde_json::json!({"promptRetry": {"promptId": "turn-1", "retryAttempt": 0}}),
        )
        .unwrap();
        let activity = crate::acp::client::register_test_prompt_activity(
            dir,
            crate::acp::client::PromptActivity::CancelRequested,
        );
        let error = app.inspect_runtime_resume(locator.clone()).unwrap_err();
        assert_eq!(error.details.get("reason").unwrap(), "run-not-resumable");
        app.pause_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(
                    event,
                    RuntimeLifecycleEvent::InterventionRequested { .. }
                ))
                .count(),
            1,
            "a committed resumable pause must publish before the old prompt finishes cancelling"
        );
        let busy = app.inspect_runtime_resume(locator.clone()).unwrap();
        assert_eq!(
            busy.readiness,
            RuntimeResumeReadiness::Busy {
                reason: RuntimeResumeBusyReason::PromptActive,
            }
        );
        let error = app
            .execute_runtime_resume(busy.offer.clone(), Default::default())
            .unwrap_err();
        assert_eq!(error.code, InterventionErrorCode::InterventionBusy);
        drop(activity);
        let ready = app.inspect_runtime_resume(locator).unwrap();
        assert_eq!(ready.readiness, RuntimeResumeReadiness::Ready);
        assert_eq!(ready.offer, busy.offer);
    }

    fn bind_resume_test_identity(app: &App) {
        write_json(
            &app.paths.task_file("task-001"),
            &TaskState {
                version: VERSION.into(),
                id: "task-001".into(),
                title: None,
                description: None,
                uuid: Some("task-instance-a".into()),
                commit_source_marker_enabled: false,

                forge_naming: None,
                origin: None,
            },
        )
        .unwrap();
        let mut run = app.run_status("task-001", "run-001").unwrap();
        run.task_uuid = Some("task-instance-a".into());
        run.uuid = Some("run-instance-a".into());
        write_json(&app.paths.run_file("task-001", "run-001"), &run).unwrap();
        write_json(
            &app.paths
                .task_dir("task-001")
                .join("authoring/conversation.json"),
            &serde_json::json!({"runMode":"workflow"}),
        )
        .unwrap();
    }

    fn resume_test_locator() -> super::intervention::InterventionLocator {
        super::intervention::InterventionLocator {
            project_id: String::new(),
            task_id: "task-001".into(),
            run_id: "run-001".into(),
            round_id: "round-001".into(),
            node_id: "worker".into(),
            attempt_id: "attempt-001".into(),
            outer_node_id: None,
            outer_attempt_id: None,
        }
    }

    fn resume_test_app(
        temp: &tempfile::TempDir,
    ) -> (App, super::intervention::InterventionLocator) {
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(
            &app,
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            None,
        );
        bind_resume_test_identity(&app);
        let mut locator = resume_test_locator();
        locator.project_id = app.paths.project_id.clone();
        (app, locator)
    }

    #[test]
    fn runtime_resume_checks_maintenance_even_without_an_offer_before_state_changes() {
        let temp = tempdir().unwrap();
        let (app, locator) = resume_test_app(&temp);
        let dir = app.runtime_resume_attempt_dir(&locator);
        std::fs::write(dir.join("acp.raw.maintenance.json"), b"{").unwrap();
        let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
        let run = app.paths.run_file("task-001", "run-001");
        let round = app.paths.round_file("task-001", "run-001", "round-001");
        let node = app
            .paths
            .node_file("task-001", "run-001", "round-001", "worker", "attempt-001");
        let state = || [&run, &round, &node].map(|path| std::fs::read(path).unwrap());
        let before = state();
        std::fs::write(dir.join("acp.timeline.maintenance.json"), b"{").unwrap();
        assert!(app.inspect_runtime_resume(locator).is_err());
        assert!(
            app.execute_runtime_resume(offer, Default::default())
                .is_err()
        );
        assert_eq!(state(), before);
        let round_state: RoundState = read_json(&round).unwrap();
        let mut node_state: NodeState = read_json(&node).unwrap();
        let result = super::orchestrator::commit_fixed_run_continue(
            &app,
            "task-001",
            "run-001",
            &round_state,
            &mut node_state,
            "exec",
            None,
        );
        assert!(result.is_err(), "direct continue bypassed maintenance");
        assert_eq!(state(), before);
    }

    #[test]
    fn remote_managed_resume_rejects_im_and_manual_continue_without_writes() {
        use super::intervention::*;

        let temp = tempdir().unwrap();
        let (app, locator) = resume_test_app(&temp);
        let path = app.paths.run_file(&locator.task_id, &locator.run_id);
        let mut run: RunState = read_json(&path).unwrap();
        run.execution.remote_managed = Some(true);
        write_json(&path, &run).unwrap();
        let before = std::fs::read(&path).unwrap();
        let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
        let err = InterventionCommandService::new(&app)
            .execute(InterventionCommand {
                locator,
                request: offer.request(),
                expected_state: offer.canonical_event_id(),
                action: InterventionAction::RuntimeResume {
                    resume_kind: offer.kind,
                },
                expires_at_ms: None,
            })
            .unwrap_err();
        assert_eq!(
            err.code,
            InterventionErrorCode::InterventionRuntimeStateMismatch
        );
        assert_eq!(err.details["reason"], "remote-execution-required");
        let manual = app
            .run_continue_background(&run.task_id, &run.id, None, None)
            .unwrap_err();
        assert_eq!(manual.downcast_ref::<InterventionError>(), Some(&err));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn remote_managed_legacy_resume_uses_only_the_current_workspace_checkpoint() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
        let app = test_app(root.clone());
        let state_path = app.paths.user_state_file();
        assert!(state_path.starts_with(&root));
        write_fixed_attempt_fixture(
            &app,
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            None,
        );
        bind_resume_test_identity(&app);
        let path = app.paths.run_file("task-001", "run-001");
        let mut run: RunState = read_json(&path).unwrap();
        let offer = app.runtime_resume_offer_for_run(&run).unwrap();
        // No workflow in this fixture: a permitted resume reaches executable preflight.
        let reason = |app: &App| {
            app.execute_runtime_resume(offer.clone(), Default::default())
                .unwrap_err()
                .details["reason"]
                .clone()
        };
        for (work_dir, expected) in [
            (root.join("other"), "preflight-failed"),
            (root.join("."), "remote-execution-required"),
        ] {
            write_json(
                &state_path,
                &serde_json::json!({
                    "remoteTaskConversations": { "remote": {
                        "localTaskId": run.task_id, "localRunId": run.id, "workDir": work_dir
                    }}
                }),
            )
            .unwrap();
            assert_eq!(reason(&app), expected);
        }
        assert_eq!(
            reason(&app.clone_for_background().with_remote_execution()),
            "preflight-failed"
        );
        run.execution.remote_managed = Some(false);
        write_json(&path, &run).unwrap();
        std::fs::write(&state_path, "invalid state").unwrap();
        assert_eq!(reason(&app), "preflight-failed");
    }

    #[test]
    fn runtime_resume_busy_preserves_identity_fingerprint_and_pending_settlement() {
        use super::intervention::*;
        use super::runtime_resume::*;
        let temp = tempdir().unwrap();
        let (app, locator) = resume_test_app(&temp);
        let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
        let service = InterventionCommandService::new(&app);
        let before = service.inspect(locator.clone(), offer.request()).unwrap();
        assert_eq!(before.pause_reason, Some(PauseReason::ProcessInterrupted));
        // A corrupt, arbitrarily large historical stream must never be read.
        let dir = app.runtime_resume_attempt_dir(&locator);
        std::fs::write(
            dir.join("acp.timeline.jsonl"),
            "invalid history\n".repeat(100_000),
        )
        .unwrap();
        let activity = crate::acp::client::register_test_prompt_activity(
            dir,
            crate::acp::client::PromptActivity::Running,
        );
        let busy = app.inspect_runtime_resume(locator.clone()).unwrap();
        assert!(matches!(
            busy.readiness,
            RuntimeResumeReadiness::Busy { .. }
        ));
        assert_eq!(busy.offer, offer);
        assert_eq!(
            service
                .inspect(locator.clone(), offer.request())
                .unwrap()
                .expected_state,
            before.expected_state
        );
        assert_eq!(
            service.settlement(&locator, &offer.request()).unwrap(),
            InterventionSettlement::Pending
        );
        assert_eq!(
            app.execute_runtime_resume(offer.clone(), RuntimeResumeInput::default())
                .unwrap_err()
                .code,
            InterventionErrorCode::InterventionBusy
        );
        drop(activity);
        assert_eq!(
            app.inspect_runtime_resume(locator).unwrap().readiness,
            RuntimeResumeReadiness::Ready
        );
        assert_eq!(
            app.run_status("task-001", "run-001")
                .unwrap()
                .execution
                .revision,
            1
        );
    }

    #[test]
    fn runtime_resume_checks_only_current_interaction_files_without_history_hydration() {
        for permission in [true, false] {
            let temp = tempdir().unwrap();
            let (app, locator) = resume_test_app(&temp);
            let dir = app.runtime_resume_attempt_dir(&locator);
            let field = if permission {
                "pendingPermissionIds"
            } else {
                "pendingElicitationIds"
            };
            write_json(
                &dir.join("acp.snapshot.json"),
                &serde_json::json!({"timing":{"stateSnapshot":{field:["current-request"]}}}),
            )
            .unwrap();
            std::fs::write(
                dir.join("acp.timeline.jsonl"),
                "invalid history\n".repeat(100_000),
            )
            .unwrap();
            let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
            let (pending, response) = if permission {
                (
                    crate::acp::permission::pending_permission_file(&dir, "current-request"),
                    crate::acp::permission::permission_response_file(&dir, "current-request"),
                )
            } else {
                (
                    crate::acp::elicitation::pending_elicitation_file(&dir, "current-request"),
                    crate::acp::elicitation::elicitation_response_file(&dir, "current-request"),
                )
            };
            write_json(&pending, &serde_json::json!({})).unwrap();
            assert!(app.inspect_runtime_resume(locator.clone()).is_err());
            write_json(&response, &serde_json::json!({"requestId":"current-request", "elicitationId":"current-request", "action":"cancel", "cancelled":true, "decidedAt":"2026-11-17T00:00:00Z"})).unwrap();
            assert_eq!(app.inspect_runtime_resume(locator).unwrap().offer, offer);
        }
    }

    #[test]
    fn runtime_resume_prompt_cleanup_rechecks_the_original_source_and_boundary() {
        for change in ["none", "task-uuid", "boundary"] {
            let temp = tempdir().unwrap();
            let (app, locator) = resume_test_app(&temp);
            let events = Arc::new(Mutex::new(Vec::new()));
            let captured = events.clone();
            let run_path = app.paths.run_file(&locator.task_id, &locator.run_id);
            let app = app
                .with_inline_lifecycle_subscriber(Arc::new(move |event| {
                    captured.lock().unwrap().push(event)
                }))
                .with_prompt_turn_lifecycle(Arc::new(move |_, _| {
                    if change == "boundary" {
                        let mut run: RunState = read_json(&run_path)?;
                        run.execution.revision += 1;
                        write_json(&run_path, &run)?;
                    }
                    Ok(())
                }));
            app.notify_prompt_turn_finished(
                AcpLiveEventContext {
                    task_id: locator.task_id,
                    task_uuid: Some(
                        if change == "task-uuid" {
                            "stale-task"
                        } else {
                            "task-instance-a"
                        }
                        .into(),
                    ),
                    run_id: locator.run_id,
                    round_id: locator.round_id,
                    node_id: locator.node_id,
                    attempt_id: locator.attempt_id,
                    outer_node_id: None,
                    outer_attempt_id: None,
                },
                None,
                AcpTurnOutcome::Cancelled,
            )
            .unwrap();
            assert_eq!(
                events.lock().unwrap().len(),
                usize::from(change == "none"),
                "{change}"
            );
        }
    }

    #[test]
    fn runtime_resume_storage_failure_does_not_settle_the_source() {
        use super::intervention::*;
        let temp = tempdir().unwrap();
        let (app, locator) = resume_test_app(&temp);
        let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
        let path = app.paths.task_file(&locator.task_id);
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, "incomplete JSON").unwrap();
        let error = InterventionCommandService::new(&app)
            .settlement(&locator, &offer.request())
            .unwrap_err();
        assert_eq!(
            error.code,
            InterventionErrorCode::InterventionStorageUnavailable
        );
        assert!(error.retryable);
        std::fs::write(&path, original).unwrap();
        assert_eq!(app.inspect_runtime_resume(locator).unwrap().offer, offer);
    }

    #[test]
    fn runtime_resume_excludes_direct_manual_blocked_and_missing_source_identity() {
        for case in [
            "direct",
            "manual",
            "blocked",
            "waiting-for-input",
            "permission",
            "task-missing",
            "run-missing",
            "task-mismatch",
        ] {
            let temp = tempdir().unwrap();
            let (app, locator) = resume_test_app(&temp);
            let path = app.paths.run_file("task-001", "run-001");
            let mut run: RunState = read_json(&path).unwrap();
            match case {
                "direct" => write_json(
                    &app.paths
                        .task_dir("task-001")
                        .join("authoring/conversation.json"),
                    &serde_json::json!({"runMode":"direct"}),
                )
                .unwrap(),
                "manual" => {
                    let path = app.paths.node_file(
                        "task-001",
                        "run-001",
                        "round-001",
                        "worker",
                        "attempt-001",
                    );
                    let mut node: NodeState = read_json(&path).unwrap();
                    node.manual_check_pending = true;
                    write_json(&path, &node).unwrap();
                }
                "blocked" => run.pause_reason = Some(PauseReason::ErrorBlocked),
                "waiting-for-input" => run.pause_reason = Some(PauseReason::WaitingForUserInput),
                "permission" => run.pause_reason = Some(PauseReason::PermissionRequested),
                "task-missing" => {
                    let mut task: TaskState = read_json(&app.paths.task_file("task-001")).unwrap();
                    task.uuid = None;
                    write_json(&app.paths.task_file("task-001"), &task).unwrap();
                }
                "run-missing" => run.uuid = None,
                "task-mismatch" => run.task_uuid = Some("other-task-instance".into()),
                _ => unreachable!(),
            }
            write_json(&path, &run).unwrap();
            let before = std::fs::read(&path).unwrap();
            assert!(app.inspect_runtime_resume(locator).is_err(), "{case}");
            assert_eq!(
                std::fs::read(&path).unwrap(),
                before,
                "inspection must be read only: {case}"
            );
        }
    }

    #[test]
    fn runtime_resume_commit_rejects_replaced_uuid_or_boundary_without_writes() {
        use super::runtime_resume::*;
        for change in ["task-uuid", "run-uuid", "revision"] {
            let temp = tempdir().unwrap();
            let (app, locator) = resume_test_app(&temp);
            let offer = app.inspect_runtime_resume(locator).unwrap().offer;
            let admission = RuntimeResumeAdmission::new(offer);
            let run_path = app.paths.run_file("task-001", "run-001");
            let mut run: RunState = read_json(&run_path).unwrap();
            if change == "task-uuid" {
                let mut task: TaskState = read_json(&app.paths.task_file("task-001")).unwrap();
                task.uuid = Some("replacement".into());
                run.task_uuid = task.uuid.clone();
                write_json(&app.paths.task_file("task-001"), &task).unwrap();
            } else if change == "run-uuid" {
                run.uuid = Some("replacement".into());
            } else {
                run.execution.revision += 1;
            }
            write_json(&run_path, &run).unwrap();
            let round: RoundState =
                read_json(&app.paths.round_file("task-001", "run-001", "round-001")).unwrap();
            let node_path =
                app.paths
                    .node_file("task-001", "run-001", "round-001", "worker", "attempt-001");
            let mut node: NodeState = read_json(&node_path).unwrap();
            let before_run = std::fs::read(&run_path).unwrap();
            let before_node = std::fs::read(&node_path).unwrap();
            assert!(
                super::orchestrator::commit_fixed_run_continue(
                    &app,
                    "task-001",
                    "run-001",
                    &round,
                    &mut node,
                    "rejected-execution",
                    Some(super::orchestrator::FixedContinueSource::Runtime(
                        &admission
                    ))
                )
                .is_err(),
                "{change}"
            );
            assert_eq!(std::fs::read(&run_path).unwrap(), before_run);
            assert_eq!(std::fs::read(&node_path).unwrap(), before_node);
            assert_eq!(admission.committed_revision(), None);
        }
    }

    #[test]
    fn resume_usage_attempt_dirs_resolves_only_members_of_current_graph() {
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("leaf-a", DynamicNodeStatus::Running),
                dynamic_pause_node("leaf-b", DynamicNodeStatus::Paused),
            ],
        );
        let (t, r, round, node, a) = (
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        );
        let unrelated = app
            .paths
            .dynamic_node_attempt_dir(t, r, round, node, a, "not-in-graph", a);
        std::fs::create_dir_all(&unrelated).unwrap();
        let dirs = app.resume_usage_attempt_dirs(t, r).unwrap();
        assert!(dirs.contains(&app.paths.attempt_dir(t, r, round, node, a)));
        for id in ["leaf-a", "leaf-b"] {
            assert!(
                dirs.contains(
                    &app.paths
                        .dynamic_node_attempt_dir(t, r, round, node, a, id, a)
                )
            );
        }
        assert!(!dirs.contains(&unrelated));
    }

    #[test]
    fn remote_managed_dynamic_leaf_rejects_before_reservation() {
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        let mut leaf = dynamic_pause_node("leaf", DynamicNodeStatus::Paused);
        leaf.pause_reason = Some(PauseReason::ProcessInterrupted);
        write_dynamic_pause_fixture(&app, vec![leaf]);
        bind_resume_test_identity(&app);
        let locator = super::intervention::InterventionLocator {
            project_id: app.paths.project_id.clone(),
            node_id: "leaf".into(),
            outer_node_id: Some("ai-dynamic".into()),
            outer_attempt_id: Some("attempt-001".into()),
            ..resume_test_locator()
        };
        let path = app.paths.run_file(&locator.task_id, &locator.run_id);
        let mut run: RunState = read_json(&path).unwrap();
        run.execution.remote_managed = Some(true);
        write_json(&path, &run).unwrap();
        // An offer can be inspected before admission, even for a legacy graph.
        let graph_path = app.paths.dynamic_graph_file(
            &locator.task_id,
            &locator.run_id,
            &locator.round_id,
            "ai-dynamic",
            "attempt-001",
        );
        let mut graph: serde_json::Value = read_json(&graph_path).unwrap();
        graph["version"] = "0.3".into();
        write_json(&graph_path, &graph).unwrap();
        let before = std::fs::read(&graph_path).unwrap();
        let initial = app.inspect_runtime_resume(locator.clone()).unwrap();
        let error = app
            .execute_runtime_resume(initial.offer.clone(), Default::default())
            .unwrap_err();
        assert_eq!(error.details["reason"], "remote-execution-required");
        assert_eq!(app.inspect_runtime_resume(locator).unwrap(), initial);
        assert_eq!(std::fs::read(&graph_path).unwrap(), before);
    }

    #[test]
    fn interrupted_recovery_checks_all_live_leaves_before_pausing_the_parent() {
        use crate::acp::ownership::{AttemptLease, is_busy};
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("leaf-a", DynamicNodeStatus::Running),
                dynamic_pause_node("leaf-b", DynamicNodeStatus::Running),
            ],
        );
        let (task, run, round, outer, attempt) = (
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        );
        let leaf = app
            .paths
            .dynamic_node_attempt_dir(task, run, round, outer, attempt, "leaf-b", attempt);
        std::fs::create_dir_all(&leaf).unwrap();
        let files = [
            app.paths.run_file(task, run),
            app.paths.round_file(task, run, round),
            app.paths.node_file(task, run, round, outer, attempt),
            app.paths
                .dynamic_graph_file(task, run, round, outer, attempt),
        ];
        let snapshot = || files.each_ref().map(|path| std::fs::read(path).unwrap());
        let original = snapshot();
        let guard = AttemptLease::try_maintenance(&leaf).unwrap();
        for error in [
            app.run_continue_foreground(task, run, true).unwrap_err(),
            app.run_pause(task, run, PauseReason::ProcessInterrupted)
                .unwrap_err(),
        ] {
            assert!(is_busy(&error), "{error:#}");
            assert_eq!(snapshot(), original);
        }
        drop(guard);
        // A continuation cannot use a torn maintenance record. A plain pause
        // must still be able to stop the running node under that condition.
        std::fs::write(leaf.join("acp.timeline.maintenance.json"), b"{").unwrap();
        assert!(app.run_continue_foreground(task, run, true).is_err());
        assert_eq!(snapshot(), original);
        let stopped = app
            .run_pause(task, run, PauseReason::ProcessInterrupted)
            .unwrap();
        assert_eq!(stopped.status, RunStatus::Paused);
    }

    #[test]
    fn runtime_resume_dynamic_leaf_checks_maintenance_before_reserving_the_driver() {
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("leaf-a", DynamicNodeStatus::Running),
                dynamic_pause_node("leaf-b", DynamicNodeStatus::Running),
            ],
        );
        bind_resume_test_identity(&app);
        let locator = super::intervention::InterventionLocator {
            project_id: app.paths.project_id.clone(),
            node_id: "leaf-a".into(),
            outer_node_id: Some("ai-dynamic".into()),
            outer_attempt_id: Some("attempt-001".into()),
            ..resume_test_locator()
        };
        write_json(
            &app.runtime_resume_attempt_dir(&locator)
                .join("acp.snapshot.json"),
            &serde_json::json!({"latestTurnStatus":"cancelled", "stopReason":"cancelled"}),
        )
        .unwrap();
        let error = app.inspect_runtime_resume(locator.clone()).unwrap_err();
        assert_eq!(error.details.get("reason").unwrap(), "leaf-not-resumable");
        app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "leaf-a",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        assert_eq!(
            app.run_status("task-001", "run-001").unwrap().status,
            RunStatus::Running
        );
        app.inspect_runtime_resume(locator.clone()).unwrap();
        let dir = app.runtime_resume_attempt_dir(&locator);
        std::fs::write(dir.join("acp.timeline.maintenance.json"), b"{").unwrap();
        assert!(app.inspect_runtime_resume(locator).is_err());
        let graph = app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        );
        let run = app.paths.run_file("task-001", "run-001");
        let state = || [&run, &graph].map(|path| std::fs::read(path).unwrap());
        let before = state();
        let err = super::orchestrator::run_continue_dynamic_inner_background(
            &app,
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "leaf-a",
            "attempt-001",
            None,
            None,
            Vec::new(),
            None,
            None,
        )
        .unwrap_err();
        assert!(
            err.downcast_ref::<crate::acp::timeline::maintenance::MaintenanceError>()
                .is_some(),
            "leaf bypassed maintenance: {err}"
        );
        assert_eq!(state(), before);
    }

    #[test]
    fn runtime_resume_dynamic_leaf_notifies_while_sibling_runs_and_ignores_sibling_revision() {
        let temp = tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
            move |event| captured.lock().unwrap().push(event),
        ));
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("leaf-a", DynamicNodeStatus::Running),
                dynamic_pause_node("leaf-b", DynamicNodeStatus::Running),
            ],
        );
        bind_resume_test_identity(&app);
        let locator = super::intervention::InterventionLocator {
            project_id: app.paths.project_id.clone(),
            node_id: "leaf-a".into(),
            outer_node_id: Some("ai-dynamic".into()),
            outer_attempt_id: Some("attempt-001".into()),
            ..resume_test_locator()
        };
        write_json(
            &app.runtime_resume_attempt_dir(&locator)
                .join("acp.snapshot.json"),
            &serde_json::json!({"latestTurnStatus":"cancelled", "stopReason":"cancelled"}),
        )
        .unwrap();
        let error = app.inspect_runtime_resume(locator.clone()).unwrap_err();
        assert_eq!(error.details.get("reason").unwrap(), "leaf-not-resumable");
        app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "leaf-a",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        assert_eq!(
            app.run_status("task-001", "run-001").unwrap().status,
            RunStatus::Running
        );
        let inspected = app.inspect_runtime_resume(locator.clone()).unwrap();
        assert_eq!(
            inspected.pause_reason,
            Some(PauseReason::ProcessInterrupted)
        );
        let offer = inspected.offer;
        let mut emitted = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                RuntimeLifecycleEvent::InterventionRequested {
                    request, node_id, ..
                } if node_id == "leaf-a" => Some(request.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(emitted.len(), 2, "cleanup rechecks the same request");
        emitted.dedup();
        assert_eq!(emitted, vec![offer.request()]);
        app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "leaf-b",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        assert_eq!(app.inspect_runtime_resume(locator).unwrap().offer, offer);
    }

    #[test]
    fn runtime_resume_whole_dynamic_pause_publishes_each_actionable_leaf_once() {
        for reason in [PauseReason::ProcessInterrupted, PauseReason::ErrorBlocked] {
            let temp = tempdir().unwrap();
            let events = Arc::new(Mutex::new(Vec::new()));
            let captured = events.clone();
            let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
                move |event| captured.lock().unwrap().push(event),
            ));
            let mut completed = dynamic_pause_node("leaf-done", DynamicNodeStatus::Completed);
            completed.outcome = Some(crate::domain::NodeOutcome::Success);
            write_dynamic_pause_fixture(
                &app,
                vec![
                    dynamic_pause_node("leaf-a", DynamicNodeStatus::Running),
                    dynamic_pause_node("leaf-b", DynamicNodeStatus::Running),
                    completed,
                ],
            );
            bind_resume_test_identity(&app);

            app.run_pause("task-001", "run-001", reason).unwrap();
            // Re-observing the same stopped Run must not create another request.
            app.run_pause("task-001", "run-001", reason).unwrap();
            let mut emitted = events
                .lock()
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    RuntimeLifecycleEvent::InterventionRequested {
                        node_id, request, ..
                    } => Some((node_id.clone(), request.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if reason == PauseReason::ErrorBlocked {
                assert!(
                    emitted.is_empty(),
                    "blocked pauses have no generic resume action"
                );
                continue;
            }
            let expected = ["leaf-a", "leaf-b"]
                .into_iter()
                .map(|node_id| {
                    let locator = super::intervention::InterventionLocator {
                        project_id: app.paths.project_id.clone(),
                        node_id: node_id.into(),
                        outer_node_id: Some("ai-dynamic".into()),
                        outer_attempt_id: Some("attempt-001".into()),
                        ..resume_test_locator()
                    };
                    let offer = app.inspect_runtime_resume(locator).unwrap().offer;
                    (node_id.to_string(), offer.request())
                })
                .collect::<Vec<_>>();
            emitted.sort_by(|left, right| left.0.cmp(&right.0));
            emitted.dedup();
            assert_eq!(
                emitted, expected,
                "every committed resumable leaf needs its own request"
            );
        }
    }

    #[test]
    fn runtime_resume_pause_publication_precedes_cleanup() {
        for dynamic in [false, true] {
            let temp = tempdir().unwrap();
            let events = Arc::new(Mutex::new(Vec::new()));
            let captured = events.clone();
            let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
                move |event| captured.lock().unwrap().push(event),
            ));
            if dynamic {
                write_dynamic_pause_fixture(
                    &app,
                    vec![dynamic_pause_node("leaf-a", DynamicNodeStatus::Running)],
                );
            } else {
                write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
            }
            bind_resume_test_identity(&app);
            let (at_cleanup, observed_cleanup) = std::sync::mpsc::channel();
            let release = Arc::new(std::sync::Barrier::new(2));
            let release_cleanup = release.clone();
            let at_cleanup_events = events.clone();
            let before_cleanup = std::thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    super::orchestrator::PAUSE_CLEANUP_TEST_HOOK.with(|slot| {
                        *slot.borrow_mut() = Some(Box::new(move || {
                            at_cleanup
                                .send(at_cleanup_events.lock().unwrap().clone())
                                .unwrap();
                            release_cleanup.wait();
                            Ok(())
                        }));
                    });
                    app.run_pause("task-001", "run-001", PauseReason::ProcessInterrupted)
                });
                let snapshot = observed_cleanup.recv().unwrap();
                release.wait();
                worker.join().unwrap().unwrap();
                snapshot
            });
            assert!(
                before_cleanup
                    .iter()
                    .any(|event| matches!(event, RuntimeLifecycleEvent::RunPaused { .. })),
                "RunPaused must precede cleanup (dynamic={dynamic})"
            );
            assert!(
                before_cleanup.iter().any(|event| matches!(
                    event,
                    RuntimeLifecycleEvent::InterventionRequested { .. }
                )),
                "resume request must precede cleanup (dynamic={dynamic})"
            );
            assert_eq!(
                events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|event| matches!(event, RuntimeLifecycleEvent::RunPaused { .. }))
                    .count(),
                1
            );
            let repository = Arc::new(crate::im::ImRepository::new(
                Utf8PathBuf::from_path_buf(temp.path().join("outbox.db")).unwrap(),
            ));
            let projector = crate::im::ImLifecycleProjector::new(repository);
            let targets =
                crate::im::ImChannelKind::ALL.map(|channel| crate::im::ImProjectionTarget {
                    channel,
                    enabled: true,
                    credential_available: true,
                    capabilities: match channel {
                        crate::im::ImChannelKind::WeCom => {
                            crate::im::connectors::wecom::WECOM_CHANNEL_CAPABILITIES
                        }
                        crate::im::ImChannelKind::Feishu => {
                            crate::im::connectors::feishu::FEISHU_CHANNEL_CAPABILITIES
                        }
                    },
                    destination: Some(crate::im::ImDestination {
                        destination_id: format!("{channel:?}-user"),
                        conversation_id: format!("{channel:?}-chat"),
                        authorized_actor_id: format!("{channel:?}-actor"),
                    }),
                    notifications: Default::default(),
                });
            let mut inserted = 0;
            let mut duplicates = 0;
            for event in events.lock().unwrap().iter().filter(|event| {
                matches!(event, RuntimeLifecycleEvent::InterventionRequested { .. })
            }) {
                let result = projector.project_event(&app, event, &targets, 100).unwrap();
                inserted += result.inserted;
                duplicates += result.duplicates;
            }
            assert_eq!(
                inserted, 2,
                "one delivery per channel for a committed pause"
            );
            assert_eq!(
                duplicates, 2,
                "post-cleanup replay must deduplicate in the existing outbox"
            );
        }
    }

    #[test]
    fn runtime_resume_pause_cleanup_preserves_a_new_prompt_generation() {
        use crate::acp::{client, events::*};
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        bind_resume_test_identity(&app);
        let dir =
            app.paths
                .attempt_dir("task-001", "run-001", "round-001", "worker", "attempt-001");
        let snapshot = dir.join("acp.snapshot.json");
        let old = serde_json::json!({"sessionId":"session-a", "availability":"established", "acpRevision":1, "turnId":"turn-old", "lifecycleOperationId":"operation-old", "liveTurnActivity":"running", "latestTurnStatus":"none"});
        write_json(&snapshot, &old).unwrap();
        let new = serde_json::json!({"sessionId":"session-a", "availability":"established", "acpRevision":3, "turnId":"turn-new", "lifecycleOperationId":"operation-new", "liveTurnActivity":"running", "latestTurnStatus":"none"});
        let new_in_cleanup = new.clone();
        let snapshot_in_cleanup = snapshot.clone();
        let registration = Arc::new(Mutex::new(None));
        let register_in_cleanup = registration.clone();
        let resumed_app = app.clone_for_background();
        let resumed_dir = dir.clone();
        super::orchestrator::PAUSE_CLEANUP_TEST_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let mut run = resumed_app.run_status("task-001", "run-001")?;
                run.status = RunStatus::Running;
                run.pause_reason = None;
                run.transition_current_execution(
                    RuntimeExecutionPhase::StartingNode,
                    "2026-11-17T00:00:01Z",
                )?;
                write_json(&resumed_app.paths.run_file("task-001", "run-001"), &run)?;
                write_json(&snapshot_in_cleanup, &new_in_cleanup)?;
                *register_in_cleanup.lock().unwrap() = Some(client::register_test_prompt_activity(
                    resumed_dir,
                    client::PromptActivity::Running,
                ));
                Ok(())
            }));
        });
        app.run_pause("task-001", "run-001", PauseReason::ProcessInterrupted)
            .unwrap();
        assert_eq!(
            client::prompt_activity(&dir),
            Some(client::PromptActivity::Running),
            "late pause cleanup must not cancel the new provider control"
        );
        assert_eq!(
            read_lifecycle_header_snapshot(&snapshot)
                .unwrap()
                .unwrap()
                .turn_id
                .as_deref(),
            Some("turn-new")
        );
        assert_eq!(
            read_json::<serde_json::Value>(&snapshot).unwrap(),
            new,
            "late pause cleanup must not settle the new ACP turn"
        );
    }

    #[test]
    fn runtime_resume_leaf_auxiliary_projection_failure_does_not_hide_committed_pause() {
        let temp = tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
            move |event| captured.lock().unwrap().push(event),
        ));
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("leaf-a", DynamicNodeStatus::Running),
                dynamic_pause_node("leaf-b", DynamicNodeStatus::Running),
            ],
        );
        bind_resume_test_identity(&app);
        let projection = app.paths.dynamic_coordination_snapshot_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        );
        std::fs::create_dir_all(projection.as_std_path()).unwrap();
        let result = app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "leaf-a",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        );
        let graph = crate::dynamic_store::load_dynamic_graph(
            &app.paths.dynamic_graph_file(
                "task-001",
                "run-001",
                "round-001",
                "ai-dynamic",
                "attempt-001",
            ),
            &app.paths.repo_root,
        )
        .unwrap();
        assert_eq!(
            graph.nodes[0].status,
            DynamicNodeStatus::Paused,
            "fixture must fail only after canonical graph commit"
        );
        assert!(
            result.is_ok(),
            "auxiliary projection cannot reject an already committed pause: {result:?}"
        );
        assert!(events.lock().unwrap().iter().any(|event| matches!(event, RuntimeLifecycleEvent::InterventionRequested { node_id, .. } if node_id == "leaf-a")), "committed leaf must publish before auxiliary projections");
    }

    #[test]
    fn runtime_resume_leaf_cleanup_failure_preserves_committed_pause_and_publication() {
        for sibling_active in [true, false] {
            let temp = tempdir().unwrap();
            let events = Arc::new(Mutex::new(Vec::new()));
            let captured = events.clone();
            let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
                move |event| captured.lock().unwrap().push(event),
            ));
            let mut nodes = vec![dynamic_pause_node("leaf-a", DynamicNodeStatus::Running)];
            if sibling_active {
                nodes.push(dynamic_pause_node("leaf-b", DynamicNodeStatus::Running));
            }
            write_dynamic_pause_fixture(&app, nodes);
            bind_resume_test_identity(&app);
            super::orchestrator::PAUSE_CLEANUP_TEST_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(|| {
                    Err(anyhow::anyhow!("injected dynamic lease cleanup failure"))
                }));
            });
            let paused = app.pause_dynamic_attempt_runtime_state(
                "task-001",
                "run-001",
                "round-001",
                "ai-dynamic",
                "attempt-001",
                "leaf-a",
                "attempt-001",
                PauseReason::ProcessInterrupted,
            );
            let graph = crate::dynamic_store::load_dynamic_graph(
                &app.paths.dynamic_graph_file(
                    "task-001",
                    "run-001",
                    "round-001",
                    "ai-dynamic",
                    "attempt-001",
                ),
                &app.paths.repo_root,
            )
            .unwrap();
            assert_eq!(graph.nodes[0].status, DynamicNodeStatus::Paused);
            assert!(
                paused.is_ok(),
                "cleanup failure must not reject committed pause: {paused:?}"
            );
            assert!(events.lock().unwrap().iter().any(|event| matches!(event, RuntimeLifecycleEvent::InterventionRequested { node_id, .. } if node_id == "leaf-a")), "committed leaf must publish despite cleanup failure");
        }
    }

    #[test]
    fn runtime_resume_preflight_failure_preserves_original_request() {
        let temp = tempdir().unwrap();
        let (app, locator) = resume_test_app(&temp);
        let offer = app.inspect_runtime_resume(locator.clone()).unwrap().offer;
        let error = app
            .execute_runtime_resume(offer.clone(), Default::default())
            .unwrap_err();
        assert!(error.retryable);
        assert_eq!(app.inspect_runtime_resume(locator).unwrap().offer, offer);
    }

    #[test]
    fn background_continue_prelaunch_failure_converges_and_allows_retry() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(
            &app,
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            None,
        );

        // Admission needs a valid plan. A missing role then fails the background
        // launch, after admission, so this exercises convergence rather than preflight.
        let workflow = serde_json::from_value(serde_json::json!({
            "version": VERSION, "id": "continue-fixture", "entry": "worker",
            "nodes": [{"type": "worker", "id": "worker", "provider": "claude-acp", "profile": "missing-fixture-role"}],
            "edges": [{"from": "worker", "to": crate::dsl::END_NODE, "on": "success"}]
        })).unwrap();
        crate::execution_plan::publish_initial_workflow(
            &app.paths,
            "task-001",
            "run-001",
            workflow,
            Default::default(),
        )
        .unwrap();

        let error = app
            .run_continue_background("task-001", "run-001", None, None)
            .unwrap_err();
        let runtime_error = error
            .downcast_ref::<crate::runtime_error::RuntimeError>()
            .unwrap_or_else(|| {
                panic!("background continue must return a structured launch error: {error:#}")
            });
        assert_eq!(
            runtime_error.info.code_str(),
            "runtime.continue-launch-failed"
        );
        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        assert_eq!(run.pause_reason, Some(PauseReason::RuntimeAbnormal));
        assert_eq!(run.execution.phase, RuntimeExecutionPhase::Paused);
        assert_eq!(run.execution.revision, 3);

        let retry_error = app
            .run_continue_background(
                "task-001",
                "run-001",
                Some("prompt-002".to_string()),
                Some("需要加至少一个测试案例".to_string()),
            )
            .unwrap_err();
        assert!(
            !format!("{retry_error:#}").contains("pending continue action"),
            "a failed launch must not leave metrics state that blocks the next continue"
        );
        let retried_run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(retried_run.status, RunStatus::Paused);
        assert_eq!(retried_run.pause_reason, Some(PauseReason::RuntimeAbnormal));
        assert_eq!(retried_run.execution.phase, RuntimeExecutionPhase::Paused);
        assert_eq!(retried_run.execution.revision, 5);
    }

    #[test]
    fn late_fixed_continue_failure_only_pauses_the_original_active_attempt() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));

        let result = app
            .pause_attempt_runtime_state_if_active_execution(
                "task-001",
                "run-001",
                "round-001",
                "worker",
                "attempt-001",
                "execution-a",
                PauseReason::RuntimeAbnormal,
            )
            .unwrap();
        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(
            result,
            AttemptRuntimePauseResult::Converged {
                paused_at: run.updated_at.clone(),
            }
        );
        assert_eq!(run.pause_reason, Some(PauseReason::RuntimeAbnormal));

        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        app.pause_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-b"));
        assert_eq!(
            app.pause_attempt_runtime_state_if_active_execution(
                "task-001",
                "run-001",
                "round-001",
                "worker",
                "attempt-001",
                "execution-a",
                PauseReason::RuntimeAbnormal,
            )
            .unwrap(),
            AttemptRuntimePauseResult::Superseded
        );
        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        let node: NodeState = read_json(&app.paths.node_file(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
        ))
        .unwrap();
        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(run.pause_reason, None);
        assert_eq!(node.status, RunStatus::Running);
        assert_eq!(node.runtime_execution_id.as_deref(), Some("execution-b"));
    }

    #[test]
    fn run_pause_publishes_only_one_state_event() {
        let temp = tempdir().unwrap();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap())
            .with_inline_lifecycle_subscriber(Arc::new(move |event| {
                captured.lock().unwrap().push(event);
            }));
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, None);
        for _ in 0..2 {
            app.run_pause("task-001", "run-001", PauseReason::ProcessInterrupted)
                .unwrap();
        }
        assert_eq!(events.lock().unwrap().len(), 1);
        assert!(matches!(
            &events.lock().unwrap()[0],
            RuntimeLifecycleEvent::RunPaused { .. }
        ));
    }

    #[test]
    fn run_pause_invalidates_the_execution_before_a_late_runtime_write() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        let mut stale_run: RunState =
            read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        let mut stale_round: RoundState =
            read_json(&app.paths.round_file("task-001", "run-001", "round-001")).unwrap();
        let mut stale_node: NodeState = read_json(&app.paths.node_file(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
        ))
        .unwrap();

        app.run_pause("task-001", "run-001", PauseReason::ProcessInterrupted)
            .unwrap();
        stale_run.status = RunStatus::Completed;
        stale_run.outcome = Some(RunOutcome::Success);
        stale_round.status = RunStatus::Completed;
        stale_round.outcome = Some(RunOutcome::Success);
        stale_node.status = RunStatus::Completed;
        stale_node.outcome = Some(NodeOutcome::Success);
        stale_node.finished_at = Some("2026-08-10T00:00:02Z".to_string());
        assert!(
            !super::state_access::persist_runtime_state_if_execution_current(
                &app,
                "task-001",
                &mut stale_run,
                &stale_round,
                &stale_node,
            )
            .unwrap()
        );

        let durable_run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        let durable_node: NodeState = read_json(&app.paths.node_file(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
        ))
        .unwrap();
        assert_eq!(durable_run.status, RunStatus::Paused);
        assert_eq!(
            durable_run.pause_reason,
            Some(PauseReason::ProcessInterrupted)
        );
        assert_eq!(durable_run.execution.phase, RuntimeExecutionPhase::Paused);
        assert_eq!(durable_run.execution.revision, 2);
        assert_eq!(durable_node.status, RunStatus::Paused);
        assert_eq!(durable_node.runtime_execution_id, None);
    }

    #[test]
    fn node_completion_preserves_newer_durable_execution_phase() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        let mut stale_run = app.run_status("task-001", "run-001").unwrap();
        let round: RoundState =
            read_json(&app.paths.round_file("task-001", "run-001", "round-001")).unwrap();
        let mut node: NodeState = read_json(&app.paths.node_file(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
        ))
        .unwrap();
        let mut durable_run = stale_run.clone();
        durable_run
            .transition_current_execution(
                RuntimeExecutionPhase::FinalizingArtifact,
                "2026-08-10T00:00:02Z",
            )
            .unwrap();
        write_json(&app.paths.run_file("task-001", "run-001"), &durable_run).unwrap();
        node.status = RunStatus::Completed;
        node.outcome = Some(NodeOutcome::Success);
        node.finished_at = Some("2026-08-10T00:00:03Z".to_string());

        assert!(
            super::state_access::persist_runtime_state_if_execution_current(
                &app,
                "task-001",
                &mut stale_run,
                &round,
                &node,
            )
            .unwrap()
        );

        let persisted: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(
            persisted.execution.phase,
            RuntimeExecutionPhase::FinalizingArtifact
        );
        assert_eq!(persisted.execution.revision, durable_run.execution.revision);
    }

    #[test]
    fn startup_recovery_pauses_running_runtime_execution_authoritatively() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));
        write_json(
            &app.paths.task_file("task-001"),
            &TaskState::new("task-001"),
        )
        .unwrap();

        let hint = app.paths.provider_pid_file(
            "task-001",
            "run-001",
            "round-001",
            "worker",
            "attempt-001",
        );
        std::fs::create_dir_all(hint.parent().unwrap()).unwrap();
        std::fs::write(&hint, u32::MAX.to_string()).unwrap();
        let recovered = app.recover_interrupted_running_sessions().unwrap();
        assert_eq!(std::fs::read_to_string(hint).unwrap(), u32::MAX.to_string());
        assert!(crate::process::take_fixture_termination_requests().is_empty());

        assert_eq!(recovered.len(), 1);
        let run = app.run_status("task-001", "run-001").unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
        assert_eq!(run.execution.phase, RuntimeExecutionPhase::Paused);
        assert_eq!(run.execution.revision, 2);
    }

    #[test]
    fn headless_continue_rejects_running_run_without_recovery() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));

        let error = app
            .run_continue_foreground("task-001", "run-001", false)
            .unwrap_err();

        assert_eq!(
            crate::runtime_error::normalize_runtime_error(&error).code_str(),
            "runtime.continue-run-still-running"
        );
        let run = app.run_status("task-001", "run-001").unwrap();
        assert_eq!(run.status, RunStatus::Running);
    }

    #[test]
    fn headless_continue_recovers_interrupted_run_as_process_interrupted() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(&app, RunStatus::Running, None, Some("execution-a"));

        // The fixture has no workflow to drive; recovery is what is under test.
        let _ = app.run_continue_foreground("task-001", "run-001", true);

        let run = app.run_status("task-001", "run-001").unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
        assert_eq!(run.execution.phase, RuntimeExecutionPhase::Paused);
    }

    #[test]
    fn active_or_resumable_run_selection_does_not_depend_on_progress_files() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap());
        write_fixed_attempt_fixture(
            &app,
            RunStatus::Paused,
            Some(PauseReason::ProcessInterrupted),
            None,
        );
        write_json(
            &app.paths.run_progress_file("task-001", "run-999"),
            &serde_json::json!({ "status": "running" }),
        )
        .unwrap();

        assert_eq!(
            app.find_active_or_resumable_run_id("task-001").unwrap(),
            Some("run-001".to_string())
        );
        assert!(app.paths.run_progress_file("task-001", "run-001").exists() == false);
    }

    fn test_path_config() -> StoragePathConfig {
        StoragePathConfig {
            app_key: "gold-band-app-test",
            config_dir_name: ".gold-band-app-test",
            home_env_var: "GOLD_BAND_APP_TEST_HOME",
        }
    }

    #[test]
    fn auto_template_ids_are_name_independent_distributed_ids() {
        let store = AutoTemplateStore {
            version: VERSION.to_string(),
            templates: Vec::new(),
        };

        let first = next_auto_template_id(&store);
        let second = next_auto_template_id(&store);

        assert!(first.starts_with("auto-template-"));
        assert!(second.starts_with("auto-template-"));
        assert_eq!(first.len(), "auto-template-".len() + 32);
        assert_ne!(first, second);
    }

    fn set_test_home(repo_root: &Utf8PathBuf) {
        unsafe {
            std::env::set_var(
                test_path_config().home_env_var,
                repo_root.join("home").as_str(),
            )
        };
    }

    pub(super) fn test_app(repo_root: Utf8PathBuf) -> App {
        set_test_home(&repo_root);
        App::with_config_and_path_config(repo_root, RuntimeConfig::default(), test_path_config())
    }

    fn direct_metrics_test_fixture(repo_root: Utf8PathBuf) -> (App, TaskState) {
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = App::new(repo_root).with_metrics_collection_enabled(true);
        let mut workflow = worker_workflow(None, None);
        let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
        let task = app
            .create_task_from_requirement(CreateTaskInput {
                title: Some("Direct metrics".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "report this Direct turn".to_string(),
                workflow,
                workflow_template_id: None,
                origin: None,
            })
            .unwrap()
            .task;
        write_json(
            &app.paths
                .task_dir(&task.id)
                .join("authoring")
                .join("conversation.json"),
            &serde_json::json!({
                "runMode": "direct",
                "agentIdentity": { "displayName": "Claude" },
                "directConfig": { "agentType": "claude-acp" }
            }),
        )
        .unwrap();
        (app, task)
    }

    fn direct_metrics_source_event(
        app: &App,
        task_id: &str,
        turn_id: &str,
        occurred_at: &str,
        transition: DirectTurnLifecycleTransition,
    ) -> RuntimeLifecycleEvent {
        RuntimeLifecycleEvent::DirectTurnLifecycle(DirectTurnLifecycleEvent {
            project_id: app.paths.project_id.clone(),
            context: AcpLiveEventContext {
                task_id: task_id.to_string(),
                task_uuid: app.task_show(task_id).unwrap().uuid,
                run_id: "run-001".to_string(),
                round_id: "round-001".to_string(),
                node_id: "direct-agent".to_string(),
                attempt_id: "attempt-001".to_string(),
                outer_node_id: None,
                outer_attempt_id: None,
            },
            turn_id: turn_id.to_string(),
            occurred_at: occurred_at.to_string(),
            repo_root: app.paths.repo_root.to_string(),
            transition,
        })
    }

    fn direct_metrics_fact_receiver(
        app: &App,
    ) -> mpsc::Receiver<crate::app::observability::PendingMetricsFact> {
        app.lifecycle_bus
            .subscribe_inline(app.create_metrics_fact_producer());
        let (sender, receiver) = mpsc::channel();
        app.lifecycle_bus.subscribe_inline(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::PendingMetricsFact(fact) = event {
                sender.send(fact).unwrap();
            }
        }));
        receiver
    }

    fn test_app_with_provider_capabilities(
        repo_root: Utf8PathBuf,
        capabilities: serde_json::Value,
    ) -> App {
        test_app_with_named_provider_capabilities(repo_root, "claude-acp", capabilities)
    }

    pub(super) fn test_app_with_named_provider_capabilities(
        repo_root: Utf8PathBuf,
        provider: &str,
        capabilities: serde_json::Value,
    ) -> App {
        set_test_home(&repo_root);
        let mut config = RuntimeConfig::default();
        let id: crate::config::ManagedAgentId = provider.parse().unwrap();
        if let Some(mut agent_config) = catalog_agent_default_config(provider) {
            agent_config.executable_path = Some(
                std::env::current_exe()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            config.agents.insert(id.clone(), agent_config);
        }
        let fingerprint = config.agents[&id].diagnostic_fingerprint(&id).unwrap();
        App::with_config_and_path_config(
            repo_root,
            config.with_provider_diagnostics(std::collections::BTreeMap::from([(
                provider.to_string(),
                ProviderDiagnosticSnapshot {
                    config_fingerprint: Some(fingerprint),
                    available: true,
                    error: None,
                    checked_at: "2026-06-24T00:00:00Z".to_string(),
                    capabilities: Some(capabilities),
                },
            )])),
            test_path_config(),
        )
    }

    pub(super) fn worker_workflow(
        model: Option<&str>,
        permission_mode: Option<&str>,
    ) -> WorkflowDsl {
        WorkflowDsl {
            version: "0.1".to_string(),
            id: "workflow-test".to_string(),
            entry: "dev".to_string(),
            nodes: vec![NodeDsl::Worker(WorkerNode {
                dependencies: Vec::new(),
                id: "dev".to_string(),
                execution_slot_id: None,
                provider: Some("claude-acp".to_string()),
                profile: None,
                permission_mode: permission_mode.map(str::to_string),
                auto_accept: false,
                config_options: Default::default(),
                model: model.map(str::to_string),
                goal: Some("do work".to_string()),
                success_condition: None,
                output: None,
                manual_check: None,
                prompt_envelope: crate::dsl::PromptEnvelopeMode::RuntimeManaged,
            })],
            edges: vec![crate::dsl::EdgeDsl {
                from: "dev".to_string(),
                to: crate::dsl::END_NODE.to_string(),
                on: crate::dsl::EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            }],
            control: WorkflowControl::default(),
        }
    }

    #[test]
    fn task_create_and_metadata_update_refresh_search_index() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let db_path = Utf8PathBuf::from_path_buf(temp.path().join("search.db")).unwrap();
        let index = Arc::new(SearchIndex::open(&db_path).unwrap());
        let mut app = test_app(repo_root);
        app.task_search_indexer = {
            let index = index.clone();
            Arc::new(move |task_dir, task_id| index.index_task_with_retry(task_dir, task_id))
        };
        let mut workflow = worker_workflow(None, None);
        let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;

        let created = app
            .create_task_from_requirement(CreateTaskInput {
                title: Some("Searchable conversation".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "find a project file".to_string(),
                workflow,
                workflow_template_id: None,
                origin: None,
            })
            .unwrap();

        let created_results = index.search_tasks("searchable", 10).unwrap();
        assert_eq!(created_results.len(), 1);
        assert_eq!(created_results[0].task_id, created.task.id);

        app.update_task_metadata(
            &created.task.id,
            created.task.uuid.as_deref().unwrap(),
            "Renamed conversation",
            None,
        )
        .unwrap();

        assert!(index.search_tasks("searchable", 10).unwrap().is_empty());
        let renamed_results = index.search_tasks("renamed", 10).unwrap();
        assert_eq!(renamed_results.len(), 1);
        assert_eq!(renamed_results[0].task_id, created.task.id);
    }

    #[test]
    fn prepared_run_drop_removes_only_the_unaccepted_run() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = test_app_with_provider_capabilities(repo_root, serde_json::json!({}));
        let mut workflow = worker_workflow(None, None);
        let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
        let created = app
            .create_task_from_requirement(CreateTaskInput {
                title: Some("Prepared run".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "prepare without launching".to_string(),
                workflow,
                workflow_template_id: None,
                origin: None,
            })
            .unwrap();

        let prepared = app.prepare_run(&created.task.id, None).unwrap();
        let run_id = prepared.run().id.clone();
        assert!(app.paths.run_dir(&created.task.id, &run_id).exists());

        drop(prepared);

        assert!(!app.paths.run_dir(&created.task.id, &run_id).exists());
        assert!(app.paths.task_file(&created.task.id).exists());
    }

    #[test]
    fn prepared_run_authoring_override_is_run_scoped() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = test_app_with_provider_capabilities(
            repo_root,
            serde_json::json!({
                "configOptions": [{
                    "id": "model",
                    "category": "model",
                    "options": [{ "value": "sonnet", "name": "Sonnet" }]
                }]
            }),
        );
        let mut workflow = worker_workflow(None, None);
        let NodeDsl::Worker(worker) = &mut workflow.nodes[0] else {
            panic!("expected worker workflow")
        };
        worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
        let created = app
            .create_task_from_requirement(CreateTaskInput {
                title: Some("Scheduled override".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "use the scheduled model".to_string(),
                workflow,
                workflow_template_id: None,
                origin: None,
            })
            .unwrap();
        let authoring_path = app.paths.workflow_file(&created.task.id);
        let original_authoring = std::fs::read(authoring_path.as_std_path()).unwrap();
        let mut scheduled_authoring = app.task_authoring_workflow(&created.task.id).unwrap();
        scheduled_authoring.model_bindings.bindings[0].model_id = Some("sonnet".to_string());
        scheduled_authoring.model_bindings.binding_revision += 1;

        let scheduled = app
            .prepare_run_with_authoring(&created.task.id, &scheduled_authoring)
            .unwrap();
        let scheduled_snapshot: WorkflowDsl = read_json(
            &app.paths
                .workflow_snapshot_file(&created.task.id, &scheduled.run().id),
        )
        .unwrap();
        let NodeDsl::Worker(scheduled_worker) = &scheduled_snapshot.nodes[0] else {
            panic!("expected worker workflow")
        };
        assert_eq!(scheduled_worker.model.as_deref(), Some("sonnet"));
        assert_eq!(
            std::fs::read(authoring_path.as_std_path()).unwrap(),
            original_authoring
        );
        drop(scheduled);

        let manual = app.prepare_run(&created.task.id, None).unwrap();
        let manual_snapshot: WorkflowDsl = read_json(
            &app.paths
                .workflow_snapshot_file(&created.task.id, &manual.run().id),
        )
        .unwrap();
        let NodeDsl::Worker(manual_worker) = &manual_snapshot.nodes[0] else {
            panic!("expected worker workflow")
        };
        assert_eq!(manual_worker.model, None);
    }

    #[test]
    fn owned_task_directory_rolls_back_until_disarmed() {
        let temp = tempdir().unwrap();
        let rollback_dir = Utf8PathBuf::from_path_buf(temp.path().join("rollback")).unwrap();
        std::fs::create_dir_all(rollback_dir.as_std_path()).unwrap();
        drop(OwnedTaskDirectory::new(rollback_dir.clone()));
        assert!(!rollback_dir.exists());

        let committed_dir = Utf8PathBuf::from_path_buf(temp.path().join("committed")).unwrap();
        std::fs::create_dir_all(committed_dir.as_std_path()).unwrap();
        let mut owned = OwnedTaskDirectory::new(committed_dir.clone());
        owned.disarm();
        drop(owned);
        assert!(committed_dir.exists());
    }

    fn sample_run_paused_event() -> RuntimeLifecycleEvent {
        RuntimeLifecycleEvent::RunPaused {
            event_id: "project-1:task-1:run-1:round-1:node-1:attempt-1:waiting-for-user-input"
                .to_string(),
            occurred_at: "2026-01-01T00:00:00".to_string(),
            scheduled_occurrence_id: None,
            project_id: "project-1".to_string(),
            task_id: "task-1".to_string(),
            task_uuid: None,
            run_id: "run-1".to_string(),
            round_id: "round-1".to_string(),
            node_id: "node-1".to_string(),
            attempt_id: "attempt-1".to_string(),
            node_label: "节点".to_string(),
            pause_reason: PauseReason::WaitingForUserInput,
            task_title: Some("标题".to_string()),
        }
    }

    fn resumability_run(reason: PauseReason) -> RunState {
        RunState {
            connection_specs: Vec::new(),
            version: VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            status: RunStatus::Paused,
            outcome: None,
            started_at: "1Z".to_string(),
            updated_at: "1Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: Some("round-001".to_string()),
            current_node: Some("node-001".to_string()),
            current_attempt: Some("attempt-001".to_string()),
            new_rounds_opened: 0,
            pause_reason: Some(reason),
            uuid: None,
            rerun: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
        }
    }

    #[test]
    fn runtime_abnormal_is_continuable_but_error_blocked_is_not() {
        assert!(super::is_run_continuable(&resumability_run(
            PauseReason::RuntimeAbnormal
        )));
        assert!(super::is_run_continuable(&resumability_run(
            PauseReason::ProcessInterrupted
        )));
        assert!(!super::is_run_continuable(&resumability_run(
            PauseReason::WaitingForUserInput
        )));
        assert!(!super::is_run_continuable(&resumability_run(
            PauseReason::ErrorBlocked
        )));
        assert!(!super::is_run_continuable(&resumability_run(
            PauseReason::PermissionRequested
        )));
    }

    #[test]
    fn launch_identity_live_empty_or_error_never_revives_disk_success() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        let (_, config) = app.managed_agent("claude-acp").unwrap();
        write_json(
            &app.paths.agent_diagnostics_file(),
            &std::collections::BTreeMap::from([(
                "claude-acp",
                ProviderDiagnosticSnapshot {
                    config_fingerprint: Some(
                        config
                            .diagnostic_fingerprint(&"claude-acp".parse().unwrap())
                            .unwrap(),
                    ),
                    available: true,
                    error: None,
                    checked_at: "2026-06-24T00:00:00Z".into(),
                    capabilities: None,
                },
            )]),
        )
        .unwrap();
        assert!(app.provider_diagnostics()["claude-acp"].available);
        let empty = app.with_provider_diagnostics_source(Arc::new(|| Ok(Default::default())));
        let revived = !empty.provider_diagnostics().is_empty();
        let failed = empty.with_provider_diagnostics_source(Arc::new(|| anyhow::bail!("offline")));
        assert_eq!(
            (revived, !failed.provider_diagnostics().is_empty()),
            (false, false)
        );
    }

    #[test]
    fn launch_identity_save_and_delete_recheck_the_entire_edit_snapshot() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = test_app(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
        let (id, original) = app.managed_agent("claude-acp").unwrap();
        let mut renamed = original.clone();
        renamed.adapter.display_name = "Renamed".into();
        app.save_managed_agent(id.clone(), renamed.clone()).unwrap();
        let mut edited = original.clone();
        edited.icon = "custom".into();
        let edit = app.save_managed_agent(id.clone(), edited);
        let delete = app.remove_managed_agent(&id);
        assert!(edit.is_err() && delete.is_err());
        assert_eq!(
            app.load_settings().unwrap().agents.unwrap()[&id]
                .adapter
                .display_name,
            "Renamed"
        );
    }

    #[test]
    fn launch_identity_precommit_runs_only_for_a_valid_current_edit_and_can_abort() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = test_app(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
        let (id, original) = app.managed_agent("claude-acp").unwrap();
        let mut invalid = original.clone();
        invalid.executable_path = Some("not-an-absolute-path".into());
        let unexpected =
            || -> anyhow::Result<()> { panic!("invalid or conflicting edit revoked observations") };
        assert!(
            app.save_managed_agent_with_precommit(id.clone(), invalid, unexpected)
                .is_err()
        );

        let mut new = original.clone();
        new.adapter.display_name = "renamed".into();
        let before = app.load_settings().unwrap().storage_revision;
        let reject = || -> anyhow::Result<()> { anyhow::bail!("injected invalidation failure") };
        let save = app.save_managed_agent_with_precommit(id.clone(), new.clone(), reject);
        assert_eq!(
            save.unwrap_err().to_string(),
            "injected invalidation failure"
        );
        let delete = app.remove_managed_agent_with_precommit(&id, reject);
        assert_eq!(
            delete.unwrap_err().to_string(),
            "injected invalidation failure"
        );
        assert_eq!(app.load_settings().unwrap().storage_revision, before);

        let mut called = false;
        app.save_managed_agent_with_precommit(id.clone(), new.clone(), || {
            called = true;
            assert_eq!(app.load_settings()?.storage_revision, before);
            Ok(())
        })
        .unwrap();
        assert!(called);
        assert!(
            app.save_managed_agent_with_precommit(id.clone(), original.clone(), unexpected)
                .is_err()
        );
        assert!(
            app.remove_managed_agent_with_precommit(&id, unexpected)
                .is_err()
        );
        assert_eq!(app.load_settings().unwrap().agents.unwrap()[&id], new);
    }

    #[test]
    fn launch_identity_stale_observations_cannot_rewrite_or_execute_a_draft() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
        let app = test_app(root).with_provider_diagnostics_source(Arc::new(|| {
            Ok(BTreeMap::from([(
                "claude-acp".into(),
                ProviderDiagnosticSnapshot {
                    config_fingerprint: Some("replaced".into()),
                    available: true,
                    checked_at: "2026-10-08T00:00:00Z".into(),
                    error: None,
                    capabilities: Some(serde_json::json!({"configOptions": [
                        {"id":"model","category":"model","currentValue":"observed","options":[{"value":"observed"}]},
                        {"id":"effort","category":"thought_level","options":[{"value":"xhigh"}]}
                    ]})),
                },
            )]))
        }));
        let mut workflow = worker_workflow(Some("observed"), None);
        if let NodeDsl::Worker(worker) = &mut workflow.nodes[0] {
            worker.prompt_envelope = crate::dsl::PromptEnvelopeMode::RawAgent;
        }
        let mut bindings = WorkflowModelBindings::default();
        crate::workflow_model_binding::migrate_authoring_workflow(
            &mut workflow,
            &mut bindings,
            None,
        )
        .unwrap();
        let requested = BTreeMap::from([("reasoning_effort".to_string(), "xhigh".to_string())]);
        bindings.bindings[0].config_options = requested.clone();
        let saved = app
            .save_workflow_template_with_bindings("Draft".into(), workflow, bindings)
            .unwrap();
        let draft = saved
            .templates
            .iter()
            .find(|t| Some(&t.id) == saved.last_used_template_id.as_ref())
            .unwrap();
        assert_eq!(draft.model_bindings.bindings[0].config_options, requested);
        let mut built_in = saved
            .templates
            .iter()
            .find(|t| t.is_built_in)
            .unwrap()
            .clone();
        built_in.model_bindings.bindings.clear();
        for node in &built_in.workflow.nodes {
            if let NodeDsl::Worker(worker) = node {
                let mut binding = draft.model_bindings.bindings[0].clone();
                binding.execution_slot_id = worker.execution_slot_id.clone().unwrap();
                built_in.model_bindings.bindings.push(binding);
            }
        }
        let error = app
            .update_built_in_workflow_template_bindings(&built_in.id, built_in.model_bindings)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<WorkflowModelBindingError>(),
            Some(WorkflowModelBindingError::AgentUnavailable { .. })
        ));
    }

    #[test]
    fn launch_identity_unowned_model_rows_do_not_inherit_health_identity() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = test_app(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
        let (_, config) = app.managed_agent("claude-acp").unwrap();
        write_json(
            &app.paths.agent_diagnostics_file(),
            &BTreeMap::from([(
                "claude-acp",
                ProviderDiagnosticSnapshot {
                    config_fingerprint: Some(
                        config
                            .diagnostic_fingerprint(&"claude-acp".parse().unwrap())
                            .unwrap(),
                    ),
                    available: true,
                    checked_at: "2026-10-08T00:00:00Z".into(),
                    error: None,
                    capabilities: Some(serde_json::json!({})),
                },
            )]),
        )
        .unwrap();
        write_json(
            &app.paths.agent_model_catalogs_file(),
            &serde_json::json!({
                "claude-acp": { "sonnet": [{"id":"effort","category":"thought_level"}] }
            }),
        )
        .unwrap();
        let health = app.provider_diagnostics();
        let capabilities = health["claude-acp"].capabilities.as_ref().unwrap();
        assert!(capabilities.get("modelBoundCatalogs").is_none());
    }

    #[test]
    fn provider_diagnostics_reads_owned_persisted_agent_diagnostics() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        let fingerprint = app.resolve_agent_launch("claude-acp").unwrap().fingerprint;
        write_json(
            &app.paths.agent_diagnostics_file(),
            &std::collections::BTreeMap::from([(
                "claude-acp".to_string(),
                ProviderDiagnosticSnapshot {
                    config_fingerprint: Some(fingerprint.clone()),
                    available: true,
                    error: None,
                    checked_at: "2026-06-24T00:00:00Z".to_string(),
                    capabilities: Some(serde_json::json!({
                        "configOptions": [
                            {
                                "category": "model",
                                "options": [{ "value": "sonnet", "name": "Sonnet" }]
                            }
                        ]
                    })),
                },
            )]),
        )
        .unwrap();
        write_json(
            &app.paths.agent_model_catalogs_file(),
            &serde_json::json!({
                "claude-acp": {
                    "configFingerprint": fingerprint,
                    "catalogs": { "sonnet": [{ "id": "effort", "category": "thought_level" }] }
                }
            }),
        )
        .unwrap();

        let diagnostics = app.provider_diagnostics();

        let capabilities = diagnostics
            .get("claude-acp")
            .and_then(|diagnostic| diagnostic.capabilities.as_ref());
        let models = crate::provider::supported_models_from_capabilities(capabilities);
        assert_eq!(models[0].id, "sonnet");
        assert_eq!(
            capabilities.unwrap()["modelBoundCatalogs"]["sonnet"][0]["id"],
            serde_json::json!("effort")
        );
    }

    #[test]
    fn workflow_agent_validation_allows_stale_models_but_rejects_invalid_permission_modes() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app_with_provider_capabilities(
            repo_root,
            serde_json::json!({
                "configOptions": [
                    {
                        "id": "mode",
                        "category": "mode",
                        "options": [{ "value": "acceptEdits", "name": "Ask" }]
                    },
                    {
                        "id": "model",
                        "category": "model",
                        "options": [{ "value": "sonnet", "name": "Sonnet" }]
                    }
                ]
            }),
        );

        let accepted =
            validate_workflow(worker_workflow(Some("sonnet"), Some("acceptEdits"))).unwrap();
        let rejected_model =
            validate_workflow(worker_workflow(Some("opus"), Some("acceptEdits"))).unwrap();
        let rejected_mode =
            validate_workflow(worker_workflow(Some("sonnet"), Some("full_access"))).unwrap();

        assert!(app.validate_workflow_agents(&accepted).is_ok());
        assert!(app.validate_workflow_agents(&rejected_model).is_ok());
        assert!(app.validate_workflow_agents(&rejected_mode).is_err());
    }

    fn auto_permission_app(temp: &tempfile::TempDir) -> App {
        test_app_with_named_provider_capabilities(
            Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap(),
            "codex-acp",
            serde_json::json!({
                "configOptions": [{"id":"mode","category":"mode",
                    "options":[{"value":"read-only","name":"Read-only"}]}]
            }),
        )
    }

    // The draft predates capability discovery. Execution must use current facts.
    fn author_auto_without_capabilities(
        app: &App,
        auto: &crate::config::ConversationAutoConfig,
    ) -> String {
        let mut unknown = app.clone_for_background();
        unknown.config.provider_diagnostics.clear();
        let task = unknown
            .create_task_from_requirement(CreateTaskInput {
                title: Some("AUTO".into()),
                description: None,
                requirement_file_name: None,
                requirement_content: "verify permissions".into(),
                workflow: crate::execution_plan::compile_auto_workflow(Some(auto)),
                workflow_template_id: None,
                origin: None,
            })
            .unwrap();
        task.task.id
    }

    #[test]
    fn auto_preparation_checks_current_permission_modes_without_worker_bindings() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = auto_permission_app(&temp);
        for mode in ["obsolete-mode", "read-only"] {
            let auto = serde_json::from_value(serde_json::json!({
                "agentType": "codex-acp", "permissionMode": mode
            }))
            .unwrap();
            let task_id = author_auto_without_capabilities(&app, &auto);
            let result = app.prepare_auto_run_in_worktree_at(&task_id, auto, "a".repeat(40));
            if mode == "read-only" {
                result.unwrap();
            } else {
                let error = result.err().expect("AUTO accepted obsolete-mode");
                assert!(error.to_string().contains(mode), "{error:#}");
            }
        }
    }

    #[test]
    fn auto_preparation_checks_the_config_that_will_be_published() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = auto_permission_app(&temp);
        let mut config: crate::config::ConversationAutoConfig = serde_json::from_value(
            serde_json::json!({"agentType": "codex-acp", "permissionMode": "read-only"}),
        )
        .unwrap();
        let task_id = author_auto_without_capabilities(&app, &config);
        config.permission_mode = Some("obsolete-mode".into());
        write_json(&app.paths.task_auto_config_file(&task_id), &config).unwrap();
        let actual = app.conversation_auto_config_for_task(&task_id).unwrap();
        let error = app
            .prepare_auto_run_in_worktree_at(&task_id, actual, "a".repeat(40))
            .err()
            .expect("published unchecked AUTO settings");
        assert!(error.to_string().contains("obsolete-mode"), "{error:#}");
    }

    pub(super) fn init_auto_repo(root: &std::path::Path) {
        // An AUTO run in the main checkout requires a real Git HEAD.
        for args in [
            &["init", "--quiet"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            assert!(
                crate::process::background_command("git")
                    .current_dir(root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    #[test]
    fn batch3_project_default_fences_auto_rerun_but_not_explicit_input() {
        let guard = env_guard();
        let temp = tempdir().unwrap();
        init_auto_repo(temp.path());
        let app = auto_permission_app(&temp);
        let auto: crate::config::ConversationAutoConfig =
            serde_json::from_value(serde_json::json!({
                "agentType": "codex-acp", "permissionMode": "read-only"
            }))
            .unwrap();
        let task_id = author_auto_without_capabilities(&app, &auto);
        let id = app.paths.project_id.clone();
        app.with_state(|state| {
            state.conversation_run_modes.insert(
                id.clone(),
                crate::config::ConversationRunModeEntry {
                    mode: crate::config::ConversationRunMode::Auto,
                    workflow_template_id: None,
                    optional_entry_preferences: Default::default(),
                    direct_config: None,
                    direct_preferences: Default::default(),
                    auto_config: Some(auto.clone()),
                    authoring_revision: 1,
                },
            );
            (true, ())
        })
        .unwrap();
        let edit = app.clone_for_background();
        let app = app.with_agent_selection(Arc::new(move |_, launch, _| {
            assert!(launch.is_ok());
            edit.with_state(|state| {
                let entry = state.conversation_run_modes.get_mut(&id).unwrap();
                entry.auto_config.as_mut().unwrap().global_goal = Some("updated".into());
                entry.authoring_revision += 1;
                (true, ())
            })
            .unwrap();
        }));
        assert!(!app.paths.task_auto_config_file(&task_id).exists());
        let resolved = app.paths.task_workflow_resolved_file(&task_id);
        let before = std::fs::read(&resolved).ok();
        // A conflict found by preflight must win even when allocating the first
        // Run would fail. No candidate or public Current may precede this check.
        let runs = app.paths.runs_dir(&task_id);
        if runs.exists() {
            std::fs::remove_dir(&runs).unwrap();
        }
        std::fs::write(&runs, b"block reservation").unwrap();
        let result = app.prepare_auto_rerun(&task_id, false);
        std::fs::remove_file(&runs).unwrap();
        let revision = app.load_state().unwrap().conversation_run_modes[&app.paths.project_id]
            .authoring_revision;
        let unchanged = before == std::fs::read(&resolved).ok();
        let published = app.paths.run_dir(&task_id, "run-001").exists();
        let rejection = result.err().map(|e| e.to_string());
        let explicit = app.prepare_auto_run(&task_id, auto).unwrap();
        let current = app
            .current_run_workflow(&task_id, &explicit.run().id)
            .unwrap();
        drop(guard);
        assert_eq!(revision, 2);
        assert_eq!(
            rejection.as_deref(),
            Some(crate::execution_plan::error::AUTHORING_CONFLICT)
        );
        assert!(unchanged && !published);
        assert!(!serde_json::to_string(&current).unwrap().contains("updated"));
    }

    #[test]
    fn auto_preparation_checks_rerun_plan_and_snapshot_match_the_task() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        init_auto_repo(temp.path());
        let app = auto_permission_app(&temp);
        let mut auto: crate::config::ConversationAutoConfig =
            serde_json::from_value(serde_json::json!({
                "agentType": "codex-acp", "permissionMode": "obsolete-mode"
            }))
            .unwrap();
        let task_id = author_auto_without_capabilities(&app, &auto);
        auto.permission_mode = Some("read-only".to_owned());
        write_json(&app.paths.task_auto_config_file(&task_id), &auto).unwrap();
        let prepared = app.prepare_auto_rerun(&task_id, false).unwrap();
        let run_id = &prepared.run().id;
        let published = app.current_run_workflow(&task_id, run_id).unwrap();
        let snapshot: WorkflowDsl =
            read_json(&app.paths.workflow_snapshot_file(&task_id, run_id)).unwrap();
        let expected =
            serde_json::to_value(crate::execution_plan::compile_auto_workflow(Some(&auto)))
                .unwrap();
        assert_eq!(serde_json::to_value(snapshot).unwrap(), expected);
        assert_eq!(serde_json::to_value(published).unwrap(), expected);
        let run_dir = app.paths.run_dir(&task_id, run_id);
        drop(prepared);
        assert!(!run_dir.exists());
    }

    #[test]
    fn auto_preparation_checks_revision_across_agent_resolution() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = auto_permission_app(&temp);
        let auto = serde_json::from_value(serde_json::json!({
            "agentType": "codex-acp", "permissionMode": "read-only"
        }))
        .unwrap();
        let task_id = author_auto_without_capabilities(&app, &auto);
        let paths = app.paths.clone();
        let task = task_id.clone();
        let app = app.with_agent_selection(Arc::new(move |_, launch, _| {
            assert!(launch.is_ok());
            crate::execution_plan::bump_authoring_revision(&paths, &task).unwrap();
        }));
        let error = app
            .prepare_auto_run_in_worktree_at(&task_id, auto, "a".repeat(40))
            .err()
            .expect("published against a newer authoring revision");
        assert_eq!(
            error.to_string(),
            crate::execution_plan::error::AUTHORING_CONFLICT
        );
        assert!(!app.paths.run_file(&task_id, "run-001").exists());
    }

    #[test]
    fn auto_preparation_checks_launch_generation_without_worker_bindings() {
        let _guard = env_guard();
        for has_diagnostic in [true, false] {
            assert_auto_rejects_replaced_launch(has_diagnostic);
        }
    }

    fn assert_auto_rejects_replaced_launch(has_diagnostic: bool) {
        let temp = tempdir().unwrap();
        let mut app = auto_permission_app(&temp);
        if !has_diagnostic {
            app.config.provider_diagnostics.clear();
        }
        let auto = serde_json::from_value(serde_json::json!({
            "agentType": "codex-acp", "permissionMode": "read-only"
        }))
        .unwrap();
        let task_id = author_auto_without_capabilities(&app, &auto);
        let id = "codex-acp".parse().unwrap();
        let fingerprint = app.resolve_agent_launch("codex-acp").unwrap().fingerprint;
        crate::config::activate_agent_launch(&id, Some(&fingerprint));
        let app = app.with_agent_selection(Arc::new(move |selected, launch, _| {
            assert!(launch.is_ok());
            crate::config::activate_agent_launch(&selected, Some("replaced"));
        }));
        let result = app.prepare_auto_run_in_worktree_at(&task_id, auto, "a".repeat(40));
        crate::config::activate_agent_launch(&id, None);
        let error = result.err().unwrap_or_else(|| {
            panic!("stale generation published a run (has_diagnostic={has_diagnostic})")
        });
        assert_eq!(
            error.to_string(),
            crate::execution_plan::error::AGENT_IDENTITY_CHANGED
        );
        assert!(!app.paths.run_file(&task_id, "run-001").exists());
    }

    #[test]
    fn auto_preparation_checks_task_config_corruption_and_removal() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = auto_permission_app(&temp);
        let auto = serde_json::from_value(serde_json::json!({
            "agentType": "codex-acp", "permissionMode": "read-only"
        }))
        .unwrap();
        let task_id = author_auto_without_capabilities(&app, &auto);
        let path = app.paths.task_auto_config_file(&task_id);
        std::fs::write(&path, b"{").unwrap();
        let error = app.conversation_auto_config_for_task(&task_id).unwrap_err();
        assert_eq!(
            error.to_string(),
            crate::execution_plan::error::VALIDATION_FAILED
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
        write_json(&path, &auto).unwrap();
        let app = app.with_agent_selection(Arc::new(move |_, _, _| {
            std::fs::remove_file(&path).unwrap();
        }));
        let error = app
            .prepare_auto_run_in_worktree_at(&task_id, auto, "a".repeat(40))
            .err()
            .expect("published with a deleted task config");
        assert_eq!(
            error.to_string(),
            crate::execution_plan::error::AUTHORING_CONFLICT
        );
    }

    #[test]
    fn auto_preparation_checks_dynamic_candidates_but_selects_only_bootstrap() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let mut app = auto_permission_app(&temp);
        let mut bootstrap = catalog_agent_default_config("claude-acp").unwrap();
        bootstrap.executable_path = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        app.config
            .agents
            .insert("claude-acp".parse().unwrap(), bootstrap);
        let auto = serde_json::from_value(serde_json::json!({
            "agentStrategy": "dynamic", "agentType": "claude-acp", "routingPrompt": "route",
            "availableAgents": [
                {"provider": "claude-acp"},
                {"provider": "codex-acp", "permissionMode": "obsolete-candidate-mode"}
            ]
        }))
        .unwrap();
        let task_id = author_auto_without_capabilities(&app, &auto);
        let (tx, rx) = mpsc::channel();
        let app = app.with_agent_selection(Arc::new(move |id, _, _| tx.send(id).unwrap()));
        let result = app.prepare_auto_run_in_worktree_at(&task_id, auto, "a".repeat(40));
        let error = result.err().expect("invalid candidate accepted");
        assert!(
            error.to_string().contains("obsolete-candidate-mode"),
            "{error:#}"
        );
        assert_eq!(rx.try_recv().unwrap().as_str(), "claude-acp");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn ai_dynamic_accepts_native_permission_modes_per_agent() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app_with_named_provider_capabilities(
            repo_root,
            "codex-acp",
            serde_json::json!({
                "configOptions": [
                    {
                        "id": "mode",
                        "category": "mode",
                        "options": [
                            { "value": "read-only", "name": "Read-only" },
                            { "value": "agent", "name": "Agent" },
                            { "value": "agent-full-access", "name": "Agent (full access)" }
                        ]
                    }
                ]
            }),
        );
        let node = NodeDsl::AiDynamic(crate::dsl::AiDynamicNode {
            id: "route".to_string(),
            agent_strategy: AiDynamicAgentStrategy::Dynamic {
                bootstrap_provider: "codex-acp".to_string(),
                bootstrap_model: None,
                permission_mode: Some("agent-full-access".to_string()),
                auto_accept: false,
                bootstrap_config_options: Default::default(),
                bootstrap_model_bound_overrides: Default::default(),
                acceptance_model: None,
                acceptance_config_options: Default::default(),
                acceptance_model_bound_overrides: Default::default(),
                routing_prompt: String::new(),
                available_agents: vec![crate::dsl::DynamicAgentRef {
                    provider: "codex-acp".to_string(),
                    model: None,
                    permission_mode: Some("agent-full-access".to_string()),
                    auto_accept: false,
                    config_options: Default::default(),
                    model_bound_overrides: Default::default(),
                }],
            },
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
            allowed_profiles: Vec::new(),
            global_goal: None,
            control: crate::dsl::DynamicControlDsl::default(),
            allowed_workflows: Vec::new(),
        });

        assert!(app.validate_workflow_node_agent_options(&node).is_ok());
    }

    #[test]
    fn ai_dynamic_stale_models_are_preserved_for_explicit_validation() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let _app = test_app_with_provider_capabilities(
            repo_root,
            serde_json::json!({
                "configOptions": [
                    {
                        "id": "model",
                        "category": "model",
                        "options": [{ "value": "sonnet", "name": "Sonnet" }]
                    }
                ]
            }),
        );
        let workflow = WorkflowDsl {
            version: "0.1".to_string(),
            id: "workflow-dynamic".to_string(),
            entry: "route".to_string(),
            nodes: vec![NodeDsl::AiDynamic(crate::dsl::AiDynamicNode {
                id: "route".to_string(),
                agent_strategy: AiDynamicAgentStrategy::Dynamic {
                    bootstrap_provider: "claude-acp".to_string(),
                    bootstrap_model: Some("sonnet".to_string()),
                    permission_mode: None,
                    auto_accept: false,
                    bootstrap_config_options: Default::default(),
                    bootstrap_model_bound_overrides: Default::default(),
                    acceptance_model: Some("sonnet".to_string()),
                    acceptance_config_options: Default::default(),
                    acceptance_model_bound_overrides: Default::default(),
                    routing_prompt: String::new(),
                    available_agents: vec![crate::dsl::DynamicAgentRef {
                        provider: "claude-acp".to_string(),
                        model: Some("future-model".to_string()),
                        permission_mode: None,
                        auto_accept: false,
                        config_options: Default::default(),
                        model_bound_overrides: Default::default(),
                    }],
                },
                config_options: Default::default(),
                model_bound_overrides: Default::default(),
                allowed_profiles: Vec::new(),
                global_goal: None,
                control: crate::dsl::DynamicControlDsl::default(),
                allowed_workflows: Vec::new(),
            })],
            edges: vec![crate::dsl::EdgeDsl {
                from: "route".to_string(),
                to: crate::dsl::END_NODE.to_string(),
                on: crate::dsl::EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            }],
            control: WorkflowControl::default(),
        };
        let NodeDsl::AiDynamic(dynamic) = &workflow.nodes[0] else {
            unreachable!();
        };
        let AiDynamicAgentStrategy::Dynamic {
            available_agents, ..
        } = &dynamic.agent_strategy
        else {
            unreachable!();
        };
        assert_eq!(available_agents[0].model.as_deref(), Some("future-model"));
        assert!(validate_workflow(workflow).is_ok());
    }

    #[test]
    fn workflow_template_and_task_authoring_preserve_stale_model_ids() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app_with_named_provider_capabilities(
            repo_root,
            "codex-acp",
            serde_json::json!({
                "configOptions": [{
                    "id": "model",
                    "category": "model",
                    "options": [{ "value": "gpt-5.6-sol", "name": "GPT-5.6-Sol" }]
                }]
            }),
        );
        let stale_workflow = WorkflowDsl {
            version: "0.1".to_string(),
            id: "workflow-stale-models".to_string(),
            entry: "route".to_string(),
            nodes: vec![
                NodeDsl::AiDynamic(crate::dsl::AiDynamicNode {
                    id: "route".to_string(),
                    agent_strategy: AiDynamicAgentStrategy::Dynamic {
                        bootstrap_provider: "codex-acp".to_string(),
                        bootstrap_model: Some("gpt-5.6-sol".to_string()),
                        permission_mode: None,
                        auto_accept: false,
                        bootstrap_config_options: Default::default(),
                        bootstrap_model_bound_overrides: Default::default(),
                        acceptance_model: Some("gpt-5.6-sol".to_string()),
                        acceptance_config_options: Default::default(),
                        acceptance_model_bound_overrides: Default::default(),
                        routing_prompt: String::new(),
                        available_agents: vec![crate::dsl::DynamicAgentRef {
                            provider: "codex-acp".to_string(),
                            model: Some("gpt-5.4".to_string()),
                            permission_mode: None,
                            auto_accept: false,
                            config_options: Default::default(),
                            model_bound_overrides: Default::default(),
                        }],
                    },
                    config_options: Default::default(),
                    model_bound_overrides: Default::default(),
                    allowed_profiles: Vec::new(),
                    global_goal: None,
                    control: crate::dsl::DynamicControlDsl::default(),
                    allowed_workflows: Vec::new(),
                }),
                NodeDsl::AiDynamic(crate::dsl::AiDynamicNode {
                    id: "fixed".to_string(),
                    agent_strategy: AiDynamicAgentStrategy::Fixed {
                        provider: "codex-acp".to_string(),
                        model: Some("gpt-5.4".to_string()),
                        permission_mode: None,
                        auto_accept: false,
                    },
                    config_options: Default::default(),
                    model_bound_overrides: Default::default(),
                    allowed_profiles: Vec::new(),
                    global_goal: None,
                    control: crate::dsl::DynamicControlDsl::default(),
                    allowed_workflows: Vec::new(),
                }),
            ],
            edges: vec![
                crate::dsl::EdgeDsl {
                    from: "route".to_string(),
                    to: "fixed".to_string(),
                    on: crate::dsl::EdgeOutcome::Success,
                    session: None,
                    new_round_entry: None,
                },
                crate::dsl::EdgeDsl {
                    from: "fixed".to_string(),
                    to: crate::dsl::END_NODE.to_string(),
                    on: crate::dsl::EdgeOutcome::Success,
                    session: None,
                    new_round_entry: None,
                },
            ],
            control: WorkflowControl::default(),
        };
        let store = WorkflowTemplateStore {
            storage_revision: Default::default(),
            version: VERSION.to_string(),
            last_used_template_id: Some("custom".to_string()),
            last_created_workflow: Some(stale_workflow.clone()),
            templates: vec![WorkflowTemplate {
                id: "custom".to_string(),
                name: "Custom".to_string(),
                is_built_in: false,
                source: None,
                optional_entry_stage: None,
                workflow: stale_workflow.clone(),
                model_bindings: WorkflowModelBindings::default(),
                created_at: "2026-07-28T00:00:00Z".to_string(),
                updated_at: "2026-07-28T00:00:00Z".to_string(),
            }],
        };
        write_json(&app.paths.workflow_templates_file(), &store).unwrap();

        let loaded = app.workflow_templates().unwrap();
        let persisted: WorkflowTemplateStore =
            read_json(&app.paths.workflow_templates_file()).unwrap();
        for store in [&loaded, &persisted] {
            let workflow = &store
                .templates
                .iter()
                .find(|template| template.id == "custom")
                .unwrap()
                .workflow;
            let NodeDsl::AiDynamic(route) = &workflow.nodes[0] else {
                unreachable!();
            };
            let AiDynamicAgentStrategy::Dynamic {
                available_agents, ..
            } = &route.agent_strategy
            else {
                unreachable!();
            };
            assert_eq!(available_agents[0].model.as_deref(), Some("gpt-5.4"));
            let NodeDsl::AiDynamic(fixed) = &workflow.nodes[1] else {
                unreachable!();
            };
            let AiDynamicAgentStrategy::Fixed { model, .. } = &fixed.agent_strategy else {
                unreachable!();
            };
            assert_eq!(model.as_deref(), Some("gpt-5.4"));
        }

        let task = app
            .create_task_from_requirement(CreateTaskInput {
                title: Some("Stale model authoring".to_string()),
                description: None,
                requirement_file_name: None,
                requirement_content: "verify authoring normalization".to_string(),
                workflow: stale_workflow,
                workflow_template_id: None,
                origin: None,
            })
            .unwrap();
        let persisted_authoring: TaskAuthoringWorkflow =
            read_json(&app.paths.workflow_file(&task.task.id)).unwrap();
        let NodeDsl::AiDynamic(route) = &persisted_authoring.workflow.nodes[0] else {
            unreachable!();
        };
        let AiDynamicAgentStrategy::Dynamic {
            available_agents, ..
        } = &route.agent_strategy
        else {
            unreachable!();
        };
        assert_eq!(available_agents[0].model.as_deref(), Some("gpt-5.4"));
        let NodeDsl::AiDynamic(fixed) = &persisted_authoring.workflow.nodes[1] else {
            unreachable!();
        };
        let AiDynamicAgentStrategy::Fixed { model, .. } = &fixed.agent_strategy else {
            unreachable!();
        };
        assert_eq!(model.as_deref(), Some("gpt-5.4"));
    }

    #[test]
    fn workflow_template_seed_returns_the_written_revision_for_immediate_save() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());

        let mut store = app.workflow_templates().unwrap();
        assert_eq!(
            store.storage_revision,
            crate::storage::configuration::revision(&app.paths.workflow_templates_file()).unwrap(),
            "the seeded store must carry the revision written to disk"
        );

        store.last_used_template_id =
            Some(super::DEFAULT_LIGHTWEIGHT_WORKFLOW_TEMPLATE_ID.to_string());
        app.save_workflow_template_store(&mut store).unwrap();
        assert_eq!(
            store.storage_revision,
            crate::storage::configuration::revision(&app.paths.workflow_templates_file()).unwrap(),
            "every workflow template write must return the committed revision"
        );
    }

    fn installation_exchange(
        id: &str,
        name: &str,
        role_id: &str,
        roles: serde_json::Value,
    ) -> super::MulticaWorkflowExchange {
        use super::*;
        let workflow = WorkflowDsl {
            version: "0.1".to_string(),
            id: "workflow-foreign-inner".to_string(),
            entry: "dev".to_string(),
            control: Default::default(),
            nodes: vec![NodeDsl::Worker(WorkerNode {
                dependencies: Vec::new(),
                id: "dev".to_string(),
                execution_slot_id: Some("slot-dev".to_string()),
                provider: Some("claude-acp".to_string()),
                model: None,
                profile: Some(role_id.to_owned()),
                goal: Some("实现需求".to_string()),
                output: None,
                success_condition: None,
                permission_mode: None,
                auto_accept: false,
                config_options: Default::default(),
                manual_check: None,
                prompt_envelope: Default::default(),
            })],
            edges: vec![EdgeDsl {
                from: "dev".to_string(),
                to: crate::dsl::END_NODE.to_string(),
                on: crate::dsl::EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            }],
        };
        serde_json::from_value(
            serde_json::json!({"id":id,"name":name,"workflow":workflow,"roles":roles}),
        )
        .unwrap()
    }

    fn installation_role(id: &str) -> serde_json::Value {
        serde_json::json!({"name":id,"description":"summary","content":format!("---
id: {id}
name: {id}
title: Shared Role
---
body")})
    }

    #[test]
    fn multica_workflow_install_skip_builtin_copy_and_id_preservation() {
        use super::*;
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());

        let exchange_for = |id: &str, name: &str| {
            installation_exchange(id, name, "pf-builtin-dev", serde_json::json!([]))
        };

        // 新装：保留 payload id 作本地模板 id；inner workflow.id 重新生成（外来 inner id 不进本地）；
        // envelope worker 携带的 provider 经 save 侧统一迁移进本地 binding（node 侧剥空）。
        let (created, created_outcome) = app
            .install_workflow_template_from_multica(&exchange_for("shared-pipeline", "共享流水线"))
            .unwrap();
        assert_eq!(created.id, "shared-pipeline");
        assert_eq!(created.name, "共享流水线");
        assert!(!created.is_built_in);
        assert_ne!(created.workflow.id, "workflow-foreign-inner");
        assert_eq!(created.model_bindings.bindings.len(), 1);
        assert_eq!(created.model_bindings.bindings[0].agent_id, "claude-acp");
        // #6 安装回报：全新落库形态必须可区分。
        assert_eq!(created_outcome, MulticaInstallOutcome::Created);
        // 后台被动安装不动用户默认选中。
        let store = app.workflow_templates().unwrap();
        assert_eq!(store.last_used_template_id.as_deref(), Some("default"));

        // 重装同 key：跳过不覆盖，返回既有条目（updated_at 不变佐证未覆盖）。
        let before = store
            .templates
            .iter()
            .find(|template| template.id == "shared-pipeline")
            .unwrap()
            .updated_at
            .clone();
        let (skipped, skipped_outcome) = app
            .install_workflow_template_from_multica(&exchange_for(
                "shared-pipeline",
                "改名也不覆盖",
            ))
            .unwrap();
        assert_eq!(skipped.id, "shared-pipeline");
        assert_eq!(skipped.name, "共享流水线");
        assert_eq!(skipped.updated_at, before);
        // #6：同 key 既有用户模板 → 复用（非新装），服务端据此区分「已装过」。
        assert_eq!(skipped_outcome, MulticaInstallOutcome::ReusedExisting);

        let conflict = app.install_workflow_template_from_multica(&exchange_for(
            "another-pipeline",
            "共享流水线",
        ));
        assert!(matches!(
            conflict
                .unwrap_err()
                .downcast_ref::<WorkflowTemplateCommandError>(),
            Some(WorkflowTemplateCommandError::DuplicateName { .. })
        ));
        assert_eq!(
            app.workflow_templates()
                .unwrap()
                .templates
                .iter()
                .filter(|t| t.name == "共享流水线")
                .count(),
            1
        );

        // builtin id 推送：内置只读，物化不同名的用户副本。
        let (builtin_copy, copy_outcome) = app
            .install_workflow_template_from_multica(&exchange_for("default", "共享完整工作流副本"))
            .unwrap();
        assert_ne!(builtin_copy.id, "default");
        assert!(!builtin_copy.is_built_in);
        assert_eq!(builtin_copy.name, "共享完整工作流副本");
        // 副本是本次新落库的用户模板（Created），不是复用。
        assert_eq!(copy_outcome, MulticaInstallOutcome::Created);
        // 内置本体未被覆盖（仍是 builtin 且名字未变）。
        let store = app.workflow_templates().unwrap();
        let builtin = store
            .templates
            .iter()
            .find(|template| template.id == "default")
            .unwrap();
        assert!(builtin.is_built_in);
    }

    #[test]
    fn multica_workflow_install_missing_dependency_reports_node_and_role() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let exchange = installation_exchange(
            "needs-roles",
            "Needs Roles",
            "pf-not-installed",
            serde_json::json!([]),
        );
        let error = app
            .install_workflow_template_from_multica(&exchange)
            .expect_err("missing role must block installation")
            .to_string();
        assert!(
            error.contains("dev") && error.contains("pf-not-installed"),
            "{error}"
        );
        assert!(
            !app.workflow_templates()
                .unwrap()
                .templates
                .iter()
                .any(|t| t.id == exchange.id)
        );
    }

    #[test]
    fn multica_workflow_install_creates_roles_by_source_id() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let exchange = installation_exchange(
            "needs-roles",
            "Needs Roles",
            "pf-custom",
            serde_json::json!([installation_role("pf-custom")]),
        );
        let (template, _) = app
            .install_workflow_template_from_multica(&exchange)
            .unwrap();
        assert_eq!(
            app.profile_show("pf-custom")
                .expect("installed role must resolve by source id")
                .content,
            "body"
        );
        assert_eq!(template.id, exchange.id);
    }

    #[test]
    fn multica_workflow_install_rechecks_the_kept_template_on_replay() {
        use super::*;
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let local = app
            .create_profile(ProfileInput {
                name: "Shared Role".into(),
                summary: "local".into(),
                content: "edited".into(),
                dynamic_template: false,
            })
            .unwrap();
        let original = installation_exchange(
            "kept",
            "Local",
            &local.id,
            serde_json::json!([installation_role(&local.id)]),
        );
        let (kept, _) = app
            .install_workflow_template_from_multica(&original)
            .unwrap();
        assert_eq!(app.profile_show(&local.id).unwrap().content, "edited");
        std::fs::remove_file(&local.path).unwrap();
        let changed = installation_exchange(
            "kept",
            "Remote",
            "pf-remote",
            serde_json::json!([installation_role("pf-remote")]),
        );
        let err = app
            .install_workflow_template_from_multica(&changed)
            .expect_err("local dependency is missing");
        assert!(err.to_string().contains(&local.id));
        assert!(app.profile_show("pf-remote").is_err());
        let (restored, outcome) = app
            .install_workflow_template_from_multica(&original)
            .unwrap();
        assert_eq!(outcome, MulticaInstallOutcome::ReusedExisting);
        assert_eq!(restored.updated_at, kept.updated_at);
        assert_eq!(app.profile_show(&local.id).unwrap().content, "body");
    }

    fn dynamic_installation_exchange() -> super::MulticaWorkflowExchange {
        let mut bundle = installation_exchange(
            "two-roles",
            "Two Roles",
            "pf-author",
            serde_json::json!([
                installation_role("pf-author"),
                installation_role("pf-review")
            ]),
        );
        bundle.workflow.nodes.push(serde_json::from_value(serde_json::json!({"type":"ai-dynamic","id":"route","provider":"claude-acp","allowedProfiles":["pf-author","pf-review"]})).unwrap());
        let mut last = bundle.workflow.edges[0].clone();
        bundle.workflow.edges[0].to = "route".into();
        last.from = "route".into();
        bundle.workflow.edges.push(last);
        bundle
    }

    thread_local! {
        pub(super) static DURING_PROFILE_HISTORY_SCAN: std::cell::Cell<Option<fn(&App, &str)>> =
            const { std::cell::Cell::new(None) };
    }

    fn assert_template_blocks_profile_delete(app: &App, id: &str) {
        let Err(err) = app.delete_profile(id, false) else {
            panic!("referenced role {id} was deleted");
        };
        assert!(
            matches!(
                err.downcast_ref::<super::ProfileCommandError>(),
                Some(super::ProfileCommandError::DeleteConfirmationRequired {
                    template_count: 1,
                    task_count: 0,
                    run_count: 0
                })
            ),
            "{err}"
        );
        assert!(app.profile_show(id).is_ok());
    }

    #[test]
    fn delete_profile_guards_dynamic_only_reference() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
        app.install_workflow_template_from_multica(&dynamic_installation_exchange())
            .unwrap();
        assert_template_blocks_profile_delete(&app, "pf-review");
        app.delete_profile("pf-review", true).unwrap();
    }

    #[test]
    fn delete_profile_guards_template_installed_during_history_scan() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap());
        let role = app
            .create_profile(super::ProfileInput {
                name: "Concurrent role".into(),
                summary: "Installed while checking history".into(),
                content: "role body".into(),
                dynamic_template: false,
            })
            .unwrap();
        DURING_PROFILE_HISTORY_SCAN.set(Some(|app, id| {
            let installer = app.clone_for_background();
            let bundle = installation_exchange("late", "Late template", id, serde_json::json!([]));
            let (done, installed) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                let result = installer.install_workflow_template_from_multica(&bundle);
                let _ = done.send(result);
            });
            installed
                .recv_timeout(Duration::from_secs(10))
                .expect("history scan must not hold the configuration lock")
                .unwrap();
            thread.join().unwrap();
        }));
        assert_template_blocks_profile_delete(&app, &role.id);
    }

    #[test]
    fn multica_workflow_install_dynamic_only_dependency_is_required_before_any_write() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let mut bundle = dynamic_installation_exchange();
        bundle.roles.pop();
        let err = app
            .install_workflow_template_from_multica(&bundle)
            .unwrap_err()
            .to_string();
        assert!(err.contains("route") && err.contains("pf-review"), "{err}");
        assert!(app.profile_show("pf-author").is_err());
    }

    #[test]
    fn multica_role_inventory_projects_only_header_fields() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let path = app.paths.user_context_profiles_dir().join("custom.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut data = b"---\nid: pf-test\nname: Example\nsummary: Description\nupdatedAt: '2026-10-31 00:00:00'\n---\n".to_vec();
        data.extend_from_slice(&[0xff; 1024]); // Body need not even decode to inventory the header.
        std::fs::write(&path, data).unwrap();
        let list = app.profile_inventory().unwrap();
        let role = list.iter().find(|role| role.id == "pf-test").unwrap();
        assert_eq!(
            (&*role.name, &*role.summary, &*role.updated_at),
            ("Example", "Description", "2026-10-31 00:00:00")
        );
        assert!(!role.is_built_in);
        assert!(list.iter().any(|r| r.is_built_in));
    }

    #[test]
    fn multica_role_identity_inventory_never_creates_against_an_unknown_local_identity() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let dir = app.paths.user_context_profiles_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("local.md"),
            format!(
                "---\n# {}\nid: pf-author\n---\nbody",
                "x".repeat(1024 * 1024)
            ),
        )
        .unwrap();
        let error = app
            .install_workflow_bundle_from_multica(&dynamic_installation_exchange())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("local-role-identity-undetermined"),
            "{error}"
        );
        assert!(!dir.join("shared-pf-author.md").exists());
        assert!(!dir.join("shared-pf-review.md").exists());
    }

    #[test]
    fn multica_role_identity_inventory_reuses_large_local_body_without_wire_limits() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let path = app.paths.user_context_profiles_dir().join("edited.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "---\nid: pf-author\nname: Edited\n---\nbody").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(9 * 1024 * 1024)
            .unwrap();
        let result = app
            .install_workflow_bundle_from_multica(&dynamic_installation_exchange())
            .unwrap();
        assert_eq!(result.roles_created, 1);
        assert_eq!(std::fs::metadata(path).unwrap().len(), 9 * 1024 * 1024);
    }

    #[test]
    fn multica_role_identity_inventory_recovers_long_header_under_unrelated_filename() {
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = App::new(root.clone());
        let bundle = dynamic_installation_exchange();
        crate::storage::configuration::interrupt_next_bundle_after_roles(1);
        assert!(
            app.install_workflow_bundle_from_multica(&bundle)
                .unwrap_err()
                .to_string()
                .contains("injected")
        );
        let dir = app.paths.user_context_profiles_dir();
        let original = dir.join("shared-pf-author.md");
        let moved = dir.join("edited.md");
        std::fs::rename(&original, &moved).unwrap();
        let text = format!(
            "---\n# {}\nid: pf-author\nname: Edited\n---\nlocal edit",
            "a".repeat(20 * 1024)
        );
        std::fs::write(&moved, &text).unwrap();
        App::new(root)
            .install_workflow_bundle_from_multica(&bundle)
            .unwrap();
        assert!(
            !original.exists(),
            "recovery duplicated a moved role whose id occurs after 16 KiB"
        );
        assert_eq!(std::fs::read_to_string(moved).unwrap(), text);
    }

    #[test]
    fn multica_role_reads_use_committed_membership_before_loading_bodies() {
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = App::new(root.clone());
        let seed = installation_exchange(
            "seed",
            "Seed",
            "pf-seed",
            serde_json::json!([installation_role("pf-seed")]),
        );
        app.install_workflow_bundle_from_multica(&seed).unwrap();
        super::profiles::BEFORE_BODY_READ.set(Some(Box::new(move || {
            App::new(root)
                .install_workflow_bundle_from_multica(&dynamic_installation_exchange())
                .unwrap();
        })));
        let first = app.profiles().unwrap();
        assert_eq!(first.profiles.iter().filter(|r| !r.is_built_in).count(), 1);
        assert_eq!(
            app.profiles()
                .unwrap()
                .profiles
                .iter()
                .filter(|r| !r.is_built_in)
                .count(),
            3
        );
    }

    #[test]
    fn multica_role_reads_release_configuration_lock_before_body_io() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        app.install_workflow_bundle_from_multica(&dynamic_installation_exchange())
            .unwrap();
        for detail in [false, true] {
            let path = app.paths.user_gold_band_dir().join(".configuration.lock");
            super::profiles::BEFORE_BODY_READ.set(Some(Box::new(move || {
                let lock = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .unwrap();
                fs2::FileExt::try_lock_exclusive(&lock)
                    .expect("role body I/O holds the configuration write lock");
            })));
            if detail {
                app.profile_show("pf-author").unwrap();
            } else {
                app.profiles().unwrap();
            }
            assert!(
                super::profiles::BEFORE_BODY_READ.take().is_none(),
                "no body read observed"
            );
        }
    }

    #[test]
    fn multica_workflow_install_recovers_interrupted_roles_before_exposing_template() {
        for stage in [1, 2] {
            let temp = tempdir().unwrap();
            let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
            let app = App::new(root.clone());
            let bundle = dynamic_installation_exchange();
            crate::storage::configuration::interrupt_next_bundle_after_roles(stage);
            let err = app
                .install_workflow_bundle_from_multica(&bundle)
                .unwrap_err();
            assert!(err.to_string().contains("injected"), "{err}");
            let raw = std::fs::read_to_string(app.paths.workflow_templates_file()).unwrap();
            assert!(!raw.contains("two-roles"));
            let reopened = App::new(root);
            let roles = reopened.profiles().unwrap().profiles;
            assert_eq!(roles.iter().filter(|p| !p.is_built_in).count(), 2);
            let recovered = reopened
                .install_workflow_bundle_from_multica(&bundle)
                .unwrap();
            assert_eq!(
                recovered.outcome,
                super::MulticaInstallOutcome::ReusedExisting
            );
            assert_eq!(recovered.roles_created, 0);
            assert_eq!(recovered.template.id, "two-roles");
        }
    }

    #[test]
    fn multica_workflow_install_recovery_reuses_renamed_edited_role_by_id() {
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = App::new(root.clone());
        let bundle = dynamic_installation_exchange();
        crate::storage::configuration::interrupt_next_bundle_after_roles(1);
        assert!(
            app.install_workflow_bundle_from_multica(&bundle)
                .unwrap_err()
                .to_string()
                .contains("injected")
        );
        let dir = app.paths.user_context_profiles_dir();
        let original = dir.join("shared-pf-author.md");
        let moved = dir.join("local-name.md");
        std::fs::rename(&original, &moved).unwrap();
        let edited = std::fs::read_to_string(&moved)
            .unwrap()
            .replace("\nbody", "\nlocal-edit");
        std::fs::write(&moved, &edited).unwrap();
        let reopened = App::new(root);
        let result = reopened
            .install_workflow_bundle_from_multica(&bundle)
            .unwrap();
        assert_eq!(result.roles_created, 0);
        assert!(
            !original.exists(),
            "recovery created a second file with the same canonical ID"
        );
        assert_eq!(
            reopened.profile_show("pf-author").unwrap().content,
            "local-edit"
        );
    }

    #[test]
    fn multica_workflow_install_recovery_does_not_publish_after_reused_dependency_removed() {
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = App::new(root.clone());
        let seed = installation_exchange(
            "seed",
            "Seed",
            "pf-author",
            serde_json::json!([installation_role("pf-author")]),
        );
        app.install_workflow_bundle_from_multica(&seed).unwrap();
        let existing = app.profile_show("pf-author").unwrap();
        let mut bundle = dynamic_installation_exchange();
        bundle.roles.retain(|r| r.name != "pf-author");
        crate::storage::configuration::interrupt_next_bundle_after_roles(1);
        assert!(
            app.install_workflow_bundle_from_multica(&bundle)
                .unwrap_err()
                .to_string()
                .contains("injected")
        );
        std::fs::remove_file(&existing.path).unwrap();
        let reopened = App::new(root);
        assert!(
            reopened
                .install_workflow_bundle_from_multica(&bundle)
                .is_err()
        );
        assert!(
            !std::fs::read_to_string(reopened.paths.workflow_templates_file())
                .unwrap()
                .contains("two-roles"),
            "recovery published a broken template"
        );
        // A new complete request must repair without manual filesystem access.
        let complete = dynamic_installation_exchange();
        let installed = reopened
            .install_workflow_bundle_from_multica(&complete)
            .unwrap();
        assert_eq!(installed.outcome, super::MulticaInstallOutcome::Created);
        assert_eq!(installed.roles_created, 1);
        assert_eq!(reopened.profile_show("pf-author").unwrap().content, "body");
    }

    #[test]
    fn multica_workflow_install_recovery_missing_role_after_publication_does_not_roll_back_or_mask_conflicts()
     {
        for conflict in [false, true] {
            let temp = tempdir().unwrap();
            let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
            let app = App::new(root.clone());
            let complete = dynamic_installation_exchange();
            let seed = installation_exchange(
                "seed",
                "Seed",
                "pf-author",
                serde_json::json!([installation_role("pf-author")]),
            );
            app.install_workflow_bundle_from_multica(&seed).unwrap();
            let author = app.profile_show("pf-author").unwrap();
            crate::storage::configuration::interrupt_next_bundle_after_roles(1);
            assert!(
                app.install_workflow_bundle_from_multica(&complete)
                    .unwrap_err()
                    .to_string()
                    .contains("injected")
            );
            let journal = app
                .paths
                .user_gold_band_dir()
                .join(".onboarding-commit.json");
            let raw = std::fs::read(&journal).unwrap();
            let record: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            let after = record["workflows"]["Publish"]["after"].as_str().unwrap();
            let observed = if conflict {
                format!("{after}\n")
            } else {
                after.to_owned()
            };
            let store = app.paths.workflow_templates_file();
            std::fs::write(&store, &observed).unwrap();
            std::fs::remove_file(author.path).unwrap();
            let result = App::new(root).install_workflow_bundle_from_multica(&complete);
            if conflict {
                assert!(result.is_err());
                assert_eq!(std::fs::read(journal).unwrap(), raw);
            } else {
                let installed = result.unwrap();
                assert_eq!(
                    installed.outcome,
                    super::MulticaInstallOutcome::ReusedExisting
                );
                assert_eq!(installed.roles_created, 1);
                assert!(!journal.exists());
            }
            assert_eq!(std::fs::read_to_string(store).unwrap(), observed);
        }
    }

    #[test]
    fn multica_workflow_install_concurrent_replays_publish_once() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let bundle = dynamic_installation_exchange();
        let start = std::sync::Barrier::new(2);
        let (a, b) = std::thread::scope(|s| {
            let go = || {
                start.wait();
                app.install_workflow_bundle_from_multica(&bundle).unwrap()
            };
            let a = s.spawn(go);
            let b = s.spawn(go);
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a.outcome, b.outcome);
        assert_eq!(a.template.workflow.id, b.template.workflow.id);
        assert_eq!(a.roles_created + b.roles_created, 2);
        assert_eq!(
            app.profiles()
                .unwrap()
                .profiles
                .iter()
                .filter(|p| !p.is_built_in)
                .count(),
            2
        );
    }

    #[test]
    fn multica_workflow_install_rejects_invalid_bundle_without_writes() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        let mut forged = installation_role("pf-user");
        forged["is_builtin"] = true.into();
        let mut mismatched = installation_role("pf-other");
        mismatched["name"] = "pf-user".into();
        for (id, roles) in [
            ("pf-user", serde_json::json!([forged])),
            ("pf-user", serde_json::json!([mismatched])),
            (
                "pf-user",
                serde_json::json!([
                    installation_role("pf-user"),
                    installation_role("pf-unreferenced")
                ]),
            ),
            (
                "pf-user",
                serde_json::json!([installation_role("pf-user"), installation_role("pf-user")]),
            ),
            (
                "../outside",
                serde_json::json!([installation_role("../outside")]),
            ),
            (
                "pf-builtin-unknown",
                serde_json::json!([installation_role("pf-builtin-unknown")]),
            ),
        ] {
            let exchange = installation_exchange("invalid-bundle", "Invalid", id, roles);
            assert!(
                app.install_workflow_template_from_multica(&exchange)
                    .is_err(),
                "{id}"
            );
            assert!(
                !app.workflow_templates()
                    .unwrap()
                    .templates
                    .iter()
                    .any(|t| t.id == exchange.id)
            );
            assert!(
                !app.profiles()
                    .unwrap()
                    .profiles
                    .iter()
                    .any(|p| !p.is_built_in)
            );
        }
    }

    #[test]
    fn save_task_workflow_rejects_duplicate_model_binding_slots() {
        let temp = tempdir().unwrap();
        let app = App::new(Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap());
        write_json(
            &app.paths.task_file("task-001"),
            &TaskState::new("task-001"),
        )
        .unwrap();
        let workflow = WorkflowDsl {
            version: VERSION.to_string(),
            id: "workflow-duplicate-bindings".to_string(),
            entry: "dev".to_string(),
            control: WorkflowControl::default(),
            nodes: vec![NodeDsl::Worker(WorkerNode {
                dependencies: Vec::new(),
                id: "dev".to_string(),
                execution_slot_id: Some("slot-dev".to_string()),
                provider: None,
                model: None,
                profile: None,
                goal: None,
                output: None,
                success_condition: None,
                permission_mode: None,
                auto_accept: false,
                config_options: BTreeMap::new(),
                manual_check: None,
                prompt_envelope: Default::default(),
            })],
            edges: Vec::new(),
        };
        let duplicate = WorkerModelBinding {
            execution_slot_id: "slot-dev".to_string(),
            agent_id: "agent-a".to_string(),
            model_id: None,
            permission_mode_id: None,
            auto_accept: false,
            config_options: BTreeMap::new(),
            model_bound_overrides: Default::default(),
        };
        let bindings = WorkflowModelBindings {
            definition_revision: String::new(),
            binding_revision: 0,
            bindings: vec![duplicate.clone(), duplicate],
        };

        let error = app
            .save_task_workflow_with_bindings("task-001", workflow, bindings)
            .unwrap_err();
        let binding_error = error.downcast_ref::<WorkflowModelBindingError>().unwrap();

        assert_eq!(
            binding_error,
            &WorkflowModelBindingError::BindingDuplicate {
                execution_slot_id: "slot-dev".to_string(),
            }
        );
        assert!(!app.paths.workflow_file("task-001").exists());
    }

    #[test]
    fn lifecycle_subscriber_invoked_and_propagated_to_background() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_callback = seen.clone();
        let app = test_app(repo_root).with_inline_lifecycle_subscriber(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::RunPaused { event_id, .. } = event {
                seen_for_callback.lock().unwrap().push(event_id);
            }
        }));

        app.emit_lifecycle_event(sample_run_paused_event());
        assert_eq!(seen.lock().unwrap().len(), 1);

        let bg = app.clone_for_background();
        bg.emit_lifecycle_event(sample_run_paused_event());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn scheduled_origin_is_injected_into_background_lifecycle_events() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_callback = seen.clone();
        let app = test_app(repo_root)
            .with_scheduled_occurrence_id(Some("occurrence-001".to_string()))
            .with_inline_lifecycle_subscriber(Arc::new(move |event| {
                if let RuntimeLifecycleEvent::RunCompleted {
                    scheduled_occurrence_id,
                    ..
                } = event
                {
                    seen_for_callback
                        .lock()
                        .unwrap()
                        .push(scheduled_occurrence_id);
                }
            }));

        app.emit_lifecycle_event(RuntimeLifecycleEvent::RunCompleted {
            event_id: "run-completed".to_string(),
            occurred_at: "2026-08-03T00:00:00Z".to_string(),
            scheduled_occurrence_id: None,
            project_id: "project-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            node_id: "node-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            node_label: "node".to_string(),
            outcome: RunOutcome::Success,
            task_title: None,
            completion_agent_label: None,
            attempt_dir: None,
        });

        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some("occurrence-001".to_string())]
        );
    }

    #[test]
    fn ordinary_user_turn_clears_scheduled_execution_context() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root)
            .with_scheduled_occurrence_id(Some("occurrence-001".to_string()))
            .with_scheduled_task_context(Some(crate::provider::ScheduledTaskContextInfo {
                project_id: "project-001".to_string(),
                scheduled_task_id: "scheduled-task-001".to_string(),
                occurrence_id: "occurrence-001".to_string(),
                trigger_kind: crate::scheduler::occurrence::OccurrenceTriggerKind::Scheduled,
                accepted_at: "2026-08-03T00:00:00Z".to_string(),
                automatic: Some(
                    crate::scheduler::execution::ScheduledAutomaticTriggerContext {
                        scheduled_at: chrono::DateTime::parse_from_rfc3339("2026-08-03T00:00:00Z")
                            .unwrap()
                            .with_timezone(&chrono::Utc),
                        schedule_summary: "0 0 0 * * *".to_string(),
                        timezone: "UTC".to_string(),
                    },
                ),
                content_fingerprint: "sha256:scheduled".to_string(),
                instruction_summary: "Daily review".to_string(),
                schedule: Some(crate::scheduler::ScheduleSpec::cron("0 0 0 * * *", "UTC").unwrap()),
                timeline_owner: crate::scheduler::occurrence::OccurrenceLinks {
                    task_id: Some("task-001".to_string()),
                    run_id: Some("run-001".to_string()),
                    round_id: Some("round-001".to_string()),
                    node_id: Some("node-001".to_string()),
                    attempt_id: Some("attempt-001".to_string()),
                },
            }));

        let ordinary_turn = app.clone_for_background().as_turn();

        assert_eq!(app.scheduled_occurrence_id(), Some("occurrence-001"));
        assert!(app.scheduled_task_context().is_some());
        assert_eq!(ordinary_turn.scheduled_occurrence_id(), None);
        assert!(ordinary_turn.scheduled_task_context().is_none());
    }

    #[test]
    fn lifecycle_bus_silent_when_no_subscribers() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        app.emit_lifecycle_event(sample_run_paused_event());
    }

    #[test]
    fn metrics_fact_producer_is_explicitly_gated() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let node_started = |repo_root: String| RuntimeLifecycleEvent::NodeStarted {
            project_id: "project-001".into(),
            task_id: "task-001".into(),
            task_uuid: Some(uuid::Uuid::new_v4().to_string()),
            run_id: "run-001".into(),
            run_uuid: Some(uuid::Uuid::new_v4().to_string()),
            round_id: "round-001".into(),
            round_uuid: Some(uuid::Uuid::new_v4().to_string()),
            round_index: Some(1),
            node_id: "node-001".into(),
            node_uuid: Some(uuid::Uuid::new_v4().to_string()),
            attempt_id: "attempt-002".into(),
            repo_root,
            seq: Some(1),
            node_name: Some("worker".into()),
            agent_type: Some("provider".into()),
            resolved_model: Some("model".into()),
            started_at: "2026-08-01T00:00:00Z".into(),
            attempt_dir: None,
            predecessor: None,
            metrics_unit_kind: None,
            child_run_id: None,
        };
        let disabled_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let disabled_callback = disabled_seen.clone();
        let disabled =
            test_app(repo_root.clone()).with_inline_lifecycle_subscriber(Arc::new(move |event| {
                if matches!(event, RuntimeLifecycleEvent::PendingMetricsFact(_)) {
                    disabled_callback.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }));
        disabled.emit_lifecycle_event(node_started(disabled.paths.repo_root.to_string()));
        assert_eq!(disabled_seen.load(std::sync::atomic::Ordering::SeqCst), 0);
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_callback = seen.clone();
        let app = test_app(repo_root).with_metrics_collection_enabled(true);
        app.lifecycle_bus
            .subscribe_inline(app.create_metrics_fact_producer());
        app.lifecycle_bus.subscribe_inline(Arc::new(move |event| {
            if matches!(event, RuntimeLifecycleEvent::PendingMetricsFact(_)) {
                seen_callback.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }));
        app.emit_lifecycle_event(node_started(app.paths.repo_root.to_string()));
        for _ in 0..50 {
            if seen.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn metrics_fact_producer_uses_event_workspace_paths() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let producer_root =
            Utf8PathBuf::from_path_buf(temp.path().join("producer-workspace")).unwrap();
        let event_root = Utf8PathBuf::from_path_buf(temp.path().join("event-workspace")).unwrap();
        std::fs::create_dir_all(producer_root.as_std_path()).unwrap();
        std::fs::create_dir_all(event_root.as_std_path()).unwrap();
        let app = test_app(producer_root.clone()).with_metrics_collection_enabled(true);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_callback = seen.clone();
        app.lifecycle_bus
            .subscribe_inline(app.create_metrics_fact_producer());
        app.lifecycle_bus.subscribe_inline(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::PendingMetricsFact(fact) = event {
                seen_callback.lock().unwrap().push(fact);
            }
        }));
        let node_uuid = uuid::Uuid::new_v4().to_string();
        let run_uuid = uuid::Uuid::new_v4().to_string();
        let task_uuid = uuid::Uuid::new_v4().to_string();
        app.emit_lifecycle_event(RuntimeLifecycleEvent::NodeStarted {
            project_id: "project-001".into(),
            task_id: "task-001".into(),
            task_uuid: Some(task_uuid.clone()),
            run_id: "run-001".into(),
            run_uuid: Some(run_uuid),
            round_id: "round-001".into(),
            round_uuid: Some(uuid::Uuid::new_v4().to_string()),
            round_index: Some(1),
            node_id: "node-001".into(),
            node_uuid: Some(node_uuid.clone()),
            attempt_id: "attempt-002".into(),
            repo_root: event_root.to_string(),
            seq: Some(1),
            node_name: Some("worker".into()),
            agent_type: Some("provider".into()),
            resolved_model: Some("model".into()),
            started_at: "2026-08-01T00:00:00Z".into(),
            attempt_dir: None,
            predecessor: None,
            metrics_unit_kind: None,
            child_run_id: None,
        });
        for _ in 0..50 {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let facts = seen.lock().unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].workspace, event_root.to_string());
        assert!(matches!(
            &facts[0].subject,
            crate::app::observability::MetricsSubject::WorkflowNodeAttempt {
                attempt_index: 2,
                ..
            }
        ));
        drop(facts);
        let event_snapshot = crate::storage::GoldBandPaths::new(event_root)
            .run_dir("task-001", "run-001")
            .join("observability")
            .join(&task_uuid)
            .join(&node_uuid)
            .join(super::observability::OBSERVABILITY_SNAPSHOT_FILE);
        for _ in 0..50 {
            if event_snapshot.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(event_snapshot.exists());
        assert!(
            !producer_root
                .join("tasks/task-001/runs/run-001/observability")
                .exists()
        );
    }

    #[test]
    fn metrics_fact_producer_preserves_per_prompt_model_usage_segments() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let attempt_dir = repo_root.join("attempt");
        std::fs::create_dir_all(attempt_dir.as_std_path()).unwrap();
        let journal = attempt_dir.join("acp.prompt-usage.jsonl");
        for (seq, provider, model, tokens) in [
            (1, "provider-a", "model-a", 10),
            (2, "provider-b", "model-b", 20),
            (3, "provider-a", "model-a", 30),
        ] {
            let turn = format!("turn-{seq}");
            crate::acp::usage::append_prompt_started(
                &journal,
                &turn,
                seq,
                "2026-08-01T00:00:00Z",
                Some(provider),
                Some(model),
            )
            .unwrap();
            crate::acp::usage::append_prompt_completed(
                &journal,
                &turn,
                seq,
                "2026-08-01T00:00:01Z",
                None,
                &crate::acp::usage::AcpPromptTokenUsage {
                    input_tokens: Some(tokens),
                    total_tokens: Some(tokens),
                    ..Default::default()
                },
                Some(provider),
                Some(model),
            )
            .unwrap();
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_callback = seen.clone();
        let app = test_app(repo_root.clone()).with_metrics_collection_enabled(true);
        app.lifecycle_bus
            .subscribe_inline(app.create_metrics_fact_producer());
        app.lifecycle_bus.subscribe_inline(Arc::new(move |event| {
            if let RuntimeLifecycleEvent::PendingMetricsFact(fact) = event
                && fact.event_type
                    == crate::app::observability::LifecycleEventType::ExecutionCompleted
            {
                seen_callback.lock().unwrap().push(fact);
            }
        }));
        let execution_id = uuid::Uuid::new_v4().to_string();
        app.emit_lifecycle_event(RuntimeLifecycleEvent::NodeCompleted {
            project_id: app.paths.project_id.clone(),
            task_id: "task-001".into(),
            task_uuid: Some(uuid::Uuid::new_v4().to_string()),
            run_id: "run-001".into(),
            run_uuid: Some(uuid::Uuid::new_v4().to_string()),
            round_id: "round-001".into(),
            round_uuid: Some(uuid::Uuid::new_v4().to_string()),
            round_index: Some(1),
            node_id: "node-001".into(),
            node_uuid: Some(execution_id.clone()),
            attempt_id: "attempt-001".into(),
            repo_root: repo_root.to_string(),
            seq: Some(1),
            node_name: "worker".into(),
            agent_type: Some("provider-a".into()),
            resolved_model: Some("model-a".into()),
            started_at: "2026-08-01T00:00:00Z".into(),
            finished_at: Some("2026-08-01T00:00:01Z".into()),
            outcome: "SUCCESS".into(),
            attempt_dir: attempt_dir.to_string(),
            suppress_sentinel: false,
            metrics_unit_kind: None,
            child_run_id: None,
        });
        for _ in 0..50 {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let facts = seen.lock().unwrap();
        assert_eq!(facts.len(), 1);
        let usages = facts[0].payload.model_usages.as_ref().unwrap();
        assert!(matches!(
            &facts[0].subject,
            crate::app::observability::MetricsSubject::WorkflowNodeAttempt {
                attempt_id,
                attempt_index: 1,
                ..
            } if attempt_id == &execution_id
        ));
        assert_ne!(facts[0].key.execution_id, execution_id);
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0].model, "model-a");
        assert_eq!(usages[0].usage.total_tokens, Some(40));
        assert_eq!(usages[1].model, "model-b");
        assert_eq!(usages[1].usage.total_tokens, Some(20));
        assert_eq!(
            facts[0].payload.usage.as_ref().unwrap().total_tokens,
            Some(60)
        );
    }

    #[test]
    fn direct_usage_segments_are_filtered_by_baseline() {
        let temp = tempdir().unwrap();
        let attempt_dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        std::fs::create_dir_all(attempt_dir.as_std_path()).unwrap();
        let journal = attempt_dir.join("acp.prompt-usage.jsonl");
        for (seq, provider, model, tokens) in [
            (1, "provider-a", "model-a", 10),
            (2, "provider-b", "model-b", 20),
        ] {
            let turn = format!("turn-{seq}");
            crate::acp::usage::append_prompt_started(
                &journal,
                &turn,
                seq,
                "2026-08-01T00:00:00Z",
                Some(provider),
                Some(model),
            )
            .unwrap();
            crate::acp::usage::append_prompt_completed(
                &journal,
                &turn,
                seq,
                "2026-08-01T00:00:01Z",
                None,
                &crate::acp::usage::AcpPromptTokenUsage {
                    input_tokens: Some(tokens),
                    total_tokens: Some(tokens),
                    ..Default::default()
                },
                Some(provider),
                Some(model),
            )
            .unwrap();
        }
        assert_eq!(App::direct_usage_baseline(Some(attempt_dir.as_path())), 2);
        let after = App::direct_usage_segments_after(Some(attempt_dir.as_path()), 1);
        assert_eq!(after.len(), 1);
        let usages = App::direct_model_usages_from_segments(&after, None, None);
        assert_eq!(usages.len(), 1);
        assert_eq!(usages[0].model, "model-b");
        assert_eq!(usages[0].usage.total_tokens, Some(20));
    }

    #[test]
    fn workflow_attempt_terminal_projects_five_canonical_user_prompts() {
        let temp = tempdir().unwrap();
        let attempt_dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let timeline_path = attempt_dir.join("acp.timeline.jsonl");
        let mut store = crate::acp::timeline::TimelineStore::open(
            timeline_path,
            crate::acp::timeline::TimelineCompactionPolicy::default(),
        )
        .unwrap();
        for index in 0..=5_u64 {
            let runtime_controlled = index == 0;
            let prompt_id = if runtime_controlled {
                "runtime-initial".to_string()
            } else {
                format!("prompt-{index}")
            };
            let event = crate::acp::events::AcpUiEvent {
                id: format!("gold-band-user-prompt-{index}"),
                seq: index + 1,
                timestamp: format!("2026-08-27T00:00:0{index}Z"),
                kind: "userTextDelta".to_string(),
                session_id: Some("session-1".to_string()),
                content: Some(format!("answer {index}")),
                title: None,
                tool_call_id: None,
                status: Some("completed".to_string()),
                started_seq: Some(index + 1),
                ended_seq: Some(index + 1),
                started_at: None,
                ended_at: None,
                timing: None,
                raw: Some(serde_json::json!({
                    "source": "goldBandPrompt",
                    "turnControlMode": if runtime_controlled {
                        "runtime-controlled"
                    } else {
                        "non-runtime-controlled"
                    },
                    "promptId": prompt_id,
                })),
            };
            store.upsert(index + 1, &event).unwrap();
        }

        assert_eq!(
            metrics_follow_up_transition(&attempt_dir).unwrap(),
            observability::MetricsTransition::FollowUps {
                action_ids: (1..=5).map(|index| format!("prompt-{index}")).collect(),
            }
        );
    }

    #[test]
    fn direct_background_intervention_uses_durable_task_identity() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let (app, task) = direct_metrics_test_fixture(
            Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap(),
        );
        let app = app.with_lifecycle_bus(observability::RuntimeLifecycleBus::new());
        let facts = direct_metrics_fact_receiver(&app);
        let mut run = resumability_run(PauseReason::WaitingForUserInput);
        run.task_id = task.id.clone();
        run.task_uuid = task.uuid.clone();
        run.uuid = Some("run-uuid".into());
        write_json(&app.paths.run_file(&task.id, &run.id), &run).unwrap();
        let RuntimeLifecycleEvent::DirectTurnLifecycle(source) = direct_metrics_source_event(
            &app,
            &task.id,
            "last-prompt",
            "2026-08-26T08:00:00Z",
            DirectTurnLifecycleTransition::Started,
        ) else {
            unreachable!()
        };
        app.emit_lifecycle_event(RuntimeLifecycleEvent::MetricsInterventionSource(
            super::MetricsInterventionSourceEvent {
                context: source.context,
                request_id: "background-permission".into(),
                kind: super::RuntimeInterventionKind::PermissionRequested,
                occurred_at: source.occurred_at,
                repo_root: source.repo_root,
            },
        ));
        let fact = facts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            fact.event_type,
            observability::LifecycleEventType::InterventionRequested
        );
        assert_eq!(fact.key.execution_id, task.uuid.clone().unwrap());
        assert_eq!(
            fact.subject,
            observability::MetricsSubject::DirectTurn {
                attempt_id: task.uuid.unwrap(),
                attempt_index: 1
            }
        );
    }

    #[test]
    fn direct_metrics_terminal_snapshots_are_cumulative_across_turns() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let (app, task) = direct_metrics_test_fixture(
            Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap(),
        );
        let app = app.with_lifecycle_bus(observability::RuntimeLifecycleBus::new());
        let facts = direct_metrics_fact_receiver(&app);
        let dir = app.paths.attempt_dir(
            &task.id,
            "run-001",
            "round-001",
            "direct-agent",
            "attempt-001",
        );
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join("acp.prompt-usage.jsonl");
        for (seq, tokens, expected) in [(1, 10, 10), (2, 20, 30)] {
            let turn = format!("turn-{seq}");
            app.emit_lifecycle_event(direct_metrics_source_event(
                &app,
                &task.id,
                &turn,
                "2026-08-26T08:00:00Z",
                DirectTurnLifecycleTransition::Started,
            ));
            facts.recv_timeout(Duration::from_secs(2)).unwrap();
            let RuntimeLifecycleEvent::DirectTurnLifecycle(source) = direct_metrics_source_event(
                &app,
                &task.id,
                &turn,
                "2026-08-26T08:00:00Z",
                DirectTurnLifecycleTransition::Started,
            ) else {
                unreachable!()
            };
            app.supplement_direct_metrics(
                &source.context,
                task.uuid.as_deref().unwrap(),
                "permission:interleaved",
                "2026-08-26T08:00:00Z",
            );
            assert!(
                facts.try_recv().is_err(),
                "active prompt owns its completion"
            );
            crate::acp::usage::append_prompt_started(
                &journal,
                &turn,
                seq,
                "2026-08-26T08:00:00Z",
                Some("claude-acp"),
                Some("model-a"),
            )
            .unwrap();
            crate::acp::usage::append_prompt_completed(
                &journal,
                &turn,
                seq,
                "2026-08-26T08:00:01Z",
                None,
                &crate::acp::usage::AcpPromptTokenUsage {
                    total_tokens: Some(tokens),
                    ..Default::default()
                },
                Some("claude-acp"),
                Some("model-a"),
            )
            .unwrap();
            app.emit_lifecycle_event(direct_metrics_source_event(
                &app,
                &task.id,
                &turn,
                "2026-08-26T08:00:01Z",
                DirectTurnLifecycleTransition::Finished {
                    outcome: AcpTurnOutcome::Completed,
                },
            ));
            let finished = facts.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                finished.payload.usage.as_ref().unwrap().total_tokens,
                Some(expected)
            );
            app.supplement_direct_metrics(
                &source.context,
                task.uuid.as_deref().unwrap(),
                "permission:background",
                "2026-08-26T08:00:02Z",
            );
            let checkpoint = facts.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                checkpoint.payload.usage.unwrap().total_tokens,
                Some(expected)
            );
            assert_eq!(
                checkpoint.transition,
                observability::MetricsTransition::None
            );
            assert_eq!(checkpoint.payload.outcome, finished.payload.outcome);
            assert_eq!(
                checkpoint.payload.timing.unwrap().ended_at,
                finished.payload.timing.unwrap().ended_at
            );
            assert_ne!(checkpoint.fact_id, finished.fact_id);
        }
    }

    #[test]
    fn direct_metrics_producer_reports_initial_and_follow_up_turns() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        let (app, task) = direct_metrics_test_fixture(repo_root);
        let bus = observability::RuntimeLifecycleBus::new();
        let app = app.with_lifecycle_bus(bus);
        let facts = direct_metrics_fact_receiver(&app);

        app.emit_lifecycle_event(direct_metrics_source_event(
            &app,
            &task.id,
            super::INITIAL_DIRECT_TURN_ID,
            "2026-08-26T08:00:00Z",
            DirectTurnLifecycleTransition::Started,
        ));
        let initial_started = facts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            initial_started.event_type,
            observability::LifecycleEventType::ExecutionStarted
        );
        assert_eq!(
            initial_started.fact_id,
            "direct-turn:initial-direct-turn:started"
        );
        assert_eq!(
            initial_started.session_mode,
            observability::MetricsSessionMode::Direct
        );
        assert_eq!(
            initial_started.transition,
            observability::MetricsTransition::None
        );
        assert_eq!(initial_started.key.execution_id, task.uuid.clone().unwrap());

        app.emit_lifecycle_event(direct_metrics_source_event(
            &app,
            &task.id,
            super::INITIAL_DIRECT_TURN_ID,
            "2026-08-26T08:00:01Z",
            DirectTurnLifecycleTransition::Finished {
                outcome: AcpTurnOutcome::Cancelled,
            },
        ));
        let initial_finished = facts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            initial_finished.payload.outcome,
            Some(observability::ExecutionOutcome::Cancelled)
        );
        assert_eq!(
            initial_finished.payload.terminal_reason,
            Some(observability::TerminalReason::UserCancelled)
        );

        app.emit_lifecycle_event(direct_metrics_source_event(
            &app,
            &task.id,
            "queued-turn-002",
            "2026-08-26T08:00:02Z",
            DirectTurnLifecycleTransition::Started,
        ));
        let follow_up_started = facts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            follow_up_started.transition,
            observability::MetricsTransition::FollowUps {
                action_ids: vec!["queued-turn-002".to_string()],
            }
        );

        app.emit_lifecycle_event(direct_metrics_source_event(
            &app,
            &task.id,
            "queued-turn-002",
            "2026-08-26T08:00:03Z",
            DirectTurnLifecycleTransition::Finished {
                outcome: AcpTurnOutcome::Failed,
            },
        ));
        let follow_up_finished = facts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            follow_up_finished.payload.outcome,
            Some(observability::ExecutionOutcome::Failed)
        );
        assert_eq!(
            follow_up_finished.payload.terminal_reason,
            Some(observability::TerminalReason::ProviderError)
        );
    }

    #[test]
    fn direct_metrics_producer_rejects_duplicate_and_mismatched_transitions() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        let (app, task) = direct_metrics_test_fixture(repo_root);
        let bus = observability::RuntimeLifecycleBus::new();
        let app = app.with_lifecycle_bus(bus);
        let facts = direct_metrics_fact_receiver(&app);
        let started = direct_metrics_source_event(
            &app,
            &task.id,
            "turn-001",
            "2026-08-26T08:10:00Z",
            DirectTurnLifecycleTransition::Started,
        );

        app.emit_lifecycle_event(started.clone());
        assert_eq!(
            facts
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .event_type,
            observability::LifecycleEventType::ExecutionStarted
        );
        app.emit_lifecycle_event(started);
        app.emit_lifecycle_event(direct_metrics_source_event(
            &app,
            &task.id,
            "turn-other",
            "2026-08-26T08:10:01Z",
            DirectTurnLifecycleTransition::Finished {
                outcome: AcpTurnOutcome::Completed,
            },
        ));
        assert!(facts.recv_timeout(Duration::from_millis(250)).is_err());
        assert_eq!(
            app.active_metrics_turn(&format!("direct:{}", task.uuid.clone().unwrap()))
                .map(|turn| turn.turn_id),
            Some("turn-001".to_string())
        );

        app.emit_lifecycle_event(direct_metrics_source_event(
            &app,
            &task.id,
            "turn-001",
            "2026-08-26T08:10:02Z",
            DirectTurnLifecycleTransition::Finished {
                outcome: AcpTurnOutcome::Completed,
            },
        ));
        assert_eq!(
            facts
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .payload
                .outcome,
            Some(observability::ExecutionOutcome::Completed)
        );
        assert!(
            app.active_metrics_turn(&format!("direct:{}", task.uuid.unwrap()))
                .is_none()
        );
    }

    #[test]
    fn emits_acp_session_update_context() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_callback = seen.clone();
        let app = test_app(repo_root).with_acp_session_update(Arc::new(move |context| {
            seen_for_callback.lock().unwrap().push(context);
            Ok(())
        }));

        app.emit_acp_session_update(AcpLiveEventContext {
            task_id: "task-001".to_string(),
            task_uuid: None,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            node_id: "验收".to_string(),
            attempt_id: "attempt-001".to_string(),
            outer_node_id: None,
            outer_attempt_id: None,
        })
        .unwrap();

        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].run_id, "run-001");
        assert_eq!(calls[0].node_id, "验收");
        assert_eq!(calls[0].attempt_id, "attempt-001");
    }

    #[test]
    fn acp_session_update_for_emits_context() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_callback = seen.clone();
        let app = test_app(repo_root).with_acp_session_update(Arc::new(move |context| {
            seen_for_callback.lock().unwrap().push(context);
            Ok(())
        }));

        let context = AcpLiveEventContext {
            task_id: "task-001".to_string(),
            task_uuid: None,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            node_id: "dev".to_string(),
            attempt_id: "attempt-002".to_string(),
            outer_node_id: Some("outer-node".to_string()),
            outer_attempt_id: Some("outer-attempt".to_string()),
        };
        let callback = app.acp_session_update_for(context.clone()).unwrap();
        callback().unwrap();

        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].task_id, context.task_id);
        assert_eq!(calls[0].run_id, context.run_id);
        assert_eq!(calls[0].round_id, context.round_id);
        assert_eq!(calls[0].node_id, context.node_id);
        assert_eq!(calls[0].attempt_id, context.attempt_id);
        assert_eq!(calls[0].outer_node_id, context.outer_node_id);
        assert_eq!(calls[0].outer_attempt_id, context.outer_attempt_id);
    }

    #[test]
    fn prompt_lifecycle_reports_accepted_identity_and_finished_outcome() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_callback = seen.clone();
        let app =
            test_app(repo_root).with_prompt_turn_lifecycle(Arc::new(move |context, event| {
                seen_for_callback.lock().unwrap().push((context, event));
                Ok(())
            }));
        let context = AcpLiveEventContext {
            task_id: "task-001".to_string(),
            task_uuid: None,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            node_id: "direct-agent".to_string(),
            attempt_id: "attempt-001".to_string(),
            outer_node_id: None,
            outer_attempt_id: None,
        };

        app.acp_prompt_accepted_for(context.clone()).unwrap()("turn-queued-001", Some(11)).unwrap();
        app.notify_prompt_turn_finished(
            context,
            Some("turn-queued-001".to_string()),
            AcpTurnOutcome::Failed,
        )
        .unwrap();

        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0.task_id, "task-001");
        assert_eq!(
            calls[0].1,
            AcpPromptLifecycleEvent::Accepted {
                native_operation_seq: Some(11),
                prompt_id: "turn-queued-001".to_string(),
            }
        );
        assert_eq!(
            calls[1].1,
            AcpPromptLifecycleEvent::Finished {
                prompt_id: Some("turn-queued-001".to_string()),
                outcome: AcpTurnOutcome::Failed,
            }
        );
    }

    fn dynamic_pause_test_app(temp: &tempfile::TempDir) -> App {
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        // These fixtures run in parallel. Let storage derive the runtime root
        // from this temp repo instead of swapping the shared test home.
        App::with_config_and_path_config(
            repo_root,
            RuntimeConfig::default(),
            StoragePathConfig {
                home_env_var: "GOLD_BAND_DYNAMIC_PAUSE_TEST_HOME",
                ..test_path_config()
            },
        )
    }

    fn dynamic_pause_node(id: &str, status: DynamicNodeStatus) -> DynamicNodeState {
        let mut node = DynamicNodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            id: id.to_string(),
            dynamic_run_id: "dynamic-run-001".to_string(),
            kind: DynamicNodeKind::Worker,
            title: id.to_string(),
            task: id.to_string(),
            status,
            outcome: None,
            pause_reason: None,
            runtime_error: None,
            runtime_execution_id: None,
            runtime_execution_phase: None,
            runtime_lifecycle_revision: 0,
            runtime_lifecycle_updated_at: None,
            group_id: None,
            chain_id: id.to_string(),
            depth: 1,
            depends_on: Vec::new(),
            workspace_id: "workspace-main".to_string(),
            provider: Some("claude-acp".to_string()),
            profile: None,
            permission_mode: None,
            auto_accept: false,
            model: None,
            session_mode: SessionMode::New,
            continue_from_node_id: None,
            workflow_id: None,
            workflow_snapshot_id: None,
            child_run_id: None,
            started_at: Some("2026-06-16T00:00:00Z".to_string()),
            finished_at: None,
            uuid: None,
        };
        if status == DynamicNodeStatus::Running {
            let execution_id = format!("execution-{id}");
            node.begin_runtime_execution(execution_id.clone(), "2026-06-16T00:00:00Z".to_string());
            node.transition_runtime_execution(
                &execution_id,
                RuntimeExecutionPhase::RunningNode,
                "2026-06-16T00:00:01Z".to_string(),
            )
            .unwrap();
        }
        node
    }

    #[test]
    fn workflow_intervention_role_name_never_falls_back_to_provider() {
        let mut node = NodeState {
            version: VERSION.to_string(),
            acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
            node_id: "plan".to_string(),
            node_type: crate::domain::NodeType::Worker,
            run_id: "run-001".to_string(),
            round_id: "round-001".to_string(),
            attempt_id: "attempt-001".to_string(),
            status: RunStatus::Running,
            outcome: None,
            started_at: "2026-06-16T00:00:00Z".to_string(),
            finished_at: None,
            manual_check_pending: false,
            runtime_execution_id: None,
            resolved_config: BTreeMap::from([(
                "provider".to_string(),
                serde_json::json!("claude-acp"),
            )]),
            uuid: None,
        };

        assert_eq!(App::node_intervention_role_name(&node), "plan");

        node.resolved_config
            .insert("profileName".to_string(), serde_json::json!("Planner"));
        assert_eq!(App::node_intervention_role_name(&node), "Planner");
    }

    #[test]
    fn auto_intervention_node_label_uses_the_node_projection_without_reading_graph() {
        let temp = tempfile::tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        let mut node = dynamic_pause_node("bootstrap", DynamicNodeStatus::Running);
        node.title = "Node projection role".to_string();
        write_dynamic_pause_fixture(&app, vec![node]);
        let graph_path = app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        );
        std::fs::remove_file(graph_path.as_std_path()).unwrap();

        assert_eq!(
            app.intervention_node_label(&AcpLiveEventContext {
                task_id: "task-001".to_string(),
                task_uuid: None,
                run_id: "run-001".to_string(),
                round_id: "round-001".to_string(),
                node_id: "bootstrap".to_string(),
                attempt_id: "attempt-001".to_string(),
                outer_node_id: Some("ai-dynamic".to_string()),
                outer_attempt_id: Some("attempt-001".to_string()),
            }),
            "Node projection role"
        );
    }

    #[test]
    fn auto_intervention_node_label_falls_back_to_graph_when_node_projection_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        let mut node = dynamic_pause_node("bootstrap", DynamicNodeStatus::Running);
        node.title = "Graph role".to_string();
        write_dynamic_pause_fixture(&app, vec![node]);
        let node_path = app.paths.dynamic_node_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "bootstrap",
        );
        std::fs::remove_file(node_path.as_std_path()).unwrap();

        assert_eq!(
            app.intervention_node_label(&AcpLiveEventContext {
                task_id: "task-001".to_string(),
                task_uuid: None,
                run_id: "run-001".to_string(),
                round_id: "round-001".to_string(),
                node_id: "bootstrap".to_string(),
                attempt_id: "attempt-001".to_string(),
                outer_node_id: Some("ai-dynamic".to_string()),
                outer_attempt_id: Some("attempt-001".to_string()),
            }),
            "Graph role"
        );

        let graph_path = app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        );
        std::fs::remove_file(graph_path.as_std_path()).unwrap();
        assert_eq!(
            app.intervention_node_label(&AcpLiveEventContext {
                task_id: "task-001".to_string(),
                task_uuid: None,
                run_id: "run-001".to_string(),
                round_id: "round-001".to_string(),
                node_id: "bootstrap".to_string(),
                attempt_id: "attempt-001".to_string(),
                outer_node_id: Some("ai-dynamic".to_string()),
                outer_attempt_id: Some("attempt-001".to_string()),
            }),
            "bootstrap"
        );
    }

    fn write_dynamic_pause_fixture(app: &App, nodes: Vec<DynamicNodeState>) {
        let task_id = "task-001";
        let run_id = "run-001";
        let round_id = "round-001";
        let outer_node_id = "ai-dynamic";
        let outer_attempt_id = "attempt-001";
        let started_at = "2026-06-16T00:00:00Z".to_string();
        write_json(
            &app.paths.run_file(task_id, run_id),
            &RunState {
                connection_specs: Vec::new(),
                version: VERSION.to_string(),
                id: run_id.to_string(),
                task_id: task_id.to_string(),
                task_uuid: None,
                status: RunStatus::Running,
                outcome: None,
                started_at: started_at.clone(),
                updated_at: started_at.clone(),
                workflow_snapshot: "workflow.snapshot.json".to_string(),
                current_round: Some(round_id.to_string()),
                current_node: Some(outer_node_id.to_string()),
                current_attempt: Some(outer_attempt_id.to_string()),
                new_rounds_opened: 0,
                pause_reason: None,
                uuid: None,
                rerun: None,
                last_executed_node: None,
                worktree: None,
                execution: crate::runtime::RuntimeExecutionState::new(
                    RuntimeExecutionPhase::RunningNode,
                    Some(crate::runtime::RuntimeAttemptLocator {
                        round_id: round_id.to_string(),
                        node_id: outer_node_id.to_string(),
                        attempt_id: outer_attempt_id.to_string(),
                        outer_node_id: None,
                        outer_attempt_id: None,
                    }),
                    started_at.clone(),
                ),
            },
        )
        .unwrap();
        write_json(
            &app.paths.round_file(task_id, run_id, round_id),
            &RoundState {
                version: VERSION.to_string(),
                id: round_id.to_string(),
                run_id: run_id.to_string(),
                index: 1,
                status: RunStatus::Running,
                outcome: None,
                trigger: RoundTrigger::Initial,
                started_at: started_at.clone(),
                trace: Vec::new(),
                uuid: None,
            },
        )
        .unwrap();
        write_json(
            &app.paths
                .node_file(task_id, run_id, round_id, outer_node_id, outer_attempt_id),
            &NodeState {
                version: VERSION.to_string(),
                acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
                node_id: outer_node_id.to_string(),
                node_type: NodeType::AiDynamic,
                run_id: run_id.to_string(),
                round_id: round_id.to_string(),
                attempt_id: outer_attempt_id.to_string(),
                status: RunStatus::Running,
                outcome: None,
                started_at: started_at.clone(),
                finished_at: None,
                manual_check_pending: false,
                runtime_execution_id: None,
                resolved_config: Default::default(),
                uuid: None,
            },
        )
        .unwrap();
        let graph = DynamicGraphState {
            version: crate::dynamic_store::CURRENT_DYNAMIC_GRAPH_VERSION.to_string(),
            run: DynamicRunState {
                version: VERSION.to_string(),
                id: "dynamic-run-001".to_string(),
                parent_run_id: run_id.to_string(),
                parent_round_id: round_id.to_string(),
                parent_node_id: outer_node_id.to_string(),
                parent_attempt_id: outer_attempt_id.to_string(),
                status: DynamicRunStatus::Running,
                phase: DynamicRunPhase::Executing,
                outcome: None,
                pause_reason: None,
                started_at: started_at.clone(),
                updated_at: started_at,
                control: Default::default(),
                allowed_workflow_snapshots: Vec::new(),
                current_node_ids: nodes.iter().map(|node| node.id.clone()).collect(),
            },
            nodes,
            groups: Vec::new(),
            workspaces: vec![WorkspaceState {
                version: VERSION.to_string(),
                id: "workspace-main".to_string(),
                dynamic_run_id: "dynamic-run-001".to_string(),
                kind: WorkspaceKind::Main,
                ownership: WorkspaceOwnership::User,
                repo_root: app.paths.repo_root.clone(),
                path: app.paths.repo_root.clone(),
                branch: None,
                parent_workspace_id: None,
                created_by_group_id: None,
                fork_commit: "test-head".to_string(),
                checkpoint_commit: None,
                status: WorkspaceStatus::Active,
                created_at: "2026-06-16T00:00:00Z".to_string(),
                updated_at: "2026-06-16T00:00:00Z".to_string(),
            }],
            proposals: Vec::new(),
        };
        write_json(
            &app.paths.dynamic_graph_file(
                task_id,
                run_id,
                round_id,
                outer_node_id,
                outer_attempt_id,
            ),
            &graph,
        )
        .unwrap();
        write_json(
            &app.paths
                .dynamic_run_file(task_id, run_id, round_id, outer_node_id, outer_attempt_id),
            &graph.run,
        )
        .unwrap();
        for node in &graph.nodes {
            write_json(
                &app.paths.dynamic_node_file(
                    task_id,
                    run_id,
                    round_id,
                    outer_node_id,
                    outer_attempt_id,
                    &node.id,
                ),
                node,
            )
            .unwrap();
            let attempt_dir = app.paths.dynamic_node_attempt_dir(
                task_id,
                run_id,
                round_id,
                outer_node_id,
                outer_attempt_id,
                &node.id,
                "attempt-001",
            );
            std::fs::create_dir_all(attempt_dir.as_std_path()).unwrap();
            if node.status == DynamicNodeStatus::Completed {
                write_json(
                    &attempt_dir.join("acp.snapshot.json"),
                    &serde_json::json!({
                        "sessionId": format!("{}-session", node.id),
                        "availability": "established",
                        "latestTurnStatus": "completed"
                    }),
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn run_pause_marks_dynamic_descendant_attempts_cancelled() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("good-morning", DynamicNodeStatus::Running),
                dynamic_pause_node("good-night", DynamicNodeStatus::Running),
            ],
        );

        app.run_pause("task-001", "run-001", PauseReason::ProcessInterrupted)
            .unwrap();

        for node_id in ["good-morning", "good-night"] {
            let attempt_dir = app.paths.dynamic_node_attempt_dir(
                "task-001",
                "run-001",
                "round-001",
                "ai-dynamic",
                "attempt-001",
                node_id,
                "attempt-001",
            );
            let session: serde_json::Value =
                read_json(&attempt_dir.join("acp.snapshot.json")).unwrap();
            assert_eq!(
                session
                    .get("latestTurnStatus")
                    .and_then(|value| value.as_str()),
                Some("cancelled")
            );
            assert_eq!(
                session.get("stopReason").and_then(|value| value.as_str()),
                Some("cancelled")
            );
        }
    }

    #[test]
    fn run_pause_keeps_completed_dynamic_descendant_session_terminal() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        let mut completed = dynamic_pause_node("good-night", DynamicNodeStatus::Completed);
        completed.outcome = Some(NodeOutcome::Success);
        completed.finished_at = Some("2026-06-16T00:00:01Z".to_string());
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("good-morning", DynamicNodeStatus::Running),
                completed,
            ],
        );

        app.run_pause("task-001", "run-001", PauseReason::ProcessInterrupted)
            .unwrap();

        let running_attempt_dir = app.paths.dynamic_node_attempt_dir(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "good-morning",
            "attempt-001",
        );
        let completed_attempt_dir = app.paths.dynamic_node_attempt_dir(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "good-night",
            "attempt-001",
        );
        let running_session: serde_json::Value =
            read_json(&running_attempt_dir.join("acp.snapshot.json")).unwrap();
        let completed_session: serde_json::Value =
            read_json(&completed_attempt_dir.join("acp.snapshot.json")).unwrap();

        assert_eq!(
            running_session
                .get("latestTurnStatus")
                .and_then(|value| value.as_str()),
            Some("cancelled")
        );
        assert_eq!(
            completed_session
                .get("latestTurnStatus")
                .and_then(|value| value.as_str()),
            Some("completed")
        );
    }

    #[test]
    fn pause_dynamic_attempt_keeps_parent_running_when_sibling_is_active() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
            move |event| {
                captured.lock().unwrap().push(event);
            },
        ));
        write_dynamic_pause_fixture(
            &app,
            vec![
                dynamic_pause_node("good-morning", DynamicNodeStatus::Running),
                dynamic_pause_node("good-night", DynamicNodeStatus::Running),
            ],
        );

        app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "good-morning",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();

        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        let graph: DynamicGraphState = read_json(&app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        ))
        .unwrap();
        let target: DynamicNodeState = read_json(&app.paths.dynamic_node_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "good-morning",
        ))
        .unwrap();

        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(run.pause_reason, None);
        assert_eq!(graph.run.status, DynamicRunStatus::Running);
        assert_eq!(graph.run.current_node_ids, vec!["good-night".to_string()]);
        assert_eq!(target.status, DynamicNodeStatus::Paused);
        assert_eq!(target.outcome, None);
        assert_eq!(target.runtime_execution_id, None);
        assert_eq!(
            target.runtime_execution_phase,
            Some(RuntimeExecutionPhase::Paused)
        );
        assert_eq!(run.execution.phase, RuntimeExecutionPhase::RunningNode);
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn pause_dynamic_attempt_pauses_parent_when_no_active_leaf_remains() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = events.clone();
        let app = dynamic_pause_test_app(&temp).with_inline_lifecycle_subscriber(Arc::new(
            move |event| {
                captured.lock().unwrap().push(event);
            },
        ));
        write_dynamic_pause_fixture(
            &app,
            vec![dynamic_pause_node("good-night", DynamicNodeStatus::Running)],
        );

        app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "good-night",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();

        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        assert_eq!(
            events.lock().unwrap().len(),
            1,
            "the last active leaf must publish the parent pause"
        );
        assert!(
            matches!(&events.lock().unwrap()[0], RuntimeLifecycleEvent::RunPaused { node_id, .. } if node_id == "ai-dynamic")
        );
        let round: RoundState =
            read_json(&app.paths.round_file("task-001", "run-001", "round-001")).unwrap();
        let outer_node: NodeState = read_json(&app.paths.node_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        ))
        .unwrap();
        let graph: DynamicGraphState = read_json(&app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        ))
        .unwrap();

        assert_eq!(run.status, RunStatus::Paused);
        assert_eq!(run.pause_reason, Some(PauseReason::ProcessInterrupted));
        assert_eq!(round.status, RunStatus::Paused);
        assert_eq!(outer_node.status, RunStatus::Paused);
        assert_eq!(outer_node.outcome, None);
        assert_eq!(graph.run.status, DynamicRunStatus::Paused);
        assert_eq!(
            graph.run.pause_reason,
            Some(PauseReason::ProcessInterrupted)
        );
        assert!(graph.run.current_node_ids.is_empty());
        assert_eq!(
            graph.nodes[0].runtime_execution_phase,
            Some(RuntimeExecutionPhase::Paused)
        );
        assert_eq!(run.execution.phase, RuntimeExecutionPhase::Paused);
    }

    #[test]
    fn late_dynamic_continue_failure_does_not_override_user_stop() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        let mut first_execution = dynamic_pause_node("good-night", DynamicNodeStatus::Running);
        first_execution.begin_runtime_execution("execution-a", "2026-06-16T00:00:02Z".to_string());
        write_dynamic_pause_fixture(&app, vec![first_execution]);

        app.pause_dynamic_attempt_runtime_state(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
            "good-night",
            "attempt-001",
            PauseReason::ProcessInterrupted,
        )
        .unwrap();
        let mut resumed_execution = dynamic_pause_node("good-night", DynamicNodeStatus::Running);
        resumed_execution
            .begin_runtime_execution("execution-b", "2026-06-16T00:00:03Z".to_string());
        write_dynamic_pause_fixture(&app, vec![resumed_execution]);
        assert!(
            !app.pause_dynamic_attempt_runtime_state_if_active_execution(
                "task-001",
                "run-001",
                "round-001",
                "ai-dynamic",
                "attempt-001",
                "good-night",
                "execution-a",
                PauseReason::RuntimeAbnormal,
            )
            .unwrap()
        );

        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        let graph: DynamicGraphState = read_json(&app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        ))
        .unwrap();
        assert_eq!(run.status, RunStatus::Running);
        assert_eq!(run.pause_reason, None);
        assert_eq!(graph.run.status, DynamicRunStatus::Running);
        assert_eq!(graph.run.pause_reason, None);
        assert_eq!(graph.nodes[0].status, DynamicNodeStatus::Running);
        assert_eq!(
            graph.nodes[0].runtime_execution_id.as_deref(),
            Some("execution-b")
        );
    }

    #[test]
    fn dynamic_continue_failure_reclaims_rearmed_leaf_state() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let app = dynamic_pause_test_app(&temp);
        let mut rearmed = dynamic_pause_node("good-night", DynamicNodeStatus::Ready);
        rearmed.begin_runtime_execution("execution-a", "2026-06-16T00:00:02Z".to_string());
        write_dynamic_pause_fixture(&app, vec![rearmed]);

        assert!(
            app.pause_dynamic_attempt_runtime_state_if_active_execution(
                "task-001",
                "run-001",
                "round-001",
                "ai-dynamic",
                "attempt-001",
                "good-night",
                "execution-a",
                PauseReason::RuntimeAbnormal,
            )
            .unwrap()
        );

        let run: RunState = read_json(&app.paths.run_file("task-001", "run-001")).unwrap();
        let graph: DynamicGraphState = read_json(&app.paths.dynamic_graph_file(
            "task-001",
            "run-001",
            "round-001",
            "ai-dynamic",
            "attempt-001",
        ))
        .unwrap();
        assert_eq!(run.status, RunStatus::Paused);
        assert_eq!(run.pause_reason, Some(PauseReason::RuntimeAbnormal));
        assert_eq!(graph.run.status, DynamicRunStatus::Paused);
        assert_eq!(graph.run.pause_reason, Some(PauseReason::RuntimeAbnormal));
        assert_eq!(graph.nodes[0].status, DynamicNodeStatus::Paused);
        assert_eq!(
            graph.nodes[0].pause_reason,
            Some(PauseReason::RuntimeAbnormal)
        );
    }

    #[test]
    fn cancel_all_active_acp_attempts_also_cancels_follow_up_session_on_completed_run() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = test_app(repo_root);
        let task_id = "task-001";
        let run_id = "run-001";
        let round_id = "round-001";
        let node_id = "plan";
        let attempt_id = "attempt-001";

        write_json(&app.paths.task_file(task_id), &TaskState::new(task_id)).unwrap();
        write_json(
            &app.paths.run_file(task_id, run_id),
            &RunState {
                connection_specs: Vec::new(),
                version: VERSION.to_string(),
                id: run_id.to_string(),
                task_id: task_id.to_string(),
                task_uuid: None,
                status: RunStatus::Completed,
                outcome: Some(crate::domain::RunOutcome::Success),
                started_at: "2026-06-28T00:00:00Z".to_string(),
                updated_at: "2026-06-28T00:00:01Z".to_string(),
                workflow_snapshot: "workflow.snapshot.json".to_string(),
                current_round: Some(round_id.to_string()),
                current_node: Some(node_id.to_string()),
                current_attempt: Some(attempt_id.to_string()),
                new_rounds_opened: 0,
                pause_reason: None,
                uuid: None,
                rerun: None,
                last_executed_node: None,
                worktree: None,
                execution: Default::default(),
            },
        )
        .unwrap();
        write_json(
            &app.paths.round_file(task_id, run_id, round_id),
            &RoundState {
                version: VERSION.to_string(),
                id: round_id.to_string(),
                run_id: run_id.to_string(),
                index: 1,
                status: RunStatus::Completed,
                outcome: Some(crate::domain::RunOutcome::Success),
                trigger: RoundTrigger::Initial,
                started_at: "2026-06-28T00:00:00Z".to_string(),
                trace: Vec::new(),
                uuid: None,
            },
        )
        .unwrap();
        write_json(
            &app.paths
                .node_file(task_id, run_id, round_id, node_id, attempt_id),
            &NodeState {
                version: VERSION.to_string(),
                acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
                node_id: node_id.to_string(),
                node_type: NodeType::Worker,
                run_id: run_id.to_string(),
                round_id: round_id.to_string(),
                attempt_id: attempt_id.to_string(),
                status: RunStatus::Completed,
                outcome: Some(NodeOutcome::Success),
                started_at: "2026-06-28T00:00:00Z".to_string(),
                finished_at: Some("2026-06-28T00:00:01Z".to_string()),
                manual_check_pending: false,
                runtime_execution_id: None,
                resolved_config: Default::default(),
                uuid: None,
            },
        )
        .unwrap();
        let attempt_dir = app
            .paths
            .attempt_dir(task_id, run_id, round_id, node_id, attempt_id);
        std::fs::create_dir_all(attempt_dir.as_std_path()).unwrap();
        write_json(
            &attempt_dir.join("acp.snapshot.json"),
            &serde_json::json!({
                "sessionId": "session-follow-up",
                "availability": "established",
                "latestTurnStatus": "none"
            }),
        )
        .unwrap();
        write_json(
            &pending_elicitation_file(&attempt_dir, "elicit-001"),
            &pending_elicitation_state(
                "elicit-001",
                "turn-1",
                "prompt-turn-1",
                serde_json::json!(1),
                serde_json::from_value(serde_json::json!({
                    "mode": "form",
                    "sessionId": "session-test",
                    "message": "继续吗",
                    "requestedSchema": { "type": "object", "properties": {} }
                }))
                .unwrap(),
                "1Z".to_string(),
            ),
        )
        .unwrap();

        app.cancel_all_active_acp_attempts_best_effort();

        let session: serde_json::Value = read_json(&attempt_dir.join("acp.snapshot.json")).unwrap();
        assert_eq!(
            session
                .get("latestTurnStatus")
                .and_then(|value| value.as_str()),
            Some("cancelled")
        );
        assert!(
            attempt_dir
                .join("acp.elicitation-response.elicit-001.json")
                .exists()
        );
    }

    /// 写一个可被 round/node/attempt 列表发现、且带活动 ACP 会话（snapshot latestTurnStatus=none）
    /// 的 attempt fixture（run 级定点取消测试用）。
    fn seed_attempt_with_active_session(
        app: &App,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) {
        write_json(&app.paths.task_file(task_id), &TaskState::new(task_id)).unwrap();
        write_json(
            &app.paths.run_file(task_id, run_id),
            &RunState {
                connection_specs: Vec::new(),
                version: VERSION.to_string(),
                id: run_id.to_string(),
                task_id: task_id.to_string(),
                task_uuid: None,
                status: RunStatus::Running,
                outcome: None,
                started_at: "2026-09-03T00:00:00Z".to_string(),
                updated_at: "2026-09-03T00:00:00Z".to_string(),
                workflow_snapshot: "workflow.snapshot.json".to_string(),
                current_round: Some(round_id.to_string()),
                current_node: Some(node_id.to_string()),
                current_attempt: Some(attempt_id.to_string()),
                new_rounds_opened: 0,
                pause_reason: None,
                uuid: None,
                rerun: None,
                last_executed_node: None,
                worktree: None,
                execution: Default::default(),
            },
        )
        .unwrap();
        write_json(
            &app.paths.round_file(task_id, run_id, round_id),
            &RoundState {
                version: VERSION.to_string(),
                id: round_id.to_string(),
                run_id: run_id.to_string(),
                index: 1,
                status: RunStatus::Running,
                outcome: None,
                trigger: RoundTrigger::Initial,
                started_at: "2026-09-03T00:00:00Z".to_string(),
                trace: Vec::new(),
                uuid: None,
            },
        )
        .unwrap();
        write_json(
            &app.paths
                .node_file(task_id, run_id, round_id, node_id, attempt_id),
            &NodeState {
                version: VERSION.to_string(),
                acp_storage_schema_version: crate::runtime::CURRENT_ACP_STORAGE_SCHEMA_VERSION,
                node_id: node_id.to_string(),
                node_type: NodeType::Worker,
                run_id: run_id.to_string(),
                round_id: round_id.to_string(),
                attempt_id: attempt_id.to_string(),
                status: RunStatus::Running,
                outcome: None,
                started_at: "2026-09-03T00:00:00Z".to_string(),
                finished_at: None,
                manual_check_pending: false,
                runtime_execution_id: None,
                resolved_config: Default::default(),
                uuid: None,
            },
        )
        .unwrap();
        let attempt_dir = app
            .paths
            .attempt_dir(task_id, run_id, round_id, node_id, attempt_id);
        write_json(
            &attempt_dir.join("acp.snapshot.json"),
            &serde_json::json!({
                "sessionId": format!("session-{task_id}-{run_id}"),
                "availability": "established",
                "latestTurnStatus": "none"
            }),
        )
        .unwrap();
    }

    /// 读 attempt 的 snapshot latestTurnStatus（断言被取消 / 未被触碰）。
    fn attempt_turn_status(
        app: &App,
        task_id: &str,
        run_id: &str,
        round_id: &str,
        node_id: &str,
        attempt_id: &str,
    ) -> String {
        let snapshot: serde_json::Value = read_json(
            &app.paths
                .attempt_dir(task_id, run_id, round_id, node_id, attempt_id)
                .join("acp.snapshot.json"),
        )
        .unwrap();
        snapshot
            .get("latestTurnStatus")
            .and_then(|value| value.as_str())
            .unwrap()
            .to_string()
    }

    /// run 级定点取消（PR review P1-1 回归）：只取消目标 run 的活动 ACP 会话，
    /// 同任务其他 run、同工作区其他任务的会话不受影响。
    #[test]
    fn cancel_active_acp_attempts_for_run_scopes_to_target_run_only() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = test_app(repo_root);

        // 同工作区三个活动会话：目标 run、同任务另一 run、另一任务。
        seed_attempt_with_active_session(&app, "task-A", "run-1", "round-1", "plan", "attempt-1");
        seed_attempt_with_active_session(&app, "task-A", "run-2", "round-1", "plan", "attempt-1");
        seed_attempt_with_active_session(&app, "task-B", "run-1", "round-1", "plan", "attempt-1");

        app.cancel_active_acp_attempts_for_run_best_effort("task-A", "run-1");

        // 目标 run 的会话被取消。
        assert_eq!(
            attempt_turn_status(&app, "task-A", "run-1", "round-1", "plan", "attempt-1"),
            "cancelled"
        );
        // 同任务其他 run / 其他任务的会话保持原状（不被 task 级收尾波及）。
        assert_eq!(
            attempt_turn_status(&app, "task-A", "run-2", "round-1", "plan", "attempt-1"),
            "none"
        );
        assert_eq!(
            attempt_turn_status(&app, "task-B", "run-1", "round-1", "plan", "attempt-1"),
            "none"
        );
    }

    #[test]
    fn runtime_control_only_metadata_is_not_an_active_acp_session() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo_root.as_std_path()).unwrap();
        let app = test_app(repo_root);
        let attempt_dir = app.paths.attempt_dir(
            "task-001",
            "run-001",
            "round-001",
            "node-001",
            "attempt-001",
        );
        write_json(
            &attempt_dir.join("acp.snapshot.json"),
            &serde_json::json!({
                "availability": "established",
                "latestTurnStatus": "none",
                "runtimeControl": {
                    "currentMode": "non-runtime-controlled",
                    "transitionId": "runtime-control-test",
                    "transitionCause": "runtime-interrupted",
                    "changedAt": "1Z"
                }
            }),
        )
        .unwrap();

        assert!(!app.attempt_has_active_acp_session(&attempt_dir));
    }

    #[test]
    fn runtime_log_tail_reads_only_last_requested_lines() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        std::fs::create_dir_all(app.paths.logs_dir().as_std_path()).unwrap();
        std::fs::write(
            app.paths.runtime_log_file().as_std_path(),
            (1..=1000)
                .map(|n| format!("line-{n}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let tail = app.runtime_log_tail_show(3).unwrap().unwrap();
        assert_eq!(tail, "line-998\nline-999\nline-1000");
    }

    #[test]
    fn touch_runtime_log_creates_file_before_first_event() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        touch_log_file_best_effort(&app.paths);

        assert!(app.paths.runtime_log_file().as_std_path().exists());
    }

    #[test]
    fn commit_source_marker_is_opt_in_and_persists_without_replacing_other_preferences() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(root);
        let mut legacy = serde_json::to_value(SettingsConfig::default()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("commitSourceMarkerEnabled");
        legacy["desktopLanguage"] = serde_json::json!(DesktopLanguage::En);
        crate::storage::write_json(&app.paths.user_settings_file(), &legacy).unwrap();
        assert!(!app.commit_source_marker_enabled().unwrap());
        for enabled in [true, false] {
            app.set_commit_source_marker_enabled(enabled).unwrap();
            assert_eq!(app.commit_source_marker_enabled().unwrap(), enabled);
            assert_eq!(
                app.load_settings().unwrap().desktop_language,
                Some(DesktopLanguage::En)
            );
        }
    }

    #[test]
    fn desktop_preferences_persisted_to_settings() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root.clone());
        let mut personalization = PersonalizationPreference::default();
        personalization.typography.ui.font_stack = FontStackPreference::Custom {
            families: vec!["Microsoft YaHei UI".to_string()],
        };
        personalization.typography.ui.font_size = FontSizePreference::Custom { px: 16 };
        personalization.typography.editor.font_stack = FontStackPreference::Custom {
            families: vec!["Fira Code".to_string()],
        };
        personalization.typography.editor.font_size = FontSizePreference::Custom { px: 13 };
        app.set_user_desktop_preferences(
            AppearancePreference {
                schema_version: 2,
                theme_id: "builtin.tech-neutral".to_string(),
                color_scheme: ColorSchemePreference::Dark,
                visual_quality_by_theme: BTreeMap::new(),
            },
            personalization.clone(),
            DesktopLanguage::En,
            true,
            true,
            crate::config::BrowserPreferences::default(),
        )
        .unwrap();

        let settings = app.load_settings().unwrap();
        let appearance = settings.appearance.expect("appearance should persist");
        assert_eq!(appearance.theme_id, "builtin.tech-neutral");
        assert_eq!(appearance.color_scheme, ColorSchemePreference::Dark);
        assert!(appearance.visual_quality_by_theme.is_empty());
        assert_eq!(settings.desktop_language, Some(DesktopLanguage::En));
        assert_eq!(settings.personalization, Some(personalization));
        assert_eq!(settings.use_local_claude, Some(true));
        assert!(matches!(settings.log_level, Some(RuntimeLogLevel::Debug)));

        let state = app.load_state().unwrap();
        assert!(state.desktop_updater_last_checked_at.is_none());
        assert!(state.desktop_available_update.is_none());
    }

    #[test]
    fn updater_state_persisted_to_state_json() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root.clone());
        app.set_user_desktop_updater_last_checked_at(Some("2026-05-27 10:00:00".to_string()))
            .unwrap();
        let badges = DesktopUpdateBadgeState {
            settings_entry_seen_version: Some("0.3.1".to_string()),
            settings_advanced_seen_version: None,
        };
        app.set_user_desktop_update_badges(badges).unwrap();

        let state = app.load_state().unwrap();
        assert_eq!(
            state.desktop_updater_last_checked_at.as_deref(),
            Some("2026-05-27 10:00:00")
        );
        assert_eq!(
            state
                .desktop_update_badges
                .settings_entry_seen_version
                .as_deref(),
            Some("0.3.1")
        );
    }

    #[test]
    fn workspace_selection_only_updates_legacy_recent_list() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root.clone());
        app.record_user_recent_desktop_workspace("D:/Projects/MyRepo")
            .unwrap();

        let state = app.load_state().unwrap();
        assert!(
            state
                .recent_desktop_workspaces
                .contains(&"D:/Projects/MyRepo".to_string())
        );
    }

    #[test]
    fn recent_workspaces_deduplicated_and_truncated() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root.clone());
        app.record_user_recent_desktop_workspace("D:/Projects/A")
            .unwrap();
        app.record_user_recent_desktop_workspace("D:/Projects/B")
            .unwrap();
        app.record_user_recent_desktop_workspace("D:/Projects/A")
            .unwrap();

        let state = app.load_state().unwrap();
        // A should be at position 0 (most recent), B at position 1, no duplicates
        assert_eq!(state.recent_desktop_workspaces.len(), 2);
        assert_eq!(state.recent_desktop_workspaces[0], "D:/Projects/A");
        assert_eq!(state.recent_desktop_workspaces[1], "D:/Projects/B");
    }

    #[test]
    fn recent_workspace_can_be_removed_without_switching_workspace() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root.clone());
        app.record_user_recent_desktop_workspace("D:/Projects/A")
            .unwrap();
        app.record_user_recent_desktop_workspace("D:/Projects/B")
            .unwrap();

        let state = app
            .remove_user_recent_desktop_workspace("D:/Projects/A")
            .unwrap();

        assert_eq!(state.recent_desktop_workspaces, vec!["D:/Projects/B"]);
    }

    #[test]
    fn recent_workspaces_truncated_at_eight() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root.clone());
        for i in 0..10 {
            app.record_user_recent_desktop_workspace(&format!("D:/Projects/Repo{i}"))
                .unwrap();
        }

        let state = app.load_state().unwrap();
        assert_eq!(state.recent_desktop_workspaces.len(), 8);
        assert_eq!(state.recent_desktop_workspaces[0], "D:/Projects/Repo9");
    }
    #[test]
    fn default_workflow_interview_node_requires_manual_check() {
        let paths =
            crate::storage::GoldBandPaths::new(Utf8PathBuf::from("/tmp/interview-default-success"));
        let profiles = super::ensure_default_user_profiles(&paths).unwrap();
        let workflow = super::default_workflow_dsl(&profiles, DesktopLanguage::ZhCn);

        let interview = workflow
            .nodes
            .iter()
            .find_map(|node| match node {
                NodeDsl::Worker(worker) if worker.id == "interview" => Some(worker),
                _ => None,
            })
            .expect("default workflow contains an interview node");
        let interview_node = NodeDsl::Worker(interview.clone());

        // 采访节点不使用 AI 输出验证，产出 interview-spec.md 后等待用户人工判定。
        assert!(
            interview_node.manual_check_enabled(),
            "interview node must require manual check"
        );
        assert!(
            interview.output.is_none() && interview.success_condition.is_none(),
            "interview node must declare no output contract or success condition"
        );
    }

    // ── with_state：原子 StateConfig RMW（state-integrity §6 最小临界区 + §9 回归验收）──────────

    fn completed_entry(remote: &str) -> RemoteCompletedTask {
        RemoteCompletedTask {
            remote_task_id: remote.into(),
            local_task_id: format!("task-{remote}"),
            local_run_id: format!("run-{remote}"),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            issue_ref: None,
            kind: None,
            status: "completed".into(),
            title: format!("title-{remote}"),
            completed_at: "2026-08-13T00:00:00Z".into(),
            dpms_required: false,
            dpms_story_id: None,
        }
    }

    #[test]
    fn with_state_persists_mutation_and_reports_dirty() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);

        let persisted = app
            .with_state(|state| {
                state.remote_completed_tasks.push(completed_entry("rt-1"));
                (true, state.remote_completed_tasks.len())
            })
            .unwrap();

        assert_eq!(persisted, 1, "dirty=true → 修改落盘并带回当前条目数");
        let state = app.load_state().unwrap();
        assert_eq!(state.remote_completed_tasks.len(), 1);
        assert_eq!(state.remote_completed_tasks[0].remote_task_id, "rt-1");
    }

    #[test]
    fn with_state_skips_save_when_not_dirty_and_reports_clean() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        // 先落一条种子。
        app.with_state(|state| {
            state
                .remote_completed_tasks
                .push(completed_entry("rt-seed"));
            (true, ())
        })
        .unwrap();

        // 未改不存（dirty=false）→ 磁盘上种子仍在，未被空 RMW 覆盖/清空。
        app.with_state(|_| (false, ())).unwrap();

        let state = app.load_state().unwrap();
        assert_eq!(
            state.remote_completed_tasks.len(),
            1,
            "未 dirty 的 with_state 不应清空或覆盖既有状态"
        );
        assert_eq!(state.remote_completed_tasks[0].remote_task_id, "rt-seed");
    }

    #[test]
    fn with_state_reads_current_disk_state() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let app = test_app(repo_root);
        let mut seed = StateConfig::default();
        seed.remote_completed_tasks.push(completed_entry("rt-seed"));
        app.save_state(&seed).unwrap();

        let mut seen = None;
        app.with_state(|state| {
            seen = state
                .remote_completed_tasks
                .first()
                .map(|c| c.remote_task_id.clone());
            (false, ())
        })
        .unwrap();

        assert_eq!(
            seen.as_deref(),
            Some("rt-seed"),
            "with_state 应加载磁盘当前状态"
        );
    }

    /// 并发 RMW 不丢失写入（lost-update 回归）：N 个线程各 with_state 追加一条唯一条目，
    /// 串行锁保证每条都落盘。无锁时多线程 load v0→push→save 会相互覆盖，最终条目数远小于 N。
    #[test]
    fn with_state_serializes_concurrent_rmw_no_lost_update() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        set_test_home(&repo_root);
        // 主线程 App：初始化 home + state 文件，并在 join 后校验最终条目数。
        let verifier = App::with_config_and_path_config(
            repo_root.clone(),
            RuntimeConfig::default(),
            test_path_config(),
        );
        verifier.with_state(|_| (false, ())).unwrap(); // 确保 state 文件存在

        const N: usize = 32;
        let repo_root_arc = Arc::new(repo_root);
        let handles: Vec<_> = (0..N)
            .map(|i| {
                let repo_root = Arc::clone(&repo_root_arc);
                std::thread::spawn(move || {
                    let app = App::with_config_and_path_config(
                        (*repo_root).clone(),
                        RuntimeConfig::default(),
                        test_path_config(),
                    );
                    app.with_state(|state| {
                        state
                            .remote_completed_tasks
                            .push(completed_entry(&format!("rt-{i}")));
                        (true, ())
                    })
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let final_state = verifier.load_state().unwrap();
        assert_eq!(
            final_state.remote_completed_tasks.len(),
            N,
            "并发 RMW 不应丢失任何写入（lost-update）"
        );
    }

    /// 锁身份回归：不同 repo_root 的 App 共享同一份全局 user_state_file 时，
    /// 并发 RMW 也必须串行。旧实现按 repo_root 分片加锁，跨 repo 写同一份
    /// state.json 会落入不同分片而相互覆盖；锁身份必须取自 state 文件路径本身。
    #[test]
    fn with_state_locks_by_state_file_across_repo_roots() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let home_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        set_test_home(&home_root);
        let verifier = App::with_config_and_path_config(
            home_root.clone(),
            RuntimeConfig::default(),
            test_path_config(),
        );
        verifier.with_state(|_| (false, ())).unwrap(); // 确保 state 文件存在

        const N: usize = 32;
        let home_arc = Arc::new(home_root);
        let handles: Vec<_> = (0..N)
            .map(|i| {
                let home_root = Arc::clone(&home_arc);
                std::thread::spawn(move || {
                    // 每个 writer 持有不同的 repo_root（模拟不同工作区），
                    // 但共享同一 test home → 同一份 user_state_file。
                    let repo_root = (*home_root).join(format!("ws-{i}"));
                    let app = App::with_config_and_path_config(
                        repo_root,
                        RuntimeConfig::default(),
                        test_path_config(),
                    );
                    app.with_state(|state| {
                        state
                            .remote_completed_tasks
                            .push(completed_entry(&format!("rt-{i}")));
                        (true, ())
                    })
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let final_state = verifier.load_state().unwrap();
        assert_eq!(
            final_state.remote_completed_tasks.len(),
            N,
            "跨 repo_root 写同一份 state.json 不应丢失更新（锁身份 = state 文件路径）"
        );
    }

    /// 真实新旧写者并发回归：Multica 后台 with_state 写入与已迁移的
    /// 偏好/recent-workspace 写入（原裸 load→save 路径）并发时互不覆盖。
    #[test]
    fn with_state_mixes_remote_source_and_user_preference_writers_no_lost_update() {
        let _guard = env_guard();
        let temp = tempdir().unwrap();
        let repo_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        set_test_home(&repo_root);
        let verifier = App::with_config_and_path_config(
            repo_root.clone(),
            RuntimeConfig::default(),
            test_path_config(),
        );
        verifier.with_state(|_| (false, ())).unwrap(); // 确保 state 文件存在

        const N: usize = 8; // recent 列表上限为 8，N 取 8 使断言无截断干扰
        let remote_source_writer = {
            let repo_root = repo_root.clone();
            std::thread::spawn(move || {
                let app = App::with_config_and_path_config(
                    repo_root,
                    RuntimeConfig::default(),
                    test_path_config(),
                );
                for i in 0..N {
                    app.with_state(|state| {
                        state
                            .remote_completed_tasks
                            .push(completed_entry(&format!("rt-{i}")));
                        (true, ())
                    })
                    .unwrap();
                }
            })
        };
        let preference_writer = {
            let repo_root = repo_root.clone();
            std::thread::spawn(move || {
                let app = App::with_config_and_path_config(
                    repo_root,
                    RuntimeConfig::default(),
                    test_path_config(),
                );
                for i in 0..N {
                    app.record_user_recent_desktop_workspace(&format!("D:/Projects/Repo{i}"))
                        .unwrap();
                }
            })
        };
        remote_source_writer.join().unwrap();
        preference_writer.join().unwrap();

        let final_state = verifier.load_state().unwrap();
        assert_eq!(
            final_state.remote_completed_tasks.len(),
            N,
            "Multica 后台写入不应被偏好写入覆盖"
        );
        assert_eq!(
            final_state.recent_desktop_workspaces.len(),
            N,
            "偏好写入不应被 Multica 后台写入覆盖"
        );
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TaskDeletionError {
    #[error("conversation.task-not-found")]
    NotFound,
    #[error("conversation.task-running")]
    Running,
}
