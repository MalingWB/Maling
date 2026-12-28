import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { useForgePreviewSession } from '@/components/workspace/forge-preview-session';
import { WorkspaceComposerFocusContext } from '@/components/workspace/workspace-composer-focus';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { useTranslation } from 'react-i18next';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { ClipboardList } from 'lucide-react';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { Button } from '@/components/ui/button';
import {
  ACPChatDialog,
  createAcpEventWindowCacheKey,
  hasHydratedAcpSessionContent,
  type AcpChatDialogHandle,
  type AcpInitialSessionQueryState,
  type AcpLifecycleSnapshot,
  type AcpPromptSubmitResult,
  type AcpRuntimeComposerContext,
} from '@/components/acp/ACPChatDialog';
import { BrandLoadingState } from '@/components/BrandLoadingState';
import { ConversationRunHeader } from '@/components/conversation/ConversationRunHeader';
import { ForgeConversationAction } from '@/components/conversation/ForgeConversationAction';
import { ComposerRunConnections } from '@/components/conversation/ComposerAddMenu';
import type { ComposerConnectionBinding } from '@/components/conversation/ComposerConnectionMenu';
import { ConversationSessionSwitcher } from '@/components/conversation/ConversationSessionSwitcher';
import { useThemeWallpaperSurface } from '@/components/theme/ThemeAssetsContext';
import { confirmCloseConversationRunWorkspaceResource, ConversationRunWorkspaceResourcePanel } from '@/components/workspace/ConversationRunWorkspaceResourcePanel';
import { createConversationWorkspaceScope, conversationRunWorkspaceResourceKey, useRightWorkspace, type ConversationDirectoryWorkspaceEntry, type ConversationRunLocator, type RightWorkspaceResource } from '@/components/workspace/right-workspace-context';
import { canViewConversationRuntimeWorkflow, conversationSessionLeafForGraphNode } from '@/lib/conversation-runtime-workflow';
import { conversationPageForSession } from '@/lib/conversation-navigation';
import type { ConversationSessionLocator } from '@/lib/conversation-navigation';
import { forgeGetSpecSummary, submitManualCheck } from '@/api';
import { conversationSessionKeyFromParts, findConversationLeafByKey } from '@/lib/conversation-run-snapshot';
import { conversationTurnInFlight } from '@/lib/conversation-sidebar-activity';
import { UNRESOLVED_WORK_LOCATION, worktreeBranchOfLocation, worktreePathOfLocation } from '@/lib/workspace-root';
import { acpRuntimeErrorBannerCopy, acpRuntimeErrorBannerTitle } from '@/lib/acp-runtime-error';
import { shouldTreatAcpRuntimeErrorAsFallback } from '@/lib/acp-runtime-composer-state';
import {
  conversationRunCacheKey,
  type ConversationSessionTreeExpansion,
} from '@/lib/conversation-run-cache';
import {
  isRuntimeControlledConversationLifecycle,
  isRuntimeTerminalConversationLifecycle,
  isTerminalConversationSessionStatus,
  type ConversationSessionFollowMode,
} from '@/lib/conversation-session-follow';
import { pathFromRoute, taskListPage } from '@/routes';
import type { ResidentPinToggleProps } from '@/components/conversation/ResidentPin';
import type { AgentRegistryVm, AppConfigVm, ConversationRunVm, ConversationSessionLeafVm, ExecutionPlanSaveResultVm, GraphNodeVm, WorkflowTemplateStore } from '../types';

function conversationRunScopeKey(run: Pick<ConversationRunVm, 'projectId' | 'taskId' | 'taskUuid' | 'runId'>) {
  return conversationRunCacheKey(run)
    ?? `uncached:${run.projectId}:${run.taskId}:${run.runId}`;
}

function activeSessionKey(session: {
  roundId: string;
  nodeId: string;
  attemptId: string;
  outerNodeId?: string | null;
  outerAttemptId?: string | null;
}) {
  if (session.outerNodeId && session.outerAttemptId) {
    return `${session.roundId}/${session.outerNodeId}/${session.outerAttemptId}/${session.nodeId}/${session.attemptId}`;
  }
  return `${session.roundId}/${session.nodeId}/${session.attemptId}`;
}

export function resolveConversationContentQueryState(
  identity: string | null,
  projection: { identity: string; state: AcpInitialSessionQueryState } | null,
  hydrated: boolean,
): AcpInitialSessionQueryState {
  if (!identity) return 'success';
  if (projection?.identity === identity) return projection.state;
  return hydrated ? 'success' : 'loading';
}

export function shouldShowConversationContentLoadingState(
  queryState: AcpInitialSessionQueryState,
  selectedLeaf: Pick<ConversationSessionLeafVm, 'current'> | null,
) {
  return queryState === 'loading' && !selectedLeaf?.current;
}

interface ConversationRunPageProps {
  run: ConversationRunVm;
  taskTitle: string;
  onOpenRemoteTasks?: () => void;
  /** Residency toggle for Direct conversations whose sidebar row is known. */
  resident?: ResidentPinToggleProps;
  workspaceName?: string | null;
  appConfig: AppConfigVm;
  agentRegistry: AgentRegistryVm | null;
  onRerun: () => void;
  onEditWorkflow: () => void;
  /// 铸造为工作流（入口 A）：携带本会话上下文预填 composer。带时间戳为
  /// 右键消息"从此处铸造"变体（截断其后上下文,§5.1）。
  onForgeWorkflow?: (session?: import('@/types').ForgeSourceSessionVm) => void;
  /// 试运行启动成功且原预览仍有效时导航到该运行。
  onForgeTrialSessionStarted?: (locator: ConversationRunLocator) => void;
  /// 打开已保存的工作流查看（预览完成态的「查看工作流」）。
  onViewForgeWorkflow?: (templateId: string) => void;
  workflowTemplates?: WorkflowTemplateStore | null;
  onWorkflowTemplatesChange?: (store: WorkflowTemplateStore) => void;
  onExecutionPlanSaved?: (saved: ExecutionPlanSaveResultVm) => void | Promise<void>;
  onNodeRetry?: (node: GraphNodeVm) => void | Promise<void>;
  onSelectSession: (leaf: ConversationSessionLocator, followActive?: boolean) => void;
  onLifecycleSnapshot?: (snapshot: AcpLifecycleSnapshot) => void;
  onAutoFollowChange?: (enabled: boolean) => void;
  followMode: ConversationSessionFollowMode;
  initialSessionTreeExpansion: ConversationSessionTreeExpansion;
  onSessionTreeExpansionChange: (expansion: ConversationSessionTreeExpansion) => void;
  onTitleChange?: (title: string) => void;
  onAtBottomChange?: (atBottom: boolean) => void;
  /** Unbinds a connection from this conversation (drops it from the agent's
   *  context) and refreshes the run. */
  onRemoveConnection?: (connectionId: string) => Promise<void>;
  /** Binds a connection to this conversation and refreshes the run. */
  onAttachConnection?: (connectionId: string) => Promise<void>;
  onOpenComposerManagement?: import('@/components/conversation/ComposerAddMenu').OpenComposerManagement;
}

