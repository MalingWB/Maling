import { listen } from '@tauri-apps/api/event';
import { applyAgentDiagnosticUpdate, applyAgentModelConfigUpdate, AGENT_MODEL_CONFIG_UPDATED_EVENT, type AgentModelConfigUpdate } from '@/lib/agent-diagnostic-update';
import { setChannelAppName } from '@/lib/channel-app-name';
import { provideTerminalAuth, subscribeTerminalEvents, listTerminalSessions, startRemoteQueuedTask } from './api';
import { TerminalOtpDialog } from '@/components/terminal/TerminalOtpDialog';
import {
  dismissTerminalOtpRequest,
  getTerminalOtpRequests,
  reconcileTerminalOtpRequests,
  resolveTerminalOtpRequest,
  upsertTerminalOtpRequest,
  useTerminalOtpRequests,
} from '@/lib/terminal-otp-bus';
import { terminalWorkspace } from '@/lib/workspace-root';
import { conversationPageHasDraftWorkspaceScope } from '@/components/workspace/workspace-layout';
import { normalizeAuthPromptEvent } from '@/lib/terminal-auth-prompt';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { workspaceWindowOwner, focusWorkspaceWindow } from '@/lib/workspace-detached';
import { browserResource, OPEN_BROWSER_PAGE_EVENT } from '@/components/workspace/browser/browser-surface';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState, useTransition } from 'react';
import {
  checkUpdateManual,
  startUpdateInstall,
  chooseWorkspace,
  createConversationRun,
  createScheduledTask,
  createTask,
  deleteConversationTask,
  forgeSourceDigest,
  forgeItemsDigest,
  forgeFromWorkflow,
  getAgentRegistry,
  startAgentDiagnostics,
  getConversationRun,
  getConversationRunMode,
  unbindConversationConnection,
  bindConversationConnection,
  getConversationPinnedTaskPage,
  getConversationRecentTaskPage,
  getConversationRunSummaryPage,
  getConversationSidebarBootstrap,
  getConversationTaskPage,
  getConversationTaskSummary,
  acknowledgeConversationTerminalResult,
  getProfiles,
  getWorkflowTemplates,
  markSettingsAdvancedUpdateSeen,
  markSettingsUpdateSeen,
  getAppBootstrap,
  getUpdateStatus,
  getTaskList,
  getWorkflow,
  clearDesktopAvatar,
  importDesktopWallpaper,
  pauseRun,
  pinConversation,
  markConversationTaskUnread,
  setConversationResident,
  rerunConversationTask,
  retryCurrentNode,
  rerunFailedNode,
  removeRecentWorkspace,
  saveDesktopPreferences,
  saveInterfaceZoomPercent,
  saveWorkflowGraphDirection,
  saveDesktopAvatar,
  saveDesktopAvatarShape,
  saveDesktopWallpaperOpacity,
  saveUpdaterSettings,
  saveTaskWorkflow,
  selectRecentWorkspace,
  selectRecentDesktopAvatar,
  selectRecentDesktopWallpaper,
  restoreThemeDesktopWallpaper,
  clearDesktopWallpaper,
  deleteRecentDesktopWallpaper,
  selectThemeDesktopWallpaper,
  saveDesktopWallpaperFit,
  startRun,
  unpinConversation,
  updateTaskMetadata,
  validateConversationCreate,
  addConversationWorkspace,
  removeConversationWorkspace,
  syncConversationWorkspace,
  saveConversationRunMode,
  saveConversationPreference,
  saveLastConversationWorkspace,
  getGitCapability,
  subscribeConversationRunStateUpdates,
  subscribeConversationTerminalResultUpdates,
  subscribeRemoteTaskUpdates,
  subscribeRuntimeAssetInstalled,
  subscribeRuntimeAssetUninstalled,
  updateNotificationAttention,
  recordActivity,
} from './api';
import { useWorkspaceWindowMain } from './lib/workspace-window-main';
import { isTauriRuntime } from './api/shared';
import {
  AGENT_REGISTRY_UPDATED_EVENT,
  UPDATE_STATUS_EVENT,
  UPDATE_DOWNLOAD_PROGRESS_EVENT,
} from './lib/app-events';
import { registerHeartbeatActivityListeners } from './lib/heartbeat-activity';
import {
  DEFAULT_ACP_CHAT_EVENT_PAGE_SIZE,
  DEFAULT_ACP_CHAT_EVENT_WINDOW_PAGE_COUNT,
} from './lib/acp-chat-pagination';
import {
  DEFAULT_ACP_RESOURCE_CACHE_SESSION_COUNT,
} from './lib/acp-chat-resource-cache';
import { useStableCallbacks } from './hooks/use-stable-callbacks';
import { DEFAULT_BROWSER_HIDDEN_RELEASE_SECS } from './components/workspace/browser/browser-config';
import { configureAcpResourceCacheSessionCount } from '@/components/acp/ACPChatDialog';
import { seedRemoteImageTrust } from '@/lib/remote-image-trust-store';
import { subscribeConversationEvents } from './lib/conversation-event-router';
import { prefetchScheduledRuntimeSettings } from '@/components/scheduled-tasks/useScheduledRuntimeSettings';
import { prefetchImSettings } from '@/components/settings/useImSettings';
import {
  applyConversationSidebarRunLifecycle,
  applyConversationSidebarRunStateUpdate,
  applyConversationSidebarTaskActivity,
  applyConversationSidebarTerminalResultAcknowledgement,
  applyConversationSidebarTerminalResultUpdate,
  applyConversationSidebarTaskUnread,
  conversationSidebarRunStateRefreshTarget,
  conversationTaskActivityFromLifecycle,
  conversationTaskActivityFromUpdate,
} from './lib/conversation-sidebar-activity';
import { Breadcrumbs } from './components/Breadcrumbs';
import { Button } from '@/components/ui/button';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { TooltipProvider } from '@/components/ui/tooltip';
import { ReleaseNotesDialog } from '@/components/update/ReleaseNotesDialog';
import { UpdateDialog } from '@/components/update/UpdateDialog';
import { TitleBarUpdateButton } from '@/components/update/TitleBarUpdateButton';
import { setUpdateDownloadProgress } from '@/components/update/update-progress-store';
import { Shell, type ShellProps } from './components/Shell';
import { BrandLoadingState } from '@/components/BrandLoadingState';
import i18n, { displayAppError, loadI18nLanguage } from './i18n';
import { useScheduledTaskCreatedNotice } from '@/lib/scheduled-task-created-notice';
import { useDesktopZoomShortcuts } from '@/hooks/use-desktop-zoom-shortcuts';
import { WorkflowGraphDirectionProvider } from '@/components/workflow-direction-preference';
import type { WorkflowGraphDirectionPreference } from '@/types';
import {
  conversationAcpRunRefreshStatus,
  isRuntimeControlledConversationLifecycle,
  isTerminalConversationSessionStatus,
  planConversationAcpRunUpdate,
  resolveConversationEventSelectedSessionKey,
  resolveConversationRefreshSelectedSessionKey,
  resolveConversationRunReentrySelection,
  type ConversationSessionFollowMode,
  type ConversationSessionFollowState,
} from '@/lib/conversation-session-follow';
import {
  applyConversationBackgroundSessionRuntimeSnapshot,
  applyConversationSelectedSessionSnapshot,
  conversationSessionKeyFromParts,
  findConversationLeafByKey,
  isConversationActiveLifecycle,
  isConversationActiveStatus,
  mergeConversationRunSnapshot,
  type ConversationRunSnapshotSource,
} from '@/lib/conversation-run-snapshot';
import { useTranslation } from 'react-i18next';
import { AgentManagementPage } from './pages/AgentManagementPage';
import { ContextManagementPage } from './pages/ContextManagementPage';
import { ConversationHomePage } from './pages/ConversationHomePage';
import {
  ConversationComposerDraftBoundary,
  type ConversationComposerDraftBoundaryHandle,
} from '@/components/conversation/ConversationComposerDraftBoundary';
import { ConversationRunPage } from './pages/ConversationRunPage';
import { usePresentedTaskHeader } from './hooks/use-presented-task-header';
import { ForgeHistoryPage } from './pages/ForgeHistoryPage';
import { fileContentStore } from './components/workspace/files/file-content-store';
import { ConversationSearchDialog } from './components/conversation/ConversationSearchDialog';
import {
  prioritizeConversationSidebarWorkspace,
  type ConversationSidebarWorkspaceRevealRequest,
} from './components/conversation/ConversationSidebar';
import { ProjectRunModeManagement } from './pages/ProjectRunModeManagement';
import { RunModeManagementPage } from './pages/RunModeManagementPage';
import { RemoteTaskManagementPage } from './pages/RemoteTaskManagementPage';
import {
  remoteTaskDraftText, remoteTaskDraftTitle, remoteTaskLocator, type RemoteTaskExecuteTarget,
} from './components/conversation/remoteTaskDraft';
import { ScheduledTaskManagementPage } from './pages/ScheduledTaskManagementPage';
import { ConnectionsTerminalPage } from './pages/ConnectionsTerminalPage';
import { ScheduledTaskDetailPage } from './pages/ScheduledTaskDetailPage';
import { scheduledTriggerTarget } from './lib/scheduled-task-navigation';
import { PersonalAnalyticsPage } from './pages/PersonalAnalyticsPage';
import { SettingsPage } from './pages/SettingsPage';
import { createInitialCreateTaskDraft, TaskListPage, type CreateTaskDraftState } from './pages/TaskListPage';
import { resetConversationComposerDraft, sameRemoteDraft, type ConversationComposerRemoteTaskBinding } from '@/lib/conversation-composer-draft';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import { GitRequirementDialog } from '@/components/git/GitRequirementDialog';
import { GitBranchPickerSnapshotProvider } from '@/components/git/GitBranchPickerSnapshotContext';
import { resolveConversationWorkspaceRemovalTransition } from '@/lib/conversation-workspace-removal';
import { WorkflowPage } from './pages/WorkflowPage';
import { WorkspaceSelectPage } from './pages/WorkspaceSelectPage';
import { pushRoute, replaceRoute, routeFromPath, taskListPage, conversationHomePage } from './routes';
import { useNavigationRequest } from '@/lib/navigation-request';
import { applyAppearance, applyPersonalization, applyWallpaperPersonalization, defaultPersonalizationPreference, resolveAppearance, syncDesktopWindowSurface } from './theme';
import { useInterventionNotifications } from './lib/use-intervention-notifications';
import { useScheduledNotifications } from './lib/use-scheduled-notifications';
import { scheduledNotificationNavigation } from './lib/scheduled-task-notifications';
import {
  shouldRunWorkbenchBackgroundRefresh,
  WORKBENCH_BACKGROUND_REFRESH_HIDDEN_INTERVAL_MS,
  WORKBENCH_BACKGROUND_REFRESH_INTERVAL_MS,
} from '@/lib/workbench-background-refresh';
import {
  shouldAutoOpenWorkspacePicker,
  shouldRenderWorkspacePicker,
} from '@/lib/workspace-picker-scope';
import {
  conversationRunModeForWorkspace,
  conversationRunModeOrDefault,
  mergeConversationRunMode,
  setConversationRunModeForWorkspace,
  type ConversationRunModesByWorkspace,
} from '@/lib/conversation-run-mode-config';
import { ConversationRunModePersistence } from '@/lib/conversation-run-mode-persistence';
import {
  CONVERSATION_WORK_LOCATION_PREFERENCE_KEY,
  conversationWorkLocationForProject,
  parseConversationWorkLocationPreference,
  setConversationWorkLocationForProject,
} from '@/lib/conversation-work-location';
import { createDefaultAvatarPreferences } from '@/lib/avatar';
import { createDefaultWallpaperPreferences } from '@/lib/wallpaper';
import { AvatarPreferencesProvider } from '@/components/avatar/AvatarPreferencesContext';
import { FeatureAvailabilityProvider } from '@/lib/feature-availability';
import {
  ConversationWorkspaceStore,
  createConversationWorkspaceScope,
  createDraftConversationWorkspaceScope,
  sentAttachmentPreviewAliasKey,
} from '@/components/workspace/right-workspace-context';
import { conversationPageForSearchResult } from '@/lib/conversation-search';
import { forgeItemsPrefillMarkdown } from '@/lib/forge-items';
import {
  beginConversationSessionSelection,
  canonicalizeConversationPageIdentity,
  conversationPageForSession,
  conversationPageForIntervention,
  conversationPageMatchesRun,
  conversationPageTargetsTask,
  conversationWorkLocation as presentedSessionWorkLocation,
  conversationTerminalResultAcknowledgementTarget,
  conversationUnreadSuppressionKey,
  type ConversationUnreadSuppression,
  findConversationLeafForPage,
  isConversationUnreadSuppressed,
  isConversationRunNavigationLoading,
  resolveConversationHomeWorkspaceId,
  shouldCommitConversationNavigation,
  shouldSurfaceConversationNavigationError,
} from '@/lib/conversation-navigation';
import { ConversationRunCache, conversationRunCacheKey } from '@/lib/conversation-run-cache';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import { sameConversationRunEntity } from '@/lib/conversation-run-identity';
import {
  applyConversationTaskSnapshot,
  findConversationTask,
} from '@/lib/conversation-task-state';
import {
  CONVERSATION_PINNED_TASK_PAGE_SIZE,
  CONVERSATION_RUN_PAGE_SIZE,
  CONVERSATION_TASK_PAGE_SIZE,
  clearConversationLocatedTask,
  locateConversationSidebarTask,
  applyConversationPinnedTaskPage,
  applyConversationRecentTaskPage,
  beginConversationRecentTaskLoad,
  failConversationRecentTaskLoad,
  resetConversationWorkspaceTaskPage,
  resetConversationRecentTaskPage,
  conversationSidebarBootstrapInvalidationKeys,
  applyConversationRunSummaryPage,
  applyConversationSidebarBootstrap as mergeConversationSidebarBootstrap,
  applyConversationTaskPage,
  applyConversationTaskTitle,
  beginConversationPinnedTaskLoad,
  beginConversationRunHistoryLoad,
  beginConversationSidebarBootstrap,
  beginConversationWorkspaceTaskLoad,
  createEmptyConversationSidebar,
  failConversationPinnedTaskLoad,
  failConversationRunHistoryLoad,
  failConversationSidebarBootstrap,
  failConversationWorkspaceTaskLoad,
  removeConversationSidebarTask,
} from '@/lib/conversation-sidebar-loading';
import {
  INITIAL_DESKTOP_WINDOW_MINIMUM_SYNC_STATE,
  syncDesktopWindowMinimum,
  type DesktopWindowMinimumSyncState,
} from '@/lib/desktop-window-layout';
import {
  FALLBACK_WORKSPACE_FILES,
  FALLBACK_WORKSPACE_LAYOUT,
  workspaceLayoutProfileForSurface,
} from '@/components/workspace/workspace-layout';
import type {
  UpdateDownloadProgressVm,
  AgentRegistryVm,
  ManagedAgentVm,
  AppBootstrapVm,
  AppConfigVm,
  AppInfoVm,
  ConversationAttemptLifecycleVm,
  ConversationTaskActivityVm,
  ConversationTaskRowVm,
  ConversationPage,
  ConversationCreateInput,
  ConversationRunModeVm,
  ConversationWorkLocation,
  ConversationRunVm,
  ScheduledTriggerPayloadVm,
  ConversationSessionLeafVm,
  ConversationSessionTreeVm,
  ConversationTreeNodeVm,
  GraphNodeVm,
  WorkflowTemplateStore,
  ConversationSidebarBootstrapVm,
  ConversationSidebarVm,
  CreateTaskInput,
  ProfileVm,
  DesktopLanguage,
  AppearancePreference,
  PersonalizationPreference,
  DesktopUiMode,
  MetricsSettingsVm,
  PreferencesVm,
  UpdateBadgeStateVm,
  PrimaryModule,
  TaskListVm,
  TaskPage,
  UpdateStatusVm,
  UpdaterSettingsVm,
  WorkflowDsl,
  WorkflowModelBindings,
  WorkflowVm,
  InterventionNavigateEventVm,
  AvatarKind,
  AvatarShape,
  SaveDesktopAvatarInput,
  ResolvedColorScheme,
  WorkflowRepairTarget,
  WallpaperFitPreference,
  WallpaperPreferencesVm,
  GitCapabilityVm,
  ForgeSourceItemVm,
  ConversationRunLocatorVm,
} from './types';

export function workflowRepairTargetFromMissingItems(
  missingItems: Array<{ params: Record<string, unknown> }>,
  projectId?: string,
): WorkflowRepairTarget | null {
  for (const item of missingItems) {
    const workflowTemplateId = item.params.workflowTemplateId;
    const nodeId = item.params.nodeId;
    if (typeof workflowTemplateId === 'string' && workflowTemplateId.trim()
      && typeof nodeId === 'string' && nodeId.trim()) {
      const dependencyId = item.params.dependencyId;
      return typeof dependencyId === 'string' && dependencyId && projectId
        ? { workflowTemplateId, nodeId, projectId, dependencyId }
        : { workflowTemplateId, nodeId };
    }
  }
  return null;
}

function findScheduledLinkedLeaf(
  tree: ConversationSessionTreeVm,
  roundId: string,
  attemptId?: string,
): ConversationSessionLeafVm | null {
  const walkNode = (node: ConversationTreeNodeVm): ConversationSessionLeafVm | null => {
    const leaf = node.attempts.find((attempt) =>
      attempt.roundId === roundId && (!attemptId || attempt.attemptId === attemptId));
    if (leaf) return leaf;
    for (const child of node.outerNodes ?? []) {
      const nested = walkNode(child);
      if (nested) return nested;
    }
    return null;
  };
  for (const round of tree.rounds) {
    for (const node of round.nodes) {
      const leaf = walkNode(node);
      if (leaf) return leaf;
    }
  }
  return null;
}

const BrowserPage = lazy(() => import('@/components/workspace/browser/BrowserPage'));

const defaultPreferences: PreferencesVm = { appearance: { schemaVersion: 2, themeId: 'builtin.gold-band', colorScheme: 'system', visualQualityByTheme: {} }, personalization: defaultPersonalizationPreference, language: 'zh-cn', useLocalClaude: false, verboseLogging: false, browser: { schemaVersion: 1, searchEngine: 'baidu', openLocalLinksInBrowser: true, openWebLinksInBrowser: true }, avatars: createDefaultAvatarPreferences(), wallpapers: createDefaultWallpaperPreferences() };
const defaultUpdaterSettings: UpdaterSettingsVm = {
  channel: 'default',
  builtInUrl: 'https://github.com/diodeme/Gold-Band/releases/latest/download/latest.json',
  overrideUrl: null,
  effectiveUrl: 'https://github.com/diodeme/Gold-Band/releases/latest/download/latest.json',
  pollIntervalMinutes: 240,
};

const defaultMetricsSettings: MetricsSettingsVm = {
  enabled: false,
  toggleLocked: false,
  metricsBaseUrl: null,
  heartbeatEndpoint: null,
  nodeMetricsEndpoint: null,
  apiKeySet: false,
};
const defaultUpdateStatus: UpdateStatusVm = {
  revision: 0,
  status: 'idle',
  checkedAt: null,
  update: null,
  error: null,
  background: false,
};
const defaultUpdateBadges: UpdateBadgeStateVm = {
  settingsEntrySeenVersion: null,
  settingsAdvancedSeenVersion: null,
};
const defaultAppInfo: AppInfoVm = {
  channel: 'default',
  feedbackEnabled: false,
  releaseNotesUrl: 'https://github.com/diodeme/Gold-Band/releases',
  appName: 'Gold Band',
  appKey: 'gold-band',
  configDirName: '.gold-band',
  remoteConnectionsEnabled: false,
};
const defaultAppConfig: AppConfigVm = {
  acpSessionTitleRefreshEnabled: false,
  acpChatEventPageSize: DEFAULT_ACP_CHAT_EVENT_PAGE_SIZE,
  acpChatEventWindowPageCount: DEFAULT_ACP_CHAT_EVENT_WINDOW_PAGE_COUNT,
  acpChatResourceCacheSessionCount: DEFAULT_ACP_RESOURCE_CACHE_SESSION_COUNT,
  browserHiddenReleaseSecs: DEFAULT_BROWSER_HIDDEN_RELEASE_SECS,
  conversationInlineContentMaxBytes: 20_000,
  conversationInlineImageMaxBytes: 4 * 1024 * 1024,
  conversationInlineImageMaxDimension: 2_560,
  turnFiles: { cardPreviewLimit: 3, attachmentCardPreviewLimit: 1 },
  workspaceLayout: FALLBACK_WORKSPACE_LAYOUT,
  workspaceFiles: FALLBACK_WORKSPACE_FILES,
};
type RefreshMode = 'initial' | 'manual' | 'background';
type VisibleRefreshMode = Exclude<RefreshMode, 'background'>;

function conversationTreeHasSessionKey(tree: ConversationSessionTreeVm, key: string) {
  for (const round of tree.rounds) {
    for (const node of round.nodes) {
      for (const attempt of node.attempts) {
        if (conversationSessionKeyFromParts(attempt) === key) return true;
      }
      for (const outer of node.outerNodes ?? []) {
        for (const attempt of outer.attempts) {
          if (conversationSessionKeyFromParts(attempt) === key) return true;
        }
      }
    }
  }
  return false;
}

interface GitRequirementState {
  status: Exclude<GitCapabilityVm['status'], 'ready'>;
  runKind: 'auto' | 'workflow' | 'worktree';
  projectId?: string | null;
  installedVersion: string | null;
  minimumVersion: string;
}

