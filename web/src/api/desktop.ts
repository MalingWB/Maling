import type { AcpSessionVm, AppBootstrapVm, AppExitRequestVm, AppearancePreference, AutoTemplate, ConnectionRefVm, ConversationAutoConfigVm, ConversationCreateResultVm, ConversationPinnedTaskPageVm, ConversationRecentTaskPageVm, ConversationRunModeVm, ConversationRunSummaryPageVm, ConversationRunVm, ConversationSearchResultVm, ConversationSidebarBootstrapVm, ConversationTaskPageVm, ConversationTaskRowVm, ConversationTerminalResultVm, ConversationValidationResultVm, ConversationWorkspaceVm, CreateTaskInput, DeleteImChannelResultVm, DesktopLanguage, ForgeCompileOutcomeVm, ForgeSessionCreatedVm, ForgeSourceDigestVm, ForgeSourceSummaryVm, ForgeSpecVm, GitOperationVm, GitStateChangedEventVm, ImChannelSnapshotVm, ImSettingsVm, ImportProfilesResult, InstalledPluginVm, LocalPendingPageVm, LocalDeliveryDraftVm, LocalDeliveryReviewRequest, LocalDeliveryFileRequest, LocalDeliveryFileExportRequest, ContentVm, ManagedAgentInput, MulticaSettingsVm, PersonalAnalyticsSnapshotVm, PersonalizationPreference, PreferencesVm, ProfileInput, RemoteExecutionSummaryVm, RemoteImageTrustVm, RemoteIssueProgressVm, LocalRunDeliveryVm, RemoteQueuePreviewVm, RemoteTaskBoardPageVm, RemoteTaskOptionsPageVm, RemoteSkillDetailVm, RemoteSkillListItemVm, RemoteSkillPullEventVm, RemoteSkillPullReportVm, ResolveAppExitInput, RoundSelection, RunScheduledTaskResultVm, RuntimeAssetInstalledEventVm, RuntimeAssetUninstalledEventVm, ScheduledNativeNotificationInputVm, ScheduledNotificationEventVm, ScheduledTaskDiagnosticsVm, StartRemoteTaskVm, WorkflowDsl, WorkflowModelBindings, WorkspaceFileChangedEventVm, ExternalAppEntryVm, ExternalAppPreferencesVm, ReadTablePageInput, TablePageVm, OpenWithExternalAppInput } from '../types';
import type { AcpSessionUpdatedEventVm, ConversationRunStateUpdatedEventVm, ConversationTerminalResultUpdatedEventVm, ForgeSpecSummaryVm, ForgeTurnSettledEventVm, RuntimeApi, ScheduledOccurrenceUpdatedEventVm, ScheduledTaskUpdatedEventVm } from './client';
import type { RetryCurrentNodeRequest } from '../types';
import { BROWSER_ADDRESS_SUGGESTION_ACTION_EVENT } from './client';
import {
  ACP_SESSION_UPDATED_EVENT,
  APP_EXIT_CANCELLED_EVENT,
  APP_EXIT_REQUESTED_EVENT,
  CONVERSATION_RUN_STATE_UPDATED_EVENT,
  CONVERSATION_TERMINAL_RESULT_UPDATED_EVENT,
  FORGE_TURN_SETTLED_EVENT,
  GIT_OPERATION_UPDATED_EVENT,
  GIT_STATE_CHANGED_EVENT,
  GITHUB_OPERATION_UPDATED_EVENT,
  INTERVENTION_NAVIGATE_EVENT,
  PERSONAL_ANALYTICS_UPDATED_EVENT,
  REMOTE_SOURCE_SETTINGS_UPDATED_EVENT,
  REMOTE_TASKS_UPDATED_EVENT,
  RUNTIME_ASSET_INSTALLED_EVENT,
  RUNTIME_ASSET_UNINSTALLED_EVENT,
  SCHEDULED_NOTIFICATION_EVENT,
  SCHEDULED_OCCURRENCE_UPDATED_EVENT,
  SCHEDULED_TASK_UPDATED_EVENT,
  UPDATE_DOWNLOAD_PROGRESS_EVENT,
  UPDATE_STATUS_EVENT,
  WORKSPACE_FILE_CHANGED_EVENT,
} from '../lib/app-events';
import { invokeCommand, isTauriRuntime, toRoundSelectionInput } from './shared';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { Channel, convertFileSrc } from '@tauri-apps/api/core';

// ── Metrics Settings ──

export interface MetricsSettingsVm {
    enabled: boolean;
    toggleLocked: boolean;
    metricsBaseUrl: string | null;
    heartbeatEndpoint: string | null;
    nodeMetricsEndpoint: string | null;
    apiKeySet: boolean;
}

const noopUnlisten = () => {};

function emptyWorkflowModelBindings(): WorkflowModelBindings {
  return { definitionRevision: '', bindingRevision: 0, bindings: [] };
}

export function wallpaperAssetUrl(token: string): string {
  return convertFileSrc(token, 'gold-band-wallpaper');
}

function withWallpaperAssetUrls(preferences: PreferencesVm): PreferencesVm {
  return {
    ...preferences,
    wallpapers: {
      ...preferences.wallpapers,
      recentWallpapers: preferences.wallpapers.recentWallpapers.map((wallpaper) => ({
        ...wallpaper,
        imageUrl: wallpaperAssetUrl(wallpaper.imageUrl),
        thumbnailUrl: wallpaperAssetUrl(wallpaper.thumbnailUrl),
      })),
    },
  };
}

function withWallpaperBootstrapAssetUrls(bootstrap: AppBootstrapVm): AppBootstrapVm {
  return { ...bootstrap, preferences: withWallpaperAssetUrls(bootstrap.preferences) };
}