export function ConversationRunPage(props: ConversationRunPageProps) {
  return <ConversationRunPageContent key={conversationRunScopeKey(props.run)} {...props} />;
}

function ConversationRunPageContent({
  run,
  taskTitle,
  onOpenRemoteTasks,
  resident,
  workspaceName,
  appConfig,
  agentRegistry,
  onRerun,
  onEditWorkflow,
  onForgeWorkflow,
  onForgeTrialSessionStarted,
  onViewForgeWorkflow,
  workflowTemplates = null,
  onWorkflowTemplatesChange,
  onExecutionPlanSaved,
  onNodeRetry,
  onSelectSession,
  onLifecycleSnapshot,
  onAutoFollowChange,
  followMode,
  initialSessionTreeExpansion,
  onSessionTreeExpansionChange,
  onTitleChange,
  onAtBottomChange,
  onRemoveConnection,
  onAttachConnection,
  onOpenComposerManagement,
}: ConversationRunPageProps) {
  const readOnly = useReadOnlyExperience();
  const { t } = useTranslation();
  useThemeWallpaperSurface();
  const workspace = useRightWorkspace();
  const translatePauseReason = (reason?: string | null) => {
    if (!reason) return t('conversation.runtime.sessionPaused');
    switch (reason) {
      case 'process-interrupted': return t('conversation.runtime.pauseReasonProcessInterrupted');
      case 'runtime-abnormal': return t('conversation.runtime.pauseReasonRuntimeAbnormal');
      case 'waiting-for-user-input': return t('conversation.runtime.pauseReasonWaitingForUserInput');
      default: return t('conversation.runtime.pauseReasonFallback');
    }
  };
  const translateRuntimeError = (reason?: string | null) => {
    if (reason === 'error-blocked') return t('conversation.runtime.runtimeErrorBlocked');
    return t('conversation.runtime.runError');
  };
  const translateSelectedRuntimeError = (code?: string | null, reason?: string | null, details?: string | null) => {
    let message = translateRuntimeError(reason);
    if (code === 'error-blocked' || reason === 'error-blocked') message = t('conversation.runtime.runtimeErrorBlocked');
    else if (code === 'killed') message = t('conversation.runtime.runtimeSessionKilled');
    else if (code === 'failure' || code === 'invalid') message = t('conversation.runtime.runtimeSessionFailed');
    const normalizedDetails = details?.trim();
    return normalizedDetails ? `${message}：${normalizedDetails}` : message;
  };
  const localizedRuntimeErrorMessage = acpRuntimeErrorBannerCopy(t, run.runtimeError);
  const [sessionSwitcherOpen, setSessionSwitcherOpen] = useState(false);
  const runScopeKey = conversationRunScopeKey(run);
  const [sessionTreeExpansionState, setSessionTreeExpansionState] = useState<{
    runKey: string;
    expansion: ConversationSessionTreeExpansion;
  }>(() => ({
    runKey: runScopeKey,
    expansion: initialSessionTreeExpansion,
  }));
  const sessionTreeExpansion = sessionTreeExpansionState.runKey === runScopeKey
    ? sessionTreeExpansionState.expansion
    : initialSessionTreeExpansion;
  const [rerunConfirmOpen, setRerunConfirmOpen] = useState(false);
  const [nodeRerunTarget, setNodeRerunTarget] = useState<GraphNodeVm | null>(null);
  const nodeRerunDecisionRef = useRef<((confirmed: boolean) => void) | null>(null);
  const nodeRerunScopeRef = useRef<string | null>(null);
  useEffect(() => {
    setRerunConfirmOpen(false);
    setNodeRerunTarget(null);
    nodeRerunScopeRef.current = null;
    return () => {
      nodeRerunDecisionRef.current?.(false);
      nodeRerunDecisionRef.current = null;
    };
  }, [runScopeKey, run.remoteManaged]);
  const isAtBottomRef = useRef(true);
  const manualAutoFollowDisabledRef = useRef(followMode === 'manual');
  const pendingAutoFollowRestoreSessionKeyRef = useRef<string | null>(null);
  const scrollPausedAutoFollowSessionKeyRef = useRef<string | null>(null);
  const manualCheckNavigationVersionRef = useRef(0);
  const activeSessionKeys = useMemo(
    () => run.activeSessions.map((session) => activeSessionKey(session)),
    [run.activeSessions],
  );

  useEffect(() => {
    manualAutoFollowDisabledRef.current = followMode === 'manual';
  }, [followMode]);

  useEffect(() => {
    pendingAutoFollowRestoreSessionKeyRef.current = null;
    scrollPausedAutoFollowSessionKeyRef.current = null;
  }, [run.projectId, run.runId, run.taskId]);

  const handleSessionTreeExpansionChange = useCallback((branchKey: string, open: boolean) => {
    const nextExpansion = { ...sessionTreeExpansion, [branchKey]: open };
    setSessionTreeExpansionState({
      runKey: runScopeKey,
      expansion: nextExpansion,
    });
    onSessionTreeExpansionChange(nextExpansion);
  }, [onSessionTreeExpansionChange, sessionTreeExpansion, runScopeKey]);

  const workflowLocator = useMemo(() => ({
    projectId: run.projectId,
    taskId: run.taskId,
    taskUuid: run.taskUuid,
    runId: run.runId,
  }), [run.projectId, run.runId, run.taskId, run.taskUuid]);

  const openWorkflowEditor = useCallback((mode: 'edit' | 'repair') => {
    onEditWorkflow();
    if (!workspace.scopeKey) return;
    workspace.openResource({
      kind: 'workflow-edit',
      key: conversationRunWorkspaceResourceKey('workflow-edit', workflowLocator),
      scopeKey: workspace.scopeKey,
      title: mode === 'repair' ? t('workflow.repairWorkflowTitle') : t('conversation.runtime.editWorkflow'),
      attention: false,
      mode,
      locator: workflowLocator,
    });
  }, [onEditWorkflow, t, workflowLocator, workspace.openResource, workspace.scopeKey]);

  const handleEditWorkflow = useCallback(() => {
    openWorkflowEditor('edit');
  }, [openWorkflowEditor]);

  const handleRepairWorkflow = useCallback(() => {
    openWorkflowEditor('repair');
  }, [openWorkflowEditor]);

  const handleConfigureAuto = useCallback(() => {
    if (!workspace.scopeKey) return;
    workspace.openResource({
      kind: 'auto-config',
      key: conversationRunWorkspaceResourceKey('auto-config', workflowLocator),
      scopeKey: workspace.scopeKey,
      title: t('executionPlan.configureAuto'),
      attention: false,
      locator: workflowLocator,
    });
  }, [t, workflowLocator, workspace.openResource, workspace.scopeKey]);

  const handleViewWorkflow = useCallback(() => {
    if (!workspace.scopeKey) return;
    workspace.openResource({
      kind: 'workflow-view',
      key: conversationRunWorkspaceResourceKey('workflow-view', workflowLocator),
      scopeKey: workspace.scopeKey,
      title: t('conversation.runtime.viewWorkflow'),
      attention: false,
      locator: workflowLocator,
    });
  }, [t, workflowLocator, workspace.openResource, workspace.scopeKey]);

  // 铸造预览(方案 §5.2):Forge 会话的 Spec 只读摘要 Tab,task 级 key
  // (Spec 不随 run 变化),重开从存档全量重建。
  const previewKey = run.taskUuid?.trim() ? `forge-preview:${run.projectId}:${run.taskId}:${run.taskUuid}` : null;
  const handleViewForgePreview = useCallback(() => {
    if (!workspace.scopeKey || !previewKey || !run.taskUuid) return;
    workspace.openResource({
      kind: 'forge-preview',
      key: previewKey,
      taskUuid: run.taskUuid,
      scopeKey: workspace.scopeKey,
      title: t('forge.preview.title'),
      attention: false,
      projectId: run.projectId,
      taskId: run.taskId,
    });
  }, [previewKey, run.projectId, run.taskId, run.taskUuid, t, workspace.openResource, workspace.scopeKey]);

  const returnToPreviewRef = useRef(handleViewForgePreview);
  returnToPreviewRef.current = handleViewForgePreview;
  const returnToPreview = useCallback(() => returnToPreviewRef.current(), []);
  const handleOpenForgeDecisions = useCallback(() => {
    const session = forgeSessionRef.current;
    if (session.questionCount.status === 'ready' && (session.questionCount.count ?? 0) > 0) session.requestQuestionFocus();
    handleViewForgePreview();
  }, [handleViewForgePreview]);

  const handleWorkflowNodeOpenSession = useCallback((graphNode: GraphNodeVm) => {
    const leaf = conversationSessionLeafForGraphNode(run.sessionTree, graphNode);
    if (!leaf) return;
    pendingAutoFollowRestoreSessionKeyRef.current = null;
    scrollPausedAutoFollowSessionKeyRef.current = null;
    manualAutoFollowDisabledRef.current = true;
    onAutoFollowChange?.(false);
    onSelectSession(leaf);
  }, [run.sessionTree, onAutoFollowChange, onSelectSession]);

  // 铸造会话首次进入时自动打开预览 Tab(方案 §5.2:会话创建→右栏自动打开);
  // 用户关闭后不强制重开——头部 hammer 常驻可随时再开。
  const forgePreviewAutoOpenedForRef = useRef<string | null>(null);
  useEffect(() => {
    if (run.origin !== 'forge' || !workspace.scopeKey || !previewKey) return;
    const taskKey = previewKey;
    if (forgePreviewAutoOpenedForRef.current === taskKey) return;
    forgePreviewAutoOpenedForRef.current = taskKey;
    handleViewForgePreview();
  }, [handleViewForgePreview, previewKey, run.origin, workspace.scopeKey]);

  // The workspace renderer is a registry entry, not a projection of the live
  // run. Keeping its identity stable prevents RightWorkspaceProvider from
  // unregistering the renderer (and briefly rendering null) on every live run
  // update. The refs preserve the latest canonical run and callbacks without
  // coupling registry lifetime to the stream frequency.
  const runRef = useRef(run);
  const agentRegistryRef = useRef(agentRegistry);
  const onExecutionPlanSavedRef = useRef(onExecutionPlanSaved);
  const workflowTemplatesRef = useRef(workflowTemplates);
  const onWorkflowTemplatesChangeRef = useRef(onWorkflowTemplatesChange);
  const onForgeTrialSessionStartedRef = useRef(onForgeTrialSessionStarted);
  const onViewForgeWorkflowRef = useRef(onViewForgeWorkflow);
  const handleWorkflowNodeOpenSessionRef = useRef(handleWorkflowNodeOpenSession);
  const onNodeRetryRef = useRef(onNodeRetry);
  const previousWorkflowGraphRef = useRef(run.workflowGraph);
  const previousRemoteManagedRef = useRef(run.remoteManaged);
  runRef.current = run;
  agentRegistryRef.current = agentRegistry;
  onExecutionPlanSavedRef.current = onExecutionPlanSaved;
  workflowTemplatesRef.current = workflowTemplates;
  onWorkflowTemplatesChangeRef.current = onWorkflowTemplatesChange;
  onForgeTrialSessionStartedRef.current = onForgeTrialSessionStarted;
  onViewForgeWorkflowRef.current = onViewForgeWorkflow;
  handleWorkflowNodeOpenSessionRef.current = handleWorkflowNodeOpenSession;
  onNodeRetryRef.current = onNodeRetry;
  useEffect(() => {
    const previousGraph = previousWorkflowGraphRef.current;
    previousWorkflowGraphRef.current = run.workflowGraph;
    const previousRemoteManaged = previousRemoteManagedRef.current;
    previousRemoteManagedRef.current = run.remoteManaged;
    if (previousGraph === run.workflowGraph && previousRemoteManaged === run.remoteManaged) return;
    const activeResource = workspace.tabs?.find((tab) => tab.key === workspace.activeTabKey);
    if (activeResource?.kind === 'workflow-view') workspace.refreshResourceRenderers?.();
  }, [run.workflowGraph, run.remoteManaged, workspace.activeTabKey, workspace.refreshResourceRenderers, workspace.tabs]);
  const onExecutionPlanSavedStable = useCallback((saved: ExecutionPlanSaveResultVm) => {
    return onExecutionPlanSavedRef.current?.(saved);
  }, []);
  const onNodeOpenSessionStable = useCallback((node: GraphNodeVm) => {
    handleWorkflowNodeOpenSessionRef.current(node);
  }, []);
  const onNodeRetryStable = useCallback(async (node: GraphNodeVm) => {
    if (runRef.current.remoteManaged) return;
    const runKey = conversationRunScopeKey(runRef.current);
    if (node.status === 'completed') {
      nodeRerunDecisionRef.current?.(false);
      nodeRerunScopeRef.current = runKey;
      const confirmed = await new Promise<boolean>((resolve) => {
        nodeRerunDecisionRef.current = resolve;
        setNodeRerunTarget(node);
      });
      if (!confirmed || !runRef.current || conversationRunScopeKey(runRef.current) !== runKey) return;
    }
    await onNodeRetryRef.current?.(node);
  }, []);

  const onForgeTrialSessionStartedStable = useCallback((locator: ConversationRunLocator) => {
    onForgeTrialSessionStartedRef.current?.(locator);
  }, []);
  const onWorkflowTemplatesChangeStable = useCallback((store: WorkflowTemplateStore) => {
    onWorkflowTemplatesChangeRef.current?.(store);
  }, []);
  // 预览里的消息（自动修正、采用推荐）经对话栏自身的提交链路发出：乐观更新、生命周期投影
  // 与用户手动发送完全一致，预览 Tab 不另造一条提交路径。
  const chatDialogRef = useRef<AcpChatDialogHandle | null>(null);
  const submitForgePrompt = useCallback(
    (prompt: string, promptId?: string): Promise<AcpPromptSubmitResult> => (
      chatDialogRef.current?.submitPrompt({ displayText: prompt, quotes: [] }, promptId)
      ?? Promise.resolve<AcpPromptSubmitResult>('unavailable')
    ),
    [],
  );
  const focusComposer = useContext(WorkspaceComposerFocusContext);
  const selectedLeaf = findSelectedLeaf(run);
  const forgeEditorKey = !readOnly && run.origin === 'forge' && !run.sealed && selectedLeaf?.current && !selectedLeaf.inherited
    ? activeSessionKey(selectedLeaf) : null;
  const prefillForgePrompt = useCallback((text: string) => {
    const latest = runRef.current;
    const leaf = findSelectedLeaf(latest);
    if (latest.sealed || !leaf?.current || leaf.inherited || conversationRunScopeKey(latest) !== runScopeKey
      || activeSessionKey(leaf) !== forgeEditorKey) return 'unavailable' as const;
    return chatDialogRef.current?.prefillPrompt(text, focusComposer) ?? 'unavailable';
  }, [focusComposer, forgeEditorKey, runScopeKey]);
  const onViewForgeWorkflowStable = useCallback((templateId: string) => {
    onViewForgeWorkflowRef.current?.(templateId);
  }, []);
  const forgeConversationActive = run.origin === 'forge'
    && conversationTurnInFlight(selectedLeaf?.lifecycle);

  // 铸造会话宿主（保存修正回路 + 收口订阅 + 存档投影）：生命周期跟随会话页而不是
  // 预览 Tab——右栏只渲染活动 Tab，切页签/收右栏/看历史不打断在途修正轮；换任务
  // 实例（keyedScope 变化）整域重建，旧回路事件不投递到新实例。全文读取只在预览
  // Tab 打开或收口需要刷新时发生（active = Tab 打开或在途修正轮）。
  const forgeSessionInput = useMemo(() => run.origin === 'forge' && run.taskUuid?.trim() ? {
    projectId: run.projectId,
    taskId: run.taskId,
    taskUuid: run.taskUuid,
    key: `forge-preview:${run.projectId}:${run.taskId}:${run.taskUuid}`,
    submitPrompt: submitForgePrompt,
    readSpecSummary: forgeGetSpecSummary,
    onWorkflowTemplatesChange: onWorkflowTemplatesChangeStable,
  } : null, [onWorkflowTemplatesChangeStable, run.origin, run.projectId, run.taskId, run.taskUuid, submitForgePrompt]);
  const forgeSessionState = useForgePreviewSession(forgeSessionInput, {
    keyedScope: previewKey ?? '', active: workspace.requestedOpen && previewKey != null && workspace.activeTabKey === previewKey,
  });

  // Keep renderer registration independent of the badge, the save loop, and ordinary
  // turn receipts. Only refresh the outlet if the updated preview is actually visible.
  const forgeSessionRef = useRef(forgeSessionState);
  forgeSessionRef.current = forgeSessionState;
  useEffect(() => {
    if (workspace.requestedOpen && previewKey && workspace.activeTabKey === previewKey) workspace.refreshResourceRenderers();
  }, [forgeSessionState, previewKey, workspace.activeTabKey, workspace.requestedOpen, workspace.refreshResourceRenderers]);

  // 头部待办数：会话摘要投影（加载中/读取失败不显示，不冒充 0）。历史视图（封存
  // 来源或继承轮）与当前会话共用同一 task 实例的存档摘要，头部数量不受所选历史轮影响。
  const forgePendingCount = forgeSessionState.questionCount.status === 'ready'
    ? forgeSessionState.questionCount.count
    : null;

  const renderWorkspaceResource = useCallback((resource: RightWorkspaceResource) => {
    if (
      resource.kind !== 'workflow-view' &&
      resource.kind !== 'workflow-edit' &&
      resource.kind !== 'auto-config' &&
      resource.kind !== 'system-prompt' &&
      resource.kind !== 'hidden-prompt-section' &&
      resource.kind !== 'compaction-summary' &&
      resource.kind !== 'raw-frames' &&
      resource.kind !== 'forge-preview'
    ) return null;
    return (
      <ConversationRunWorkspaceResourcePanel
        key={resource.key}
        resource={resource}
        run={runRef.current}
        agentRegistry={agentRegistryRef.current}
        workflowTemplates={workflowTemplatesRef.current}
        onWorkflowTemplatesChange={onWorkflowTemplatesChangeStable}
        onForgeTrialSessionStarted={onForgeTrialSessionStartedStable}
        onForgePrompt={submitForgePrompt}
        onForgePrefillPrompt={resource.kind === 'forge-preview' && forgeEditorKey && resource.scopeKey === createConversationWorkspaceScope(runRef.current).key ? prefillForgePrompt : undefined}
        onReturnToForgePreview={resource.kind === 'hidden-prompt-section' ? returnToPreview : undefined}
        onViewForgeWorkflow={onViewForgeWorkflowRef.current ? onViewForgeWorkflowStable : undefined}
        forgeConversationActive={forgeConversationActive}
        onExecutionPlanSaved={onExecutionPlanSavedStable}
        onNodeOpenSession={onNodeOpenSessionStable}
        onNodeRetry={runRef.current.remoteManaged ? undefined : onNodeRetryStable}
        forgeSession={resource.kind === 'forge-preview' && resource.key === forgeSessionRef.current.key ? forgeSessionRef.current : undefined}
      />
    );
  }, [returnToPreview, forgeEditorKey, forgeConversationActive, onExecutionPlanSavedStable, onNodeOpenSessionStable, onNodeRetryStable, onForgeTrialSessionStartedStable, onWorkflowTemplatesChangeStable, onViewForgeWorkflowStable, prefillForgePrompt, submitForgePrompt]);

  useEffect(() => {
    const unregister = [
      workspace.registerResourceRenderer('workflow-view', renderWorkspaceResource),
      workspace.registerResourceRenderer('workflow-edit', renderWorkspaceResource),
      workspace.registerResourceRenderer('auto-config', renderWorkspaceResource),
      workspace.registerResourceRenderer('system-prompt', renderWorkspaceResource),
      workspace.registerResourceRenderer('hidden-prompt-section', renderWorkspaceResource),
      workspace.registerResourceRenderer('compaction-summary', renderWorkspaceResource),
      workspace.registerResourceRenderer('raw-frames', renderWorkspaceResource),
      workspace.registerResourceRenderer('forge-preview', renderWorkspaceResource),
    ];
    return () => unregister.forEach((dispose) => dispose());
  }, [renderWorkspaceResource, workspace.registerResourceRenderer]);
  useEffect(
    () => workspace.registerResourceCloseResolver('workflow-edit', (resource) => confirmCloseConversationRunWorkspaceResource(
      resource,
      () => window.confirm(t('workspace.discardWorkflowChanges')),
    )),
    [t, workspace.registerResourceCloseResolver],
  );

  const isRunning = run.runStatus === 'running';
  const isDirect = run.runMode === 'direct';
  const sessionReadOnly = readOnly || run.sealed === true || selectedLeaf?.inherited === true;
  const runConnectionBinding = {
    kind: 'run',
    connections: run.connections ?? [],
    onAttach: sessionReadOnly ? undefined : onAttachConnection,
    onRemove: sessionReadOnly ? undefined : onRemoveConnection,
  } satisfies ComposerConnectionBinding;
  const selectedSessionKey = run.sessionTree.selectedSessionKey ?? (selectedLeaf ? leafKey(selectedLeaf) : null);
  useEffect(() => () => {
    manualCheckNavigationVersionRef.current += 1;
  }, [run.projectId, run.taskUuid, run.taskId, run.runId, selectedSessionKey]);

  const handleSubmitManualCheck = async (outcome: 'success' | 'failure') => {
    if (!selectedLeaf?.manualCheckPending || !selectedLeaf.current) return;
    const version = manualCheckNavigationVersionRef.current;
    const result = await submitManualCheck(
      run.projectId, run.taskId, run.runId,
      selectedLeaf.roundId, selectedLeaf.nodeId, selectedLeaf.attemptId, outcome,
    );
    if (version !== manualCheckNavigationVersionRef.current) return;
    if (result.taskId !== run.taskId || result.id !== run.runId) return;
    if (!result.currentRound || !result.currentNode || !result.currentAttempt) return;
    const target: ConversationSessionLocator = {
      roundId: result.currentRound, nodeId: result.currentNode, attemptId: result.currentAttempt,
    };
    if (activeSessionKey(target) === selectedSessionKey) return;
    pendingAutoFollowRestoreSessionKeyRef.current = null;
    scrollPausedAutoFollowSessionKeyRef.current = null;
    manualAutoFollowDisabledRef.current = false;
    onSelectSession(target, true);
  };
  const selectedRoundId = selectedLeaf?.roundId ?? null;
  const selectedNodeId = selectedLeaf?.nodeId ?? null;
  const selectedAttemptId = selectedLeaf?.attemptId ?? null;
  const selectedOuterNodeId = selectedLeaf?.outerNodeId ?? null;
  const selectedOuterAttemptId = selectedLeaf?.outerAttemptId ?? null;
  const selectedRuntimeCode = selectedLeaf?.runtimeDisplay?.code ?? null;
  const showLaunchingSession = isRunning && !selectedLeaf;
  const selectedContentIdentity = selectedLeaf && !selectedLeaf.inherited
      ? createAcpEventWindowCacheKey({
        cacheNamespace: run.taskUuid ?? `${run.projectId}:${run.taskId}`,
        projectId: run.projectId,
        taskId: run.taskId,
        runId: run.runId,
        roundId: selectedLeaf.roundId,
        nodeId: selectedLeaf.nodeId,
        attemptId: selectedLeaf.attemptId,
        outerNodeId: selectedLeaf.outerNodeId,
        outerAttemptId: selectedLeaf.outerAttemptId,
      })
    : null;
  const [contentQueryProjection, setContentQueryProjection] = useState<{
    identity: string;
    state: AcpInitialSessionQueryState;
  } | null>(null);
  const selectedContentQueryState = resolveConversationContentQueryState(
    selectedContentIdentity,
    contentQueryProjection,
    selectedContentIdentity
      ? hasHydratedAcpSessionContent(selectedContentIdentity)
      : false,
  );
  const showPageLoadingState = !selectedLeaf?.inherited && shouldShowConversationContentLoadingState(
    selectedContentQueryState,
    selectedLeaf,
  );
  const handleInitialSessionQueryStateChange = useCallback((state: AcpInitialSessionQueryState) => {
    if (!selectedContentIdentity) return;
    setContentQueryProjection({ identity: selectedContentIdentity, state });
  }, [selectedContentIdentity]);

  const conversationDirectoryEntry = useMemo<ConversationDirectoryWorkspaceEntry | null>(() => {
    if (!workspace.scopeKey || !selectedRoundId || !selectedNodeId || !selectedAttemptId) return null;
    return {
      kind: 'conversation-directory',
      scopeKey: workspace.scopeKey,
      title: t('workspace.runDirectory'),
      description: selectedRuntimeCode,
      attention: false,
      locator: {
        projectId: run.projectId,
        taskId: run.taskId,
        runId: run.runId,
        roundId: selectedRoundId,
        nodeId: selectedNodeId,
        attemptId: selectedAttemptId,
        outerNodeId: selectedOuterNodeId,
        outerAttemptId: selectedOuterAttemptId,
      },
    };
  }, [run.projectId, run.runId, run.taskId, selectedAttemptId, selectedNodeId, selectedOuterAttemptId, selectedOuterNodeId, selectedRoundId, selectedRuntimeCode, t, workspace.scopeKey]);

  useEffect(() => {
    workspace.setConversationDirectoryEntry(conversationDirectoryEntry);
    return () => workspace.setConversationDirectoryEntry(null);
  }, [conversationDirectoryEntry, workspace.setConversationDirectoryEntry]);

  const isAutoFollowRestorableLeaf = useCallback((leaf: ConversationSessionLeafVm | null) => {
    if (!leaf) return false;
    return isRuntimeControlledConversationLifecycle(leaf.lifecycle)
      && (activeSessionKeys.includes(leafKey(leaf)) || isRestorableRuntimeLeaf(leaf));
  }, [activeSessionKeys]);

  const handleAtBottomChange = useCallback((atBottom: boolean) => {
    isAtBottomRef.current = atBottom;
    onAtBottomChange?.(atBottom);
    const selectedKey = run.sessionTree.selectedSessionKey ?? (selectedLeaf ? leafKey(selectedLeaf) : null);
    if (!atBottom) {
      if (!manualAutoFollowDisabledRef.current) {
        scrollPausedAutoFollowSessionKeyRef.current = selectedKey;
      }
      manualAutoFollowDisabledRef.current = true;
      onAutoFollowChange?.(false);
      return;
    }
    const restoreKey = pendingAutoFollowRestoreSessionKeyRef.current;
    const scrollPausedKey = scrollPausedAutoFollowSessionKeyRef.current;
    const selectedRuntimeTerminal = Boolean(
      isRuntimeTerminalConversationLifecycle(selectedLeaf?.lifecycle)
      && isTerminalConversationSessionStatus(
        selectedLeaf?.lifecycle?.runtime.status ?? selectedLeaf?.status,
      )
    );
    if (!isRuntimeControlledConversationLifecycle(selectedLeaf?.lifecycle)) {
      if (selectedRuntimeTerminal && selectedKey && scrollPausedKey === selectedKey) {
        scrollPausedAutoFollowSessionKeyRef.current = null;
        manualAutoFollowDisabledRef.current = false;
        onAutoFollowChange?.(true);
        return;
      }
      if (selectedRuntimeTerminal && !manualAutoFollowDisabledRef.current) {
        onAutoFollowChange?.(true);
        return;
      }
      pendingAutoFollowRestoreSessionKeyRef.current = null;
      scrollPausedAutoFollowSessionKeyRef.current = null;
      manualAutoFollowDisabledRef.current = true;
      onAutoFollowChange?.(false);
      return;
    }
    const restorableSelected = isAutoFollowRestorableLeaf(selectedLeaf);
    if (selectedKey && restoreKey === selectedKey && restorableSelected) {
      pendingAutoFollowRestoreSessionKeyRef.current = null;
      scrollPausedAutoFollowSessionKeyRef.current = null;
      manualAutoFollowDisabledRef.current = false;
      onAutoFollowChange?.(true);
      return;
    }
    if (restorableSelected) {
      scrollPausedAutoFollowSessionKeyRef.current = null;
      manualAutoFollowDisabledRef.current = false;
      onAutoFollowChange?.(true);
      return;
    }
    if (!manualAutoFollowDisabledRef.current) {
      onAutoFollowChange?.(true);
    }
  }, [isAutoFollowRestorableLeaf, onAutoFollowChange, onAtBottomChange, run.sessionTree.selectedSessionKey, selectedLeaf]);

  const handleSessionSelection = useCallback((leaf: ConversationSessionLeafVm, followActive = false) => {
    manualCheckNavigationVersionRef.current += 1;
    const key = leafKey(leaf);
    const canRestoreAutoFollow = followActive && isAutoFollowRestorableLeaf(leaf);
    if (canRestoreAutoFollow && isAtBottomRef.current) {
      pendingAutoFollowRestoreSessionKeyRef.current = null;
      scrollPausedAutoFollowSessionKeyRef.current = null;
      manualAutoFollowDisabledRef.current = false;
      onAutoFollowChange?.(true);
      onSelectSession(leaf, true);
      return;
    }
    if (canRestoreAutoFollow) {
      pendingAutoFollowRestoreSessionKeyRef.current = key;
      scrollPausedAutoFollowSessionKeyRef.current = null;
      manualAutoFollowDisabledRef.current = true;
      onAutoFollowChange?.(false);
      onSelectSession(leaf, false);
      return;
    }
    pendingAutoFollowRestoreSessionKeyRef.current = null;
    scrollPausedAutoFollowSessionKeyRef.current = null;
    manualAutoFollowDisabledRef.current = true;
    onAutoFollowChange?.(false);
    onSelectSession(leaf, false);
  }, [isAutoFollowRestorableLeaf, onAutoFollowChange, onSelectSession]);

  const handleRerun = () => {
    if (run.remoteManaged) return;
    if (isRunning) {
      setRerunConfirmOpen(true);
    } else {
      onRerun();
    }
  };

  const selectedSessionDisplay = selectedLeaf?.runtimeDisplay;
  const runtimeControlErrorBase = localizedRuntimeErrorMessage ?? run.runtimeErrorMessage;
  const selectedSessionUsesRuntimeErrorFallback = shouldTreatAcpRuntimeErrorAsFallback(selectedLeaf?.lifecycle);
  const selectedSessionRuntimeControlError = runtimeControlErrorBase && !(
    selectedLeaf?.lifecycle?.composer.mode === 'runtime-error' || selectedSessionDisplay?.code === 'error-blocked'
  ) && !selectedSessionUsesRuntimeErrorFallback
    ? runtimeControlErrorBase
    : null;
  const selectedSessionRuntimeErrorFallback = selectedSessionUsesRuntimeErrorFallback
    ? runtimeControlErrorBase
    : null;
  const selectedSessionErrorDetails = run.runtimeErrorMessage ?? null;
  const selectedSessionPauseReason = selectedSessionDisplay?.reasonCode ?? run.pauseReason;
  const selectedSessionErrorBlocked = selectedSessionDisplay?.code === 'error-blocked';
  const selectedSessionRuntimeError = selectedLeaf?.lifecycle?.composer.mode === 'runtime-error' || selectedSessionErrorBlocked;
  // The title follows the structured run error only while the banner shows that error.
  const selectedRuntimeErrorTitle = selectedSessionRuntimeControlError && localizedRuntimeErrorMessage
    ? acpRuntimeErrorBannerTitle(t, run.runtimeError)
    : null;
  const selectedRuntimeErrorMessage = selectedSessionRuntimeControlError
    ?? (selectedSessionRuntimeError
      ? translateSelectedRuntimeError(selectedSessionDisplay?.code, run.pauseReason, selectedSessionErrorDetails)
      : null);
  const canViewWorkflow = !isDirect && canViewConversationRuntimeWorkflow(run, selectedLeaf);
  const supersededBy = selectedLeaf?.lifecycle?.composer.supersededBy;
  const supersedingLeaf = supersededBy
    ? findConversationLeafByKey(run.sessionTree, activeSessionKey(supersededBy))
    : null;
  const supersedingPage = supersededBy ? conversationPageForSession(run, supersededBy) : null;
  const supersedingHref = supersedingPage
    ? pathFromRoute('task-orchestration', taskListPage, supersedingPage)
    : null;
  const runtimeComposerContext: AcpRuntimeComposerContext | undefined = selectedLeaf
    ? {
        isOrchestrated: run.runMode !== 'direct',
        lifecycle: selectedLeaf.lifecycle,
        promptQueueEnabled: isDirect,
        runtimeStatus: selectedLeaf.lifecycle?.runtime.status ?? selectedLeaf.status,
        workflowValid: isDirect || run.workflowValid,
        workflowError: isDirect ? undefined : t('conversation.runtime.workflowInvalid'),
        pauseMessage: isDirect ? undefined : translatePauseReason(selectedSessionPauseReason),
        runtimeError: selectedRuntimeErrorMessage,
        runtimeErrorTitle: selectedRuntimeErrorTitle,
        runtimeErrorFallback: selectedSessionRuntimeErrorFallback,
        onRepair: handleRepairWorkflow,
        supersededSessionNavigation: supersedingHref
          ? {
              href: supersedingHref,
              onNavigate: () => {
                if (supersedingLeaf) {
                  handleSessionSelection(supersedingLeaf);
                } else {
                  window.location.assign(supersedingHref);
                }
              },
            }
          : undefined,
      }
    : undefined;

  const remoteTaskAction = run.remoteManaged && onOpenRemoteTasks ? (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button type="button" variant="ghost" size="icon" className="size-5.5" aria-label={t('conversation.sidebar.remoteTaskManagement')} onClick={onOpenRemoteTasks}>
          <ClipboardList className="size-3.5" />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{t('conversation.sidebar.remoteTaskManagement')}</TooltipContent>
    </Tooltip>
  ) : null;

  return (
    <TooltipProvider>
      <div data-theme-wallpaper-slot="conversation" className="relative h-full min-h-0 bg-background">
      <div className={`flex h-full min-h-0 flex-col bg-transparent ${showPageLoadingState ? 'invisible' : ''}`}>
        <div className="relative shrink-0">
          {!isDirect || !selectedLeaf ? <ConversationRunHeader
            run={run}
            taskTitle={taskTitle}
            remoteTaskAction={remoteTaskAction}
            selectedSessionLeaf={selectedLeaf}
            canViewWorkflow={canViewWorkflow}
            canEditWorkflow={!readOnly && run.runMode === 'workflow'}
            onRerun={handleRerun}
            onEditWorkflow={handleEditWorkflow}
            onForgeWorkflow={onForgeWorkflow ? () => onForgeWorkflow() : undefined}
            onOpenForgePreview={run.origin === 'forge' && previewKey ? handleOpenForgeDecisions : undefined}
            forgePendingCount={run.origin === 'forge' ? forgePendingCount : undefined}
            onConfigureAuto={readOnly ? undefined : handleConfigureAuto}
            readOnly={readOnly}
            onViewWorkflow={handleViewWorkflow}
            onSessionSwitcherOpenChange={setSessionSwitcherOpen}
            sessionSwitcherOpen={sessionSwitcherOpen}
            sessionSwitcher={!isDirect ? (
              <ConversationSessionSwitcher
                tree={run.sessionTree}
                selectedKey={run.sessionTree.selectedSessionKey}
                expansion={sessionTreeExpansion}
                onExpansionChange={handleSessionTreeExpansionChange}
                onSelectSession={(leaf) => {
                  handleSessionSelection(leaf, isAutoFollowRestorableLeaf(leaf));
                  setSessionSwitcherOpen(false);
                }}
              />
            ) : null}
            onTitleChange={onTitleChange}
          /> : null}
        </div>

      {/* Active sessions indicator */}
      {!isDirect && run.activeSessions.length > 1 ? (
        <div
          data-conversation-active-sessions="true"
          className="shrink-0 border-b border-border/60 bg-content-header px-5 py-1"
        >
          <div className="flex flex-wrap gap-1.5">
            {run.activeSessions.map((session) => (
              <button
                key={`${session.roundId}/${session.nodeId}/${session.attemptId}`}
                type="button"
                className="rounded-full border border-border/60 bg-card px-3 py-0.5 text-xs hover:bg-sidebar-accent"
                onClick={() => handleSessionSelection({
                  roundId: session.roundId,
                  nodeId: session.nodeId,
                  attemptId: session.attemptId,
                  outerNodeId: session.outerNodeId,
                  outerAttemptId: session.outerAttemptId,
                  pathLabel: session.pathLabel,
                  status: session.status,
                  runtimeDisplay: session.runtimeDisplay,
                  lifecycle: session.lifecycle,
                  current: true,
                  manualCheckPending: session.manualCheckPending,
                  sessionId: session.sessionId,
                  sessionEstablished: session.sessionEstablished,
                  workLocation: activeSessionWorkLocation(run.sessionTree, session),
                  artifactCount: 0,
                  attachmentCount: 0,
                }, true)}
              >
                <span className="font-medium">{session.pathLabel}</span>
                {session.runtimeDisplay.tone === 'running' ? (
                  <span className="ml-1.5 inline-block size-1.5 rounded-full bg-primary animate-pulse" />
                ) : null}
              </button>
            ))}
          </div>
        </div>
      ) : null}

      {/* Main chat area */}
      {run.sealed || run.rerunOrigin ? (
        <div className="flex shrink-0 items-center gap-3 px-5 py-2 text-xs text-muted-foreground">
          <span>{t(run.sealed ? 'conversation.runtime.sourceSealed' : 'conversation.runtime.rerunHistoryHint')}</span>
          {run.rerunOrigin ? <a className="underline underline-offset-4" href={pathFromRoute('task-orchestration', taskListPage, {
            kind: 'conversation-run', projectId: run.projectId, taskId: run.taskId, taskUuid: run.taskUuid,
            runId: run.rerunOrigin.sourceRunId,
          })}>{t('conversation.runtime.viewRerunSource')}</a> : null}
        </div>
      ) : null}
      <div className="min-h-0 flex-1">
        {selectedLeaf?.inherited ? (
          run.origin === 'forge' && previewKey ? (
            /* 历史轮次详情：Direct 会话头部随聊天区一起卸载，这里保留回本任务
             * 预览的入口（存档按 task 实例定位，读到的就是当前草稿）。 */
            <div className="flex h-full flex-col items-center justify-center gap-3 px-6 text-center text-sm text-muted-foreground">
              <span>{t('conversation.runtime.rerunHistoryHint')}</span>
              <ForgeConversationAction preview count={forgePendingCount} onClick={handleOpenForgeDecisions} />
            </div>
          ) : (
            <ConversationEmptySessionState label={t('conversation.runtime.rerunHistoryHint')} active={false} />
          )
        ) : selectedLeaf ? (
          <ACPChatDialog
            key={selectedContentIdentity}
            ref={chatDialogRef}
            readOnly={sessionReadOnly}
            showDisabledComposer={readOnly && !run.sealed}
            agentRegistry={agentRegistry}
            sessionEstablished={selectedLeaf.sessionEstablished}
            sessionReferenceId={selectedLeaf.sessionId}
            projectId={run.projectId}
            workspaceName={workspaceName}
            taskId={run.taskId}
            taskUuid={run.taskUuid}
            runId={run.runId}
            roundId={selectedLeaf.roundId}
            nodeId={selectedLeaf.nodeId}
            attemptId={selectedLeaf.attemptId}
            outerNodeId={selectedLeaf.outerNodeId}
            outerAttemptId={selectedLeaf.outerAttemptId}
            eventPageSize={appConfig.acpChatEventPageSize}
            eventWindowPageCount={appConfig.acpChatEventWindowPageCount}
            inlineContentMaxBytes={appConfig.conversationInlineContentMaxBytes}
            turnFileCardPreviewLimit={appConfig.turnFiles.cardPreviewLimit}
            turnAttachmentCardPreviewLimit={appConfig.turnFiles.attachmentCardPreviewLimit}
            onLifecycleSnapshot={onLifecycleSnapshot}
            onAtBottomChange={handleAtBottomChange}
            onInitialSessionQueryStateChange={handleInitialSessionQueryStateChange}
            allowEventOnlySessionShell={false}
            wallpaperSurface
            worktreePath={worktreePathOfLocation(selectedLeaf.workLocation)}
            showBranchControl={!sessionReadOnly}
            managedWorktreeBranch={worktreeBranchOfLocation(selectedLeaf.workLocation)}
            runtimeComposerContext={runtimeComposerContext}
            manualCheckPending={!sessionReadOnly && selectedLeaf.manualCheckPending && selectedLeaf.current}
            onSubmitManualCheck={handleSubmitManualCheck}
            showSystemPromptAction={!isDirect}
            roleSelectionEnabled={isDirect}
            onOpenComposerManagement={onOpenComposerManagement}
            connectionBinding={runConnectionBinding}
            directSessionHeader={isDirect ? {
              title: taskTitle,
              remoteTaskAction,
              onTitleChange,
              resident: readOnly ? undefined : resident,
              forgePreview: run.origin === 'forge' && previewKey ? { onOpen: handleOpenForgeDecisions, pendingCount: forgePendingCount } : undefined,
              forgeWorkflow: !run.origin && onForgeWorkflow ? { onOpen: onForgeWorkflow } : undefined,
            } : undefined}
            onForgeFromReply={!run.origin && !readOnly && onForgeWorkflow ? onForgeWorkflow : undefined}
            usageCompact
            cacheNamespace={run.taskUuid ?? `${run.projectId}:${run.taskId}`}
          />
        ) : (
          <ConversationEmptySessionState
            label={showLaunchingSession ? t('acp.launchingClaude') : t('conversation.runtime.noActiveSession')}
            active={showLaunchingSession}
          />
        )}
      </div>

      {(!selectedLeaf || selectedLeaf.inherited) && (
        <ComposerRunConnections scope={run.runId} binding={runConnectionBinding} />
      )}

      {/* Rerun confirmation dialog */}
      <AlertDialog open={!run.remoteManaged && rerunConfirmOpen} onOpenChange={setRerunConfirmOpen}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t('conversation.runtime.rerunConfirmTitle')}</AlertDialogTitle>
            <AlertDialogDescription>{t('conversation.runtime.rerunConfirmDescription')}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t('common.close')}</AlertDialogCancel>
            <AlertDialogAction onClick={onRerun}>
              {t('conversation.runtime.rerunConfirmAction')}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog open={!run.remoteManaged && nodeRerunTarget !== null && nodeRerunScopeRef.current === runScopeKey} onOpenChange={(open) => {
        if (open) return;
        nodeRerunDecisionRef.current?.(false);
        nodeRerunDecisionRef.current = null;
        setNodeRerunTarget(null);
      }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t('conversation.runtime.nodeRerunConfirmTitle', { node: nodeRerunTarget?.nodeId, attempt: nodeRerunTarget?.attemptId })}</AlertDialogTitle>
            <AlertDialogDescription>{t('conversation.runtime.nodeRerunConfirmDescription')}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t('common.close')}</AlertDialogCancel>
            <AlertDialogAction onClick={() => {
              nodeRerunDecisionRef.current?.(true);
              nodeRerunDecisionRef.current = null;
              setNodeRerunTarget(null);
            }}>{t('graph.rerunFailedNode')}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

    </div>
      {showPageLoadingState ? (
        <BrandLoadingState
          label={t('conversation.runtime.loadingSession')}
          className="absolute inset-0 bg-background/88 backdrop-blur-sm"
        />
      ) : null}
    </div>
    </TooltipProvider>
  );
}

