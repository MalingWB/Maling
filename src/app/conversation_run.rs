//! Conversation task creation authority.
//!
//! Turning a conversation request into a persisted task (workflow, authoring
//! metadata, AUTO config, prompt input, attachments) and a prepared run is one
//! domain operation. Desktop, scheduler, multica and the headless CLI all map
//! their own input DTOs onto [`CreateConversationTaskCommand`] instead of
//! re-implementing the persistence steps.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow, ensure};
use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

use super::orchestrator::run_prepared_run_foreground;
use super::{App, CreateTaskInput, DEFAULT_WORKFLOW_TEMPLATE_ID, apply_optional_entry_preference};
use crate::config::{ConversationAutoConfig, ConversationDirectConfig, ConversationRunMode};
use crate::dsl::{WorkflowDsl, workflow_requires_branch_workspaces};
use crate::git::{GitRepositoryService, GitSourceControlService};
use crate::provider::{
    PromptWorkspaceFileRef, TaskPromptInput, UserPromptQuote, UserPromptRole,
    conversation_prompt_has_payload,
};
use crate::runtime::RunState;
use crate::storage::{read_json, write_json};
use crate::workflow_model_binding::{
    TaskAuthoringWorkflow, WorkflowModelBindings, migrate_authoring_workflow,
};

/// Persisted schema version of `authoring/conversation.json`.
pub const CONVERSATION_METADATA_VERSION: &str = "3";
/// Origin recorded for conversations created from the desktop UI.
pub const CONVERSATION_SOURCE_DESKTOP: &str = "conversation-ui";
/// Origin recorded for conversations created by the headless CLI.
pub const CONVERSATION_SOURCE_CLI: &str = "cli";
const CONVERSATION_DEFAULT_TITLE: &str = "New Task";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConversationWorkLocation {
    #[default]
    Main,
    Worktree,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationAgentIdentity {
    pub agent_type: String,
    pub display_name: String,
    pub icon_key: String,
}

/// Canonical conversation authoring metadata (`authoring/conversation.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMetadata {
    /// Direct background retention preference; independent of sidebar ordering.
    #[serde(default)]
    pub resident: bool,
    pub version: String,
    pub source: String,
    pub run_mode: String,
    pub workflow_template_id: Option<String>,
    pub include_optional_entry: Option<bool>,
    pub direct_config: Option<ConversationDirectConfig>,
    pub agent_identity: Option<ConversationAgentIdentity>,
    pub title_auto_generated: bool,
    pub initial_attachment_names: Option<Vec<String>>,
    #[serde(default)]
    pub initial_workspace_files: Vec<PromptWorkspaceFileRef>,
    pub created_at: String,
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub work_location: ConversationWorkLocation,
    #[serde(default)]
    pub scheduled_task_id: Option<String>,
    #[serde(default)]
    pub scheduled_content_fingerprint: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{code}: {msg}")]
pub struct ConversationResidencyError {
    pub code: &'static str,
    pub msg: &'static str,
}

impl App {
    pub fn set_conversation_resident(&self, task_id: &str, resident: bool) -> Result<()> {
        self.task_show(task_id)?;
        let path = self
            .paths
            .task_dir(task_id)
            .join("authoring/conversation.json");
        crate::storage::with_file_lock(&path, || {
            let mut metadata: ConversationMetadata = read_json(&path)?;
            if metadata.run_mode != "direct" {
                return Err(ConversationResidencyError {
                    code: "conversation.residency-direct-only",
                    msg: "residency requires a Direct conversation",
                }
                .into());
            }
            metadata.resident = resident;
            write_json(&path, &metadata)?;
            crate::acp::client::set_direct_session_resident(
                &self.paths.project_id,
                task_id,
                resident,
            );
            Ok(())
        })
    }
}

/// Write command for creating a conversation task (and optionally its run).
#[derive(Debug, Clone)]
pub struct CreateConversationTaskCommand {
    pub source: &'static str,
    pub content: String,
    pub run_mode: ConversationRunMode,
    pub workflow_template_id: Option<String>,
    pub include_optional_entry: Option<bool>,
    pub direct_config: Option<ConversationDirectConfig>,
    pub auto_config: Option<ConversationAutoConfig>,
    pub workflow_authoring: Option<TaskAuthoringWorkflow>,
    pub attachment_paths: Vec<String>,
    pub work_location: ConversationWorkLocation,
    pub selected_branch: Option<String>,
    pub scheduled_task_id: Option<String>,
    pub scheduled_content_fingerprint: Option<String>,
    pub role: Option<UserPromptRole>,
    pub workspace_files: Vec<PromptWorkspaceFileRef>,
    pub quotes: Vec<UserPromptQuote>,
    /// 首条 prompt 的隐式隐藏区段（远程任务上下文等）：仅首次执行（SessionMode::New）
    /// 加载并随首条 prompt 下发；续跑/追问不重放。
    pub first_prompt_hidden_sections: Option<Vec<crate::provider::PromptHiddenSection>>,
    /// Pre-attached server connection ids (home composer 阶段4). Resolved onto
    /// the accepted run BEFORE the background first turn launches — a
    /// post-launch bind races the first turn's run-state read and loses.
    pub connection_ids: Vec<String>,
    /// 工作流铸造（入口 A）：源会话 task id。置位时任务标记 origin=Forge、
    /// 角色固定为 workflow-forge、源会话材料作为隐藏区段注入（G5 预算）。
    pub forge_source_task_id: Option<String>,
    /// 入口 A 的可见会话分支及可选的助手回复定位。
    /// 与 composer 预填摘要共用同一定位，隐藏材料与用户看到的范围一致。
    pub forge_source_session: Option<crate::app::forge_service::ForgeSourceSession>,
    /// 工作流铸造（入口 B/C）：素材清单（skill、plugin command、plugin agent）。
    /// 语义同上（素材正文作为隐藏区段注入）；与 forge_source_task_id 互斥。
    pub forge_source_items: Option<Vec<crate::app::forge_service::ForgeSourceItem>>,
    /// 对话式修改（方案 §5.9）：既有模板 id。反投影为 Spec 作为会话初始
    /// 存档基线；与入口 A/B 互斥。
    pub forge_source_template_id: Option<String>,
}

impl CreateConversationTaskCommand {
    pub fn new(source: &'static str, content: String, run_mode: ConversationRunMode) -> Self {
        Self {
            source,
            content,
            run_mode,
            workflow_template_id: None,
            include_optional_entry: None,
            direct_config: None,
            auto_config: None,
            workflow_authoring: None,
            attachment_paths: Vec::new(),
            work_location: ConversationWorkLocation::Main,
            selected_branch: None,
            scheduled_task_id: None,
            scheduled_content_fingerprint: None,
            role: None,
            workspace_files: Vec::new(),
            quotes: Vec::new(),
            first_prompt_hidden_sections: None,
            connection_ids: Vec::new(),
            forge_source_task_id: None,
            forge_source_session: None,
            forge_source_items: None,
            forge_source_template_id: None,
        }
    }
}

/// How a created conversation run is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationRunLaunch {
    /// Return immediately; the run continues on a background thread.
    Background,
    /// Drive on the calling thread until the run completes or pauses.
    Foreground,
}

