import type { AcpRawFramePageVm, AcpRawFrameQueryInput, AcpSessionQueryInput, AcpSessionVm, AgentInsightOperationVm, AgentRegistryVm, AppBootstrapVm, AppearancePreference, AutoTemplate, ConnectionRefVm, ContentVm, ConversationAttemptLifecycleVm, ConversationAutoConfigVm, ConversationComposerDraftBoxVm, ConversationCreateInput, ConversationQueuedPromptDraftVm, ConversationRunModeVm, ConversationRunVm, ConversationSearchResultVm, ConversationSidebarVm, ConversationTaskRowVm, ConversationTerminalResultVm, ConversationTurnIndexEntryVm, ConversationValidationResultVm, ConversationWorkspaceVm, CreateTaskInput, DesktopLanguage, FileRevisionVm, GitStateChangedEventVm, ImChannelKind, ImChannelSnapshotVm, ImNotificationPreferencesVm, ImSettingsVm, LocalClaudeStatusVm, LogPageVm, LogQueryInput, ManagedAgentInput, McpServerVm, PersonalAnalyticsSnapshotVm, PersonalizationPreference, PreferencesVm, ProfileInput, ProfileVm, PromptQueueSettingsVm, RecentConnectionVm, RoundDetailVm, RoundSelection, RunDetailVm, RunScheduledTaskResultVm, RunSummaryVm, ScheduledOccurrenceVm, ScheduledTaskDiagnosticsVm, ScheduledTaskEditVm, ScheduledTaskVm, ServerConnectionInput, ServerConnectionVm, TaskDetailVm, TaskListVm, TerminalEventVm, TerminalSessionVm, UpdateBadgeStateVm, UpdateScheduledTaskInput, UpdateStatusVm, UpdaterSettingsVm, WorkflowDsl, WorkflowModelBindings, WorkflowTemplateStore, WorkflowVm, WorkspaceFileChangedEventVm } from '../types';
import { mockAgentRegistry, mockBootstrap, mockContent, mockErrorBlockedConversationRun, mockErrorBlockedConversationSession, mockLogPage, mockRoundDetail, mockRunDetail, mockTaskDetail, mockTaskList, mockWorkflow, mockWorkflowTemplates } from '../mockData';
import type { AcpSessionUpdatedEventVm, ImageActionInput, RuntimeApi, ScheduledOccurrenceUpdatedEventVm, ScheduledTaskUpdatedEventVm } from './client';
import type { GitCommitVm, GitHubOperationVm, GitOperationVm, ImChannelCapabilitiesVm } from '../types';
import { browserPreviewState } from './browserState';
import { sidebarPreviewData, sidebarPreviewRun, sidebarPreviewSession } from './browserSidebarFixture';
import { skillLabelText } from '@/lib/inline-skill';
import { clampInterfaceZoomPercent } from '@/lib/desktop-zoom';
import { localTimestamp, toRoundSelectionInput } from './shared';
import { scheduledScheduleSpecFromInput } from '@/lib/scheduled-task-authoring';
import { normalizeFontCatalogFamilies } from '@/lib/font-families';
import { boundedRecentWallpapers } from '@/lib/wallpaper';
import { builtinThemes } from '@/themes/builtin-themes';
import { readBrowserMemory, writeBrowserMemory } from './browserMemory';

const browserFontCandidates = [
  'MiSans', 'Maple Mono NF CN', 'Microsoft YaHei UI', 'Microsoft YaHei', 'DengXian', 'DengXian Light', 'SimHei', 'SimSun', 'NSimSun', 'KaiTi', 'FangSong', 'YouYuan', 'LiSu', 'STXihei', 'STSong', 'STKaiti', 'STFangsong', 'PingFang SC', 'PingFang TC', 'PingFang HK', 'Hiragino Sans GB', 'Songti SC', 'Kaiti SC', 'Heiti SC', 'Heiti TC', 'Noto Sans CJK SC', 'Noto Sans CJK TC', 'Noto Sans SC', 'Noto Serif SC', 'Source Han Sans SC', 'Source Han Serif SC', 'Sarasa Gothic SC', 'LXGW WenKai', 'MiSans', 'HarmonyOS Sans SC', 'WenQuanYi Micro Hei', 'WenQuanYi Zen Hei', 'Segoe UI', 'Segoe UI Variable', 'Yu Gothic UI', 'Meiryo', 'Malgun Gothic', 'SF Pro Text', 'SF Pro Display', 'Inter', 'Roboto', 'Arial', 'Helvetica Neue', 'Helvetica', 'Ubuntu', 'Cantarell', 'DejaVu Sans', 'Liberation Sans',
] as const;

type LocalFontData = { family: string };
type LocalFontWindow = Window & { queryLocalFonts?: () => Promise<LocalFontData[]> };

function imageActionBlob(input: ImageActionInput): Blob {
  if (input.source.kind !== 'bytes') {
    throw { code: 'image-action.source-unreadable', params: {} };
  }
  const binary = atob(input.source.dataBase64);
  const bytes = Uint8Array.from(binary, (value) => value.charCodeAt(0));
  const mime = input.mime.startsWith('image/') ? input.mime : 'application/octet-stream';
  return new Blob([bytes], { type: mime });
}

const previewConversationKey = (projectId: string | null | undefined, taskId: string, runId?: string) => JSON.stringify([projectId, taskId, runId]);
const browserConversationRuns = new Map<string, ConversationRunVm>();
/** In-memory connection bindings per run for the browser preview. */
const browserRunConnections = new Map<string, ConnectionRefVm[]>();
const browserConversationTasks = new Map<string, ConversationTaskRowVm>();
const previewDirectSessions = new WeakMap<ConversationTaskRowVm, AcpSessionVm>();
const sidebarPreview = typeof window !== 'undefined' && new URLSearchParams(window.location.search).get('sidebar') === 'preview'
  ? sidebarPreviewData(Date.now()) : null;
const previewWorkspaces: ConversationWorkspaceVm[] = sidebarPreview?.workspaces ?? [{ projectId: 'default', workspacePath: '/default', name: 'Default Workspace' }];
for (const task of sidebarPreview?.tasks ?? []) browserConversationTasks.set(previewConversationKey(task.projectId, task.taskId), task);
function sidebarTaskForRun(projectId: string | null | undefined, taskId: string, runId: string) {
  if (!sidebarPreview || !runId.startsWith('sidebar-run-')) return undefined;
  const task = browserConversationTasks.get(previewConversationKey(projectId, taskId));
  return task?.latestRun?.runId === runId ? task : undefined;
}
/// Latest terminal result per task; kept after acknowledgement so the preview
/// can exercise the explicit "mark unread" path.
const browserConversationTerminalResults = new Map<string, { taskUuid: string; result: ConversationTerminalResultVm }>();
const browserMockDirectTaskId = 'mock-direct-mark-unread';
const browserMockDirectTaskUuid = '227d41e5-681b-4cb9-8ef8-182652bf73e2';
const browserMockDirectTaskKey = previewConversationKey('default', browserMockDirectTaskId);
browserConversationTasks.set(browserMockDirectTaskKey, {
  projectId: 'default',
  taskId: browserMockDirectTaskId,
  taskUuid: browserMockDirectTaskUuid,
  title: '未读标记预览',
  autoTitle: true,
  runMode: 'direct',
  agentIdentity: browserAgentIdentity('claude-acp'),
  lastActivityAt: '2026-05-02T16:09:00Z',
  latestRun: {
    runId: 'mock-direct-run',
    status: 'completed',
    outcome: 'success',
    startedAt: '2026-05-02T16:08:00Z',
    updatedAt: '2026-05-02T16:09:00Z',
    resumable: false,
  },
  runs: [],
  runHistoryStatus: 'ready',
  runsNextCursor: null,
  unreadTerminalResult: null,
  canMarkUnread: true,
  pinned: false,
  pinnedOrder: null,
});
browserConversationTerminalResults.set(browserMockDirectTaskKey, {
  taskUuid: browserMockDirectTaskUuid,
  result: {
    eventId: 'mock-direct-turn-finished',
    runId: 'mock-direct-run',
    kind: 'completed',
    occurredAt: '2026-05-02T16:09:00Z',
  },
});
const browserConversationRunModes = new Map<string, ConversationRunModeVm>();
const browserScheduledTasks: ScheduledTaskVm[] = [];
const browserScheduledTaskDefinitions = new Map<string, ScheduledTaskEditVm>();
const browserScheduledTaskListeners = new Set<(event: ScheduledTaskUpdatedEventVm) => void>();
const browserMcpServers: McpServerVm[] = [{
  id: 'gold-band-memory',
  name: 'gold-band-memory',
  enabled: true,
  transport: 'stdio',
  command: 'gold-band-desktop',
  args: ['--gold-band-memory-mcp'],
  env: [],
  managed: true,
  healthStatus: null,
  healthMessage: null,
}];

function emptyWorkflowModelBindings(): WorkflowModelBindings {
  return { definitionRevision: '', bindingRevision: 0, bindings: [] };
}
const browserImCapabilities: Record<ImChannelKind, ImChannelCapabilitiesVm> = {
  weCom: {
    proactiveDelivery: true,
    cardActions: true,
    privateChat: true,
    messageUpdate: 'callbackOnly',
    interaction: {
      permissionMaxOptions: 20,
      maxQuestions: 3,
      singleChoiceMaxOptions: { singleQuestion: 20, multiQuestion: 10 },
      multiChoice: { maxOptions: 20, withinMultiQuestion: false },
      freeText: null,
      customAnswer: { kind: 'unsupported' },
      decline: false,
    },
  },
  feishu: {
    proactiveDelivery: true,
    cardActions: true,
    privateChat: true,
    messageUpdate: 'anytime',
    interaction: {
      permissionMaxOptions: 20,
      maxQuestions: 5,
      singleChoiceMaxOptions: { singleQuestion: 20, multiQuestion: 20 },
      multiChoice: { maxOptions: 4, withinMultiQuestion: true },
      freeText: { maxChars: 500, multiline: true },
      customAnswer: { kind: 'supported', maxChars: 100 },
      decline: true,
    },
  },
};
const browserImIdentities: Record<ImChannelKind, { botId: string; displayName: string }> = {
  weCom: { botId: 'scan-authorized-bot', displayName: 'WeCom Bot' },
  feishu: { botId: 'cli_scan_authorized_app', displayName: 'Gold Band' },
};
const browserScheduledOccurrences = new Map<string, ScheduledOccurrenceVm[]>();
const browserScheduledHistoryProjects = new Map<string, string>();
const browserScheduledAcceptedRuns = new Set<string>();
const browserScheduledExecutionSnapshots = new Map<string, { acceptedAt: string; instructionSummary: string; contentFingerprint: string }>();
const browserScheduledOccurrenceListeners = new Set<(event: ScheduledOccurrenceUpdatedEventVm) => void>();
let browserScheduledTaskSequence = 0;

function browserScheduledRunKey(projectId: string, scheduledTaskId: string, taskId: string, runId: string) {
  return `${projectId}\0${scheduledTaskId}\0${taskId}\0${runId}`;
}

async function browserContentFingerprint(content: string) {
  const digest = await globalThis.crypto.subtle.digest('SHA-256', new TextEncoder().encode(content));
  return `sha256:${Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('')}`;
}
let browserScheduledRuntimeSettings = {
  keepAwakeEnabled: false,
  keepAwakeEffective: false,
  completionNotificationsEnabled: true,
  enabledJobCount: 0,
  occurrenceRetentionDays: 30,
  powerErrorCode: null,
};

const defaultImNotifications = (): ImNotificationPreferencesVm => ({
  permission: true,
  elicitation: true,
  manualCheck: true,
  workflowResume: true,
  runSuccess: false,
  runFailure: true,
  acpTurnFinished: false,
});

const browserImPreview = typeof window === 'undefined'
  ? null
  : new URLSearchParams(window.location.search).get('imState');

function initialBrowserImSettings(): ImSettingsVm {
  const configured = Boolean(browserImPreview && browserImPreview !== 'unconfigured');
  const enabled = configured && browserImPreview !== 'paused';
  const generation = configured ? 4 : 0;
  const state = browserImPreview === 'connecting'
    ? 'connecting'
    : browserImPreview === 'network'
      ? 'reconnecting'
    : browserImPreview === 'auth'
      ? 'authenticationRequired'
      : browserImPreview === 'failed' || browserImPreview === 'conflict'
        ? 'error'
        : enabled ? 'connected' : 'disabled';
  const lastErrorCode = browserImPreview === 'auth'
    ? 'IM_AUTHENTICATION_REQUIRED'
    : browserImPreview === 'network' || browserImPreview === 'failed'
      ? 'IM_NETWORK_UNAVAILABLE'
      : browserImPreview === 'conflict'
        ? 'IM_CONNECTION_CONFLICT'
        : null;
  const bound = browserImPreview === 'connected' || browserImPreview === 'paused';
  return {
    channels: [{
      kind: 'weCom',
      enabled,
      publicIdentity: configured
        ? (browserImPreview === 'long' ? 'wecom-bot-with-an-extremely-long-public-identity-for-narrow-window-validation-0123456789' : 'scan-authorized-bot')
        : '',
      credentialConfigured: Boolean(configured),
      binding: bound ? {
        destinationId: 'user-1', conversationId: 'user-1', authorizedActorId: 'user-1', displayName: 'Kelvin Zhou',
      } : null,
      notifications: defaultImNotifications(),
      connection: configured ? {
        kind: 'weCom', enabled, generation, state,
        capabilities: browserImCapabilities.weCom,
        identity: browserImIdentities.weCom,
        binding: bound ? { destinationId: 'user-1', conversationId: 'user-1', actorId: 'user-1', isPrivate: true, displayName: 'Kelvin Zhou' } : null,
        lastConnectedAtMs: state === 'connected' ? Date.now() : null,
        lastErrorCode,
      } : null,
    }, {
      kind: 'feishu',
      enabled: false,
      publicIdentity: '',
      credentialConfigured: false,
      binding: null,
      notifications: defaultImNotifications(),
      connection: null,
    }],
  };
}

let browserImSettings: ImSettingsVm = initialBrowserImSettings();
const browserImChannelListeners = new Set<(snapshot: ImChannelSnapshotVm) => void>();
const browserScanSessions = new Set<string>();
const browserScanPreview = typeof window === 'undefined'
  ? null
  : new URLSearchParams(window.location.search).get('imScan');

function browserStartScan(kind: ImChannelKind, sessionId: string) {
  browserScanSessions.add(sessionId);
  return {
    sessionId,
    qrUrl: kind === 'weCom'
      ? `https://work.weixin.qq.com/ai/qc/c?s=${encodeURIComponent(sessionId)}`
      : `https://open.feishu.cn/page/cli?user_code=${encodeURIComponent(sessionId)}`,
    expiresAtMs: Date.now() + 5 * 60_000,
  };
}

async function browserCompleteScan(kind: ImChannelKind, sessionId: string) {
  await new Promise((resolve) => setTimeout(resolve, 800));
  if (!browserScanSessions.delete(sessionId)) throw { code: 'IM_SCAN_CANCELLED', params: {} };
  if (browserScanPreview === 'error') throw { code: 'IM_SCAN_NETWORK_UNAVAILABLE', params: {} };
  const current = browserImSettings.channels.find((channel) => channel.kind === kind);
  browserImSettings = {
    channels: browserImSettings.channels.map((channel) => channel.kind === kind ? {
      ...channel,
      enabled: true,
      publicIdentity: browserImIdentities[kind].botId,
      credentialConfigured: true,
      binding: null,
      connection: {
        kind, enabled: true, generation: (current?.connection?.generation ?? 0) + 1,
        state: 'connected', capabilities: browserImCapabilities[kind],
        identity: browserImIdentities[kind], binding: null, lastConnectedAtMs: Date.now(), lastErrorCode: null,
      },
    } : channel),
  };
  return structuredClone(browserImSettings);
}

const browserPersonalAnalytics: PersonalAnalyticsSnapshotVm = {
  operation: {
    operationId: 'browser-preview',
    agentType: 'codex-acp',
    status: 'completed',
    revision: 6,
    progress: { stage: 'completed', processedUnits: 3334, totalUnits: 3334 },
    sourceWatermark: '2026-08-17T12:00:00Z',
    reportId: 'preview-report',
    error: null,
    createdAt: '2026-08-17T12:00:00Z',
    updatedAt: '2026-08-17T12:02:18Z',
    completedAt: '2026-08-17T12:02:18Z',
  },
  insightOperation: null,
  latestReport: {
    schemaVersion: '2.2.0',
    reportId: 'preview-report',
    generatedAt: '2026-08-17T12:02:18Z',
    sourceWatermark: '2026-08-17T12:00:00Z',
    indexRevision: 6,
    range: { start: null, end: null },
    sourceCoverage: {
      discoveredFiles: 3334,
      eligibleFiles: 1310,
      parsedFiles: 1304,
      skippedFiles: 2024,
      corruptFiles: 3,
      unknownVersionFiles: 3,
      discoveredBytes: 374080616,
      semanticEligibleItems: 246,
      semanticSampledItems: 120,
    },
    overview: {
      projectCount: 4,
      taskCount: 72,
      conversationCount: 72,
      runCount: 101,
      turnCount: 2,
      attemptCount: 263,
      earliestAt: '2026-04-12T08:30:00Z',
      latestAt: '2026-08-17T11:51:00Z',
    },
    recentTasks: [{
      taskLocator: 'project-a/task-b', projectId: 'project-a', taskId: 'task-b', latestRunId: 'run-1', title: '优化个人数据分析', mode: 'workflow', status: 'completed', outcome: 'success',
      agentNames: ['codex-acp'], totalTokens: 128400, activeDurationSeconds: 1842, activeDurationZeroFilled: false,
      terminalNode: 'accept', lastActivityAt: '2026-08-17T11:51:00Z',
    }],
    reliability: {
      directReplyCompletionRate: { metricId: 'direct.reply_completion_rate', numerator: 2, denominator: 2, unknownCount: 24, rate: 1, evidenceLocators: ['project-a/task-a/turn-1'] },
      workflowRunTerminalSuccessRate: { metricId: 'workflow.run_terminal_success_rate', numerator: 17, denominator: 19, unknownCount: 0, rate: 0.8947, evidenceLocators: ['project-a/task-b/run-1'] },
      autoOuterRunTerminalSuccessRate: { metricId: 'auto.outer_run_terminal_success_rate', numerator: 21, denominator: 27, unknownCount: 1, rate: 0.7778, evidenceLocators: ['project-b/task-c/run-1'] },
      failedCount: 7,
      cancelledCount: 2,
      nonTerminalCount: 22,
    },
    quality: {
      retryReentryRate: { metricId: 'node.retry_reentry_rate', numerator: 14, denominator: 87, unknownCount: 0, rate: 0.1609, evidenceLocators: ['project-a/task-b/node-1'] },
      recoveredAfterRetryCount: 10,
      terminalSignals: [{ name: 'status.paused', count: 21 }, { name: 'outcome.failure', count: 7 }],
    },
    efficiency: {
      observedTerminalRunActiveSeconds: 148230,
      averageTerminalRunActiveSeconds: 1842.6,
      terminalRunSampleCount: 79,
      activeDurationZeroFilledCount: 2,
      pauseCount: 21,
      resumeCount: 18,
      manualContinueCount: 11,
      topDurationTasks: [{
        taskLocator: 'project-a/task-b', projectId: 'project-a', taskId: 'task-b', latestRunId: 'run-1', title: '优化个人数据分析', mode: 'workflow', status: 'completed', outcome: 'success',
        agentNames: ['codex-acp'], totalTokens: 128400, activeDurationSeconds: 1842, activeDurationZeroFilled: false,
        terminalNode: 'accept', lastActivityAt: '2026-08-17T11:51:00Z',
      }],
      nodeAggregates: [{ nodeId: 'dev', callCount: 31, retryCount: 4, totalActiveDurationSeconds: 6820, averageActiveDurationSeconds: 220, activeDurationShare: 0.46, activeDurationZeroFilledCount: 0 }],
    },
    tokenUsage: {
      inputTokens: 1842521,
      outputTokens: 386244,
      cacheReadTokens: 964120,
      cacheWriteTokens: 48211,
      totalTokens: 3241096,
      observedPromptCount: 238,
      topTokenTasks: [{
        taskLocator: 'project-a/task-b', projectId: 'project-a', taskId: 'task-b', latestRunId: 'run-1', title: '优化个人数据分析', mode: 'workflow', status: 'completed', outcome: 'success',
        agentNames: ['codex-acp'], totalTokens: 128400, activeDurationSeconds: 1842, activeDurationZeroFilled: false,
        terminalNode: 'accept', lastActivityAt: '2026-08-17T11:51:00Z',
      }],
    },
    contextAndTools: {
      toolCallCount: 1294,
      permissionRequestCount: 18,
      elicitationRequestCount: 4,
      topTools: [{ name: 'exec_command', count: 382 }, { name: 'apply_patch', count: 164 }, { name: 'read_file', count: 143 }],
      topAgents: [{ name: 'codex-acp', count: 96 }],
      verifiedSkillCallCount: 0,
      topSkills: [],
      eventKinds: [{ name: 'tool-call', count: 1294 }, { name: 'agent-message', count: 621 }, { name: 'permission', count: 18 }],
    },
    insights: [{
      section: 'efficiency',
      title: '长流程更容易进入暂停状态',
      summary: '在可观察的终局 run 中，持续时间较长的流程更常出现暂停与恢复事件。',
      recommendation: '将长流程拆成带明确验收点的阶段，并在每个阶段结束时固化产物。',
      confidence: 'medium',
      sampleCount: 79,
      evidenceLocators: ['project-a/task-b/run-1', 'project-b/task-c/run-1'],
    }],
    warnings: [{ code: 'analytics.active-duration-zero-filled', params: { count: 2 } }],
  },
};

const browserInsightOperation: AgentInsightOperationVm = {
  operationId: 'browser-insight-preview',
  generation: 1,
  agentType: 'codex-acp',
  modelId: null,
  thoughtLevelOptionId: null,
  thoughtLevelValue: null,
  range: { start: null, end: null },
  schemaVersion: '2.2.0',
  indexRevision: 6,
  status: 'completed',
  revision: 3,
  progress: { stage: 'completed', processedUnits: 1, totalUnits: 1 },
  sourceWatermark: '6',
  reportId: 'preview-report',
  error: null,
  createdAt: '2026-08-17T12:02:18Z',
  updatedAt: '2026-08-17T12:02:19Z',
  completedAt: '2026-08-17T12:02:19Z',
};

function resolveBrowserOptionalEntry(
  runMode: string,
  workflowTemplateId: string | null | undefined,
  includeOptionalEntry: boolean | null | undefined,
) {
  if (runMode !== 'workflow') return includeOptionalEntry;
  if (includeOptionalEntry != null) return includeOptionalEntry;
  return mockWorkflowTemplates.templates.find((template) => template.id === workflowTemplateId)
    ?.optionalEntryStage?.defaultEnabled;
}

function emitBrowserScheduledTaskUpdated(task: ScheduledTaskVm) {
  const event: ScheduledTaskUpdatedEventVm = {
    projectId: task.projectId,
    scheduledTaskId: task.id,
    status: task.status,
  };
  browserScheduledTaskListeners.forEach((listener) => listener(event));
}

function emitBrowserScheduledOccurrenceUpdated(occurrence: ScheduledOccurrenceVm, projectId: string) {
  const event: ScheduledOccurrenceUpdatedEventVm = {
    projectId,
    scheduledTaskId: occurrence.scheduledTaskId,
    occurrenceId: occurrence.id,
    status: occurrence.status,
    errorCode: occurrence.errorCode ?? null,
    taskId: occurrence.taskId ?? null,
    runId: occurrence.runId ?? null,
  };
  browserScheduledOccurrenceListeners.forEach((listener) => listener(event));
}
const browserGitOperations = new Map<string, GitOperationVm>();
const browserGitOperationListeners = new Set<(operation: GitOperationVm) => void>();
const browserGitStateListeners = new Set<(event: GitStateChangedEventVm) => void>();
const browserGitFailurePreviewRemote = 'fork';
const browserGitMutationPreviewDelayMs = 700;
const browserGitHubReadPreviewDelayMs = 700;
const browserGitStagePreviewPath = 'web/src/components/workspace/SourceControlWorkspacePanel.tsx';
let browserGitStagePreviewApplied = false;
const browserGitHubOperations = new Map<string, GitHubOperationVm>();
const browserGitHubOperationListeners = new Set<(operation: GitHubOperationVm) => void>();
const browserGitPublishedPushes = new Set<string>();
let browserGitPushPreparationFailed = false;

function browserGitPushPreview() {
  const mode = typeof window === 'undefined' ? null : new URLSearchParams(window.location.search).get('gitPush');
  const branch = mode === 'long-branch'
    ? 'release/a-long-source-branch-name-for-responsive-push-confirmation-validation'
    : mode === 'upstream-different' || mode === 'prepare-error' || mode === 'pr-head'
      ? 'release/financeagent' : 'feature/source-control';
  const remoteBranch = ['upstream-different', 'prepare-error', 'pr-head', 'long-branch'].includes(mode ?? '') ? 'main' : branch;
  return { mode, branch, remoteBranch, upstream: mode === 'no-upstream' ? null : `origin/${remoteBranch}` };
}

function browserGitPublishedKey(projectId: string, workspacePath: string | null | undefined, remote: string, branch: string) {
  return JSON.stringify([projectId, workspacePath ?? '/preview/gold-band', remote, branch]);
}

function browserGitVersionCapabilityPreview() {
  const status = typeof window === 'undefined'
    ? null
    : new URLSearchParams(window.location.search).get('gitCapability');
  if (status === 'version-unsupported') {
    return { status, installedVersion: '2.35.9.windows.1', minimumVersion: '2.36.0' } as const;
  }
  if (status === 'version-unavailable') {
    return { status, installedVersion: null, minimumVersion: '2.36.0' } as const;
  }
  return null;
}

const browserGitCommits: GitCommitVm[] = [
  {
    oid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241',
    parentOids: ['8dc4ac2a3fc32f88e2348c0ea6682907c38acc89'],
    subject: 'feat(git): add source control foundation',
    body: 'Add the typed source control service and right workspace UI.',
    author: { name: 'Gold Band', email: 'dev@example.com', timestamp: '2026-08-10T12:00:00Z' },
    committer: { name: 'Gold Band', email: 'dev@example.com', timestamp: '2026-08-10T12:00:00Z' },
    refs: [{ fullName: 'refs/heads/feature/source-control', shortName: 'feature/source-control', kind: 'local-branch' }],
    sourceRef: 'refs/heads/feature/source-control',
    runtimeCheckpoint: false,
  },
  {
    oid: '8dc4ac2a3fc32f88e2348c0ea6682907c38acc89',
    parentOids: ['73cc8bb94b23de03f11b90918c80f44db3299502'],
    subject: 'refactor: prepare workspace resources',
    body: '',
    author: { name: 'Gold Band', email: 'dev@example.com', timestamp: '2026-08-09T10:00:00Z' },
    committer: { name: 'Gold Band', email: 'dev@example.com', timestamp: '2026-08-09T10:00:00Z' },
    refs: [{ fullName: 'refs/heads/main', shortName: 'main', kind: 'local-branch' }],
    sourceRef: 'refs/heads/main',
    runtimeCheckpoint: false,
  },
  {
    oid: '73cc8bb94b23de03f11b90918c80f44db3299502',
    parentOids: [],
    subject: 'chore: initialize repository',
    body: '',
    author: { name: 'Gold Band', email: 'dev@example.com', timestamp: '2026-08-08T08:00:00Z' },
    committer: { name: 'Gold Band', email: 'dev@example.com', timestamp: '2026-08-08T08:00:00Z' },
    refs: [],
    sourceRef: 'refs/heads/main',
    runtimeCheckpoint: false,
  },
];
const browserGitOlderCommitCount = 300;
const browserGitHistoryCommits: GitCommitVm[] = [
  ...browserGitCommits,
  ...Array.from({ length: browserGitOlderCommitCount }, (_, index) => {
    const oid = browserGitPreviewOid(index);
    const parentOid = index + 1 < browserGitOlderCommitCount
      ? browserGitPreviewOid(index + 1)
      : null;
    const timestamp = new Date(Date.UTC(2026, 7, 7) - index * 60_000).toISOString();
    return {
      oid,
      parentOids: parentOid ? [parentOid] : [],
      subject: `preview: historical commit ${index + 1}`,
      body: '',
      author: { name: 'Gold Band', email: 'dev@example.com', timestamp },
      committer: { name: 'Gold Band', email: 'dev@example.com', timestamp },
      refs: [],
      sourceRef: 'refs/heads/main',
      runtimeCheckpoint: false,
    };
  }),
];

function browserGitPreviewOid(index: number) {
  return (index + 1_000).toString(16).padStart(40, '0');
}

function browserGitCommit(oid: string) {
  return browserGitHistoryCommits.find((candidate) => candidate.oid === oid) ?? browserGitCommits[0];
}