function ConversationEmptySessionState({ label, active }: { label: string; active: boolean }) {
  if (active) {
    return <BrandLoadingState label={label} className="bg-background/88 backdrop-blur-sm" />;
  }
  return (
    <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
      <span>{label}</span>
    </div>
  );
}

function leafKey(leaf: ConversationSessionLeafVm): string {
  if (leaf.outerNodeId && leaf.outerAttemptId) {
    return `${leaf.roundId}/${leaf.outerNodeId}/${leaf.outerAttemptId}/${leaf.nodeId}/${leaf.attemptId}`;
  }
  return `${leaf.roundId}/${leaf.nodeId}/${leaf.attemptId}`;
}

function findSelectedLeaf(run: ConversationRunVm): ConversationSessionLeafVm | null {
  return findSelectedLeafFromTree(run.sessionTree)
    ?? activeSessionToLeaf(run.sessionTree, run.activeSessions[0]);
}

function findSelectedLeafFromTree(tree: ConversationRunVm['sessionTree']): ConversationSessionLeafVm | null {
  const key = tree.selectedSessionKey;
  if (!key) return defaultSessionLeafFromTree(tree);
  for (const round of tree.rounds) {
    for (const node of round.nodes) {
      for (const attempt of node.attempts) {
        if (leafKey(attempt) === key) return attempt;
      }
      if (node.outerNodes) {
        for (const outer of node.outerNodes) {
          for (const attempt of outer.attempts) {
            if (leafKey(attempt) === key) return attempt;
          }
        }
      }
    }
  }
  return defaultSessionLeafFromTree(tree);
}