#[derive(Debug, Clone)]
pub struct CreatedConversationRun {
    pub task_id: String,
    pub task_uuid: Option<String>,
    pub title: String,
    pub run: RunState,
}

/// A created task that is rolled back (task directory removed) unless the
/// caller accepts it after the dependent run was successfully prepared.
pub struct PreparedConversationTask {
    task_id: String,
    task_uuid: Option<String>,
    title: String,
    task_dir: Utf8PathBuf,
    armed: bool,
}

impl PreparedConversationTask {
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub fn task_uuid(&self) -> Option<&str> {
        self.task_uuid.as_deref()
    }

    pub fn accept(mut self) -> (String, Option<String>, String) {
        self.armed = false;
        (
            std::mem::take(&mut self.task_id),
            self.task_uuid.take(),
            std::mem::take(&mut self.title),
        )
    }
}

impl Drop for PreparedConversationTask {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let rollback = || fs::remove_dir_all(&self.task_dir);
        let result = rollback();
        #[cfg(windows)]
        let result = result.or_else(|err| {
            if err.kind() != std::io::ErrorKind::PermissionDenied {
                return Err(err);
            }
            super::forge_service::ForgeMaterial::prepare_rollback(&self.task_dir)?;
            rollback()
        });
        if let Err(error) = result {
            tracing::warn!(%error, task_id = %self.task_id, "conversation rollback failed");
        }
    }
}

pub fn conversation_auto_title(content: &str, max_chars: usize) -> String {
    if content.is_empty() {
        return CONVERSATION_DEFAULT_TITLE.to_string();
    }
    crate::acp::commands::inline_skill_label_text(content.lines().next().unwrap_or(""))
        .chars()
        .take(max_chars.max(1))
        .collect()
}

impl App {
    pub fn conversation_agent_identity(
        &self,
        agent_type: &str,
    ) -> Option<ConversationAgentIdentity> {
        let (_, config) = self.managed_agent(agent_type).ok()?;
        Some(ConversationAgentIdentity {
            agent_type: agent_type.to_string(),
            display_name: config.adapter.display_name.clone(),
            icon_key: config.icon.clone(),
        })
    }