export const desktopApi: RuntimeApi = {
  resolveRightWorkspaceFileTarget: (source) => invokeCommand('resolve_right_workspace_file_target', { source }),
  revealRightWorkspaceFile: (source) => invokeCommand('reveal_right_workspace_file', { source }),
  reportSourceControlLoad: (report) => invokeCommand("record_source_control_load", { report }),
  reportSourceControlWatch: (report) => invokeCommand("record_source_control_watch", { report }),
  readProjectMemory: (projectId) => invokeCommand('read_project_memory', { projectId }),
  writeProjectMemory: (projectId, command) => invokeCommand('write_project_memory', { projectId, command }),
  getGitCapability(projectId, loadId) {
    return invokeCommand('get_git_capability', { projectId, loadId });
  },
  initializeGitRepository(projectId) {
    return invokeCommand('initialize_git_repository', { projectId });
  },
  getSourceControlBootstrap(projectId, workspacePath, loadId) {
    return invokeCommand('bootstrap_source_control', { projectId, workspacePath, loadId });
  },
  getSourceControlOverview(projectId, workspacePath, loadId) {
    return invokeCommand('get_source_control_overview', { projectId, workspacePath, loadId });
  },
  getGitDiscardRevision(projectId, workspacePath, path, oldPath) {
    return invokeCommand('get_git_discard_revision', { projectId, workspacePath, path, oldPath });
  },
  getSourceControlStatistics(projectId, workspacePath, loadId) {
    return invokeCommand('get_source_control_statistics', { projectId, workspacePath, loadId });
  },
  getSourceControlRemotes(projectId, workspacePath, loadId) {
    return invokeCommand('get_source_control_remotes', { projectId, workspacePath, loadId });
  },
  getSourceControlSnapshot(projectId, workspacePath, loadId) {
    return invokeCommand('get_source_control_snapshot', { projectId, workspacePath, loadId });
  },
  getGitBranchPickerSnapshot(projectId, workspacePath) {
    return invokeCommand('get_git_branch_picker_snapshot', { projectId, workspacePath });
  },
  changeGitBranch(projectId, workspacePath, input) {
    return invokeCommand('change_git_branch', { projectId, workspacePath, input });
  },
  getGitHistory(projectId, workspacePath, query) {
    return invokeCommand('get_git_history', { projectId, workspacePath, query });
  },
  getGitCommitDetail(projectId, workspacePath, oid) {
    return invokeCommand('get_git_commit_detail', { projectId, workspacePath, oid });
  },
  getGitCommitReview(projectId, workspacePath, query) {
    return invokeCommand('get_git_commit_review', { projectId, workspacePath, query });
  },
  getGitCommitReviewStatistics(projectId, workspacePath, review) {
    return invokeCommand('get_git_commit_review_statistics', { projectId, workspacePath, review });
  },
  getGitCommitReachability(projectId, workspacePath, query) {
    return invokeCommand('get_git_commit_reachability', { projectId, workspacePath, query });
  },
  getCommitSourceMarkerSettings() {
    return invokeCommand('get_commit_source_marker_settings');
  },
  saveCommitSourceMarkerSettings(commitSourceMarkerEnabled) {
    return invokeCommand('save_commit_source_marker_settings', { commitSourceMarkerEnabled });
  },
  previewGitCommitMessage(projectId, workspacePath, subject, body) {
    return invokeCommand('preview_git_commit_message', { projectId, workspacePath, subject, body });
  },
  executeGitMutation(projectId, workspacePath, input) {
    return invokeCommand('execute_git_mutation', { projectId, workspacePath, input });
  },
  getGitComparison(projectId, source) {
    return invokeCommand('get_git_comparison', { projectId, source });
  },
  prepareGitPush(projectId, workspacePath, input) {
    return invokeCommand('prepare_git_push', { projectId, workspacePath, input });
  },
  startGitOperation(projectId, workspacePath, input) {
    return invokeCommand('start_git_operation', { projectId, workspacePath, input });
  },
  getGitOperation(operationId) {
    return invokeCommand('get_git_operation', { operationId });
  },
  cancelGitOperation(operationId) {
    return invokeCommand('cancel_git_operation', { operationId });
  },
  startGitStateMonitor(projectId, workspacePath, loadId) {
    return invokeCommand('start_git_state_monitor', { projectId, workspacePath, loadId });
  },
  stopGitStateMonitor(projectId, workspacePath) {
    return invokeCommand('stop_git_state_monitor', { projectId, workspacePath });
  },
  async subscribeGitOperationUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<GitOperationVm>(GIT_OPERATION_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeGitStateChanges(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<GitStateChangedEventVm>(GIT_STATE_CHANGED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  getGitHubCapability(projectId, workspacePath) {
    return invokeCommand('get_github_capability', { projectId, workspacePath });
  },
  startGitHubLogin(projectId, workspacePath, host) {
    return invokeCommand('start_github_login', { projectId, workspacePath, host });
  },
  getGitHubOperation(operationId) {
    return invokeCommand('get_github_operation', { operationId });
  },
  cancelGitHubOperation(operationId) {
    return invokeCommand('cancel_github_operation', { operationId });
  },
  async subscribeGitHubOperationUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<import('../types').GitHubOperationVm>(GITHUB_OPERATION_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  preflightGitHubPullRequest(projectId, workspacePath, input) {
    return invokeCommand('preflight_github_pull_request', { projectId, workspacePath, input });
  },
  startGitHubPullRequestCreate(projectId, workspacePath, input) {
    return invokeCommand('start_github_pull_request_create', { projectId, workspacePath, input });
  },
  listGitHubPullRequests(projectId, workspacePath, host, repository, query) {
    return invokeCommand('list_github_pull_requests', { projectId, workspacePath, host, repository, query });
  },
  getGitHubPullRequest(projectId, workspacePath, host, repository, number) {
    return invokeCommand('get_github_pull_request', { projectId, workspacePath, host, repository, number });
  },
  listGitHubIssues(projectId, workspacePath, host, repository, query) {
    return invokeCommand('list_github_issues', { projectId, workspacePath, host, repository, query });
  },
  getGitHubIssue(projectId, workspacePath, host, repository, number) {
    return invokeCommand('get_github_issue', { projectId, workspacePath, host, repository, number });
  },
  completeMainWindowClose() {
    return invokeCommand('complete_main_window_close');
  },
  updateAppExitPreparation(input) {
    return invokeCommand('update_app_exit_preparation', { input });
  },
  resolveAppExit(input: ResolveAppExitInput) {
    return invokeCommand('resolve_app_exit', { input });
  },
  async subscribeAcpSessionUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<AcpSessionUpdatedEventVm>(ACP_SESSION_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeForgeTurnSettled(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ForgeTurnSettledEventVm>(FORGE_TURN_SETTLED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeConversationRunStateUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ConversationRunStateUpdatedEventVm>(CONVERSATION_RUN_STATE_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeConversationTerminalResultUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ConversationTerminalResultUpdatedEventVm>(CONVERSATION_TERMINAL_RESULT_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeInterventionNavigate(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    let drain = Promise.resolve();
    const drainPending = () => {
      drain = drain.then(async () => {
        const pending = await desktopApi.takePendingInterventionNavigations();
        pending.forEach(listener);
      }).catch(() => {});
      return drain;
    };
    const unlisten: UnlistenFn = await listen(INTERVENTION_NAVIGATE_EVENT, () => {
      void drainPending();
    });
    await drainPending();
    return () => unlisten();
  },
  async subscribeAppExitRequested(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    let lastRequestId: string | undefined;
    const deliver = (request: AppExitRequestVm) => {
      if (request.requestId === lastRequestId) return;
      lastRequestId = request.requestId;
      listener(request);
    };
    const unlisten: UnlistenFn = await listen<AppExitRequestVm>(APP_EXIT_REQUESTED_EVENT, (event) => {
      if (event.payload) deliver(event.payload);
    });
    // A startup restart can precede the listener. A live event during the
    // read takes precedence over the snapshot, including a newer request.
    const pending = await invokeCommand<AppExitRequestVm | null>('get_pending_app_exit')
      .catch(() => null);
    if (pending && !lastRequestId) deliver(pending);
    return () => unlisten();
  },
  async subscribeAppExitCancelled(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<AppExitRequestVm>(APP_EXIT_CANCELLED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  takePendingInterventionNavigations() {
    return invokeCommand('take_pending_intervention_navigations');
  },
  async subscribeWorkspaceFileChanges(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<WorkspaceFileChangedEventVm>(WORKSPACE_FILE_CHANGED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeRemoteTaskUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<string | null | { origin: string | null; historyWorkspaceId?: string; errorCode?: string }>(REMOTE_TASKS_UPDATED_EVENT, ({ payload }) => {
      if (payload && typeof payload === 'object') listener(payload.origin, payload.historyWorkspaceId, payload.errorCode);
      else listener(payload);
    });
    return () => unlisten();
  },
  async subscribeRemoteSourceSettingsUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen(REMOTE_SOURCE_SETTINGS_UPDATED_EVENT, () => listener());
    return () => unlisten();
  },
  async subscribeRuntimeAssetInstalled(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<RuntimeAssetInstalledEventVm>(RUNTIME_ASSET_INSTALLED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeRuntimeAssetUninstalled(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<RuntimeAssetUninstalledEventVm>(RUNTIME_ASSET_UNINSTALLED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  checkLocalClaude() {
    return invokeCommand('check_local_claude');
  },
  async getAppBootstrap() {
    const bootstrap = await invokeCommand<AppBootstrapVm>('get_app_bootstrap');
    return withWallpaperBootstrapAssetUrls(bootstrap);
  },
  getSystemFonts() {
    return invokeCommand('get_system_fonts');
  },
  getAgentRegistry() {
    return invokeCommand('get_agent_registry');
  },
  getPersonalAnalytics() {
    return invokeCommand('get_personal_analytics');
  },
  syncPersonalAnalytics() {
    return invokeCommand('sync_personal_analytics');
  },
  queryPersonalAnalyticsReport(range: { start?: string | null; end?: string | null }, agentType?: string, modelId?: string | null, thoughtLevelOptionId?: string | null, thoughtLevelValue?: string | null) {
    return invokeCommand('query_personal_analytics_report', { input: { range: normalizeRange(range), agentType, modelId, thoughtLevelOptionId, thoughtLevelValue } });
  },
  startPersonalAnalyticsInsights(agentType: string, range: { start?: string | null; end?: string | null }, modelId?: string | null, thoughtLevelOptionId?: string | null, thoughtLevelValue?: string | null) {
    return invokeCommand('start_personal_analytics_insights', { input: { agentType, modelId, thoughtLevelOptionId, thoughtLevelValue, range: normalizeRange(range) } });
  },
  cancelPersonalAnalyticsInsights(operationId: string) {
    return invokeCommand('cancel_personal_analytics_insights', { input: { operationId } });
  },
  cancelPersonalAnalytics(operationId: string) {
    return invokeCommand('cancel_personal_analytics', { input: { operationId } });
  },
  async subscribePersonalAnalyticsUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<PersonalAnalyticsSnapshotVm>(PERSONAL_ANALYTICS_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  getAgentCommandCatalog(agentType, workspacePath, projectId, includeSkills) {
    return invokeCommand('get_agent_command_catalog', { agentType, workspacePath, projectId, includeSkills });
  },
  probeAgent(agentType, requestId, reason, projectId, workspacePath) {
    return invokeCommand('probe_agent', { agentType, requestId, reason, projectId, workspacePath });
  },
  cancelAgentProbe(requestId) {
    return invokeCommand('cancel_agent_probe', { requestId });
  },
  startAgentDiagnostics() {
    return invokeCommand('start_agent_diagnostics');
  },
  createAgent(agentType: string, input: ManagedAgentInput) {
    return invokeCommand('create_agent', { agentType, input });
  },
  updateAgent(agentType: string, input: ManagedAgentInput) {
    return invokeCommand('update_agent', { agentType, input });
  },
  deleteAgent(agentType: string) {
    return invokeCommand('delete_agent', { agentType });
  },
  getAgentBindingUsage(agentType: string) {
    return invokeCommand('get_agent_binding_usage', { agentType });
  },
  previewAgentCacheRepair(agentType: string) { return invokeCommand('preview_agent_cache_repair', { agentType }); },
  repairAgentCache(agentType: string, token: string) { return invokeCommand('repair_agent_cache', { agentType, token }); },
  doctorAgent(agentType: string) {
    return invokeCommand('doctor_agent', { agentType });
  },
  fetchAgentModelConfig(agentType: string, modelId: string) {
    return invokeCommand('fetch_agent_model_config', { agentType, modelId });
  },
  getTaskList() {
    return invokeCommand('get_task_list');
  },
  getProfiles() {
    return invokeCommand('get_profiles');
  },
  getProfile(id: string) {
    return invokeCommand('get_profile', { id });
  },
  createProfile(input: ProfileInput) {
    return invokeCommand('create_profile', { input });
  },
  importProfilesFromFolder(folderPath: string, dynamicTemplate: boolean) {
    return invokeCommand<ImportProfilesResult>('import_profiles_from_folder', { input: { folderPath, dynamicTemplate } });
  },
  importProfilesFromFiles(filePaths: string[], dynamicTemplate: boolean) {
    return invokeCommand<ImportProfilesResult>('import_profiles_from_files', { input: { filePaths, dynamicTemplate } });
  },
  updateProfile(id: string, input: ProfileInput) {
    return invokeCommand('update_profile', { id, input });
  },
  deleteProfile(id: string, force = false) {
    return invokeCommand('delete_profile', { id, force });
  },
  async chooseWorkspace() {
    const { open } = await import('@tauri-apps/plugin-dialog');
    const path = await open({ directory: true });
    if (!path) return null;
    return invokeCommand<AppBootstrapVm>('choose_workspace', { path }).then(withWallpaperBootstrapAssetUrls);
  },
  selectRecentWorkspace(workspace: string) {
    return invokeCommand<AppBootstrapVm>('select_recent_workspace', { workspace }).then(withWallpaperBootstrapAssetUrls);
  },
  removeRecentWorkspace(workspace: string) {
    return invokeCommand<AppBootstrapVm>('remove_recent_workspace', { workspace }).then(withWallpaperBootstrapAssetUrls);
  },
  getTaskDetail(taskId: string) {
    return invokeCommand('get_task_detail', { taskId });
  },
  getWorkflow(taskId: string, projectId?: string | null) {
    return invokeCommand('get_workflow', { projectId, taskId });
  },
  getConversationExecutionPlan(projectId: string, taskId: string, taskUuid: string, runId: string) {
    return invokeCommand('get_conversation_execution_plan', { projectId, taskId, taskUuid, runId });
  },
  preflightConversationExecutionPlanSave(command: import('@/types').ExecutionPlanSaveCommandVm) {
    return invokeCommand('preflight_conversation_execution_plan_save', { command });
  },
  saveConversationExecutionPlan(command: import('@/types').ExecutionPlanSaveCommandVm) {
    return invokeCommand('save_conversation_execution_plan', { command });
  },
  recoverConversationExecutionPlanOperation(projectId: string, taskId: string, taskUuid: string, runId: string, operationId: string) {
    return invokeCommand('recover_conversation_execution_plan_operation', { projectId, taskId, taskUuid, runId, operationId });
  },
  createTask(input: CreateTaskInput) {
    return invokeCommand('create_task', { input });
  },
  saveTaskWorkflow(projectId, taskId, workflow, modelBindings = emptyWorkflowModelBindings()) {
    return invokeCommand('save_task_workflow', { projectId, taskId, input: { workflow, modelBindings } });
  },
  getWorkflowTemplates() {
    return invokeCommand('get_workflow_templates');
  },
  saveWorkflowTemplate(name: string, workflow: WorkflowDsl, modelBindings = emptyWorkflowModelBindings()) {
    return invokeCommand('save_workflow_template', { input: { name, workflow, modelBindings } });
  },
  updateWorkflowTemplate(templateId: string, workflow: WorkflowDsl, modelBindings = emptyWorkflowModelBindings()) {
    return invokeCommand('update_workflow_template', { templateId, input: { workflow, modelBindings } });
  },
  deleteWorkflowTemplate(templateId: string) {
    return invokeCommand('delete_workflow_template', { templateId });
  },
  getAutoTemplates() {
    return invokeCommand('get_auto_templates');
  },
  saveAutoTemplate(name: string, config: ConversationAutoConfigVm) {
    return invokeCommand('save_auto_template', { input: { name, config } });
  },
  updateAutoTemplate(templateId: string, name: string, config: ConversationAutoConfigVm) {
    return invokeCommand('update_auto_template', { templateId, input: { name, config } });
  },
  deleteAutoTemplate(templateId: string) {
    return invokeCommand('delete_auto_template', { templateId });
  },
  replaceAutoTemplates(templates: AutoTemplate[]) {
    return invokeCommand('replace_auto_templates', { input: { templates } });
  },
  listServerConnections() {
    return invokeCommand('list_server_connections');
  },
  getServerConnection(id: string) {
    return invokeCommand('get_server_connection', { id });
  },
  createServerConnection(input) {
    return invokeCommand('create_server_connection', { input });
  },
  updateServerConnection(id: string, input) {
    return invokeCommand('update_server_connection', { id, input });
  },
  deleteServerConnection(id: string) {
    return invokeCommand('delete_server_connection', { id });
  },
  listRecentConnections() {
    return invokeCommand('list_recent_connections');
  },
  listTerminalSessions() {
    return invokeCommand('list_terminal_sessions');
  },
  async pickDirectory() {
    if (!isTauriRuntime()) return null;
    const { open } = await import('@tauri-apps/plugin-dialog');
    return await open({ directory: true }) ?? null;
  },
  openLocalTerminal(cwd?: string | null, scopeKey?: string | null) {
    return invokeCommand('open_local_terminal', { cwd: cwd ?? null, scopeKey: scopeKey ?? null });
  },
  openRemoteTerminal(connectionId: string, scopeKey: string | null = null) {
    return invokeCommand('open_remote_terminal', { connectionId, scopeKey });
  },
  provideTerminalAuth(sessionId: string, answers: string[]) {
    return invokeCommand('provide_terminal_auth', { sessionId, answers });
  },
  openDetachedWindow(kind: import('../types').DetachedWindowKind, sessionId?: string | null) {
    return invokeCommand('open_detached_window', { kind, sessionId: sessionId ?? null });
  },
  closeDetachedWindow(label: string) {
    return invokeCommand('close_detached_window', { label });
  },
  listDetachedWindows() {
    return invokeCommand('list_detached_windows');
  },
  getTerminalHistory(sessionId: string, from?: number | null) {
    return invokeCommand('get_terminal_history', { sessionId, from: from ?? null });
  },
  writeTerminalInput(sessionId: string, base64: string) {
    return invokeCommand('write_terminal_input', { sessionId, base64 });
  },
  resizeTerminal(sessionId: string, rows: number, cols: number) {
    return invokeCommand('resize_terminal', { sessionId, rows, cols });
  },
  closeTerminalSession(sessionId: string) {
    return invokeCommand('close_terminal_session', { sessionId });
  },
  async subscribeTerminalEvents(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const listenOn = (channel: string) =>
      listen<import('../types').TerminalEventVm>(channel, (event) => {
        if (event.payload) listener(event.payload);
      });
    const unlistenOutput = await listenOn('gold-band://terminal-output');
    const unlistenExited = await listenOn('gold-band://terminal-exited');
    const unlistenAuthPrompt = await listenOn('gold-band://terminal-auth-prompt');
    const unlistenFailed = await listenOn('gold-band://terminal-failed');
    return () => {
      unlistenOutput();
      unlistenExited();
      unlistenAuthPrompt();
      unlistenFailed();
    };
  },
  async subscribeDetachedWindowClosed(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten = await listen<import('../types').DetachedWindowVm>('gold-band://detached-window-closed', () => {
      listener();
    });
    return unlisten;
  },
  getRunDetail(taskId: string, runId: string) {
    return invokeCommand('get_run_detail', { taskId, runId });
  },
  getRoundDetail(taskId: string, runId: string, roundId: string, selection?: RoundSelection) {
    return invokeCommand('get_round_detail', { taskId, runId, roundId, selection: toRoundSelectionInput(selection) });
  },
  startRun(projectId, taskId) {
    return invokeCommand('start_run', { projectId, taskId });
  },
  continueRun(projectId, taskId, runId, resumeOffer) {
    return invokeCommand('continue_run', { projectId, taskId, runId, resumeOffer });
  },
  continueConversationRuntime(projectId, taskId, runId, roundId, nodeId, attemptId, resumeOffer, outerNodeId, outerAttemptId, input, promptId, attachmentPaths) {
    return invokeCommand('continue_conversation_runtime', { projectId, taskId, runId, roundId, nodeId, attemptId, resumeOffer, outerNodeId, outerAttemptId, input, promptId, attachmentPaths });
  },
  recoverConversationRuntime(projectId, taskId, runId, roundId, nodeId, attemptId, resumeOffer) {
    return invokeCommand('recover_conversation_runtime', { projectId, taskId, runId, roundId, nodeId, attemptId, resumeOffer });
  },
  pauseRun(taskId: string, runId: string, projectId?: string | null) {
    return invokeCommand('pause_run', { taskId, runId, projectId });
  },
  stopActiveSession(projectId, taskId, runId, roundId, nodeId, attemptId, _fallback, outerNodeId, outerAttemptId, backgroundControl, expectedTurnId) {
    return invokeCommand('stop_active_session', { projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId, backgroundControl, expectedTurnId });
  },
  submitManualCheck(projectId, taskId, runId, roundId, nodeId, attemptId, outcome) {
    return invokeCommand('submit_manual_check', { projectId, taskId, runId, roundId, nodeId, attemptId, outcome });
  },
  retryCurrentNode(request: RetryCurrentNodeRequest) {
    return invokeCommand('retry_current_node', {
      projectId: request.projectId,
      taskId: request.taskId,
      runId: request.runId,
      expectedRoundId: request.expectedRoundId,
      expectedNodeId: request.expectedNodeId,
      expectedAttemptId: request.expectedAttemptId,
    });
  },
  rerunFailedNode(request: RetryCurrentNodeRequest) {
    return invokeCommand('rerun_failed_node', {
      projectId: request.projectId,
      taskId: request.taskId,
      runId: request.runId,
      expectedRoundId: request.expectedRoundId,
      expectedNodeId: request.expectedNodeId,
      expectedAttemptId: request.expectedAttemptId,
    });
  },
  getLogPage(query) {
    return invokeCommand('get_log_page', { query });
  },
  reenterAcpSession(input) {
    return invokeCommand<import('../types').AcpReentryVm>('reenter_acp_session', { input });
  },
  inspectAcpLogDamage(input) {
    return invokeCommand<import('../types').AcpLogInspectionVm>('inspect_acp_log_damage', { input });
  },
  cancelAcpLogInspection(requestId) {
    return invokeCommand<void>('cancel_acp_log_inspection', { requestId });
  },
  repairAcpLogTail(input) {
    return invokeCommand<import('../types').AcpLogRepairVm>('repair_acp_log_tail', { input });
  },
  getAcpSession(projectId, taskId, runId, roundId, nodeId, attemptId, query, _fallback, outerNodeId, outerAttemptId) {
    return invokeCommand<AcpSessionVm | null>('get_acp_session', { projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId });
  },
  getConversationTurnIndex(projectId, taskId, runId, roundId, nodeId, attemptId, branchId, afterSeq, outerNodeId, outerAttemptId) {
    return invokeCommand<import('../types').ConversationTurnIndexEntryVm[]>('get_conversation_turn_index', { projectId, taskId, runId, roundId, nodeId, attemptId, branchId: branchId ?? null, afterSeq: afterSeq ?? null, outerNodeId: outerNodeId ?? null, outerAttemptId: outerAttemptId ?? null });
  },
  getAcpActivityDetail(projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId) {
    return invokeCommand<import('../types').AcpActivityDetailVm>('get_acp_activity_detail', { projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId });
  },
  getAcpToolDetail(projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId) {
    return invokeCommand<import('../types').AcpToolDetailVm>('get_acp_tool_detail', { projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId });
  },
  getAcpImage(locator, image, thumbnail) {
    return invokeCommand<import('../types').AcpImageContentVm>('get_acp_image', { ...locator, image, thumbnail });
  },
  getAcpCompactionSummary(locator, query) {
    return invokeCommand<import('../types').AcpCompactionSummaryVm>('get_acp_compaction_summary', { ...locator, query });
  },
  getAcpActivityImages(input) {
    return invokeCommand<import('../types').AcpActivityImagesPage>('get_acp_activity_images', { input });
  },
  getTurnFileChangeSet(locator, changeSetId) {
    return invokeCommand<import('../types').TurnFileChangeSetVm>('get_turn_file_change_set', { ...locator, changeSetId });
  },
  getFileComparison(locator, changeSetId, changeId) {
    return invokeCommand<import('../types').FileComparisonVm>('get_file_comparison', { ...locator, changeSetId, changeId });
  },
  resolveTurnAttachmentFile(locator, changeSetId, attachmentId) {
    return invokeCommand<import('../types').ResolvedWorkspaceFileLinkVm>('resolve_turn_attachment_file', { ...locator, changeSetId, attachmentId });
  },
  renewAcpSessionLease(projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId) {
    return invokeCommand<number>('renew_acp_session_lease', { projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId });
  },
  submitConversationPrompt(projectId, taskId, runId, roundId, nodeId, attemptId, input, promptId, _fallback, outerNodeId, outerAttemptId, attachmentPaths) {
    return invokeCommand('submit_conversation_prompt', { projectId, taskId, runId, roundId, nodeId, attemptId, input, promptId, outerNodeId, outerAttemptId, attachmentPaths });
  },
  reorderConversationQueuedPrompts(projectId, taskId, runId, roundId, nodeId, attemptId, expectedRevision, orderedItemIds, outerNodeId, outerAttemptId) {
    return invokeCommand('reorder_conversation_queued_prompts', { projectId, taskId, runId, roundId, nodeId, attemptId, expectedRevision, orderedItemIds, outerNodeId, outerAttemptId });
  },
  getConversationQueuedPrompt(projectId, taskId, runId, roundId, nodeId, attemptId, itemId, outerNodeId, outerAttemptId) {
    return invokeCommand('get_conversation_queued_prompt', { projectId, taskId, runId, roundId, nodeId, attemptId, itemId, outerNodeId, outerAttemptId });
  },
  releaseConversationQueuedPromptEdit(projectId, taskId, runId, roundId, nodeId, attemptId, itemId, editRevision, outerNodeId, outerAttemptId) {
    return invokeCommand('release_conversation_queued_prompt_edit', { projectId, taskId, runId, roundId, nodeId, attemptId, itemId, editRevision, outerNodeId, outerAttemptId });
  },
  deleteConversationQueuedPrompt(projectId, taskId, runId, roundId, nodeId, attemptId, itemId, intent, outerNodeId, outerAttemptId) {
    return invokeCommand('delete_conversation_queued_prompt', { projectId, taskId, runId, roundId, nodeId, attemptId, itemId, intent, outerNodeId, outerAttemptId });
  },
  useConversationQueuedPrompt(projectId, taskId, runId, roundId, nodeId, attemptId, itemId, interruptActive, outerNodeId, outerAttemptId) {
    return invokeCommand('use_conversation_queued_prompt', { projectId, taskId, runId, roundId, nodeId, attemptId, itemId, interruptActive: interruptActive ?? false, outerNodeId, outerAttemptId });
  },
  setConversationPromptQueueMode(projectId, taskId, runId, roundId, nodeId, attemptId, mode, outerNodeId, outerAttemptId) {
    return invokeCommand('set_conversation_prompt_queue_mode', { projectId, taskId, runId, roundId, nodeId, attemptId, mode, outerNodeId, outerAttemptId });
  },
  clearConversationQueuedPrompts(projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId) {
    return invokeCommand('clear_conversation_queued_prompts', { projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId });
  },
  resumeConversationPromptQueue(projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId) {
    return invokeCommand('resume_conversation_prompt_queue', { projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId });
  },
  listConversationComposerDrafts(projectId, taskId) {
    return invokeCommand('list_conversation_composer_drafts', { projectId, taskId });
  },
  saveConversationComposerDraft(projectId, taskId, input, attachmentPaths) {
    return invokeCommand('save_conversation_composer_draft', { projectId, taskId, input, attachmentPaths });
  },
  getConversationComposerDraft(projectId, taskId, draftId) {
    return invokeCommand('get_conversation_composer_draft', { projectId, taskId, draftId });
  },
  deleteConversationComposerDraft(projectId, taskId, draftId) {
    return invokeCommand('delete_conversation_composer_draft', { projectId, taskId, draftId });
  },
  getPromptQueueSettings() {
    return invokeCommand('get_prompt_queue_settings');
  },
  savePromptQueueSettings(input) {
    return invokeCommand('save_prompt_queue_settings', { input });
  },
  setAcpSessionModel(projectId, taskId, runId, roundId, nodeId, attemptId, modelId, outerNodeId, outerAttemptId) {
    return invokeCommand<AcpSessionVm | null>('set_acp_session_model', { projectId, taskId, runId, roundId, nodeId, attemptId, modelId, outerNodeId, outerAttemptId });
  },
  setAcpSessionPermissionMode(projectId, taskId, runId, roundId, nodeId, attemptId, permissionModeId, outerNodeId, outerAttemptId) {
    return invokeCommand<AcpSessionVm | null>('set_acp_session_permission_mode', { projectId, taskId, runId, roundId, nodeId, attemptId, permissionModeId, outerNodeId, outerAttemptId });
  },
  setAcpSessionAutoAccept(projectId, taskId, runId, roundId, nodeId, attemptId, autoAccept, outerNodeId, outerAttemptId) {
    return invokeCommand<AcpSessionVm | null>('set_acp_session_auto_accept', { projectId, taskId, runId, roundId, nodeId, attemptId, autoAccept, outerNodeId, outerAttemptId });
  },
  respondAcpPermission(projectId, taskId, runId, roundId, nodeId, attemptId, requestId, optionId, _fallback, outerNodeId, outerAttemptId) {
    return invokeCommand<AcpSessionVm | null>('respond_acp_permission', { projectId, taskId, runId, roundId, nodeId, attemptId, requestId, optionId, outerNodeId, outerAttemptId });
  },
  respondElicitation(projectId: string | null | undefined, taskId: string, runId: string, roundId: string, nodeId: string, attemptId: string, elicitationId: string, action: string, content?: Record<string, unknown> | null, outerNodeId?: string | null, outerAttemptId?: string | null) {
    return invokeCommand<void>('respond_elicitation', { projectId, taskId, runId, roundId, nodeId, attemptId, elicitationId, action, content, outerNodeId, outerAttemptId });
  },
  listComposerHistory(locator, query) {
    return invokeCommand('list_composer_history', { locator, query });
  },
  getComposerHistoryText(locator, cursor) {
    return invokeCommand('get_composer_history_text', { locator, cursor });
  },
  getAcpRawFrames(projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId) {
    return invokeCommand('get_acp_raw_frames', { projectId, taskId, runId, roundId, nodeId, attemptId, query, outerNodeId, outerAttemptId });
  },
  showArtifact(projectId, taskId, runId, roundId, nodeId, attemptId, name, outerNodeId, outerAttemptId) {
    return invokeCommand('show_artifact', { projectId, taskId, runId, roundId, nodeId, attemptId, name, outerNodeId, outerAttemptId });
  },
  showAttachment(projectId, taskId, runId, roundId, nodeId, attemptId, name, outerNodeId, outerAttemptId) {
    return invokeCommand('show_attachment', { projectId, taskId, runId, roundId, nodeId, attemptId, name, outerNodeId, outerAttemptId });
  },
  showConversationAttachment(projectId: string, taskId: string, name: string) {
    return invokeCommand('show_conversation_attachment', { projectId, taskId, name });
  },
  showConversationMessageAttachment(projectId: string, taskId: string, runId: string, roundId: string, nodeId: string, attemptId: string, name: string, path: string, outerNodeId?: string | null, outerAttemptId?: string | null) {
    return invokeCommand('show_conversation_message_attachment', { projectId, taskId, runId, roundId, nodeId, attemptId, name, path, outerNodeId, outerAttemptId });
  },
  showWorkerRef(taskId: string, runId: string, roundId: string, nodeId: string, attemptId: string, outerNodeId?: string | null, outerAttemptId?: string | null) {
    return invokeCommand('show_worker_ref', { taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId });
  },
  saveDesktopPreferences(appearance: AppearancePreference, personalization: PersonalizationPreference, language: DesktopLanguage, useLocalClaude: boolean, verboseLogging: boolean, browser) {
    return invokeCommand<PreferencesVm>('save_desktop_preferences', { appearance, personalization, language, useLocalClaude, verboseLogging, browser }).then(withWallpaperAssetUrls);
  },
  applyDesktopZoom(percent: number) {
    return invokeCommand<number>('apply_desktop_zoom', { percent });
  },
  saveInterfaceZoomPercent(percent: number) {
    return invokeCommand<PreferencesVm>('save_interface_zoom_percent', { input: { percent } }).then(withWallpaperAssetUrls);
  },
  saveWorkflowGraphDirection(direction: import('../types').WorkflowGraphDirectionPreference) {
    return invokeCommand<PreferencesVm>('save_workflow_graph_direction', { input: { direction } }).then(withWallpaperAssetUrls);
  },
  saveDesktopAvatar(input) {
    return invokeCommand<PreferencesVm>('save_desktop_avatar', { input }).then(withWallpaperAssetUrls);
  },
  selectRecentDesktopAvatar(kind, avatarId) {
    return invokeCommand<PreferencesVm>('select_recent_desktop_avatar', { kind, avatarId }).then(withWallpaperAssetUrls);
  },
  saveDesktopAvatarShape(kind, shape) {
    return invokeCommand<PreferencesVm>('save_desktop_avatar_shape', { kind, shape }).then(withWallpaperAssetUrls);
  },
  clearDesktopAvatar(kind) {
    return invokeCommand<PreferencesVm>('clear_desktop_avatar', { kind }).then(withWallpaperAssetUrls);
  },
  async importDesktopWallpaper(colorScheme) {
    const { open } = await import('@tauri-apps/plugin-dialog');
    const sourcePath = await open({
      multiple: false,
      directory: false,
      filters: [{ name: 'Images', extensions: ['png', 'jpg', 'jpeg', 'webp'] }],
    });
    if (!sourcePath || Array.isArray(sourcePath)) return null;
    return invokeCommand<PreferencesVm>('import_desktop_wallpaper', {
      input: { sourcePath, colorScheme },
    }).then(withWallpaperAssetUrls);
  },
  selectRecentDesktopWallpaper(colorScheme, wallpaperId) {
    return invokeCommand<PreferencesVm>('select_recent_desktop_wallpaper', { input: { colorScheme, wallpaperId } }).then(withWallpaperAssetUrls);
  },
  saveDesktopWallpaperOpacity(colorScheme, opacityPercent) {
    return invokeCommand<PreferencesVm>('save_desktop_wallpaper_opacity', { input: { colorScheme, opacityPercent } }).then(withWallpaperAssetUrls);
  },
  saveDesktopWallpaperFit(colorScheme, fit) {
    return invokeCommand<PreferencesVm>('save_desktop_wallpaper_fit', { input: { colorScheme, fit } }).then(withWallpaperAssetUrls);
  },
  restoreThemeDesktopWallpaper(colorScheme) {
    return invokeCommand<PreferencesVm>('restore_theme_desktop_wallpaper', { input: { colorScheme } }).then(withWallpaperAssetUrls);
  },
  clearDesktopWallpaper(colorScheme) {
    return invokeCommand<PreferencesVm>('clear_desktop_wallpaper', { input: { colorScheme } }).then(withWallpaperAssetUrls);
  },
  deleteRecentDesktopWallpaper(wallpaperId) {
    return invokeCommand<PreferencesVm>('delete_recent_desktop_wallpaper', { input: { wallpaperId } }).then(withWallpaperAssetUrls);
  },
  selectThemeDesktopWallpaper(colorScheme, assetId) {
    return invokeCommand<PreferencesVm>('select_theme_desktop_wallpaper', { input: { colorScheme, assetId } }).then(withWallpaperAssetUrls);
  },
  saveUpdaterSettings(overrideUrl: string | null) {
    const normalized = overrideUrl?.trim() ? overrideUrl.trim() : null;
    return invokeCommand('save_updater_settings', { overrideUrl: normalized });
  },
  updateNotificationAttention(input) {
    return invokeCommand('update_notification_attention', { input });
  },
  getMetricsSettings() {
    return invokeCommand<MetricsSettingsVm>('get_metrics_settings');
  },
  saveMetricsSettings(enabled: boolean, metricsBaseUrl: string | null, apiKey: string | null) {
    return invokeCommand<MetricsSettingsVm>('save_metrics_settings', { enabled, metricsBaseUrl, apiKey });
  },
  getMulticaSettings() {
    return invokeCommand<MulticaSettingsVm & { bindingGeneration: number }>('get_multica_settings');
  },
  connectMultica() {
    return invokeCommand<MulticaSettingsVm>('connect_multica');
  },
  disconnectMultica() {
    return invokeCommand<MulticaSettingsVm>('disconnect_multica');
  },
  saveMulticaConnectionAddress(baseUrl: string | null, appUrl: string | null) {
    return invokeCommand<MulticaSettingsVm>('save_multica_connection_address', { baseUrl, appUrl });
  },
  cancelMulticaConnect() {
    return invokeCommand<void>('cancel_multica_connect');
  },
  requestMulticaWorkspaceSync() {
    return invokeCommand<void>('request_multica_workspace_sync');
  },
  getMulticaAutoExecuteSettings() {
    return invokeCommand<import('@/types').MulticaAutoExecuteSettingsVm>('get_multica_auto_execute_settings');
  },
  saveMulticaAutoExecuteProject(entry) {
    return invokeCommand<import('@/types').MulticaAutoExecuteSettingsVm>('save_multica_auto_execute_project', { entry });
  },
  saveMulticaAutoExecuteConcurrency(value) {
    return invokeCommand<import('@/types').MulticaAutoExecuteSettingsVm>('save_multica_auto_execute_concurrency', { value });
  },
  getRemoteTaskBoard(query) {
    return invokeCommand<RemoteTaskBoardPageVm>('get_remote_task_board', { query });
  },
  getRemoteTaskOptions(query) {
    return invokeCommand<RemoteTaskOptionsPageVm>('get_remote_task_options', { query });
  },
  getRemoteIssueProgress(locator) {
    return invokeCommand<RemoteIssueProgressVm>('get_remote_issue_progress', { locator });
  },
  previewRemoteQueuedTask(locator) {
    return invokeCommand<RemoteQueuePreviewVm>('preview_remote_queued_task', { locator });
  },
  startRemoteQueuedTask(request) {
    return invokeCommand<StartRemoteTaskVm>('start_remote_queued_task', { request });
  },
  listLocalPendingSubmissions(query) {
    return invokeCommand<LocalPendingPageVm>('list_local_pending_submissions', { query });
  },
  continueRemoteTask(run) {
    return invokeCommand<void>('continue_remote_task', { run });
  },
  abandonRemoteTask(run) {
    return invokeCommand<void>('abandon_remote_task', { run });
  },
  acknowledgeLocalDelivery(request) {
    return invokeCommand<void>('acknowledge_local_delivery', { request });
  },
  reviewLocalDelivery(request: LocalDeliveryReviewRequest) {
    return invokeCommand<LocalDeliveryDraftVm>('review_local_delivery', { request });
  },
  submitLocalDelivery(request: LocalDeliveryReviewRequest) {
    return invokeCommand<LocalDeliveryDraftVm>('submit_local_delivery', { request });
  },
  getLocalDeliveryState(run) {
    return invokeCommand<LocalRunDeliveryVm | null>('get_local_delivery_state', { run });
  },
  readLocalDeliveryFile(request: LocalDeliveryFileRequest) {
    return invokeCommand<ContentVm>('read_local_delivery_file', { request });
  },
  exportLocalDeliveryFile(request: LocalDeliveryFileExportRequest) {
    return invokeCommand<void>('export_local_delivery_file', { request });
  },
  async pickSaveDestination(defaultName) {
    const { save } = await import('@tauri-apps/plugin-dialog');
    return save({ defaultPath: defaultName });
  },
  getRemoteExecutionSummary(workspaceId) {
    return invokeCommand<RemoteExecutionSummaryVm>('get_remote_execution_summary', { workspaceId });
  },
  getRemoteExecutionHistory(workspaceId) {
    return invokeCommand<RemoteExecutionSummaryVm>('get_remote_execution_history', { workspaceId });
  },
  removeRemoteCompletedTask(remoteTaskId, workspaceId, bindingGeneration, locator, origin) {
    return invokeCommand<boolean>('remove_remote_completed_task', { remoteTaskId, workspaceId, bindingGeneration, locator, origin });
  },
  async pickLocalDirectory() {
    const { open } = await import('@tauri-apps/plugin-dialog');
    return open({ directory: true });
  },
  setActiveMulticaWorkspace(workspaceId: string) {
    return invokeCommand<MulticaSettingsVm>('set_active_multica_workspace', { workspaceId });
  },
  listRemoteSkills(workspaceId: string) {
    return invokeCommand<RemoteSkillListItemVm[]>('list_remote_skills', { workspaceId });
  },
  getRemoteSkillDetail(workspaceId: string, skillId: string) {
    return invokeCommand<RemoteSkillDetailVm>('get_remote_skill_detail', { workspaceId, skillId });
  },
  pullRemoteSkills(workspaceId, skillIds, notify) {
    const events = new Channel<RemoteSkillPullEventVm>(notify);
    return invokeCommand<RemoteSkillPullReportVm>('pull_remote_skills', { workspaceId, skillIds, events });
  },
  cancelRemoteSkillPull(registration) {
    return invokeCommand<void>('cancel_remote_skill_pull', { registration });
  },
  recordActivity() {
    return invokeCommand('record_activity');
  },
  reportFrontendError(input) {
    return invokeCommand('report_frontend_error', { input });
  },
  getUpdateStatus() {
    return invokeCommand('get_update_status');
  },
  markSettingsUpdateSeen(version: string) {
    return invokeCommand('mark_settings_update_seen', { version });
  },
  markSettingsAdvancedUpdateSeen(version: string) {
    return invokeCommand('mark_settings_advanced_update_seen', { version });
  },
  checkUpdateManual() {
    return invokeCommand('check_update_manual');
  },
  startUpdateInstall() {
    return invokeCommand('start_update_install');
  },
  // ── Conversation UI ──
  saveDesktopUiMode(mode) {
    return invokeCommand('save_desktop_ui_mode', { mode });
  },
  trustRemoteImageHosts(hosts) {
    return invokeCommand<RemoteImageTrustVm>('trust_remote_image_hosts', { hosts });
  },
  revokeRemoteImageHost(host) {
    return invokeCommand<RemoteImageTrustVm>('revoke_remote_image_host', { host });
  },
  getConversationSidebarBootstrap() {
    return invokeCommand<ConversationSidebarBootstrapVm>('get_conversation_sidebar_bootstrap');
  },
  getGenerationHistoryPage(input) {
    return invokeCommand<ConversationRecentTaskPageVm>('get_generation_history_page', { ...input });
  },
  getConversationTaskPage(projectId, cursor, limit) {
    return invokeCommand<ConversationTaskPageVm>('get_conversation_task_page', { projectId, cursor, limit });
  },
  getConversationTaskSummary(projectId, taskId, taskUuid) {
    return invokeCommand<ConversationTaskRowVm>('get_conversation_task_summary', { projectId, taskId, taskUuid });
  },
  getConversationPinnedTaskPage(cursor, limit) {
    return invokeCommand<ConversationPinnedTaskPageVm>('get_conversation_pinned_task_page', { cursor, limit });
  },
  getConversationRecentTaskPage(cursor, limit) {
    return invokeCommand<ConversationRecentTaskPageVm>('get_conversation_recent_task_page', { cursor, limit });
  },
  getConversationRunSummaryPage(projectId, taskId, cursor, limit) {
    return invokeCommand<ConversationRunSummaryPageVm>('get_conversation_run_summary_page', { projectId, taskId, cursor, limit });
  },
  acknowledgeConversationTerminalResult(projectId, taskId, eventId) {
    return invokeCommand('acknowledge_conversation_terminal_result', {
      input: { projectId, taskId, eventId },
    });
  },
  markConversationTaskUnread(projectId, taskId, taskUuid) {
    return invokeCommand<ConversationTerminalResultVm>('mark_conversation_task_unread', {
      input: { projectId, taskId, taskUuid },
    });
  },
  async subscribeScheduledNotifications(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ScheduledNotificationEventVm>(SCHEDULED_NOTIFICATION_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  sendScheduledNativeNotification(input: ScheduledNativeNotificationInputVm) {
    return invokeCommand('send_scheduled_native_notification', { input });
  },
  getScheduledRuntimeSettings() {
    return invokeCommand('get_scheduled_runtime_settings');
  },
  saveScheduledRuntimeSettings(input) {
    return invokeCommand('save_scheduled_runtime_settings', { input });
  },
  getImSettings() {
    return invokeCommand<ImSettingsVm>('get_im_settings');
  },
  startWeComScanAuthorization(sessionId) {
    return invokeCommand('start_wecom_scan_authorization', { input: { sessionId } });
  },
  completeWeComScanAuthorization(sessionId) {
    return invokeCommand<ImSettingsVm>('complete_wecom_scan_authorization', { input: { sessionId } });
  },
  cancelWeComScanAuthorization(sessionId) {
    return invokeCommand('cancel_wecom_scan_authorization', { input: { sessionId } });
  },
  startFeishuScanAuthorization(sessionId, mode) {
    return invokeCommand('start_feishu_scan_authorization', { input: { sessionId, mode } });
  },
  completeFeishuScanAuthorization(sessionId) {
    return invokeCommand<ImSettingsVm>('complete_feishu_scan_authorization', { input: { sessionId } });
  },
  cancelFeishuScanAuthorization(sessionId) {
    return invokeCommand('cancel_feishu_scan_authorization', { input: { sessionId } });
  },
  setImChannelEnabled(input) {
    return invokeCommand<ImSettingsVm>('set_im_channel_enabled', { input });
  },
  saveImNotificationPreferences(input) {
    return invokeCommand<ImSettingsVm>('save_im_notification_preferences', { input });
  },
  resetImChannelBinding(input) {
    return invokeCommand<ImSettingsVm>('reset_im_channel_binding', { input });
  },
  reconnectImChannel(input) {
    return invokeCommand<ImChannelSnapshotVm>('reconnect_im_channel', { input });
  },
  deleteImChannel(kind) {
    return invokeCommand<DeleteImChannelResultVm>('delete_im_channel', { input: { kind } });
  },
  async subscribeImChannelStateUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ImChannelSnapshotVm>('im-channel-state-updated', (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeScheduledTaskUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ScheduledTaskUpdatedEventVm>(SCHEDULED_TASK_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeScheduledOccurrenceUpdates(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen<ScheduledOccurrenceUpdatedEventVm>(SCHEDULED_OCCURRENCE_UPDATED_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  listScheduledTasks(projectId) {
    return invokeCommand<import('../types').ScheduledTaskVm[]>('list_scheduled_tasks', { projectId });
  },
  setScheduledTaskEnabled(projectId, scheduledTaskId, enabled) {
    return invokeCommand<import('../types').ScheduledTaskVm>('set_scheduled_task_enabled', { projectId, scheduledTaskId, enabled });
  },
  createScheduledTask(input) {
    return invokeCommand<import('../types').ScheduledTaskVm>('create_scheduled_task', { input });
  },
  getScheduledTask(projectId, scheduledTaskId) {
    return invokeCommand<import('../types').ScheduledTaskEditVm>('get_scheduled_task', { projectId, scheduledTaskId });
  },
  updateScheduledTask(input) {
    return invokeCommand<import('../types').ScheduledTaskEditVm>('update_scheduled_task', { input });
  },
  deleteScheduledTask(projectId, scheduledTaskId) {
    return invokeCommand<void>('delete_scheduled_task', { projectId, scheduledTaskId });
  },
  listScheduledExecutionHistory(projectId, scheduledTaskId, cursor, anchor) {
    return invokeCommand<import('../types').ScheduledExecutionHistoryPageVm>('list_scheduled_execution_history', { projectId, scheduledTaskId, cursor, taskId: anchor?.taskId, runId: anchor?.runId });
  },
  deleteScheduledExecutionHistory(items) {
    return invokeCommand<import('../types').ScheduledExecutionHistoryDeleteResultVm[]>('delete_scheduled_execution_history', { items });
  },
  getScheduledTaskDiagnostics(projectId, scheduledTaskId) {
    return invokeCommand<ScheduledTaskDiagnosticsVm>('get_scheduled_task_diagnostics', { projectId, scheduledTaskId });
  },
  runScheduledTaskNow(projectId, scheduledTaskId) {
    return invokeCommand<RunScheduledTaskResultVm>('run_scheduled_task_now', { projectId, scheduledTaskId });
  },
  setAcpSessionConfigOption(projectId, taskId, runId, roundId, nodeId, attemptId, optionId, optionValue, outerNodeId, outerAttemptId) {
    return invokeCommand<AcpSessionVm | null>('set_acp_session_config_option', { projectId, taskId, runId, roundId, nodeId, attemptId, optionId, optionValue, outerNodeId, outerAttemptId });
  },
  getConversationWorkspaces() {
    return invokeCommand<ConversationWorkspaceVm[]>('get_conversation_workspaces');
  },
  getConversationRun(projectId, taskId, runId, selectedSessionKey) {
    return invokeCommand<ConversationRunVm>('get_conversation_run', { projectId, taskId, runId, selectedSessionKey });
  },
  /** Binds a connection to the conversation run; resolves with the non-secret spec. */
  bindConversationConnection(projectId, taskId, runId, connectionId) {
    return invokeCommand<ConnectionRefVm>('bind_conversation_connection', { projectId, taskId, runId, connectionId });
  },
  /** Removes a connection from the conversation run; resolves whether it was bound. */
  unbindConversationConnection(projectId, taskId, runId, connectionId) {
    return invokeCommand<boolean>('unbind_conversation_connection', { projectId, taskId, runId, connectionId });
  },
  validateConversationCreate(input) {
    return invokeCommand<ConversationValidationResultVm>('validate_conversation_create', { input });
  },
  createConversationRun(input) {
    return invokeCommand<ConversationCreateResultVm>('create_conversation_run', { input });
  },
  forgeSourceDigest(projectId, taskId, session) {
    return invokeCommand<ForgeSourceDigestVm>('forge_source_digest', { projectId, taskId, session: session ?? null });
  },
  forgeItemsDigest(projectId, items) {
    return invokeCommand<ForgeSourceSummaryVm[]>('forge_items_digest', { projectId, items });
  },
  forgeGetSpec(projectId, taskId, taskUuid) {
    return invokeCommand<ForgeSpecVm | null>('forge_get_spec', { projectId, taskId, taskUuid });
  },
  forgeGetSpecSummary(projectId, taskId, taskUuid) {
    return invokeCommand<ForgeSpecSummaryVm | null>('forge_get_spec_summary', { projectId, taskId, taskUuid });
  },
  forgeConfirmGeneration(projectId, taskId, taskUuid, revision, promptId, decisions) {
    return invokeCommand<ForgeSpecVm>('forge_confirm_generation', { projectId, taskId, taskUuid, revision, promptId, ...(decisions ? { decisions } : {}) });
  },
  forgeReviewDependencies(projectId, taskId, taskUuid, revision, decisions) {
    return invokeCommand<ForgeSpecVm>('forge_review_dependencies', { projectId, taskId, taskUuid, revision, decisions });
  },
  forgeReviewAnswerDefinition(projectId, taskId, taskUuid, revision) {
    return invokeCommand<ForgeSpecVm>('forge_review_answer_definition', { projectId, taskId, taskUuid, revision });
  },
  forgeRecordAnswers(projectId, taskId, taskUuid, revision, answers) {
    return invokeCommand<ForgeSpecVm>('forge_record_answers', { projectId, taskId, taskUuid, revision, answers });
  },
  pickWorkflowDependency(projectId, kind) {
    return invokeCommand<import('../types').WorkflowDependency | null>('pick_workflow_dependency', { projectId, kind });
  },
  listWorkflowDependencyServers(projectId) {
    return invokeCommand<Array<{ id: string; name: string }>>('list_workflow_dependency_servers', { projectId });
  },
  checkWorkflowDependency(projectId, target) {
    return invokeCommand<void>('check_workflow_dependency', { projectId, target });
  },
  grantWorkflowDependency(projectId, target, grant) {
    return invokeCommand<boolean>('grant_workflow_dependency', { projectId, target, grant });
  },
  revokeWorkflowDependency(projectId, target) {
    return invokeCommand<void>('revoke_workflow_dependency', { projectId, target });
  },
  forgeSaveSpec(projectId, taskId, spec, taskUuid) {
    return invokeCommand<ForgeSpecVm>('forge_save_spec', { projectId, taskId, spec, taskUuid });
  },
  forgeCompile(projectId, spec, task, repairAttempt = 1, copy) {
    return invokeCommand<ForgeCompileOutcomeVm>('forge_compile', { projectId, spec, taskId: task?.taskId ?? null, taskUuid: task?.taskUuid ?? null, repairAttempt, copy });
  },
  importPluginAsset(input) { return invokeCommand<void>('import_plugin_asset', { input }); },
  forgetWorkBuddySource(projectId, pluginId) {
    return invokeCommand<boolean>('forget_workbuddy_source', { projectId, pluginId });
  },
  selectWorkBuddySource(projectId) {
    return invokeCommand<InstalledPluginVm | null>('select_workbuddy_source', { projectId });
  },
  listInstalledPlugins(projectId) {
    return invokeCommand<InstalledPluginVm[]>('list_installed_plugins', { projectId: projectId ?? null });
  },
  forgeFromWorkflow(templateId) {
    return invokeCommand<ForgeSpecVm>('forge_from_workflow', { templateId });
  },
  forgeLaunchTrial(projectId, taskId, taskUuid) {
    return invokeCommand('forge_launch_trial', { projectId, taskId, taskUuid });
  },
  forgeStartTrial(projectId, templateId, revision, intent, owner) {
    return invokeCommand<ForgeSessionCreatedVm>('forge_start_trial', { projectId, templateId, revision, intent, ...owner });
  },
  forgeSetStageFailure(projectId, taskId, stageId, onFailure, taskUuid, expected) {
    return invokeCommand<ForgeSpecVm>('forge_set_stage_failure', { projectId, taskId, stageId, onFailure, taskUuid, expected });
  },
  forgeSetGroupFailure(projectId, taskId, taskUuid, groupId, onFailure, expected) {
    return invokeCommand<ForgeSpecVm>('forge_set_group_failure', { projectId, taskId, taskUuid, groupId, onFailure, expected });
  },
  rerunConversationTask(projectId, taskId) {
    return invokeCommand<ConversationRunVm>('rerun_conversation_task', { projectId, taskId });
  },
  updateTaskMetadata(projectId, taskId, taskUuid, title, description) {
    return invokeCommand<ConversationTaskRowVm>('update_task_metadata', { projectId, taskId, taskUuid, title, description });
  },
  deleteConversationTask(projectId, taskId, taskUuid) {
    return invokeCommand<ConversationSidebarBootstrapVm>('delete_conversation_task', { projectId, taskId, taskUuid });
  },
  setConversationResident(projectId, taskId, resident) {
    return invokeCommand<ConversationTaskRowVm>("set_conversation_resident", { projectId, taskId, resident });
  },
  pinConversation(projectId, taskId) {
    return invokeCommand<ConversationSidebarBootstrapVm>('pin_conversation', { projectId, taskId });
  },
  unpinConversation(projectId, taskId) {
    return invokeCommand<ConversationSidebarBootstrapVm>('unpin_conversation', { projectId, taskId });
  },
  reorderPinnedConversations(pins) {
    return invokeCommand<ConversationSidebarBootstrapVm>('reorder_pinned_conversations', { ordered: pins.map((p) => ({ project_id: p.projectId, task_id: p.taskId, order: 0 })) });
  },
  searchConversationTasks(query, limit) {
    return invokeCommand<ConversationSearchResultVm[]>('search_conversation_tasks', { query, limit });
  },
  getConversationRunMode(projectId) {
    return invokeCommand<ConversationRunModeVm | null>('get_conversation_run_mode', { projectId });
  },
  saveConversationRunMode(projectId, settings) {
    return invokeCommand('save_conversation_run_mode', { projectId, settings });
  },
  chooseConversationWorkspace() {
    return invokeCommand<ConversationWorkspaceVm>('choose_conversation_workspace');
  },
  async addConversationWorkspace() {
    const { open } = await import('@tauri-apps/plugin-dialog');
    const path = await open({ directory: true });
    if (!path) {
      throw new Error('workspace.cancelled');
    }
    return invokeCommand<ConversationSidebarBootstrapVm>('add_conversation_workspace', { path });
  },
  removeConversationWorkspace(projectId) {
    return invokeCommand<ConversationSidebarBootstrapVm>('remove_conversation_workspace', { projectId });
  },
  syncConversationWorkspace(workspacePath) {
    return invokeCommand<ConversationSidebarBootstrapVm>('sync_conversation_workspace', { workspacePath });
  },
  saveConversationPreference(key, value) {
    return invokeCommand('save_conversation_preference', { key, value });
  },
  saveLastConversationWorkspace(projectId) {
    return invokeCommand('save_last_conversation_workspace', { projectId });
  },
  listWorkspaceDirectory(root, relativePath) {
    return invokeCommand('list_workspace_directory', { input: { ...root, relativePath } });
  },
  openWorkspacePathInFileManager(root, relativePath = '') {
    return invokeCommand('open_workspace_path_in_file_manager', { input: { ...root, relativePath } });
  },
  createWorkspaceEntry(input) {
    return invokeCommand('create_workspace_entry', { input });
  },
  renameWorkspaceEntry(root, relativePath, newName) {
    return invokeCommand('rename_workspace_entry', { input: { ...root, relativePath, newName } });
  },
  moveWorkspaceEntry(root, relativePath, targetParentRelativePath) {
    return invokeCommand('move_workspace_entry', { input: { ...root, relativePath, targetParentRelativePath } });
  },
  copyWorkspaceEntry(root, relativePath, targetParentRelativePath) {
    return invokeCommand('copy_workspace_entry', { input: { ...root, relativePath, targetParentRelativePath } });
  },
  deleteWorkspaceEntry(root, relativePath) {
    return invokeCommand('delete_workspace_entry', { input: { ...root, relativePath } });
  },
  restoreWorkspaceEntry(root, receiptId) {
    return invokeCommand('restore_workspace_entry', { input: { ...root, receiptId } });
  },
  listConversationDirectory(input) {
    return invokeCommand('list_conversation_directory', { input });
  },
  openConversationDirectoryPathInFileManager(input) {
    return invokeCommand('open_conversation_directory_path_in_file_manager', { input });
  },
  readConversationDirectoryFile(input) { return invokeCommand('read_conversation_directory_file', { input }); },
  searchWorkspaceFiles(root, query, requestId, limit, scopeRelativePath = null) {
    return invokeCommand('search_workspace_files', { input: { ...root, query, requestId, limit, scopeRelativePath } });
  },
  resolveWorkspaceFileLink(root, rawHref, baseCanonicalPath = null) {
    return invokeCommand('resolve_workspace_file_link', { input: { ...root, rawHref, baseCanonicalPath } });
  },
  readFileResource(root, canonicalPath, externalAccessToken = null, preferSource = false) {
    return invokeCommand('read_file_resource', { input: { ...root, canonicalPath, externalAccessToken, preferSource } });
  },
  resolveMarkdownImage(input) {
    return invokeCommand('resolve_markdown_image', { input });
  },
  writeFileResource(input) {
    return invokeCommand('write_file_resource', { input });
  },
  releaseWorkspaceFilePreview(token) {
    return invokeCommand('release_workspace_file_preview', { input: { token } });
  },
  renewExternalFileAccess(token) {
    return invokeCommand('renew_external_file_access', { input: { token } });
  },
  releaseExternalFileAccess(token) {
    return invokeCommand('release_external_file_access', { input: { token } });
  },
  startWorkspaceFileWatch(root) {
    return invokeCommand('start_workspace_file_watch', { input: root });
  },
  stopWorkspaceFileWatch(root) {
    return invokeCommand('stop_workspace_file_watch', { input: root });
  },
  workspaceFilePreviewUrl(token, staticFrame = false) {
    return convertFileSrc(staticFrame ? `${token}/static` : token, 'gold-band-preview');
  },
  async openExternalUrl(url) {
    const { openUrl } = await import('@tauri-apps/plugin-opener');
    await openUrl(url);
  },
  browserCreatePage(input) {
    return invokeCommand('browser_create_page', { input });
  },
  browserResolveLocalHtml(input) {
    return invokeCommand('browser_resolve_local_html', { input });
  },
  browserOpenInSystemBrowser(url) {
    return invokeCommand('browser_open_in_system_browser', { input: { url } });
  },
  browserSetBounds(input) {
    return invokeCommand('browser_set_bounds', { input });
  },
  browserShowPage(input) {
    return invokeCommand('browser_show_page', { input });
  },
  browserHidePage(input) {
    return invokeCommand('browser_hide_page', { input });
  },
  browserHideAll() {
    return invokeCommand('browser_hide_all');
  },
  browserShowAddressSuggestions(input) {
    return invokeCommand('browser_show_address_suggestions', { input });
  },
  browserHideAddressSuggestions(input) {
    return invokeCommand('browser_hide_address_suggestions', { input });
  },
  browserNavigate(input) {
    return invokeCommand('browser_navigate', { input });
  },
  browserAllowLocalAccess(input) {
    return invokeCommand('browser_allow_local_access', { input });
  },
  browserGoBack(input) {
    return invokeCommand('browser_go_back', { input });
  },
  browserGoForward(input) {
    return invokeCommand('browser_go_forward', { input });
  },
  browserReload(input) {
    return invokeCommand('browser_reload', { input });
  },
  browserStop(input) {
    return invokeCommand('browser_stop', { input });
  },
  browserClosePage(input) {
    return invokeCommand('browser_close_page', { input });
  },
  browserSetViewMode(input) {
    return invokeCommand('browser_set_view_mode', { input });
  },
  browserDiscardAll() {
    return invokeCommand('browser_discard_all');
  },
  browserListHistory() {
    return invokeCommand('browser_list_history');
  },
  browserDeleteHistory(input) {
    return invokeCommand('browser_delete_history', { input });
  },
  browserListBookmarks() {
    return invokeCommand('browser_list_bookmarks');
  },
  browserAddBookmark(input) {
    return invokeCommand('browser_add_bookmark', { input });
  },
  browserRemoveBookmark(input) {
    return invokeCommand('browser_remove_bookmark', { input });
  },
  browserReorderBookmarks(input) {
    return invokeCommand('browser_reorder_bookmarks', { input });
  },
  async subscribeBrowserHistoryEvents(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await listen('gold-band://browser-history', () => {
      listener();
    });
    return () => unlisten();
  },
  async subscribeBrowserPageEvents(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await getCurrentWebview().listen<import('./client').BrowserPageNativeEventVm>('gold-band://browser-page', (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  async subscribeBrowserAddressSuggestionActions(listener) {
    if (!isTauriRuntime()) return noopUnlisten;
    const unlisten: UnlistenFn = await getCurrentWebview().listen<import('./client').BrowserAddressSuggestionActionVm>(BROWSER_ADDRESS_SUGGESTION_ACTION_EVENT, (event) => {
      if (event.payload) listener(event.payload);
    });
    return () => unlisten();
  },
  openFileWithSystemApp(input) {
    return invokeCommand('open_file_with_system_app', { input });
  },
  readTablePage(input: ReadTablePageInput) {
    return invokeCommand<TablePageVm>('read_table_page', { input });
  },
  listExternalApps(forceRefresh = false) {
    return invokeCommand<ExternalAppEntryVm[]>('list_external_apps', { forceRefresh });
  },
  externalAppIcon(appId: string) {
    return invokeCommand<string | null>('external_app_icon', { appId });
  },
  async pickExternalAppExecutable(filterName: string) {
    const { open } = await import('@tauri-apps/plugin-dialog');
    // Start where shortcuts live instead of the system directory a bare dialog opens in.
    const defaultPath = await invokeCommand<string | null>('external_app_picker_directory').catch(() => null) ?? undefined;
    const picked = await open({ multiple: false, directory: false, defaultPath, filters: [{ name: filterName, extensions: ['exe', 'bat', 'cmd', 'lnk', 'app', 'sh'] }] });
    if (typeof picked !== 'string') return null;
    // The version resource names the program the way its publisher does ("Visual Studio Code");
    // a program without one is named by its file.
    const description = await invokeCommand<string | null>('describe_executable', { path: picked }).catch(() => null);
    const label = description?.trim() || picked.replace(/\\/g, '/').split('/').pop()?.replace(/\.(?:exe|bat|cmd|lnk)$/i, '') || picked;
    return { path: picked, label };
  },
  openWithExternalApp(input: OpenWithExternalAppInput) {
    return invokeCommand('open_with_external_app', { input });
  },
  getExternalAppPreferences() {
    return invokeCommand<ExternalAppPreferencesVm>('get_external_app_preferences');
  },
  saveExternalAppPreferences(input: ExternalAppPreferencesVm) {
    return invokeCommand<ExternalAppPreferencesVm>('save_external_app_preferences', { input });
  },
  copyImageToClipboard(input) {
    return invokeCommand('copy_image_to_clipboard', { source: input.source });
  },
  async saveImageAs(input) {
    const { save } = await import('@tauri-apps/plugin-dialog');
    const extension = input.fileName.includes('.')
      ? input.fileName.slice(input.fileName.lastIndexOf('.') + 1).toLowerCase()
      : '';
    const destinationPath = await save({
      defaultPath: input.fileName,
      filters: extension ? [{ name: 'Image', extensions: [extension] }] : undefined,
    });
    if (!destinationPath) return false;
    await invokeCommand('save_image_as', {
      input: { source: input.source, destinationPath },
    });
    return true;
  },
  async pickAttachmentFiles() {
    const { open } = await import('@tauri-apps/plugin-dialog');
    const result = await open({ multiple: true });
    if (!result) return [];
    const paths = Array.isArray(result) ? result : [result];
    const files = await invokeCommand<import('./client').AttachmentFileRef[]>('stat_attachment_files', { paths });
    return files.map((file) => ({
      ...file,
      previewUrl: file.previewUrl ? convertFileSrc(file.previewUrl, 'gold-band-preview') : null,
      contentUrl: file.contentUrl ? convertFileSrc(file.contentUrl, 'gold-band-preview') : null,
    }));
  },
  async statAttachmentFiles(paths) {
    const files = await invokeCommand<import('./client').AttachmentFileRef[]>('stat_attachment_files', { paths });
    return files.map((file) => ({
      ...file,
      previewUrl: file.previewUrl ? convertFileSrc(file.previewUrl, 'gold-band-preview') : null,
      contentUrl: file.contentUrl ? convertFileSrc(file.contentUrl, 'gold-band-preview') : null,
    }));
  },
  materializeConversationAttachments(files) {
    return invokeCommand('materialize_conversation_attachments', { input: { files } });
  },
  openInFileManager(projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId) {
    return invokeCommand('open_in_file_manager', { projectId, taskId, runId, roundId, nodeId, attemptId, outerNodeId, outerAttemptId });
  },
  // ── MCP & SKILL management ──
  listMcpServers() {
    return invokeCommand('list_mcp_servers');
  },
  addMcpServer(jsonContent: string) {
    return invokeCommand('add_mcp_server', { jsonContent });
  },
  updateMcpServer(id: string, jsonContent: string) {
    return invokeCommand('update_mcp_server', { id, jsonContent });
  },
  deleteMcpServer(id: string) {
    return invokeCommand('delete_mcp_server', { id });
  },
  toggleMcpServer(id: string, enabled: boolean) {
    return invokeCommand('toggle_mcp_server', { id, enabled });
  },
  checkMcpServerHealth(id: string) {
    return invokeCommand('check_mcp_server_health', { id });
  },
  listMcpTools(id: string) {
    return invokeCommand('list_mcp_tools', { id });
  },
  listGlobalSkills() {
    return invokeCommand('list_global_skills');
  },
  listSkills() {
    return invokeCommand('list_skills');
  },
  listProjectSkills(workspacePath: string) {
    return invokeCommand('list_project_skills', { workspacePath });
  },
  readSkill(name: string, source: string, workspacePath?: string | null, directoryPath?: string | null) {
    return invokeCommand('read_skill', { name, source, workspacePath, directoryPath });
  },
  writeSkill(
    name: string,
    source: string,
    content: string,
    workspacePath?: string | null,
    oldName?: string | null,
    directoryPath?: string | null,
    syncTargets?: string[] | null,
  ) {
    return invokeCommand('write_skill', { name, source, content, workspacePath, oldName, directoryPath, syncTargets });
  },
  deleteSkill(name: string, source: string, workspacePath?: string | null, directoryPath?: string | null) {
    return invokeCommand('delete_skill', { name, source, workspacePath, directoryPath });
  },
  updateSkillSyncTargets(
    name: string,
    source: string,
    workspacePath: string | null | undefined,
    directoryPath: string,
    syncTargets: string[],
  ) {
    return invokeCommand('update_skill_sync_targets', { name, source, workspacePath, directoryPath, syncTargets });
  },
  getSkillSyncStatus(name: string, directoryPath: string, workspacePath?: string | null) {
    return invokeCommand<import('../types').SyncStatusEntryVm[]>('get_skill_sync_status', { name, directoryPath, workspacePath });
  },
  checkSkillNameConflict(
    name: string,
    source: string,
    workspacePath?: string | null,
    oldName?: string | null,
    directoryPath?: string | null,
    syncTargets?: string[] | null,
  ) {
    return invokeCommand<string[]>('check_skill_name_conflict', {
      name,
      source,
      workspacePath,
      oldName,
      directoryPath,
      syncTargets,
    });
  },
  submitFeedback(input: import('../types').FeedbackInput) {
    return invokeCommand('submit_feedback', { input });
  },
  listFeedbackSessionCandidates(input) {
    return invokeCommand('list_feedback_session_candidates', { input });
  },
  previewFeedbackSessionArchive(projectId, taskId, taskUuid) {
    return invokeCommand('preview_feedback_session_archive', { projectId, taskId, taskUuid });
  },
};

function normalizeRange(range: { start?: string | null; end?: string | null }) {
  return { start: range.start ?? null, end: range.end ?? null };
}