function gitRequirementDetails(error: unknown): Pick<GitRequirementState, 'status' | 'installedVersion' | 'minimumVersion'> | null {
  if (!error || typeof error !== 'object') return null;
  const candidate = error as { code?: unknown; params?: unknown };
  const code = candidate.code;
  const params = candidate.params && typeof candidate.params === 'object'
    ? candidate.params as Record<string, unknown>
    : {};
  const installedVersion = typeof params.installedVersion === 'string' ? params.installedVersion : null;
  const minimumVersion = typeof params.minimumVersion === 'string' ? params.minimumVersion : '';
  const requirement = (status: GitRequirementState['status']) => ({ status, installedVersion, minimumVersion });
  switch (code) {
    case 'run.git-not-installed':
      return requirement('not-installed');
    case 'run.git-version-unsupported':
      return requirement('version-unsupported');
    case 'run.git-version-unavailable':
      return requirement('version-unavailable');
    case 'run.git-repository-required':
      return requirement('repository-required');
    case 'run.git-head-required':
      return requirement('head-required');
    case 'run.git-worktree-required':
      return requirement('worktree-required');
    case 'run.git-repository-unavailable':
      return requirement('repository-unavailable');
    default:
      return null;
  }
}

function selectedConversationLeaf(tree?: ConversationSessionTreeVm | null) {
  const selectedKey = tree?.selectedSessionKey;
  if (!tree || !selectedKey) return null;
  for (const round of tree.rounds) {
    for (const node of round.nodes) {
      for (const attempt of node.attempts) {
        if (conversationSessionKeyFromParts(attempt) === selectedKey) return attempt;
      }
      for (const outer of node.outerNodes ?? []) {
        for (const attempt of outer.attempts) {
          if (conversationSessionKeyFromParts(attempt) === selectedKey) return attempt;
        }
      }
    }
  }
  return null;
}

/** Shell callbacks App keeps identity-stable across renders. */
type ShellCommands = Required<Pick<ShellProps, 'onSelect' | 'onSelectConversation' | 'onToggleSidebar' | 'onOpenPersonalAnalytics' | 'onOpenReleaseNotes' | 'onChooseWorkspace' | 'onConversationNew' | 'onConversationSearch' | 'onConversationRetrySidebar' | 'onConversationRequestWorkspaceTasks' | 'onConversationRequestPinnedTasks' | 'onConversationRequestRecentTasks' | 'onConversationResetWorkspaceTaskPage' | 'onConversationResetRecentTaskPage' | 'onConversationRequestTaskRuns' | 'onConversationPauseRun' | 'onConversationRenameTask' | 'onConversationDeleteTask' | 'onConversationSetResident' | 'onConversationMarkUnread' | 'onConversationPinTask' | 'onConversationUnpinTask' | 'onConversationNewInWorkspace' | 'onConversationAddWorkspace' | 'onConversationRemoveWorkspace'>>;

type PendingUnreadMark = { taskUuid: string; explicitlyEntered: boolean; deferredRead: boolean };

function commandErrorCode(error: unknown) {
  return typeof error === 'object' && error !== null && typeof (error as { code?: unknown }).code === 'string'
    ? (error as { code: string }).code
    : null;
}