function defaultSessionLeafFromTree(tree: ConversationRunVm['sessionTree']): ConversationSessionLeafVm | null {
  let active: ConversationSessionLeafVm | null = null;
  let latest: ConversationSessionLeafVm | null = null;
  for (const round of tree.rounds) {
    for (const node of round.nodes) {
      for (const attempt of node.attempts) {
        if (attempt.current) return attempt;
        if (!active && isActiveSessionLeaf(attempt)) {
          active = attempt;
        }
        if (!latest || leafSortKey(attempt) > leafSortKey(latest)) {
          latest = attempt;
        }
      }
      for (const outer of node.outerNodes ?? []) {
        for (const attempt of outer.attempts) {
          if (attempt.current) return attempt;
          if (!active && isActiveSessionLeaf(attempt)) {
            active = attempt;
          }
          if (!latest || leafSortKey(attempt) > leafSortKey(latest)) {
            latest = attempt;
          }
        }
      }
    }
  }
  return active ?? latest;
}

function leafSortKey(leaf: ConversationSessionLeafVm): string {
  return [
    leaf.startedAt ?? leaf.finishedAt ?? '',
    leaf.roundId,
    leaf.outerNodeId ?? '',
    leaf.nodeId,
    leaf.attemptId,
  ].join('\u0000');
}