    /// Creates the task and all conversation authoring state. The returned
    /// guard removes the task again unless the caller accepts it.
    pub fn prepare_conversation_task(
        &self,
        command: &CreateConversationTaskCommand,
    ) -> Result<PreparedConversationTask> {
        ensure!(
            conversation_prompt_has_payload(
                &command.content,
                command.attachment_paths.len(),
                command.role.as_ref(),
                command.workspace_files.len(),
            ),
            "conversation payload cannot be empty"
        );
        // 工作流铸造（入口 A/B/C）：固定 Direct 模式、固定 workflow-forge 角色、
        // 源材料注入首条 prompt 的隐藏区段（G5 预算内），任务标记 origin=Forge。
        // A（源会话）、B/C（素材清单）、对话式修改（模板反投影）三者互斥。
        // 之后每条消息的基线 Spec 由 `forge_invocation_baseline` 在装配 invocation 时注入。
        let mut forge_baseline = None;
        let mut forge_material = None;
        let mut forge_items = None;
        let forge_origin = if let Some(source_task_id) = command.forge_source_task_id.as_deref() {
            ensure!(
                command.run_mode == ConversationRunMode::Direct,
                "forge conversation requires direct run mode"
            );
            ensure!(
                command.forge_source_items.is_none() && command.forge_source_template_id.is_none(),
                "forge sources are mutually exclusive"
            );
            forge_material = Some(
                self.forge_source_material(source_task_id, command.forge_source_session.as_ref())?
                    .hidden_section,
            );
            Some(crate::runtime::TaskOrigin::Forge)
        } else if let Some(items) = command.forge_source_items.as_deref() {
            ensure!(
                command.run_mode == ConversationRunMode::Direct,
                "forge conversation requires direct run mode"
            );
            ensure!(
                !items.is_empty() && command.forge_source_template_id.is_none(),
                "forge source items cannot be empty"
            );
            forge_items = Some(self.resolve_forge_material(items)?);
            Some(crate::runtime::TaskOrigin::Forge)
        } else if let Some(template_id) = command.forge_source_template_id.as_deref() {
            // 对话式修改（方案 §5.9）：既有模板反投影为 Spec 作为会话初始
            // 基线（存档在建 task 后落盘），修改后重编译走原链路。
            ensure!(
                command.run_mode == ConversationRunMode::Direct,
                "forge conversation requires direct run mode"
            );
            forge_baseline = Some(self.forge_project_source(template_id)?);
            Some(crate::runtime::TaskOrigin::Forge)
        } else {
            None
        };
        let mut command = command.clone();
        if forge_origin.is_some() {
            // Only the backend owns the authoring role and its output protocol. An incoming
            // role (even one claiming the built-in ID) is never a Forge author identity.
            command.role = Some(self.workflow_forge_role()?);
        }
        let title = conversation_auto_title(
            &command.content,
            self.config.conversation_auto_title_max_chars,
        );

        let (mut workflow, mut model_bindings, effective_include_optional_entry) =
            self.conversation_workflow(&command)?;
        migrate_authoring_workflow(&mut workflow, &mut model_bindings, None)?;

        // Git is an authoritative prerequisite for Auto and every workflow that
        // directly contains AI-DYNAMIC. Check before creating either the task or run.
        if workflow_requires_branch_workspaces(&workflow)
            || command.work_location == ConversationWorkLocation::Worktree
        {
            GitRepositoryService::default().require_worktree(&self.paths.repo_root)?;
        }

        let summary = self.create_conversation_task_from_payload_with_bindings(
            CreateTaskInput {
                title: Some(title.clone()),
                description: None,
                requirement_file_name: None,
                requirement_content: command.content.clone(),
                workflow: workflow.clone(),
                workflow_template_id: command.workflow_template_id.clone(),
                origin: forge_origin,
            },
            workflow,
            model_bindings,
        )?;
        let task_id = summary.task.id.clone();
        // 对话式修改：反投影 Spec 落为会话初始存档（首轮增量的合并基线,
        // 携带既有 profileId 等身份,重编译不产生重复角色）。
        let mut prepared = PreparedConversationTask {
            task_id: task_id.clone(),
            task_uuid: summary.task.uuid.clone().or_else(|| Some(task_id.clone())),
            title,
            task_dir: self.paths.task_dir(&task_id),
            armed: true,
        };

        if let Some((spec, source)) = forge_baseline {
            self.seed_forge_source(&task_id, spec, source)?;
            if let Some(projected) = self.task_show(&task_id)?.title {
                prepared.title = projected;
            }
        } else if forge_origin.is_some() {
            // Stage only the already verified send-time snapshot, outside the archive lock
            // and inside the unaccepted task's rollback boundary.
            let candidates = match forge_items.as_mut() {
                Some(material) => material.freeze_dependencies(&self.paths, &task_id)?,
                None => Vec::new(),
            };
            self.seed_forge_interview(&task_id, candidates)?;
        }
        let authoring_dir = self.paths.task_dir(&task_id).join("authoring");
        fs::create_dir_all(authoring_dir.as_std_path())?;
        if let Some(material) = forge_items {
            forge_material = Some(material.render(Some(&authoring_dir))?);
        }
        if let Some(section) = forge_material {
            command
                .first_prompt_hidden_sections
                .get_or_insert_with(Vec::new)
                .push(section);
        }
        let created_at = chrono::Utc::now().to_rfc3339();
        let metadata = ConversationMetadata {
            resident: false,
            version: CONVERSATION_METADATA_VERSION.to_string(),
            source: command.source.to_string(),
            run_mode: command.run_mode.as_str().to_string(),
            workflow_template_id: command.workflow_template_id.clone(),
            include_optional_entry: effective_include_optional_entry,
            direct_config: command.direct_config.clone(),
            agent_identity: command
                .direct_config
                .as_ref()
                .and_then(|config| self.conversation_agent_identity(&config.agent_type)),
            title_auto_generated: true,
            initial_attachment_names: Some(
                command
                    .attachment_paths
                    .iter()
                    .map(|path| {
                        Path::new(path)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("unknown")
                            .to_string()
                    })
                    .collect(),
            ),
            initial_workspace_files: command.workspace_files.clone(),
            created_at: created_at.clone(),
            last_activity_at: Some(created_at),
            work_location: command.work_location,
            scheduled_task_id: command.scheduled_task_id.clone(),
            scheduled_content_fingerprint: command.scheduled_content_fingerprint.clone(),
        };
        write_json(&authoring_dir.join("conversation.json"), &metadata)?;
        if command.run_mode == ConversationRunMode::Auto
            && let Some(config) = command.auto_config.as_ref()
        {
            let mut config = config.clone();
            config.active_template_id = None;
            config.active_template_name = None;
            write_json(&self.paths.task_auto_config_file(&task_id), &config)?;
        }
        let task_prompt_input = TaskPromptInput {
            inline_skills: crate::acp::commands::inline_skill_references(&command.content),
            quotes: command.quotes.clone(),
            role: command.role.clone(),
            workspace_files: command.workspace_files.clone(),
        };
        if !task_prompt_input.is_empty() {
            write_json(
                &self.paths.task_prompt_input_file(&task_id),
                &task_prompt_input,
            )?;
        }
        // 首条 prompt 的隐式隐藏区段落盘（multica 远程任务上下文等）：与 conversation.json 同级，
        // 由首次执行的 worker invocation 读取；追问/续跑不重放（改动四十八）。
        if let Some(sections) = command
            .first_prompt_hidden_sections
            .as_ref()
            .filter(|sections| !sections.is_empty())
        {
            write_json(
                &self.paths.first_prompt_hidden_sections_file(&task_id),
                sections,
            )?;
        }
        if !command.attachment_paths.is_empty() {
            let attach_dir = authoring_dir.join("inputs");
            fs::create_dir_all(attach_dir.as_std_path())?;
            for source in &command.attachment_paths {
                let source = Path::new(source);
                if let Some(name) = source.file_name().and_then(|name| name.to_str()) {
                    fs::copy(source, attach_dir.join(name))?;
                }
            }
        }
        self.record_task_activity_index(&task_id, &metadata.created_at);
        Ok(prepared)
    }