export function App() {
  const { t } = useTranslation();
  const initialRoute = routeFromPath(window.location.pathname);
  const [uiMode, setUiMode] = useState<DesktopUiMode>(initialRoute.uiMode);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(() => {
    const stored = typeof localStorage !== 'undefined' && localStorage.getItem('gold-band-sidebar-collapsed') === 'true';
    return stored;
  });
  const [bootstrap, setBootstrap] = useState<AppBootstrapVm | null>(null);
  const windowRevealedRef = useRef(false);
  const windowLayoutSyncRef = useRef<Promise<void>>(Promise.resolve());
  const windowMinimumSyncStateRef = useRef<DesktopWindowMinimumSyncState>(
    INITIAL_DESKTOP_WINDOW_MINIMUM_SYNC_STATE,
  );
  const activeWindowLayoutRef = useRef<{
    layout: AppConfigVm['workspaceLayout'];
    profile: AppConfigVm['workspaceLayout']['conversation'];
  } | null>(null);
  const [primaryModule, setPrimaryModule] = useState<PrimaryModule>(initialRoute.module);
  const [taskPage, setTaskPage] = useState<TaskPage>(initialRoute.taskPage);
  const [conversationPage, setConversationPage] = useState<ConversationPage>(initialRoute.conversationPage);
  const [runLoadFailure, setRunLoadFailure] = useState<{ page: ConversationPage; message: string } | null>(null);
  const scheduledTaskCreatedNotice = useScheduledTaskCreatedNotice();
  const [workflowRepairTarget, setWorkflowRepairTarget] = useState<WorkflowRepairTarget | null>(null);
  const conversationPageRef = useRef<ConversationPage>(initialRoute.conversationPage);
  const conversationStopRequestRef = useRef(0);
  const conversationRunStopPendingRef = useRef(false);
  const [conversationSidebar, setConversationSidebar] = useState<ConversationSidebarVm>(createEmptyConversationSidebar);
  const conversationSidebarRef = useRef<ConversationSidebarVm>(createEmptyConversationSidebar());
  const [conversationSidebarFlights] = useState(() => new RefreshSingleFlight());
  const invalidateConversationSidebarLoad = useCallback((key: string) => {
    conversationSidebarFlights.invalidate(key);
  }, [conversationSidebarFlights]);
  const conversationRunStateRefreshRef = useRef<Parameters<typeof subscribeConversationRunStateUpdates>[0] | null>(null);
  const conversationAcpSessionRefreshRef = useRef<Parameters<typeof subscribeConversationEvents>[0] | null>(null);
  const conversationTerminalAcknowledgementsInFlightRef = useRef(new Set<string>());
  const [conversationReadRetry, setConversationReadRetry] = useState(0);
  const conversationUnreadMarksInFlightRef = useRef(new Map<string, {
    pending: Set<PendingUnreadMark>; issued: number; succeeded: number; lastTerminalEventId: string | null;
  }>());
  const conversationUnreadSuppressionsRef = useRef(new Map<string, ConversationUnreadSuppression>());
  const [conversationSearchOpen, setConversationSearchOpen] = useState(false);
  const [conversationRunModesByWorkspace, setConversationRunModesByWorkspace] = useState<ConversationRunModesByWorkspace>({});
  const [conversationRunModeReadErrors, setConversationRunModeReadErrors] = useState<ReadonlySet<string>>(() => new Set());
  const conversationRunModesRef = useRef<ConversationRunModesByWorkspace>({});
  const conversationRunModeRequestRef = useRef(new Map<string, number>());
  const [conversationRunModePersistence] = useState(
    () => new ConversationRunModePersistence(saveConversationRunMode),
  );
  const [conversationWorkspaceStore] = useState(() => new ConversationWorkspaceStore());
  const [conversationRunCache] = useState(() => new ConversationRunCache());
  const [conversationRunFlights] = useState(() => new RefreshSingleFlight());
  const loadConversationRun = useCallback((...args: Parameters<typeof getConversationRun>) => {
    const [projectId, taskId, runId] = args;
    // Deep links may not have a task UUID yet. Serialize by the backend lookup
    // locator; each consumer still validates the returned canonical identity.
    const key = JSON.stringify([projectId, taskId, runId]);
    return conversationRunFlights.run(key, () => getConversationRun(...args), true);
  }, [conversationRunFlights]);
  const [conversationRun, setConversationRun] = useState<ConversationRunVm | null>(null);
  const { header: presentedTaskHeader, observe: observePresentedTask } = usePresentedTaskHeader(conversationRun, conversationSidebar, conversationSidebarFlights);
  const [conversationReadViewport, setConversationReadViewport] = useState<{ key: string; atBottom: boolean } | null>(null);
  const [notificationForeground, setNotificationForeground] = useState(() => !document.hidden && document.hasFocus());
  const conversationReadKey = conversationRun
    ? JSON.stringify([conversationRun.projectId, conversationRun.taskUuid, conversationRun.runId, conversationRun.sessionTree.selectedSessionKey])
    : '';
  const handleConversationAtBottomChange = useCallback((atBottom: boolean) => {
    setConversationReadViewport((current) => current?.key === conversationReadKey && current.atBottom === atBottom
      ? current : { key: conversationReadKey, atBottom });
  }, [conversationReadKey]);
  useEffect(() => {
    const update = () => setNotificationForeground(!document.hidden && document.hasFocus());
    window.addEventListener('focus', update);
    window.addEventListener('blur', update);
    document.addEventListener('visibilitychange', update);
    return () => {
      window.removeEventListener('focus', update);
      window.removeEventListener('blur', update);
      document.removeEventListener('visibilitychange', update);
    };
  }, []);
  const conversationRunRef = useRef<ConversationRunVm | null>(null);
  const conversationNodeRetryInFlightRef = useRef<Set<string>>(new Set());
  const scheduledTriggerOpenRef = useRef<(payload: ScheduledTriggerPayloadVm) => void>(() => {});

  const conversationNavigationRequestRef = useRef(0);
  const presentedConversationPage = conversationPage;
  const conversationSessionFollowRef = useRef<ConversationSessionFollowState>({
    runKey: null,
    mode: 'auto',
    selectedSessionKey: null,
    version: 0,
  });
  const conversationSelectedSessionKeyRef = useRef<string | null>(null);

  useEffect(() => {
    conversationPageRef.current = conversationPage;
  }, [conversationPage]);
  const [conversationWorkflowTemplates, setConversationWorkflowTemplates] = useState<WorkflowTemplateStore | null>(null);
  const [, startTransition] = useTransition();

  const updateConversationSessionFollow = useCallback((
    mode: ConversationSessionFollowMode,
    selectedSessionKey?: string | null,
    scopeRun?: ConversationRunVm | null,
  ) => {
    const run = scopeRun ?? conversationRunRef.current;
    const nextSelectedSessionKey = selectedSessionKey !== undefined
      ? selectedSessionKey
      : conversationSelectedSessionKeyRef.current ?? null;
    const nextFollowState: ConversationSessionFollowState = {
      runKey: run ? conversationRunCacheKey(run) : conversationSessionFollowRef.current.runKey,
      mode,
      selectedSessionKey: nextSelectedSessionKey,
      version: conversationSessionFollowRef.current.version + 1,
    };
    conversationSessionFollowRef.current = nextFollowState;
    if (run) {
      conversationRunCache.store(run, {
        followMode: mode,
        selectedSessionKey: nextSelectedSessionKey,
      });
    }
  }, [conversationRunCache]);

  const applyConversationRunSnapshot = useCallback((
    snapshot: ConversationRunVm,
    source: ConversationRunSnapshotSource,
    options?: { selectedSessionKey?: string | null; preserveSelectedSession?: boolean },
  ) => {
    setConversationRun((current) => {
      const merged = mergeConversationRunSnapshot(current, snapshot, source, options);
      const mergedRunKey = conversationRunCacheKey(merged);
      const previousFollowState = conversationSessionFollowRef.current;
      const scopedFollowState = previousFollowState.runKey === mergedRunKey
        ? previousFollowState
        : {
            runKey: mergedRunKey,
            mode: 'auto' as const,
            selectedSessionKey: null,
            version: previousFollowState.version + 1,
          };
      const nextSelectedSessionKey = merged.sessionTree.selectedSessionKey ?? null;
      conversationRunRef.current = merged;
      conversationSelectedSessionKeyRef.current = nextSelectedSessionKey;
      conversationSessionFollowRef.current = {
        ...scopedFollowState,
        selectedSessionKey: nextSelectedSessionKey,
      };
      conversationRunCache.store(merged, {
        followMode: scopedFollowState.mode,
        selectedSessionKey: nextSelectedSessionKey,
      });
      return merged;
    });
  }, [conversationRunCache]);

  const refreshPresentedConversationRun = useCallback(async (
    run: ConversationRunVm,
    source: ConversationRunSnapshotSource,
  ) => {
    if (!conversationPageMatchesRun(conversationPageRef.current, run)) return;
    try {
      const refreshed = await loadConversationRun(
        run.projectId,
        run.taskId,
        run.runId,
        conversationSelectedSessionKeyRef.current,
      );
      if (
        !conversationPageMatchesRun(conversationPageRef.current, run)
        || !sameConversationRunEntity(run, refreshed)
      ) return;
      applyConversationRunSnapshot(refreshed, source, {
        selectedSessionKey: conversationSelectedSessionKeyRef.current,
        preserveSelectedSession: conversationSessionFollowRef.current.mode === 'manual',
      });
    } catch (error) {
      if (conversationPageMatchesRun(conversationPageRef.current, run)) throw error;
    }
  }, [applyConversationRunSnapshot, loadConversationRun]);

  const handleConversationNodeRetry = useCallback(async (node: GraphNodeVm) => {
    const currentPage = conversationPageRef.current;
    const currentRun = conversationRunRef.current;
    if (currentPage.kind !== 'conversation-run' || !currentRun || !conversationPageMatchesRun(currentPage, currentRun)) return;
    if (currentRun.remoteManaged || !node.retryable || !node.roundId || !node.nodeId || !node.attemptId) return;
    const request = {
      projectId: currentRun.projectId,
      taskId: currentRun.taskId,
      runId: currentRun.runId,
      expectedRoundId: node.roundId,
      expectedNodeId: node.nodeId,
      expectedAttemptId: node.attemptId,
    };
    const requestKey = JSON.stringify(request);
    if (conversationNodeRetryInFlightRef.current.has(requestKey)) return;
    conversationNodeRetryInFlightRef.current.add(requestKey);

    try {
      if (node.status === 'completed') {
        const accepted = await rerunFailedNode(request);
        if (!conversationPageMatchesRun(conversationPageRef.current, currentRun)) return;
        const successor = await loadConversationRun(request.projectId, request.taskId, accepted.locator.runId, null);
        if (!conversationPageMatchesRun(conversationPageRef.current, currentRun)) return;
        const page: ConversationPage = {
          kind: 'conversation-run', projectId: successor.projectId, taskId: successor.taskId,
          taskUuid: successor.taskUuid, runId: successor.runId,
        };
        conversationPageRef.current = page;
        updateConversationSessionFollow('auto', successor.sessionTree.selectedSessionKey ?? null, successor);
        applyConversationRunSnapshot(successor, 'rerun');
        setConversationPage(page);
        pushRoute('task-orchestration', taskListPage, page);
      } else {
        await retryCurrentNode(request);
        await refreshPresentedConversationRun(currentRun, 'node-retry');
      }
    } catch (error) {
      if (commandErrorCode(error) === 'workflow.retry.stale-locator') {
        try {
          await refreshPresentedConversationRun(currentRun, 'node-retry');
        } catch (refreshError) {
          setError(displayAppError(t, refreshError));
        }
      } else if (conversationPageMatchesRun(conversationPageRef.current, currentRun)) {
        setError(displayAppError(t, error));
      }
    } finally {
      conversationNodeRetryInFlightRef.current.delete(requestKey);
    }
  }, [applyConversationRunSnapshot, loadConversationRun, refreshPresentedConversationRun, t, updateConversationSessionFollow]);

  const [activeWorkspaceId, setActiveWorkspaceId] = useState<string | null>(null);
  const activeWorkspaceIdRef = useRef<string | null>(null);
  const [draftConversationWorkspaceId, setDraftConversationWorkspaceId] = useState<string | null>(null);
  const workspaceRevealRequestIdRef = useRef(0);
  const [workspaceRevealRequest, setWorkspaceRevealRequest] = useState<ConversationSidebarWorkspaceRevealRequest | null>(null);

  const cancelConversationSidebarReveal = useCallback((destination?: Pick<ConversationTaskRowVm, 'projectId' | 'taskId' | 'taskUuid'>) => {
    workspaceRevealRequestIdRef.current += 1;
    setWorkspaceRevealRequest(null);
    setConversationSidebar((current) => {
      const next = clearConversationLocatedTask(current, destination);
      conversationSidebarRef.current = next;
      return next;
    });
  }, []);

  const handleConversationSidebarReveal = useCallback((requestId: number) => {
    setWorkspaceRevealRequest((current) => current?.requestId === requestId && !current.scrollHandled
      ? { ...current, scrollHandled: true }
      : current);
  }, []);

  const applyConversationSidebarBootstrap = useCallback((bootstrap: ConversationSidebarBootstrapVm, projectId?: string | null) => {
    // The workspace identity set changed: every in-flight page load (workspace,
    // pinned, recent) paginates a voided premise and must no-op, and the
    // bootstrap's own follow-up loads must not be deduped onto those flights.
    for (const key of conversationSidebarBootstrapInvalidationKeys(conversationSidebarRef.current, bootstrap)) {
      conversationSidebarFlights.invalidate(key);
    }
    setConversationSidebar((current) => {
      const merged = mergeConversationSidebarBootstrap(current, bootstrap);
      const activeProjectId = projectId ?? activeWorkspaceIdRef.current ?? merged.lastActiveWorkspaceId ?? null;
      const next = prioritizeConversationSidebarWorkspace(merged, activeProjectId);
      conversationSidebarRef.current = next;
      return next;
    });
  }, [conversationSidebarFlights]);

  const loadConversationWorkspaceTasks = useCallback((projectId: string, cursor?: string | null, refresh = false) => {
    const append = Boolean(cursor);
    const flightKey = `workspace:${projectId}`;
    return conversationSidebarFlights.run(flightKey, async () => {
      const generation = conversationSidebarFlights.generation(flightKey);
      setConversationSidebar((current) => {
        const next = beginConversationWorkspaceTaskLoad(current, projectId);
        conversationSidebarRef.current = next;
        return next;
      });
      try {
        const atRequest = conversationSidebarRef.current;
        const page = await getConversationTaskPage(projectId, cursor, CONVERSATION_TASK_PAGE_SIZE);
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return page;
        setConversationSidebar((current) => {
          if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return current;
          const next = applyConversationTaskPage(current, page, append, atRequest);
          conversationSidebarRef.current = next;
          return next;
        });
        return page;
      } catch (error) {
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) throw error;
        setConversationSidebar((current) => {
          if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return current;
          const next = failConversationWorkspaceTaskLoad(current, projectId);
          conversationSidebarRef.current = next;
          return next;
        });
        throw error;
      }
    }, refresh);
  }, [conversationSidebarFlights]);

  const loadConversationPinnedTasks = useCallback((cursor?: string | null) => {
    const append = Boolean(cursor);
    const flightKey = 'pinned';
    return conversationSidebarFlights.run(flightKey, async () => {
      const generation = conversationSidebarFlights.generation(flightKey);
      setConversationSidebar((current) => {
        const next = beginConversationPinnedTaskLoad(current);
        conversationSidebarRef.current = next;
        return next;
      });
      try {
        const atRequest = conversationSidebarRef.current;
        const page = await getConversationPinnedTaskPage(cursor, CONVERSATION_PINNED_TASK_PAGE_SIZE);
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return page;
        setConversationSidebar((current) => {
          if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return current;
          const next = applyConversationPinnedTaskPage(current, page, append, atRequest);
          conversationSidebarRef.current = next;
          return next;
        });
        return page;
      } catch (error) {
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) throw error;
        setConversationSidebar((current) => {
          const next = failConversationPinnedTaskLoad(current);
          conversationSidebarRef.current = next;
          return next;
        });
        throw error;
      }
    });
  }, [conversationSidebarFlights]);

  const loadConversationRecentTasks = useCallback((cursor?: string | null) => {
    const append = Boolean(cursor);
    const flightKey = 'recent';
    return conversationSidebarFlights.run(flightKey, async () => {
      const generation = conversationSidebarFlights.generation(flightKey);
      setConversationSidebar((current) => {
        const next = beginConversationRecentTaskLoad(current);
        conversationSidebarRef.current = next;
        return next;
      });
      try {
        const atRequest = conversationSidebarRef.current;
        const page = await getConversationRecentTaskPage(cursor, CONVERSATION_TASK_PAGE_SIZE);
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return page;
        setConversationSidebar((current) => {
          if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return current;
          const next = applyConversationRecentTaskPage(current, page, append, atRequest);
          conversationSidebarRef.current = next;
          return next;
        });
        return page;
      } catch (error) {
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) throw error;
        setConversationSidebar((current) => {
          const next = failConversationRecentTaskLoad(current);
          conversationSidebarRef.current = next;
          return next;
        });
        throw error;
      }
    });
  }, [conversationSidebarFlights]);

  const loadConversationRunHistory = useCallback((
    task: Pick<ConversationTaskRowVm, 'projectId' | 'taskId' | 'taskUuid'>,
    cursor?: string | null,
    refresh = false,
  ) => {
    const append = Boolean(cursor);
    const flightKey = `runs:${task.projectId}:${task.taskUuid ?? task.taskId}`;
    return conversationSidebarFlights.run(flightKey, async () => {
      const generation = conversationSidebarFlights.generation(flightKey);
      setConversationSidebar((current) => {
        const next = beginConversationRunHistoryLoad(current, task);
        conversationSidebarRef.current = next;
        return next;
      });
      try {
        const page = await getConversationRunSummaryPage(
          task.projectId,
          task.taskId,
          cursor,
          CONVERSATION_RUN_PAGE_SIZE,
        );
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) return page;
        setConversationSidebar((current) => {
          const next = applyConversationRunSummaryPage(current, page, append);
          conversationSidebarRef.current = next;
          return next;
        });
        return page;
      } catch (error) {
        if (!conversationSidebarFlights.isCurrent(flightKey, generation)) throw error;
        setConversationSidebar((current) => {
          const next = failConversationRunHistoryLoad(current, task);
          conversationSidebarRef.current = next;
          return next;
        });
        throw error;
      }
    }, refresh);
  }, [conversationSidebarFlights]);

  const loadConversationSidebarBootstrap = useCallback(() => conversationSidebarFlights.run('bootstrap', async () => {
    const generation = conversationSidebarFlights.generation('bootstrap');
    setConversationSidebar((current) => {
      const next = beginConversationSidebarBootstrap(current);
      conversationSidebarRef.current = next;
      return next;
    });
    try {
      const sidebarBootstrap = await getConversationSidebarBootstrap();
      if (!conversationSidebarFlights.isCurrent('bootstrap', generation)) return sidebarBootstrap;
      applyConversationSidebarBootstrap(sidebarBootstrap);
      const projectId = activeWorkspaceIdRef.current
        ?? sidebarBootstrap.lastActiveWorkspaceId
        ?? sidebarBootstrap.workspaces[0]?.projectId;
      if (projectId) void loadConversationWorkspaceTasks(projectId).catch(() => {});
      if (sidebarBootstrap.pinRefs.length > 0) void loadConversationPinnedTasks().catch(() => {});
      void loadConversationRecentTasks().catch(() => {});
      return sidebarBootstrap;
    } catch (error) {
      if (!conversationSidebarFlights.isCurrent('bootstrap', generation)) throw error;
      setConversationSidebar((current) => {
        const next = failConversationSidebarBootstrap(current);
        conversationSidebarRef.current = next;
        return next;
      });
      throw error;
    }
  }), [
    applyConversationSidebarBootstrap,
    conversationSidebarFlights,
    loadConversationPinnedTasks,
    loadConversationRecentTasks,
    loadConversationWorkspaceTasks,
  ]);

  const revealConversationSidebarTask = useCallback(async (target: Pick<ConversationTaskRowVm, 'projectId' | 'taskId' | 'taskUuid'>, manageOnly = false) => {
    const requestId = ++workspaceRevealRequestIdRef.current;
    const found = findConversationTask(conversationSidebarRef.current, target.projectId, target.taskId);
    const existing = found && (!target.taskUuid || found.taskUuid === target.taskUuid) ? found : null;
    const request = { ...target, requestId, manageOnly };
    setWorkspaceRevealRequest(existing ? request : { ...request, status: 'loading' });
    try {
      // Workbench search can enter conversation mode before its workspace bootstrap.
      if (!conversationSidebarRef.current.workspaces.some(ws => ws.projectId === target.projectId)) {
        const bootstrap = await loadConversationSidebarBootstrap();
        if (workspaceRevealRequestIdRef.current !== requestId) return;
        if (!bootstrap.workspaces.some(ws => ws.projectId === target.projectId)) throw new Error('workspace.not-found');
      }
      const task = existing ?? await conversationSidebarFlights.run(
        `summary:${target.projectId}:${target.taskUuid ?? target.taskId}`,
        () => getConversationTaskSummary(target.projectId, target.taskId, target.taskUuid),
      );
      if (workspaceRevealRequestIdRef.current !== requestId) return;
      setConversationSidebar((current) => {
        if (workspaceRevealRequestIdRef.current !== requestId) return current;
        const next = locateConversationSidebarTask(current, task);
        conversationSidebarRef.current = next;
        return next;
      });
      setWorkspaceRevealRequest((current) => current?.requestId === requestId
        ? { ...current, taskUuid: task.taskUuid, status: undefined }
        : current);
    } catch {
      if (workspaceRevealRequestIdRef.current !== requestId) return;
      setWorkspaceRevealRequest((current) => current?.requestId === requestId ? { ...current, status: 'error' } : current);
    }
  }, [conversationSidebarFlights, loadConversationSidebarBootstrap]);

  const retryConversationSidebarReveal = useCallback(() => {
    if (workspaceRevealRequest?.taskId) void revealConversationSidebarTask({
      projectId: workspaceRevealRequest.projectId,
      taskId: workspaceRevealRequest.taskId,
      taskUuid: workspaceRevealRequest.taskUuid,
    }, workspaceRevealRequest.manageOnly);
  }, [workspaceRevealRequest, revealConversationSidebarTask]);

  const applyConversationTask = useCallback((task: ConversationTaskRowVm) => {
    observePresentedTask(task);
    setConversationSidebar((current) => {
      const next = applyConversationTaskSnapshot(current, task);
      conversationSidebarRef.current = next;
      return next;
    });
  }, [observePresentedTask]);

  const handleConversationSetResident = useCallback(async (projectId: string, taskId: string, resident: boolean) => {
    setError(null);
    try { applyConversationTask(await setConversationResident(projectId, taskId, resident)); }
    catch (err) { setError(displayAppError(t, err)); }
  }, [applyConversationTask, t]);

  const handleConversationMarkUnread = useCallback(async (projectId: string, taskId: string, taskUuid: string) => {
    // Only a newer successful mark supersedes an earlier reply: a later click on a stale row may fail.
    const key = conversationUnreadSuppressionKey(projectId, taskId);
    const inFlight = conversationUnreadMarksInFlightRef.current;
    const group = inFlight.get(key) ?? { pending: new Set<PendingUnreadMark>(), issued: 0, succeeded: 0, lastTerminalEventId: null };
    inFlight.set(key, group);
    const eventAtIssue = group.lastTerminalEventId;
    const requestId = ++group.issued;
    const mark: PendingUnreadMark = { taskUuid, explicitlyEntered: false, deferredRead: false };
    group.pending.add(mark);
    setError(null);
    try {
      const unread = await markConversationTaskUnread(projectId, taskId, taskUuid);
      if (requestId < group.succeeded) return;
      // Compare event identity, not the badge (which is only the current read projection).
      if (group.lastTerminalEventId !== eventAtIssue && group.lastTerminalEventId !== unread.eventId) return;
      group.succeeded = requestId;
      // Install before projecting the row so automatic acknowledgement cannot undo this mark.
      if (!mark.explicitlyEntered) conversationUnreadSuppressionsRef.current.set(key, { taskUuid, eventId: unread.eventId });
      setConversationSidebar((current) => {
        const next = applyConversationSidebarTaskUnread(current, projectId, taskId, unread, taskUuid);
        conversationSidebarRef.current = next;
        return next;
      });
    } catch (err) {
      if (requestId > group.succeeded) setError(displayAppError(t, err));
    } finally {
      group.pending.delete(mark);
      if (group.pending.size === 0) inFlight.delete(key);
      if (mark.deferredRead) setConversationReadRetry(retry => retry + 1);
    }
  }, [t]);

  const applyConversationTaskActivity = useCallback((
    projectId: string,
    taskId: string,
    activity: ConversationTaskActivityVm | null,
    taskActivityAt?: string | null,
  ) => {
    setConversationSidebar((current) => {
      const next = applyConversationSidebarTaskActivity(
        current,
        projectId,
        taskId,
        activity,
        taskActivityAt,
      );
      conversationSidebarRef.current = next;
      return next;
    });
  }, []);

  const applyConversationLifecycleSnapshotToSidebar = useCallback((
    projectId: string,
    taskId: string,
    runId: string,
    lifecycle: Parameters<typeof conversationTaskActivityFromLifecycle>[0],
    activity = conversationTaskActivityFromLifecycle(lifecycle),
    taskActivityAt?: string | null,
  ) => {
    setConversationSidebar((current) => {
      const withActivity = applyConversationSidebarTaskActivity(
        current,
        projectId,
        taskId,
        activity,
        taskActivityAt,
      );
      const next = applyConversationSidebarRunLifecycle(
        withActivity,
        projectId,
        taskId,
        runId,
        lifecycle,
      );
      conversationSidebarRef.current = next;
      return next;
    });
  }, []);

  // Derive active workspace: explicit local state > persisted lastActiveWorkspaceId > first workspace
  const effectiveWorkspaceId =
    activeWorkspaceId
    ?? conversationSidebar.lastActiveWorkspaceId
    ?? conversationSidebar.workspaces[0]?.projectId
    ?? 'default';

  const rememberConversationWorkspace = useCallback((projectId: string) => {
    cancelConversationSidebarReveal();
    activeWorkspaceIdRef.current = projectId;
    setActiveWorkspaceId(projectId);
    workspaceRevealRequestIdRef.current += 1;
    setWorkspaceRevealRequest({ projectId, requestId: workspaceRevealRequestIdRef.current });
    setConversationSidebar((prev) => {
      const next = prioritizeConversationSidebarWorkspace(prev, projectId);
      conversationSidebarRef.current = next;
      return next;
    });
    saveLastConversationWorkspace(projectId).catch(() => {});
    const taskPageStatus = conversationSidebarRef.current.workspaceTaskPages[projectId]?.status ?? 'not-loaded';
    if (taskPageStatus === 'not-loaded' || taskPageStatus === 'error') {
      void loadConversationWorkspaceTasks(projectId).catch(() => {});
    }
  }, [loadConversationWorkspaceTasks, cancelConversationSidebarReveal]);
  // "最近使用"的语义是**发起**而非打开：新建会话、继续旧会话、rerun、排队
  // 实际派发都算使用；仅点开查看不计入。create/rerun 在各自成功路径标记；
  // 继续会话与队列派发由会话事件监听标记（见 subscribeConversationEvents）。
  // 静默标记：不带 create 路径的 reveal/草稿工作空间切换副作用。
  const markConversationWorkspaceUsed = useCallback((projectId: string) => {
    if (conversationSidebarRef.current.lastActiveWorkspaceId === projectId) return;
    setConversationSidebar((prev) => {
      const next = prioritizeConversationSidebarWorkspace(prev, projectId);
      conversationSidebarRef.current = next;
      return next;
    });
    saveLastConversationWorkspace(projectId).catch(() => {});
  }, []);
  const activeWorkspace = conversationSidebar.workspaces.find((w) => w.projectId === effectiveWorkspaceId)
    ?? conversationSidebar.workspaces[0];
  const draftWorkspace = conversationSidebar.workspaces.find((w) => w.projectId === draftConversationWorkspaceId)
    ?? activeWorkspace
    ?? conversationSidebar.workspaces[0];
  const conversationWorkspaceContextId = presentedConversationPage.kind === 'conversation-run'
    ? presentedConversationPage.projectId
    : (draftConversationWorkspaceId ?? effectiveWorkspaceId);
  const defaultExpandedWorkspaceId = presentedConversationPage.kind === 'conversation-run'
    ? presentedConversationPage.projectId
    : effectiveWorkspaceId;
  const defaultProjectId = draftWorkspace?.projectId ?? 'default';
  const workbenchProjectId = conversationSidebar.workspaces.find(
    (workspace) => workspace.workspacePath === bootstrap?.repoRoot,
  )?.projectId ?? defaultProjectId;
  const defaultWorkspaceName = draftWorkspace?.name ?? 'Default Workspace';
  const conversationWorkLocationPreference = parseConversationWorkLocationPreference(
    conversationSidebar.preferences?.[CONVERSATION_WORK_LOCATION_PREFERENCE_KEY],
  );
  const conversationWorkLocation = conversationWorkLocationForProject(
    conversationWorkLocationPreference,
    defaultProjectId,
  );
  const conversationRunMode = conversationRunModeForWorkspace(conversationRunModesByWorkspace, defaultProjectId);
  const [agentRegistry, setAgentRegistry] = useState<AgentRegistryVm | null>(null);
  const [managementIntent, setManagementIntent] = useState<number>();
  const diagnosticsStarted = useRef(false);
  const [profiles, setProfiles] = useState<ProfileVm[]>([]);
  const [taskList, setTaskList] = useState<TaskListVm | null>(null);
  const [createTaskDraft, setCreateTaskDraft] = useState<CreateTaskDraftState>(() => createInitialCreateTaskDraft());
  const composerDraftRef = useRef<ConversationComposerDraftBoundaryHandle | null>(null);
  const remoteSubmitPending = useRef(false);
  const [workflow, setWorkflow] = useState<WorkflowVm | null>(null);
  const [workspacePickerOpen, setWorkspacePickerOpen] = useState(false);
  const [loading, setLoading] = useState<VisibleRefreshMode | null>(null);
  const [busy, setBusy] = useState(false);
  const preferenceSaveQueueRef = useRef<Promise<void>>(Promise.resolve());
  const conversationWorkLocationSaveQueueRef = useRef<Promise<void>>(Promise.resolve());
  const preferenceSaveGenerationRef = useRef(0);
  const selectDraftConversationWorkspace = useCallback((projectId: string | null, removedProjectId?: string) => {
    composerDraftRef.current?.changeWorkspace(projectId, removedProjectId);
    setDraftConversationWorkspaceId(projectId);
  }, []);
  // A saved Direct Agent selects the provider, never authorizes a send.
  const forgeItemsPending = useRef(false);
  const forgeSourcePendingNavigation = useRef<number | null>(null);
  async function handleForgeItems(items: ForgeSourceItemVm[], anchorProjectId: string) {
    if (forgeItemsPending.current) return false;
    const navigation = conversationNavigationRequestRef.current;
    const sourcePath = window.location.pathname;
    const stillAtSource = () => sourcePath === window.location.pathname && navigation === conversationNavigationRequestRef.current;
    forgeItemsPending.current = true;
    setBusy(true);
    try {
      const [summary, mode] = await Promise.all([forgeItemsDigest(anchorProjectId, items), loadConversationRunMode(anchorProjectId)]);
      if (!stillAtSource()) return false;
      if (!mode) { setError(t('contextManagement.skills.forgeModeUnavailable')); return false; }
      const content = `${t('forge.itemsPrefill.intro')}

${forgeItemsPrefillMarkdown(t, summary)}`;
      const draft = composerDraftRef.current;
      if (!draft) return false;
      if (draft.occupied) { setError(t('acp.promptQueue.editDraftOccupied')); return false; }
      selectDraftConversationWorkspace(anchorProjectId);
      draft.prefillForge(content, { sourceItems: items, sourceProjectId: anchorProjectId, title: t('forge.itemsPrefill.title', { count: items.length }) });
      onSelectConversation({ kind: 'conversation-home' });
      return true;
    } catch (err) { if (stillAtSource()) setError(displayAppError(t, err)); return false; }
    finally { forgeItemsPending.current = false; setBusy(false); }
  }
  /// 对话式修改(方案 §5.9):既有模板反投影 → 预填修改引导,发送时后端以
  /// 反投影 Spec 作为会话初始存档基线(带既有角色身份,重编译不重复)。
  const handleForgeTemplate = useCallback(async (templateId: string, templateName: string, saveAsCopy: boolean, anchorProjectId: string, isCurrent: () => boolean) => {
    const spec = await forgeFromWorkflow(templateId);
    const stageCount = (spec.workflows ?? []).reduce((sum, wf) => sum + (wf.stages?.length ?? 0), 0);
    if (!isCurrent()) return;
    const draft = composerDraftRef.current;
    if (!draft || draft.occupied) throw new Error(t('acp.promptQueue.editDraftOccupied'));
    selectDraftConversationWorkspace(anchorProjectId);
    draft.prefillForge(
      t(saveAsCopy ? 'forge.modifyPrefill.builtinIntro' : 'forge.modifyPrefill.intro', { name: templateName, count: stageCount }),
      {
        sourceTemplateId: templateId,
        sourceProjectId: anchorProjectId,
        title: templateName,
      },
    );
    onSelectConversation({ kind: 'conversation-home' });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectDraftConversationWorkspace]);
  const [error, setError] = useState<string | { title: string; message: string } | null>(null);
  const [gitRequirement, setGitRequirement] = useState<GitRequirementState | null>(null);

  const persistConversationWorkLocation = useCallback((
    location: ConversationWorkLocation,
    projectId: string,
  ) => {
    const save = conversationWorkLocationSaveQueueRef.current.then(async () => {
      const currentSidebar = conversationSidebarRef.current;
      const currentPreference = parseConversationWorkLocationPreference(
        currentSidebar.preferences?.[CONVERSATION_WORK_LOCATION_PREFERENCE_KEY],
      );
      const nextPreference = setConversationWorkLocationForProject(
        currentPreference,
        projectId,
        location,
      );
      await saveConversationPreference(CONVERSATION_WORK_LOCATION_PREFERENCE_KEY, nextPreference);
      setConversationSidebar((current) => {
        const next = {
          ...current,
          preferences: {
            ...current.preferences,
            [CONVERSATION_WORK_LOCATION_PREFERENCE_KEY]: nextPreference,
          },
        };
        conversationSidebarRef.current = next;
        return next;
      });
    });
    conversationWorkLocationSaveQueueRef.current = save.catch(() => {});
    return save;
  }, []);

  const selectConversationWorkLocation = useCallback(async (
    location: ConversationWorkLocation,
    projectId: string,
  ) => {
    try {
      if (location === 'main') {
        await persistConversationWorkLocation(location, projectId);
        return;
      }
      const capability = await getGitCapability(projectId);
      if (capability.status !== 'ready') {
        setGitRequirement({
          status: capability.status,
          runKind: 'worktree',
          projectId,
          installedVersion: capability.installedVersion,
          minimumVersion: capability.minimumVersion,
        });
        return;
      }
      await persistConversationWorkLocation(location, projectId);
    } catch (err) {
      setError(displayAppError(t, err));
    }
  }, [persistConversationWorkLocation, t]);

  const loadConversationRunMode = useCallback((projectId: string) => {
    const requestId = (conversationRunModeRequestRef.current.get(projectId) ?? 0) + 1;
    conversationRunModeRequestRef.current.set(projectId, requestId);
    setConversationRunModeReadErrors(errors => {
      if (!errors.has(projectId)) return errors;
      const next = new Set(errors);
      next.delete(projectId);
      return next;
    });
    return conversationRunModePersistence.waitFor(projectId)
      .then(() => getConversationRunMode(projectId))
      .then((mode) => {
        if (requestId !== conversationRunModeRequestRef.current.get(projectId)) return undefined;
        const nextMode = conversationRunModeOrDefault(mode);
        const nextModes = setConversationRunModeForWorkspace(conversationRunModesRef.current, projectId, nextMode);
        conversationRunModesRef.current = nextModes;
        setConversationRunModesByWorkspace(nextModes);
        return nextMode;
      })
      .catch(() => {
        if (requestId === conversationRunModeRequestRef.current.get(projectId)) {
          setConversationRunModeReadErrors(errors => new Set(errors).add(projectId));
        }
        return undefined;
      });
  }, [conversationRunModePersistence]);
  const [updateDialogOpen, setUpdateDialogOpen] = useState(false);
  const [releaseNotesOpen, setReleaseNotesOpen] = useState(false);
  const backgroundRefreshInFlightRef = useRef(false);

  useEffect(() => {
    conversationRunRef.current = conversationRun;
    conversationSelectedSessionKeyRef.current = conversationRun?.sessionTree.selectedSessionKey ?? null;
  }, [conversationRun]);

  // 口令输入路由（连接→对话）：壳层是 terminal 事件的唯一订阅者，把 authPrompt
  // 写入口令请求桥——会话驱动的连接由 ACPChatDialog 在 composer 上方渲染输入卡片，
  // 手动连接（或发起对话不在屏幕上）由壳层弹窗兜底。事件只做加速器；webview
  // 重载 / 错过事件时用会话状态 reconcile 恢复（AwaitingAuth 是持续状态）。
  //
  // RFC 4256 信息轮由 SSH 协议层直接处理。
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const pendingLabels = new Map<string, symbol>();
    void subscribeTerminalEvents(async (event) => {
      if (disposed) return;
      if (event.event === 'authPrompt') {
        const round = Symbol();
        pendingLabels.set(event.sessionId, round);
        let session: Awaited<ReturnType<typeof listTerminalSessions>>[number] | undefined;
        try {
          const sessions = await listTerminalSessions();
          session = sessions.find(item => item.sessionId === event.sessionId);
        } catch {
          // 标签解析失败不阻塞输入框
        }
        if (disposed || pendingLabels.get(event.sessionId) !== round) return;
        pendingLabels.delete(event.sessionId);
        if (session && session.status !== 'AwaitingAuth') return;
        // C-2：负载归一与 TerminalPanel 共用（terminal-auth-prompt.ts）。旧负载
        // {message} 与 prompts 缺失在此处归一——壳层此前无条件访问
        // event.prompts.map，旧负载/契约违反会抛 TypeError 使口令弹窗不出现。
        const normalized = normalizeAuthPromptEvent(event);
        if (!normalized.prompts.length) return;
        upsertTerminalOtpRequest({
          sessionId: event.sessionId,
          // 保留完整提示顺序；没有说明时用提示文本作为摘要。
          message: normalized.instructions || normalized.prompts.map((prompt) => prompt.text).join(' ')
            || '',
          prompts: normalized.prompts,
          label: normalized.name ?? session?.label ?? null,
          origin: normalized.origin ?? session?.origin ?? null,
          scopeKey: event.scopeKey ?? session?.scopeKey ?? null,
        });
        return;
      }
      if (event.event === 'failed' || event.event === 'exited') {
        // 会话已终结（认证超时 / 连接失败 / 用户关闭）：输入请求随之消失。
        pendingLabels.delete(event.sessionId);
        resolveTerminalOtpRequest(event.sessionId);
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [t]);

  // 状态兜底：挂载（webview 重载）与切入某个对话 run 时，用后端会话状态恢复
  // 错过事件的口令输入请求。
  const presentedOtpRun = presentedConversationPage.kind === 'conversation-run'
    ? {
      projectId: presentedConversationPage.projectId,
      taskId: presentedConversationPage.taskId,
      runId: presentedConversationPage.runId,
    }
    : null;
  const presentedOtpRunKey = presentedOtpRun
    ? `${presentedOtpRun.projectId}:${presentedOtpRun.taskId}:${presentedOtpRun.runId}`
    : null;
  useEffect(() => {
    let disposed = false;
    const before = getTerminalOtpRequests();
    void listTerminalSessions()
      .then(sessions => {
        if (!disposed && before === getTerminalOtpRequests()) reconcileTerminalOtpRequests(sessions);
      })
      .catch(() => {});
    return () => { disposed = true; };
  }, [presentedConversationPage.kind, presentedOtpRunKey, conversationWorkspaceContextId]);

  const handleConversationAutoFollowChange = useCallback((enabled: boolean) => {
    if (conversationPage.kind !== 'conversation-run') return;
    const mode: ConversationSessionFollowMode = enabled ? 'auto' : 'manual';
    updateConversationSessionFollow(mode, conversationSelectedSessionKeyRef.current);
  }, [conversationPage, updateConversationSessionFollow]);

  useEffect(() => {
    return registerHeartbeatActivityListeners(() => {
      recordActivity().catch(() => {});
    });
  }, []);

  const loadProfiles = useCallback(async () => {
    const result = await getProfiles();
    setProfiles(result.profiles);
    return result.profiles;
  }, []);

  const preferences = bootstrap?.preferences ?? defaultPreferences;
  // Stepping stays gated until the persisted preferences hydrate: startup
  // defaults would otherwise seed the step base and overwrite the persisted
  // zoom with a value the user never saw.
  useDesktopZoomShortcuts(preferences, (percent) => {
    onSaveInterfaceZoomPercent(percent);
  }, bootstrap != null);
  const updaterSettings = bootstrap?.updaterSettings ?? defaultUpdaterSettings;
  const metricsSettings = bootstrap?.metricsSettings ?? null;
  const updateStatus = bootstrap?.updateStatus ?? defaultUpdateStatus;
  const updateBadges = bootstrap?.updateBadges ?? defaultUpdateBadges;
  const availableUpdateVersion = updateStatus.update?.version ?? null;
  const showSettingsUpdateDot = availableUpdateVersion !== null && updateBadges.settingsEntrySeenVersion !== availableUpdateVersion;
  const showSettingsAdvancedUpdateDot = availableUpdateVersion !== null && updateBadges.settingsAdvancedSeenVersion !== availableUpdateVersion;
  const showUpdatesSectionDot = availableUpdateVersion !== null;
  const appInfo = bootstrap?.appInfo ?? defaultAppInfo;
  const [homeConnection, setHomeConnection] = useState<import('@/components/conversation/ComposerConnectionMenu').ConnectionLabel | null>(null);
  // OTP 代输弹窗（连接→对话）：authPrompt 事件在壳层触发，与终端面板挂载状态解耦。
  // 会话驱动的连接：口令输入卡片由该对话的 ACPChatDialog 承接；壳层弹窗只兜底
  // 手动连接（无 origin）和发起对话不在屏幕上的请求。
  const terminalOtpRequests = useTerminalOtpRequests();
  const otpLocation = presentedSessionWorkLocation(presentedConversationPage, conversationRun);
  const otpScope = presentedOtpRun ? (otpLocation ? terminalWorkspace([], presentedOtpRun.projectId, otpLocation).scopeKey : undefined)
    : conversationPageHasDraftWorkspaceScope(presentedConversationPage)
      ? terminalWorkspace([], conversationWorkspaceContextId, otpLocation).scopeKey : null;
  const shellTerminalOtp = terminalOtpRequests.find((request) => (request.scopeKey ?? null) === otpScope && (!request.origin
    || !presentedOtpRun
    || request.origin.projectId !== presentedOtpRun.projectId
    || request.origin.taskId !== presentedOtpRun.taskId
    || request.origin.runId !== presentedOtpRun.runId)) ?? null;
  const appConfig = bootstrap?.appConfig ?? defaultAppConfig;
  useEffect(() => {
    setChannelAppName(appInfo.appName);
  }, [appInfo.appName]);
  const activeWorkspaceLayoutProfile = useMemo(
    () => workspaceLayoutProfileForSurface({
      uiMode,
      conversationPage: presentedConversationPage,
      primaryModule,
      layout: appConfig.workspaceLayout,
    }),
    [appConfig.workspaceLayout, presentedConversationPage, primaryModule, uiMode],
  );
  activeWindowLayoutRef.current = {
    layout: appConfig.workspaceLayout,
    profile: activeWorkspaceLayoutProfile,
  };
  useEffect(() => {
    applyAppearance(preferences.appearance);
  }, [preferences.appearance]);

  useEffect(() => {
    if (preferences.appearance.colorScheme !== 'system') return undefined;
    const colorScheme = window.matchMedia('(prefers-color-scheme: dark)');
    const syncSystemTheme = () => applyAppearance(preferences.appearance);
    colorScheme.addEventListener('change', syncSystemTheme);
    return () => colorScheme.removeEventListener('change', syncSystemTheme);
  }, [preferences.appearance]);

  useEffect(() => {
    applyPersonalization(preferences.personalization);
    applyWallpaperPersonalization(preferences.personalization.wallpaper, preferences.wallpapers);
  }, [preferences.appearance, preferences.personalization, preferences.wallpapers]);

  useEffect(() => {
    if (typeof localStorage === 'undefined') return;
    localStorage.setItem('gold-band-sidebar-collapsed', sidebarCollapsed ? 'true' : 'false');
  }, [sidebarCollapsed]);

  useEffect(() => {
    if (!isTauriRuntime() || !bootstrap) return;
    let cancelled = false;
    const revealWindow = async () => {
      const appWindow = getCurrentWindow();
      if (!windowRevealedRef.current) {
        await syncDesktopWindowSurface(resolveAppearance(preferences.appearance));
      }
      await syncDesktopWindowMinimum(
        appWindow,
        appConfig.workspaceLayout,
        activeWorkspaceLayoutProfile,
        windowMinimumSyncStateRef.current,
      ).then((state) => {
        windowMinimumSyncStateRef.current = state;
      }).catch(() => {});
      if (cancelled || windowRevealedRef.current) return;
      windowRevealedRef.current = true;
      await appWindow.show().catch(() => {
        windowRevealedRef.current = false;
      });
    };
    windowLayoutSyncRef.current = windowLayoutSyncRef.current
      .catch(() => {})
      .then(revealWindow);
    return () => {
      cancelled = true;
    };
  }, [activeWorkspaceLayoutProfile, appConfig.workspaceLayout, bootstrap, preferences.appearance]);

  useEffect(() => {
    if (!isTauriRuntime()) return undefined;
    const appWindow = getCurrentWindow();
    let active = true;
    let unlisten: (() => void) | undefined;

    appWindow.onResized(() => {
      if (!windowMinimumSyncStateRef.current.pending) return;
      windowLayoutSyncRef.current = windowLayoutSyncRef.current
        .catch(() => {})
        .then(async () => {
          if (!active || !windowMinimumSyncStateRef.current.pending) return;
          const target = activeWindowLayoutRef.current;
          if (!target) return;
          const state = await syncDesktopWindowMinimum(
            appWindow,
            target.layout,
            target.profile,
            windowMinimumSyncStateRef.current,
          );
          if (active) windowMinimumSyncStateRef.current = state;
        })
        .catch(() => {});
    }).then((dispose) => {
      if (active) {
        unlisten = dispose;
      } else {
        dispose();
      }
    }).catch(() => {});

    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return undefined;
    // 只同步当前展示的会话；窗口是否在前台由后端发送通知时向系统读取。
    const convPage = conversationPage.kind === 'conversation-run' ? conversationPage : null;
    const leaf = convPage ? selectedConversationLeaf(conversationRun?.sessionTree) : null;
    void updateNotificationAttention({
      backgroundMessageTitle: t('conversation.sidebar.terminalResult.new-message'),
      multicaAutoTitle: t('remote.auto.notificationTitle'),
      projectId: convPage?.projectId ?? null,
      taskId: convPage?.taskId ?? null,
      runId: convPage?.runId ?? null,
      roundId: leaf?.roundId ?? null,
      nodeId: leaf?.nodeId ?? null,
      attemptId: leaf?.attemptId ?? null,
      outerNodeId: leaf?.outerNodeId ?? null,
      outerAttemptId: leaf?.outerAttemptId ?? null,
    }).catch(() => {});
    return undefined;
  }, [conversationPage, conversationRun, t]);

  useEffect(() => {
    replaceRoute(primaryModule, taskPage, uiMode === 'conversation' ? conversationPage : undefined);
    const onPopState = () => {
      cancelConversationSidebarReveal();
      const nextRoute = routeFromPath(window.location.pathname);
      setUiMode(nextRoute.uiMode);
      setPrimaryModule(nextRoute.module);
      setManagementIntent(undefined);
      setTaskPage(nextRoute.taskPage);
      conversationPageRef.current = nextRoute.conversationPage;
      setConversationPage(nextRoute.conversationPage);
      setWorkspacePickerOpen(false);
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, []);

  // Features outside the shell (file menus, panels) navigate through `requestNavigation`; the
  // shell applies mode + page + route together, like the sidebar's own navigation does.
  const navigationRequest = useNavigationRequest();
  useEffect(() => {
    if (!navigationRequest) return;
    setWorkspacePickerOpen(false);
    if (navigationRequest.destination.page === 'settings') {
      if (uiMode === 'conversation') onSelectConversation({ kind: 'settings' });
      else {
        setPrimaryModule('settings');
        setTaskPage(taskListPage);
        pushRoute('settings', taskListPage);
      }
    }
  }, [navigationRequest]);

  // Update transitions are process-wide. IPC replies and events can arrive in either order.
  const applyBootstrap = useCallback((snapshot: AppBootstrapVm) => {
    configureAcpResourceCacheSessionCount(snapshot.appConfig.acpChatResourceCacheSessionCount);
    setBootstrap(current => current && current.updateStatus.revision >= snapshot.updateStatus.revision
      ? { ...snapshot, updateStatus: current.updateStatus }
      : snapshot);
  }, []);

  const applyUpdateStatus = useCallback((status: UpdateStatusVm) => {
    setBootstrap(current => !current || current.updateStatus.revision >= status.revision
      ? current
      : { ...current, updateStatus: status });
  }, []);

  useEffect(() => {
    let active = true;
    void getAppBootstrap()
      .then(async (bootstrap) => {
        const tag = await loadI18nLanguage(bootstrap.preferences.language);
        if (!active) return;
        document.documentElement.lang = tag;
        seedRemoteImageTrust(bootstrap.remoteImageTrust);
        applyBootstrap(bootstrap);
        // 静默预取设置页运行时区块，让首次进入「通用」也免加载闪烁。
        void prefetchScheduledRuntimeSettings();
        void prefetchImSettings();
        if (shouldAutoOpenWorkspacePicker(bootstrap, initialRoute.uiMode)) {
          setWorkspacePickerOpen(true);
        }
      })
      .catch((err) => {
        if (active) setError(displayAppError(i18n.t.bind(i18n), err));
      });
    return () => {
      active = false;
    };
  }, [applyBootstrap]);

  const appSessionReady = bootstrap != null;
  const conversationShellReady = appSessionReady && uiMode === 'conversation';

  // Publish workspace identity first, then load only the visible task page and pinned summaries.
  // Preference / updater patches replace the bootstrap object; they must not retrigger this load.
  useEffect(() => {
    if (!conversationShellReady) return;
    void loadConversationSidebarBootstrap().catch(() => {});
  }, [conversationShellReady, loadConversationSidebarBootstrap]);

  useEffect(() => {
    if (!conversationShellReady) return undefined;
    let active = true;
    let dispose: (() => void) | undefined;
    void subscribeConversationRunStateUpdates((event) => {
      if (!active) return;
      const currentSidebar = conversationSidebarRef.current;
      const task = findConversationTask(currentSidebar, event.projectId, event.taskId, event.taskUuid);
      if (!event.taskUuid) return;
      const activeProjectId = activeWorkspaceIdRef.current
        ?? currentSidebar.lastActiveWorkspaceId
        ?? currentSidebar.workspaces[0]?.projectId;
      const refreshTarget = conversationSidebarRunStateRefreshTarget(
        currentSidebar,
        event,
        activeProjectId,
      );
      if (refreshTarget?.kind === 'workspace-tasks') {
        void loadConversationWorkspaceTasks(refreshTarget.projectId, null, true).catch(() => {});
      } else if (refreshTarget?.kind === 'task-runs') {
        void loadConversationRunHistory(refreshTarget.task, null, true).catch(() => {});
      }
      conversationRunStateRefreshRef.current?.(event);
      if (!task) return;
      setConversationSidebar((current) => {
        const next = applyConversationSidebarRunStateUpdate(current, event);
        if (next !== current) conversationSidebarRef.current = next;
        return next;
      });
    }).then((unlisten) => {
      if (active) dispose = unlisten;
      else unlisten();
    }).catch(() => {});
    return () => {
      active = false;
      dispose?.();
    };
  }, [conversationShellReady, loadConversationRunHistory, loadConversationWorkspaceTasks]);

  useEffect(() => {
    if (!conversationShellReady) return undefined;
    let active = true;
    let dispose: (() => void) | undefined;
    void subscribeConversationTerminalResultUpdates((event) => {
      if (!active) return;
      const key = conversationUnreadSuppressionKey(event.projectId, event.taskId);
      const { eventId } = event.unreadTerminalResult;
      const pendingMarks = conversationUnreadMarksInFlightRef.current.get(key);
      if (pendingMarks) pendingMarks.lastTerminalEventId = eventId;
      // Only a different episode supersedes an explicit unread mark.
      if (conversationUnreadSuppressionsRef.current.get(key)?.eventId !== eventId) {
        conversationUnreadSuppressionsRef.current.delete(key);
      }
      setConversationSidebar((current) => {
        const next = applyConversationSidebarTerminalResultUpdate(current, event);
        if (next !== current) conversationSidebarRef.current = next;
        return next;
      });
    }).then((unlisten) => {
      if (active) dispose = unlisten;
      else unlisten();
    }).catch(() => {});
    return () => {
      active = false;
      dispose?.();
    };
  }, [conversationShellReady]);

  useEffect(() => {
    if (uiMode !== 'conversation') return;
    const acknowledgementTarget = conversationTerminalResultAcknowledgementTarget(
      conversationSidebar,
      conversationPage,
      conversationRun,
      { foreground: notificationForeground, atBottom: conversationReadViewport?.key === conversationReadKey && conversationReadViewport.atBottom },
    );
    if (!acknowledgementTarget) return;
    if (isConversationUnreadSuppressed(conversationUnreadSuppressionsRef.current, acknowledgementTarget)) return;
    // A pending mark can already be durable before its IPC reply identifies the event.
    const pendingMarks = conversationUnreadMarksInFlightRef.current.get(
      conversationUnreadSuppressionKey(acknowledgementTarget.projectId, acknowledgementTarget.taskId),
    );
    if (pendingMarks) {
      for (const mark of pendingMarks.pending) {
        if (mark.taskUuid !== acknowledgementTarget.taskUuid) continue;
        mark.deferredRead = true;
        return; // Re-evaluate the current view when this mark settles (success, stale reply or failure).
      }
    }
    const acknowledgementKey = `${acknowledgementTarget.projectId}:${acknowledgementTarget.taskId}:${acknowledgementTarget.eventId}`;
    if (conversationTerminalAcknowledgementsInFlightRef.current.has(acknowledgementKey)) return;
    conversationTerminalAcknowledgementsInFlightRef.current.add(acknowledgementKey);
    void acknowledgeConversationTerminalResult(
      acknowledgementTarget.projectId,
      acknowledgementTarget.taskId,
      acknowledgementTarget.eventId,
    ).then((acknowledgement) => {
      setConversationSidebar((current) => {
        // A mark issued while this acknowledgement was in flight wins locally;
        // the backend mark is serialized after the ack by the attention lock.
        if (isConversationUnreadSuppressed(conversationUnreadSuppressionsRef.current, acknowledgementTarget)) return current;
        const next = applyConversationSidebarTerminalResultAcknowledgement(
          current,
          acknowledgementTarget.projectId,
          acknowledgementTarget.taskId,
          acknowledgementTarget.eventId,
          acknowledgement.unreadTerminalResult,
          acknowledgementTarget.taskUuid,
        );
        if (next !== current) conversationSidebarRef.current = next;
        return next;
      });
    }).catch(() => {}).finally(() => {
      conversationTerminalAcknowledgementsInFlightRef.current.delete(acknowledgementKey);
    });
  }, [conversationPage, conversationRun, conversationSidebar, uiMode, notificationForeground, conversationReadViewport, conversationReadKey, conversationReadRetry]);

  useEffect(() => {
    if (!conversationShellReady) return undefined;
    let active = true;
    const dispose = subscribeConversationEvents((event) => {
      if (!active) return;
      const projectId = event.projectId?.trim();
      const taskUuid = event.taskUuid?.trim();
      // 发起即使用：当前打开的会话出现新回合活动（继续旧会话/队列实际
      // 派发的首批事件）时，把该工作空间静默标记为最近使用——侧栏即时
      // 置顶并持久化；其它工作空间的后台任务（定时/编排）不打扰排序。
      if (
        projectId
        && conversationPageRef.current.kind === 'conversation-run'
        && conversationPageRef.current.projectId === projectId
      ) {
        markConversationWorkspaceUsed(projectId);
      }
      const sidebarTask = projectId
        ? findConversationTask(conversationSidebarRef.current, projectId, event.taskId)
        : null;
      if (projectId && taskUuid && sidebarTask?.taskUuid === taskUuid) {
        const sidebarActivity = conversationTaskActivityFromUpdate(event);
        if (event.lifecycle) {
          applyConversationLifecycleSnapshotToSidebar(
            projectId,
            event.taskId,
            event.runId,
            event.lifecycle,
            sidebarActivity === undefined
              ? conversationTaskActivityFromLifecycle(event.lifecycle)
              : sidebarActivity,
            event.taskActivityAt,
          );
        } else if (sidebarActivity !== undefined) {
          applyConversationTaskActivity(
            projectId,
            event.taskId,
            sidebarActivity,
            event.taskActivityAt,
          );
        }
      }
      conversationAcpSessionRefreshRef.current?.(event);
    });
    return () => {
      active = false;
      dispose();
    };
  }, [applyConversationLifecycleSnapshotToSidebar, applyConversationTaskActivity, markConversationWorkspaceUsed, conversationShellReady]);

  const agentSummaryReady = agentRegistry !== null;
  const [agentSummaryFailed, setAgentSummaryFailed] = useState(false);
  useEffect(() => {
    if (!appSessionReady || agentSummaryReady || agentSummaryFailed) return;
    let active = true;
    void getAgentRegistry().then(registry => {
      if (active) setAgentRegistry(previous => previous ?? registry);
    }).catch(() => {
      if (!active) return;
      setAgentSummaryFailed(true);
      console.warn('Failed to load the Agent registry');
    });
    return () => { active = false; };
  }, [appSessionReady, agentSummaryReady, agentSummaryFailed]);

  useEffect(() => {
    if (!appSessionReady || !agentSummaryReady || diagnosticsStarted.current || !isTauriRuntime()) return;
    diagnosticsStarted.current = true;
    void startAgentDiagnostics().catch(() => console.warn('Agent startup diagnostics interrupted'));
  }, [appSessionReady, agentSummaryReady]);

  useEffect(() => {
    if (!conversationShellReady) return;
    loadProfiles().catch(() => setProfiles([]));
    getWorkflowTemplates().then(setConversationWorkflowTemplates).catch(() => {});
  }, [conversationShellReady, loadProfiles]);

  // multica 被动安装（runtime-assets push-install）在后台落库：上方两份列表只在会话壳就绪时
  // 拉一次，装完不重拉会「列表里找不到刚装的资产」（M5-cr 内网反馈）。按 assetType 只重拉
  // 对应领域（data-loading §6 最小作用域）；best-effort 吞错，与首拉同约定。
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void subscribeRuntimeAssetInstalled((event) => {
      if (!active) return;
      if (event.assetType === 'workflow') {
        getWorkflowTemplates().then(setConversationWorkflowTemplates).catch(() => {});
      } else if (event.assetType === 'role') {
        // best-effort 吞错（data-loading §3/§6）：后台重拉失败不得清空已加载的基础数据。
        loadProfiles().catch(() => {});
      }
    }).then((dispose) => {
      if (active) {
        unlisten = dispose;
      } else {
        dispose();
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [loadProfiles]);

  // multica 被动卸载（runtime-assets uninstall）与安装对称：后台移除后按 assetType 重拉对应
  // 列表，否则运行中的列表仍显示已删条目（M5-cw，M5-cr 同类问题的卸载侧）。幂等成功（本地
  // 无变化）不触发事件，重拉仅在真删除后发生。
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void subscribeRuntimeAssetUninstalled((event) => {
      if (!active) return;
      if (event.assetType === 'workflow') {
        getWorkflowTemplates().then(setConversationWorkflowTemplates).catch(() => {});
      } else if (event.assetType === 'role') {
        // best-effort 吞错（data-loading §3/§6）：后台重拉失败不得清空已加载的基础数据。
        loadProfiles().catch(() => {});
      }
    }).then((dispose) => {
      if (active) {
        unlisten = dispose;
      } else {
        dispose();
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [loadProfiles]);

  useEffect(() => {
    if (!conversationShellReady || !draftWorkspace?.projectId || conversationPage.kind === 'run-mode-management') return;
    void loadConversationRunMode(defaultProjectId);
  }, [conversationShellReady, draftWorkspace?.projectId, defaultProjectId, conversationPage.kind === 'run-mode-management', loadConversationRunMode]);

  // Load conversation run when navigating to a run page
  useEffect(() => {
    if (!conversationShellReady || conversationPage.kind !== 'conversation-run') return;
    const { projectId, taskId, runId, roundId } = conversationPage;
    const targetRunKey = conversationRunCacheKey(conversationPage);
    if (conversationSessionFollowRef.current.runKey !== targetRunKey) {
      conversationSessionFollowRef.current = {
        runKey: targetRunKey,
        mode: roundId ? 'manual' : 'auto',
        selectedSessionKey: null,
        version: conversationSessionFollowRef.current.version + 1,
      };
      conversationSelectedSessionKeyRef.current = null;
    }
    const followStateAtRequest = conversationSessionFollowRef.current;
    const requestedSelectedSessionKey = !roundId && followStateAtRequest.mode === 'manual'
      ? followStateAtRequest.selectedSessionKey
      : null;
    const requestId = conversationNavigationRequestRef.current + 1;
    conversationNavigationRequestRef.current = requestId;
    let cancelled = false;
    loadConversationRun(projectId, taskId, runId, requestedSelectedSessionKey)
      .then((run) => {
        const leaf = roundId ? findConversationLeafForPage(run.sessionTree, conversationPage) : null;
        return {
          run,
          explicitSelectedSessionKey: leaf ? conversationSessionKeyFromParts(leaf) : null,
        };
      })
      .then(({ run, explicitSelectedSessionKey }) => {
        if (cancelled || !shouldCommitConversationNavigation(
          requestId,
          conversationNavigationRequestRef.current,
          conversationPageRef.current,
          run,
        )) return;
        const currentPage = conversationPageRef.current;
        if (currentPage.kind !== 'conversation-run') return;
        const canonicalPage = canonicalizeConversationPageIdentity(currentPage, run.taskUuid);
        conversationPageRef.current = canonicalPage;
        if (canonicalPage !== currentPage) {
          setConversationPage(canonicalPage);
        }
        const latestFollowState = conversationSessionFollowRef.current.runKey === targetRunKey
          ? conversationSessionFollowRef.current
          : followStateAtRequest;
        const followSelectionChanged = latestFollowState.version !== followStateAtRequest.version
          && (
            latestFollowState.mode !== followStateAtRequest.mode
            || latestFollowState.selectedSessionKey !== followStateAtRequest.selectedSessionKey
          );
        const selectionPlan = resolveConversationRunReentrySelection({
          followMode: latestFollowState.mode,
          rememberedSelectedSessionKey: latestFollowState.mode === 'manual' || followSelectionChanged
            ? latestFollowState.selectedSessionKey
            : null,
          explicitSelectedSessionKey: followSelectionChanged ? null : explicitSelectedSessionKey,
          defaultSelectedSessionKey: run.sessionTree.selectedSessionKey ?? null,
          hasSessionKey: (key) => Boolean(findConversationLeafByKey(run.sessionTree, key)),
        });
        conversationSessionFollowRef.current = {
          runKey: targetRunKey,
          mode: selectionPlan.followMode,
          selectedSessionKey: selectionPlan.selectedSessionKey,
          version: latestFollowState.version + (
            latestFollowState.mode !== selectionPlan.followMode
            || latestFollowState.selectedSessionKey !== selectionPlan.selectedSessionKey
              ? 1
              : 0
          ),
        };
        conversationSelectedSessionKeyRef.current = selectionPlan.selectedSessionKey;
        applyConversationRunSnapshot(run, 'initial-load', {
          selectedSessionKey: selectionPlan.selectedSessionKey,
          preserveSelectedSession: selectionPlan.preserveSelectedSession,
        });
      })
      .catch((err: unknown) => {
        if (cancelled) return;
        if (shouldSurfaceConversationNavigationError(
          requestId,
          conversationNavigationRequestRef.current,
          conversationPage,
          conversationPageRef.current,
        )) {
          const message = displayAppError(t, err);
          if (conversationPageMatchesRun(conversationPage, conversationRunRef.current)) setError(message);
          else setRunLoadFailure({ page: conversationPage, message });
        }
      });
    return () => { cancelled = true; };
  }, [applyConversationRunSnapshot, conversationPage, conversationShellReady, loadConversationRun, t]);

  useEffect(() => {
    if (!conversationShellReady || conversationPage.kind !== 'conversation-run') return undefined;
    if (!conversationPageMatchesRun(conversationPage, conversationRun)) return undefined;
    const taskUuid = conversationRun?.taskUuid?.trim();
    if (!taskUuid) return undefined;
    let active = true;
    let refreshTimer: number | null = null;
    let refreshInFlight = false;
    let refreshAgain = false;
    let pendingEventSessionKey: string | null = null;
    let pendingEventRuntimeControlled = false;
    let pendingEventControlTransitionCause: ConversationAttemptLifecycleVm['control']['transitionCause'] = undefined;
    let pendingCanonicalRunBoundary = false;
    let canonicalRunBoundaryInFlight = false;
    const { projectId, taskId, runId } = conversationPage;

    const refreshConversationRun = () => {
      refreshTimer = null;
      if (refreshInFlight) {
        refreshAgain = true;
        return;
      }
      refreshInFlight = true;
      const followStateAtRequest = conversationSessionFollowRef.current;
      const currentSelectedKey = conversationSelectedSessionKeyRef.current
        ?? conversationRunRef.current?.sessionTree.selectedSessionKey
        ?? null;
      const currentRun = conversationRunRef.current;
      const currentSelectedLeaf = currentRun
        ? findConversationLeafByKey(currentRun.sessionTree, currentSelectedKey)
        : null;
      const selectedKey = resolveConversationRefreshSelectedSessionKey({
        followMode: followStateAtRequest.mode,
        pendingEventSessionKey,
        currentSelectedKey,
        currentSelectedTerminal: isTerminalConversationSessionStatus(
          currentSelectedLeaf?.lifecycle?.runtime.status ?? currentSelectedLeaf?.status,
        ),
        currentSelectedRuntimeControlled: isRuntimeControlledConversationLifecycle(currentSelectedLeaf?.lifecycle),
        currentSelectedControlTransitionCause: currentSelectedLeaf?.lifecycle?.control.transitionCause,
        pendingEventRuntimeControlled,
        pendingEventControlTransitionCause,
      });
      canonicalRunBoundaryInFlight = pendingCanonicalRunBoundary;
      pendingEventSessionKey = null;
      pendingEventRuntimeControlled = false;
      pendingEventControlTransitionCause = undefined;
      pendingCanonicalRunBoundary = false;
      loadConversationRun(projectId, taskId, runId, selectedKey)
        .then((run) => {
          if (!active || run.taskUuid !== taskUuid) return;
          const latestFollowState = conversationSessionFollowRef.current;
          const latestSelectedKey = latestFollowState.selectedSessionKey
            ?? conversationSelectedSessionKeyRef.current
            ?? null;
          const latestRun = conversationRunRef.current;
          const latestSelectedLeaf = latestRun
            ? findConversationLeafByKey(latestRun.sessionTree, latestSelectedKey)
            : null;
          const responseTargetLeaf = findConversationLeafByKey(run.sessionTree, selectedKey);
          const effectiveSelectedKey = resolveConversationRefreshSelectedSessionKey({
            followMode: latestFollowState.mode,
            pendingEventSessionKey: selectedKey,
            currentSelectedKey: latestSelectedKey,
            currentSelectedTerminal: isTerminalConversationSessionStatus(
              latestSelectedLeaf?.lifecycle?.runtime.status ?? latestSelectedLeaf?.status,
            ),
            currentSelectedRuntimeControlled: isRuntimeControlledConversationLifecycle(latestSelectedLeaf?.lifecycle),
            currentSelectedControlTransitionCause: latestSelectedLeaf?.lifecycle?.control.transitionCause,
            pendingEventRuntimeControlled: isRuntimeControlledConversationLifecycle(responseTargetLeaf?.lifecycle),
            pendingEventControlTransitionCause: responseTargetLeaf?.lifecycle?.control.transitionCause,
          });
          applyConversationRunSnapshot(run, 'live-refresh', {
            selectedSessionKey: effectiveSelectedKey,
            preserveSelectedSession: latestFollowState.mode === 'manual',
          });
        })
        .catch(() => {})
        .finally(() => {
          refreshInFlight = false;
          canonicalRunBoundaryInFlight = false;
          if (!active || !refreshAgain) return;
          refreshAgain = false;
          if (refreshTimer === null) {
            refreshTimer = window.setTimeout(refreshConversationRun, 0);
          }
        });
    };

    const queueConversationRunRefresh = (
      sessionKey?: string | null,
      runtimeControlled = false,
      controlTransitionCause?: ConversationAttemptLifecycleVm['control']['transitionCause'],
      delayMs = 120,
      canonicalRunBoundary = false,
    ) => {
      // A canonical NodeStarted event is the auto-follow boundary. A late ACP
      // update from the node that just completed must not replace that target,
      // including while its Run snapshot request is in flight. Newer canonical
      // Run boundaries may still supersede it.
      if (sessionKey !== undefined && (
        canonicalRunBoundary
        || (!pendingCanonicalRunBoundary && !canonicalRunBoundaryInFlight)
      )) {
        pendingEventSessionKey = sessionKey;
        pendingEventRuntimeControlled = runtimeControlled;
        pendingEventControlTransitionCause = controlTransitionCause;
        pendingCanonicalRunBoundary = canonicalRunBoundary;
      }
      if (refreshTimer !== null) {
        if (delayMs === 0) {
          window.clearTimeout(refreshTimer);
          refreshTimer = window.setTimeout(refreshConversationRun, 0);
        }
        return;
      }
      refreshTimer = window.setTimeout(refreshConversationRun, delayMs);
    };

    const refreshSelectedRunFromStateEvent: Parameters<typeof subscribeConversationRunStateUpdates>[0] = (event) => {
      if (!active) return;
      const currentRun = conversationRunRef.current;
      const isCurrentRun = event.runId === runId;
      const isSuccessorRun = currentRun?.rerunSuccessorRunId === event.runId;
      if (event.projectId !== projectId || event.taskId !== taskId || event.taskUuid !== taskUuid || (!isCurrentRun && !isSuccessorRun)) return;
      if (!isCurrentRun) {
        // Retryability of a sealed source depends on its active successor. Reload
        // the source without adopting the successor's session locator.
        queueConversationRunRefresh(undefined, false, undefined, 0, false);
        return;
      }
      const sessionKey = conversationSessionKeyFromParts(event);
      const eventLeaf = currentRun
        ? findConversationLeafByKey(currentRun.sessionTree, sessionKey)
        : null;
      queueConversationRunRefresh(
        sessionKey,
        event.eventKind === 'node-started'
          ? true
          : isRuntimeControlledConversationLifecycle(eventLeaf?.lifecycle),
        eventLeaf?.lifecycle?.control.transitionCause,
        0,
        true,
      );
    };
    conversationRunStateRefreshRef.current = refreshSelectedRunFromStateEvent;

    const refreshSelectedRunFromAcpEvent: Parameters<typeof subscribeConversationEvents>[0] = (event) => {
      if (!active) return;
      if (event.projectId !== projectId || event.taskUuid !== taskUuid || event.runId !== runId) return;
      const sessionKey = conversationSessionKeyFromParts(event);
      const currentRun = conversationRunRef.current;
      const currentSelectedKey = conversationSelectedSessionKeyRef.current
        ?? currentRun?.sessionTree.selectedSessionKey
        ?? null;
      const treeHasSession = currentRun
        ? conversationTreeHasSessionKey(currentRun.sessionTree, sessionKey)
        : false;
      const alreadySelected = currentSelectedKey === sessionKey;
      const currentSelectedLeaf = currentRun
        ? findConversationLeafByKey(currentRun.sessionTree, currentSelectedKey)
        : null;
      const incomingLeaf = currentRun
        ? findConversationLeafByKey(currentRun.sessionTree, sessionKey)
        : null;
      const currentSelectedRuntimeControlled = isRuntimeControlledConversationLifecycle(currentSelectedLeaf?.lifecycle);
      const incomingRuntimeControlled = isRuntimeControlledConversationLifecycle(
        event.lifecycle ?? incomingLeaf?.lifecycle,
      );
      const currentSelectedActive = Boolean(
        currentSelectedLeaf && (isConversationActiveLifecycle(currentSelectedLeaf.lifecycle) || isConversationActiveStatus(currentSelectedLeaf.status)),
      );
      const currentSelectedTerminal = isTerminalConversationSessionStatus(
        currentSelectedLeaf?.lifecycle?.runtime.status ?? currentSelectedLeaf?.status,
      );
      const hasRuntimeSnapshot = Boolean(event.session || event.lifecycle);
      const incomingActive = event.lifecycle
        ? isConversationActiveLifecycle(event.lifecycle)
        : event.session
          ? isConversationActiveStatus(event.session.status)
          : Boolean(event.event);
      const followState = conversationSessionFollowRef.current;
      const eventSelectedSessionKey = resolveConversationEventSelectedSessionKey({
        currentSelectedKey,
        incomingSessionKey: sessionKey,
        followMode: followState.mode,
        currentSelectedActive,
        currentSelectedTerminal,
        incomingActive,
        currentSelectedRuntimeControlled,
        currentSelectedControlTransitionCause: currentSelectedLeaf?.lifecycle?.control.transitionCause,
        incomingRuntimeControlled,
      });
      const followPending = currentSelectedKey !== sessionKey
        && eventSelectedSessionKey === sessionKey;
      const refreshStatus = conversationAcpRunRefreshStatus({
        dynamicSession: Boolean(event.outerNodeId && event.outerAttemptId),
        lifecycle: event.lifecycle,
        sessionStatus: event.session?.status,
      });
      const updatePlan = planConversationAcpRunUpdate({
        treeHasSession,
        alreadySelected,
        hasRuntimeSnapshot,
        hasLiveEvent: Boolean(event.event),
        sessionStatus: refreshStatus,
        pendingPermissionCount: event.session?.pendingInteractions?.filter(
          (interaction) => interaction.kind === 'permission',
        ).length ?? 0,
        followPending,
      });
      const runtimeSnapshot = {
        projectId: event.projectId,
        taskId: event.taskId,
        taskUuid: event.taskUuid,
        runId: event.runId,
        roundId: event.roundId,
        nodeId: event.nodeId,
        attemptId: event.attemptId,
        outerNodeId: event.outerNodeId,
        outerAttemptId: event.outerAttemptId,
        sessionId: event.session?.sessionId,
        sessionStartedAt: event.session?.sessionStartedAt,
        lifecycle: event.lifecycle,
      };
      if (hasRuntimeSnapshot && updatePlan.patchSelectedSession) {
        setConversationRun((current) => {
          const patched = applyConversationSelectedSessionSnapshot(current, runtimeSnapshot);
          conversationRunRef.current = patched;
          return patched;
        });
      }
      if (hasRuntimeSnapshot && updatePlan.patchBackgroundSession) {
        setConversationRun((current) => {
          const patched = applyConversationBackgroundSessionRuntimeSnapshot(current, runtimeSnapshot);
          conversationRunRef.current = patched;
          return patched;
        });
      }
      if (!updatePlan.queueRunRefresh) {
        return;
      }
      queueConversationRunRefresh(
        eventSelectedSessionKey,
        incomingRuntimeControlled,
        (event.lifecycle ?? incomingLeaf?.lifecycle)?.control.transitionCause,
      );
    };
    conversationAcpSessionRefreshRef.current = refreshSelectedRunFromAcpEvent;

    return () => {
      active = false;
      if (refreshTimer !== null) window.clearTimeout(refreshTimer);
      if (conversationRunStateRefreshRef.current === refreshSelectedRunFromStateEvent) {
        conversationRunStateRefreshRef.current = null;
      }
      if (conversationAcpSessionRefreshRef.current === refreshSelectedRunFromAcpEvent) {
        conversationAcpSessionRefreshRef.current = null;
      }
    };
  }, [applyConversationRunSnapshot, conversationPage, conversationRun?.projectId, conversationRun?.runId, conversationRun?.taskId, conversationRun?.taskUuid, conversationShellReady, loadConversationRun]);

  useEffect(() => {
    const apply = (event: Event) => {
      const update = (event as CustomEvent<AgentModelConfigUpdate>).detail;
      setAgentRegistry(current => applyAgentModelConfigUpdate(current, update));
    };
    window.addEventListener(AGENT_MODEL_CONFIG_UPDATED_EVENT, apply);
    return () => window.removeEventListener(AGENT_MODEL_CONFIG_UPDATED_EVENT, apply);
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return undefined;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen<ManagedAgentVm>(AGENT_REGISTRY_UPDATED_EVENT, ({ payload }) => {
      if (active) setAgentRegistry(current => applyAgentDiagnosticUpdate(current, payload, 'registry'));
    }).then((dispose) => {
      if (active) {
        unlisten = dispose;
      } else {
        dispose();
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  // 远程任务状态变更→ 同步本地侧栏：远程任务执行会在本地工作空间
  // 创建会话任务、完成时更新状态。订阅 remote-tasks-updated 让本地侧栏即时反映这些变化
  // （对齐正常 createConversationRun 路径的手动 sidebar refresh，避免远程路径漏刷新）。
  // 复用 useEventDrivenRefresh：事件风暴去重 + 异步 unlisten 防泄漏。刷新直接走 main 的
  // loadConversationSidebarBootstrap 单飞管线（bootstrap 合并 + 工作区任务补拉），
  // best-effort 吞错。
  useEventDrivenRefresh(
    async () => {
      try {
        await loadConversationSidebarBootstrap();
      } catch {
        // best-effort：事件驱动刷新失败不阻断 UI，手动操作仍会触发正常刷新。
      }
    },
    [subscribeRemoteTaskUpdates],
  );

  useEffect(() => {
    if (!appSessionReady || !isTauriRuntime()) return undefined;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen<UpdateStatusVm>(UPDATE_STATUS_EVENT, ({ payload }) => {
      if (!active) return;
      applyUpdateStatus(payload);
    }).then(async (dispose) => {
      if (!active) return dispose();
      unlisten = dispose;
      // Equal revisions preserve the persisted release from the initial idle bootstrap.
      const status = await getUpdateStatus();
      if (active) applyUpdateStatus(status);
    }).catch(() => console.warn('Failed to synchronize the desktop update status'));
    return () => {
      active = false;
      unlisten?.();
    };
  }, [appSessionReady, applyUpdateStatus]);

  useEffect(() => {
    if (updateStatus.status !== 'downloading') setUpdateDownloadProgress(null);
  }, [updateStatus.status]);

  useEffect(() => {
    if (!isTauriRuntime()) return undefined;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen<UpdateDownloadProgressVm>(UPDATE_DOWNLOAD_PROGRESS_EVENT, (event) => {
      if (!active) return;
      setUpdateDownloadProgress(event.payload);
    }).then((dispose) => {
      if (active) {
        unlisten = dispose;
      } else {
        dispose();
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const resetWorkspaceViews = () => {
    setTaskPage({ kind: 'task-list' });
    // The registry belongs to the app session and survives workspace changes.
    setTaskList(null);
    setCreateTaskDraft(createInitialCreateTaskDraft());
    setWorkflow(null);
    setPrimaryModule('task-orchestration');
    setWorkspacePickerOpen(false);
  };

  const isAgentManagement = primaryModule === 'agent-management';
  const managementRegistry = isAgentManagement ? agentRegistry : null;
  const hasPageData = isAgentManagement
    ? managementRegistry !== null
    : primaryModule === 'knowledge-base'
      ? true
      : taskPage.kind === 'task-list'
      ? taskList !== null
      : workflow !== null;

  const refresh = useCallback(async (mode: RefreshMode = 'manual') => {
    if (!bootstrap || (isAgentManagement && mode !== 'manual')) return;
    if (mode === 'background' && backgroundRefreshInFlightRef.current) return;
    if (mode === 'manual' && primaryModule === 'task-orchestration') setAgentSummaryFailed(false);
    if (mode === 'background') {
      backgroundRefreshInFlightRef.current = true;
    } else {
      setLoading(mode);
    }
    setError(null);
    try {
      if (isAgentManagement) {
        const snapshot = await getAgentRegistry();
        // A diagnostic event or edit may have changed the registry during the read.
        setAgentRegistry(current => current === managementRegistry ? snapshot : current);
        setAgentSummaryFailed(false);
      } else if (primaryModule === 'knowledge-base') {
        return;
      } else if (taskPage.kind === 'task-list') {
        setTaskList(await getTaskList());
      } else {
        setWorkflow(await getWorkflow(taskPage.taskId));
      }
    } catch (err) {
      setError(displayAppError(t, err));
    } finally {
      if (mode === 'background') {
        backgroundRefreshInFlightRef.current = false;
      } else {
        setLoading(null);
      }
    }
  }, [bootstrap, isAgentManagement, managementRegistry, primaryModule, t, taskPage]);

  useEffect(() => {
    if (uiMode !== 'workbench' || isAgentManagement) return;
    void refresh(hasPageData ? 'background' : 'initial');
  }, [hasPageData, isAgentManagement, refresh, uiMode]);

  useEffect(() => {
    if (isAgentManagement || !shouldRunWorkbenchBackgroundRefresh({
      uiMode,
      bootstrapReady: Boolean(bootstrap),
      hasPageData,
    })) return undefined;
    let intervalId: number;
    const startInterval = (ms: number) => {
      window.clearInterval(intervalId);
      intervalId = window.setInterval(() => void refresh('background'), ms) as unknown as number;
    };
    startInterval(WORKBENCH_BACKGROUND_REFRESH_INTERVAL_MS);
    const onVisibilityChange = () => {
      startInterval(document.hidden ? WORKBENCH_BACKGROUND_REFRESH_HIDDEN_INTERVAL_MS : WORKBENCH_BACKGROUND_REFRESH_INTERVAL_MS);
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => {
      window.clearInterval(intervalId);
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, [bootstrap, hasPageData, isAgentManagement, refresh, uiMode]);

  const openProfileManagement = () => {
    setWorkspacePickerOpen(false);
    setPrimaryModule('knowledge-base');
    pushRoute('knowledge-base', taskPage);
  };

  const navigate = (page: TaskPage) => {
    setPrimaryModule('task-orchestration');
    setWorkspacePickerOpen(false);
    setTaskPage(page);
    pushRoute('task-orchestration', page);
  };

  // 干预弹窗「查看详情」导航：按 uiMode deep link 到对应节点。
  const handleInterventionNavigate = useCallback((event: InterventionNavigateEventVm) => {
    setWorkspacePickerOpen(false);
    if ('scheduledTaskId' in event) {
      const target = scheduledNotificationNavigation(event);
      if (target.kind === 'scheduled-detail') {
        const page: ConversationPage = {
          kind: 'scheduled-task-detail',
          projectId: target.projectId,
          scheduledTaskId: target.scheduledTaskId,
        };
        onSelectConversation(page);
        return;
      }
      const page: ConversationPage = {
        kind: 'conversation-run',
        projectId: target.projectId,
        taskId: target.taskId,
        runId: target.runId,
        roundId: target.roundId ?? undefined,
        attemptId: target.attemptId ?? undefined,
      };
      onSelectConversation(page);
      return;
    }
    // The route effect is the sole run loader; complete identity lets this entry restore cache first.
    onSelectConversation(conversationPageForIntervention(event));
  }, []);

  useInterventionNotifications(handleInterventionNavigate);
  useScheduledNotifications();

  const runAction = async <T,>(
    action: () => Promise<T>,
    options?: { surfaceError?: boolean; rethrow?: boolean },
  ) => {
    setBusy(true);
    setError(null);
    try {
      const result = await action();
      await refresh('background');
      return result;
    } catch (err) {
      const gitRequirementDetailsValue = gitRequirementDetails(err);
      if (gitRequirementDetailsValue) {
        setGitRequirement({ ...gitRequirementDetailsValue, runKind: 'workflow', projectId: defaultProjectId });
      }
      if (options?.surfaceError !== false) {
        setError(gitRequirementDetailsValue ? null : displayAppError(t, err));
      }
      if (options?.rethrow) {
        throw err;
      }
      return undefined;
    } finally {
      setBusy(false);
    }
  };

  const updateConversationRunMode = (mode: ConversationRunModeVm, projectId = defaultProjectId, confirmSave = false) => {
    const requestVersion = (conversationRunModeRequestRef.current.get(projectId) ?? 0) + 1;
    conversationRunModeRequestRef.current.set(projectId, requestVersion);
    const currentMode = conversationRunModeForWorkspace(conversationRunModesRef.current, projectId);
    const nextMode = mergeConversationRunMode(currentMode, mode);
    const publishMode = () => {
      if (conversationRunModeRequestRef.current.get(projectId) !== requestVersion) return;
      const nextModes = setConversationRunModeForWorkspace(conversationRunModesRef.current, projectId, nextMode);
      conversationRunModesRef.current = nextModes;
      setConversationRunModesByWorkspace(nextModes);
    };
    const write = conversationRunModePersistence.enqueue(projectId, nextMode);
    // Explicit management writes are only reflected after persistence succeeds.
    if (confirmSave) return write.then(publishMode);
    publishMode();
    return write.catch(() => {});
  };

  const onStopRun = (taskId: string, runId: string) => {
    void runAction(() => pauseRun(taskId, runId));
  };

  const onConversationPauseRun = async (projectId: string, taskId: string, runId: string) => {
    if (conversationRunStopPendingRef.current) return;
    conversationRunStopPendingRef.current = true;
    const requestVersion = conversationStopRequestRef.current + 1;
    conversationStopRequestRef.current = requestVersion;
    setError(null);
    const targetRun = conversationRunRef.current;
    try {
      await pauseRun(taskId, runId, projectId);
      if (conversationStopRequestRef.current !== requestVersion) return;
      if (targetRun
        && targetRun.projectId === projectId
        && targetRun.taskId === taskId
        && targetRun.runId === runId) {
        await refreshPresentedConversationRun(targetRun, 'session-stopped');
      }
      if (conversationStopRequestRef.current !== requestVersion) return;
      const sidebarTask = findConversationTask(conversationSidebarRef.current, projectId, taskId);
      if (sidebarTask) void loadConversationRunHistory(sidebarTask).catch(() => {});
    } catch (err) {
      if (conversationStopRequestRef.current === requestVersion) {
        setError(displayAppError(t, err));
      }
    } finally {
      if (conversationStopRequestRef.current === requestVersion) {
        conversationRunStopPendingRef.current = false;
      }
    }
  };

  const onCreateTask = async (input: CreateTaskInput) => {
    const created = await runAction(() => createTask(input), { surfaceError: false, rethrow: true });
    if (created) setWorkflow(created);
    return created;
  };

  const onSaveTaskWorkflow = async (taskId: string, workflow: WorkflowDsl, modelBindings: WorkflowModelBindings) => {
    setBusy(true);
    setError(null);
    try {
      const saved = await saveTaskWorkflow(undefined, taskId, workflow, modelBindings);
      setWorkflow(saved);
      return saved;
    } finally {
      setBusy(false);
    }
  };

  const applyWorkspace = (nextBootstrap: AppBootstrapVm) => {
    applyBootstrap(nextBootstrap);
    resetWorkspaceViews();
    replaceRoute('task-orchestration', { kind: 'task-list' });
  };

  const onChooseWorkspace = async () => {
    setBusy(true);
    setError(null);
    try {
      const nextBootstrap = await chooseWorkspace();
      if (nextBootstrap) {
        applyWorkspace(nextBootstrap);
      }
    } catch (err) {
      setError(displayAppError(t, err));
    } finally {
      setBusy(false);
    }
  };

  const onSelectRecentWorkspace = async (workspace: string) => {
    setBusy(true);
    setError(null);
    try {
      applyWorkspace(await selectRecentWorkspace(workspace));
    } catch (err) {
      setError(displayAppError(t, err));
    } finally {
      setBusy(false);
    }
  };

  const onRemoveRecentWorkspace = async (workspace: string) => {
    setBusy(true);
    setError(null);
    try {
      applyBootstrap(await removeRecentWorkspace(workspace));
    } catch (err) {
      setError(displayAppError(t, err));
    } finally {
      setBusy(false);
    }
  };

  const onSavePreferences = (appearance: AppearancePreference, personalization: PersonalizationPreference, language: DesktopLanguage, useLocalClaude: boolean, verboseLogging: boolean, browser: PreferencesVm['browser']) => {
    const generation = ++preferenceSaveGenerationRef.current;
    setBusy(true);
    const save = preferenceSaveQueueRef.current
      .catch(() => undefined)
      .then(() => saveDesktopPreferences(appearance, personalization, language, useLocalClaude, verboseLogging, browser))
      .then(async (saved) => {
        if (generation !== preferenceSaveGenerationRef.current) return;
        const tag = await loadI18nLanguage(saved.language);
        if (generation !== preferenceSaveGenerationRef.current) return;
        document.documentElement.lang = tag;
        setBootstrap((current) => current ? { ...current, preferences: saved } : current);
      })
      .catch((err) => {
        if (generation === preferenceSaveGenerationRef.current) setError(displayAppError(t, err));
      })
      .finally(() => {
        if (generation === preferenceSaveGenerationRef.current) setBusy(false);
      });
    preferenceSaveQueueRef.current = save;
  };

  // Graph-control direction toggles are background gestures like the zoom
  // shortcuts: a full preference round-trip could capture a stale
  // personalization (e.g. a just-persisted shortcut zoom whose re-render has
  // not landed) and silently revert it, so this persists exactly one field
  // through the same serialized queue.
  const onSaveWorkflowGraphDirection = (next: WorkflowGraphDirectionPreference) => {
    const generation = ++preferenceSaveGenerationRef.current;
    const save = preferenceSaveQueueRef.current
      .catch(() => undefined)
      .then(() => saveWorkflowGraphDirection(next))
      .then((saved) => {
        if (generation !== preferenceSaveGenerationRef.current) return;
        applySavedPreferences(saved);
      })
      .catch((err) => {
        if (generation === preferenceSaveGenerationRef.current) setError(displayAppError(t, err));
      });
    preferenceSaveQueueRef.current = save;
  };

  // Shortcut zoom commits persist exactly one field through the same serialized
  // queue as full preference saves: the canonical personalization is read
  // server-side, so startup defaults still live in the frontend (bootstrap IPC
  // in flight) can never round-trip into storage. A background gesture must
  // not flip the busy UI.
  const onSaveInterfaceZoomPercent = (percent: number) => {
    const generation = ++preferenceSaveGenerationRef.current;
    const save = preferenceSaveQueueRef.current
      .catch(() => undefined)
      .then(() => saveInterfaceZoomPercent(percent))
      .then((saved) => {
        if (generation !== preferenceSaveGenerationRef.current) return;
        applySavedPreferences(saved);
      })
      .catch((err) => {
        if (generation === preferenceSaveGenerationRef.current) setError(displayAppError(t, err));
      });
    preferenceSaveQueueRef.current = save;
  };
  // Latest-ref keeps the context value stable so graph surfaces do not re-render
  // on unrelated App state changes.
  const saveWorkflowGraphDirectionRef = useRef(onSaveWorkflowGraphDirection);
  saveWorkflowGraphDirectionRef.current = onSaveWorkflowGraphDirection;
  const workflowGraphDirectionControl = useMemo(() => ({
    preference: preferences.personalization.workflowGraphDirection,
    setPreference: (next: WorkflowGraphDirectionPreference) => saveWorkflowGraphDirectionRef.current(next),
  }), [preferences.personalization.workflowGraphDirection]);

  const applySavedPreferences = useCallback((saved: PreferencesVm) => {
    setBootstrap((current) => current ? { ...current, preferences: saved } : current);
  }, []);

  const onSaveAvatar = useCallback(async (input: SaveDesktopAvatarInput) => {
    setError(null);
    try {
      const saved = await saveDesktopAvatar(input);
      applySavedPreferences(saved);
      return saved.avatars;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSelectRecentAvatar = useCallback(async (kind: AvatarKind, avatarId: string) => {
    setError(null);
    try {
      const saved = await selectRecentDesktopAvatar(kind, avatarId);
      applySavedPreferences(saved);
      return saved.avatars;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSaveAvatarShape = useCallback(async (kind: AvatarKind, shape: AvatarShape | null) => {
    setError(null);
    try {
      const saved = await saveDesktopAvatarShape(kind, shape);
      applySavedPreferences(saved);
      return saved.avatars;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onClearAvatar = useCallback(async (kind: AvatarKind) => {
    setError(null);
    try {
      const saved = await clearDesktopAvatar(kind);
      applySavedPreferences(saved);
      return saved.avatars;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onImportWallpaper = useCallback(async (colorScheme: ResolvedColorScheme): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await importDesktopWallpaper(colorScheme);
      if (!saved) return undefined;
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSelectRecentWallpaper = useCallback(async (colorScheme: ResolvedColorScheme, wallpaperId: string): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await selectRecentDesktopWallpaper(colorScheme, wallpaperId);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSaveWallpaperOpacity = useCallback(async (colorScheme: ResolvedColorScheme, opacityPercent: number): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await saveDesktopWallpaperOpacity(colorScheme, opacityPercent);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onRestoreThemeWallpaper = useCallback(async (colorScheme: ResolvedColorScheme): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await restoreThemeDesktopWallpaper(colorScheme);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onClearWallpaper = useCallback(async (colorScheme: ResolvedColorScheme): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await clearDesktopWallpaper(colorScheme);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onDeleteRecentWallpaper = useCallback(async (wallpaperId: string): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await deleteRecentDesktopWallpaper(wallpaperId);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSelectThemeWallpaper = useCallback(async (colorScheme: ResolvedColorScheme, assetId: string): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await selectThemeDesktopWallpaper(colorScheme, assetId);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSaveWallpaperFit = useCallback(async (colorScheme: ResolvedColorScheme, fit: WallpaperFitPreference): Promise<WallpaperPreferencesVm | undefined> => {
    setError(null);
    try {
      const saved = await saveDesktopWallpaperFit(colorScheme, fit);
      applySavedPreferences(saved);
      return saved.wallpapers;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    }
  }, [applySavedPreferences, t]);

  const onSaveUpdaterSettings = async (overrideUrl: string | null) => {
    setBusy(true);
    try {
      const saved = await saveUpdaterSettings(overrideUrl);
      setBootstrap((current) => current ? { ...current, updaterSettings: saved } : current);
      return saved;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    } finally {
      setBusy(false);
    }
  };

  const onCheckUpdate = async () => {
    setBusy(true);
    try {
      const status = await checkUpdateManual();
      applyUpdateStatus(status);
      return status;
    } catch (err) {
      setError(displayAppError(t, err));
      return undefined;
    } finally {
      setBusy(false);
    }
  };

  const onMarkSettingsUpdateSeen = useCallback(async () => {
    if (!availableUpdateVersion) return;
    if (updateBadges.settingsEntrySeenVersion === availableUpdateVersion) return;
    try {
      const badges = await markSettingsUpdateSeen(availableUpdateVersion);
      setBootstrap((current) => current ? { ...current, updateBadges: badges } : current);
    } catch (err) {
      setError(displayAppError(t, err));
    }
  }, [availableUpdateVersion, t, updateBadges.settingsEntrySeenVersion]);

  const onMarkSettingsAdvancedUpdateSeen = useCallback(async () => {
    if (!availableUpdateVersion) return;
    if (updateBadges.settingsAdvancedSeenVersion === availableUpdateVersion) return;
    try {
      const badges = await markSettingsAdvancedUpdateSeen(availableUpdateVersion);
      setBootstrap((current) => current ? { ...current, updateBadges: badges } : current);
    } catch (err) {
      setError(displayAppError(t, err));
    }
  }, [availableUpdateVersion, t, updateBadges.settingsAdvancedSeenVersion]);

  // Download, ready and failure states arrive through the update-status event; the command
  // result is not applied so a late response cannot overwrite a newer event.
  const onInstallUpdate = async () => {
    try {
      await startUpdateInstall();
    } catch (err) {
      setError(displayAppError(t, err));
    }
  };

  useEffect(() => {
    const openTrigger = (event: Event) => {
      scheduledTriggerOpenRef.current((event as CustomEvent<ScheduledTriggerPayloadVm>).detail);
    };
    window.addEventListener('gold-band:scheduled-trigger-open', openTrigger);
    return () => window.removeEventListener('gold-band:scheduled-trigger-open', openTrigger);
  }, []);

  useEffect(() => {
    if (isTauriRuntime()) {
      void import('@/components/workspace/browser/browser-target-relay').then(({ receiveBrowserTargets }) => receiveBrowserTargets())
        .catch((error) => setError(displayAppError(t, error)));
    }
    const openBrowser = () => onSelectConversation({ kind: 'browser' });
    window.addEventListener(OPEN_BROWSER_PAGE_EVENT, openBrowser);
    return () => window.removeEventListener(OPEN_BROWSER_PAGE_EVENT, openBrowser);
  }, [primaryModule, taskPage]);

  function onSelectConversation(page: ConversationPage, restoreWindow = false) {
    if (page.kind === 'browser' && !restoreWindow) {
      const browser = browserResource(t('workspace.browser.title'));
      if (workspaceWindowOwner(browser)) {
        const origin = conversationPageRef.current;
        void focusWorkspaceWindow(browser)
          .then((focused) => {
            if (!focused && conversationPageRef.current === origin) onSelectConversation(page, true);
          })
          .catch((error) => setError(displayAppError(t, error)));
        return;
      }
    }
    // Explicitly entering a conversation ends the current mark-unread episode.
    if (page.kind === 'conversation-run') {
      const key = conversationUnreadSuppressionKey(page.projectId, page.taskId);
      if (!page.taskUuid || conversationUnreadSuppressionsRef.current.get(key)?.taskUuid === page.taskUuid) {
        conversationUnreadSuppressionsRef.current.delete(key);
      }
      const group = conversationUnreadMarksInFlightRef.current.get(key);
      if (group) for (const mark of group.pending) {
        if (!page.taskUuid || mark.taskUuid === page.taskUuid) mark.explicitlyEntered = true;
      }
    }
    cancelConversationSidebarReveal(page.kind === 'conversation-run' ? page : undefined);
    setWorkspacePickerOpen(false);
    setUiMode('conversation');
    if (conversationRunRef.current) {
      const currentRun = conversationRunRef.current;
      const currentRunKey = conversationRunCacheKey(currentRun);
      const currentFollowState = conversationSessionFollowRef.current.runKey === currentRunKey
        ? conversationSessionFollowRef.current
        : null;
      conversationRunCache.store(currentRun, {
        followMode: currentFollowState?.mode ?? 'auto',
        selectedSessionKey: currentFollowState?.selectedSessionKey
          ?? currentRun.sessionTree.selectedSessionKey
          ?? null,
      });
    }
    if (page.kind === 'conversation-run') {
      const targetRunKey = conversationRunCacheKey(page);
      const cachedEntry = conversationRunCache.restoreEntry(page);
      const cached = cachedEntry?.run ?? null;
      const cachedLinkedLeaf = cached && page.roundId
        ? findConversationLeafForPage(cached.sessionTree, page)
        : null;
      const cachedMatchesLinkedTarget = !page.roundId || Boolean(cachedLinkedLeaf);
      if (cached && cachedEntry && cachedMatchesLinkedTarget) {
        const explicitSelectedSessionKey = cachedLinkedLeaf
          ? conversationSessionKeyFromParts(cachedLinkedLeaf)
          : null;
        const rememberedSelectedSessionKey = cachedEntry.viewState.selectedSessionKey
          && findConversationLeafByKey(cached.sessionTree, cachedEntry.viewState.selectedSessionKey)
          ? cachedEntry.viewState.selectedSessionKey
          : null;
        const selectedSessionKey = explicitSelectedSessionKey
          ?? rememberedSelectedSessionKey
          ?? cached.sessionTree.selectedSessionKey
          ?? null;
        const followMode: ConversationSessionFollowMode = explicitSelectedSessionKey
          ? 'manual'
          : cachedEntry.viewState.followMode;
        const cachedForPage = selectedSessionKey
          ? beginConversationSessionSelection(cached, selectedSessionKey)
          : cached;
        conversationRunRef.current = cachedForPage;
        conversationSelectedSessionKeyRef.current = selectedSessionKey;
        conversationSessionFollowRef.current = {
          runKey: targetRunKey,
          mode: followMode,
          selectedSessionKey,
          version: conversationSessionFollowRef.current.version + 1,
        };
        conversationRunCache.store(cachedForPage, { followMode, selectedSessionKey });
        setConversationRun(cachedForPage);
      } else {
        conversationSelectedSessionKeyRef.current = null;
        conversationSessionFollowRef.current = {
          runKey: targetRunKey,
          mode: page.roundId ? 'manual' : 'auto',
          selectedSessionKey: null,
          version: conversationSessionFollowRef.current.version + 1,
        };
      }
    }
    conversationPageRef.current = page;
    setConversationPage(page);
    if (page.kind === 'agents') {
      setManagementIntent(current => restoreWindow ? undefined : (current ?? 0) + 1);
      setPrimaryModule('agent-management');
    } else if (page.kind === 'contexts') {
      setPrimaryModule('knowledge-base');
    } else {
      setPrimaryModule('task-orchestration');
    }
    pushRoute(primaryModule, taskPage, page);
  }

  useWorkspaceWindowMain(conversationWorkspaceStore, (page, environment) => {
    if (environment.scope?.kind === 'draft') selectDraftConversationWorkspace(environment.scope.projectId);
    onSelectConversation(page, true);
  });
  scheduledTriggerOpenRef.current = (payload) => {
    const target = scheduledTriggerTarget(payload);
    if (target) onSelectConversation(target);
  };

  async function renameTask(projectId: string, taskId: string, taskUuid: string | null | undefined, title: string) {
    const updated = await updateTaskMetadata(projectId, taskId, taskUuid, title);
    observePresentedTask(updated);
    setConversationSidebar(current => {
      const next = applyConversationTaskTitle(current, updated);
      conversationSidebarRef.current = next;
      return next;
    });
    return updated;
  }

  function renameTaskFromConversation(projectId: string, taskId: string, taskUuid: string | null | undefined, title: string) {
    setError(null);
    void renameTask(projectId, taskId, taskUuid, title).catch(err => setError(displayAppError(t, err)));
  }

  async function deleteTask(projectId: string, taskId: string, taskUuid: string) {
    if (!await fileContentStore.flushAll(projectId)) throw new Error(t('common.windowCloseSaveFailedTitle'));
    cancelConversationSidebarReveal();
    const deletionTarget = { projectId, taskId, taskUuid };
    invalidateConversationSidebarLoad(`workspace:${projectId}`);
    invalidateConversationSidebarLoad(`runs:${projectId}:${taskUuid ?? taskId}`);
    invalidateConversationSidebarLoad('pinned');
    invalidateConversationSidebarLoad('recent');
    invalidateConversationSidebarLoad('bootstrap');
    if (conversationPageTargetsTask(conversationPageRef.current, deletionTarget)) {
      conversationNavigationRequestRef.current += 1;
    }
    setError(null);
    return deleteConversationTask(projectId, taskId, taskUuid)
      .then((sidebarBootstrap) => {
        // The local task number can already belong to a replacement when this reply arrives.
        const key = conversationUnreadSuppressionKey(projectId, taskId);
        if (conversationUnreadSuppressionsRef.current.get(key)?.taskUuid === taskUuid) {
          conversationUnreadSuppressionsRef.current.delete(key);
        }
        conversationWorkspaceStore.deleteConversation(projectId, taskId, taskUuid);
        if (taskUuid) {
          conversationRunCache.deleteTask({ projectId, taskId, taskUuid });
        }
        setConversationSidebar((current) => {
          const next = removeConversationSidebarTask(current, projectId, taskId, taskUuid);
          conversationSidebarRef.current = next;
          return next;
        });
        applyConversationSidebarBootstrap(sidebarBootstrap);
        if (conversationPageTargetsTask(conversationPageRef.current, deletionTarget)) {
          conversationNavigationRequestRef.current += 1;
          conversationRunRef.current = null;
          conversationSelectedSessionKeyRef.current = null;
          conversationSessionFollowRef.current = {
            runKey: null,
            mode: 'auto',
            selectedSessionKey: null,
            version: conversationSessionFollowRef.current.version + 1,
          };
          setConversationRun(null);
          const homePage: ConversationPage = { kind: 'conversation-home' };
          conversationPageRef.current = homePage;
          setConversationPage(homePage);
          pushRoute(primaryModule, taskPage, homePage);
        }
      })
      .catch((err) => {
        const currentPage = conversationPageRef.current;
        if (conversationPageTargetsTask(currentPage, deletionTarget)) {
          setConversationPage({ ...currentPage });
        }
        throw new Error(displayAppError(t, err));
      });
  }

  const content = uiMode === 'conversation'
    ? renderConversationContent()
    : shouldRenderWorkspacePicker(uiMode, workspacePickerOpen)
    ? (
      <WorkspaceSelectPage
        bootstrap={bootstrap}
        appInfo={appInfo}
        busy={busy}
        onChooseWorkspace={onChooseWorkspace}
        onSelectRecentWorkspace={onSelectRecentWorkspace}
        onRemoveRecentWorkspace={onRemoveRecentWorkspace}
      />
    )
    : primaryModule === 'settings'
      ? (
        <SettingsPage
          preferences={preferences}
          appInfo={appInfo}
          updaterSettings={updaterSettings}
          metricsSettings={metricsSettings}
          updateStatus={updateStatus}
          showAdvancedUpdateDot={showSettingsAdvancedUpdateDot}
          showUpdatesSectionDot={showUpdatesSectionDot}
          clientVersion={bootstrap?.clientVersion ?? ''}
          busy={busy}
          onSave={onSavePreferences}
          onSaveAvatar={onSaveAvatar}
          onSelectRecentAvatar={onSelectRecentAvatar}
          onSaveAvatarShape={onSaveAvatarShape}
          onClearAvatar={onClearAvatar}
          onImportWallpaper={onImportWallpaper}
          onSelectRecentWallpaper={onSelectRecentWallpaper}
          onSaveWallpaperOpacity={onSaveWallpaperOpacity}
          onRestoreThemeWallpaper={onRestoreThemeWallpaper}
          onClearWallpaper={onClearWallpaper}
          onDeleteRecentWallpaper={onDeleteRecentWallpaper}
          onSelectThemeWallpaper={onSelectThemeWallpaper}
          onSaveWallpaperFit={onSaveWallpaperFit}
          onSaveUpdaterSettings={onSaveUpdaterSettings}
          onCheckUpdate={onCheckUpdate}
          onInstallUpdate={onInstallUpdate}
          onViewSettings={onMarkSettingsUpdateSeen}
          onViewAdvanced={onMarkSettingsAdvancedUpdateSeen}
        />
      )
      : primaryModule === 'agent-management'
        ? <AgentManagementPage vm={agentRegistry} managementIntent={managementIntent} loading={loading !== null} onRefresh={() => void refresh('manual')} onRegistryChange={setAgentRegistry} />
        : primaryModule === 'knowledge-base'
          ? <ContextManagementPage agentRegistry={agentRegistry} onAgentRegistryChange={setAgentRegistry} />
          : renderTaskContent();

  // Stable identities keep the memoized sidebar out of App re-renders driven by session events.
  const shellCommands = useStableCallbacks<ShellCommands>({
    onSelect: (module) => {
      const nextTaskPage = module === 'task-orchestration' ? taskListPage : taskPage;
      if (module === 'agent-management') setManagementIntent(current => (current ?? 0) + 1);
      setWorkspacePickerOpen(false);
      setPrimaryModule(module);
      setTaskPage(nextTaskPage);
      pushRoute(module, nextTaskPage);
    },
    onSelectConversation: onSelectConversation,
    onToggleSidebar: () => setSidebarCollapsed((value) => !value),
    onOpenPersonalAnalytics: () => {
      const page: ConversationPage = { kind: 'personal-analytics' };
      setWorkspacePickerOpen(false);
      setUiMode('conversation');
      setPrimaryModule('task-orchestration');
      setConversationPage(page);
      pushRoute('task-orchestration', taskListPage, page);
    },
    onOpenReleaseNotes: () => setReleaseNotesOpen(true),
    onChooseWorkspace: () => setWorkspacePickerOpen(true),
    onConversationNew: () => {
      const targetPid = resolveConversationHomeWorkspaceId(
        conversationPage,
        draftConversationWorkspaceId,
        effectiveWorkspaceId,
      );
      if (targetPid) selectDraftConversationWorkspace(targetPid);
      onSelectConversation({ kind: 'conversation-home' });
    },
    onConversationSearch: () => setConversationSearchOpen(true),
    onConversationRetrySidebar: () => { void loadConversationSidebarBootstrap().catch(() => {}); },
    onConversationRequestWorkspaceTasks: loadConversationWorkspaceTasks,
    onConversationRequestPinnedTasks: (cursor) => {
      void loadConversationPinnedTasks(cursor).catch(() => undefined);
    },
    onConversationRequestRecentTasks: (cursor) => {
      return loadConversationRecentTasks(cursor);
    },
    onConversationResetWorkspaceTaskPage: (projectId) => {
      // Invalidate any in-flight page load first: a stale append landing after
      // the reset would repopulate the cleared list (the generation check
      // skips it), and a fresh page-1 request must not dedupe onto the stale
      // flight.
      conversationSidebarFlights.invalidate(`workspace:${projectId}`);
      setConversationSidebar((current) => {
        const next = resetConversationWorkspaceTaskPage(current, projectId);
        conversationSidebarRef.current = next;
        return next;
      });
    },
    onConversationResetRecentTaskPage: () => {
      conversationSidebarFlights.invalidate('recent');
      setConversationSidebar((current) => {
        const next = resetConversationRecentTaskPage(current);
        conversationSidebarRef.current = next;
        return next;
      });
    },
    onConversationRequestTaskRuns: (task, cursor) => {
      void loadConversationRunHistory(task, cursor).catch(() => {});
    },
    onConversationPauseRun: onConversationPauseRun,
    onConversationRenameTask: renameTaskFromConversation,
    onConversationDeleteTask: deleteTask,
    onConversationSetResident: handleConversationSetResident,
    onConversationMarkUnread: handleConversationMarkUnread,
    onConversationPinTask: (projectId, taskId) => {
      invalidateConversationSidebarLoad('pinned');
      invalidateConversationSidebarLoad('bootstrap');
      pinConversation(projectId, taskId).then((sidebarBootstrap) => {
        applyConversationSidebarBootstrap(sidebarBootstrap);
        void loadConversationPinnedTasks().catch(() => {});
      }).catch(() => {});
    },
    onConversationUnpinTask: (projectId, taskId) => {
      invalidateConversationSidebarLoad('pinned');
      invalidateConversationSidebarLoad('bootstrap');
      unpinConversation(projectId, taskId).then((sidebarBootstrap) => {
        applyConversationSidebarBootstrap(sidebarBootstrap);
        if (sidebarBootstrap.pinRefs.length > 0) void loadConversationPinnedTasks().catch(() => {});
      }).catch(() => {});
    },
    onConversationNewInWorkspace: (projectId) => {
      selectDraftConversationWorkspace(projectId);
      onSelectConversation({ kind: 'conversation-home' });
    },
    onConversationAddWorkspace: () => {
      invalidateConversationSidebarLoad('bootstrap');
      invalidateConversationSidebarLoad('recent');
      addConversationWorkspace().then((sidebarBootstrap) => {
        applyConversationSidebarBootstrap(sidebarBootstrap);
        const projectId = sidebarBootstrap.lastActiveWorkspaceId ?? sidebarBootstrap.workspaces[0]?.projectId;
        if (projectId) void loadConversationWorkspaceTasks(projectId).catch(() => {});
        void loadConversationRecentTasks().catch(() => {});
      }).catch(() => {});
    },
    onConversationRemoveWorkspace: (projectId) => {
      cancelConversationSidebarReveal();
      invalidateConversationSidebarLoad(`workspace:${projectId}`);
      invalidateConversationSidebarLoad('pinned');
      invalidateConversationSidebarLoad('recent');
      invalidateConversationSidebarLoad('bootstrap');
      setError(null);
      return removeConversationWorkspace(projectId)
        .then((sidebarBootstrap) => {
          conversationWorkspaceStore.deleteProject(projectId);
          const transition = resolveConversationWorkspaceRemovalTransition({
            removedProjectId: projectId,
            lastActiveWorkspaceId: sidebarBootstrap.lastActiveWorkspaceId,
            activeWorkspaceId: activeWorkspaceIdRef.current,
            draftWorkspaceId: draftConversationWorkspaceId,
            page: conversationPage,
          });
          activeWorkspaceIdRef.current = transition.activeWorkspaceId;
          setActiveWorkspaceId(transition.activeWorkspaceId);
          selectDraftConversationWorkspace(transition.draftWorkspaceId, projectId);
          if (transition.navigateHome) {
            conversationRunRef.current = null;
            setConversationRun(null);
            setConversationPage({ kind: 'conversation-home' });
          }
          applyConversationSidebarBootstrap(sidebarBootstrap, transition.activeWorkspaceId);
          if (transition.activeWorkspaceId) {
            void loadConversationWorkspaceTasks(transition.activeWorkspaceId).catch(() => {});
          }
          void loadConversationRecentTasks().catch(() => {});
        })
        .catch((err) => {
          setError(displayAppError(t, err));
          throw err;
        });
    },
  });

  return (
    <WorkflowGraphDirectionProvider value={workflowGraphDirectionControl}>
    <FeatureAvailabilityProvider remoteConnectionsEnabled={appInfo.remoteConnectionsEnabled}>
    <AvatarPreferencesProvider preferences={preferences.avatars}>
    <GitBranchPickerSnapshotProvider>
    <ConversationComposerDraftBoundary ref={composerDraftRef}>
    <Shell
      uiMode={uiMode}
      active={primaryModule}
      conversationPage={presentedConversationPage}
      conversationSidebar={conversationSidebar}
      showRemoteTaskManagement={appInfo.channel !== 'default'}
      activeWorkspaceId={conversationWorkspaceContextId}
      defaultExpandedWorkspaceId={defaultExpandedWorkspaceId}
      workspaceRevealRequest={workspaceRevealRequest}
      onConversationRetryReveal={retryConversationSidebarReveal}
      onConversationRevealHandled={handleConversationSidebarReveal}
      conversationTaskUuid={
        presentedConversationPage.kind === 'conversation-run'
        && conversationPageMatchesRun(presentedConversationPage, conversationRun)
          ? conversationRun?.taskUuid
          : null
      }
      workLocation={presentedSessionWorkLocation(
        presentedConversationPage,
        conversationRun,
      )}
      conversationWorkspaceStore={conversationWorkspaceStore}
      appName={appInfo.appName}
      feedbackEnabled={appInfo.feedbackEnabled}
      feedbackCurrentSession={appInfo.feedbackEnabled && presentedConversationPage.kind === 'conversation-run'
        && conversationPageMatchesRun(presentedConversationPage, conversationRun)
        ? {
            projectId: presentedConversationPage.projectId,
            taskId: presentedConversationPage.taskId,
            taskUuid: conversationRun?.taskUuid,
            title: presentedTaskHeader?.title ?? presentedConversationPage.taskId,
            workspaceName: conversationSidebar.workspaces.find(workspace => workspace.projectId === conversationRun?.projectId)?.name ?? '',
          }
        : null}
      platform={bootstrap?.platform}
      windowFrameStyle={bootstrap?.windowChrome.frameStyle}
      appConfig={appConfig}
      browserPreferences={preferences.browser}
      repoRoot={bootstrap?.repoRoot}
      needsWorkspace={bootstrap?.needsWorkspace}
      showSettingsUpdateDot={showSettingsUpdateDot}
      sidebarCollapsed={sidebarCollapsed}
      onSelect={shellCommands.onSelect}
      onSelectConversation={shellCommands.onSelectConversation}
      onToggleSidebar={shellCommands.onToggleSidebar}
      onOpenPersonalAnalytics={shellCommands.onOpenPersonalAnalytics}
      onOpenReleaseNotes={shellCommands.onOpenReleaseNotes}
      titleBarUpdateAction={<TitleBarUpdateButton status={updateStatus} onOpen={() => setUpdateDialogOpen(true)} />}
      onChooseWorkspace={shellCommands.onChooseWorkspace}
      onConversationNew={shellCommands.onConversationNew}
      onConversationSearch={shellCommands.onConversationSearch}
      onConversationRetrySidebar={shellCommands.onConversationRetrySidebar}
      onConversationRequestWorkspaceTasks={shellCommands.onConversationRequestWorkspaceTasks}
      onConversationRequestPinnedTasks={shellCommands.onConversationRequestPinnedTasks}
      onConversationRequestRecentTasks={shellCommands.onConversationRequestRecentTasks}
      onConversationResetWorkspaceTaskPage={shellCommands.onConversationResetWorkspaceTaskPage}
      onConversationResetRecentTaskPage={shellCommands.onConversationResetRecentTaskPage}
      onConversationRequestTaskRuns={shellCommands.onConversationRequestTaskRuns}
      onConversationPauseRun={shellCommands.onConversationPauseRun}
      onConversationRenameTask={shellCommands.onConversationRenameTask}
      onConversationDeleteTask={shellCommands.onConversationDeleteTask}
      onConversationSetResident={shellCommands.onConversationSetResident}
      onConversationMarkUnread={shellCommands.onConversationMarkUnread}
      onConversationPinTask={shellCommands.onConversationPinTask}
      onConversationUnpinTask={shellCommands.onConversationUnpinTask}
      onConversationNewInWorkspace={shellCommands.onConversationNewInWorkspace}
      onConversationAddWorkspace={shellCommands.onConversationAddWorkspace}
      onConversationRemoveWorkspace={shellCommands.onConversationRemoveWorkspace}
    >
      <AlertDialog open={Boolean(error)} onOpenChange={(open) => { if (!open) setError(null); }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{typeof error === 'string' || !error ? t('common.operationFailed') : error.title}</AlertDialogTitle>
            <AlertDialogDescription className="whitespace-pre-wrap break-words">
              {typeof error === 'string' ? error : error?.message}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogAction onClick={() => setError(null)}>{t('common.close')}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {content}
      <ReleaseNotesDialog
        open={releaseNotesOpen}
        appName={appInfo.appName}
        releaseNotesUrl={appInfo.releaseNotesUrl}
        onOpenChange={setReleaseNotesOpen}
      />
      <UpdateDialog
        open={updateDialogOpen}
        status={updateStatus}
        onOpenChange={setUpdateDialogOpen}
        onInstall={() => void onInstallUpdate()}
      />
      <ConversationSearchDialog
        open={conversationSearchOpen}
        onOpenChange={setConversationSearchOpen}
        onSelectResult={(result) => {
          const page = conversationPageForSearchResult(result);
          if (page) onSelectConversation(page);
          else if (uiMode !== 'conversation') onSelectConversation({ kind: 'conversation-home' });
          void revealConversationSidebarTask({ projectId: result.projectId, taskId: result.taskId, taskUuid: result.taskUuid }, !page);
        }}
      />
    </Shell>
    </ConversationComposerDraftBoundary>
    </GitBranchPickerSnapshotProvider>
    </AvatarPreferencesProvider>
    </FeatureAvailabilityProvider>
    </WorkflowGraphDirectionProvider>
  );

  /** Preview is read-only. Only the explicit send below can claim this task. */
  function executeRemoteTask({ preview, group, task }: RemoteTaskExecuteTarget) {
    const draft = composerDraftRef.current;
    if (!draft || conversationPageRef.current.kind !== 'remote-tasks' || preview.execution !== 'ready') return;
    if (busy || remoteSubmitPending.current) {
      setError(t('acp.processing'));
      return;
    }
    const binding = {
      locator: remoteTaskLocator(preview),
      sourceContent: preview.content,
      title: remoteTaskDraftTitle(round => t('remote.queue.round', { round }), group, task),
    };
    if (!sameRemoteDraft(draft.submission, binding)) conversationWorkspaceStore.closeDraftInputTabs();
    draft.prefillRemoteTask(remoteTaskDraftText(t('remote.queue.supplementLabel'), preview), binding, {
      projectId: defaultProjectId, connection: homeConnection,
    });
    setHomeConnection(null);
    onSelectConversation({ kind: 'conversation-home' });
  }

  function finishHomeDraft(draft: ConversationComposerDraftBoundaryHandle) {
    const scope = draft.parkedScope;
    resetConversationComposerDraft(draft);
    if (scope && conversationSidebarRef.current.workspaces.some(workspace => workspace.projectId === scope.projectId)) {
      selectDraftConversationWorkspace(scope.projectId);
      setHomeConnection(scope.connection);
    } else {
      setHomeConnection(null);
    }
  }

  async function submitConversationInput(
    input: ConversationCreateInput,
    sentAttachments?: readonly { id: string; name: string }[],
    remoteTask?: ConversationComposerRemoteTaskBinding,
  ) {
    const origin = conversationPageRef.current;
    const draft = composerDraftRef.current;
    if (busy || remoteSubmitPending.current) return t('acp.processing');
    if (!draft || (!remoteTask && draft.submission.kind !== 'send')) return t('acp.promptQueue.editDraftOccupied');
    const ownsDraft = () => composerDraftRef.current?.submission === draft.submission;
    if (remoteTask) {
      if (draft.submission.kind !== 'remote-task' || draft.submission.binding !== remoteTask || origin.kind !== 'conversation-home') return;
      if (input.runMode === 'auto') return t('conversation.composer.remoteTaskRunMode');
      if (homeConnection || input.connectionId || input.forgeSourceTaskId || input.forgeSourceTemplateId || input.forgeSourceItems?.length) {
        return t('acp.promptQueue.editDraftOccupied');
      }
      remoteSubmitPending.current = true;
    }
    const nextMode: ConversationRunModeVm = input.runMode === 'direct'
      ? { mode: 'direct' }
      : input.runMode === 'auto'
        ? { mode: 'auto', autoConfig: input.autoConfig ?? conversationRunMode.autoConfig }
        : {
          mode: 'workflow',
          workflowTemplateId: input.workflowTemplateId ?? conversationRunMode.workflowTemplateId,
          optionalEntryPreferences: conversationRunMode.optionalEntryPreferences,
        };
    setBusy(true);
    const forge = input.forgeSourceTaskId || input.forgeSourceTemplateId || input.forgeSourceItems?.length;
    if (!forge && !remoteTask) void updateConversationRunMode(nextMode, input.projectId);
    try {
      const validation = await validateConversationCreate(input);
      if (!ownsDraft() || (remoteTask && conversationPageRef.current !== origin)) return;
      if (!validation.valid) {
        setWorkflowRepairTarget(workflowRepairTargetFromMissingItems(validation.missingItems, input.projectId));
        return validation.missingItems.map((m) => m.code.startsWith('workflow-dependency.')
          ? displayAppError(t, m)
          : t(`conversation.validation.${m.code}`, { defaultValue: m.label || m.code })).join('\n');
      }
      setWorkflowRepairTarget(null);
      let locator: ConversationRunLocatorVm;
      if (remoteTask) {
        // Keep the original preview separate from the editable prompt. Local choices, including
        // model, permissions, attachments and worktree, use the same input as an ordinary send.
        locator = await startRemoteQueuedTask({ locator: remoteTask.locator, sourceContent: remoteTask.sourceContent, input });
        if (!ownsDraft()) return;
        // A late receipt consumes its own draft but never takes over a different page.
        finishHomeDraft(draft);
        if (conversationPageRef.current !== origin) return;
      } else {
        const { task, run } = await createConversationRun(!forge && homeConnection
          ? { ...input, connectionId: homeConnection.id }
          : input);
        applyConversationTask(task);
        if (!ownsDraft()) return;
        updateConversationSessionFollow('auto', run.sessionTree.selectedSessionKey ?? null, run);
        applyConversationRunSnapshot(run, 'create');
        locator = run;
      }
      const { projectId, taskId, taskUuid, runId } = locator;
      const conversationScope = createConversationWorkspaceScope({ projectId, taskId, taskUuid, runId });
      conversationWorkspaceStore.promoteDraft(
        createDraftConversationWorkspaceScope(input.projectId),
        conversationScope,
      );
      for (const attachment of sentAttachments ?? []) {
        conversationWorkspaceStore.aliasDraftAttachmentPreview(
          conversationScope.key,
          attachment.id,
          sentAttachmentPreviewAliasKey({
            assetKind: 'input-attachment',
            locator: {
              projectId, taskId, taskUuid, runId,
              roundId: '',
              nodeId: '',
              attemptId: '',
              branchId: '',
            },
            name: attachment.name,
          }),
        );
      }
      rememberConversationWorkspace(projectId);
      const page = { kind: 'conversation-run', projectId, taskId, taskUuid, runId } as const;
      if (remoteTask) {
        onSelectConversation(page);
      } else {
        finishHomeDraft(draft);
        setConversationPage(page);
        pushRoute('task-orchestration', taskListPage, page);
      }
      return null;
    } catch (err) {
      if (!ownsDraft() || (remoteTask && conversationPageRef.current !== origin)) return;
      const gitRequirementDetailsValue = gitRequirementDetails(err);
      if (gitRequirementDetailsValue) {
        setGitRequirement({
          ...gitRequirementDetailsValue,
          runKind: input.workLocation === 'worktree'
            ? 'worktree'
            : input.runMode === 'auto' ? 'auto' : 'workflow',
          projectId: input.projectId,
        });
        return displayAppError(t, err);
      }
      return displayAppError(t, err);
    } finally {
      if (remoteTask) remoteSubmitPending.current = false;
      setBusy(false);
    }
  }

  function renderConversationContent() {
    const conversationPage = presentedConversationPage;
    if (conversationPage.kind === 'browser') {
      return <Suspense fallback={null}><BrowserPage searchEngine={preferences.browser.searchEngine} /></Suspense>;
    }
    if (conversationPage.kind === 'personal-analytics') {
      return (
        <PersonalAnalyticsPage
          agentRegistry={agentRegistry}
          onOpenAgentManagement={() => onSelectConversation({ kind: 'agents' })}
          onOpenTask={(task) => {
            onSelectConversation({
              kind: 'conversation-run',
              projectId: task.projectId,
              taskId: task.taskId,
              runId: task.latestRunId,
            });
          }}
        />
      );
    }
    if (conversationPage.kind === 'forge-history') {
      return <ForgeHistoryPage
        workspaces={conversationSidebar.workspaces}
        onOpen={row => {
          if (row.taskUuid && row.latestRun) onSelectConversation({ kind: 'conversation-run', projectId: row.projectId, taskId: row.taskId, taskUuid: row.taskUuid, runId: row.latestRun.runId });
        }}
        onRename={(row, title) => renameTask(row.projectId, row.taskId, row.taskUuid, title)}
        onDelete={row => row.taskUuid ? deleteTask(row.projectId, row.taskId, row.taskUuid) : Promise.reject({ code: 'conversation.task-not-found', params: { taskId: row.taskId } })}
      />;
    }
    if (conversationPage.kind === 'agents') {
      return <AgentManagementPage vm={agentRegistry} managementIntent={managementIntent} loading={loading !== null} onRefresh={() => void refresh('manual')} onRegistryChange={setAgentRegistry} />;
    }
    if (conversationPage.kind === 'contexts') {
      return <ContextManagementPage tab={conversationPage.tab ?? 'profiles'} onTabChange={tab => onSelectConversation({ kind: 'contexts', tab })}
        agentRegistry={agentRegistry} onAgentRegistryChange={setAgentRegistry} onForgeItems={handleForgeItems} />;
    }
    if (conversationPage.kind === 'settings') {
      return (
        <TooltipProvider>
          <SettingsPage
            preferences={preferences}
            appInfo={appInfo}
            updaterSettings={updaterSettings}
            metricsSettings={metricsSettings}
            updateStatus={updateStatus}
            showAdvancedUpdateDot={showSettingsAdvancedUpdateDot}
            showUpdatesSectionDot={showUpdatesSectionDot}
            clientVersion={bootstrap?.clientVersion ?? ''}
            busy={busy}
            onSave={onSavePreferences}
            onSaveAvatar={onSaveAvatar}
            onSelectRecentAvatar={onSelectRecentAvatar}
            onSaveAvatarShape={onSaveAvatarShape}
            onClearAvatar={onClearAvatar}
            onImportWallpaper={onImportWallpaper}
            onSelectRecentWallpaper={onSelectRecentWallpaper}
            onSaveWallpaperOpacity={onSaveWallpaperOpacity}
            onRestoreThemeWallpaper={onRestoreThemeWallpaper}
            onClearWallpaper={onClearWallpaper}
            onDeleteRecentWallpaper={onDeleteRecentWallpaper}
            onSelectThemeWallpaper={onSelectThemeWallpaper}
            onSaveWallpaperFit={onSaveWallpaperFit}
            onSaveUpdaterSettings={onSaveUpdaterSettings}
            onCheckUpdate={onCheckUpdate}
            onInstallUpdate={onInstallUpdate}
            onViewSettings={onMarkSettingsUpdateSeen}
            onViewAdvanced={onMarkSettingsAdvancedUpdateSeen}
          />
        </TooltipProvider>
      );
    }
    if (conversationPage.kind === 'conversation-home' || conversationPage.kind === 'scheduled-task-create') {
      return (
        <>
        <ConversationHomePage
          projectId={defaultProjectId}
          workspaceName={defaultWorkspaceName}
          workspaces={conversationSidebar.workspaces}
          runMode={conversationRunMode}
          runModeRead={draftWorkspace && !conversationRunModesByWorkspace[defaultProjectId]
            ? (conversationRunModeReadErrors.has(defaultProjectId) ? 'error' : 'loading') : undefined}
          onRetryRunMode={() => { void loadConversationRunMode(defaultProjectId); }}
          agentRegistry={agentRegistry}
          workflowTemplates={conversationWorkflowTemplates}
          profiles={profiles}
          busy={busy}
          inlineContentMaxBytes={appConfig.conversationInlineContentMaxBytes}
          initialScheduledMode={conversationPage.kind === 'scheduled-task-create'}
          scheduledTaskCreated={scheduledTaskCreatedNotice.visible}
          workLocation={conversationWorkLocation}
          onRunModeChange={updateConversationRunMode}
          onLoadProfiles={loadProfiles}
          onSubmit={submitConversationInput}
          onCreateScheduledTask={async (input) => {
            const draft = composerDraftRef.current;
            setBusy(true);
            try {
              await createScheduledTask(input);
              if (draft?.parkedScope && composerDraftRef.current?.submission === draft.submission) finishHomeDraft(draft);
            } finally {
              setBusy(false);
            }
          }}
          onScheduledTaskCreated={scheduledTaskCreatedNotice.show}
          onOpenAgentManagement={() => onSelectConversation({ kind: 'agents' })}
          onOpenScheduledTasks={() => {
            scheduledTaskCreatedNotice.dismiss();
            onSelectConversation({ kind: 'scheduled-tasks' });
          }}
          onOpenComposerManagement={onSelectConversation}
          onOpenRunModeSettings={(initialTab) => setConversationPage({ kind: 'run-mode-management', initialTab })}
          onWorkflowRepairTargetChange={setWorkflowRepairTarget}
          onScheduledModeExit={conversationPage.kind === 'scheduled-task-create'
            ? () => onSelectConversation({ kind: 'conversation-home' })
            : undefined}
          onWorkspaceChange={(projectId) => {
            selectDraftConversationWorkspace(projectId);
            void loadConversationRunMode(projectId);
          }}
          onWorkLocationChange={selectConversationWorkLocation}
          connectionAttach={appInfo.remoteConnectionsEnabled ? {
            kind: 'draft', selected: homeConnection, onSelect: setHomeConnection,
          } : undefined}
        />
        {shellTerminalOtp ? (
          <TerminalOtpDialog
            key={shellTerminalOtp.sessionId}
            otp={shellTerminalOtp}
            onSubmit={async (sessionId, answers) => {
              await provideTerminalAuth(sessionId, answers);
              resolveTerminalOtpRequest(sessionId, shellTerminalOtp);
            }}
            onClose={() => dismissTerminalOtpRequest(shellTerminalOtp.sessionId)}
          />
        ) : null}
        {gitRequirement ? (
          <GitRequirementDialog
            key={`${gitRequirement.projectId ?? 'default'}:${gitRequirement.runKind}:${gitRequirement.status}`}
            open
            projectId={gitRequirement.projectId}
            runKind={gitRequirement.runKind}
            initialStatus={gitRequirement.status}
            initialInstalledVersion={gitRequirement.installedVersion}
            initialMinimumVersion={gitRequirement.minimumVersion}
            onReady={async () => {
              const requirement = gitRequirement;
              setGitRequirement(null);
              if (requirement.runKind === 'worktree' && requirement.projectId) {
                try {
                  await persistConversationWorkLocation('worktree', requirement.projectId);
                } catch (err) {
                  setError(displayAppError(t, err));
                }
              }
            }}
            onUseOtherWorkflow={() => {
              const requirement = gitRequirement;
              setGitRequirement(null);
              if (requirement.runKind === 'worktree' && requirement.projectId) {
                void persistConversationWorkLocation('main', requirement.projectId)
                  .catch((err) => setError(displayAppError(t, err)));
              } else {
                setConversationPage({ kind: 'run-mode-management' });
              }
            }}
            onOpenChange={(open) => { if (!open) setGitRequirement(null); }}
          />
        ) : null}
        </>
      );
    }
    if (conversationPage.kind === 'scheduled-tasks') {
      return <ScheduledTaskManagementPage projectId={defaultProjectId} onCreate={() => onSelectConversation({ kind: 'scheduled-task-create' })} onOpenDetail={(task) => onSelectConversation({ kind: 'scheduled-task-detail', projectId: task.projectId, scheduledTaskId: task.id })} />;
    }
    if (conversationPage.kind === 'scheduled-task-detail') {
      return <ScheduledTaskDetailPage projectId={conversationPage.projectId} scheduledTaskId={conversationPage.scheduledTaskId} taskId={conversationPage.taskId} runId={conversationPage.runId} occurrenceId={conversationPage.occurrenceId} onBack={() => onSelectConversation({ kind: 'scheduled-tasks' })} onOpenOccurrence={onSelectConversation} />;
    }
    if (conversationPage.kind === 'connections-terminal') {
      return <ConnectionsTerminalPage workspaceRoot={bootstrap?.repoRoot ?? null} />;
    }
    if (conversationPage.kind === 'run-mode-management') {
      if (conversationPage.projectId && conversationPage.taskId && conversationPage.runId) return (
        <RunModeManagementPage initialTab="auto" agentRegistry={agentRegistry} workflowTemplates={conversationWorkflowTemplates}
          onWorkflowTemplatesChange={setConversationWorkflowTemplates}
          runContext={{ projectId: conversationPage.projectId, taskId: conversationPage.taskId, taskUuid: conversationPage.taskUuid || conversationPage.taskId, runId: conversationPage.runId }} />
      );
      return (
        <ProjectRunModeManagement homeProjectId={defaultProjectId} workspaces={conversationSidebar.workspaces}
          initialTab={conversationPage.initialTab} load={loadConversationRunMode}
          save={(patch, id) => updateConversationRunMode(patch, id, true)} agentRegistry={agentRegistry}
          workflowTemplates={conversationWorkflowTemplates} repairTarget={workflowRepairTarget} openTemplateId={conversationPage.templateId}
          onWorkflowTemplatesChange={setConversationWorkflowTemplates} forge={handleForgeTemplate} />
      );
    }
    if (conversationPage.kind === 'remote-tasks') {
      return (
        <RemoteTaskManagementPage
          onSelectRun={(projectId, taskId, runId, taskUuid) => {
            onSelectConversation({ kind: 'conversation-run', projectId, taskId, runId, taskUuid });
          }}
          onExecuteTask={executeRemoteTask}
        />
      );
    }
    if (conversationPage.kind === 'conversation-run') {
      if (isConversationRunNavigationLoading(conversationPage, conversationRun) || !conversationRun) {
        if (runLoadFailure?.page === conversationPage) return (
          <div role="alert" className="m-auto flex flex-col items-center gap-3 p-4 text-sm">
            <span>{runLoadFailure.message}</span>
            <Button variant="outline" size="sm" onClick={() => setConversationPage({ ...conversationPage })}>{t('common.retry')}</Button>
          </div>
        );
        return (
          <BrandLoadingState label={t('conversation.runtime.loadingSession')} />
        );
      }
      const sidebarTask = presentedTaskHeader;
      const taskTitle = sidebarTask?.title ?? conversationPage.taskId;
      const runWorkspaceName = conversationSidebar.workspaces.find(
        (workspace) => workspace.projectId === conversationRun.projectId,
      )?.name ?? null;
      return (
        <ConversationRunPage
          run={conversationRun}
          onOpenRemoteTasks={() => onSelectConversation({ kind: 'remote-tasks' })}
          onAtBottomChange={handleConversationAtBottomChange}
          taskTitle={taskTitle}
          resident={sidebarTask?.runMode === 'direct' ? {
            pinned: sidebarTask.resident === true,
            onChange: (resident) => handleConversationSetResident(sidebarTask.projectId, sidebarTask.taskId, resident),
          } : undefined}
          workspaceName={runWorkspaceName}
          appConfig={appConfig}
          agentRegistry={agentRegistry}
          followMode={conversationSessionFollowRef.current.mode}
          initialSessionTreeExpansion={conversationRunCache.peekViewState(conversationRun)?.sessionTreeExpansion ?? {}}
          onSessionTreeExpansionChange={(sessionTreeExpansion) => {
            conversationRunCache.updateViewState(conversationRun, { sessionTreeExpansion });
          }}
          onRerun={() => {
            if (!conversationRun || conversationRun.remoteManaged) return;
            rerunConversationTask(conversationRun.projectId, conversationRun.taskId)
              .then((run) => {
                rememberConversationWorkspace(run.projectId);
                updateConversationSessionFollow('auto', run.sessionTree.selectedSessionKey ?? null, run);
                applyConversationRunSnapshot(run, 'rerun');
                setConversationPage({
                  kind: 'conversation-run',
                  projectId: run.projectId,
                  taskId: run.taskId,
                  taskUuid: run.taskUuid,
                  runId: run.runId,
                });
                const sidebarTask = findConversationTask(
                  conversationSidebarRef.current,
                  run.projectId,
                  run.taskId,
                );
                if (sidebarTask) void loadConversationRunHistory(sidebarTask).catch(() => {});
                pushRoute('task-orchestration', taskListPage, {
                  kind: 'conversation-run',
                  projectId: run.projectId,
                  taskId: run.taskId,
                  taskUuid: run.taskUuid,
                  runId: run.runId,
                });
              })
              .catch((err) => setError(displayAppError(t, err)));
          }}
          onEditWorkflow={() => {}}
          onForgeWorkflow={async (sourceSession) => {
            const sourceRun = conversationRun;
            const navigation = conversationNavigationRequestRef.current;
            if (!sourceRun || !composerDraftRef.current || forgeSourcePendingNavigation.current === navigation) return;
            if (composerDraftRef.current.occupied) {
              setError(t('acp.promptQueue.editDraftOccupied'));
              return;
            }
            const sourcePath = window.location.pathname;
            const stillAtSource = () => window.location.pathname === sourcePath && shouldCommitConversationNavigation(
              navigation, conversationNavigationRequestRef.current, conversationPageRef.current, sourceRun,
            );
            forgeSourcePendingNavigation.current = navigation;
            try {
              const digest = await forgeSourceDigest(sourceRun.projectId, sourceRun.taskId, sourceSession);
              if (!stillAtSource() || !composerDraftRef.current) return;
              if (composerDraftRef.current.occupied) {
                setError(t('acp.promptQueue.editDraftOccupied'));
                return;
              }
              selectDraftConversationWorkspace(sourceRun.projectId);
              composerDraftRef.current.prefillForge(
                `${t('forge.prefill.intro')}\n\n${digest.markdown || digest.title}`,
                {
                  sourceTaskId: sourceRun.taskId,
                  // 随绑定传递同一分支和所选回复，使预填摘要与隐藏材料同源。
                  sourceSession,
                  sourceProjectId: sourceRun.projectId,
                  title: digest.title || taskTitle,
                },
              );
              onSelectConversation({ kind: 'conversation-home' });
            } catch (err) {
              if (stillAtSource()) setError(displayAppError(t, err));
            } finally {
              if (forgeSourcePendingNavigation.current === navigation) forgeSourcePendingNavigation.current = null;
            }
          }}
          onViewForgeWorkflow={(templateId) => onSelectConversation({ kind: 'run-mode-management', templateId })}
          onOpenComposerManagement={onSelectConversation}
          onForgeTrialSessionStarted={(locator) => {
            rememberConversationWorkspace(locator.projectId);
            onSelectConversation({ kind: 'conversation-run', ...locator });
          }}
          workflowTemplates={conversationWorkflowTemplates}
          onWorkflowTemplatesChange={setConversationWorkflowTemplates}
          onNodeRetry={handleConversationNodeRetry}
          onExecutionPlanSaved={async () => {
            const targetRun = conversationRun;
            await refreshPresentedConversationRun(targetRun, 'workflow-save');
            if (conversationPageMatchesRun(conversationPageRef.current, targetRun)) {
              void loadConversationRunMode(targetRun.projectId);
            }
          }}
          onRemoveConnection={async (connectionId) => {
            await unbindConversationConnection(
              conversationRun.projectId,
              conversationRun.taskId,
              conversationRun.runId,
              connectionId,
            );
            const refreshed = await getConversationRun(
              conversationRun.projectId,
              conversationRun.taskId,
              conversationRun.runId,
            );
            applyConversationRunSnapshot(refreshed, 'connection-unbind', {
              selectedSessionKey: conversationSelectedSessionKeyRef.current,
              preserveSelectedSession: conversationSessionFollowRef.current.mode === 'manual',
            });
          }}
          onAttachConnection={appInfo.remoteConnectionsEnabled ? async (connectionId) => {
            await bindConversationConnection(
              conversationRun.projectId,
              conversationRun.taskId,
              conversationRun.runId,
              connectionId,
            );
            const refreshed = await getConversationRun(
              conversationRun.projectId,
              conversationRun.taskId,
              conversationRun.runId,
            );
            applyConversationRunSnapshot(refreshed, 'connection-bind', {
              selectedSessionKey: conversationSelectedSessionKeyRef.current,
              preserveSelectedSession: conversationSessionFollowRef.current.mode === 'manual',
            });
          } : undefined}
          onSelectSession={(leaf, followActive) => {
            const key = leaf.outerNodeId
              ? `${leaf.roundId}/${leaf.outerNodeId}/${leaf.outerAttemptId}/${leaf.nodeId}/${leaf.attemptId}`
              : `${leaf.roundId}/${leaf.nodeId}/${leaf.attemptId}`;
            const followMode: ConversationSessionFollowMode = followActive ? 'auto' : 'manual';
            const nextPage = conversationPageForSession(conversationPage, leaf);
            conversationSelectedSessionKeyRef.current = key;
            updateConversationSessionFollow(followMode, key);
            conversationPageRef.current = nextPage;
            setConversationPage(nextPage);
            pushRoute(
              'task-orchestration',
              taskListPage,
              nextPage,
            );
            setConversationRun((current) => {
              if (!current || !conversationPageMatchesRun(conversationPage, current)) return current;
              const next = beginConversationSessionSelection(current, key);
              conversationRunRef.current = next;
              return next;
            });
          }}
          onLifecycleSnapshot={(snapshot) => {
            if (!sameConversationRunEntity(conversationPage, snapshot)) return;
            applyConversationLifecycleSnapshotToSidebar(
              snapshot.projectId,
              snapshot.taskId,
              snapshot.runId,
              snapshot.lifecycle,
            );
            setConversationRun((current) => {
              const selectedPatched = applyConversationSelectedSessionSnapshot(current, snapshot);
              const patched = selectedPatched === current
                ? applyConversationBackgroundSessionRuntimeSnapshot(current, snapshot)
                : selectedPatched;
              conversationRunRef.current = patched;
              return patched;
            });
          }}
          onAutoFollowChange={handleConversationAutoFollowChange}
          onTitleChange={(title) => renameTaskFromConversation(conversationPage.projectId, conversationPage.taskId, conversationRun.taskUuid, title)}
        />
      );
    }
    return (
      <ConversationHomePage
        projectId={defaultProjectId}
        workspaceName={defaultWorkspaceName}
        workspaces={conversationSidebar.workspaces}
        runMode={conversationRunMode}
        agentRegistry={agentRegistry}
        workflowTemplates={conversationWorkflowTemplates}
        profiles={profiles}
        busy={busy}
        inlineContentMaxBytes={appConfig.conversationInlineContentMaxBytes}
        scheduledTaskCreated={scheduledTaskCreatedNotice.visible}
        workLocation={conversationWorkLocation}
        onRunModeChange={updateConversationRunMode}
        onLoadProfiles={loadProfiles}
        onSubmit={(_input) => null}
        onScheduledTaskCreated={scheduledTaskCreatedNotice.show}
        onOpenAgentManagement={() => onSelectConversation({ kind: 'agents' })}
        onOpenScheduledTasks={() => {
          scheduledTaskCreatedNotice.dismiss();
          onSelectConversation({ kind: 'scheduled-tasks' });
        }}
        onOpenRunModeSettings={(initialTab) => setConversationPage({ kind: 'run-mode-management', initialTab })}
        onOpenComposerManagement={onSelectConversation}
        onWorkspaceChange={(projectId) => {
          selectDraftConversationWorkspace(projectId);
          void loadConversationRunMode(projectId);
        }}
        onWorkLocationChange={selectConversationWorkLocation}
      />
    );
  }

  function renderTaskContent() {
    const pageBreadcrumbs = <Breadcrumbs page={taskPage} onNavigate={navigate} />;
    if (taskPage.kind === 'task-list') {
      return (
        <TaskListPage
          dependencyProjects={conversationSidebar.workspaces}
          vm={taskList}
          agentRegistry={agentRegistry}
          loading={loading}
          breadcrumbs={pageBreadcrumbs}
          onNavigate={navigate}
          onRefresh={() => void refresh('manual')}
          onCreateTask={onCreateTask}
          onOpenProfileManagement={openProfileManagement}
          createTaskDraft={createTaskDraft}
          onCreateTaskDraftChange={setCreateTaskDraft}
        />
      );
    }
    return (
        <>
        <WorkflowPage
          dependencyProjects={conversationSidebar.workspaces}
          vm={workflow}
          agentRegistry={agentRegistry}
          busy={busy}
          refreshing={loading === 'manual'}
          breadcrumbs={pageBreadcrumbs}
          onOpenRound={(taskId, runId, roundId) => onSelectConversation({
            kind: 'conversation-run',
            projectId: workbenchProjectId,
            taskId,
            runId,
            roundId,
          })}
          onRefresh={() => void refresh('manual')}
          onStartRun={(taskId) => runAction(() => startRun(undefined, taskId))}
          onStopRun={onStopRun}
          onSaveWorkflow={onSaveTaskWorkflow}
          onOpenProfileManagement={openProfileManagement}
        />
        {gitRequirement ? (
          <GitRequirementDialog
            key={`${gitRequirement.projectId ?? 'default'}:${gitRequirement.status}`}
            open
            projectId={gitRequirement.projectId}
            runKind={gitRequirement.runKind}
            initialStatus={gitRequirement.status}
            initialInstalledVersion={gitRequirement.installedVersion}
            initialMinimumVersion={gitRequirement.minimumVersion}
            onReady={() => setGitRequirement(null)}
            onUseOtherWorkflow={() => {
              setGitRequirement(null);
              navigate({ kind: 'task-list' });
            }}
            onOpenChange={(open) => { if (!open) setGitRequirement(null); }}
          />
        ) : null}
        </>
      );
  }
}