function browserAgentIdentity(agentType: string) {
  const agent = mockAgentRegistry.agents.find((candidate) => candidate.agentType === agentType);
  return agent ? {
    agentType: agent.agentType,
    displayName: agent.displayName,
    iconKey: agent.iconKey,
  } : null;
}

const browserMessageImageFixtures = [
  {
    path: `user-inputs/${'1'.repeat(32)}/image.png`,
    dataBase64: 'iVBORw0KGgoAAAANSUhEUgAAACAAAAAQCAIAAAD4YuoOAAAAI0lEQVR4nGO442ZDU8QwvCz4DwOjFoxaMGrBELaAFmjoWwAA/6vswXu58G8AAAAASUVORK5CYII=',
  },
  {
    path: `user-inputs/${'2'.repeat(32)}/image.png`,
    dataBase64: 'iVBORw0KGgoAAAANSUhEUgAAACAAAAAQCAIAAAD4YuoOAAAAJUlEQVR4nGOQm5ZCU8QwvCz4DwMEBUctGLVg1ILBawEt0NC3AABnIaHLWrIU7AAAAABJRU5ErkJggg==',
  },
  {
    path: `user-inputs/${'3'.repeat(32)}/image.png`,
    dataBase64: 'iVBORw0KGgoAAAANSUhEUgAAACAAAAAQCAIAAAD4YuoOAAAAJUlEQVR4nGMwT7lOU8QwvCz4DwPkCY5aMGrBqAWDwgJaoKFvAQBdvm8MvB+fjAAAAABJRU5ErkJggg==',
  },
];

const browserCompletedWorktree = {
  path: '/preview/gold-band/worktrees/browser-completed-run',
  branch: 'gold-band/conversation/browser-completed-run',
  forkCommit: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241',
};

function browserCompletedConversationSession(): AcpSessionVm {
  const search = typeof window === 'undefined' ? '' : window.location.search;
  const parameters = new URLSearchParams(search);
  const compactionStatus = parameters.get('compactionStatus') ?? 'completed';
  const compactionRunning = compactionStatus === 'in_progress';
  const { path: worktreePath, branch: worktreeBranch } = browserCompletedWorktree;
  const session: AcpSessionVm = {
    ...mockErrorBlockedConversationSession,
    sessionId: 'browser-session-052',
    roundId: 'round-001',
    nodeId: 'dev',
    attemptId: 'attempt-001',
    workLocation: { kind: 'worktree', path: worktreePath, branch: worktreeBranch },
    providerCwd: worktreePath,
    cwd: worktreePath,
    status: 'completed',
    stopReason: 'end_turn',
    systemPromptAppend: [
      '# Browser system prompt',
      '',
      'This **system prompt** verifies the rendered/source workspace modes.',
      '',
      '- Attempt: `attempt-001`',
      `- Workspace: \`${worktreePath}\``,
    ].join('\n'),
    usage: {
      used: 25_400,
      size: 258_400,
      inputTokens: 18_760,
      outputTokens: 2_140,
      cachedReadTokens: 4_200,
      cachedWriteTokens: 300,
      totalTokens: 25_400,
      tokenTotalsExcludeBackground: parameters.get('backgroundUsageGap') === '1',
    },
    events: [
      {
        id: 'browser-user-prompt-052',
        seq: 1,
        timestamp: '2026-08-04 10:00',
        kind: 'userTextDelta',
        content: [
          '<hidden data-gold-band-hidden="true" title="Gold Band stable system prompt">',
          '# Stable system prompt',
          '',
          'You are the Gold Band browser preview agent.',
          '</hidden>',
          '<hidden data-gold-band-hidden="true" title="Gold Band runtime context">',
          '# Runtime context',
          '',
          '- Attempt: `attempt-001`',
          '- Workspace: `D:/Projects/code/ai/Gold-Band`',
          '</hidden>',
          '> 这是用户自己输入的 Markdown 引用。',
          '',
          '请更新工作区配置并补充说明。',
        ].join('\n'),
        raw: {
          promptId: 'browser-prompt-052',
          quotes: Array.from({ length: 8 }, (_, index) => ({
            id: `browser-quote-052-${index + 1}`,
            source: { kind: 'agentMessage', messageKey: `textDelta-browser-agent-message-${index + 1}` },
            text: index === 0
              ? `请优先检查工作区配置中的权限边界。\n${'这是一段用于验证长引用内部换行与滚动边界的内容。'.repeat(16)}`
              : `第 ${index + 1} 条引用：补充核对配置项、权限范围和对应说明。`,
          })),
          attachments: [{
            name: 'browser-zoom-fixture.png',
            path: 'task-inputs/browser-zoom-fixture.png',
            type: 'image/png',
            size: 68,
          }],
          workspaceFiles: [{
            projectId: 'default',
            relativePath: 'src/config.json',
            canonicalPath: '/default/src/config.json',
            name: 'config.json',
            mimeType: 'application/json',
            size: 42,
          }],
        },
      },
      {
        id: 'browser-tool-call-052',
        seq: 2,
        timestamp: '2026-08-04 10:01',
        kind: 'toolCall',
        title: '更新工作区文件',
        toolCallId: 'browser-tool-052',
        status: 'completed',
        raw: { toolCallId: 'browser-tool-052', title: '更新工作区文件', status: 'completed' },
      },
      {
        id: 'browser-context-compaction-052',
        seq: 3,
        timestamp: '2026-08-04 10:01',
        startedAt: compactionRunning ? new Date(Date.now() - 125_000).toISOString() : '2026-08-04 10:01:00',
        endedAt: compactionRunning ? null : '2026-08-04 10:01:02',
        kind: 'contextCompaction',
        status: compactionRunning ? 'running' : ['failed', 'cancelled'].includes(compactionStatus) ? 'interrupted' : compactionStatus,
        raw: {
          sessionUpdate: 'compaction_update',
          compactionId: 'browser-cmp-052',
          compactionSummaryAvailable: true,
          status: compactionStatus,
          contextCompaction: {
            contextUsedBefore: 128_000,
            contextSize: 258_400,
          },
        },
      },
      {
        id: 'browser-file-change-set-052',
        seq: 4,
        timestamp: '2026-08-04 10:01',
        kind: 'fileChangeSet',
        status: 'finalized',
        raw: {
          changeSetId: browserTurnFileChangeSet.id,
          summary: browserTurnFileChangeSet.summary,
          attachmentCount: browserTurnFileChangeSet.attachments.length,
        },
      },
      {
        id: 'browser-agent-message-052',
        seq: 5,
        timestamp: '2026-08-04 10:01',
        kind: 'textDelta',
        content: '配置与说明已更新。',
        status: 'completed',
        raw: {},
      },
    ],
    eventPage: {
      loadedCount: 5,
      total: 5,
      oldestSeq: 1,
      newestSeq: 5,
      hasOlder: false,
      hasNewer: false,
      oldestCursor: null,
      newestCursor: null,
    },
    config: {
      modelOverrideId: null,
      permissionModeOverrideId: null,
      currentModelId: 'default',
      currentModelName: 'Default (recommended)',
      currentModeId: 'bypassPermissions',
      currentModeName: 'Bypass Permissions',
      configOptions: [
        {
          id: 'model',
          category: 'model',
          options: [
            { value: 'default', name: 'Default (recommended)' },
            { value: 'glm-5.2-hs', name: 'GLM 5.2' },
          ],
        },
        {
          id: 'mode',
          category: 'mode',
          options: [
            { value: 'bypassPermissions', name: 'Bypass Permissions' },
          ],
        },
        {
          id: 'effort',
          category: 'thought_level',
          type: 'select',
          currentValue: 'default',
          options: [
            { value: 'default', name: 'Default' },
            { value: 'low', name: 'Low' },
            { value: 'high', name: 'High' },
            { value: 'max', name: 'Max' },
          ],
        },
      ],
    },
  };
  if (parameters.get('attachmentIdentity') === '1') {
    session.events.push(...browserMessageImageFixtures.map((fixture, index) => ({
      id: `browser-user-image-${index + 1}`,
      seq: 6 + index,
      timestamp: `2026-08-04 10:0${index + 2}`,
      kind: 'userTextDelta' as const,
      content: '',
      raw: {
        promptId: `browser-image-prompt-${index + 1}`,
        attachments: [{ name: 'image.png', path: fixture.path, type: 'image/png', size: atob(fixture.dataBase64).length }],
      },
    })));
    session.eventPage = {
      ...session.eventPage!,
      loadedCount: session.events.length,
      total: session.events.length,
      newestSeq: 5 + browserMessageImageFixtures.length,
    };
  }
  return session;
}

function browserCompletedConversationRun(): ConversationRunVm {
  const run = structuredClone(mockErrorBlockedConversationRun);
  run.runId = 'run-052';
  run.runMode = 'direct';
  run.directConfig = { agentType: 'claude-acp' };
  run.agentIdentity = browserAgentIdentity('claude-acp');
  run.runStatus = 'completed';
  run.runOutcome = 'success';
  run.pauseReason = null;
  run.runtimeErrorMessage = null;
  run.worktree = { ...browserCompletedWorktree };
  const selectedLeaf = run.sessionTree.rounds[0]?.nodes[0]?.attempts[0];
  if (selectedLeaf) {
    selectedLeaf.sessionId = 'browser-session-052';
    selectedLeaf.workLocation = { kind: 'worktree', path: browserCompletedWorktree.path, branch: browserCompletedWorktree.branch };
  }
  const attempt = run.sessionTree.rounds[0]?.nodes[0]?.attempts[0];
  if (attempt?.lifecycle) {
    attempt.status = 'completed';
    attempt.outcome = 'success';
    attempt.lifecycle = {
      ...attempt.lifecycle,
      runtime: {
        ...attempt.lifecycle.runtime,
        status: 'completed',
        outcome: 'success',
        pauseReason: null,
        active: false,
        continuable: false,
        phase: 'completed',
      },
      acp: {
        ...attempt.lifecycle.acp,
        liveTurnActivity: 'idle',
        latestTurnStatus: 'completed',
        stopping: false,
      },
      displayStatus: 'success',
      composer: {
        mode: 'normal',
        submitTarget: 'acp-prompt',
        processingKind: 'responding',
        statusKey: null,
        canStop: false,
        lockInput: false,
      },
    };

  }
  return run;
}

const browserPausedWorkflowLocator = {
  projectId: 'default', taskId: 'mock-task', runId: 'run-054',
  roundId: 'round-001', nodeId: 'dev', attemptId: 'attempt-001', branchId: 'root',
} as const;
const browserPausedWorkflowTiming = { startMs: 300, completeMs: 5_000 };
let browserFailedWorkflow: ConversationRunVm | null = null;

function browserFailedWorkflowFixture(): ConversationRunVm {
  if (browserFailedWorkflow) return browserFailedWorkflow;
  const run = structuredClone(browserPausedWorkflowFixture().run);
  run.runId = 'run-056';
  run.runStatus = 'completed';
  run.runOutcome = 'failure';
  run.pauseReason = null;
  run.resumable = false;
  run.runtimeError = null;
  run.runtimeErrorMessage = null;
  const display = { code: 'failure', tone: 'danger', icon: 'x', terminal: true, resumable: false, blockingError: false } as const;
  const round = run.sessionTree.rounds[0];
  const node = round.nodes[0];
  const first = node.attempts[0];
  first.status = 'completed';
  first.outcome = 'failure';
  first.current = false;
  first.runtimeDisplay = display;
  first.sessionId = 'browser-session-056-attempt-001';
  if (first.lifecycle) {
    first.lifecycle.runtime = { ...first.lifecycle.runtime, status: 'completed', outcome: 'failure', pauseReason: null, resumable: false, continuable: false, current: false, active: false, phase: 'terminal' };
    first.lifecycle.displayStatus = 'failure';
    first.lifecycle.runtimeDisplay = display;
    first.lifecycle.continueKind = null;
    first.lifecycle.acp = { ...first.lifecycle.acp, liveTurnActivity: 'idle', latestTurnStatus: 'completed', turnError: null, stopReason: 'end_turn' };
    first.lifecycle.composer = { ...first.lifecycle.composer, lockInput: false, canStop: false };
  }
  const second = structuredClone(first);
  second.attemptId = 'attempt-002';
  second.pathLabel = `${second.nodeId}/${second.attemptId}`;
  second.current = true;
  second.sessionId = 'browser-session-056-attempt-002';
  if (second.lifecycle) second.lifecycle.runtime.current = true;
  node.attempts.push(second);
  node.status = round.status = 'completed';
  node.runtimeDisplay = round.runtimeDisplay = display;
  const graph = run.workflowGraph.nodes[0];
  graph.status = 'completed';
  graph.outcome = 'failure';
  graph.attemptId = second.attemptId;
  graph.runtimeDisplay = display;
  graph.retryable = true;
  graph.attempts = node.attempts.map((attempt, index) => ({
    attemptId: attempt.attemptId, sequence: index + 1, status: attempt.status, outcome: attempt.outcome,
    runtimeDisplay: display, current: attempt.current, retryable: true,
  }));
  run.sessionTree.selectedSessionKey = `${second.roundId}/${second.nodeId}/${second.attemptId}`;
  browserFailedWorkflow = run;
  return run;
}
const browserAcpSessionListeners = new Set<(event: AcpSessionUpdatedEventVm) => void>();
let browserPausedWorkflow: { run: ConversationRunVm; session: AcpSessionVm } | null = null;

function browserPausedWorkflowFixture() {
  if (browserPausedWorkflow) return browserPausedWorkflow;
  const run = structuredClone(mockErrorBlockedConversationRun);
  run.runId = browserPausedWorkflowLocator.runId;
  run.pauseReason = 'runtime-abnormal';
  run.resumable = true;
  run.runtimeError = {
    code: { domain: 'internal', code: 'internal.unknown' },
    domain: 'internal', recovery: 'manual', diagnostic: 'Previous Workflow provider failure',
  };
  run.runtimeErrorMessage = run.runtimeError.diagnostic;
  const round = run.sessionTree.rounds[0];
  const node = round.nodes[0];
  const attempt = node.attempts[0];
  const lifecycle = attempt.lifecycle!;
  const turnError = { ...run.runtimeError, diagnostic: 'Current ACP turn failed' };
  lifecycle.runtime = { ...lifecycle.runtime, pauseReason: run.pauseReason, resumable: true, continuable: true, revision: 1 };
  lifecycle.control = { mode: 'non-runtime-controlled', transitionCause: 'runtime-interrupted' };
  lifecycle.acp = {
    sessionAvailability: 'established', liveTurnActivity: 'idle', latestTurnStatus: 'failed', stopping: false,
    revision: 1, turnId: 'browser-turn-054-failed', operationId: 'browser-operation-054-failed',
    promptEventId: 'browser-prompt-054-failed', turnError,
  };
  lifecycle.displayStatus = 'runtime-abnormal';
  lifecycle.runtimeDisplay = {
    code: 'runtime-abnormal', tone: 'danger', icon: 'pause', terminal: false,
    resumable: true, reasonCode: 'runtime-abnormal', blockingError: false,
  };
  lifecycle.continueKind = 'continue-current-attempt';
  lifecycle.composer = { mode: 'normal', submitTarget: 'acp-prompt', processingKind: 'responding', canStop: false, lockInput: false };
  round.runtimeDisplay = node.runtimeDisplay = attempt.runtimeDisplay = lifecycle.runtimeDisplay;
  run.workflowGraph.nodes[0].runtimeDisplay = lifecycle.runtimeDisplay;
  run.workflowGraph.nodes[0].roundId = browserPausedWorkflowLocator.roundId;
  run.workflowGraph.nodes[0].nodeId = browserPausedWorkflowLocator.nodeId;
  run.workflowGraph.nodes[0].retryable = true;
  attempt.sessionId = 'browser-session-054';
  attempt.sessionEstablished = true;
  const session: AcpSessionVm = {
    ...structuredClone(mockErrorBlockedConversationSession),
    sessionId: attempt.sessionId, roundId: attempt.roundId, nodeId: attempt.nodeId, attemptId: attempt.attemptId,
    status: 'failed', stopReason: 'error', turnError,
    events: [
      { id: 'browser-prompt-054-failed', seq: 1, timestamp: '2026-08-04 10:00', kind: 'userTextDelta', content: 'Review the workspace configuration.', raw: { source: 'goldBandPrompt', promptId: 'browser-prompt-054-failed' } },
      { id: 'browser-message-054', seq: 2, timestamp: '2026-08-04 10:01', kind: 'textDelta', content: 'The configuration review started before the Workflow paused.', raw: {} },
    ],
    eventPage: { loadedCount: 2, total: 2, oldestSeq: 1, newestSeq: 2, hasOlder: false, hasNewer: false },
    diagnostics: { rawFrameCount: 0, eventCount: 2, errorCount: 1, lastError: turnError.diagnostic, lastErrorTimestamp: '2026-08-04 10:01' },
  };
  browserPausedWorkflow = { run, session };
  return browserPausedWorkflow;
}

function isBrowserPausedWorkflow(projectId: string | null | undefined, taskId: string, runId: string) {
  return projectId === browserPausedWorkflowLocator.projectId
    && taskId === browserPausedWorkflowLocator.taskId && runId === browserPausedWorkflowLocator.runId;
}

function isBrowserPausedWorkflowSession(
  projectId: string | null | undefined, taskId: string, runId: string,
  roundId: string, nodeId: string, attemptId: string,
  outerNodeId?: string | null, outerAttemptId?: string | null,
) {
  return isBrowserPausedWorkflow(projectId, taskId, runId)
    && roundId === browserPausedWorkflowLocator.roundId && nodeId === browserPausedWorkflowLocator.nodeId
    && attemptId === browserPausedWorkflowLocator.attemptId && !outerNodeId && !outerAttemptId;
}

function submitBrowserPausedWorkflowPrompt(input: import('../types').ConversationPromptInput, promptId?: string | null) {
  const { run, session } = browserPausedWorkflowFixture();
  const attempt = run.sessionTree.rounds[0].nodes[0].attempts[0];
  const lifecycle = attempt.lifecycle!;
  if (lifecycle.acp.liveTurnActivity !== 'idle') return { kind: 'rejected' };
  const pausedDisplay = lifecycle.runtimeDisplay;
  const turnId = `browser-turn-${crypto.randomUUID()}`;
  const operationId = `browser-operation-${crypto.randomUUID()}`;
  const promptEventId = promptId ?? `browser-prompt-${crypto.randomUUID()}`;
  const appendEvent = (event: Omit<AcpSessionVm['events'][number], 'seq' | 'timestamp'>) => {
    const seq = (session.eventPage.newestSeq ?? 0) + 1;
    const timestamp = new Date().toISOString();
    session.events = [...session.events, { ...event, seq, timestamp }].slice(-40);
    session.sessionUpdatedAt = timestamp;
    session.eventPage = { loadedCount: session.events.length, total: session.events.length, oldestSeq: session.events[0].seq, newestSeq: seq, hasOlder: false, hasNewer: false };
    session.diagnostics.eventCount = session.events.length;
  };
  const publish = () => {
    const active = lifecycle.acp.liveTurnActivity !== 'idle';
    lifecycle.displayStatus = active ? 'running' : 'paused';
    lifecycle.runtimeDisplay = active
      ? { ...pausedDisplay, code: 'running', tone: 'running', icon: 'dot', resumable: false }
      : pausedDisplay;
    attempt.status = lifecycle.displayStatus;
    attempt.runtimeDisplay = lifecycle.runtimeDisplay;
    run.activeSessions = active ? [{ ...attempt }] : [];
    for (const listener of browserAcpSessionListeners) {
      listener(structuredClone({ ...browserPausedWorkflowLocator, taskUuid: run.taskUuid, session, lifecycle }));
    }
  };
  lifecycle.control.transitionCause = 'manual-follow-up';
  lifecycle.acp = {
    ...lifecycle.acp, revision: (lifecycle.acp.revision ?? 0) + 1,
    turnId, operationId, promptEventId, liveTurnActivity: 'accepted', latestTurnStatus: 'none', turnError: null, stopReason: null,
  };
  lifecycle.composer = { ...lifecycle.composer, mode: 'submitting', processingKind: 'sending', canStop: true, lockInput: true };
  session.status = 'pending';
  session.stopReason = null;
  session.turnError = null;
  session.diagnostics.lastError = null;
  session.diagnostics.lastErrorTimestamp = null;
  appendEvent({ id: promptEventId, kind: 'userTextDelta', content: input.displayText, raw: { source: 'goldBandPrompt', promptId: promptEventId, turnId, quotes: input.quotes } });
  publish();
  setTimeout(() => {
    lifecycle.acp = { ...lifecycle.acp, revision: lifecycle.acp.revision! + 1, liveTurnActivity: 'running' };
    lifecycle.composer = { ...lifecycle.composer, processingKind: 'responding' };
    session.status = 'running';
    publish();
  }, browserPausedWorkflowTiming.startMs);
  setTimeout(() => {
    lifecycle.acp = { ...lifecycle.acp, revision: lifecycle.acp.revision! + 1, liveTurnActivity: 'idle', latestTurnStatus: 'completed', stopReason: 'end_turn' };
    lifecycle.composer = { ...lifecycle.composer, mode: 'normal', canStop: false, lockInput: false };
    session.status = 'completed';
    session.stopReason = 'end_turn';
    appendEvent({ id: `${turnId}-reply`, kind: 'textDelta', content: 'The manual follow-up is complete. The Workflow remains paused.', status: 'completed', raw: { turnId } });
    publish();
  }, browserPausedWorkflowTiming.completeMs);
  return structuredClone({ kind: 'acp-session-started', session, lifecycle, turnId, operationId, revision: lifecycle.acp.revision });
}

const browserQueuedPromptDrafts = [
  {
    id: 'browser-queued-1',
    content: '完成当前修改后，补充对应的回归测试。',
    quotes: [],
    attachmentPaths: ['C:/browser/mock.png'],
    createdAt: '2026-08-07T08:00:00Z',
  },
  {
    id: 'browser-queued-2',
    content: '检查深色主题下的输入区层级。',
    quotes: [
      { id: 'browser-quote-1', source: { kind: 'agentMessage' as const, messageKey: 'browser-message-1' }, text: '第一段引用' },
      { id: 'browser-quote-2', source: { kind: 'agentMessage' as const, messageKey: 'browser-message-2' }, text: '第二段引用' },
    ],
    attachmentPaths: [],
    createdAt: '2026-08-07T08:00:01Z',
    role: { profileId: 'pf-dev', name: '开发', content: '完整角色定义' },
  },
  {
    id: 'browser-queued-3',
    content: '把关键设计决策同步到产品文档。',
    quotes: [],
    attachmentPaths: [],
    workspaceFiles: [{ kind: 'workspace' as const, projectId: 'default', relativePath: 'docs/design.md' }],
    createdAt: '2026-08-07T08:00:02Z',
  },
  {
    id: 'browser-queued-4',
    content: '验证停止后队列仍然可编辑和删除。',
    quotes: [],
    attachmentPaths: [],
    createdAt: '2026-08-07T08:00:03Z',
  },
  {
    id: 'browser-queued-5',
    content: '最后整理本轮变更摘要。',
    quotes: [],
    attachmentPaths: [],
    createdAt: '2026-08-07T08:00:04Z',
  },
];

/// Browser-demo queue state, mutable through the mock mode/clear/send-now
/// commands so the queue controls can be exercised without a desktop backend.
let browserQueuedPromptQueueMode: 'auto' | 'manual' = 'auto';
let browserQueuedPromptSuspended = false;
const browserRemovedQueuedPromptIds: string[] = [];
const browserQueuedEdits = new Map<string, number>();
let browserQueuedPromptRevision = 5;

/// Browser-demo composer drafts per conversation task, mirroring the desktop
/// box: newest first, capped, never dispatched.
const BROWSER_COMPOSER_DRAFT_LIMIT = 20;
const BROWSER_COMPOSER_DRAFT_PREVIEW_CHARS = 280;
const browserComposerDrafts = new Map<string, { revision: number; items: (ConversationQueuedPromptDraftVm & { id: string; createdAt: string })[] }>();
let browserComposerDraftSequence = 0;
// Browser demo data only. Desktop preview and validation are both owned by Rust.
let browserCommitSourceMarkerEnabled = false;
const browserCommitTrailer = 'Submitted-via: Maling';
function browserCommitPreview(projectId: string, workspacePath: string | null | undefined, subject: string, body: string | null): import('../types').GitCommitMessagePreviewVm {
  const title = subject.trim();
  if (!title || /[\r\n]/.test(title)) throw { code: 'git.invalid-commit-subject', params: {} };
  if (!browserCommitSourceMarkerEnabled) return { commitSourceMarkerEnabled: false, stagedRevision: null, message: [title, body?.trim()].filter(Boolean).join('\n\n') + '\n' };
  const lines = (body ?? '').replaceAll('\r\n', '\n').split('\n');
  const companyHeader = /^--story=\[.+?\] \S/.test(title) && /^[a-z]+(?:\(.+?\))?!?: \S/.test(lines[0]) && lines[1] === '#AI COMMIT#';
  const marker = /^Submitted-via:\s*Maling\s*$/i;
  while (lines.length && (!lines.at(-1)?.trim() || marker.test(lines.at(-1)!))) lines.pop();
  let start = lines.length;
  while (start > 0 && lines[start - 1].trim()) start--;
  const footer = lines.slice(start);
  const trailers = footer.length > 0 && footer.every((line, i) => /^[\w-]+:/.test(line) || (i > 0 && /^[ \t]/.test(line)));
  const content = trailers ? [...lines.slice(0, start), ...footer.filter((line) => !marker.test(line))] : lines;
  const message = title + (content.length ? (companyHeader ? '\n' : '\n\n') + content.join('\n') : '') + (trailers ? '\n' : '\n\n') + browserCommitTrailer + '\n';
  const stagedRevision = JSON.stringify([projectId, workspacePath ?? '/preview/gold-band', browserGitStagePreviewApplied]);
  return { commitSourceMarkerEnabled: true, stagedRevision, message };
}

let browserPromptQueueSettings: PromptQueueSettingsVm = { confirmInterrupt: true };

function browserComposerDraftBox(projectId: string | null | undefined, taskId: string) {
  const key = JSON.stringify([projectId ?? 'default', taskId]);
  let box = browserComposerDrafts.get(key);
  if (!box) {
    box = { revision: 0, items: [] };
    browserComposerDrafts.set(key, box);
  }
  return box;
}

function browserComposerDraftBoxVm(projectId: string | null | undefined, taskId: string): ConversationComposerDraftBoxVm {
  const box = browserComposerDraftBox(projectId, taskId);
  return {
    revision: box.revision,
    maxItems: BROWSER_COMPOSER_DRAFT_LIMIT,
    items: box.items.map((draft) => ({
      id: draft.id,
      contentPreview: Array.from(draft.content.slice(0, BROWSER_COMPOSER_DRAFT_PREVIEW_CHARS * 2))
        .slice(0, BROWSER_COMPOSER_DRAFT_PREVIEW_CHARS).join(''),
      attachmentCount: draft.attachmentPaths.length,
      quoteCount: draft.quotes.length,
      workspaceFileCount: draft.workspaceFiles?.length ?? 0,
      ...(draft.role ? { roleName: draft.role.name } : {}),
      createdAt: draft.createdAt,
    })),
  };
}

/// Queue mutations must return a fresh lifecycle projection, exactly like the
/// desktop backend does, or the UI cannot converge on the new queue state.
function browserQueuedPromptQueueLifecycle(): ConversationAttemptLifecycleVm | null {
  return browserQueuedConversationRun().sessionTree.rounds[0]?.nodes[0]?.attempts[0]?.lifecycle ?? null;
}

function browserQueuedConversationRun(): ConversationRunVm {
  const run = browserCompletedConversationRun();
  run.runId = 'run-053';
  run.runStatus = 'running';
  run.runOutcome = null;
  const attempt = run.sessionTree.rounds[0]?.nodes[0]?.attempts[0];
  if (attempt?.lifecycle) {
    attempt.sessionId = 'browser-session-053';
    attempt.status = 'running';
    attempt.outcome = null;
    attempt.lifecycle = {
      ...attempt.lifecycle,
      runtime: {
        ...attempt.lifecycle.runtime,
        status: 'running',
        outcome: null,
        active: true,
        current: true,
        continuable: false,
        phase: 'provider-running',
      },
      acp: {
        ...attempt.lifecycle.acp,
        liveTurnActivity: 'running',
        latestTurnStatus: 'none',
        stopping: false,
      },
      displayStatus: 'running',
      composer: {
        mode: 'runtime-active',
        submitTarget: 'queue-prompt',
        processingKind: 'responding',
        statusKey: null,
        canStop: true,
        lockInput: false,
      },
      promptQueue: {
        revision: browserQueuedPromptRevision,
        maxItems: 10,
        dispatchMode: browserQueuedPromptQueueMode,
        autoDispatchSuspended: browserQueuedPromptSuspended,
        suspensionReason: browserQueuedPromptSuspended ? 'stopped' : null,
        storageError: false,
        items: [
          ...browserQueuedPromptDrafts
            .filter((item) => browserRemovedQueuedPromptIds.indexOf(item.id) < 0)
            .map((item) => ({
              id: item.id,
              state: browserQueuedEdits.has(item.id) ? 'editing' as const : 'queued' as const,
              contentPreview: Array.from(item.content.slice(0, BROWSER_COMPOSER_DRAFT_PREVIEW_CHARS * 2))
                .slice(0, BROWSER_COMPOSER_DRAFT_PREVIEW_CHARS).join(''),
              attachmentCount: item.attachmentPaths.length,
              quoteCount: item.quotes.length,
              workspaceFileCount: item.workspaceFiles?.length ?? 0,
              ...('role' in item && item.role ? { roleName: item.role.name } : {}),
              createdAt: item.createdAt,
            })),
        ],
      },
    };
  }
  return run;
}