    /// Prepare both durable identities without starting a writer. Dropping the guards
    /// before acceptance rolls back their respective resources.
    pub fn prepare_conversation_run(
        &self,
        command: &CreateConversationTaskCommand,
    ) -> Result<(PreparedConversationTask, super::PreparedRun)> {
        let fork_point = if command.work_location == ConversationWorkLocation::Worktree {
            Some(
                GitSourceControlService::default().resolve_branch_fork_point(
                    &self.paths.repo_root,
                    command.selected_branch.as_deref(),
                )?,
            )
        } else {
            None
        };
        let prepared_task = self.prepare_conversation_task(command)?;
        let task_id = prepared_task.task_id().to_string();
        let auto_config = match command.run_mode {
            ConversationRunMode::Auto => command.auto_config.clone(),
            _ => None,
        };
        let mut prepared_run = match (auto_config, fork_point) {
            (Some(config), Some(fork_point)) => {
                self.prepare_auto_run_in_worktree_at(&task_id, config, fork_point.head_oid)?
            }
            (Some(config), None) => self.prepare_auto_run(&task_id, config)?,
            (None, Some(fork_point)) => {
                self.prepare_run_in_worktree_at(&task_id, None, fork_point.head_oid)?
            }
            (None, None) => self.prepare_run(&task_id, None)?,
        };
        // Desktop and remote admission launch this guard directly. Bind before returning
        // it so the first prompt and the worktree re-read see the same durable specs.
        if !command.connection_ids.is_empty() {
            let mut specs = Vec::new();
            let index = self.connection_index();
            for connection_id in &command.connection_ids {
                match index
                    .as_ref()
                    .map_err(|e| anyhow::anyhow!("{e:#}"))
                    .and_then(|i| i.route(connection_id))
                {
                    Ok(route) => specs.push(route.spec()),
                    Err(error) => tracing::warn!(
                        task_id = %task_id,
                        connection_id = %connection_id,
                        error = %error,
                        "failed to resolve pre-attached connection; run starts without it"
                    ),
                }
            }
            let path = self.paths.run_file(&task_id, &prepared_run.run().id);
            let specs = crate::storage::with_file_lock(&path, || {
                let mut run: RunState = read_json(&path)?;
                run.connection_specs = specs;
                write_json(&path, &run)?;
                Ok(run.connection_specs)
            })?;
            prepared_run.set_connection_specs(specs);
        }
        Ok((prepared_task, prepared_run))
    }

    pub fn create_conversation_run(
        &self,
        command: &CreateConversationTaskCommand,
        launch: ConversationRunLaunch,
    ) -> Result<CreatedConversationRun> {
        let (prepared_task, prepared_run) = self.prepare_conversation_run(command)?;
        let task_id = prepared_task.task_id().to_string();
        let accepted_run = prepared_run.accept();
        let (run, (task_id, task_uuid, title)) = match launch {
            ConversationRunLaunch::Background => {
                let run = self.launch_prepared_run_background(&task_id, accepted_run)?;
                (run, prepared_task.accept())
            }
            ConversationRunLaunch::Foreground => {
                // The run is durable from here on; a long foreground drive
                // must never roll back the task it is executing.
                let accepted_task = prepared_task.accept();
                let run = run_prepared_run_foreground(self, &task_id, accepted_run)?;
                (run, accepted_task)
            }
        };
        Ok(CreatedConversationRun {
            task_id,
            task_uuid,
            title,
            run,
        })
    }