function activeSessionWorkLocation(
  tree: ConversationRunVm['sessionTree'],
  session: ConversationRunVm['activeSessions'][number],
) {
  return findConversationLeafByKey(tree, conversationSessionKeyFromParts(session))?.workLocation
    ?? UNRESOLVED_WORK_LOCATION;
}

function activeSessionToLeaf(
  tree: ConversationRunVm['sessionTree'],
  session: ConversationRunVm['activeSessions'][number] | undefined,
): ConversationSessionLeafVm | null {
  if (!session) return null;
  return {
    roundId: session.roundId,
    nodeId: session.nodeId,
    attemptId: session.attemptId,
    outerNodeId: session.outerNodeId,
    outerAttemptId: session.outerAttemptId,
    pathLabel: session.pathLabel,
    status: session.status,
    outcome: null,
    runtimeDisplay: session.runtimeDisplay,
    lifecycle: session.lifecycle,
    current: true,
    manualCheckPending: session.manualCheckPending,
    startedAt: session.startedAt,
    finishedAt: null,
    sessionId: session.sessionId,
    workLocation: activeSessionWorkLocation(tree, session),
    artifactCount: 0,
    attachmentCount: 0,
  };
}

function isRestorableRuntimeLeaf(leaf: ConversationSessionLeafVm) {
  return Boolean(
    leaf.lifecycle?.runtime.active
    || leaf.lifecycle?.acp.liveTurnActivity !== 'idle'
    || leaf.lifecycle?.acp.stopping,
  ) || isActiveSessionStatus(leaf.status) || (leaf.current && !isTerminalSessionStatus(leaf.status));
}

function isActiveSessionLeaf(leaf: ConversationSessionLeafVm) {
  return Boolean(leaf.manualCheckPending) || isRestorableRuntimeLeaf(leaf);
}

function normalizeSessionStatus(status?: string | null) {
  return status?.trim().toLowerCase().replace(/_/g, '-') ?? '';
}

function isActiveSessionStatus(status?: string | null) {
  return ['pending', 'ready', 'running', 'in-progress', 'active', 'sending', 'cancelling', 'cancel-requested'].includes(normalizeSessionStatus(status));
}

function isTerminalSessionStatus(status?: string | null) {
  return ['completed', 'complete', 'success', 'failed', 'failure', 'error', 'killed', 'cancelled', 'canceled'].includes(normalizeSessionStatus(status));
}