const browserTurnFileChangeSet = {
  id: 'browser-change-set-052',
  turnId: 'browser-turn-052',
  promptEventId: 'browser-prompt-052',
  branchId: 'root',
  status: 'finalized' as const,
  startedAt: '2026-08-04 10:00',
  finishedAt: '2026-08-04 10:01',
  summary: {
    fileCount: 5,
    addedFiles: 2,
    modifiedFiles: 2,
    deletedFiles: 1,
    addedLines: 18,
    deletedLines: 5,
  },
  changes: [
    {
      id: 'browser-added-readme',
      changeKind: 'added' as const,
      logicalPath: '/default/docs/workspace-notes.md',
      text: true,
      addedLines: 4,
      deletedLines: 0,
    },
    {
      id: 'browser-modified-config',
      changeKind: 'modified' as const,
      logicalPath: '/default/src/config.json',
      text: true,
      addedLines: 4,
      deletedLines: 2,
    },
    {
      id: 'browser-modified-settings-1',
      changeKind: 'modified' as const,
      logicalPath: '/default/src/settings/workspace.ts',
      text: true,
      addedLines: 2,
      deletedLines: 1,
    },
    {
      id: 'browser-modified-settings-2',
      changeKind: 'modified' as const,
      logicalPath: '/default/src/settings/workspace.ts',
      text: true,
      addedLines: 5,
      deletedLines: 1,
    },
    {
      id: 'browser-added-outside',
      changeKind: 'added' as const,
      logicalPath: '/tmp/gold-band-scratch/generated/fixtures/outside-notes.txt',
      text: true,
      addedLines: 3,
      deletedLines: 0,
    },
    {
      id: 'browser-deleted-legacy',
      changeKind: 'deleted' as const,
      logicalPath: '/default/src/legacy-config.json',
      text: true,
      addedLines: 0,
      deletedLines: 1,
    },
  ],
  attachments: [
    {
      id: 'browser-turn-attachment-report',
      relativePath: 'report.md',
      name: 'report.md',
      byteLength: 62,
    },
    {
      id: 'browser-turn-attachment-summary',
      relativePath: 'summary.txt',
      name: 'summary.txt',
      byteLength: 28,
    },
  ],
  limitationCodes: [],
  workspaceRoot: '/default',
};

const browserWorkspaceRoot = '/default';
const BROWSER_TYPESCRIPT_FIXTURE = [
  '// Demo: every token class of the code palette',
  'import { readFile } from "node:fs/promises";',
  '',
  'export interface Options {',
  '  retries: number;',
  '  verbose?: boolean;',
  '}',
  '',
  '/** Reads a file with retries. */',
  'export async function readWithRetries(path: string, options: Options = { retries: 3 }): Promise<string> {',
  '  const pattern = /\\.(ts|tsx)$/u;',
  '  for (let attempt = 0; attempt < options.retries; attempt += 1) {',
  '    try {',
  '      return await readFile(path, { encoding: "utf8" });',
  '    } catch (error) {',
  '      if (attempt === options.retries - 1 || !(error instanceof Error)) throw error;',
  '      console.warn(`retrying ${path}: ${error.message}`);',
  '    }',
  '  }',
  '  return "";',
  '}',
  '',
].join('\n');
const browserWorkspaceFiles = new Map<string, string>([
  ['/default/README.md', '# Gold Band\n\n右侧工作区文件预览。\n'],
  ['/default/src/main.rs', 'fn main() {\n    println!("Gold Band");\n}\n'],
  ['/default/src/config.json', '{\n  "workspace": "default"\n}\n'],
  ['/default/assets/logo.svg', '<svg xmlns="http://www.w3.org/2000/svg" width="240" height="120"><rect width="240" height="120" rx="24" fill="#b9922e"/><text x="120" y="70" text-anchor="middle" fill="#18140a" font-size="24">Gold Band</text></svg>'],
  ['/browser-attempt/attachments/report.md', '# Turn report\n\nThis attachment is editable in the workspace.\n'],
  ['/browser-attempt/attachments/summary.txt', 'Browser attachment summary.\n'],
  ['/default/src/app.ts', BROWSER_TYPESCRIPT_FIXTURE],
  ['/default/src/data/sales.csv', 'region,units,active\nnorth,1200,true\nsouth,2.5,false\n"west, coastal",42,true\n'],
  ['/default/src/data/notes.md', '# Notes\n\n- [x] shipped\n- [ ] follow up\n\n```ts\nconst answer: string = "hi";\nif (answer) { call(1); }\n```\n'],
  ['/default/src/data/gbk-demo.txt', 'GBK legacy text is decoded by the Rust service in the desktop app.\n'],
]);

/** Exercises every palette token class so the editor colours can be compared with chat code blocks. */
const browserFileRevisions = new Map<string, number>();
const browserWorkspaceFileListeners = new Set<(event: WorkspaceFileChangedEventVm) => void>();
const browserExternalFileGrants = new Map<string, { canonicalPath: string; expiresAtMs: number }>();
let browserExternalGrantRevision = 0;
// multica 连接地址覆盖（浏览器桩）：与 desktop 的 desktop_multica_base_url/_app_url 死字段对应，
// null = 使用渠道编译期默认。保存后 getMulticaSettings 回显，模拟弹窗重开时的字段预填。
let browserMulticaAddressOverride: { baseUrl: string; appUrl: string } | null = null;

function normalizeBrowserWindowsFilePathname(path: string) {
  return path.replace(/^\/(?=[A-Za-z]:[\\/])/u, '');
}

function issueBrowserExternalFileGrant(canonicalPath: string) {
  browserExternalGrantRevision += 1;
  const token = `browser-external:${browserExternalGrantRevision}:${canonicalPath}`;
  const expiresAtMs = Date.now() + 30 * 60_000;
  browserExternalFileGrants.set(token, { canonicalPath, expiresAtMs });
  return {
    token,
    permissions: ['read', 'write'] as Array<'read' | 'write'>,
    expiresAtMs: String(expiresAtMs),
  };
}

function browserExternalGrantValid(token: string | null | undefined, canonicalPath: string) {
  if (!token) return false;
  const grant = browserExternalFileGrants.get(token);
  return Boolean(grant && grant.canonicalPath === canonicalPath && grant.expiresAtMs > Date.now());
}

function browserFileRevision(path: string, content: string): FileRevisionVm {
  const revision = browserFileRevisions.get(path) ?? 0;
  return {
    byteLength: new TextEncoder().encode(content).byteLength,
    modifiedAtNs: String(revision),
    contentHash: `browser-${revision}-${content.length}`,
  };
}

function browserRelativePath(path: string) {
  return path.startsWith(`${browserWorkspaceRoot}/`) ? path.slice(browserWorkspaceRoot.length + 1) : null;
}

// Empty folders cannot be derived from file paths, so they are tracked
// explicitly; folders that contain files stay implied by those paths.
const browserWorkspaceDirectories = new Set<string>();
const browserWorkspaceTrash = new Map<string, { path: string; files: [string, string][]; directories: string[] }>();

function browserWorkspacePath(relativePath: string) {
  return relativePath ? `${browserWorkspaceRoot}/${relativePath}` : browserWorkspaceRoot;
}

function browserWorkspaceEntryExists(path: string) {
  const prefix = `${path}/`;
  return browserWorkspaceFiles.has(path)
    || browserWorkspaceDirectories.has(path)
    || [...browserWorkspaceFiles.keys(), ...browserWorkspaceDirectories].some((candidate) => candidate.startsWith(prefix));
}

function browserWorkspaceEntry(path: string): import('../types').WorkspaceDirectoryEntryVm {
  const parent = path.slice(0, path.lastIndexOf('/'));
  const name = path.slice(path.lastIndexOf('/') + 1);
  const entry = browserDirectoryEntries(browserRelativePath(parent) ?? '').find((candidate) => candidate.name === name);
  if (!entry) throw { code: 'workspace-file.not-found', params: { path } };
  return entry;
}

function browserEntryNameError(name: string) {
  if (!name.trim()) return 'empty';
  if (name !== name.trim()) return 'surrounding-whitespace';
  if (name === '.' || name === '..') return 'reserved';
  return /[/\\]/u.test(name) || name.includes('\u0000') ? 'invalid-character' : null;
}

function browserTakeEntry(path: string) {
  const prefix = `${path}/`;
  const files = [...browserWorkspaceFiles.entries()].filter(([candidate]) => candidate === path || candidate.startsWith(prefix));
  const directories = [...browserWorkspaceDirectories].filter((candidate) => candidate === path || candidate.startsWith(prefix));
  for (const [candidate] of files) browserWorkspaceFiles.delete(candidate);
  for (const candidate of directories) browserWorkspaceDirectories.delete(candidate);
  return { files, directories };
}

function browserDirectoryEntries(relativePath: string) {
  const directory = relativePath ? `${browserWorkspaceRoot}/${relativePath}` : browserWorkspaceRoot;
  const prefix = `${directory}/`;
  const seen = new Set<string>();
  const entries: import('../types').WorkspaceDirectoryEntryVm[] = [];
  for (const path of browserWorkspaceDirectories) {
    if (!path.startsWith(prefix)) continue;
    const [name, ...rest] = path.slice(prefix.length).split('/');
    if (rest.length > 0 || seen.has(name)) continue;
    const hasChildren = [...browserWorkspaceFiles.keys(), ...browserWorkspaceDirectories].some((candidate) => candidate.startsWith(`${path}/`));
    if (hasChildren) continue;
    seen.add(name);
    entries.push({
      name,
      relativePath: browserRelativePath(path) ?? name,
      canonicalPath: path,
      kind: 'directory',
      hasChildren: false,
      byteLength: null,
      modifiedAtNs: null,
    });
  }
  for (const [path, content] of browserWorkspaceFiles) {
    if (!path.startsWith(prefix)) continue;
    const remainder = path.slice(prefix.length);
    const [name, ...rest] = remainder.split('/');
    if (seen.has(name)) continue;
    seen.add(name);
    const childPath = `${prefix}${name}`;
    const childRelativePath = browserRelativePath(childPath) ?? name;
    const directoryEntry = rest.length > 0;
    entries.push({
      name,
      relativePath: childRelativePath,
      canonicalPath: childPath,
      kind: directoryEntry ? 'directory' : 'file',
      hasChildren: directoryEntry,
      byteLength: directoryEntry ? null : new TextEncoder().encode(content).byteLength,
      modifiedAtNs: directoryEntry ? null : String(browserFileRevisions.get(path) ?? 0),
    });
  }
  return entries.sort((left, right) => Number(left.kind !== 'directory') - Number(right.kind !== 'directory') || left.name.localeCompare(right.name));
}