    fn conversation_workflow(
        &self,
        command: &CreateConversationTaskCommand,
    ) -> Result<(WorkflowDsl, WorkflowModelBindings, Option<bool>)> {
        Ok(match command.run_mode {
            ConversationRunMode::Direct => {
                let config = command
                    .direct_config
                    .as_ref()
                    .ok_or_else(|| anyhow!("direct config is required"))?;
                (
                    crate::dsl::presets::direct_workflow(
                        config.agent_type.clone(),
                        config.model_id.clone(),
                        config.permission_mode.clone(),
                        config.auto_accept,
                        config.config_options.clone(),
                    ),
                    WorkflowModelBindings::default(),
                    None,
                )
            }
            ConversationRunMode::Auto => (
                crate::execution_plan::compile_auto_workflow(command.auto_config.as_ref()),
                WorkflowModelBindings::default(),
                None,
            ),
            ConversationRunMode::Workflow => {
                if let Some(authoring) = command.workflow_authoring.as_ref() {
                    (
                        authoring.workflow.clone(),
                        authoring.model_bindings.clone(),
                        command.include_optional_entry,
                    )
                } else {
                    let store = self.workflow_templates()?;
                    let template_id = command
                        .workflow_template_id
                        .as_deref()
                        .unwrap_or(DEFAULT_WORKFLOW_TEMPLATE_ID);
                    let template = store
                        .templates
                        .iter()
                        .find(|template| template.id == template_id)
                        .ok_or_else(|| anyhow!("workflow template not found: {template_id}"))?;
                    let mut workflow = template.workflow.clone();
                    let include_optional_entry = apply_optional_entry_preference(
                        template,
                        command.include_optional_entry,
                        &mut workflow,
                    )?;
                    (
                        workflow,
                        template.model_bindings.clone(),
                        include_optional_entry,
                    )
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use camino::Utf8PathBuf;
    use serde_json::json;
    use tempfile::tempdir;

    use super::{
        CONVERSATION_SOURCE_CLI, ConversationMetadata, ConversationRunLaunch,
        CreateConversationTaskCommand,
    };
    use crate::app::App;
    use crate::app::credentials::test_in_memory_store;
    use crate::app::forge_service::ForgeSourceItem;
    use crate::config::{ConversationAutoConfig, ConversationRunMode, RuntimeConfig};
    use crate::git::{GitCapabilityStatus, GitPreflightError};
    use crate::process::background_command;
    use crate::provider::{
        DoctorResult, ProviderAdapter, ProviderInfo, ProviderRunResult, SessionRef,
        WorkerInvocation,
    };
    use crate::storage::read_json;

    fn git(repo: &Utf8PathBuf, args: &[&str]) {
        let status = background_command("git")
            .args(args)
            .current_dir(repo.as_std_path())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn git_repo() -> (tempfile::TempDir, Utf8PathBuf) {
        let temp = tempdir().unwrap();
        let repo = Utf8PathBuf::from_path_buf(temp.path().join("repo")).unwrap();
        std::fs::create_dir_all(repo.as_std_path()).unwrap();
        git(&repo, &["init"]);
        std::fs::write(repo.join(".git/info/exclude"), "gold-band-home/\n").unwrap();
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "init"]);
        (temp, repo)
    }

    fn auto_command() -> CreateConversationTaskCommand {
        let auto_config: ConversationAutoConfig = serde_json::from_value(json!({
            "agentType": "claude-acp",
            "configOptions": { "effort": "max" },
            "allowedProfiles": ["dev"],
            "activeTemplateId": "template-1",
            "activeTemplateName": "Template"
        }))
        .unwrap();
        let mut command = CreateConversationTaskCommand::new(
            CONVERSATION_SOURCE_CLI,
            "Implement the feature\nwith details".to_string(),
            ConversationRunMode::Auto,
        );
        command.auto_config = Some(auto_config);
        command
    }

    #[test]
    fn auto_conversation_task_persists_metadata_and_auto_config() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());

        let prepared = app.prepare_conversation_task(&auto_command()).unwrap();
        let (task_id, _, title) = prepared.accept();

        assert_eq!(title, "Implement the feature");
        let authoring = app.paths.task_dir(&task_id).join("authoring");
        let metadata: ConversationMetadata =
            read_json(&authoring.join("conversation.json")).unwrap();
        assert_eq!(metadata.run_mode, "auto");
        assert_eq!(metadata.source, CONVERSATION_SOURCE_CLI);
        let auto: ConversationAutoConfig =
            read_json(&app.paths.task_auto_config_file(&task_id)).unwrap();
        assert_eq!(auto.agent_type, "claude-acp");
        assert_eq!(
            auto.config_options.get("effort").map(String::as_str),
            Some("max")
        );
        assert_eq!(auto.allowed_profiles, Some(vec!["dev".to_string()]));
        // Template identity belongs to the authoring surface, not the task.
        assert!(auto.active_template_id.is_none());
        assert!(auto.active_template_name.is_none());
    }

    #[test]
    fn residency_is_durable_direct_only_and_does_not_start_a_run() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());
        let prepared = app.prepare_conversation_task(&auto_command()).unwrap();
        let (task_id, _, _) = prepared.accept();
        assert!(
            app.set_conversation_resident(&task_id, true)
                .unwrap_err()
                .downcast_ref::<super::ConversationResidencyError>()
                .is_some()
        );
        let path = app
            .paths
            .task_dir(&task_id)
            .join("authoring/conversation.json");
        let mut metadata: ConversationMetadata = read_json(&path).unwrap();
        metadata.run_mode = "direct".into();
        crate::storage::write_json(&path, &metadata).unwrap();
        app.set_conversation_resident(&task_id, true).unwrap();
        let saved: ConversationMetadata = read_json(&path).unwrap();
        assert!(saved.resident);
        assert_eq!(saved.created_at, metadata.created_at);
        assert!(app.run_list(&task_id).unwrap().is_empty());
        let reloaded = App::with_config(app.paths.repo_root.clone(), RuntimeConfig::default());
        reloaded.set_conversation_resident(&task_id, false).unwrap();
        assert!(!read_json::<ConversationMetadata>(&path).unwrap().resident);
    }