function browserSvgDataUrl(content: string) {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(content)}`;
}

function browserExecutionPlan(projectId: string, taskId: string, taskUuid: string, runId: string): import('../types').ExecutionPlanViewVm {
  const workflow = {
    version: '0.1',
    id: 'preview',
    entry: 'worker',
    control: {},
    nodes: [{ id: 'worker', type: 'worker' as const, provider: 'claude-acp', profile: null, goal: 'preview' }],
    edges: [{ from: 'worker', to: '$end', on: 'success' as const }],
  };
  return {
    projectId,
    taskId,
    taskUuid,
    runId,
    runMode: 'auto',
    runStatus: 'running',
    planRevision: 1,
    authoringRevision: 1,
    executionRevision: 1,
    currentEditable: true,
    diverged: false,
    currentRound: 'round-001',
    currentNode: 'worker',
    currentAttempt: 'attempt-001',
    currentWorkflow: workflow,
    currentModelBindings: { definitionRevision: '', bindingRevision: 0, bindings: [] },
    currentAutoConfig: {
      agentStrategy: 'fixed',
      agentType: 'claude-acp',
      autoAccept: false,
    },
    nextWorkflow: workflow,
    nextModelBindings: { definitionRevision: '', bindingRevision: 0, bindings: [] },
    nextAutoConfig: {
      agentStrategy: 'fixed',
      agentType: 'claude-acp',
      autoAccept: false,
    },
  };
}

let browserServerConnections: ServerConnectionVm[] = [];
function getBrowserConnections() {
  return browserServerConnections;
}
function browserConnectionRef(connectionId: string): ConnectionRefVm {
  const row = getBrowserConnections().find(connection => connection.id === connectionId);
  if (!row) throw new Error(`connection.not-found: ${connectionId}`);
  const { id, name, host, port, username, authMethod, env, jumpRef } = row;
  return { id, name, host, port, username, authMethod, env, jumpRef };
}
function setBrowserConnections(next: ServerConnectionVm[]) {
  browserServerConnections = next;
}
let browserRecentConnections: RecentConnectionVm[] = [];
let browserTerminalSessions: TerminalSessionVm[] = [];
const browserTerminalSessionMap = new Map<string, TerminalSessionVm>();
const browserTerminalEventListeners = new Set<(event: TerminalEventVm) => void>();
function emitBrowserTerminalEvent(event: TerminalEventVm) {
  browserTerminalEventListeners.forEach((listener) => listener(event));
}

// Keep preview observations separate from the shared immutable test fixtures.
let previewAgentRegistry = mockAgentRegistry;
function previewAgentSnapshot(): AgentRegistryVm {
  const observationRevision = previewAgentRegistry.observationRevision! + 1;
  previewAgentRegistry = {
    ...previewAgentRegistry, observationRevision,
    agents: previewAgentRegistry.agents.map(agent => ({ ...agent, observationRevision })),
  };
  return previewAgentRegistry;
}

export const browserApi: RuntimeApi = {
  resolveRightWorkspaceFileTarget: async () => { throw { code: 'conversation.workspace-file-project-unavailable', params: {} }; },
  revealRightWorkspaceFile: async () => { throw { code: 'conversation.workspace-file-project-unavailable', params: {} }; },
  reportSourceControlLoad: async () => {},
  reportSourceControlWatch: async () => {},
  readProjectMemory: readBrowserMemory,
  writeProjectMemory: writeBrowserMemory,
  async subscribeScheduledNotifications() {
    return () => {};
  },
  async sendScheduledNativeNotification() {},
  async getScheduledRuntimeSettings() {
    return structuredClone(browserScheduledRuntimeSettings);
  },
  async saveScheduledRuntimeSettings(input) {
    if (input.occurrenceRetentionDays < 1 || input.occurrenceRetentionDays > 3650) {
      throw { code: 'SCHEDULED_VALIDATION_FAILED', params: { field: 'occurrenceRetentionDays', minimum: 1, maximum: 3650, actual: input.occurrenceRetentionDays } };
    }
    browserScheduledRuntimeSettings = {
      ...browserScheduledRuntimeSettings,
      ...input,
      keepAwakeEffective: false,
    };
    return structuredClone(browserScheduledRuntimeSettings);
  },
  async getImSettings() {
    return structuredClone(browserImSettings);
  },
  async startWeComScanAuthorization(sessionId) {
    return browserStartScan('weCom', sessionId);
  },
  async completeWeComScanAuthorization(sessionId) {
    return browserCompleteScan('weCom', sessionId);
  },
  async cancelWeComScanAuthorization(sessionId) {
    browserScanSessions.delete(sessionId);
  },
  async startFeishuScanAuthorization(sessionId, _mode) {
    return browserStartScan('feishu', sessionId);
  },
  async completeFeishuScanAuthorization(sessionId) {
    return browserCompleteScan('feishu', sessionId);
  },
  async cancelFeishuScanAuthorization(sessionId) {
    browserScanSessions.delete(sessionId);
  },
  async setImChannelEnabled(input) {
    const current = browserImSettings.channels.find((channel) => channel.kind === input.kind);
    const credentialConfigured = current?.credentialConfigured === true;
    if (input.enabled && !credentialConfigured) throw { code: 'IM_CREDENTIAL_REQUIRED', params: {} };
    const connection: ImChannelSnapshotVm = {
      kind: input.kind,
      enabled: input.enabled,
      generation: (current?.connection?.generation ?? 0) + 1,
      state: input.enabled ? 'connecting' : 'disabled',
      capabilities: browserImCapabilities[input.kind],
      identity: null,
      binding: null,
      lastConnectedAtMs: null,
      lastErrorCode: null,
    };
    browserImSettings = {
      channels: browserImSettings.channels.map((channel) => channel.kind === input.kind ? {
        ...channel,
        enabled: input.enabled,
        connection,
      } : channel),
    };
    browserImChannelListeners.forEach((listener) => listener(structuredClone(connection)));
    return structuredClone(browserImSettings);
  },
  async saveImNotificationPreferences(input) {
    browserImSettings = {
      channels: browserImSettings.channels.map((channel) => channel.kind === input.kind ? {
        ...channel,
        notifications: structuredClone(input.notifications),
      } : channel),
    };
    return structuredClone(browserImSettings);
  },
  async resetImChannelBinding(input) {
    const current = browserImSettings.channels.find((channel) => channel.kind === input.kind);
    if (!current?.binding) return structuredClone(browserImSettings);
    if (current.connection?.generation !== input.expectedGeneration) throw { code: 'IM_STALE_GENERATION', params: {} };
    browserImSettings = {
      channels: browserImSettings.channels.map((channel) => channel.kind === input.kind ? {
        ...channel,
        binding: null,
        connection: channel.connection ? {
          ...channel.connection,
          generation: channel.connection.generation + 1,
          state: channel.enabled ? 'connecting' : 'disabled',
          binding: null,
          lastErrorCode: null,
        } : null,
      } : channel),
    };
    return structuredClone(browserImSettings);
  },
  async reconnectImChannel(input) {
    const current = browserImSettings.channels.find((channel) => channel.kind === input.kind);
    if (!current?.enabled || !current.credentialConfigured || !current.connection) throw { code: 'IM_CREDENTIAL_REQUIRED', params: {} };
    if (current.connection.generation !== input.expectedGeneration) throw { code: 'IM_STALE_GENERATION', params: {} };
    const connection: ImChannelSnapshotVm = {
      ...current.connection,
      generation: current.connection.generation + 1,
      state: 'connecting',
      lastErrorCode: null,
    };
    current.connection = connection;
    browserImChannelListeners.forEach((listener) => listener(structuredClone(connection)));
    return structuredClone(connection);
  },
  async deleteImChannel(kind) {
    browserImSettings = {
      channels: browserImSettings.channels.map((channel) => channel.kind === kind ? {
        kind,
        enabled: false,
        publicIdentity: '',
        credentialConfigured: false,
        binding: null,
        notifications: defaultImNotifications(),
        connection: null,
      } : channel),
    };
    return {
      settings: structuredClone(browserImSettings),
      operationId: crypto.randomUUID(),
      cleanupStatus: 'complete' as const,
    };
  },
  async subscribeImChannelStateUpdates(listener) {
    browserImChannelListeners.add(listener);
    return () => browserImChannelListeners.delete(listener);
  },
  async subscribeScheduledTaskUpdates(listener) {
    browserScheduledTaskListeners.add(listener);
    return () => browserScheduledTaskListeners.delete(listener);
  },
  async subscribeScheduledOccurrenceUpdates(listener) {
    browserScheduledOccurrenceListeners.add(listener);
    return () => browserScheduledOccurrenceListeners.delete(listener);
  },
  getGitCapability() {
    const versionCapability = browserGitVersionCapabilityPreview();
    if (versionCapability) {
      return Promise.resolve({ ...versionCapability, repoRoot: null, commonDir: null, head: null });
    }
    if (browserGitPushPreview().mode) {
      return Promise.resolve({ status: 'ready', installedVersion: '2.53.0', minimumVersion: '2.36.0', repoRoot: '/preview/gold-band', commonDir: '/preview/gold-band/.git', head: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241' });
    }
    return Promise.resolve({ status: 'repository-required', installedVersion: '2.53.0', minimumVersion: '2.36.0', repoRoot: null, commonDir: null, head: null });
  },
  initializeGitRepository() {
    return Promise.resolve({ status: 'head-required', installedVersion: '2.53.0', minimumVersion: '2.36.0', repoRoot: null, commonDir: null, head: null });
  },
  async getSourceControlBootstrap(projectId, workspacePath) {
    const capability = await browserApi.getGitCapability(projectId);
    const workspaceScopePath = workspacePath && workspacePath !== '/preview/gold-band'
      ? workspacePath
      : null;
    if (capability.status !== 'ready' && capability.status !== 'head-required') {
      return { capability, overview: null, workspaceScopePath };
    }
    const overview = await browserApi.getSourceControlOverview(projectId, workspacePath);
    return { capability, overview, workspaceScopePath };
  },
  async getSourceControlOverview(projectId, workspacePath) {
    const { repository, status } = await browserApi.getSourceControlSnapshot(projectId, workspacePath);
    return { repository, status };
  },
  async getGitDiscardRevision(projectId, workspacePath, path, oldPath) {
    const { repository } = await browserApi.getSourceControlSnapshot(projectId, workspacePath);
    return JSON.stringify([repository.revision, path, oldPath]);
  },
  async getSourceControlStatistics(projectId, workspacePath) {
    return (await browserApi.getSourceControlSnapshot(projectId, workspacePath)).status;
  },
  async getSourceControlRemotes(projectId, workspacePath) {
    return (await browserApi.getSourceControlSnapshot(projectId, workspacePath)).repository.remotes;
  },
  getSourceControlSnapshot(projectId, workspacePath) {
    const resolvedWorkspacePath = workspacePath ?? '/preview/gold-band';
    const preview = browserGitPushPreview();
    const ahead = browserGitPublishedPushes.has(browserGitPublishedKey(projectId, workspacePath, 'origin', preview.remoteBranch)) ? 0 : 2;
    const upstream = preview.upstream ?? (browserGitPublishedPushes.has(browserGitPublishedKey(projectId, workspacePath, 'origin', preview.branch)) ? `origin/${preview.branch}` : null);
    return Promise.resolve({
      catalogRevision: "browser-preview-catalog",
      repository: {
        projectId,
        repoRoot: '/preview/gold-band',
        commonDir: '/preview/gold-band/.git',
        workspacePath: resolvedWorkspacePath,
        headOid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241',
        currentBranch: preview.branch,
        detached: false,
        unborn: false,
        upstream: upstream ? { name: upstream, ahead, behind: 0 } : null,
        remotes: [
          { name: 'origin', fetchUrls: ['https://github.com/example/gold-band.git'], pushUrls: ['https://github.com/example/gold-band.git'] },
          { name: browserGitFailurePreviewRemote, fetchUrls: ['https://github.com/example/gold-band-fork.git'], pushUrls: ['https://github.com/example/gold-band-fork.git'] },
        ],
        remotesRevision: 'browser-preview-remotes-revision',
        lock: { locked: false, owner: null, operation: null },
        revision: 'browser-preview-revision',
        syncRevision: 'browser-preview-sync-revision',
      },
      status: {
        snapshotRevision: 'browser-preview-revision',
        branch: { oid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241', head: preview.branch, upstream, ahead, behind: 0 },
        conflicts: [],
        staged: [
          { path: 'src/git/source_control.rs', oldPath: null, kind: 'added', indexStatus: 'A', worktreeStatus: null, binary: false, submodule: false, addedLines: 420, deletedLines: 0 },
          ...(browserGitStagePreviewApplied ? [{ path: browserGitStagePreviewPath, oldPath: null, kind: 'modified' as const, indexStatus: 'M', worktreeStatus: null, binary: false, submodule: false, addedLines: 34, deletedLines: 8 }] : []),
        ],
        unstaged: browserGitStagePreviewApplied ? [] : [{ path: browserGitStagePreviewPath, oldPath: null, kind: 'modified', indexStatus: null, worktreeStatus: 'M', binary: false, submodule: false, addedLines: 34, deletedLines: 8 }],
        untracked: [{ path: 'docs/source-control-notes.md', oldPath: null, kind: 'untracked', indexStatus: null, worktreeStatus: '?', binary: false, submodule: false, addedLines: null, deletedLines: null }],
        operationInProgress: null,
      },
      refs: [
        { fullName: `refs/heads/${preview.branch}`, shortName: preview.branch, kind: 'local-branch', targetOid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241', peeledOid: null, upstream, ahead, behind: 0, checkedOutWorktreePaths: [resolvedWorkspacePath] },
        { fullName: 'refs/heads/feature/publish-preview', shortName: 'feature/publish-preview', kind: 'local-branch', targetOid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241', peeledOid: null, upstream: null, ahead: 0, behind: 0, checkedOutWorktreePaths: [] },
        { fullName: 'refs/heads/main', shortName: 'main', kind: 'local-branch', targetOid: '8dc4ac2a3fc32f88e2348c0ea6682907c38acc89', peeledOid: null, upstream: 'origin/main', ahead: 0, behind: 0, checkedOutWorktreePaths: [] },
      ],
      worktrees: [{ path: resolvedWorkspacePath, headOid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241', branch: `refs/heads/${preview.branch}`, main: workspacePath == null, detached: false, locked: false, lockReason: null, prunable: false, ownership: 'user', runtimeStatus: null }],
      stashes: [],
    });
  },
  getGitBranchPickerSnapshot(_projectId, workspacePath) {
    const versionCapability = browserGitVersionCapabilityPreview();
    if (versionCapability) {
      return Promise.reject({
        code: `git.${versionCapability.status}`,
        params: {
          installedVersion: versionCapability.installedVersion,
          minimumVersion: versionCapability.minimumVersion,
        },
      });
    }
    const resolvedWorkspacePath = workspacePath ?? '/preview/gold-band';
    const preview = browserGitPushPreview();
    return Promise.resolve({
      workspacePath: resolvedWorkspacePath,
      currentBranch: preview.branch,
      headOid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241',
      revision: 'browser-preview-revision',
      dirtyFileCount: 3,
      operationInProgress: null,
      lock: { locked: false, owner: null, operation: null },
      branches: [
        { name: preview.branch, targetOid: '9e1d4f31c17c9bb7f382e130e8db2ab98cf58241', checkedOutWorktreePaths: [resolvedWorkspacePath] },
        { name: 'main', targetOid: '8dc4ac2a3fc32f88e2348c0ea6682907c38acc89', checkedOutWorktreePaths: [] },
        { name: 'gold-band/conversation/5aa4c2b45fc6', targetOid: '1dc4ac2a3fc32f88e2348c0ea6682907c38acc11', checkedOutWorktreePaths: ['/preview/gold-band/worktrees/5aa4c2b45fc6'] },
      ],
    });
  },
  async changeGitBranch(projectId, workspacePath, input) {
    const snapshot = await browserApi.getGitBranchPickerSnapshot(projectId, workspacePath);
    const name = input.name;
    const targetOid = input.kind === 'create-and-switch'
      ? snapshot.headOid ?? 'browser-preview-head'
      : snapshot.branches.find((branch) => branch.name === name)?.targetOid ?? 'browser-preview-head';
    return {
      ...snapshot,
      currentBranch: name,
      headOid: targetOid,
      revision: `${snapshot.revision}:${name}`,
      branches: snapshot.branches.some((branch) => branch.name === name)
        ? snapshot.branches
        : [...snapshot.branches, { name, targetOid, checkedOutWorktreePaths: [snapshot.workspacePath] }],
    };
  },
  getGitHistory(_projectId, _workspacePath, query) {
    const cursorMatch = query.cursor?.match(/^browser-history:(\d+)$/);
    const offset = cursorMatch ? Number(cursorMatch[1]) : 0;
    const limit = query.limit ?? 300;
    const nextOffset = Math.min(offset + limit, browserGitHistoryCommits.length);
    return Promise.resolve({
      commits: structuredClone(browserGitHistoryCommits.slice(offset, nextOffset)),
      nextCursor: nextOffset < browserGitHistoryCommits.length
        ? `browser-history:${nextOffset}`
        : null,
      revision: 'browser-preview-revision',
    });
  },
  getGitCommitDetail(_projectId, _workspacePath, oid) {
    const commit = browserGitCommit(oid);
    return Promise.resolve({
      commit: structuredClone(commit),
      files: [{
        path: commit.oid === browserGitCommits[0].oid ? 'src/git/source_control.rs' : 'README.md',
        oldPath: null,
        kind: 'modified',
        binary: false,
        addedLines: commit.oid === browserGitCommits[0].oid ? 420 : 12,
        deletedLines: commit.oid === browserGitCommits[0].oid ? 8 : 2,
      }],
    });
  },
  getGitCommitReview(_projectId, _workspacePath, query) {
    const entries = query.selectedOids.map((oid) => {
      const commit = browserGitCommit(oid);
      return {
        beforeOid: commit.parentOids[0] ?? null,
        beforePath: commit.oid === browserGitCommits[0].oid ? 'src/git/source_control.rs' : 'README.md',
        afterOid: commit.oid,
        path: commit.oid === browserGitCommits[0].oid ? 'src/git/source_control.rs' : 'README.md',
      };
    });
    const files = Array.from(new Map(entries.map((entry) => [entry.path, {
      ...entry,
      oldPath: null,
      kind: 'modified' as const,
      binary: null,
      addedLines: null,
      deletedLines: null,
    }])).values());
    return Promise.resolve({
      selectedOids: [...query.selectedOids],
      revision: 'browser-preview-revision',
      files,
      totals: {
        commitCount: query.selectedOids.length,
        fileCount: files.length,
      },
    });
  },
  getGitCommitReviewStatistics(_projectId, _workspacePath, review) {
    return Promise.resolve({ ...review, files: review.files.map(file => ({ ...file, binary: false, addedLines: 4, deletedLines: 2 })) });
  },
  getGitCommitReachability(_projectId, _workspacePath, query) {
    const commit = browserGitCommits.find((candidate) => candidate.oid === query.oid) ?? browserGitCommits[0];
    return Promise.resolve({
      oid: commit.oid,
      containingRefs: structuredClone(commit.refs),
      targetRef: query.targetRef,
      targetOid: browserGitCommits[0].oid,
      targetPath: commit.oid === browserGitCommits[0].oid ? 'tip' as const : 'direct' as const,
      firstMergeOid: null,
      parentOids: [...commit.parentOids],
    });
  },
  async getCommitSourceMarkerSettings() {
    return { commitSourceMarkerEnabled: browserCommitSourceMarkerEnabled };
  },
  async saveCommitSourceMarkerSettings(commitSourceMarkerEnabled) {
    browserCommitSourceMarkerEnabled = commitSourceMarkerEnabled;
    return { commitSourceMarkerEnabled };
  },
  async previewGitCommitMessage(projectId, workspacePath, subject, body) {
    return browserCommitPreview(projectId, workspacePath, subject, body);
  },
  async executeGitMutation(projectId, workspacePath, input) {
    await new Promise((resolve) => setTimeout(resolve, browserGitMutationPreviewDelayMs));
    if (input.kind === 'commit') {
      const preview = browserCommitPreview(projectId, workspacePath, input.subject, input.body ?? null);
      if ((input.expectedMessage ?? null) !== (preview.commitSourceMarkerEnabled ? preview.message : null)) {
        throw { code: 'git.commit-message-changed', params: {} };
      }
      if ((input.expectedStagedRevision ?? null) !== preview.stagedRevision) throw { code: 'git.ref-changed', params: {} };
    }
    if (input.kind === 'stage-paths' && input.paths.includes(browserGitStagePreviewPath)) {
      browserGitStagePreviewApplied = true;
    }
    if (input.kind === 'unstage-paths' && input.paths.includes(browserGitStagePreviewPath)) {
      browserGitStagePreviewApplied = false;
    }
    if (['stage-paths', 'stage-all', 'unstage-paths', 'unstage-all'].includes(input.kind)) {
      const snapshot = await browserApi.getSourceControlSnapshot(projectId, workspacePath);
      return {
        scope: 'workspace',
        status: snapshot.status,
        repositoryRevision: snapshot.repository.revision,
      };
    }
    return { scope: 'repository' };
  },
  async getGitComparison(_projectId, source) {
    const staged = source.kind === 'workspace' && source.area === 'staged';
    const pullRequest = source.kind === 'github-pr';
    if (pullRequest) await new Promise((resolve) => setTimeout(resolve, browserGitHubReadPreviewDelayMs));
    return {
      path: source.path,
      stats: { addedLines: staged ? 3 : pullRequest ? 4 : 2, deletedLines: staged ? 0 : 1 },
      before: { content: 'export const sourceControl = false;\n' },
      after: { content: pullRequest
        ? 'export const sourceControl = true;\nexport const gitHubPullRequests = true;\n'
        : 'export const sourceControl = true;\nexport const gitHub = true;\n' },
      limitationCode: null,
    };
  },
  async prepareGitPush(projectId, workspacePath, input) {
    await new Promise((resolve) => setTimeout(resolve, browserGitMutationPreviewDelayMs));
    const preview = browserGitPushPreview();
    if (preview.mode === 'prepare-error' && !browserGitPushPreparationFailed) {
      browserGitPushPreparationFailed = true;
      throw { code: 'git.push-target-changed', params: {} };
    }
    const snapshot = await browserApi.getSourceControlSnapshot(projectId, workspacePath);
    const source = snapshot.refs.find((ref) => ref.kind === 'local-branch' && ref.shortName === input.branch);
    if (!source) throw { code: 'git.ref-changed', params: {} };
    if (input.kind === 'upstream-sync' && input.branch !== snapshot.repository.currentBranch) {
      throw { code: 'git.push-branch-not-current', params: {} };
    }
    const syncUpstream = input.kind === 'upstream-sync' && Boolean(source.upstream);
    const remote = syncUpstream ? 'origin' : input.remote;
    if (!remote) throw { code: 'git.push-remote-required', params: {} };
    return {
      intent: input,
      target: { branch: input.branch, sourceOid: source.targetOid, remote, remoteBranch: syncUpstream ? preview.remoteBranch : input.branch, setUpstream: !source.upstream },
      expectedRevision: snapshot.repository.syncRevision,
    };
  },
  startGitOperation(projectId, workspacePath, input) {
    const failurePreview = input.kind === 'push' && input.target.remote === browserGitFailurePreviewRemote;
    const operationId = `browser-git-${Date.now().toString(36)}`;
    const queued: GitOperationVm = {
      operationId,
      kind: input.kind,
      repositoryCommonDir: '/preview/gold-band/.git',
      workspacePath,
      status: 'queued',
      cancelable: true,
      startedAt: null,
      completedAt: null,
      error: null,
    };
    const terminal: GitOperationVm = {
      operationId,
      kind: input.kind,
      repositoryCommonDir: '/preview/gold-band/.git',
      workspacePath,
      status: failurePreview ? 'failed' : 'succeeded',
      cancelable: false,
      startedAt: new Date().toISOString(),
      completedAt: new Date().toISOString(),
      error: failurePreview ? {
        code: 'git.authentication-failed',
        params: {
          exitCode: 128,
          reason: "fatal: Authentication failed for 'https://github.com/example/gold-band-fork.git/'\nVerify the account used by the credential helper has write access to this repository.",
        },
      } : null,
    };
    browserGitOperations.set(operationId, queued);
    setTimeout(() => {
      const current = browserGitOperations.get(operationId);
      if (!current || current.status === 'cancelled') return;
      if (input.kind === 'push' && !failurePreview) browserGitPublishedPushes.add(browserGitPublishedKey(projectId, workspacePath, input.target.remote, input.target.remoteBranch));
      browserGitOperations.set(operationId, terminal);
      for (const listener of browserGitOperationListeners) listener(terminal);
    }, browserGitMutationPreviewDelayMs);
    return Promise.resolve(queued);
  },
  getGitOperation(operationId) {
    const operation = browserGitOperations.get(operationId);
    return operation
      ? Promise.resolve(operation)
      : Promise.reject({ code: 'git.operation-not-found', params: { operationId } });
  },
  cancelGitOperation(operationId) {
    const operation = browserGitOperations.get(operationId);
    if (!operation) return Promise.reject({ code: 'git.operation-not-found', params: { operationId } });
    const cancelled = { ...operation, status: 'cancelled' as const, cancelable: false, completedAt: new Date().toISOString() };
    browserGitOperations.set(operationId, cancelled);
    queueMicrotask(() => {
      for (const listener of browserGitOperationListeners) listener(cancelled);
    });
    return Promise.resolve(cancelled);
  },
  startGitStateMonitor(_projectId, _workspacePath) {
    return Promise.resolve();
  },
  stopGitStateMonitor(_projectId, _workspacePath) {
    return Promise.resolve();
  },
  subscribeGitOperationUpdates(listener) {
    browserGitOperationListeners.add(listener);
    return Promise.resolve(() => browserGitOperationListeners.delete(listener));
  },
  subscribeGitStateChanges(listener) {
    browserGitStateListeners.add(listener);
    return Promise.resolve(() => browserGitStateListeners.delete(listener));
  },
  async getGitHubCapability() {
    await new Promise((resolve) => setTimeout(resolve, browserGitHubReadPreviewDelayMs));
    return { status: 'ready' as const, version: 'gh version 2.79.0', host: 'github.com', account: 'gold-band-preview', repository: 'example/gold-band', remote: 'origin', defaultBranch: 'main' };
  },
  startGitHubLogin(_projectId, _workspacePath, host) {
    const operation: GitHubOperationVm = { operationId: `browser-gh-login-${Date.now().toString(36)}`, kind: 'login', host, status: 'succeeded', cancelable: false, startedAt: new Date().toISOString(), completedAt: new Date().toISOString(), error: null, resultUrl: null };
    browserGitHubOperations.set(operation.operationId, operation);
    queueMicrotask(() => {
      for (const listener of browserGitHubOperationListeners) listener(operation);
    });
    return Promise.resolve(operation);
  },
  getGitHubOperation(operationId) {
    const operation = browserGitHubOperations.get(operationId);
    return operation ? Promise.resolve(operation) : Promise.reject({ code: 'github.operation-not-found', params: { operationId } });
  },
  cancelGitHubOperation(operationId) {
    const operation = browserGitHubOperations.get(operationId);
    if (!operation) return Promise.reject({ code: 'github.operation-not-found', params: { operationId } });
    const cancelled = { ...operation, status: 'cancelled' as const, cancelable: false, completedAt: new Date().toISOString() };
    browserGitHubOperations.set(operationId, cancelled);
    queueMicrotask(() => {
      for (const listener of browserGitHubOperationListeners) listener(cancelled);
    });
    return Promise.resolve(cancelled);
  },
  subscribeGitHubOperationUpdates(listener) {
    browserGitHubOperationListeners.add(listener);
    return Promise.resolve(() => browserGitHubOperationListeners.delete(listener));
  },
  preflightGitHubPullRequest(projectId, workspacePath, input) {
    const headPublished = browserGitPushPreview().mode !== 'pr-head' || browserGitPublishedPushes.has(browserGitPublishedKey(projectId, workspacePath, 'origin', input.head));
    return Promise.resolve({ remote: 'origin', head: input.head, base: input.base, aheadBy: 3, headPublished, existingPullRequest: null });
  },
  startGitHubPullRequestCreate(_projectId, _workspacePath, input) {
    const operation: GitHubOperationVm = {
      operationId: `browser-gh-pr-${Date.now().toString(36)}`,
      kind: 'pr-create',
      host: input.host,
      status: 'succeeded',
      cancelable: false,
      startedAt: new Date().toISOString(),
      completedAt: new Date().toISOString(),
      error: null,
      resultUrl: 'https://github.com/example/gold-band/pull/43',
    };
    browserGitHubOperations.set(operation.operationId, operation);
    queueMicrotask(() => {
      for (const listener of browserGitHubOperationListeners) listener(operation);
    });
    return Promise.resolve(operation);
  },
  async listGitHubPullRequests() {
    await new Promise((resolve) => setTimeout(resolve, browserGitHubReadPreviewDelayMs));
    return [{
      number: 42,
      title: 'feat: add source control workspace',
      state: 'OPEN',
      draft: false,
      author: { login: 'gold-band-preview', name: 'Gold Band' },
      headRefName: 'feature/source-control',
      baseRefName: 'main',
      updatedAt: '2026-08-10T12:00:00Z',
      url: 'https://github.com/example/gold-band/pull/42',
      reviewDecision: 'REVIEW_REQUIRED',
      labels: [{ name: 'feature', color: '1d76db' }],
      statusChecks: [{ kind: 'CheckRun', name: 'test', status: 'COMPLETED', conclusion: 'SUCCESS' }],
    }];
  },
  async getGitHubPullRequest(_projectId, _workspacePath, _host, _repository, number) {
    await new Promise((resolve) => setTimeout(resolve, browserGitHubReadPreviewDelayMs));
    return {
      number,
      title: 'feat: add source control workspace',
      state: 'OPEN',
      draft: false,
      author: { login: 'gold-band-preview', name: 'Gold Band' },
      headRefName: 'feature/source-control',
      baseRefName: 'main',
      baseRefOid: '1111111111111111111111111111111111111111',
      headRefOid: '2222222222222222222222222222222222222222',
      updatedAt: '2026-08-10T12:00:00Z',
      url: `https://github.com/example/gold-band/pull/${number}`,
      reviewDecision: 'REVIEW_REQUIRED',
      labels: [{ name: 'feature', color: '1d76db' }],
      statusChecks: [{ kind: 'CheckRun', name: 'test', status: 'COMPLETED', conclusion: 'SUCCESS' }],
      body: '## Summary\n\nAdds the source control workspace and typed Git operations.',
      mergeable: 'MERGEABLE',
      mergeStateStatus: 'CLEAN',
      additions: 320,
      deletions: 18,
      changedFiles: 7,
      files: [{ path: 'src/git/source_control.rs', oldPath: null, kind: 'modified', additions: 240, deletions: 8 }],
      latestReviews: [],
    };
  },
  listGitHubIssues() {
    return Promise.resolve([{
      number: 17,
      title: 'Support repository status refresh events',
      state: 'OPEN',
      author: { login: 'contributor', name: null },
      assignees: [],
      labels: [{ name: 'enhancement', color: 'a2eeef' }],
      updatedAt: '2026-08-09T09:30:00Z',
      url: 'https://github.com/example/gold-band/issues/17',
    }]);
  },
  getGitHubIssue(_projectId, _workspacePath, _host, _repository, number) {
    return Promise.resolve({
      number,
      title: 'Support repository status refresh events',
      state: 'OPEN',
      author: { login: 'contributor', name: null },
      assignees: [],
      labels: [{ name: 'enhancement', color: 'a2eeef' }],
      updatedAt: '2026-08-09T09:30:00Z',
      url: `https://github.com/example/gold-band/issues/${number}`,
      body: 'Refresh source control state when Git metadata changes.',
      milestone: null,
    });
  },
  completeMainWindowClose() {
    return Promise.resolve('window-closed');
  },
  updateAppExitPreparation() {
    return Promise.resolve();
  },
  resolveAppExit() {
    return Promise.resolve();
  },
  takePendingInterventionNavigations() {
    return Promise.resolve([]);
  },
  checkLocalClaude() {
    return Promise.resolve({ found: false, path: null });
  },
  getAppBootstrap() {
    return Promise.resolve(browserPreviewState.getAppBootstrap());
  },
  async getSystemFonts() {
    const queriedFonts = await queryBrowserLocalFonts();
    if (queriedFonts.length > 0) return queriedFonts;
    const detectedFonts = detectBrowserFonts(browserFontCandidates);
    if (detectedFonts.length > 0) return detectedFonts;
    return normalizeFontCatalogFamilies(browserFontCandidates);
  },
  getAgentRegistry() {
    return Promise.resolve(previewAgentSnapshot());
  },
  getPersonalAnalytics() {
    return Promise.resolve(browserPersonalAnalytics);
  },
  syncPersonalAnalytics() {
    return Promise.resolve(browserPersonalAnalytics);
  },
  queryPersonalAnalyticsReport(range: { start?: string | null; end?: string | null }, _agentType?: string, _modelId?: string | null, _thoughtLevelOptionId?: string | null, _thoughtLevelValue?: string | null) {
    return Promise.resolve({
      ...browserPersonalAnalytics.latestReport!,
      range: { start: range.start ?? null, end: range.end ?? null },
    });
  },
  startPersonalAnalyticsInsights(agentType: string, range: { start?: string | null; end?: string | null }, modelId?: string | null, thoughtLevelOptionId?: string | null, thoughtLevelValue?: string | null) {
    return Promise.resolve({
      ...browserInsightOperation,
      agentType,
      modelId: modelId ?? null,
      thoughtLevelOptionId: thoughtLevelOptionId ?? null,
      thoughtLevelValue: thoughtLevelValue ?? null,
      range: { start: range.start ?? null, end: range.end ?? null },
    });
  },
  cancelPersonalAnalyticsInsights(_operationId: string) {
    return Promise.resolve(browserInsightOperation);
  },
  cancelPersonalAnalytics(_operationId: string) {
    return Promise.resolve(browserPersonalAnalytics);
  },
  subscribePersonalAnalyticsUpdates(_listener) {
    return Promise.resolve(() => {});
  },
  getAgentCommandCatalog(agentType, workspacePath, projectId, includeSkills = true) {
    const commands = agentType === 'codex-acp'
      ? [
        { name: 'review', description: 'Review my current changes and find issues' },
        { name: 'review-branch', description: 'Review the code changes against a specific branch', inputHint: 'branch name' },
        { name: 'review-commit', description: 'Review the code changes introduced by a commit', inputHint: 'commit sha' },
        { name: 'init', description: 'Create an AGENTS.md file with instructions for Codex' },
        { name: 'compact', description: 'Summarize the conversation to preserve context' },
        { name: 'logout', description: 'Log out of Codex' },
      ]
      : [
        { name: 'pretext', description: 'Measure and lay out multiline text without DOM reflow' },
        { name: 'deep-research', description: 'Research, verify sources, and synthesize a cited report' },
        { name: 'design-sync', description: 'Push the current React design system to Claude Design', inputHint: 'project hint' },
        { name: 'update-config', description: 'Update Claude Code settings, permissions, hooks, or environment' },
        { name: 'verify', description: 'Run the app and verify that the current change works' },
        { name: 'debug', description: 'Enable debug logging and diagnose an issue', inputHint: 'issue' },
        { name: 'code-review', description: 'Review the current diff for correctness and maintainability', inputHint: 'target' },
        { name: 'simplify', description: 'Simplify and clean up the current changes' },
        { name: 'security-review', description: 'Perform a security review of the pending changes' },
        { name: 'reload-skills', description: 'Reload skills added or changed on disk' },
      ];
    const skillCommands = (agentType === 'codex-acp'
      ? [{ name: 'code-review', description: 'Review code changes' }, { name: 'test-plan', description: 'Plan regression tests' }]
      : commands.filter(command => ['pretext', 'deep-research', 'code-review', 'design-sync'].includes(command.name)))
      .map(item => ({ ...item, skillSource: `./.${agentType === 'codex-acp' ? 'codex' : 'claude'}/skills/${item.name}` }));
    return Promise.resolve({
      agentType,
      projectId: projectId ?? (workspacePath === '/default' ? 'default' : 'browser-preview'),
      updatedAt: localTimestamp(),
      acpCommands: commands.filter(command => !skillCommands.some(skill => skill.name === command.name)),
      skillCommands: includeSkills ? skillCommands : [],
    });
  },
  async probeAgent() { return { status: 'unchanged' }; },
  async cancelAgentProbe() {},
  async startAgentDiagnostics() {},
  createAgent(_agentType: string, _input: ManagedAgentInput) {
    return Promise.resolve(previewAgentSnapshot());
  },
  updateAgent(_agentType: string, _input: ManagedAgentInput) {
    return Promise.resolve(previewAgentSnapshot());
  },
  deleteAgent(_agentType: string) {
    return Promise.resolve(previewAgentSnapshot());
  },
  getAgentBindingUsage(_agentType: string) {
    return Promise.resolve({
      workflowTemplateCount: 0,
      taskCount: 0,
      scheduledTaskCount: 0,
      unknownTaskCount: 0,
      unknownScheduledTaskCount: 0,
    });
  },
  previewAgentCacheRepair(_agentType: string): Promise<{ token: string; paths: string[] }> { return Promise.reject({ code: 'npx-cache.unavailable', params: {} }); },
  repairAgentCache(_agentType: string, _token: string): Promise<{ path: string; errorCode: string | null }[]> { return Promise.reject({ code: 'npx-cache.unavailable', params: {} }); },
  doctorAgent(_agentType: string) {
    return Promise.resolve(previewAgentSnapshot());
  },
  async fetchAgentModelConfig(agentType: string, modelId: string) {
    const agent = previewAgentSnapshot().agents.find((item) => item.agentType === agentType);
    if (!agent || !agent.supportedModels?.some((model) => model.id === modelId)) {
      throw { code: 'acp.model-config-unavailable', params: {} };
    }
    // Browser preview only: the fixture acts as the Agent's returned model catalog.
    const bound = (agent.configOptions ?? []).filter((option) => option.category === 'thought_level' || option.category === 'model_config');
    agent.modelBoundCatalogs = { ...agent.modelBoundCatalogs, [modelId]: bound };
    return agent;
  },
  getTaskList() {
    return Promise.resolve(mockTaskList);
  },
  getProfiles() {
    return Promise.resolve(browserPreviewState.getProfiles());
  },
  getProfile(id: string) {
    return Promise.resolve(browserPreviewState.getProfile(id) ?? browserPreviewState.getProfiles().profiles[0]);
  },
  createProfile(input: ProfileInput) {
    const now = localTimestamp();
    const profile: ProfileVm = { ...input, id: browserProfileId(), scope: 'user', isBuiltIn: false, createdAt: now, updatedAt: now, path: '' };
    return Promise.resolve(browserPreviewState.addProfile(profile));
  },
  importProfilesFromFolder(_folderPath: string, _dynamicTemplate: boolean) {
    return Promise.resolve({ totalScanned: 0, imported: [], failed: [], truncated: false });
  },
  importProfilesFromFiles(_filePaths: string[], _dynamicTemplate: boolean) {
    return Promise.resolve({ totalScanned: 0, imported: [], failed: [], truncated: false });
  },
  updateProfile(id: string, input: ProfileInput) {
    const existing = browserPreviewState.getProfiles().profiles.find((profile) => profile.id === id);
    if (!existing) return browserCommandError('app.unexpected');
    if (existing.isBuiltIn) return browserCommandError('profile.readonly-built-in');
    const profile: ProfileVm = { ...existing, ...input, id, scope: 'user', isBuiltIn: false, createdAt: existing.createdAt, updatedAt: localTimestamp(), path: existing.path };
    return Promise.resolve(browserPreviewState.updateProfile(profile));
  },
  deleteProfile(id: string, force = false) {
    const existing = browserPreviewState.getProfiles().profiles.find((profile) => profile.id === id);
    if (!existing) return browserCommandError('app.unexpected');
    if (existing.isBuiltIn) return browserCommandError('profile.readonly-built-in');
    if (!force && existing.summary.includes('[requires-confirmation]')) {
      return browserCommandError('profile.delete-confirmation-required', {
        templateCount: 1,
        taskCount: 1,
        runCount: 0,
      });
    }
    return Promise.resolve(browserPreviewState.removeProfile(id));
  },
  chooseWorkspace() {
    return Promise.resolve({ ...mockBootstrap, updateBadges: browserPreviewState.getUpdateBadges() });
  },
  selectRecentWorkspace(workspace: string) {
    return Promise.resolve({ ...mockBootstrap, repoRoot: workspace, updateBadges: browserPreviewState.getUpdateBadges() });
  },
  removeRecentWorkspace(workspace: string) {
    const bootstrap = browserPreviewState.getAppBootstrap();
    if (workspace === bootstrap.repoRoot) {
      return browserCommandError('workspace.recent-current-locked', { workspace });
    }
    if (bootstrap.recentWorkspaces.length <= 1) {
      return browserCommandError('workspace.recent-minimum-required', { workspace });
    }
    return Promise.resolve(
      browserPreviewState.setRecentWorkspaces(
        bootstrap.recentWorkspaces.filter((item) => item !== workspace),
      ),
    );
  },
  getTaskDetail(taskId: string) {
    return Promise.resolve({ ...mockTaskDetail, task: mockTaskList.tasks.find((item) => item.id === taskId) ?? mockTaskDetail.task });
  },
  getWorkflow(taskId: string, _projectId?: string | null) {
    return Promise.resolve({ ...mockWorkflow, task: mockTaskList.tasks.find((item) => item.id === taskId) ?? mockWorkflow.task });
  },
  getConversationExecutionPlan(projectId: string, taskId: string, taskUuid: string, runId: string) {
    return Promise.resolve(browserExecutionPlan(projectId, taskId, taskUuid, runId));
  },
  preflightConversationExecutionPlanSave(command: import('@/types').ExecutionPlanSaveCommandVm) {
    const locatorMatches = command.expectedRunStatus === 'running'
      && command.expectedCurrentRound === 'round-001'
      && command.expectedCurrentNode === 'worker'
      && command.expectedCurrentAttempt === 'attempt-001';
    if (!locatorMatches) {
      return Promise.reject({ code: 'conversation.execution-plan.current-locator-conflict' });
    }
    return Promise.resolve({
      planRevision: command.expectedPlanRevision,
      authoringRevision: command.expectedAuthoringRevision,
      executionRevision: 1,
      runStatus: command.expectedRunStatus,
      currentRound: 'round-001',
      currentNode: 'worker',
      currentAttempt: 'attempt-001',
      currentEditable: true,
      diverged: false,
      blocking: [],
      affectedNodeIds: [],
      resumeIdentityRisks: [],
    });
  },
  saveConversationExecutionPlan(command: import('@/types').ExecutionPlanSaveCommandVm) {
    const planRevision = command.target === 'next' ? command.expectedPlanRevision : command.expectedPlanRevision + 1;
    const authoringRevision = command.target === 'current' ? command.expectedAuthoringRevision : command.expectedAuthoringRevision + 1;
    return Promise.resolve({
      operationId: command.operationId ?? null,
      complete: true,
      planRevision,
      authoringRevision,
      executionRevision: 1,
      diverged: false,
      targets: command.target === 'current-and-next'
        ? [
          { target: 'current' as const, committed: true, planRevision },
          { target: 'next' as const, committed: true, authoringRevision },
        ]
        : [{ target: command.target, committed: true, planRevision, authoringRevision }],
    });
  },
  recoverConversationExecutionPlanOperation(projectId: string, taskId: string, taskUuid: string, runId: string, operationId: string) {
    return Promise.resolve({
      operationId,
      complete: true,
      planRevision: 1,
      authoringRevision: 1,
      executionRevision: 1,
      diverged: false,
      targets: [{ target: 'current' as const, committed: true }, { target: 'next' as const, committed: true }],
      projectId,
      taskId,
      taskUuid,
      runId,
    });
  },
  createTask(input: CreateTaskInput) {
    const task = {
      ...mockWorkflow.task,
      id: `task-${String(mockTaskList.tasks.length + 1).padStart(3, '0')}`,
      title: input.title?.trim() || `task-${String(mockTaskList.tasks.length + 1).padStart(3, '0')}`,
      description: input.description ?? null,
      requirement: input.requirementContent,
      requirementPreview: input.requirementContent.slice(0, 120),
      workflowExists: true,
      workflowValid: true,
      workflowError: null,
    };
    return Promise.resolve({ ...mockWorkflow, task, workflowJson: JSON.stringify(input.workflow, null, 2), modelBindings: input.modelBindings ?? emptyWorkflowModelBindings() });
  },
  saveTaskWorkflow(_projectId, taskId, workflow, modelBindings = emptyWorkflowModelBindings()) {
    return Promise.resolve({ ...mockWorkflow, task: mockTaskList.tasks.find((item) => item.id === taskId) ?? mockWorkflow.task, workflowJson: JSON.stringify(workflow, null, 2), modelBindings });
  },
  getWorkflowTemplates() {
    return Promise.resolve(browserPreviewState.getWorkflowTemplates());
  },
  saveWorkflowTemplate(name: string, workflow: WorkflowDsl, modelBindings = emptyWorkflowModelBindings()) {
    const current = browserPreviewState.getWorkflowTemplates();
    if (current.templates.some((template) => template.name.trim() === name.trim())) return browserCommandError('workflow-template.duplicate-name', { name: name.trim() });
    let nextWorkflow = workflow;
    for (let attempt = 0; attempt < 3; attempt += 1) {
      const workflowId = `workflow-${crypto.randomUUID().replaceAll('-', '')}`;
      if (!current.templates.some((template) => template.workflow.id === workflowId)) {
        nextWorkflow = { ...workflow, id: workflowId };
        break;
      }
    }
    const template = {
      id: name.trim().toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || `workflow-${current.templates.length + 1}`,
      name,
      isBuiltIn: false,
      workflow: nextWorkflow,
      modelBindings,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    };
    return Promise.resolve(browserPreviewState.setWorkflowTemplates({
      ...current,
      lastUsedTemplateId: template.id,
      templates: [...current.templates, template],
    }));
  },
  updateWorkflowTemplate(templateId: string, workflow: WorkflowDsl, modelBindings = emptyWorkflowModelBindings()) {
    const current = browserPreviewState.getWorkflowTemplates();
    if (current.templates.find((template) => template.id === templateId)?.isBuiltIn) {
      return Promise.resolve(browserPreviewState.setWorkflowTemplates({
        ...current,
        lastUsedTemplateId: templateId,
        templates: current.templates.map((template) => template.id === templateId ? { ...template, modelBindings, updatedAt: new Date().toISOString() } : template),
      }));
    }
    return Promise.resolve(browserPreviewState.setWorkflowTemplates({
      ...current,
      lastUsedTemplateId: templateId,
      templates: current.templates.map((template) => template.id === templateId ? { ...template, workflow, modelBindings, updatedAt: new Date().toISOString() } : template),
    }));
  },
  deleteWorkflowTemplate(templateId: string) {
    const current = browserPreviewState.getWorkflowTemplates();
    if (current.templates.find((template) => template.id === templateId)?.isBuiltIn) {
      return Promise.reject(browserCommandError('workflow-template.readonly-built-in'));
    }
    return Promise.resolve(browserPreviewState.setWorkflowTemplates({
      ...current,
      lastUsedTemplateId: current.lastUsedTemplateId === templateId ? 'default' : current.lastUsedTemplateId,
      templates: current.templates.filter((template) => template.id !== templateId),
    }));
  },
  getAutoTemplates() {
    return Promise.resolve(browserPreviewState.getAutoTemplates());
  },
  saveAutoTemplate(name: string, config: ConversationAutoConfigVm) {
    const current = browserPreviewState.getAutoTemplates();
    let id = `auto-template-${crypto.randomUUID().replaceAll('-', '')}`;
    while (current.templates.some((template) => template.id === id)) {
      id = `auto-template-${crypto.randomUUID().replaceAll('-', '')}`;
    }
    const now = new Date().toISOString();
    return Promise.resolve(browserPreviewState.setAutoTemplates({
      ...current,
      templates: [...current.templates, { id, name, config, createdAt: now, updatedAt: now }],
    }));
  },
  updateAutoTemplate(templateId: string, name: string, config: ConversationAutoConfigVm) {
    const current = browserPreviewState.getAutoTemplates();
    return Promise.resolve(browserPreviewState.setAutoTemplates({
      ...current,
      templates: current.templates.map((template) => template.id === templateId ? { ...template, name, config, updatedAt: new Date().toISOString() } : template),
    }));
  },
  deleteAutoTemplate(templateId: string) {
    const current = browserPreviewState.getAutoTemplates();
    return Promise.resolve(browserPreviewState.setAutoTemplates({
      ...current,
      templates: current.templates.filter((template) => template.id !== templateId),
    }));
  },
  replaceAutoTemplates(templates: AutoTemplate[]) {
    return Promise.resolve(browserPreviewState.setAutoTemplates({ version: '0.1', templates }));
  },
  listServerConnections() {
    return Promise.resolve(getBrowserConnections());
  },
  getServerConnection(id: string) {
    const found = getBrowserConnections().find((connection) => connection.id === id);
    return found
      ? Promise.resolve(found)
      : Promise.reject(new Error(`connection.not-found: ${id}`));
  },
  createServerConnection(input: ServerConnectionInput) {
    const id = `conn-${crypto.randomUUID().replaceAll('-', '')}`;
    const now = new Date().toISOString();
    const connection: ServerConnectionVm = {
      id,
      name: input.name,
      host: input.host,
      port: input.port,
      username: input.username,
      authMethod: input.authMethod,
      keyPath: input.keyPath ?? null,
      jumpRef: input.jumpRef ?? null,
      env: input.env,
      createdAt: now,
      updatedAt: now,
      credentialRef: Boolean(input.secret),
      jumpLabel: null,
      jumpMissing: false,
    };
    setBrowserConnections([...getBrowserConnections(), connection]);
    return Promise.resolve(connection);
  },
  updateServerConnection(id: string, input: ServerConnectionInput) {
    const list = getBrowserConnections();
    const index = list.findIndex((connection) => connection.id === id);
    if (index < 0) {
      return Promise.reject(new Error(`connection.not-found: ${id}`));
    }
    const updated: ServerConnectionVm = {
      ...list[index],
      name: input.name,
      host: input.host,
      port: input.port,
      username: input.username,
      authMethod: input.authMethod,
      keyPath: input.keyPath ?? null,
      jumpRef: input.jumpRef ?? null,
      env: input.env,
      updatedAt: new Date().toISOString(),
      credentialRef: input.clearSecret ? false : input.secret ? true : list[index].credentialRef,
    };
    const next = [...list];
    next[index] = updated;
    setBrowserConnections(next);
    return Promise.resolve(updated);
  },
  deleteServerConnection(id: string) {
    setBrowserConnections(getBrowserConnections().filter((connection) => connection.id !== id));
    return Promise.resolve(getBrowserConnections());
  },
  listRecentConnections() {
    return Promise.resolve(browserRecentConnections);
  },
  listTerminalSessions() {
    return Promise.resolve(browserTerminalSessions);
  },
  pickDirectory() {
    // Browser preview has no OS directory picker; the page falls back to home.
    return Promise.resolve(null);
  },
  openLocalTerminal(cwd?: string | null, scopeKey?: string | null) {
    const sessionId = `sess-${crypto.randomUUID().replaceAll('-', '')}`;
    const session: TerminalSessionVm = { sessionId, scopeKey, kind: 'local', cwd: cwd ?? null, status: 'Connected' };
    browserTerminalSessions.push(session);
    browserTerminalSessionMap.set(sessionId, session);
    if (cwd) {
      const now = new Date().toISOString();
      browserRecentConnections.unshift({
        host: 'localhost',
        username: 'local',
        env: 'test',
        lastConnectedAt: now,
        reconnectable: true,
      });
    }
    const banner = `Gold Band browser preview shell\r\n$ `;
    emitBrowserTerminalEvent({
      event: 'output',
      sessionId,
      base64: btoa(banner),
      endOffset: banner.length,
    });
    return Promise.resolve(session);
  },
  openRemoteTerminal(connectionId: string, scopeKey: string | null = null) {
    const sessionId = `sess-${crypto.randomUUID().replaceAll('-', '')}`;
    const connection = browserServerConnections.find((entry) => entry.id === connectionId);
    const label = connection
      ? `${connection.name} (${connection.host}:${connection.port})`
      : `connection ${connectionId}`;
    const session: TerminalSessionVm = { sessionId, scopeKey, kind: 'remote', label, status: 'Connected' };
    browserTerminalSessions.push(session);
    browserTerminalSessionMap.set(sessionId, session);
    const banner = `${label}\r\nConnected (browser preview)\r\n$ `;
    emitBrowserTerminalEvent({
      event: 'output',
      sessionId,
      base64: btoa(banner),
      endOffset: banner.length,
    });
    return Promise.resolve(session);
  },
  provideTerminalAuth(_sessionId: string, _answers: string[]) {
    // Browser preview never raises an auth prompt.
    return Promise.resolve();
  },
  openDetachedWindow(_kind: import('../types').DetachedWindowKind, _sessionId?: string | null) {
    // Browser preview cannot create a separate OS window.
    return Promise.resolve({ label: 'detached-preview' });
  },
  closeDetachedWindow(_label: string) {
    return Promise.resolve();
  },
  listDetachedWindows() {
    return Promise.resolve([]);
  },
  getTerminalHistory(_sessionId: string, _from?: number | null) {
    return Promise.resolve({ base64: '', base: 0, end: 0, trimmed: false });
  },
  subscribeDetachedWindowClosed() {
    return Promise.resolve(() => {});
  },
  writeTerminalInput(_sessionId: string, _base64: string) {
    return Promise.resolve();
  },
  resizeTerminal(_sessionId: string, _rows: number, _cols: number) {
    return Promise.resolve();
  },
  closeTerminalSession(sessionId: string) {
    const index = browserTerminalSessions.findIndex((session) => session.sessionId === sessionId);
    if (index >= 0) {
      browserTerminalSessions.splice(index, 1);
      emitBrowserTerminalEvent({ event: 'exited', sessionId, exitCode: 0, status: 'Closed' });
    }
    browserTerminalSessionMap.delete(sessionId);
    return Promise.resolve();
  },
  async subscribeTerminalEvents(listener) {
    browserTerminalEventListeners.add(listener);
    return () => {
      browserTerminalEventListeners.delete(listener);
    };
  },
  getRunDetail(taskId: string, runId: string) {
    return Promise.resolve({ ...mockRunDetail, run: { ...mockRunDetail.run, id: runId, taskId } });
  },
  getRoundDetail(taskId: string, runId: string, roundId: string, selection?: RoundSelection) {
    return Promise.resolve(mockRoundDetail(selection, { taskId, runId, roundId }));
  },
  startRun(_projectId, taskId) {
    return Promise.resolve({ ...mockRunDetail.run, taskId });
  },
  continueRun(_projectId, taskId, runId, _resumeOffer) {
    return Promise.resolve({ ...mockRunDetail.run, taskId, id: runId });
  },
  continueConversationRuntime(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _resumeOffer, _outerNodeId, _outerAttemptId, _input, _promptId, _attachmentPaths) {
    return Promise.resolve({ kind: 'runtime-continue-started', session: null, run: null, lifecycle: null });
  },
  recoverConversationRuntime(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _resumeOffer) {
    return Promise.reject(new Error('Browser preview does not execute workflow recovery.'));
  },
  pauseRun(taskId: string, runId: string, _projectId?: string | null) {
    return Promise.resolve({ ...mockRunDetail.run, taskId, id: runId, status: 'paused', pauseReason: 'process-interrupted', resumable: true });
  },
  stopActiveSession(_projectId, _taskId, runId, _roundId, _nodeId, _attemptId, fallback, _outerNodeId, _outerAttemptId) {
    // Like the desktop backend, a stop pauses automatic dispatch only in auto mode.
    const queueRun = runId === 'run-053';
    if (queueRun && browserQueuedPromptQueueMode === 'auto') {
      browserQueuedPromptSuspended = true;
      browserQueuedPromptRevision += 1;
    }
    return Promise.resolve({
      operationId: 'browser-preview-stop',
      status: 'accepted',
      kind: 'stop-accepted',
      run: null,
      session: fallback ?? null,
      lifecycle: queueRun ? browserQueuedPromptQueueLifecycle() : null,
    });
  },
  submitManualCheck(_projectId, taskId, runId, _roundId, _nodeId, _attemptId, _outcome) {
    return Promise.resolve({ ...mockRunDetail.run, taskId, id: runId });
  },
  retryCurrentNode(request: import('../types').RetryCurrentNodeRequest) {
    if (request.expectedAttemptId === 'attempt-stale') {
      return Promise.reject({
        code: 'workflow.retry.stale-locator',
        params: {
          taskId: request.taskId,
          runId: request.runId,
          currentRoundId: request.expectedRoundId,
          currentNodeId: request.expectedNodeId,
          currentAttemptId: 'attempt-001',
        },
      });
    }
    if (request.runId === 'run-055') {
      return Promise.reject(new Error('workflow.retry.manual-check-pending'));
    }
    if (request.runId === 'run-051') {
      return Promise.reject(new Error('workflow.retry.error-blocked'));
    }
    if (request.runId === 'run-052') {
      return Promise.reject(new Error('workflow.retry.run-terminal'));
    }
    if (request.runId === 'run-053') {
      return Promise.reject(new Error('workflow.retry.run-active'));
    }
    const nextAttemptNumber = Number.parseInt(request.expectedAttemptId.replace(/^attempt-/, ''), 10) + 1;
    const nextAttemptId = `attempt-${String(Number.isFinite(nextAttemptNumber) ? nextAttemptNumber : 2).padStart(3, '0')}`;
    if (
      request.projectId === browserPausedWorkflowLocator.projectId
      && request.taskId === browserPausedWorkflowLocator.taskId
      && request.runId === browserPausedWorkflowLocator.runId
    ) {
      const { run } = browserPausedWorkflowFixture();
      run.runStatus = 'running';
      run.pauseReason = null;
      run.runtimeError = null;
      run.runtimeErrorMessage = null;
      run.resumable = false;
      run.workflowGraph.nodes[0].attemptId = nextAttemptId;
      run.workflowGraph.nodes[0].retryable = false;
      run.workflowGraph.nodes[0].runtimeDisplay = {
        ...run.workflowGraph.nodes[0].runtimeDisplay,
        code: 'running',
        tone: 'running',
        icon: 'dot',
        terminal: false,
        resumable: false,
        reasonCode: null,
        blockingError: false,
      };
    }
    return Promise.resolve({
      operationId: 'browser-retry-current-node',
      locator: {
        projectId: request.projectId,
        taskId: request.taskId,
        runId: request.runId,
        roundId: request.expectedRoundId,
        nodeId: request.expectedNodeId,
        attemptId: nextAttemptId,
      },
      run: {
        ...mockRunDetail.run,
        taskId: request.taskId,
        id: request.runId,
        status: 'running',
        currentRound: request.expectedRoundId,
        currentNode: request.expectedNodeId,
        currentAttempt: nextAttemptId,
      },
    });
  },
  rerunFailedNode(request: import('../types').RetryCurrentNodeRequest) {
    if (request.runId === 'run-051') return Promise.reject({ code: 'workflow.retry.error-blocked', params: {} });
    const source = browserFailedWorkflowFixture();
    if (request.projectId !== source.projectId || request.taskId !== source.taskId || request.runId !== source.runId) {
      return Promise.reject({ code: 'workflow.retry.stale-locator', params: {} });
    }
    const runId = `run-rerun-056-${request.expectedAttemptId}`;
    const operationId = `browser-rerun-056-${request.expectedAttemptId}`;
    const attemptId = `attempt-${String(Number.parseInt(request.expectedAttemptId.slice(8), 10) + 1).padStart(3, '0')}`;
    if (browserConversationRuns.has(previewConversationKey(request.projectId, request.taskId, runId))) {
      return Promise.resolve({
        operationId,
        locator: { projectId: request.projectId, taskId: request.taskId, runId, roundId: request.expectedRoundId, nodeId: request.expectedNodeId, attemptId },
        run: { ...mockRunDetail.run, id: runId, taskId: request.taskId, status: 'running', outcome: null, currentRound: request.expectedRoundId, currentNode: request.expectedNodeId, currentAttempt: attemptId },
      });
    }
    const graphNode = source.workflowGraph.nodes.find((node) => node.nodeId === request.expectedNodeId && node.roundId === request.expectedRoundId);
    const anchor = graphNode?.attempts?.find((attempt) => attempt.attemptId === request.expectedAttemptId && attempt.retryable);
    if (!anchor) {
      return Promise.reject({ code: 'workflow.retry.stale-locator', params: {} });
    }
    {
      source.sealed = true;
      source.rerunSuccessorRunId = runId;
      source.workflowGraph.nodes[0].retryable = false;
      source.workflowGraph.nodes[0].attempts = source.workflowGraph.nodes[0].attempts?.map((attempt) => ({
        ...attempt,
        retryable: false,
      }));
      const target = structuredClone(source);
      target.runId = runId;
      target.sealed = false;
      target.runStatus = 'running';
      target.runOutcome = null;
      target.rerunOrigin = {
        sourceRunId: source.runId, sourceRoundId: request.expectedRoundId, sourceRoundIndex: 1,
        sourceNodeId: request.expectedNodeId, sourceAttemptId: request.expectedAttemptId,
        operationId, inheritedTraceSequence: anchor.sequence ?? 1, sourceAuthoringRevision: 1,
      };
      const round = target.sessionTree.rounds[0];
      const node = round.nodes[0];
      const anchorIndex = node.attempts.findIndex((attempt) => attempt.attemptId === request.expectedAttemptId);
      node.attempts = node.attempts.slice(0, anchorIndex + 1).map((attempt) => ({ ...attempt, current: false, inherited: true, sessionEstablished: false, sessionId: null }));
      const current = { ...structuredClone(node.attempts[anchorIndex]), attemptId, pathLabel: `${node.nodeId}/${attemptId}`, inherited: false, current: true, status: 'running', outcome: null, sessionEstablished: true, sessionId: 'browser-rerun-session' };
      const running = { ...current.runtimeDisplay, code: 'running', tone: 'running' as const, icon: 'dot' as const, terminal: false };
      current.runtimeDisplay = running;
      if (current.lifecycle) {
        current.lifecycle.runtime = { ...current.lifecycle.runtime, status: 'running', outcome: null, current: true, active: true, phase: 'executing-node' };
        current.lifecycle.control = { mode: 'runtime-controlled' };
        current.lifecycle.acp = { sessionAvailability: 'established', liveTurnActivity: 'running', latestTurnStatus: 'none', stopping: false };
        current.lifecycle.displayStatus = 'running';
        current.lifecycle.runtimeDisplay = running;
        current.lifecycle.composer = { ...current.lifecycle.composer, mode: 'submitting', lockInput: true, canStop: true };
      }
      node.attempts.push(current);
      target.activeSessions = [current];
      round.status = node.status = 'running';
      round.runtimeDisplay = node.runtimeDisplay = running;
      const targetGraph = target.workflowGraph.nodes[0];
      targetGraph.status = 'running';
      targetGraph.outcome = null;
      targetGraph.attemptId = attemptId;
      targetGraph.retryable = false;
      targetGraph.runtimeDisplay = running;
      targetGraph.attempts = [
        ...(graphNode?.attempts ?? []).slice(0, anchorIndex + 1).map((attempt) => ({
          ...attempt,
          current: false,
          retryable: false,
        })),
        { attemptId, status: 'running', runtimeDisplay: running, current: true, retryable: false },
      ];
      target.sessionTree.selectedSessionKey = `${current.roundId}/${current.nodeId}/${attemptId}`;
      browserConversationRuns.set(previewConversationKey(request.projectId, request.taskId, runId), target);
    }
    return Promise.resolve({
      operationId,
      locator: { projectId: request.projectId, taskId: request.taskId, runId, roundId: request.expectedRoundId, nodeId: request.expectedNodeId, attemptId },
      run: { ...mockRunDetail.run, id: runId, taskId: request.taskId, status: 'running', outcome: null, currentRound: request.expectedRoundId, currentNode: request.expectedNodeId, currentAttempt: attemptId },
    });
  },
  getLogPage(query: LogQueryInput) {
    return Promise.resolve(mockLogPage(query));
  },
  getConversationTurnIndex(_projectId?: string | null, _taskId?: string, _runId?: string, _roundId?: string, _nodeId?: string, _attemptId?: string, _branchId?: string | null, afterSeq?: number | null): Promise<ConversationTurnIndexEntryVm[]> {
    // Browser preview has no durable timeline; a long synthetic session (~90
    // turns across several chapters and days) exercises the rail's grouping,
    // coloring, centering growth and internal scroll affordances.
    const kinds: ConversationTurnIndexEntryVm['kind'][] = [
      'prompt', 'prompt', 'tool', 'prompt', 'tool', 'permission', 'prompt',
      'tool', 'prompt', 'compaction', 'prompt', 'tool', 'prompt', 'permission', 'prompt',
    ];
    const topics = [
      '梳理项目目录结构', '跑一下构建并贴出报错', '登录 504 排查思路整理',
      '重构数据导入模块', '补充单元测试覆盖', '修复时间解析的边界问题',
      '性能基线记录与对比', '更新接口文档', '排查 CI 偶发超时',
      '压缩后继续验证导入', '整理发布清单', '评审 Diff 并留备注',
    ];
    const total = 92;
    const entries: ConversationTurnIndexEntryVm[] = [];
    for (let index = 0; index < total; index += 1) {
      const seq = index + 1;
      if (afterSeq != null && seq <= afterSeq) continue;
      const dayOffset = Math.floor(index / 34);
      const hour = 9 + (index % 8);
      const timestamp = new Date(Date.UTC(2026, 10, 9 + dayOffset, hour, index * 7 % 60, 0)).toISOString();
      const kind = index === 0 ? 'prompt' : kinds[index % kinds.length];
      entries.push({
        seq,
        timestamp,
        kind,
        promptPreview: kind === 'prompt'
          ? `第 ${seq} 轮：${topics[index % topics.length]}`
          : null,
      });
    }
    return Promise.resolve(entries);
  },
  reenterAcpSession() {
    return Promise.resolve({
      changed: false, historyOnly: false, maintenancePending: false,
      rawChanged: false, rawMaintenancePending: false,
    });
  },
  inspectAcpLogDamage() {
    return Promise.reject({ code: 'acp.log-invalid-scope', params: {} });
  },
  cancelAcpLogInspection() {
    return Promise.resolve();
  },
  repairAcpLogTail() {
    return Promise.reject({ code: 'acp.log-invalid-scope', params: {} });
  },
  getAcpSession(_projectId, _taskId, runId, _roundId, _nodeId, _attemptId, query, fallback, _outerNodeId, _outerAttemptId) {
    const task = browserConversationTasks.get(previewConversationKey(_projectId, _taskId));
    const direct = task && task.latestRun?.runId === runId ? previewDirectSessions.get(task) : undefined;
    if (direct && _roundId === direct.roundId && _nodeId === direct.nodeId && _attemptId === direct.attemptId
      && !_outerNodeId && !_outerAttemptId && (!query?.branchId || query.branchId === 'root')) return Promise.resolve(structuredClone(direct));
    const preview = sidebarTaskForRun(_projectId, _taskId, runId);
    if (preview && _roundId === 'round-001' && _nodeId === 'dev' && _attemptId === 'attempt-001' && !_outerNodeId && !_outerAttemptId && (!query?.branchId || query.branchId === 'root')) {
      return Promise.resolve(sidebarPreviewSession(preview, mockErrorBlockedConversationSession));
    }
    const rerunPreview = runId === 'run-056' ? browserFailedWorkflowFixture() : browserConversationRuns.get(previewConversationKey(_projectId, _taskId, runId));
    if (_projectId === 'default' && _taskId === 'mock-task' && rerunPreview
      && (runId === 'run-056' || rerunPreview.rerunOrigin) && !_outerNodeId && !_outerAttemptId) {
      const leaf = rerunPreview.sessionTree.rounds.find((round) => round.roundId === _roundId)
        ?.nodes.find((node) => node.nodeId === _nodeId)?.attempts.find((attempt) => attempt.attemptId === _attemptId);
      if (leaf?.sessionId && !leaf.inherited) {
        const session = structuredClone(browserPausedWorkflowFixture().session);
        session.sessionId = leaf.sessionId;
        session.attemptId = leaf.attemptId;
        session.status = leaf.status === 'running' ? 'running' : 'completed';
        session.stopReason = leaf.status === 'running' ? null : 'end_turn';
        session.turnError = null;
        session.events = [{ id: `${leaf.sessionId}-result`, seq: 1, timestamp: '2026-11-12T00:00:00Z', kind: 'textDelta', content: leaf.status === 'running' ? '正在重新执行节点。' : '节点执行结束，结果为失败。', raw: {} }];
        session.eventPage = { loadedCount: 1, total: 1, oldestSeq: 1, newestSeq: 1, hasOlder: false, hasNewer: false };
        session.diagnostics = { ...session.diagnostics, eventCount: 1, errorCount: 0, lastError: null, lastErrorTimestamp: null };
        return Promise.resolve(session);
      }
    }
    if (isBrowserPausedWorkflowSession(_projectId, _taskId, runId, _roundId, _nodeId, _attemptId, _outerNodeId, _outerAttemptId)
      && (!query?.branchId || query.branchId === browserPausedWorkflowLocator.branchId)) {
      return Promise.resolve(structuredClone(browserPausedWorkflowFixture().session));
    }
    if (runId === 'run-051') return Promise.resolve(structuredClone(mockErrorBlockedConversationSession));
    if (runId === 'run-052' || runId === 'run-053') {
      const session = browserCompletedConversationSession();
      if (runId === 'run-053') {
        session.sessionId = 'browser-session-053';
        session.status = 'running';
        session.stopReason = null;
      }
      if (session && (!query?.branchId || session.branchId === query.branchId)) {
        return Promise.resolve(session);
      }
    }
    return Promise.resolve(fallback ?? null);
  },
  getAcpActivityDetail() {
    return Promise.resolve({ items: [], hasMoreEarlier: false, earlierCursor: null });
  },
  getAcpToolDetail() {
    return Promise.resolve({ event: null });
  },
  getAcpCompactionSummary(_locator, query) {
    return Promise.resolve({ markdown: query.eventId === 'browser-context-compaction-052'
      ? '# 会话摘要\n\n## 当前目标\n保留 **ACP 升级** 的验收结论。\n\n- 压缩状态已恢复\n- 工具输出可重读\n\n```ts\nconst status = "completed";\n```\n\n| 项目 | 状态 |\n| --- | --- |\n| 文件变更 | 已验证 |\n\n' + '后续继续验证真实会话，并保留用户已经确认的配置和约束。\n\n'.repeat(30)
      : null });
  },
  getAcpImage() {
    return Promise.reject({ code: 'acp.image-not-found', params: {} });
  },
  getAcpActivityImages() { return Promise.resolve({ images: [], nextCursor: null, generation: 1 }); },
  getTurnFileChangeSet(locator, changeSetId) {
    if (changeSetId === browserTurnFileChangeSet.id) {
      return Promise.resolve({ ...browserTurnFileChangeSet, branchId: locator.branchId });
    }
    return Promise.resolve({
      id: changeSetId,
      turnId: 'browser-turn',
      promptEventId: 'browser-prompt',
      branchId: locator.branchId,
      status: 'finalized' as const,
      startedAt: '',
      finishedAt: '',
      summary: { fileCount: 0, addedFiles: 0, modifiedFiles: 0, deletedFiles: 0, addedLines: 0, deletedLines: 0 },
      changes: [],
      attachments: [],
      limitationCodes: [],
    });
  },
  getFileComparison(_locator, changeSetId, changeId) {
    if (changeSetId === browserTurnFileChangeSet.id && changeId === 'browser-added-readme') {
      return Promise.resolve({
        changeSetId,
        changeId,
        path: 'docs/workspace-notes.md',
        stats: { addedLines: 4, deletedLines: 0 },
        before: null,
        after: {
          version: { id: 'browser-added-version', storageKind: 'capturedBlob' as const, contentHash: 'browser-added', byteLength: 69, encoding: 'utf-8', lineEnding: 'lf' },
          content: '# Workspace notes\n\n- Use captured tool-call output.\n- Keep history read-only.\n',
        },
        limitationCode: null,
      });
    }
    if (changeSetId === browserTurnFileChangeSet.id && changeId === 'browser-modified-config') {
      return Promise.resolve({
        changeSetId,
        changeId,
        path: 'src/config.json',
        stats: { addedLines: 4, deletedLines: 2 },
        before: {
          version: { id: 'browser-before-version', storageKind: 'capturedBlob' as const, contentHash: 'browser-before', byteLength: 29, encoding: 'utf-8', lineEnding: 'lf' },
          content: '{\n  "workspace": "default"\n}\n',
        },
        after: {
          version: { id: 'browser-after-version', storageKind: 'capturedBlob' as const, contentHash: 'browser-after', byteLength: 72, encoding: 'utf-8', lineEnding: 'lf' },
          content: '{\n  "workspace": "default",\n  "history": "captured",\n  "readOnly": true\n}\n',
        },
        limitationCode: null,
      });
    }
    return Promise.resolve({
      changeSetId,
      changeId,
      path: '',
      stats: { addedLines: 0, deletedLines: 0 },
      before: null,
      after: null,
      limitationCode: null,
    });
  },
  resolveTurnAttachmentFile(locator, changeSetId, attachmentId) {
    const attachment = changeSetId === browserTurnFileChangeSet.id
      ? browserTurnFileChangeSet.attachments.find((candidate) => candidate.id === attachmentId)
      : null;
    if (!attachment) return Promise.reject({ code: 'turn-files.attachment-not-found', params: {} });
    const canonicalPath = `/browser-attempt/attachments/${attachment.relativePath}`;
    return Promise.resolve({
      locator: {
        projectId: locator.projectId,
        canonicalPath,
        relativePath: null,
        scope: 'external' as const,
      },
      target: null,
      externalAccessGrant: issueBrowserExternalFileGrant(canonicalPath),
    });
  },
  subscribeAcpSessionUpdates(listener) {
    browserAcpSessionListeners.add(listener);
    return Promise.resolve(() => { browserAcpSessionListeners.delete(listener); });
  },
  subscribeConversationRunStateUpdates() {
    return Promise.resolve(() => {});
  },
  subscribeConversationTerminalResultUpdates() {
    return Promise.resolve(() => {});
  },
  subscribeInterventionNavigate() {
    return Promise.resolve(() => {});
  },
  subscribeAppExitRequested() {
    return Promise.resolve(() => {});
  },
  submitConversationPrompt(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, input, _promptId, fallback, _outerNodeId, _outerAttemptId, _attachmentPaths) {
    const task = sidebarPreview && browserConversationTasks.get(previewConversationKey(_projectId, _taskId));
    if (task?.runMode === 'direct' && task.latestRun?.runId === _runId && !_outerNodeId && !_outerAttemptId
      && _roundId === 'round-001' && _nodeId === 'dev' && _attemptId === 'attempt-001') {
      const session = structuredClone(previewDirectSessions.get(task) ?? sidebarPreviewSession(task, mockErrorBlockedConversationSession));
      const seq = (session.eventPage.newestSeq ?? 0) + 1;
      session.activeRole = input.role ?? null;
      session.events = [...session.events.slice(-63), { id: crypto.randomUUID(), seq, timestamp: localTimestamp(),
        kind: 'userTextDelta' as const, content: input.displayText, raw: { role: session.activeRole, promptId: _promptId } }];
      session.eventPage = { ...session.eventPage, newestSeq: seq, oldestSeq: session.events[0].seq,
        total: seq, loadedCount: session.events.length };
      previewDirectSessions.set(task, session);
      return Promise.resolve({ kind: 'acp-session' as const, session: structuredClone(session), run: null });
    }
    if (isBrowserPausedWorkflowSession(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _outerNodeId, _outerAttemptId)) {
      return Promise.resolve(submitBrowserPausedWorkflowPrompt(input, _promptId));
    }
    return Promise.resolve({ kind: 'acp-session', session: fallback ?? null, run: null });
  },
  reorderConversationQueuedPrompts(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _expectedRevision, _orderedItemIds, _outerNodeId, _outerAttemptId) {
    return Promise.resolve({ lifecycle: null });
  },
  getConversationQueuedPrompt(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, itemId, _outerNodeId, _outerAttemptId) {
    const item = browserQueuedPromptDrafts.find((candidate) => candidate.id === itemId);
    if (!item || browserRemovedQueuedPromptIds.indexOf(itemId) >= 0) {
      return Promise.reject({ code: 'conversation.prompt-queue-item-not-found', params: {} });
    }
    if (browserQueuedEdits.has(itemId)) {
      return Promise.reject({ code: 'conversation.prompt-queue-item-editing', params: {} });
    }
    const editRevision = ++browserQueuedPromptRevision;
    browserQueuedEdits.set(itemId, editRevision);
    return Promise.resolve({
      editRevision,
      draft: {
        content: item.content,
        quotes: item.quotes.map((quote) => ({ ...quote })),
        attachmentPaths: [...item.attachmentPaths],
        ...(item.workspaceFiles?.length ? { workspaceFiles: [...item.workspaceFiles] } : {}),
        ...('role' in item && item.role ? { role: { ...item.role } } : {}),
      },
      lifecycle: browserQueuedPromptQueueLifecycle(),
    });
  },
  releaseConversationQueuedPromptEdit(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, itemId, editRevision, _outerNodeId, _outerAttemptId) {
    if (browserQueuedEdits.get(itemId) === editRevision) {
      browserQueuedEdits.delete(itemId);
      browserQueuedPromptRevision += 1;
    }
    return Promise.resolve({ lifecycle: browserQueuedPromptQueueLifecycle() });
  },
  deleteConversationQueuedPrompt(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, itemId, intent, _outerNodeId, _outerAttemptId) {
    if (intent !== 'user' && browserQueuedEdits.get(itemId) !== intent.confirmEdit) {
      return Promise.reject({ code: 'conversation.prompt-queue-revision-conflict', params: {} });
    }
    browserQueuedEdits.delete(itemId);
    const index = browserRemovedQueuedPromptIds.indexOf(itemId);
    if (index < 0) browserRemovedQueuedPromptIds.push(itemId);
    browserQueuedPromptRevision += 1;
    return Promise.resolve({ lifecycle: browserQueuedPromptQueueLifecycle() });
  },
  setConversationPromptQueueMode(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, mode, _outerNodeId, _outerAttemptId) {
    browserQueuedPromptQueueMode = mode;
    browserQueuedPromptSuspended = false;
    browserQueuedPromptRevision += 1;
    return Promise.resolve({ lifecycle: browserQueuedPromptQueueLifecycle() });
  },
  clearConversationQueuedPrompts(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _outerNodeId, _outerAttemptId) {
    for (const draft of browserQueuedPromptDrafts) {
      if (!browserQueuedEdits.has(draft.id) && browserRemovedQueuedPromptIds.indexOf(draft.id) < 0) {
        browserRemovedQueuedPromptIds.push(draft.id);
      }
    }
    browserQueuedPromptSuspended = false;
    browserQueuedPromptRevision += 1;
    return Promise.resolve({ lifecycle: browserQueuedPromptQueueLifecycle() });
  },
  resumeConversationPromptQueue() {
    browserQueuedPromptSuspended = false;
    browserQueuedPromptRevision += 1;
    return Promise.resolve({ lifecycle: browserQueuedPromptQueueLifecycle() });
  },
  listConversationComposerDrafts(projectId, taskId) {
    return Promise.resolve(browserComposerDraftBoxVm(projectId, taskId));
  },
  saveConversationComposerDraft(projectId, taskId, input, attachmentPaths) {
    const box = browserComposerDraftBox(projectId, taskId);
    if (box.items.length >= BROWSER_COMPOSER_DRAFT_LIMIT) {
      return Promise.reject({ code: 'conversation.composer-draft-full', params: { max: BROWSER_COMPOSER_DRAFT_LIMIT } });
    }
    browserComposerDraftSequence += 1;
    box.items.unshift({
      id: `browser-draft-${browserComposerDraftSequence}`,
      content: input.displayText,
      quotes: input.quotes.map((quote) => ({ ...quote })),
      attachmentPaths: [...(attachmentPaths ?? [])],
      ...(input.workspaceFiles?.length ? { workspaceFiles: [...input.workspaceFiles] } : {}),
      ...(input.role ? { role: { ...input.role } } : {}),
      createdAt: new Date().toISOString(),
    });
    box.revision += 1;
    return Promise.resolve(browserComposerDraftBoxVm(projectId, taskId));
  },
  getConversationComposerDraft(projectId, taskId, draftId) {
    const box = browserComposerDraftBox(projectId, taskId);
    const index = box.items.findIndex((draft) => draft.id === draftId);
    if (index < 0) return Promise.reject({ code: 'conversation.composer-draft-not-found', params: {} });
    const { id: _id, createdAt: _createdAt, ...draft } = box.items[index];
    return Promise.resolve({ draft: structuredClone(draft), drafts: browserComposerDraftBoxVm(projectId, taskId) });
  },
  deleteConversationComposerDraft(projectId, taskId, draftId) {
    const box = browserComposerDraftBox(projectId, taskId);
    const index = box.items.findIndex((draft) => draft.id === draftId);
    if (index >= 0) {
      box.items.splice(index, 1);
      box.revision += 1;
    }
    return Promise.resolve(browserComposerDraftBoxVm(projectId, taskId));
  },
  getPromptQueueSettings() {
    return Promise.resolve({ ...browserPromptQueueSettings });
  },
  savePromptQueueSettings(input) {
    browserPromptQueueSettings = { ...input };
    return Promise.resolve({ ...browserPromptQueueSettings });
  },
  useConversationQueuedPrompt(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, itemId, _interruptActive, _outerNodeId, _outerAttemptId) {
    if (browserQueuedEdits.has(itemId)) {
      return Promise.reject({ code: 'conversation.prompt-queue-item-editing', params: {} });
    }
    const index = browserRemovedQueuedPromptIds.indexOf(itemId);
    if (index < 0) browserRemovedQueuedPromptIds.push(itemId);
    browserQueuedPromptRevision += 1;
    return Promise.resolve({ kind: 'acp-session', session: null, run: null, lifecycle: browserQueuedPromptQueueLifecycle() });
  },
  setAcpSessionModel(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _modelId, _outerNodeId, _outerAttemptId) {
    return Promise.resolve(null);
  },
  setAcpSessionPermissionMode(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _permissionModeId, _outerNodeId, _outerAttemptId) {
    return Promise.resolve(null);
  },
  setAcpSessionAutoAccept(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _autoAccept, _outerNodeId, _outerAttemptId) {
    return Promise.resolve(null);
  },
  setAcpSessionConfigOption(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _optionId, _optionValue, _outerNodeId, _outerAttemptId) {
    return Promise.resolve(null);
  },
  respondAcpPermission(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _requestId, _optionId, fallback, _outerNodeId, _outerAttemptId) {
    return Promise.resolve(fallback ?? null);
  },
  respondElicitation(_projectId: string | null | undefined, _taskId: string, _runId: string, _roundId: string, _nodeId: string, _attemptId: string, _elicitationId: string, _action: string, _content?: Record<string, unknown> | null, _outerNodeId?: string | null, _outerAttemptId?: string | null) {
    return Promise.resolve();
  },
  listComposerHistory() {
    return Promise.resolve({ items: [], head: null, nextCursor: null });
  },
  getComposerHistoryText() {
    return Promise.reject({ code: 'acp.composer-history-not-found', params: {} });
  },
  getAcpRawFrames(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, query, _outerNodeId, _outerAttemptId) {
    const empty: AcpRawFramePageVm = {
      items: [],
      page: query?.page ?? 0,
      pageSize: query?.pageSize ?? 100,
      total: 0,
      hasPrevious: false,
      hasNext: false,
      order: query?.order ?? 'desc',
      search: query?.search ?? null,
      kind: query?.kind ?? null,
      direction: query?.direction ?? null,
    };
    return Promise.resolve(empty);
  },
  showArtifact(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, name, _outerNodeId, _outerAttemptId) {
    return Promise.resolve({ ...mockContent, title: name });
  },
  showAttachment(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, name, _outerNodeId, _outerAttemptId) {
    return Promise.resolve({ ...mockContent, title: name, kind: 'attachment' });
  },
  showConversationAttachment(_projectId: string, _taskId: string, name: string) {
    if (/\.(png|jpe?g|webp|gif|bmp)$/i.test(name)) {
      return Promise.resolve({
        ...mockContent,
        title: name,
        kind: 'input-attachment',
        content: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/p9sAAAAASUVORK5CYII=',
        metadata: { mimeType: 'image/png', isImage: true, encoding: 'data-url' },
      });
    }
    return Promise.resolve({ ...mockContent, title: name, kind: 'input-attachment' });
  },
  showConversationMessageAttachment(projectId: string, taskId: string, runId: string, roundId: string, nodeId: string, attemptId: string, name: string, path: string, outerNodeId?: string | null, outerAttemptId?: string | null) {
    const fixture = browserMessageImageFixtures.find((image) => image.path === path);
    if (!fixture || projectId !== 'default' || taskId !== 'mock-task' || runId !== 'run-052'
      || roundId !== 'round-001' || nodeId !== 'dev' || attemptId !== 'attempt-001'
      || outerNodeId || outerAttemptId) {
      return Promise.reject({ code: 'attachment.not-found', params: { path } });
    }
    return Promise.resolve({
      ...mockContent,
      title: name,
      kind: 'message-attachment',
      content: `data:image/png;base64,${fixture.dataBase64}`,
      metadata: { name, path, mimeType: 'image/png', isImage: true, encoding: 'data-url' },
    });
  },
  showWorkerRef(_taskId: string, _runId: string, _roundId: string, _nodeId: string, attemptId: string, _outerNodeId?: string | null, _outerAttemptId?: string | null) {
    return Promise.resolve({ ...mockContent, title: attemptId, kind: 'worker-ref' });
  },
  saveDesktopPreferences(appearance: AppearancePreference, personalization: PersonalizationPreference, language: DesktopLanguage, useLocalClaude: boolean, verboseLogging: boolean, browser) {
    const current = browserPreviewState.getPreferences();
    let effective = personalization;
    if (current.appearance.themeId !== appearance.themeId) {
      const collapsed = structuredClone(personalization);
      const byScheme = collapsed.wallpaper.byColorScheme;
      // Theme pins never cross themes; themes without declared wallpapers
      // cannot hold the theme source at all. Capability comes from the theme
      // manifest, so every wallpaper-capable builtin (gold-band, meadow,
      // vista) keeps its pin instead of collapsing to none.
      const targetTheme = builtinThemes.find((theme) => theme.id === appearance.themeId);
      const themeHasWallpapers = (scheme: 'light' | 'dark') =>
        Boolean(targetTheme?.wallpapers?.[scheme]
          && Object.keys(targetTheme.wallpapers[scheme]!).length > 0);
      for (const scheme of ['light', 'dark'] as const) {
        if (byScheme[scheme].image.source === 'theme') {
          byScheme[scheme].image = themeHasWallpapers(scheme)
            ? { source: 'theme' }
            : { source: 'none' };
        }
      }
      effective = collapsed;
    }
    const preferences = browserPreviewState.setPreferences({ ...current, appearance, personalization: effective, language, useLocalClaude, verboseLogging, browser });
    return Promise.resolve(preferences);
  },
  applyDesktopZoom(percent: number) {
    // Browser preview has no webview zoom; echo the clamped value back.
    return Promise.resolve(clampInterfaceZoomPercent(percent));
  },
  saveInterfaceZoomPercent(percent: number) {
    // Browser preview has no webview zoom; record the percent on the preview
    // preferences instead.
    const current = browserPreviewState.getPreferences();
    const preferences = browserPreviewState.setPreferences({
      ...current,
      personalization: { ...current.personalization, interfaceZoomPercent: clampInterfaceZoomPercent(percent) },
    });
    return Promise.resolve(preferences);
  },
  saveWorkflowGraphDirection(direction: import('../types').WorkflowGraphDirectionPreference) {
    // Browser preview records the direction on the preview preferences.
    const current = browserPreviewState.getPreferences();
    const preferences = browserPreviewState.setPreferences({
      ...current,
      personalization: { ...current.personalization, workflowGraphDirection: direction },
    });
    return Promise.resolve(preferences);
  },
  saveDesktopAvatar(input) {
    const current = browserPreviewState.getPreferences();
    const id = typeof crypto !== 'undefined' && 'randomUUID' in crypto
      ? crypto.randomUUID()
      : `avatar-${Date.now()}`;
    const profile = current.avatars[input.kind];
    const recentAvatars = [
      { id, dataUrl: `data:${input.mimeType};base64,${input.dataBase64}`, createdAt: localTimestamp() },
      ...profile.recentAvatars.filter((avatar) => avatar.id !== id),
    ].slice(0, 10);
    const avatars = {
      ...current.avatars,
      [input.kind]: {
        shape: input.shape,
        selectedAvatarId: id,
        recentAvatars,
      },
    };
    const personalization = {
      ...current.personalization,
      avatars: {
        ...current.personalization.avatars,
        [input.kind]: {
          image: { source: 'user' as const, assetId: id },
          shape: { source: 'custom' as const, value: input.shape },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, avatars }));
  },
  selectRecentDesktopAvatar(kind, avatarId) {
    const current = browserPreviewState.getPreferences();
    const profile = current.avatars[kind];
    const selected = profile.recentAvatars.find((avatar) => avatar.id === avatarId);
    if (!selected) return Promise.reject({ code: 'avatar.recent-not-found', params: { avatarId } });
    const avatars = {
      ...current.avatars,
      [kind]: {
        ...profile,
        selectedAvatarId: avatarId,
        recentAvatars: [selected, ...profile.recentAvatars.filter((avatar) => avatar.id !== avatarId)],
      },
    };
    const personalization = {
      ...current.personalization,
      avatars: {
        ...current.personalization.avatars,
        [kind]: { ...current.personalization.avatars[kind], image: { source: 'user' as const, assetId: avatarId } },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, avatars }));
  },
  saveDesktopAvatarShape(kind, shape) {
    const current = browserPreviewState.getPreferences();
    const effectiveShape = shape ?? 'circle';
    const avatars = {
      ...current.avatars,
      [kind]: { ...current.avatars[kind], shape: effectiveShape },
    };
    const personalization = {
      ...current.personalization,
      avatars: {
        ...current.personalization.avatars,
        [kind]: {
          ...current.personalization.avatars[kind],
          shape: shape === null ? { source: 'theme' as const } : { source: 'custom' as const, value: shape },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, avatars }));
  },
  clearDesktopAvatar(kind) {
    const current = browserPreviewState.getPreferences();
    const avatars = {
      ...current.avatars,
      [kind]: { ...current.avatars[kind], selectedAvatarId: null },
    };
    const personalization = {
      ...current.personalization,
      avatars: {
        ...current.personalization.avatars,
        [kind]: { ...current.personalization.avatars[kind], image: { source: 'theme' as const } },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, avatars }));
  },
  importDesktopWallpaper(colorScheme) {
    const current = browserPreviewState.getPreferences();
    const id = typeof crypto !== 'undefined' && 'randomUUID' in crypto
      ? crypto.randomUUID()
      : `wallpaper-${Date.now()}`;
    const imageUrl = 'data:image/svg+xml,%3Csvg xmlns="http://www.w3.org/2000/svg" width="1600" height="900" viewBox="0 0 1600 900"%3E%3Cdefs%3E%3ClinearGradient id="g" x2="1" y2="1"%3E%3Cstop stop-color="%23111927"/%3E%3Cstop offset=".5" stop-color="%230f766e"/%3E%3Cstop offset="1" stop-color="%23d4a72c"/%3E%3C/linearGradient%3E%3C/defs%3E%3Crect width="1600" height="900" fill="url(%23g)"/%3E%3C/svg%3E';
    const wallpaper = {
      id,
      imageUrl,
      thumbnailUrl: imageUrl,
      createdAt: localTimestamp(),
      width: 1600,
      height: 900,
    };
    const retainedAssetIds = Object.values(current.personalization.wallpaper.byColorScheme)
      .flatMap((preference) => preference.image.source === 'user' ? [preference.image.assetId] : []);
    const wallpapers = {
      recentWallpapers: boundedRecentWallpapers(
        [wallpaper, ...current.wallpapers.recentWallpapers],
        retainedAssetIds,
      ),
    };
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            image: { source: 'user' as const, assetId: id },
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, wallpapers }));
  },
  selectRecentDesktopWallpaper(colorScheme, wallpaperId) {
    const current = browserPreviewState.getPreferences();
    const selected = current.wallpapers.recentWallpapers.find((wallpaper) => wallpaper.id === wallpaperId);
    if (!selected) return Promise.reject({ code: 'wallpaper.recent-not-found', params: { wallpaperId } });
    const wallpapers = {
      recentWallpapers: [selected, ...current.wallpapers.recentWallpapers.filter((wallpaper) => wallpaper.id !== wallpaperId)],
    };
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            image: { source: 'user' as const, assetId: wallpaperId },
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, wallpapers }));
  },
  saveDesktopWallpaperOpacity(colorScheme, opacityPercent) {
    const current = browserPreviewState.getPreferences();
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            opacityPercent,
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization }));
  },
  saveDesktopWallpaperFit(colorScheme, fit) {
    const current = browserPreviewState.getPreferences();
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            fit,
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization }));
  },
  restoreThemeDesktopWallpaper(colorScheme) {
    const current = browserPreviewState.getPreferences();
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            image: { source: 'theme' as const },
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization }));
  },
  clearDesktopWallpaper(colorScheme) {
    const current = browserPreviewState.getPreferences();
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            image: { source: 'none' as const },
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization }));
  },
  deleteRecentDesktopWallpaper(wallpaperId) {
    const current = browserPreviewState.getPreferences();
    const target = current.wallpapers.recentWallpapers.find((wallpaper) => wallpaper.id === wallpaperId);
    if (!target) return Promise.reject({ code: 'wallpaper.recent-not-found', params: { wallpaperId } });
    const wallpapers = {
      recentWallpapers: current.wallpapers.recentWallpapers.filter((wallpaper) => wallpaper.id !== wallpaperId),
    };
    const byColorScheme = { ...current.personalization.wallpaper.byColorScheme };
    for (const scheme of ['light', 'dark'] as const) {
      const image = byColorScheme[scheme].image;
      if (image.source === 'user' && image.assetId === wallpaperId) {
        byColorScheme[scheme] = { ...byColorScheme[scheme], image: { source: 'theme' as const } };
      }
    }
    const personalization = {
      ...current.personalization,
      wallpaper: { ...current.personalization.wallpaper, byColorScheme },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization, wallpapers }));
  },
  selectThemeDesktopWallpaper(colorScheme, assetId) {
    const current = browserPreviewState.getPreferences();
    const trimmed = assetId.trim();
    if (!trimmed) {
      return Promise.reject({ code: 'personalization.wallpaper-invalid', params: { assetId } });
    }
    const personalization = {
      ...current.personalization,
      wallpaper: {
        ...current.personalization.wallpaper,
        byColorScheme: {
          ...current.personalization.wallpaper.byColorScheme,
          [colorScheme]: {
            ...current.personalization.wallpaper.byColorScheme[colorScheme],
            image: { source: 'theme' as const, assetId: trimmed },
          },
        },
      },
    };
    return Promise.resolve(browserPreviewState.setPreferences({ ...current, personalization }));
  },
  saveUpdaterSettings(overrideUrl: string | null) {
    const current = browserPreviewState.getUpdaterSettings();
    const normalized = overrideUrl?.trim() ? overrideUrl.trim() : null;
    return Promise.resolve(browserPreviewState.setUpdaterSettings({
      ...current,
      overrideUrl: normalized,
      effectiveUrl: normalized ?? current.builtInUrl,
    }));
  },
  updateNotificationAttention(_input) {
    return Promise.resolve();
  },
  getMetricsSettings() {
    return Promise.resolve({
      enabled: false,
      toggleLocked: false,
      metricsBaseUrl: null,
      heartbeatEndpoint: null,
      nodeMetricsEndpoint: null,
      apiKeySet: false,
    });
  },
  recordActivity() {
    return Promise.resolve();
  },
  reportFrontendError(_input) {
    return Promise.resolve();
  },
  saveMetricsSettings(_enabled: boolean, _metricsBaseUrl: string | null, _apiKey: string | null) {
    return this.getMetricsSettings();
  },
  getMulticaSettings() {
    return Promise.resolve({
      bindingGeneration: 0,
      enabled: false,
      toggleLocked: false,
      multicaBaseUrl: browserMulticaAddressOverride?.baseUrl ?? null,
      multicaAppUrl: browserMulticaAddressOverride?.appUrl ?? null,
      patSet: false,
      daemonIdSet: false,
      workspaces: [],
      activeWorkspaceId: null,
      connected: false,
      connectedAccount: null,
      addressOverrideSet: browserMulticaAddressOverride !== null,
    });
  },
  connectMultica() {
    return this.getMulticaSettings().then((s) => ({
      ...s,
      connected: true,
      patSet: true,
      daemonIdSet: true,
      connectedAccount: { name: 'Demo', email: 'demo@maling.local' },
    }));
  },
  disconnectMultica() {
    // 账号作用域状态随登录态一并清空（与 desktop clear_multica_session 对齐）：workspaces 也清。
    return this.getMulticaSettings().then((s) => ({
      ...s,
      connected: false,
      patSet: false,
      connectedAccount: null,
      workspaces: [],
      activeWorkspaceId: null,
    }));
  },
  saveMulticaConnectionAddress(baseUrl: string | null, appUrl: string | null) {
    // 双 null = 清除覆盖回落渠道默认（与 desktop apply_multica_connection_address 双 None 分支对齐）。
    browserMulticaAddressOverride = baseUrl && appUrl ? { baseUrl, appUrl } : null;
    return this.getMulticaSettings();
  },
  cancelMulticaConnect() {
    // 浏览器态无连接流程，取消为幂等 no-op（与 desktop cancel_multica_connect 语义对齐）。
    return Promise.resolve();
  },
  requestMulticaWorkspaceSync() {
    return Promise.resolve();
  },
  getRemoteIssueBoard(_workspaceId) {
    return Promise.resolve({
      bindingGeneration: 0,
      source: 'multica',
      workspaces: [],
      boardsByWorkspace: {},
      lastActiveWorkspaceId: null,
      connected: false,
      authInvalidated: false,
    });
  },
  getRemoteExecutionSummary(workspaceId) {
    return Promise.resolve({ bindingGeneration: 0, workspaceId, runtimeId: null, tasks: [], syncComplete: false });
  },
  getRemoteExecutionHistory(workspaceId) {
    return Promise.resolve({ bindingGeneration: 0, workspaceId, runtimeId: null, tasks: [], syncComplete: false });
  },
  getRemoteTaskRequirement(taskId, workspaceId, _bindingGeneration, expectedIssueId) {
    return Promise.resolve({
      id: taskId,
      issueRef: expectedIssueId,
      status: 'queued',
      workspaceId,
      title: 'Mock remote task',
      requirement: null,
      lastActivityAt: null,
      localTaskId: null,
      runId: null,
      projectId: null,
      kind: null,
      readiness: null,
      attachments: [],
      dpmsLinkPending: false,
    });
  },
  async startRemoteConversationRun(input, _remoteTaskId, _workspaceId, _excludedAttachmentIds, _bindingGeneration, _expectedIssueId) {
    const { run: { projectId, taskId, taskUuid, runId } } = await this.createConversationRun(input);
    return { status: 'confirmed', locator: { projectId, taskId, taskUuid, runId } };
  },
  removeRemoteCompletedTask() {
    return Promise.resolve(false);
  },
  rerunRemoteIssue(_workspaceId, _issueId, _bindingGeneration): Promise<string> {
    // 浏览器桩：浏览器端无 multica 连接（远程任务仅桌面端真实执行）。
    return Promise.reject({ code: 'remote.source-not-configured', params: {} });
  },
  pickLocalDirectory() {
    return Promise.resolve(null);
  },
  setActiveMulticaWorkspace(_workspaceId: string) {
    return this.getMulticaSettings();
  },
  listRemoteSkills(_workspaceId: string) {
    return Promise.resolve([]);
  },
  getRemoteSkillDetail(_workspaceId: string, _skillId: string) {
    return Promise.resolve({ id: '', name: '', description: '', content: '' });
  },
  pullRemoteSkills(_workspaceId: string, _skillIds: string[]) {
    return Promise.resolve({ results: [] });
  },
  cancelRemoteSkillPull() {
    return Promise.resolve();
  },
  getUpdateStatus() {
    return Promise.resolve(browserPreviewState.getUpdateStatus());
  },
  markSettingsUpdateSeen(version: string) {
    const current = browserPreviewState.getUpdateBadges();
    return Promise.resolve(browserPreviewState.setUpdateBadges({ ...current, settingsEntrySeenVersion: version }));
  },
  markSettingsAdvancedUpdateSeen(version: string) {
    const current = browserPreviewState.getUpdateBadges();
    return Promise.resolve(browserPreviewState.setUpdateBadges({ ...current, settingsAdvancedSeenVersion: version }));
  },
  checkUpdateManual() {
    return Promise.resolve(browserPreviewState.setUpdateStatus({
      revision: browserPreviewState.getUpdateStatus().revision + 1,
      status: 'error',
      checkedAt: localTimestamp(),
      update: null,
      error: { code: 'updater.check-failed', params: { phase: 'check', detail: 'Browser preview cannot check desktop updates.' } },
      background: false,
    }));
  },
  startUpdateInstall() {
    return Promise.resolve(browserPreviewState.getUpdateStatus());
  },
  // ── Conversation UI mocks ──
  saveDesktopUiMode(_mode) {
    return Promise.resolve();
  },
  trustRemoteImageHosts(hosts) {
    return Promise.resolve(browserPreviewState.trustRemoteImageHosts(hosts));
  },
  revokeRemoteImageHost(host) {
    return Promise.resolve(browserPreviewState.revokeRemoteImageHost(host));
  },
  getConversationSidebarBootstrap() {
    return Promise.resolve({
      workspaces: previewWorkspaces,
      pinRefs: [...browserConversationTasks.values()]
        .filter((task) => task.pinned)
        .map((task) => ({ projectId: task.projectId, taskId: task.taskId })),
      lastActiveWorkspaceId: 'default',
      preferences: sidebarPreview ? { 'workspaces.collapsed': false } : {},
    });
  },
  async getGenerationHistoryPage({ projectId, origin, query, cursor, limit = 30 }) {
    const workspaces = new Map((await this.getConversationWorkspaces()).map(ws => [ws.projectId, ws.name]));
    const terms = (query ?? '').trim().toLowerCase().split(/\s+/).filter(Boolean);
    const pageSize = Math.min(100, Math.max(1, limit));
    const sortKey = (task: ConversationTaskRowVm) => [Date.parse(task.lastActivityAt ?? '') || 0, Number(task.taskId.match(/\d+$/)?.[0]) || 0, task.projectId, task.taskId] as const;
    type SortKey = ReturnType<typeof sortKey>;
    const compare = (a: SortKey, b: SortKey) => b[0] - a[0] || b[1] - a[1] || b[2].localeCompare(a[2]) || b[3].localeCompare(a[3]);
    if (Array.from(query ?? '').length > 256) return browserCommandError('search.query-invalid');
    const scope = JSON.stringify([projectId ?? null, origin ?? null, terms]);
    let after: SortKey | null = null;
    if (cursor !== undefined) {
      try {
        const [savedScope, key] = JSON.parse(cursor);
        if (savedScope !== scope || !Array.isArray(key) || key.length !== 4 || !Number.isFinite(key[0]) || !Number.isFinite(key[1])
          || typeof key[2] !== 'string' || typeof key[3] !== 'string') return browserCommandError('conversation.invalid-cursor');
        after = [key[0], key[1], key[2], key[3]];
      } catch { return browserCommandError('conversation.invalid-cursor'); }
    }
    const tasks = [...browserConversationTasks.values()]
      .filter(task => workspaces.has(task.projectId) && task.origin && (!origin || task.origin === origin)
        && (!projectId || task.projectId === projectId) && terms.every(term => task.title.toLowerCase().includes(term))
        && (!after || compare(sortKey(task), after) > 0))
      .sort((a, b) => compare(sortKey(a), sortKey(b)));
    const page = tasks.slice(0, pageSize);
    return { tasks: page.map(task => ({ ...task, workspaceName: workspaces.get(task.projectId)! })),
      nextCursor: tasks.length > page.length ? JSON.stringify([scope, sortKey(page[page.length - 1])]) : null, errors: [] };
  },
  getConversationTaskPage(projectId, cursor, limit = 7) {
    const previewTask: ConversationTaskRowVm = {
      projectId: 'default',
      taskId: 'mock-task',
      title: '错误阻塞预览',
      autoTitle: true,
      runMode: 'workflow',
      lastActivityAt: '2026-05-02T16:08:00Z',
      runs: [],
      runHistoryStatus: 'ready',
      runsNextCursor: null,
      pinned: false,
      pinnedOrder: null,
    };
    const tasks = [previewTask, ...browserConversationTasks.values()]
      .filter((task) => task.projectId === projectId);
    const start = cursor ? Math.max(0, tasks.findIndex((task) => task.taskId === cursor) + 1) : 0;
    const page = tasks.slice(start, start + limit);
    return Promise.resolve({
      projectId,
      tasks: page,
      nextCursor: start + limit < tasks.length ? page.at(-1)?.taskId ?? null : null,
      errors: [],
    });
  },
  getConversationTaskSummary(projectId, taskId, taskUuid) {
    const task = browserConversationTasks.get(previewConversationKey(projectId, taskId));
    if (!task || task.projectId !== projectId || (taskUuid && task.taskUuid !== taskUuid)) {
      return Promise.reject({ code: 'task.not-found', params: { taskId } });
    }
    return Promise.resolve({ ...task, runs: [], runHistoryStatus: 'not-loaded', runsNextCursor: null });
  },
  getConversationPinnedTaskPage(cursor, limit = 7) {
    const tasks = [...browserConversationTasks.values()].filter((task) => task.pinned);
    const start = cursor ? Math.max(0, tasks.findIndex((task) => task.taskId === cursor) + 1) : 0;
    const page = tasks.slice(start, start + limit);
    return Promise.resolve({
      tasks: page,
      nextCursor: start + limit < tasks.length ? page.at(-1)?.taskId ?? null : null,
      errors: [],
    });
  },
  getConversationRecentTaskPage(cursor, limit = 7) {
    const tasks = [...browserConversationTasks.values()]
      .sort((left, right) => (right.lastActivityAt ?? '').localeCompare(left.lastActivityAt ?? ''));
    const start = cursor ? Math.max(0, tasks.findIndex((task) => task.taskId === cursor) + 1) : 0;
    const page = tasks.slice(start, start + limit);
    return Promise.resolve({
      tasks: page.map((task) => ({ ...task, workspaceName: previewWorkspaces.find(ws => ws.projectId === task.projectId)?.name ?? task.projectId })),
      nextCursor: start + limit < tasks.length ? page.at(-1)?.taskId ?? null : null,
      errors: [],
    });
  },
  getConversationRunSummaryPage(projectId, taskId, cursor, limit = 7) {
    const task = browserConversationTasks.get(previewConversationKey(projectId, taskId));
    const start = cursor ? Math.max(0, (task?.runs ?? []).findIndex((run) => run.runId === cursor) + 1) : 0;
    const runs = (task?.runs ?? []).slice(start, start + limit);
    return Promise.resolve({
      projectId,
      taskId,
      taskUuid: task?.taskUuid ?? null,
      runs,
      nextCursor: start + limit < (task?.runs.length ?? 0) ? runs.at(-1)?.runId ?? null : null,
      errors: [],
    });
  },
  acknowledgeConversationTerminalResult(projectId, taskId, eventId) {
    const task = browserConversationTasks.get(previewConversationKey(projectId, taskId));
    if (task?.projectId !== projectId) {
      return Promise.resolve({ acknowledged: false, unreadTerminalResult: null });
    }
    const current = task?.unreadTerminalResult ?? null;
    if (task && current?.eventId === eventId) {
      task.unreadTerminalResult = null;
      return Promise.resolve({ acknowledged: true, unreadTerminalResult: null });
    }
    return Promise.resolve({ acknowledged: false, unreadTerminalResult: current });
  },
  markConversationTaskUnread(projectId, taskId, taskUuid) {
    const key = previewConversationKey(projectId, taskId);
    const task = browserConversationTasks.get(key);
    if (!taskUuid || !task || task.taskUuid !== taskUuid) {
      return Promise.reject({ code: 'task.not-found', params: { projectId, taskId } });
    }
    const latest = browserConversationTerminalResults.get(key);
    if (!latest || latest.taskUuid !== taskUuid) {
      return Promise.reject({ code: 'conversation.unread-unavailable', params: { projectId, taskId } });
    }
    browserConversationTasks.set(key, { ...task, unreadTerminalResult: { ...latest.result } });
    return Promise.resolve({ ...latest.result });
  },
  listScheduledTasks(projectId) {
    return Promise.resolve(browserScheduledTasks
      .filter((task) => !projectId || task.projectId === projectId)
      .map((task) => ({ ...task })));
  },
  setScheduledTaskEnabled(_projectId, scheduledTaskId, enabled) {
    const task = browserScheduledTasks.find((item) => item.id === scheduledTaskId);
    if (task) {
      task.enabled = enabled;
      task.status = enabled ? 'enabled' : 'paused';
      task.updatedAt = new Date().toISOString();
      emitBrowserScheduledTaskUpdated(task);
      return Promise.resolve({ ...task });
    }
    return browserCommandError('scheduled-task.not-found');
  },
  createScheduledTask(input) {
    const now = new Date().toISOString();
    const id = `scheduled-${Date.now()}-${++browserScheduledTaskSequence}`;
    const schedule = scheduledScheduleSpecFromInput(input.schedule);
    const task: ScheduledTaskVm = { id, projectId: input.projectId, workspaceName: input.projectId === 'default' ? 'Default Workspace' : input.projectId, title: input.content.split(/\r?\n/)[0].slice(0, 48), enabled: true, mode: input.runMode, sessionPolicy: input.sessionPolicy ?? 'new', schedule: structuredClone(schedule), nextAt: null, status: 'enabled', lastTriggerAt: null, lastTriggerStatus: null, createdAt: now, updatedAt: now };
    const definition: ScheduledTaskEditVm = {
      scheduledTaskId: id,
      projectId: input.projectId,
      content: input.content,
      quotes: structuredClone(input.quotes ?? []),
      attachmentNames: [],
      runMode: input.runMode,
      workflowTemplateId: input.workflowTemplateId,
      includeOptionalEntry: resolveBrowserOptionalEntry(
        input.runMode,
        input.workflowTemplateId,
        input.includeOptionalEntry,
      ),
      directConfig: input.directConfig,
      autoConfig: input.autoConfig,
      schedule,
      overlapPolicy: input.overlapPolicy,
      sessionPolicy: input.sessionPolicy ?? 'new',
      directAgentType: input.directConfig?.agentType ?? null,
      expectedUpdatedAt: now,
    };
    browserScheduledTaskDefinitions.set(id, definition);
    browserScheduledOccurrences.set(id, []);
    browserScheduledHistoryProjects.set(id, input.projectId);
    browserScheduledTasks.push(task);
    emitBrowserScheduledTaskUpdated(task);
    return Promise.resolve({ ...task });
  },
  getScheduledTask(_projectId, scheduledTaskId) {
    const definition = browserScheduledTaskDefinitions.get(scheduledTaskId);
    return definition ? Promise.resolve(structuredClone(definition)) : browserCommandError('scheduled-task.not-found');
  },
  updateScheduledTask(input: UpdateScheduledTaskInput) {
    const definition = browserScheduledTaskDefinitions.get(input.scheduledTaskId);
    if (!definition) return browserCommandError('scheduled-task.not-found');
    if (definition.expectedUpdatedAt !== input.expectedUpdatedAt) return browserCommandError('scheduled-task.conflict');
    const now = new Date().toISOString();
    const schedule = scheduledScheduleSpecFromInput(input.schedule);
    const next: ScheduledTaskEditVm = {
      ...definition,
      ...input,
      includeOptionalEntry: resolveBrowserOptionalEntry(
        input.runMode,
        input.workflowTemplateId,
        input.includeOptionalEntry,
      ),
      schedule,
      quotes: input.quotes
        ? definition.quotes.filter((quote) => input.quotes?.some((kept) => kept.id === quote.id))
        : definition.quotes,
      expectedUpdatedAt: now,
      directAgentType: input.directConfig?.agentType ?? definition.directAgentType ?? null,
    };
    browserScheduledTaskDefinitions.set(input.scheduledTaskId, next);
    const task = browserScheduledTasks.find((item) => item.id === input.scheduledTaskId);
    if (task) {
      Object.assign(task, {
        title: input.content.split(/\r?\n/)[0].slice(0, 48),
        mode: input.runMode,
        sessionPolicy: input.sessionPolicy,
        schedule: structuredClone(schedule),
        updatedAt: now,
      });
      emitBrowserScheduledTaskUpdated(task);
    }
    return Promise.resolve(structuredClone(next));
  },
  deleteScheduledTask(projectId, scheduledTaskId) {
    const index = browserScheduledTasks.findIndex((task) => task.id === scheduledTaskId && task.projectId === projectId);
    if (index < 0) return browserCommandError('scheduled-task.not-found');
    const [task] = browserScheduledTasks.splice(index, 1);
    browserScheduledTaskDefinitions.delete(scheduledTaskId);
    // Accepted occurrences are scheduler history, not editable definition data.
    // Keep both that history and its independent Run addressable.
    emitBrowserScheduledTaskUpdated({ ...task, status: 'deleted' });
    return Promise.resolve();
  },
  listScheduledExecutionHistory(projectId, scheduledTaskId, cursor, anchor) {
    const definition = browserScheduledTaskDefinitions.get(scheduledTaskId);
    const task = browserScheduledTasks.find((item) => item.id === scheduledTaskId);
    const effectiveProjectId = task?.projectId ?? definition?.projectId ?? browserScheduledHistoryProjects.get(scheduledTaskId);
    if (!effectiveProjectId || effectiveProjectId !== projectId) return browserCommandError('scheduled-task.not-found');
    const grouped = new Map<string, ScheduledOccurrenceVm[]>();
    for (const occurrence of browserScheduledOccurrences.get(scheduledTaskId) ?? []) {
      if (!occurrence.taskId || !occurrence.runId) continue;
      const key = `${occurrence.taskId}:${occurrence.runId}`;
      const group = grouped.get(key);
      if (group) group.push(occurrence);
      else grouped.set(key, [occurrence]);
    }
    const all = [...grouped.values()].map((items) => {
      const latest = items[0];
      const latestSnapshot = browserScheduledExecutionSnapshots.get(latest.id);
      const firstSnapshot = browserScheduledExecutionSnapshots.get(items.at(-1)?.id ?? latest.id);
      return {
        projectId,
        scheduledTaskId,
        taskId: latest.taskId!,
        runId: latest.runId!,
        firstAcceptedAt: firstSnapshot?.acceptedAt ?? items.at(-1)?.startedAt ?? latest.scheduledAt,
        lastAcceptedAt: latestSnapshot?.acceptedAt ?? latest.startedAt ?? latest.scheduledAt,
        occurrenceCount: items.length,
        latestOccurrenceId: latest.id,
        latestSummary: latestSnapshot?.instructionSummary ?? definition?.content.split(/\r?\n/)[0] ?? task?.title ?? '',
        latestContentFingerprint: latestSnapshot?.contentFingerprint ?? `browser:${scheduledTaskId}`,
        availability: 'available' as const,
        run: {
          runId: latest.runId!,
          status: latest.status === 'attention_required' ? 'paused' : latest.status === 'running' || latest.status === 'retrying' || latest.status === 'pending' ? 'running' : 'completed',
          outcome: latest.status === 'succeeded' ? 'succeeded' : latest.status === 'failed' || latest.status === 'attention_required' ? 'failed' : null,
          startedAt: latest.startedAt ?? latest.scheduledAt,
          updatedAt: latest.finishedAt ?? latest.startedAt ?? latest.scheduledAt,
          resumable: latest.status === 'attention_required',
        },
      };
    });
    const anchoredStart = !cursor && anchor
      ? all.findIndex((item) => item.taskId === anchor.taskId && item.runId === anchor.runId)
      : -1;
    if (anchor && !cursor && anchoredStart < 0) return browserCommandError('scheduled-task.not-found');
    const start = cursor ? all.findIndex((item) => item.runId === cursor) + 1 : Math.max(0, anchoredStart);
    if (cursor && start === 0) return browserCommandError('scheduled-task.validation-failed');
    const items = all.slice(start, start + 20);
    return Promise.resolve({ items: structuredClone(items), nextCursor: start + items.length < all.length ? items.at(-1)?.runId ?? null : null });
  },
  deleteScheduledExecutionHistory(items) {
    const results = items.map((item) => {
      if (browserScheduledHistoryProjects.get(item.scheduledTaskId) !== item.projectId) {
        return { ...item, status: 'failed' as const, code: 'SCHEDULED_NOT_FOUND', params: {} };
      }
      const history = browserScheduledOccurrences.get(item.scheduledTaskId) ?? [];
      const runHistory = history.filter((occurrence) => occurrence.taskId === item.taskId && occurrence.runId === item.runId);
      if (!runHistory.length) {
        return browserScheduledAcceptedRuns.has(browserScheduledRunKey(item.projectId, item.scheduledTaskId, item.taskId, item.runId))
          ? { ...item, status: 'completed' as const, code: null, params: {} }
          : { ...item, status: 'failed' as const, code: 'SCHEDULED_NOT_FOUND', params: {} };
      }
      const latest = runHistory[0];
      if (latest.status === 'running' || latest.status === 'retrying' || latest.status === 'pending' || latest.status === 'attention_required') {
        return { ...item, status: 'failed' as const, code: 'SCHEDULED_HISTORY_NOT_REMOVABLE', params: { reason: 'run-not-completed', runStatus: latest.status === 'attention_required' ? 'paused' : 'running' } };
      }
      const watermark = history.find((occurrence) => occurrence.id === item.throughOccurrenceId);
      if (!watermark) return { ...item, status: 'completed' as const, code: null, params: {} };
      if (watermark.taskId !== item.taskId || watermark.runId !== item.runId) {
        return { ...item, status: 'failed' as const, code: 'SCHEDULED_CONFLICT', params: { reason: 'watermark-mismatch' } };
      }
      const watermarkAcceptedAt = browserScheduledExecutionSnapshots.get(watermark.id)?.acceptedAt ?? watermark.startedAt ?? watermark.scheduledAt;
      const removedIds = new Set(runHistory.filter((occurrence) => {
        const acceptedAt = browserScheduledExecutionSnapshots.get(occurrence.id)?.acceptedAt ?? occurrence.startedAt ?? occurrence.scheduledAt;
        return acceptedAt < watermarkAcceptedAt || (acceptedAt === watermarkAcceptedAt && occurrence.id <= watermark.id);
      }).map((occurrence) => occurrence.id));
      for (const occurrenceId of removedIds) browserScheduledExecutionSnapshots.delete(occurrenceId);
      browserScheduledOccurrences.set(item.scheduledTaskId, history.filter((occurrence) => !removedIds.has(occurrence.id)));
      return { ...item, status: 'completed' as const, code: null, params: {} };
    });
    return Promise.resolve(results);
  },
  getScheduledTaskDiagnostics(projectId, scheduledTaskId) {
    const task = browserScheduledTasks.find((item) => item.id === scheduledTaskId && item.projectId === projectId);
    if (!task) return browserCommandError('scheduled-task.not-found');
    const occurrences = browserScheduledOccurrences.get(scheduledTaskId) ?? [];
    const last = occurrences[0] ?? null;
    return Promise.resolve({
      scheduledTaskId,
      projectId,
      nextAt: task.nextAt ?? null,
      lastStatus: last?.status ?? task.lastTriggerStatus ?? null,
      lastError: last?.errorCode ?? null,
      runCount: occurrences.filter((occurrence) => Boolean(occurrence.runId)).length,
      retryCount: occurrences.reduce((count, occurrence) => count + Math.max(0, occurrence.attempt - 1), 0),
      occurrences: occurrences.slice(0, 200).map((occurrence) => structuredClone(occurrence)),
    });
  },
  async runScheduledTaskNow(projectId, scheduledTaskId) {
    const task = browserScheduledTasks.find((item) => item.id === scheduledTaskId && item.projectId === projectId);
    if (!task) return browserCommandError('scheduled-task.not-found');
    const now = new Date().toISOString();
    const occurrenceId = `occurrence-${Date.now()}-${++browserScheduledTaskSequence}`;
    const taskId = `browser-task-${scheduledTaskId}`;
    const runId = `browser-run-${Date.now()}-${browserScheduledTaskSequence}`;
    browserScheduledAcceptedRuns.add(browserScheduledRunKey(projectId, scheduledTaskId, taskId, runId));
    const running: ScheduledOccurrenceVm = {
      id: occurrenceId,
      scheduledTaskId,
      scheduledAt: now,
      triggerKind: 'manual',
      status: 'running',
      attempt: 1,
      errorCode: null,
      errorParams: null,
      taskId,
      runId,
      roundId: null,
      attemptId: null,
      startedAt: now,
      finishedAt: null,
    };
    const history = browserScheduledOccurrences.get(scheduledTaskId) ?? [];
    const definition = browserScheduledTaskDefinitions.get(scheduledTaskId);
    const acceptedContent = definition?.content ?? task.title;
    browserScheduledExecutionSnapshots.set(occurrenceId, {
      acceptedAt: now,
      instructionSummary: acceptedContent.split(/\r?\n/).find((line) => line.trim())?.trim() ?? task.title,
      contentFingerprint: await browserContentFingerprint(acceptedContent),
    });
    browserScheduledOccurrences.set(scheduledTaskId, [running, ...history]);
    emitBrowserScheduledOccurrenceUpdated(running, task.projectId);
    const finished: ScheduledOccurrenceVm = { ...running, status: 'succeeded', finishedAt: new Date().toISOString() };
    browserScheduledOccurrences.set(scheduledTaskId, [finished, ...history]);
    Object.assign(task, {
      lastTriggerAt: finished.finishedAt,
      lastTriggerStatus: finished.status,
      updatedAt: finished.finishedAt ?? now,
    });
    browserConversationRuns.set(previewConversationKey(projectId, taskId, runId), {
      projectId,
      taskId,
      runId,
      runMode: task.mode === 'workflow' || task.mode === 'auto' ? task.mode : 'direct',
      directConfig: definition?.directConfig ?? null,
      agentIdentity: definition?.directConfig ? browserAgentIdentity(definition.directConfig.agentType) : null,
      lastActivityAt: finished.finishedAt ?? now,
      runStatus: 'completed',
      runOutcome: 'success',
      sessionTree: { rounds: [], selectedSessionKey: null },
      activeSessions: [],
      inputAttachments: [],
      workflowStatus: 'valid',
      workflowValid: true,
      workflowGraph: { nodes: [], edges: [], groups: [] },
      resumable: false,
      runtimeErrorMessage: null,
      worktree: null,
      connections: [],
    });
    emitBrowserScheduledOccurrenceUpdated(finished, task.projectId);
    emitBrowserScheduledTaskUpdated(task);
    return {
      occurrence: structuredClone(finished),
      taskId,
      runId,
      roundId: null,
      attemptId: null,
    } satisfies RunScheduledTaskResultVm;
  },
  getConversationWorkspaces() {
    return Promise.resolve(previewWorkspaces);
  },
  getConversationRun(_projectId, _taskId, runId) {
    const key = previewConversationKey(_projectId, _taskId, runId);
    const bindings = browserRunConnections.get(key);
    const snapshot = (run: ConversationRunVm) => Promise.resolve(bindings ? { ...run, connections: bindings } : run);
    const preview = sidebarTaskForRun(_projectId, _taskId, runId);
    if (preview) return snapshot(sidebarPreviewRun(preview, mockErrorBlockedConversationRun));
    if (runId === 'run-056') return snapshot(structuredClone(browserFailedWorkflowFixture()));
    if (isBrowserPausedWorkflow(_projectId, _taskId, runId)) return snapshot(structuredClone(browserPausedWorkflowFixture().run));
    if (runId === 'run-051') return snapshot(mockErrorBlockedConversationRun);
    if (runId === 'run-052') return snapshot(browserCompletedConversationRun());
    if (runId === 'run-053') return snapshot(browserQueuedConversationRun());
    const created = browserConversationRuns.get(key);
    if (created) return snapshot(created);
    const run: ConversationRunVm = {
      projectId: 'default',
      taskId: 'mock-task',
      runId,
      runMode: 'auto',
      runStatus: 'completed',
      sessionTree: { rounds: [], selectedSessionKey: null },
      activeSessions: [],
      inputAttachments: [],
      workflowStatus: 'valid',
      workflowValid: true,
      workflowGraph: { nodes: [], edges: [], groups: [] },
      resumable: false,
      runtimeErrorMessage: null,
      worktree: null,
      connections: bindings ?? [],
    };
    return Promise.resolve(run);
  },
  validateConversationCreate(_input) {
    return Promise.resolve({ valid: true, missingItems: [] });
  },
  async bindConversationConnection(projectId, taskId, runId, connectionId) {
    const spec = browserConnectionRef(connectionId);
    const key = previewConversationKey(projectId, taskId, runId);
    const run = await this.getConversationRun(projectId, taskId, runId);
    const bound = browserRunConnections.get(key) ?? run.connections ?? [];
    browserRunConnections.set(key, [...bound.filter(c => c.id !== connectionId), spec]);
    return spec;
  },
  async unbindConversationConnection(projectId, taskId, runId, connectionId) {
    const key = previewConversationKey(projectId, taskId, runId);
    const run = await this.getConversationRun(projectId, taskId, runId);
    const bound = browserRunConnections.get(key) ?? run.connections ?? [];
    const next = bound.filter((c) => c.id !== connectionId);
    browserRunConnections.set(key, next);
    return Promise.resolve(next.length !== bound.length);
  },
  forgeSourceDigest(_projectId, _taskId, _session) {
    // 浏览器桩:无桌面文件系统,返回空摘要。
    return Promise.resolve({ title: '', markdown: '' });
  },
  forgeItemsDigest(_projectId: string, _items: unknown[]) {
    return Promise.resolve([]);
  },
  importPluginAsset() { return browserCommandError('plugin.asset-unavailable'); },
  forgetWorkBuddySource() { return browserCommandError('plugin.asset-unavailable'); },
  selectWorkBuddySource() { return browserCommandError('plugin.asset-unavailable'); },
  listInstalledPlugins() {
    return Promise.resolve([]);
  },
  forgeGetSpec(_projectId: string, _taskId: string) {
    return Promise.resolve(null);
  },
  forgeGetSpecSummary(_projectId: string, _taskId: string, _taskUuid: string) {
    return Promise.resolve(null);
  },
  forgeReviewDependencies() { return browserCommandError('workflow-dependency.unsupported'); },
  forgeReviewAnswerDefinition() { return browserCommandError('forge.answer-recording-unavailable'); },
  forgeRecordAnswers() { return browserCommandError('forge.answer-recording-unavailable'); },
  pickWorkflowDependency() { return browserCommandError('workflow-dependency.unsupported'); },
  listWorkflowDependencyServers() { return browserCommandError('workflow-dependency.unsupported'); },
  checkWorkflowDependency() { return browserCommandError('workflow-dependency.unsupported'); },
  grantWorkflowDependency() { return browserCommandError('workflow-dependency.unsupported'); },
  revokeWorkflowDependency() { return browserCommandError('workflow-dependency.unsupported'); },
  forgeConfirmGeneration() {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  forgeSaveSpec() {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  forgeCompile() {
    return Promise.resolve({ status: 'saved', trial: null, templateIds: [], createdCount: 0, updatedCount: 0, templates: { version: '', lastUsedTemplateId: null, lastCreatedWorkflow: null, templates: [] } });
  },
  forgeFromWorkflow(_templateId: string) {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  forgeLaunchTrial() {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  forgeStartTrial() {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  forgeSetStageFailure(_projectId: string, _taskId: string, _stageId: string, _onFailure) {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  forgeSetGroupFailure(_projectId: string, _taskId: string, _taskUuid: string, _groupId: string, _onFailure) {
    return Promise.reject(new Error('forge is desktop-only'));
  },
  async createConversationRun(input) {
    const timestamp = new Date().toISOString();
    const run: ConversationRunVm = {
      projectId: input.projectId,
      taskId: `task-${Date.now()}`,
      taskUuid: crypto.randomUUID(),
      runId: `run-${Date.now()}`,
      runMode: input.runMode,
      directConfig: input.directConfig,
      agentIdentity: input.directConfig ? browserAgentIdentity(input.directConfig.agentType) : null,
      lastActivityAt: timestamp,
      runStatus: 'running',
      sessionTree: { rounds: [], selectedSessionKey: null },
      activeSessions: [],
      inputAttachments: [],
      workflowStatus: 'valid',
      workflowValid: true,
      workflowGraph: { nodes: [], edges: [], groups: [] },
      resumable: false,
      runtimeErrorMessage: null,
      worktree: input.workLocation === 'worktree'
        ? {
          path: `/preview/gold-band/worktrees/${Date.now()}`,
          branch: `gold-band/conversation/${Date.now()}`,
          forkCommit: 'preview-head',
        }
        : null,
      connections: input.connectionId ? [browserConnectionRef(input.connectionId)] : [],
    };
    const task: ConversationTaskRowVm = {
      projectId: run.projectId,
      taskId: run.taskId,
      taskUuid: run.taskUuid,
      origin: input.forgeSourceTaskId || input.forgeSourceTemplateId || input.forgeSourceItems?.length ? 'forge' : null,
      title: skillLabelText(input.content).slice(0, 12) || 'New Task',
      autoTitle: true,
      runMode: input.runMode,
      agentIdentity: run.agentIdentity,
      lastActivityAt: timestamp,
      latestRun: {
        runId: run.runId,
        status: run.runStatus,
        outcome: null,
        startedAt: timestamp,
        updatedAt: timestamp,
        resumable: false,
      },
      runs: [],
      runHistoryStatus: 'not-loaded',
      runsNextCursor: null,
      pinned: false,
      pinnedOrder: null,
    };
    if (sidebarPreview && input.runMode === 'direct' && task.latestRun) {
      task.latestRun.status = 'completed';
      task.latestRun.outcome = 'success';
      const preview = sidebarPreviewRun(task, mockErrorBlockedConversationRun);
      Object.assign(run, { sessionTree: preview.sessionTree, workflowGraph: preview.workflowGraph,
        runStatus: preview.runStatus, runOutcome: preview.runOutcome });
      const session = sidebarPreviewSession(task, mockErrorBlockedConversationSession);
      session.activeRole = input.role ?? null;
      session.provider = input.directConfig?.agentType ?? session.provider;
      session.adapterIconKey = run.agentIdentity?.iconKey ?? session.adapterIconKey;
      session.events = [{ ...session.events[0], content: input.content, raw: { role: session.activeRole } }];
      session.eventPage = { ...session.eventPage, total: 1, newestSeq: 1, loadedCount: 1 };
      previewDirectSessions.set(task, session);
    }
    browserConversationRuns.set(previewConversationKey(run.projectId, run.taskId, run.runId), run);
    browserConversationTasks.set(previewConversationKey(task.projectId, task.taskId), task);
    return Promise.resolve({ task, run });
  },
  rerunConversationTask(_projectId, _taskId) {
    return this.createConversationRun({ projectId: _projectId, content: 'Rerun', runMode: 'auto' })
      .then(({ task, run }) => {
        browserConversationTasks.delete(previewConversationKey(task.projectId, task.taskId));
        const rerun = { ...run, taskId: _taskId };
        browserConversationRuns.delete(previewConversationKey(run.projectId, run.taskId, run.runId));
        browserConversationRuns.set(previewConversationKey(rerun.projectId, rerun.taskId, rerun.runId), rerun);
        return rerun;
      });
  },
  updateTaskMetadata(projectId, taskId, taskUuid, title) {
    const current = browserConversationTasks.get(previewConversationKey(projectId, taskId));
    if (!taskUuid || !current || current.projectId !== projectId || current.taskUuid !== taskUuid) {
      return Promise.reject({ code: 'conversation.task-not-found', params: { taskId } });
    }
    const task = { ...current, title, autoTitle: false };
    browserConversationTasks.set(previewConversationKey(projectId, taskId), task);
    return Promise.resolve(task);
  },
  deleteConversationTask(projectId, taskId, taskUuid) {
    const task = browserConversationTasks.get(previewConversationKey(projectId, taskId));
    if (!taskUuid || !task || task.projectId !== projectId || task.taskUuid !== taskUuid) {
      return Promise.reject({ code: 'conversation.task-not-found', params: { taskId } });
    }
    if (task.latestRun?.status === 'running') return Promise.reject({ code: 'conversation.task-running', params: { taskId } });
    browserConversationTasks.delete(previewConversationKey(projectId, taskId));
    return this.getConversationSidebarBootstrap();
  },
  setConversationResident(projectId, taskId, resident) {
    const current = browserConversationTasks.get(previewConversationKey(projectId, taskId));
    if (!current || current.projectId !== projectId || current.runMode !== "direct") return Promise.reject(new Error("conversation.residency-direct-only"));
    const task = { ...current, resident };
    browserConversationTasks.set(previewConversationKey(projectId, taskId), task);
    return Promise.resolve(task);
  },
  pinConversation(_projectId, _taskId) {
    const task = browserConversationTasks.get(previewConversationKey(_projectId, _taskId));
    if (task) task.pinned = true;
    return this.getConversationSidebarBootstrap();
  },
  unpinConversation(_projectId, _taskId) {
    const task = browserConversationTasks.get(previewConversationKey(_projectId, _taskId));
    if (task) task.pinned = false;
    return this.getConversationSidebarBootstrap();
  },
  reorderPinnedConversations(_pins) {
    return this.getConversationSidebarBootstrap();
  },
  searchConversationTasks(query, limit = 20) {
    const needle = query.trim().toLocaleLowerCase();
    const matches = [...browserConversationTasks.values()].filter(task =>
      task.title.toLocaleLowerCase().includes(needle));
    return Promise.resolve(matches.slice(0, limit).map(task => ({
      projectId: task.projectId, taskId: task.taskId, taskUuid: task.taskUuid, origin: task.origin,
      workspaceName: previewWorkspaces.find(ws => ws.projectId === task.projectId)?.name ?? task.projectId,
      workspacePath: `/${task.projectId}`, title: task.title, requirementPreview: '', matchPreview: task.title,
      runMode: task.runMode, agentIdentity: task.agentIdentity, latestRun: task.latestRun, lastActivityAt: task.lastActivityAt,
    })));
  },
  getConversationRunMode(projectId) {
    const mode = browserConversationRunModes.get(projectId);
    return Promise.resolve(mode ? structuredClone(mode) : { mode: 'auto' });
  },
  saveConversationRunMode(projectId, mode) {
    browserConversationRunModes.set(projectId, structuredClone(mode));
    return Promise.resolve();
  },
  chooseConversationWorkspace() {
    const ws: ConversationWorkspaceVm = { projectId: 'default', workspacePath: '/default', name: 'Default Workspace' };
    return Promise.resolve(ws);
  },
  addConversationWorkspace() {
    return this.getConversationSidebarBootstrap();
  },
  removeConversationWorkspace(_projectId) {
    return this.getConversationSidebarBootstrap();
  },
  syncConversationWorkspace(_workspacePath) {
    return this.getConversationSidebarBootstrap();
  },
  saveConversationPreference(_key, _value) {
    return Promise.resolve();
  },
  saveLastConversationWorkspace(_projectId) {
    return Promise.resolve();
  },
  listWorkspaceDirectory(_projectId, relativePath) {
    return Promise.resolve(browserDirectoryEntries(relativePath));
  },
  openWorkspacePathInFileManager(_projectId, _relativePath = '') {
    return Promise.resolve();
  },
  createWorkspaceEntry(input) {
    const reason = browserEntryNameError(input.name);
    if (reason) return Promise.reject({ code: 'workspace-file.name-invalid', params: { name: input.name, reason } });
    const path = `${browserWorkspacePath(input.parentRelativePath)}/${input.name}`;
    if (browserWorkspaceEntryExists(path)) return Promise.reject({ code: 'workspace-file.already-exists', params: { path } });
    if (input.kind === 'file') browserWorkspaceFiles.set(path, '');
    else browserWorkspaceDirectories.add(path);
    return Promise.resolve(browserWorkspaceEntry(path));
  },
  renameWorkspaceEntry(_projectId, relativePath, newName) {
    const reason = browserEntryNameError(newName);
    if (reason) return Promise.reject({ code: 'workspace-file.name-invalid', params: { name: newName, reason } });
    const source = browserWorkspacePath(relativePath);
    if (!browserWorkspaceEntryExists(source)) return Promise.reject({ code: 'workspace-file.not-found', params: { path: source } });
    const target = `${source.slice(0, source.lastIndexOf('/'))}/${newName}`;
    if (target === source) return Promise.resolve(browserWorkspaceEntry(source));
    if (target.toLocaleLowerCase() !== source.toLocaleLowerCase() && browserWorkspaceEntryExists(target)) {
      return Promise.reject({ code: 'workspace-file.already-exists', params: { path: target } });
    }
    const { files, directories } = browserTakeEntry(source);
    for (const [path, content] of files) browserWorkspaceFiles.set(`${target}${path.slice(source.length)}`, content);
    for (const path of directories) browserWorkspaceDirectories.add(`${target}${path.slice(source.length)}`);
    return Promise.resolve(browserWorkspaceEntry(target));
  },
  deleteWorkspaceEntry(_projectId, relativePath) {
    const path = browserWorkspacePath(relativePath);
    if (!relativePath || !browserWorkspaceEntryExists(path)) return Promise.reject({ code: 'workspace-file.not-found', params: { path } });
    const entry = browserWorkspaceEntry(path);
    const receiptId = `browser-trash-${browserWorkspaceTrash.size + 1}-${Date.now()}`;
    browserWorkspaceTrash.set(receiptId, { path, ...browserTakeEntry(path) });
    return Promise.resolve({ receiptId, entry });
  },
  moveWorkspaceEntry(_root, relativePath, targetParentRelativePath) {
    const source = browserWorkspacePath(relativePath);
    if (!browserWorkspaceEntryExists(source)) return Promise.reject({ code: 'workspace-file.not-found', params: { path: source } });
    const targetParent = browserWorkspacePath(targetParentRelativePath);
    const name = relativePath.slice(relativePath.lastIndexOf('/') + 1);
    const target = targetParentRelativePath ? `${targetParent}/${name}` : name;
    if (target === source) return Promise.resolve(browserWorkspaceEntry(source));
    if (target.startsWith(`${source}/`)) return Promise.reject({ code: 'workspace-file.path-invalid', params: { path: target, reason: 'into-self' } });
    if (browserWorkspaceEntryExists(target)) return Promise.reject({ code: 'workspace-file.already-exists', params: { path: target } });
    const { files, directories } = browserTakeEntry(source);
    for (const [path, content] of files) browserWorkspaceFiles.set(`${target}${path.slice(source.length)}`, content);
    for (const path of directories) browserWorkspaceDirectories.add(`${target}${path.slice(source.length)}`);
    return Promise.resolve(browserWorkspaceEntry(target));
  },
  copyWorkspaceEntry(_root, relativePath, targetParentRelativePath) {
    const source = browserWorkspacePath(relativePath);
    if (!browserWorkspaceEntryExists(source)) return Promise.reject({ code: 'workspace-file.not-found', params: { path: source } });
    const name = relativePath.slice(relativePath.lastIndexOf('/') + 1);
    const base = targetParentRelativePath ? `${targetParentRelativePath}/${name}` : name;
    let target = base;
    for (let counter = 2; browserWorkspaceEntryExists(target) && counter < 10_000; counter += 1) {
      const dot = name.lastIndexOf('.');
      target = dot > 0 ? `${base.slice(0, base.length - name.length + dot)} (${counter})${name.slice(dot)}` : `${base} (${counter})`;
    }
    if (browserWorkspaceEntryExists(target)) return Promise.reject({ code: 'workspace-file.already-exists', params: { path: target } });
    if (browserWorkspaceDirectories.has(source)) {
      browserWorkspaceDirectories.add(target);
      for (const path of browserWorkspaceDirectories) if (path.startsWith(`${source}/`)) browserWorkspaceDirectories.add(`${target}${path.slice(source.length)}`);
      for (const [path, content] of browserWorkspaceFiles) if (path.startsWith(`${source}/`)) browserWorkspaceFiles.set(`${target}${path.slice(source.length)}`, content);
    } else {
      browserWorkspaceFiles.set(target, browserWorkspaceFiles.get(source) ?? '');
    }
    return Promise.resolve(browserWorkspaceEntry(target));
  },
  restoreWorkspaceEntry(_projectId, receiptId) {
    const trashed = browserWorkspaceTrash.get(receiptId);
    if (!trashed) return Promise.reject({ code: 'workspace-file.restore-unavailable', params: { reason: 'receipt-not-found' } });
    if (browserWorkspaceEntryExists(trashed.path)) return Promise.reject({ code: 'workspace-file.already-exists', params: { path: trashed.path } });
    for (const [path, content] of trashed.files) browserWorkspaceFiles.set(path, content);
    for (const path of trashed.directories) browserWorkspaceDirectories.add(path);
    browserWorkspaceTrash.delete(receiptId);
    return Promise.resolve(browserWorkspaceEntry(trashed.path));
  },
  listConversationDirectory(_input) { return Promise.resolve([]); },
  openConversationDirectoryPathInFileManager(_input) { return Promise.resolve(); },
  readConversationDirectoryFile(_input) { return Promise.reject(new Error('conversation-directory.unavailable')); },
  searchWorkspaceFiles(_projectId, query, requestId, limit, scopeRelativePath = null) {
    const normalized = query.trim().toLocaleLowerCase();
    const scope = scopeRelativePath?.replaceAll('\\', '/').replace(/^\/+|\/+$/gu, '');
    const scopePrefix = scope ? `${scope}/` : '';
    const matches = [...browserWorkspaceFiles.entries()]
      .filter(([path]) => path.toLocaleLowerCase().includes(normalized) && (!scopePrefix || (browserRelativePath(path) ?? '').startsWith(scopePrefix)))
      .slice(0, limit)
      .map(([path, content]) => ({
        name: path.split('/').at(-1) ?? path,
        relativePath: browserRelativePath(path) ?? path,
        canonicalPath: path,
        kind: 'file' as const,
        hasChildren: false,
        byteLength: new TextEncoder().encode(content).byteLength,
        modifiedAtNs: String(browserFileRevisions.get(path) ?? 0),
      }));
    return Promise.resolve({ requestId, entries: matches, truncated: matches.length >= limit });
  },
  resolveWorkspaceFileLink({ projectId }, rawHref, baseCanonicalPath = null) {
    let href = decodeURIComponent(rawHref.replace(/^file:\/\//u, ''));
    let line: number | null = null;
    let column: number | null = null;
    const fragment = href.match(/#L(\d+)(?:-L?(\d+))?$/iu);
    const endLine = fragment?.[2] ? Number(fragment[2]) : null;
    if (fragment) {
      line = Number(fragment[1]);
      href = href.slice(0, fragment.index);
    } else {
      const suffix = href.match(/:(\d+)(?::(\d+))?$/u);
      if (suffix) {
        line = Number(suffix[1]);
        column = suffix[2] ? Number(suffix[2]) : null;
        href = href.slice(0, suffix.index);
      }
    }
    const normalizedHref = normalizeBrowserWindowsFilePathname(href).replaceAll('\\', '/');
    const baseDirectory = baseCanonicalPath
      ? baseCanonicalPath.replaceAll('\\', '/').replace(/\/[^/]*$/u, '')
      : browserWorkspaceRoot;
    const canonicalPath = href.startsWith('/') || /^[A-Za-z]:[\\/]/u.test(href)
      ? normalizedHref
      : new URL(normalizedHref, `file:///${baseDirectory.replace(/^\/+/, '')}/`).pathname.replace(/^\/([A-Za-z]:)/u, '$1');
    const relativePath = browserRelativePath(canonicalPath);
    const externalAccessGrant = relativePath == null ? issueBrowserExternalFileGrant(canonicalPath) : null;
    if (!browserWorkspaceFiles.has(canonicalPath)) {
      browserWorkspaceFiles.set(canonicalPath, '# External file\n\nBrowser preview content.\n');
    }
    return Promise.resolve({
      locator: { projectId, canonicalPath, relativePath, scope: relativePath == null ? 'external' as const : 'workspace' as const },
      target: line ? { line, column, endLine } : null,
      externalAccessGrant,
    });
  },
  readFileResource({ projectId }, canonicalPath, externalAccessToken = null, preferSource = false) {
    const content = browserWorkspaceFiles.get(canonicalPath);
    if (content == null) return Promise.reject({ code: 'workspace-file.not-found', params: { path: canonicalPath } });
    const relativePath = browserRelativePath(canonicalPath);
    if (relativePath == null && !browserExternalGrantValid(externalAccessToken, canonicalPath)) {
      return Promise.reject({ code: 'workspace-file.external-access-denied', params: { path: canonicalPath } });
    }
    const externalAccessGrant = relativePath == null && externalAccessToken
      ? {
          token: externalAccessToken,
          permissions: ['read', 'write'] as Array<'read' | 'write'>,
          expiresAtMs: String(browserExternalFileGrants.get(externalAccessToken)?.expiresAtMs ?? Date.now()),
        }
      : null;
    const locator = { projectId, canonicalPath, relativePath, scope: relativePath == null ? 'external' as const : 'workspace' as const };
    const name = canonicalPath.split('/').at(-1) ?? canonicalPath;
    const revision = browserFileRevision(canonicalPath, content);
    if (/\.(csv|tsv)$/u.test(canonicalPath) && !preferSource) {
      const delimiter = canonicalPath.endsWith('.tsv') ? '\t' : ',';
      const records = content.split('\n').filter((line) => line.length > 0).map((line) => line.split(delimiter).map((field) => field.trim()));
      const header = records[0] ?? [];
      const isHeader = header.some((field) => !/^(?:-?\d+(?:\.\d+)?|true|false|)$/u.test(field));
      const columns = isHeader ? header : header.map((_, index) => String.fromCharCode(65 + index));
      const rows = (isHeader ? records.slice(1) : records).map((record) => record.map((field) => {
        if (/^(?:true|false)$/u.test(field)) return { kind: 'bool' as const, value: field === 'true' };
        if (/^-?\d+$/u.test(field)) return { kind: 'number' as const, value: Number(field), raw: field };
        if (/^-?\d+\.\d+$/u.test(field)) return { kind: 'number' as const, value: Number(field), raw: field };
        if (field === '') return { kind: 'empty' as const };
        return { kind: 'text' as const, value: field };
      }));
      return Promise.resolve({
        kind: 'table' as const,
        locator,
        name,
        revision,
        mimeType: canonicalPath.endsWith('.tsv') ? 'text/tab-separated-values' : 'text/csv',
        table: { sheets: [{ name: '', columns, rowCount: rows.length, truncated: false }], activeSheet: '', columns, rows, offset: 0, totalRows: rows.length, truncated: false },
        externalAccessGrant,
      });
    }
    if (canonicalPath.toLocaleLowerCase().endsWith('.svg') && !preferSource) {
      return Promise.resolve({
        kind: 'image' as const,
        locator,
        name,
        revision,
        mimeType: 'image/svg+xml',
        width: 240,
        height: 120,
        animated: false,
        previewGrant: {
          token: `browser-preview:${canonicalPath}`,
          expiresAtMs: String(Date.now() + 5 * 60 * 1_000),
        },
        sourceEditable: true,
        externalAccessGrant,
      });
    }
    return Promise.resolve({
      kind: 'text' as const,
      locator,
      name,
      revision,
      content,
      encoding: 'utf-8',
      language: browserLanguageForPath(canonicalPath),
      lineEnding: 'lf' as const,
      editable: true,
      limitationCode: null,
      externalAccessGrant,
    });
  },
  resolveMarkdownImage(input) {
    const raw = decodeURIComponent(input.rawSrc).replaceAll('\\', '/');
    if (/^(?:https?:|data:|javascript:)/iu.test(raw)) {
      return Promise.reject({ code: 'workspace-file.markdown-image-network-blocked', params: { src: raw } });
    }
    const parent = input.source.kind === 'document'
      ? input.source.canonicalPath.replace(/\/[^/]*$/u, '')
      : input.workspacePath ?? browserWorkspaceRoot;
    const canonicalPath = /^[A-Za-z]:\//u.test(raw) || raw.startsWith('/')
      ? raw
      : `${parent}/${raw}`.replace('/./', '/');
    return Promise.resolve({
      kind: 'ready' as const,
      canonicalPath,
      previewGrant: {
        token: `browser-preview:${canonicalPath}`,
        expiresAtMs: String(Date.now() + 5 * 60 * 1_000),
      },
      mimeType: canonicalPath.toLowerCase().endsWith('.svg') ? 'image/svg+xml' : 'image/png',
      width: 640,
      height: 360,
      animated: false,
    });
  },
  writeFileResource(input) {
    const current = browserWorkspaceFiles.get(input.canonicalPath);
    if (current == null) return Promise.reject({ code: 'workspace-file.not-found', params: { path: input.canonicalPath } });
    const currentRevision = browserFileRevision(input.canonicalPath, current);
    if (browserRelativePath(input.canonicalPath) == null
      && !browserExternalGrantValid(input.externalAccessToken, input.canonicalPath)) {
      return Promise.reject({ code: 'workspace-file.external-access-denied', params: { path: input.canonicalPath } });
    }
    if (!input.force && currentRevision.contentHash !== input.expectedRevision.contentHash) {
      return Promise.reject({ code: 'workspace-file.changed-on-disk', params: { path: input.canonicalPath } });
    }
    browserWorkspaceFiles.set(input.canonicalPath, input.content);
    browserFileRevisions.set(input.canonicalPath, (browserFileRevisions.get(input.canonicalPath) ?? 0) + 1);
    const revision = browserFileRevision(input.canonicalPath, input.content);
    for (const listener of browserWorkspaceFileListeners) {
      listener({ projectId: input.projectId, workspacePath: input.workspacePath, canonicalPath: input.canonicalPath, kind: 'modified', revision, operationId: input.operationId });
    }
    return Promise.resolve(revision);
  },
  releaseWorkspaceFilePreview(_token) {
    return Promise.resolve();
  },
  renewExternalFileAccess(token) {
    const grant = browserExternalFileGrants.get(token);
    if (!grant || grant.expiresAtMs <= Date.now()) {
      return Promise.reject({ code: 'workspace-file.external-access-denied', params: { operation: 'renew' } });
    }
    browserExternalFileGrants.delete(token);
    return Promise.resolve(issueBrowserExternalFileGrant(grant.canonicalPath));
  },
  releaseExternalFileAccess(token) {
    browserExternalFileGrants.delete(token);
    return Promise.resolve();
  },
  startWorkspaceFileWatch(_projectId) {
    return Promise.resolve();
  },
  stopWorkspaceFileWatch(_projectId) {
    return Promise.resolve();
  },
  subscribeWorkspaceFileChanges(listener) {
    browserWorkspaceFileListeners.add(listener);
    return Promise.resolve(() => browserWorkspaceFileListeners.delete(listener));
  },
  subscribeRemoteTaskUpdates() {
    return Promise.resolve(() => {});
  },
  subscribeRemoteSourceSettingsUpdates() {
    return Promise.resolve(() => {});
  },
  subscribeRuntimeAssetInstalled() {
    // 浏览器桩：无 multica daemon，被动安装事件永不产生。
    return Promise.resolve(() => {});
  },
  subscribeRuntimeAssetUninstalled() {
    // 浏览器桩：无 multica daemon，被动卸载事件永不产生。
    return Promise.resolve(() => {});
  },
  subscribeUpstreamPullEvents() {
    // 浏览器桩：无 multica 拉取链路，永不产生决策事件。
    return Promise.resolve(() => {});
  },
  decideUpstreamPull(_taskId: string, _nodeId: string, _decision: string, _manualText?: string | null) {
    return Promise.resolve();
  },
  listUpstreamPullPendings(_taskId: string) {
    // 浏览器桩：无 multica 拉取链路，无待决槽。
    return Promise.resolve([]);
  },
  workspaceFilePreviewUrl(token, _staticFrame = false) {
    const path = token.replace(/^browser-preview:/u, '');
    return browserSvgDataUrl(browserWorkspaceFiles.get(path) ?? '<svg xmlns="http://www.w3.org/2000/svg"/>');
  },
  openExternalUrl(url) {
    window.open(url, '_blank', 'noopener,noreferrer');
    return Promise.resolve();
  },
  browserCreatePage() {
    return Promise.reject(browserCommandError('browser.webview.unavailable'));
  },
  browserResolveLocalHtml() {
    return Promise.reject(browserCommandError('browser.webview.unavailable'));
  },
  browserOpenInSystemBrowser(url) {
    window.open(url, '_blank', 'noopener,noreferrer');
    return Promise.resolve();
  },
  browserSetBounds() {
    return Promise.resolve();
  },
  browserShowPage() {
    return Promise.resolve();
  },
  browserHidePage() {
    return Promise.resolve();
  },
  browserHideAll() {
    return Promise.resolve();
  },
  browserShowAddressSuggestions() {
    return Promise.resolve();
  },
  browserHideAddressSuggestions() {
    return Promise.resolve();
  },
  browserNavigate() {
    return Promise.reject(browserCommandError('browser.webview.unavailable'));
  },
  browserAllowLocalAccess() {
    return Promise.reject(browserCommandError('browser.webview.unavailable'));
  },
  browserGoBack() {
    return Promise.resolve();
  },
  browserGoForward() {
    return Promise.resolve();
  },
  browserReload() {
    return Promise.resolve();
  },
  browserStop() {
    return Promise.resolve();
  },
  browserClosePage() {
    return Promise.resolve();
  },
  browserSetViewMode() {
    return Promise.resolve();
  },
  browserDiscardAll() {
    return Promise.resolve();
  },
  browserListHistory() {
    return Promise.resolve([]);
  },
  browserDeleteHistory() {
    return Promise.resolve([]);
  },
  browserListBookmarks() {
    return Promise.resolve([]);
  },
  browserAddBookmark() {
    return Promise.resolve([]);
  },
  browserRemoveBookmark() {
    return Promise.resolve([]);
  },
  browserReorderBookmarks() {
    return Promise.resolve([]);
  },
  subscribeBrowserHistoryEvents() {
    return Promise.resolve(() => {});
  },
  subscribeBrowserAddressSuggestionActions() {
    return Promise.resolve(() => {});
  },
  openFileWithSystemApp(_input) {
    return Promise.resolve();
  },
  listExternalApps() {
    return Promise.resolve([]);
  },
  externalAppIcon() {
    return Promise.resolve(null);
  },
  pickExternalAppExecutable() {
    return Promise.resolve(null);
  },
  readTablePage() {
    return Promise.reject(new Error('table pages are only available in the desktop app'));
  },
  openWithExternalApp(_input) {
    return Promise.resolve();
  },
  getExternalAppPreferences() {
    return Promise.resolve({ hidden: [], order: [], custom: [] });
  },
  saveExternalAppPreferences(input) {
    return Promise.resolve(input);
  },
  async copyImageToClipboard(input) {
    if (!navigator.clipboard?.write || typeof ClipboardItem === 'undefined') {
      return Promise.reject({ code: 'image-action.clipboard-unavailable', params: {} });
    }
    const blob = imageActionBlob(input);
    await navigator.clipboard.write([new ClipboardItem({ [blob.type]: blob })]);
  },
  async saveImageAs(input) {
    const blob = imageActionBlob(input);
    const url = URL.createObjectURL(blob);
    try {
      const anchor = document.createElement('a');
      anchor.href = url;
      anchor.download = input.fileName;
      anchor.click();
      return true;
    } finally {
      URL.revokeObjectURL(url);
    }
  },
  pickAttachmentFiles() {
    return Promise.resolve([]);
  },
  statAttachmentFiles(paths) {
    return Promise.resolve(paths.map((path) => ({
      path,
      name: path.split(/[\\/]/).at(-1) ?? path,
      size: 0,
      previewUrl: null,
      contentUrl: null,
    })));
  },
  materializeConversationAttachments(files) {
    return Promise.resolve(files.map((file, index) => ({
      path: `browser-memory://attachments/${Date.now()}-${index}-${encodeURIComponent(file.name)}`,
      name: file.name,
      size: atob(file.dataBase64).length,
    })));
  },
  openInFileManager(_projectId, _taskId, _runId, _roundId, _nodeId, _attemptId, _outerNodeId, _outerAttemptId) {
    return Promise.resolve();
  },
  // MCP & SKILL stubs
  listMcpServers() { return Promise.resolve(structuredClone(browserMcpServers)); },
  addMcpServer(_jsonContent: string) { return Promise.resolve([]); },
  updateMcpServer(_id: string, _jsonContent: string) { return Promise.resolve([]); },
  deleteMcpServer(_id: string) { return Promise.resolve([]); },
  toggleMcpServer(id: string, enabled: boolean) {
    const server = browserMcpServers.find((candidate) => candidate.id === id);
    if (server) {
      server.enabled = enabled;
      server.healthStatus = null;
      server.healthMessage = null;
    }
    return Promise.resolve(structuredClone(browserMcpServers));
  },
  checkMcpServerHealth(id: string) {
    const server = browserMcpServers.find((candidate) => candidate.id === id);
    if (!server) return Promise.reject({ code: 'mcp.not-found', params: { id } });
    server.healthStatus = 'healthy';
    return Promise.resolve({ status: 'healthy' as const, message: null });
  },
  listMcpTools(id: string) {
    if (id !== 'gold-band-memory') return Promise.reject({ code: 'mcp.not-found', params: { id } });
    return Promise.resolve([
      { name: 'memory_read', description: 'Read shared workspace and task memory.' },
      { name: 'memory_write', description: 'Write shared memory with revision checks.' },
    ]);
  },
  listGlobalSkills() { return Promise.resolve([]); },
  listSkills() { return Promise.resolve({ global: [], project: [] }); },
  listProjectSkills(_workspacePath: string) { return Promise.resolve([]); },
  readSkill(_name: string, _source: string, _workspacePath?: string | null, _directoryPath?: string | null) { return Promise.resolve({ meta: { assetId: '', name: '', description: '', source: 'global' as const, directoryPath: '', agentSource: '.gold-band', loadWarnings: [], syncedAgentTypes: [] }, body: '' }); },
  writeSkill(_name: string, _source: string, _content: string, _workspacePath?: string | null, _oldName?: string | null, _directoryPath?: string | null, _syncTargets?: string[] | null) { return Promise.resolve({ global: [], project: [] }); },
  deleteSkill(_name: string, _source: string) { return Promise.resolve({ global: [], project: [] }); },
  updateSkillSyncTargets(_name: string, _source: string, _workspacePath: string | null | undefined, _directoryPath: string, _syncTargets: string[]) { return Promise.resolve({ global: [], project: [] }); },
  getSkillSyncStatus(_name: string, _directoryPath: string, _workspacePath?: string | null) { return Promise.resolve([]); },
  checkSkillNameConflict(_name: string, _source: string, _workspacePath?: string | null, _oldName?: string | null, _directoryPath?: string | null, _syncTargets?: string[] | null) { return Promise.resolve([] as string[]); },
  submitFeedback(_input: import('../types').FeedbackInput): Promise<import('../types').FeedbackResult> {
    return Promise.reject({ code: 'feedback.endpoint-unconfigured', params: {} });
  },
  previewFeedbackSessionArchive(): Promise<null> {
    return Promise.resolve(null);
  },
  listFeedbackSessionCandidates() {
    return Promise.resolve({ items: [], workspaces: [], nextCursor: null, errors: [], indexStatus: 'ready' });
  },
};

function browserProfileId() {
  return `pf-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function browserCommandError(code: string, params: Record<string, unknown> = {}) {
  return Promise.reject({ code, params });
}

function detectBrowserFonts(candidates: readonly string[]) {
  const canvas = document.createElement('canvas');
  const context = canvas.getContext('2d');
  if (!context) {
    return [];
  }
  const sample = '任务编排 AI Workflow 0123456789';
  const size = '72px';
  const baseFamilies = ['monospace', 'sans-serif', 'serif'] as const;
  const baselines = new Map(
    baseFamilies.map((family) => {
      context.font = `${size} ${family}`;
      return [family, context.measureText(sample).width] as const;
    }),
  );
  return normalizeFontCatalogFamilies(
    candidates.filter((family) => {
      const quoted = quoteFontFamily(family);
      if (document.fonts.check(`16px ${quoted}`)) {
        return true;
      }
      return baseFamilies.some((baseFamily) => {
        context.font = `${size} ${quoted}, ${baseFamily}`;
        return context.measureText(sample).width !== baselines.get(baseFamily);
      });
    }),
  );
}

async function queryBrowserLocalFonts() {
  const fontWindow = window as LocalFontWindow;
  if (typeof fontWindow.queryLocalFonts !== 'function') {
    return [];
  }
  try {
    const fonts = await fontWindow.queryLocalFonts();
    return normalizeFontCatalogFamilies(fonts.map((font) => font.family));
  } catch {
    return [];
  }
}

function quoteFontFamily(family: string) {
  return `"${family.replaceAll('\\', '\\\\').replaceAll('"', '\\"')}"`;
}

void toRoundSelectionInput;
void mockBootstrap;
void mockContent;
void mockTaskDetail;
void mockWorkflow;
void mockRoundDetail;
void mockRunDetail;
void mockLogPage;
void mockTaskList;

/** Browser-demo language mapping for the editor (desktop derives it in Rust `language_for_path`). */
function browserLanguageForPath(canonicalPath: string): string {
  const extension = canonicalPath.split('.').at(-1)?.toLowerCase() ?? '';
  const languages: Record<string, string> = {
    rs: 'rust', json: 'json', svg: 'xml', md: 'markdown', ts: 'typescript', tsx: 'tsx', js: 'javascript', jsx: 'jsx',
    py: 'python', css: 'css', html: 'html', yml: 'yaml', yaml: 'yaml', toml: 'toml', sh: 'shell', ps1: 'powershell', java: 'java', go: 'go',
  };
  return languages[extension] ?? 'markdown';
}