    #[test]
    fn forge_source_conversation_pins_role_origin_and_hidden_context() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());

        // 源会话:最小 task(title + requirement)。
        let source_task_id = "task-001";
        let source_dir = app.paths.task_dir(source_task_id);
        std::fs::create_dir_all(source_dir.join("authoring").as_std_path()).unwrap();
        crate::storage::write_json(
            &source_dir.join("task.json"),
            &json!({
                "version": crate::domain::VERSION,
                "id": source_task_id,
                "title": "源会话",
                "description": null,
            }),
        )
        .unwrap();
        std::fs::write(
            source_dir
                .join("authoring")
                .join("requirement.md")
                .as_std_path(),
            "实现登录功能并补齐测试",
        )
        .unwrap();

        let mut command = CreateConversationTaskCommand::new(
            CONVERSATION_SOURCE_CLI,
            "把以上会话铸造为工作流".to_string(),
            ConversationRunMode::Direct,
        );
        command.direct_config = Some(super::ConversationDirectConfig {
            agent_type: "claude-acp".to_string(),
            model_id: None,
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
        });
        command.forge_source_task_id = Some(source_task_id.to_string());

        let prepared = app.prepare_conversation_task(&command).unwrap();
        let (task_id, _, _) = prepared.accept();

        // origin=Forge。
        let task = app.task_show(&task_id).unwrap();
        assert_eq!(task.origin, Some(crate::runtime::TaskOrigin::Forge));
        // 角色固定为 workflow-forge。
        let prompt_input: crate::provider::TaskPromptInput =
            read_json(&app.paths.task_prompt_input_file(&task_id)).unwrap();
        let role = prompt_input.role.expect("forge role pinned");
        assert_eq!(role.profile_id, "pf-builtin-workflow-forge");
        // 源会话材料进入首条 prompt 隐藏区段。
        let sections: Vec<crate::provider::PromptHiddenSection> =
            read_json(&app.paths.first_prompt_hidden_sections_file(&task_id)).unwrap();
        assert!(sections.len() == 1);
        assert!(sections[0].content.contains("实现登录功能并补齐测试"));

        // A new source-based conversation cannot accept a model-generated workflow before consent.
        let attempt = app
            .paths
            .attempt_dir(&task_id, "run-1", "round-1", "node-1", "attempt-1");
        std::fs::create_dir_all(&attempt).unwrap();
        let reply = "```json\n{\"intent\":\"premature\",\"stages\":[{\"role\":\"dev\",\"goal\":\"test\",\"outputKind\":\"none\",\"onFailure\":\"retry\",\"manualCheck\":false}]}\n```";
        let user = json!({"item":{"id":"u1","seq":1,"kind":"userTextDelta","timestamp":"1","content":"Discuss","raw":{"source":"goldBandPrompt","promptId":"p1"}}});
        let assistant =
            json!({"item":{"id":"a2","seq":2,"kind":"textDelta","timestamp":"2","content":reply}});
        std::fs::write(
            attempt.join("acp.timeline.jsonl"),
            format!("{user}\n{assistant}\n"),
        )
        .unwrap();
        let settled = app
            .forge_settle_turn(
                &task_id,
                "run-1",
                "round-1",
                "node-1",
                "attempt-1",
                Some("p1"),
                crate::app::AcpTurnOutcome::Completed,
            )
            .unwrap()
            .unwrap();
        assert!(
            !settled.spec_updated,
            "premature workflow was accepted: {settled:?}"
        );
        assert_eq!(
            settled.error,
            Some(crate::forge::ForgeError::ConfirmationRequired)
        );
        assert!(
            app.forge_spec(&task_id)
                .unwrap()
                .unwrap()
                .workflows
                .is_empty()
        );
        let baseline = |id| {
            let section = crate::app::forge_service::forge_invocation_baseline(
                &app,
                &task_id,
                id,
                "run-1",
                "round-1",
                "node-1",
                "attempt-3",
            )
            .unwrap()
            .unwrap();
            let json = section
                .content
                .split_once("```json")
                .unwrap()
                .1
                .split_once("```")
                .unwrap()
                .0;
            serde_json::from_str::<serde_json::Value>(json).unwrap()
        };
        assert_eq!(baseline(None)["generationConfirmed"], false);
        let plan = json!({"name":"Review", "intent":"Check login", "consensus":"Review input, then run tests.", "openQuestions":[]});
        let reply = format!("```json\n{plan}\n```");
        let user = json!({"item":{"id":"u3","seq":3,"kind":"userTextDelta","timestamp":"3","content":"Plan","raw":{"source":"goldBandPrompt","promptId":"p2"}}});
        let assistant =
            json!({"item":{"id":"a4","seq":4,"kind":"textDelta","timestamp":"4","content":reply}});
        let next_attempt =
            app.paths
                .attempt_dir(&task_id, "run-1", "round-1", "node-1", "attempt-2");
        std::fs::create_dir_all(&next_attempt).unwrap();
        std::fs::write(
            next_attempt.join("acp.timeline.jsonl"),
            format!("{user}\n{assistant}\n"),
        )
        .unwrap();
        let settled = app
            .forge_settle_turn(
                &task_id,
                "run-1",
                "round-1",
                "node-1",
                "attempt-2",
                Some("p2"),
                crate::app::AcpTurnOutcome::Completed,
            )
            .unwrap()
            .unwrap();
        assert!(settled.spec_updated, "{settled:?}");
        let uuid = task.uuid.as_deref().unwrap();
        let preview = app
            .forge_spec_for_instance(&task_id, uuid)
            .unwrap()
            .unwrap();
        let approved = app
            .forge_confirm_generation(&task_id, uuid, preview.spec.revision, "p3")
            .unwrap();
        let visible = serde_json::to_value(approved).unwrap();
        assert_eq!(visible["consensus"], plan["consensus"]);
        assert!(visible.get("generationConfirmed").is_none());
        assert_eq!(baseline(Some("p3"))["generationConfirmed"], true);
        assert_eq!(baseline(Some("p4"))["generationConfirmed"], false);
        let other = crate::app::forge_service::forge_invocation_baseline(
            &app,
            &task_id,
            Some("p3"),
            "run-2",
            "round-1",
            "node-1",
            "attempt-3",
        )
        .unwrap()
        .unwrap();
        assert!(other.content.contains(r#""generationConfirmed":false"#));

        // 摘要入口:可见摘要短于隐藏材料且含需求。
        let digest = app.forge_source_digest(source_task_id, None).unwrap();
        assert_eq!(digest.title, "源会话");
        assert!(digest.markdown.contains("实现登录功能并补齐测试"));

        // 非 Direct 模式携带 forge 源被拒绝。
        let mut auto_like = command.clone();
        auto_like.run_mode = ConversationRunMode::Auto;
        auto_like.auto_config = auto_command().auto_config;
        assert!(app.prepare_conversation_task(&auto_like).is_err());
    }

    #[test]
    fn forge_sources_conversation_injects_hidden_material() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());

        // 项目 skill:repo/.gold-band/skills/code-review/SKILL.md。
        let skill_dir = app.paths.project_skills_dir().join("code-review");
        std::fs::create_dir_all(skill_dir.as_std_path()).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: code-review\ndescription: 审查代码变更\n---\n审查正文：逐文件核对变更与风险。",
        )
        .unwrap();

        let mut command = CreateConversationTaskCommand::new(
            CONVERSATION_SOURCE_CLI,
            "把这两个 skill 铸造成工作流".to_string(),
            ConversationRunMode::Direct,
        );
        command.direct_config = Some(super::ConversationDirectConfig {
            agent_type: "claude-acp".to_string(),
            model_id: None,
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
        });
        command.forge_source_items = Some(vec![ForgeSourceItem::Skill {
            source: crate::config::SkillSource::Project,
            asset_id: crate::skill::forge_skill_asset_id(&skill_dir),
        }]);

        let prepared = app.prepare_conversation_task(&command).unwrap();
        let (task_id, _, _) = prepared.accept();

        let task = app.task_show(&task_id).unwrap();
        assert_eq!(task.origin, Some(crate::runtime::TaskOrigin::Forge));
        // 角色固定为 workflow-forge。
        let prompt_input: crate::provider::TaskPromptInput =
            read_json(&app.paths.task_prompt_input_file(&task_id)).unwrap();
        assert_eq!(
            prompt_input.role.expect("forge role pinned").profile_id,
            "pf-builtin-workflow-forge"
        );
        // skill 正文进入首条 prompt 隐藏区段。
        let sections: Vec<crate::provider::PromptHiddenSection> =
            read_json(&app.paths.first_prompt_hidden_sections_file(&task_id)).unwrap();
        assert_eq!(sections.len(), 1);
        assert!(
            sections[0]
                .content
                .contains("审查正文：逐文件核对变更与风险")
        );

        // 入口 A/B 互斥。
        let mut conflicting = command.clone();
        conflicting.forge_source_task_id = Some("task-x".to_string());
        assert!(app.prepare_conversation_task(&conflicting).is_err());

        // 未知 skill 整单失败（不静默丢弃）。
        let mut missing = command.clone();
        missing.forge_source_items = Some(vec![ForgeSourceItem::Skill {
            source: crate::config::SkillSource::Project,
            asset_id: "fixture-unlisted".into(),
        }]);
        assert!(app.prepare_conversation_task(&missing).is_err());
    }

    #[test]
    fn forge_template_source_seeds_conversation_with_projected_spec() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());

        // 铸造一个带 custom 角色的模板(带 profileId 身份)。
        let mut spec = crate::app::forge_service::tests::tests_visible_sample_spec();
        spec.workflows[0].stages[0].role = crate::forge::spec::StageRole::Custom {
            profile_name: "联调员".to_string(),
        };
        let template_id = match app.forge_compile(&spec, None, 1).unwrap() {
            crate::app::forge_service::ForgeCompileOutcome::Saved(saved) => {
                saved.template_ids[0].clone()
            }
            _ => panic!("expected saved outcome"),
        };

        // 对话式修改:以该模板发起 Forge 会话。
        let mut command = CreateConversationTaskCommand::new(
            CONVERSATION_SOURCE_CLI,
            "把核查阶段改为抽样核查".to_string(),
            ConversationRunMode::Direct,
        );
        command.direct_config = Some(super::ConversationDirectConfig {
            agent_type: "claude-acp".to_string(),
            model_id: None,
            permission_mode: None,
            auto_accept: false,
            config_options: Default::default(),
            model_bound_overrides: Default::default(),
        });
        command.forge_source_template_id = Some(template_id.clone());

        let prepared = app.prepare_conversation_task(&command).unwrap();
        let (task_id, _, _) = prepared.accept();

        let task = app.task_show(&task_id).unwrap();
        assert_eq!(task.origin, Some(crate::runtime::TaskOrigin::Forge));
        // 反投影 Spec 已作为初始存档:stages 还原、custom 角色带 profileId。
        let archived = app
            .forge_spec(&task_id)
            .unwrap()
            .expect("baseline spec archived");
        assert_eq!(
            archived.workflows[0].stages.len(),
            spec.workflows[0].stages.len()
        );
        let custom_stage = &archived.workflows[0].stages[0];
        assert!(matches!(
            &custom_stage.role,
            crate::forge::spec::StageRole::Custom { .. }
        ));
        assert!(
            custom_stage.profile_id.is_some(),
            "custom role id projected"
        );
        // stage id 即源模板的节点 id：重编译时节点按它对齐，用户配置的绑定得以保留。
        assert_eq!(custom_stage.id.as_deref(), Some("s1"));

        // 修改存量工作流的会话首轮即拿到反投影基线：角色（会话内不变的 system
        // prompt）只承载协议，不再写死“基线为空”；基线由每条消息的隐藏区段携带。
        let prompt_input: crate::provider::TaskPromptInput =
            read_json(&app.paths.task_prompt_input_file(&task_id)).unwrap();
        let role = prompt_input.role.expect("forge role pinned");
        assert!(
            role.content.contains("removedStageIds"),
            "protocol appended"
        );
        assert!(!role.content.contains("基线为空"), "{}", role.content);
        assert!(!role.content.contains("{{"), "unrendered template variable");
        let baseline = crate::app::forge_service::forge_invocation_baseline(
            &app,
            &task_id,
            None,
            "run-1",
            "round-1",
            "node-1",
            "attempt-1",
        )
        .expect("valid archive")
        .expect("baseline section for the first turn");
        assert!(baseline.content.contains("<边界>不做部署"));
        assert!(baseline.content.contains("\"id\":\"s1\""));

        // 互斥:模板源 + skill 源被拒。
        let mut conflicting = command.clone();
        conflicting.forge_source_items = Some(vec![ForgeSourceItem::Skill {
            source: crate::config::SkillSource::Project,
            asset_id: "fixture-unlisted".into(),
        }]);
        assert!(app.prepare_conversation_task(&conflicting).is_err());
    }

    #[test]
    fn unaccepted_conversation_task_is_rolled_back() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());

        let task_dir = {
            let prepared = app.prepare_conversation_task(&auto_command()).unwrap();
            let task_dir = app.paths.task_dir(prepared.task_id());
            assert!(task_dir.exists());
            task_dir
        };

        assert!(!task_dir.exists());
    }

    // A preflight regression must never fall through to the user's installed Agent.
    struct UnexpectedProvider(Arc<AtomicBool>);

    impl UnexpectedProvider {
        fn unexpected(&self) -> ! {
            // A panic on a worker thread can be caught by the runtime.
            self.0.store(true, Ordering::SeqCst);
            panic!("provider reached before Git admission")
        }
    }

    impl ProviderAdapter for UnexpectedProvider {
        fn describe_provider(&self) -> ProviderInfo {
            self.unexpected()
        }
        fn doctor(&self) -> DoctorResult {
            self.unexpected()
        }
        fn run_worker(&self, _: WorkerInvocation) -> anyhow::Result<ProviderRunResult> {
            self.unexpected()
        }
        fn open_session(&self, _: &SessionRef) -> anyhow::Result<()> {
            self.unexpected()
        }
        fn build_continue_command(&self, _: &SessionRef) -> anyhow::Result<Option<String>> {
            self.unexpected()
        }
    }

    #[test]
    fn auto_conversation_requires_git_before_creating_task() {
        if crate::git_environment::rerun_if_needed() {
            return;
        }
        let temp = tempdir().unwrap();
        let repo = Utf8PathBuf::from_path_buf(temp.path().join("plain")).unwrap();
        std::fs::create_dir_all(repo.as_std_path()).unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let app = App::with_provider(repo, Box::new(UnexpectedProvider(called.clone())))
            .with_credential_store(test_in_memory_store());
        let command = auto_command();
        let agent = &command.auto_config.as_ref().unwrap().agent_type;
        let injected = app
            .provider_override
            .as_ref()
            .expect("isolated AUTO provider");
        assert!(Arc::ptr_eq(injected, &app.provider_for_id(agent).unwrap()));

        let error = app
            .create_conversation_run(&command, ConversationRunLaunch::Foreground)
            .err()
            .expect("non-repository AUTO launch must fail");
        assert!(!called.load(Ordering::SeqCst));
        assert_eq!(
            error
                .downcast_ref::<GitPreflightError>()
                .unwrap()
                .capability
                .status,
            GitCapabilityStatus::RepositoryRequired
        );
        assert!(app.task_summaries().unwrap().is_empty());
    }

    #[test]
    fn empty_conversation_payload_is_rejected() {
        let (_temp, repo) = git_repo();
        let app = App::with_config(repo, RuntimeConfig::default());
        let mut command = auto_command();
        command.content.clear();

        assert!(app.prepare_conversation_task(&command).is_err());
        assert!(app.task_summaries().unwrap_or_default().is_empty());
    }

    // ── 【04】Pre-attached connections survive the worktree durable re-read ──

    fn direct_command_with_connection(connection_id: &str) -> CreateConversationTaskCommand {
        let mut command = CreateConversationTaskCommand::new(
            CONVERSATION_SOURCE_CLI,
            "Work on the worktree".to_string(),
            ConversationRunMode::Direct,
        );
        command.work_location = super::ConversationWorkLocation::Worktree;
        command.direct_config = Some(
            serde_json::from_value(json!({
                "agentType": "claude-acp"
            }))
            .unwrap(),
        );
        command.connection_ids = vec![connection_id.to_string()];
        command
    }

    #[test]
    fn worktree_preset_connections_are_persisted_before_launch() {
        // The worktree drive re-reads the durable run.json after workspace
        // preparation and replaces the in-memory run with it; the pre-attached
        // connections must therefore be on the durable file BEFORE launch, not
        // only in memory.
        let (temp, repo) = git_repo();
        // claude-acp must look available or workflow validation rejects the
        // direct preset (agent-unavailable).
        let config =
            RuntimeConfig::default().with_provider_diagnostics(std::collections::BTreeMap::from([
                (
                    "claude-acp".to_string(),
                    crate::config::ProviderDiagnosticSnapshot {
                        config_fingerprint: Some(
                            crate::config::catalog_agent_default_config("claude-acp")
                                .unwrap()
                                .diagnostic_fingerprint(&"claude-acp".parse().unwrap())
                                .unwrap(),
                        ),
                        available: true,
                        error: None,
                        checked_at: "2026-11-30T00:00:00Z".to_string(),
                        capabilities: Some(json!({})),
                    },
                ),
            ]));
        let app = App::with_config(repo, config).with_credential_store(test_in_memory_store());
        let connection = app
            .create_server_connection(crate::app::ServerConnectionInput {
                name: "wb".to_string(),
                host: "127.0.0.1".to_string(),
                port: 1,
                username: "ops".to_string(),
                auth_method: crate::app::ConnectionAuthMethod::Password,
                key_path: None,
                jump_ref: None,
                env: crate::app::ConnectionEnvironment::Test,
                secret: Some("s3cret".to_string()),
                clear_secret: false,
            })
            .unwrap()
            .connection;
        let command = direct_command_with_connection(&connection.id);

        let (prepared_task, prepared_run) = app.prepare_conversation_run(&command).unwrap();
        let task_dir = app.paths.task_dir(prepared_task.task_id());
        let run_file = app
            .paths
            .run_file(prepared_task.task_id(), &prepared_run.run().id);
        let durable: crate::runtime::RunState = read_json(&run_file).unwrap();
        assert_eq!(
            durable
                .connection_specs
                .iter()
                .map(|spec| spec.id.as_str())
                .collect::<Vec<_>>(),
            vec![connection.id.as_str()],
            "the pre-attached connection survives the worktree durable re-read"
        );
        assert_eq!(
            prepared_run.run().connection_specs,
            durable.connection_specs,
            "direct prepare → accept callers must launch the same bindings they persisted"
        );
        // A remote admission failure drops both guards; preparing connections is not acceptance.
        drop(prepared_run);
        assert!(!run_file.exists());
        drop(prepared_task);
        assert!(!task_dir.exists());
        drop(temp);
    }
}
